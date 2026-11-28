use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
    Arc, Mutex,
};
use std::time::Instant;

use anyhow::Result;
use esp_idf_svc::http::server::{Configuration, EspHttpConnection, EspHttpServer, Request};
use esp_idf_svc::http::Method;
use esp_idf_svc::io::Write;
use esp_idf_svc::nvs::EspDefaultNvs;
use esp_idf_svc::sys;
use serde_json::{json, Value};

use wled_solid::{
    hue::Bridge,
    light::{DEFAULT_CURRENT_LIMIT_MA, Light},
    NAME, PIXELS,
};

use crate::device::{Credentials, Network};

type HttpRequest<'request, 'connection> = Request<&'request mut EspHttpConnection<'connection>>;
const MAX_BODY: usize = 2048;

pub fn controller(
    light: Arc<Mutex<Light>>,
    bridge: Arc<Bridge>,
    network: Arc<Mutex<Network>>,
) -> Result<EspHttpServer<'static>> {
    let mut server = EspHttpServer::new(&Configuration {
        uri_match_wildcard: true,
        stack_size: 8192,
        ..Default::default()
    })?;
    let started = Instant::now();
    server.fn_handler("/", Method::Get, |request| {
        send(
            request,
            200,
            "text/html; charset=utf-8",
            include_bytes!("control.html"),
        )
    })?;

    for path in [
        "/json",
        "/json/state",
        "/json/info",
        "/json/eff",
        "/json/pal",
    ] {
        let (light, bridge, network) = (light.clone(), bridge.clone(), network.clone());
        server.fn_handler(path, Method::Get, move |request| {
            let state = *light.lock().unwrap();
            let info = || info(state, &bridge, &network.lock().unwrap(), started);
            let value = match path {
                "/json/state" => state.wled(),
                "/json/info" => info(),
                "/json/eff" => json!(["Solid"]),
                "/json/pal" => json!(["Default"]),
                _ => json!({"state":state.wled(), "info":info(), "effects":["Solid"], "palettes":["Default"]}),
            };
            send_json(request, 200, value)
        })?;
    }

    for path in ["/json", "/json/state"] {
        let (light, bridge, network) = (light.clone(), bridge.clone(), network.clone());
        server.fn_handler(path, Method::Post, move |mut request| {
            let body = match json_request(&mut request, true) {
                Ok(body) => body,
                Err((status, message)) => return send_json(request, status, json!({"error":message})),
            };
            let result = {
                let mut state = light.lock().unwrap();
                state.update_wled(&body).map(|()| *state)
            };

            match result {
                Ok(state) if body["v"] == true && path == "/json" => {
                    let info = info(state, &bridge, &network.lock().unwrap(), started);
                    send_json(request, 200, json!({
                        "state": state.wled(), "info": info, "effects": ["Solid"], "palettes": ["Default"]
                    }))
                }
                Ok(state) if body["v"] == true => send_json(request, 200, state.wled()),
                Ok(_) => send_json(request, 200, json!({"success": true})),
                Err(message) => send_json(request, 400, json!({"error":message})),
            }
        })?;
    }

    let (description, ip) = (bridge.clone(), network);
    server.fn_handler("/description.xml", Method::Get, move |request| {
        let ip = ip.lock().unwrap().ip;
        send(
            request,
            200,
            "text/xml; charset=utf-8",
            description.description(ip).as_bytes(),
        )
    })?;

    let (get_bridge, get_light) = (bridge.clone(), light.clone());
    server.fn_handler("/api/*", Method::Get, move |request| {
        let path = request.uri().split('?').next().unwrap_or_default();
        let value = get_bridge.get(path, *get_light.lock().unwrap());
        send_json(request, 200, value)
    })?;

    let registration = bridge.clone();
    server.fn_handler("/api", Method::Post, move |mut request| {
        let body = match json_request(&mut request, false) {
            Ok(body) => body,
            Err((status, message)) => return send_json(request, status, json!({"error":message})),
        };
        send_json(request, 200, registration.register(&body))
    })?;

    server.fn_handler("/api/*", Method::Put, move |mut request| {
        let body = match json_request(&mut request, false) {
            Ok(body) => body,
            Err((status, message)) => return send_json(request, status, json!({"error":message})),
        };
        let path = request.uri().split('?').next().unwrap_or_default();
        let response = bridge.update(path, &body, &mut light.lock().unwrap());
        send_json(request, 200, response)
    })?;
    Ok(server)
}

pub fn setup(nvs: EspDefaultNvs, restart: SyncSender<()>) -> Result<EspHttpServer<'static>> {
    let saved = AtomicBool::new(false);
    let mut server = EspHttpServer::new(&Configuration::default())?;
    server.fn_handler("/", Method::Get, |request| {
        send(
            request,
            200,
            "text/html; charset=utf-8",
            include_bytes!("setup.html"),
        )
    })?;
    server.fn_handler("/wifi", Method::Post, move |mut request| {
        let body = match json_request(&mut request, true) {
            Ok(body) => body,
            Err((status, message)) => return send_json(request, status, json!({"error":message})),
        };
        let Ok(credentials) = serde_json::from_value::<Credentials>(body) else {
            return send_json(
                request,
                400,
                json!({"error":"Enter the Wi-Fi name and password"}),
            );
        };
        if let Err(error) = credentials.station() {
            return send_json(request, 400, json!({"error":error.to_string()}));
        }
        if saved.swap(true, Ordering::Relaxed) {
            return send_json(request, 503, json!({"error":"Wi-Fi setup is restarting"}));
        }
        if let Err(error) = credentials.save(&nvs) {
            saved.store(false, Ordering::Relaxed);
            log::error!("Could not save Wi-Fi credentials: {error}");
            return send_json(
                request,
                500,
                json!({"error":"Could not save Wi-Fi settings"}),
            );
        }
        restart.try_send(())?;
        send_json(request, 200, json!({"success":true}))
    })?;
    Ok(server)
}

fn info(light: Light, bridge: &Bridge, network: &Network, started: Instant) -> Value {
    json!({
        "ver":concat!("rust-solid-", env!("CARGO_PKG_VERSION")),
        "name":NAME, "arch":"esp32", "flash":4, "brand":"WLED", "product":"Solid",
        "mac":bridge.mac, "deviceId":bridge.device_id, "ip":network.ip.to_string(),
        "leds":{"count":PIXELS,"pwr":light.wire_pixel().1,"maxpwr":DEFAULT_CURRENT_LIMIT_MA,"maxseg":1,
            "lc":3,"seglc":[3],"rgbw":true,"wv":2,"cct":0},
        "wifi":{"rssi":network.rssi,"channel":network.channel,"ap":false},
        "uptime":started.elapsed().as_secs(), "freeheap":unsafe { sys::esp_get_free_heap_size() },
        "fxcount":1, "palcount":1, "live":false, "opt":0,
    })
}

fn json_request(
    request: &mut HttpRequest<'_, '_>,
    strict_content_type: bool,
) -> Result<Value, (u16, &'static str)> {
    if strict_content_type
        && !request.header("Content-Type").is_some_and(|header| {
            header
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err((415, "Use application/json"));
    }
    let length = request
        .header("Content-Length")
        .and_then(|length| length.parse::<usize>().ok())
        .ok_or((411, "Content-Length is required"))?;
    if length > MAX_BODY {
        return Err((413, "Request body is too large"));
    }

    let mut data = vec![0; length];
    let mut offset = 0;
    while offset < length {
        let count = request
            .read(&mut data[offset..])
            .map_err(|_| (400, "Could not read request"))?;
        if count == 0 {
            return Err((400, "Incomplete request"));
        }
        offset += count;
    }
    serde_json::from_slice(&data).map_err(|_| (400, "Invalid JSON"))
}

fn send_json(request: HttpRequest<'_, '_>, status: u16, value: Value) -> Result<()> {
    send(
        request,
        status,
        "application/json",
        &serde_json::to_vec(&value)?,
    )
}

fn send(request: HttpRequest<'_, '_>, status: u16, mime: &str, body: &[u8]) -> Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut response = request.into_response(
        status,
        Some(reason),
        &[
            ("Content-Type", mime),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
        ],
    )?;
    response.write_all(body)?;
    Ok(())
}
