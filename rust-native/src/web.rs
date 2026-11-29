use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::{
    cell::{Cell, RefCell},
    net::Ipv4Addr,
    str,
};

use embassy_futures::join::{join, join3};
use embassy_net::{Stack, tcp::TcpSocket};
use embassy_sync::{blocking_mutex::raw::NoopRawMutex, mutex::Mutex};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::Write as _;
use httparse::{EMPTY_HEADER, Request};
use serde_json::{Value, json};

use crate::{
    AP_IP, NAME, http_origin,
    hue::Bridge,
    light::{Light, LightControls, MAX_CURRENT_LIMIT_MA, MAX_PIXELS},
    ota_metadata::Confirmation,
    settings::{Credentials, SaveError, Settings, Store},
    update,
    white_temperature::{MAX_WHITE_KELVIN, MIN_WHITE_KELVIN, valid_white_kelvin},
};

type Reply = (u16, &'static str, String);

pub struct Body<'a, 's> {
    socket: &'a mut TcpSocket<'s>,
    buffered: &'a [u8],
    pub remaining: usize,
}

impl Body<'_, '_> {
    pub async fn read_exact(&mut self, output: &mut [u8]) -> Result<(), ()> {
        if output.len() > self.remaining {
            return Err(());
        }
        let copied = output.len().min(self.buffered.len());
        output[..copied].copy_from_slice(&self.buffered[..copied]);
        self.buffered = &self.buffered[copied..];
        let mut position = copied;
        while position < output.len() {
            let len = self
                .socket
                .read(&mut output[position..])
                .await
                .map_err(|_| ())?;
            if len == 0 {
                return Err(());
            }
            position += len;
        }
        self.remaining -= output.len();
        Ok(())
    }

    pub async fn line(&mut self) -> Result<String, ()> {
        let mut line = Vec::new();
        while line.len() < 512 {
            let mut byte = [0];
            self.read_exact(&mut byte).await?;
            if byte[0] == b'\n' {
                return String::from_utf8(line)
                    .map(|s| s.trim_end_matches('\r').to_string())
                    .map_err(|_| ());
            }
            line.push(byte[0]);
        }
        Err(())
    }
}

// The listeners and supervisor run in one task. Keep these borrows scoped to synchronous work.
struct Shared<'a> {
    store: RefCell<&'a mut Store>,
    settings: RefCell<&'a mut Settings>,
    upload: Mutex<NoopRawMutex, ()>,
    restart_at: Cell<Option<Instant>>,
    displayed_current_ma: &'a Cell<u32>,
}

#[allow(clippy::too_many_arguments)]
pub async fn serve(
    stack: Stack<'_>,
    bridge: &Bridge,
    light: &RefCell<Light>,
    store: &mut Store,
    settings: &mut Settings,
    setup: bool,
    startup: Instant,
    wifi_status: &str,
    clear_wifi: &RefCell<bool>,
    displayed_current_ma: &Cell<u32>,
) -> ! {
    let shared = Shared {
        store: RefCell::new(store),
        settings: RefCell::new(settings),
        upload: Mutex::new(()),
        restart_at: Cell::new(None),
        displayed_current_ma,
    };
    let mut confirmation = None;
    let mut next_confirmation = startup;
    join(
        async {
            loop {
                if shared
                    .restart_at
                    .get()
                    .is_some_and(|at| Instant::now() >= at)
                {
                    esp_hal::system::software_reset();
                }
                if *clear_wifi.borrow() && shared.restart_at.get().is_none() {
                    let mut new = (**shared.settings.borrow()).clone();
                    new.wifi = None;
                    new.pending = None;
                    if shared.store.borrow_mut().save(&new).is_ok() {
                        esp_hal::system::software_reset();
                    }
                    esp_println::println!("Could not clear Wi-Fi settings");
                    *clear_wifi.borrow_mut() = false;
                }
                if !matches!(confirmation, Some(Confirmation::Confirmed)) {
                    if Instant::now() >= next_confirmation {
                        next_confirmation = Instant::now() + Duration::from_secs(1);
                        if confirmation.is_none() {
                            confirmation =
                                update::confirmation(&mut shared.store.borrow_mut()).ok();
                        }
                        if let Some(work) = confirmation {
                            if (setup || stack.is_config_up())
                                && work.commit(&mut shared.store.borrow_mut().flash).is_ok()
                            {
                                confirmation = Some(Confirmation::Confirmed);
                            }
                        }
                    }
                    if confirmation.is_none_or(|work| work.requires_rollback())
                        && startup.elapsed() > Duration::from_secs(75)
                    {
                        esp_println::println!(
                            "Could not confirm firmware before the boot deadline"
                        );
                        esp_hal::system::software_reset();
                    }
                }
                Timer::after_millis(100).await;
            }
        },
        join3(
            listen(stack, bridge, light, &shared, setup, startup, wifi_status),
            listen(stack, bridge, light, &shared, setup, startup, wifi_status),
            listen(stack, bridge, light, &shared, setup, startup, wifi_status),
        ),
    )
    .await;
    unreachable!()
}

async fn listen(
    stack: Stack<'_>,
    bridge: &Bridge,
    light: &RefCell<Light>,
    shared: &Shared<'_>,
    setup: bool,
    startup: Instant,
    wifi_status: &str,
) -> ! {
    let mut rx = [0; 3072];
    let mut tx = [0; 3072];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(5)));
        if socket.accept(80).await.is_err() {
            Timer::after_millis(100).await;
            continue;
        }
        let ip = stack
            .config_v4()
            .map_or(Ipv4Addr::UNSPECIFIED, |c| c.address.address());
        let _ = with_timeout(
            Duration::from_secs(75),
            exchange(
                &mut socket,
                ip,
                bridge,
                light,
                shared,
                setup,
                startup,
                wifi_status,
            ),
        )
        .await;
        socket.close();
        let _ = with_timeout(Duration::from_millis(700), socket.flush()).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn exchange(
    socket: &mut TcpSocket<'_>,
    ip: Ipv4Addr,
    bridge: &Bridge,
    light: &RefCell<Light>,
    shared: &Shared<'_>,
    setup: bool,
    startup: Instant,
    wifi_status: &str,
) -> Result<(), ()> {
    let mut head = [0; 2304];
    let mut size = 0;
    loop {
        if size == head.len() {
            return Err(());
        }
        let len = socket.read(&mut head[size..]).await.map_err(|_| ())?;
        if len == 0 {
            return Err(());
        }
        size += len;
        let mut fields = [EMPTY_HEADER; 24];
        let mut request = Request::new(&mut fields);
        if request.parse(&head[..size]).map_err(|_| ())?.is_complete() {
            break;
        }
    }
    let mut fields = [EMPTY_HEADER; 24];
    let mut request = Request::new(&mut fields);
    let offset = match request.parse(&head[..size]).map_err(|_| ())? {
        httparse::Status::Complete(end) => end,
        httparse::Status::Partial => return Err(()),
    };
    let method = request.method.ok_or(())?;
    let path = request.path.ok_or(())?.split('?').next().ok_or(())?;
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| str::from_utf8(h.value).ok())
    };
    let length = match header("Content-Length") {
        Some(value) => value.parse::<usize>().map_err(|_| ())?,
        None => 0,
    };
    if header("Transfer-Encoding").is_some() {
        return Err(());
    }
    let mut body = Body {
        socket,
        buffered: &head[offset..size],
        remaining: length,
    };
    let mut restart = false;
    let changes_state = matches!(method, "POST" | "PUT");
    let response = if changes_state && shared.restart_at.get().is_some() {
        restarting()
    } else if method == "POST" && path == "/update" && !setup {
        match shared.upload.try_lock() {
            Ok(_upload) => {
                let key = shared.settings.borrow().update_key.clone();
                match update::receive(
                    &shared.store,
                    &key,
                    header("Content-Type"),
                    header("X-WLED-Update-Key"),
                    &mut body,
                )
                .await
                {
                    Ok(()) => {
                        restart = true;
                        html(
                            200,
                            page("Firmware uploaded. The controller will restart.", false),
                        )
                    }
                    Err(msg) => html(400, page(msg, false)),
                }
            }
            Err(_) => json_reply(503, json!({"error":"Firmware upload in progress"})),
        }
    } else if changes_state && length > 2048 {
        json_reply(413, json!({"error":"Request body is too large"}))
    } else {
        let mut bytes = [0; 2048];
        let data = if changes_state {
            body.read_exact(&mut bytes[..length]).await?;
            &bytes[..length]
        } else {
            &[]
        };
        if changes_state && shared.restart_at.get().is_some() {
            return send(socket, restarting()).await;
        }
        let mut settings = shared.settings.borrow_mut();
        let mut store = shared.store.borrow_mut();
        let displayed_current_ma = shared.displayed_current_ma;
        let origin_ok = http_origin::accepts_form(header("Origin"), header("Host"), ip);
        let content = header("Content-Type").unwrap_or_default();
        let form_request = content.starts_with("application/x-www-form-urlencoded") && origin_ok;
        match (method, path) {
            ("GET", "/" | "/settings") if setup => html(
                200,
                page(
                    &format!(
                        "<h2>Wi-Fi setup</h2><p>Enter your 2.4 GHz home Wi-Fi.</p><p>{}</p>{}",
                        escape(wifi_status),
                        wifi_form("Connect", "")
                    ),
                    true,
                ),
            ),
            ("GET", "/") => html(200, controls(*light.borrow(), "")),
            ("GET", "/settings") => html(200, settings_page(&settings, ip, wifi_status)),
            ("POST", "/wifi") if form_request && shared.upload.try_lock().is_err() => {
                json_reply(503, json!({"error":"Firmware upload in progress"}))
            }
            ("POST", "/wifi") if form_request => {
                let fields = form(data);
                let credentials = Credentials {
                    ssid: field(&fields, "ssid"),
                    password: field(&fields, "password"),
                };
                if !credentials.valid() {
                    html(
                        400,
                        page("Enter a network name and a valid WPA password.", setup),
                    )
                } else {
                    let mut changed = settings.clone();
                    changed.pending = Some(credentials);
                    match store.save(&changed) {
                        Ok(()) => {
                            restart = true;
                            html(
                                200,
                                page(
                                    "Trying the new network. Rejoin your home Wi-Fi. Check your router or the USB console for the controller’s address.",
                                    setup,
                                ),
                            )
                        }
                        Err(error) => {
                            save_error_reply(error, "Could not save the new network.", setup)
                        }
                    }
                }
            }
            ("POST", "/settings/name") if !setup && form_request => {
                let name = field(&form(data), "name");
                let name = name.trim();
                if name.is_empty() || name.len() > 32 || name.chars().any(char::is_control) {
                    html(
                        400,
                        page("Enter an Alexa device name between 1 and 32 bytes.", false),
                    )
                } else {
                    let mut changed = settings.clone();
                    changed.alexa_name = name.to_string();
                    match store.save(&changed) {
                        Ok(()) => {
                            **settings = changed;
                            html(
                                200,
                                settings_page(
                                    &settings,
                                    ip,
                                    "Alexa name saved. Ask Alexa to discover devices if it still shows the old name.",
                                ),
                            )
                        }
                        Err(error) => {
                            save_error_reply(error, "Could not save the Alexa device name.", false)
                        }
                    }
                }
            }
            ("POST", "/settings/leds") if !setup && form_request => {
                let count = field(&form(data), "led_count")
                    .parse::<usize>()
                    .ok()
                    .filter(|count| (1..=MAX_PIXELS).contains(count));
                if let Some(count) = count {
                    let mut changed = settings.clone();
                    changed.led_count = count;
                    let saved = if count == settings.led_count {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            light.borrow_mut().set_led_count(count);
                            html(200, settings_page(&settings, ip, "LED count saved."))
                        }
                        Err(error) => {
                            save_error_reply(error, "Could not save the LED count.", false)
                        }
                    }
                } else {
                    html(
                        400,
                        settings_page(
                            &settings,
                            ip,
                            &format!("Enter an LED count from 1 to {MAX_PIXELS}."),
                        ),
                    )
                }
            }
            ("POST", "/settings/current-limit") if !setup && form_request => {
                let limit = field(&form(data), "current_limit_ma")
                    .parse::<u32>()
                    .ok()
                    .filter(|limit| (1..=MAX_CURRENT_LIMIT_MA).contains(limit));
                if let Some(limit) = limit {
                    let mut changed = settings.clone();
                    changed.current_limit_ma = limit;
                    let saved = if limit == settings.current_limit_ma {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            light.borrow_mut().set_current_limit_ma(limit);
                            html(200, settings_page(&settings, ip, "Current limit saved."))
                        }
                        Err(error) => {
                            save_error_reply(error, "Could not save the current limit.", false)
                        }
                    }
                } else {
                    html(
                        400,
                        settings_page(
                            &settings,
                            ip,
                            &format!("Enter a current limit from 1 to {MAX_CURRENT_LIMIT_MA} mA."),
                        ),
                    )
                }
            }
            ("POST", "/settings/white-temperature") if !setup && form_request => {
                let fields = form(data);
                let temperature = fields
                    .iter()
                    .find(|(name, _)| name == "white_temperature_kelvin")
                    .and_then(|(_, value)| {
                        let value = value.trim();
                        if value.is_empty() {
                            Some(None)
                        } else {
                            value
                                .parse::<u16>()
                                .ok()
                                .filter(|&kelvin| valid_white_kelvin(kelvin))
                                .map(Some)
                        }
                    });
                if let Some(temperature) = temperature {
                    let mut changed = settings.clone();
                    changed.white_temperature_kelvin = temperature;
                    let saved = if temperature == settings.white_temperature_kelvin {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            light.borrow_mut().set_white_temperature_kelvin(temperature);
                            html(
                                200,
                                settings_page(&settings, ip, "White LED temperature saved."),
                            )
                        }
                        Err(error) => save_error_reply(
                            error,
                            "Could not save the white LED temperature.",
                            false,
                        ),
                    }
                } else {
                    html(
                        400,
                        settings_page(
                            &settings,
                            ip,
                            &format!(
                                "Enter the white LED temperature from {MIN_WHITE_KELVIN} to {MAX_WHITE_KELVIN} K, or leave it blank."
                            ),
                        ),
                    )
                }
            }
            ("POST", "/light") if !setup && form_request => {
                let values = form(data);
                let shown = parse_controls(
                    &values,
                    ["shown_on", "shown_brightness", "shown_rgb", "shown_white"],
                );
                let edited = parse_controls(&values, ["on", "brightness", "rgb", "white"]);
                match (shown, edited) {
                    (Some(shown), Some(edited)) => {
                        light.borrow_mut().apply_controls(shown, edited);
                        html(200, controls(*light.borrow(), ""))
                    }
                    _ => html(
                        400,
                        controls(
                            *light.borrow(),
                            "Controls refreshed. Make your changes and apply them again.",
                        ),
                    ),
                }
            }
            ("GET", "/uptime") if !setup => html(
                200,
                format!(
                    "<!doctype html><meta http-equiv='refresh' content='5'><style>:root{{color-scheme:dark;font:1rem system-ui;color:#edf1f2}}body{{margin:0}}</style>Uptime {}",
                    uptime(startup.elapsed().as_secs()),
                ),
            ),
            ("GET", "/json/state") if !setup => json_reply(200, light.borrow().wled()),
            ("GET", "/json/info") if !setup => json_reply(
                200,
                status(
                    *light.borrow(),
                    displayed_current_ma.get(),
                    bridge,
                    ip,
                    startup,
                ),
            ),
            ("GET", "/json") if !setup => json_reply(
                200,
                json!({
                    "state":light.borrow().wled(),
                    "info":status(*light.borrow(), displayed_current_ma.get(), bridge, ip, startup),
                    "effects":["Solid"],"palettes":["Default"]
                }),
            ),
            ("GET", "/json/eff") if !setup => json_reply(200, json!(["Solid"])),
            ("GET", "/json/pal") if !setup => json_reply(200, json!(["Default"])),
            ("GET", "/json/settings") if !setup => json_reply(
                200,
                json!({
                    "alexa_name": settings.alexa_name, "ssid":settings.wifi.as_ref().map(|w| &w.ssid),
                    "uptime":startup.elapsed().as_secs(), "ip":ip.to_string(), "wifi_status": wifi_status,
                    "led_count":settings.led_count, "current_limit_ma":settings.current_limit_ma,
                    "white_temperature_kelvin":settings.white_temperature_kelvin
                }),
            ),
            ("POST", "/json" | "/json/state")
                if !setup && content.starts_with("application/json") =>
            {
                match serde_json::from_slice::<Value>(data) {
                    Ok(value) => {
                        let mut light = light.borrow_mut();
                        match light.update_wled(&value) {
                            Ok(()) if value["v"] == true => json_reply(200, light.wled()),
                            Ok(()) => json_reply(200, json!({"success":true})),
                            Err(error) => json_reply(400, json!({"error":error})),
                        }
                    }
                    Err(_) => json_reply(400, json!({"error":"Invalid JSON"})),
                }
            }
            ("GET", "/description.xml") if !setup => (200, "text/xml", bridge.description(ip)),
            ("GET", path) if !setup && path.starts_with("/api/") => json_reply(
                200,
                bridge.get_named(path, *light.borrow(), &settings.alexa_name),
            ),
            ("POST", "/api") if !setup => json_reply(
                200,
                bridge.register(&serde_json::from_slice(data).unwrap_or(Value::Null)),
            ),
            ("PUT", path) if !setup && path.starts_with("/api/") => {
                let command = serde_json::from_slice(data).unwrap_or(Value::Null);
                json_reply(200, bridge.update(path, &command, &mut light.borrow_mut()))
            }
            _ => html(404, page("Page unavailable.", setup)),
        }
    };
    if restart {
        shared
            .restart_at
            .set(Some(Instant::now() + Duration::from_millis(1500)));
    }
    send(socket, response).await
}

fn save_error_reply(error: SaveError, failed_message: &str, setup: bool) -> Reply {
    match error {
        SaveError::Failed => html(500, page(failed_message, setup)),
        SaveError::Unverified => html(
            500,
            page(
                "Could not verify the save. Submit the settings again before restarting.",
                setup,
            ),
        ),
        SaveError::ReloadRequired => html(
            409,
            page(
                "Newer settings are on flash. Restart the controller before saving.",
                setup,
            ),
        ),
    }
}

fn restarting() -> Reply {
    json_reply(503, json!({"error":"Controller is restarting"}))
}

async fn send(socket: &mut TcpSocket<'_>, (code, mime, output): Reply) -> Result<(), ()> {
    let label = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let headers = format!(
        "HTTP/1.1 {code} {label}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        output.len()
    );
    socket.write_all(headers.as_bytes()).await.map_err(|_| ())?;
    socket.write_all(output.as_bytes()).await.map_err(|_| ())
}

fn status(
    light: Light,
    displayed_current_ma: u32,
    bridge: &Bridge,
    ip: Ipv4Addr,
    started: Instant,
) -> Value {
    json!({"ver":concat!("rust-solid-",env!("CARGO_PKG_VERSION")), "arch":"esp32", "flash":4, "name":NAME,
        "mac":bridge.mac,"deviceId":option_env!("RUSTRGB_DEVICE_ID").unwrap_or(&bridge.mac),"ip":ip.to_string(),"uptime":started.elapsed().as_secs(),
        "leds":{"count":light.led_count(),"pwr":displayed_current_ma,"maxpwr":light.current_limit_ma(),"rgbw":true,"maxseg":1,"lc":3},
        "wifi":{"ap":ip == AP_IP}, "fxcount":1, "palcount":1})
}

fn form(data: &[u8]) -> Vec<(String, String)> {
    data.split(|b| *b == b'&')
        .filter_map(|pair| {
            let equal = pair.iter().position(|&b| b == b'=')?;
            Some((decode(&pair[..equal])?, decode(&pair[equal + 1..])?))
        })
        .collect()
}

fn field(form: &[(String, String)], key: &str) -> String {
    form.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

fn decode(data: &[u8]) -> Option<String> {
    let mut output = Vec::with_capacity(data.len());
    let mut bytes = data.iter().copied();
    while let Some(byte) = bytes.next() {
        output.push(match byte {
            b'+' => b' ',
            b'%' => {
                ((bytes.next()? as char).to_digit(16)? * 16
                    + (bytes.next()? as char).to_digit(16)?) as u8
            }
            _ => byte,
        });
    }
    String::from_utf8(output).ok()
}

fn parse_controls(
    values: &[(String, String)],
    [on, brightness, rgb, white]: [&str; 4],
) -> Option<LightControls> {
    let on = match field(values, on).as_str() {
        "1" => true,
        "0" | "" => false,
        _ => return None,
    };
    let brightness = field(values, brightness)
        .parse::<u8>()
        .ok()
        .filter(|&value| value > 0)?;
    let rgb = field(values, rgb);
    let rgb = rgb.strip_prefix('#').filter(|rgb| rgb.len() == 6)?;
    let color = u32::from_str_radix(rgb, 16).ok()?;
    let white = field(values, white).parse().ok()?;
    Some(LightControls {
        on,
        brightness,
        color: [(color >> 16) as u8, (color >> 8) as u8, color as u8, white],
    })
}

fn escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page(body: &str, setup: bool) -> String {
    let name = escape(NAME);
    let navigation = if setup {
        ""
    } else {
        "<nav><a href='/'>Light</a><a href='/settings'>Settings</a></nav>"
    };
    format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>{name}</title>
<style>
:root{{color-scheme:dark;font:1rem system-ui;background:#121619;color:#edf1f2}}
main{{margin:5vh auto;max-width:27rem;width:90%;padding:1.5rem;box-sizing:border-box;background:#20282d;border-radius:1rem}}
h1{{margin:0 0 1rem}} nav{{display:flex;gap:1rem;margin-bottom:1.2rem}}
iframe{{display:block;border:0;width:100%;height:1.65rem}} a{{color:#74e1bd}} label{{display:block;margin:.8rem 0}} input{{accent-color:#74e1bd}}
input:not([type=checkbox], [type=hidden]){{display:block;width:100%;box-sizing:border-box;margin:.25rem 0}}
button{{font:inherit;background:#74e1bd;color:#142823;border:0;border-radius:.4rem;padding:.5rem .8rem}}
</style><main><h1>{name}</h1>{navigation}{body}</main></html>"#
    )
}

fn uptime(seconds: u64) -> String {
    format!(
        "{}d {:02}h {:02}m {:02}s",
        seconds / 86400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn wifi_form(action: &str, ssid: &str) -> String {
    format!(
        r#"<form action="/wifi" method="post"><label>Network name <input name="ssid" value="{}" required maxlength="32"></label>
<label>Wi-Fi password <input name="password" type="password" required minlength="8" maxlength="64"></label>
<button>{action}</button></form>"#,
        escape(ssid)
    )
}

fn controls(light: Light, message: &str) -> String {
    let [r, g, b, w] = light.color;
    let checked = if light.on { "checked" } else { "" };
    let on = u8::from(light.on);
    let brightness = light.brightness;
    let message = if message.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", escape(message))
    };
    page(
        &format!(
            r##"<iframe title="Controller uptime" src="/uptime"></iframe>{message}<form method="post" action="/light">
<input type="hidden" name="shown_on" value="{on}">
<input type="hidden" name="shown_brightness" value="{brightness}">
<input type="hidden" name="shown_rgb" value="#{r:02x}{g:02x}{b:02x}">
<input type="hidden" name="shown_white" value="{w}">
<label>Power <input type="checkbox" name="on" value="1" {checked}></label>
<label>Brightness <input type="range" name="brightness" min="1" max="255" value="{brightness}"></label>
<label>Color <input type="color" name="rgb" value="#{r:02x}{g:02x}{b:02x}"></label>
<label>White <input type="range" name="white" min="0" max="255" value="{w}"></label>
<button>Apply</button></form>"##
        ),
        false,
    )
}

fn settings_page(settings: &Settings, ip: Ipv4Addr, message: &str) -> String {
    let ssid = settings.wifi.as_ref().map_or("", |wifi| wifi.ssid.as_str());
    let temperature = settings
        .white_temperature_kelvin
        .map_or_else(String::new, |kelvin| kelvin.to_string());
    page(
        &format!(
            r#"<iframe title="Controller uptime" src="/uptime"></iframe><p>IP address {ip}</p><p>{}</p>
<h2>LED strip</h2><form action="/settings/leds" method="post"><label>LED count
<input type="number" name="led_count" min="1" max="{MAX_PIXELS}" step="1" value="{}" required></label>
<button>Save LED count</button></form>
<form action="/settings/current-limit" method="post"><label>Current limit (mA)
<input type="number" name="current_limit_ma" min="1" max="{MAX_CURRENT_LIMIT_MA}" step="1" value="{}" required></label>
<button>Save current limit</button></form>
<form action="/settings/white-temperature" method="post"><label>White LED temperature (K)
<input type="number" name="white_temperature_kelvin" min="{MIN_WHITE_KELVIN}" max="{MAX_WHITE_KELVIN}" step="1" value="{temperature}" aria-describedby="white-temperature-help"></label>
<p id="white-temperature-help">Enter your strip's white LED rating for Alexa warm and cool white commands. Leave blank to use the default white mix.</p>
<button>Save white LED temperature</button></form>
<h2>Alexa</h2><form action="/settings/name" method="post"><label>Device name
<input name="name" value="{}" required maxlength="32"></label><button>Save name</button></form>
<h2>Wi-Fi</h2>{}
<h2>Firmware update</h2><form action="/update" method="post" enctype="multipart/form-data">
<label>Update key <input type="password" name="key" required autocomplete="off"></label>
<label>OTA firmware <input type="file" name="file" accept=".bin" required></label>
<button>Upload firmware</button></form>"#,
            escape(message),
            settings.led_count,
            settings.current_limit_ma,
            escape(&settings.alexa_name),
            wifi_form("Change network", ssid)
        ),
        false,
    )
}

fn html(code: u16, output: String) -> Reply {
    (code, "text/html; charset=utf-8", output)
}

fn json_reply(code: u16, output: Value) -> Reply {
    (code, "application/json", output.to_string())
}
