use alloc::{
    borrow::Cow,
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
    AP_IP, NAME,
    animation::uses_80_fps,
    http_origin,
    hue::Bridge,
    light::{Light, LightControls, MAX_CURRENT_LIMIT_MA, MAX_PIXEL_CURRENT_MA, MAX_PIXELS},
    settings::{Credentials, SaveError, Settings, Store},
    update,
    web_ui::{controls, page, settings_page, setup_page, uptime_page},
    white_temperature::{MAX_WHITE_KELVIN, MIN_WHITE_KELVIN, valid_white_kelvin},
};

type Reply = (u16, &'static str, Cow<'static, str>);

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
    animation_80_fps: &'a Cell<bool>,
    capture: &'a RefCell<crate::capture::Capture>,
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
    animation_80_fps: &Cell<bool>,
    capture: &RefCell<crate::capture::Capture>,
) -> ! {
    let shared = Shared {
        store: RefCell::new(store),
        settings: RefCell::new(settings),
        upload: Mutex::new(()),
        restart_at: Cell::new(None),
        displayed_current_ma,
        animation_80_fps,
        capture,
    };
    let mut confirmation = update::BootConfirmation::new(startup);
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
                    if shared
                        .store
                        .borrow_mut()
                        .clear_wifi(&shared.settings.borrow())
                        .is_ok()
                    {
                        esp_hal::system::software_reset();
                    }
                    esp_println::println!("Could not clear Wi-Fi settings");
                    *clear_wifi.borrow_mut() = false;
                }
                confirmation.poll(
                    &mut shared.store.borrow_mut(),
                    setup || stack.is_config_up(),
                );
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
    if method == "GET" && path == "/room.webp" && !setup {
        return send_bytes(socket, 200, "image/webp", include_bytes!("room.webp")).await;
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
            ("GET", "/ui.css") => (200, "text/css", Cow::Borrowed(include_str!("web.css"))),
            ("GET", "/ui.js") => (
                200,
                "text/javascript",
                Cow::Borrowed(include_str!("web.js")),
            ),
            ("GET", "/" | "/settings") if setup => html(200, setup_page(wifi_status)),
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
                } else if name == settings.alexa_name {
                    html(
                        200,
                        settings_page(&settings, ip, "Alexa name is already set."),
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
            ("POST", "/settings/frame-rate") if !setup && form_request => {
                let enabled = match field(&form(data), "animation_80_fps").as_str() {
                    "1" => Some(true),
                    "" => Some(false),
                    _ => None,
                };
                if let Some(enabled) = enabled {
                    let mut changed = settings.clone();
                    changed.animation_80_fps = enabled;
                    let saved = if enabled == settings.animation_80_fps {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            shared.animation_80_fps.set(enabled);
                            html(
                                200,
                                settings_page(&settings, ip, "Animation frame rate saved."),
                            )
                        }
                        Err(error) => save_error_reply(
                            error,
                            "Could not save the animation frame rate.",
                            false,
                        ),
                    }
                } else {
                    html(
                        400,
                        settings_page(&settings, ip, "Invalid animation frame rate."),
                    )
                }
            }
            ("POST", "/settings/capture") if !setup && form_request => {
                let enabled = match field(&form(data), "capture_enabled").as_str() {
                    "1" => Some(true),
                    "" => Some(false),
                    _ => None,
                };
                if let Some(enabled) = enabled {
                    let mut changed = settings.clone();
                    changed.capture_enabled = enabled;
                    let saved = if enabled == settings.capture_enabled {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            shared.capture.borrow_mut().set_enabled(enabled);
                            html(
                                200,
                                settings_page(&settings, ip, "Camera capture setting saved."),
                            )
                        }
                        Err(error) => {
                            save_error_reply(error, "Could not save camera capture setting.", false)
                        }
                    }
                } else {
                    html(
                        400,
                        settings_page(&settings, ip, "Invalid camera capture setting."),
                    )
                }
            }
            ("POST", "/settings/current-limit" | "/settings/pixel-current")
                if !setup && form_request =>
            {
                let total_limit = path == "/settings/current-limit";
                let (name, label, maximum, saved_message) = if total_limit {
                    (
                        "current_limit_ma",
                        "current limit",
                        MAX_CURRENT_LIMIT_MA,
                        "Current limit saved.",
                    )
                } else {
                    (
                        "pixel_current_ma",
                        "full-output pixel current",
                        MAX_PIXEL_CURRENT_MA,
                        "Pixel current saved.",
                    )
                };
                let current = field(&form(data), name)
                    .parse::<u32>()
                    .ok()
                    .filter(|current| (1..=maximum).contains(current));
                if let Some(current) = current {
                    let mut changed = settings.clone();
                    let previous = if total_limit {
                        core::mem::replace(&mut changed.current_limit_ma, current)
                    } else {
                        core::mem::replace(&mut changed.pixel_current_ma, current)
                    };
                    let saved = if current == previous {
                        Ok(())
                    } else {
                        store.save(&changed)
                    };
                    match saved {
                        Ok(()) => {
                            **settings = changed;
                            let mut light = light.borrow_mut();
                            light.set_current_limit_ma(settings.current_limit_ma);
                            light.set_pixel_current_ma(settings.pixel_current_ma);
                            html(200, settings_page(&settings, ip, saved_message))
                        }
                        Err(error) => {
                            save_error_reply(error, &format!("Could not save the {label}."), false)
                        }
                    }
                } else {
                    html(
                        400,
                        settings_page(
                            &settings,
                            ip,
                            &format!("Enter a {label} from 1 to {maximum} mA."),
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
                let wants_json = header("Accept") == Some("application/json");
                match (shown, edited) {
                    (Some(_), Some(_)) if field(&values, "toggle_power") == "1" => {
                        let mut light = light.borrow_mut();
                        light.toggle_power();
                        if wants_json {
                            json_reply(200, light.wled())
                        } else {
                            html(200, controls(*light, ""))
                        }
                    }
                    (Some(shown), Some(edited)) => {
                        light.borrow_mut().apply_controls(shown, edited);
                        if wants_json {
                            json_reply(200, light.borrow().wled())
                        } else {
                            html(200, controls(*light.borrow(), ""))
                        }
                    }
                    _ if wants_json => {
                        json_reply(400, json!({"error":"Could not apply the light controls."}))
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
            ("GET", "/uptime") if !setup => html(200, uptime_page(startup.elapsed().as_secs())),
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
            ("GET", "/json/settings") if !setup => {
                let fast = uses_80_fps(settings.led_count, settings.animation_80_fps);
                json_reply(
                    200,
                    json!({
                        "alexa_name": settings.alexa_name, "ssid":settings.wifi.as_ref().map(|w| &w.ssid),
                        "uptime":startup.elapsed().as_secs(), "ip":ip.to_string(), "wifi_status": wifi_status,
                        "led_count":settings.led_count, "current_limit_ma":settings.current_limit_ma,
                        "pixel_current_ma":settings.pixel_current_ma,
                        "white_temperature_kelvin":settings.white_temperature_kelvin,
                        "animation_80_fps":settings.animation_80_fps,
                        "capture_enabled":settings.capture_enabled,
                        "capture_active":light.borrow().effective_on() && shared.capture.borrow()
                            .revision(Instant::now().as_millis(), settings.led_count).is_some(),
                        "capture_udp_port":crate::capture::PORT,
                        "animation_target_fps":if fast { 80 } else { 60 },
                        "color_processing_bits":if fast { 12 } else { 8 }
                    }),
                )
            }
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
            ("GET", "/description.xml") if !setup => {
                (200, "text/xml", bridge.description(ip).into())
            }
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
    send_bytes(socket, code, mime, output.as_bytes()).await
}

async fn send_bytes(
    socket: &mut TcpSocket<'_>,
    code: u16,
    mime: &str,
    output: &[u8],
) -> Result<(), ()> {
    let label = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let cache_control = if matches!(mime, "text/css" | "text/javascript" | "image/webp") {
        "public, max-age=86400"
    } else {
        "no-store"
    };
    let headers = format!(
        "HTTP/1.1 {code} {label}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: {cache_control}\r\nConnection: close\r\n\r\n",
        output.len()
    );
    socket.write_all(headers.as_bytes()).await.map_err(|_| ())?;
    socket.write_all(output).await.map_err(|_| ())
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

fn html(code: u16, output: String) -> Reply {
    (code, "text/html; charset=utf-8", output.into())
}

fn json_reply(code: u16, output: Value) -> Reply {
    (code, "application/json", output.to_string().into())
}
