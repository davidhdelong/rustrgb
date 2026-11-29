use alloc::{
    format,
    string::{String, ToString},
};
use core::net::Ipv4Addr;

use serde_json::{Map, Value, json};

#[cfg(test)]
use crate::NAME;
use crate::light::{HueColor, Light, byte, power, rounded_byte};
use crate::white_temperature::{kelvin_from_mired, mired_from_kelvin, temperature_xy};

const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:Basic:1";
const USERNAME: &str = "2BLEDHardQrI3WHYTHoMcXHgEspsM8ZZRpSKtBGr";

pub struct Bridge {
    pub mac: String,
    pub key: String,
    unique_id: String,
    bridge_id: String,
    uuid: String,
}

impl Bridge {
    pub fn new(mac: [u8; 6]) -> Self {
        let [a, b, c, d, e, f] = mac;
        let mac = format!("{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}{f:02x}");
        Self {
            uuid: format!("uuid:2f402f80-da50-11e1-9b23-{mac}"),
            bridge_id: format!("{a:02X}{b:02X}{c:02X}FFFE{d:02X}{e:02X}{f:02X}"),
            unique_id: format!("01:{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}:AB-01"),
            key: (u32::from_be_bytes([0, d, e, f]) << 7).to_string(),
            mac,
        }
    }

    pub fn description(&self, ip: Ipv4Addr) -> String {
        format!(
            concat!(
                "<?xml version=\"1.0\"?>",
                "<root xmlns=\"urn:schemas-upnp-org:device-1-0\">",
                "<specVersion><major>1</major><minor>0</minor></specVersion>",
                "<URLBase>http://{0}:80/</URLBase><device>",
                "<deviceType>{1}</deviceType><friendlyName>Espalexa ({0}:80)</friendlyName>",
                "<manufacturer>Royal Philips Electronics</manufacturer>",
                "<modelDescription>Philips hue Personal Wireless Lighting</modelDescription>",
                "<modelName>Philips hue bridge 2012</modelName><modelNumber>929000226503</modelNumber>",
                "<serialNumber>{2}</serialNumber><UDN>{3}</UDN>",
                "<presentationURL>/</presentationURL></device></root>"
            ),
            ip, DEVICE_TYPE, self.mac, self.uuid
        )
    }

    pub fn discovery_response(&self, query: &[u8], ip: Ipv4Addr) -> Option<String> {
        let query = core::str::from_utf8(query).ok()?;
        let mut lines = query.lines();
        if !lines
            .next()?
            .trim()
            .eq_ignore_ascii_case("M-SEARCH * HTTP/1.1")
        {
            return None;
        }
        let (mut discover, mut supported_target) = (false, false);
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let value = value.trim().trim_matches('"');
            if name.eq_ignore_ascii_case("MAN") {
                discover = value.eq_ignore_ascii_case("ssdp:discover");
            }
            if name.eq_ignore_ascii_case("ST") {
                supported_target = [DEVICE_TYPE, "ssdp:all", "upnp:rootdevice"]
                    .iter()
                    .any(|target| target.eq_ignore_ascii_case(value));
            }
        }
        (discover && supported_target).then(|| {
            format!(
                concat!(
                    "HTTP/1.1 200 OK\r\nEXT:\r\nCACHE-CONTROL: max-age=86400\r\n",
                    "LOCATION: http://{}:80/description.xml\r\n",
                    "SERVER: FreeRTOS/6.0.5, UPnP/1.0, IpBridge/1.17.0\r\n",
                    "hue-bridgeid: {}\r\nST: {}\r\nUSN: {}::{}\r\n\r\n"
                ),
                ip, self.bridge_id, DEVICE_TYPE, self.uuid, DEVICE_TYPE
            )
        })
    }

    pub fn register(&self, body: &Value) -> Value {
        if body.get("devicetype").and_then(Value::as_str).is_some() {
            json!([{"success":{"username": USERNAME}}])
        } else {
            error(2, "/", "devicetype is required")
        }
    }

    pub fn get_named(&self, path: &str, light: Light, name: &str) -> Value {
        let Some(mut parts) = light_path(path) else {
            return json!({});
        };
        match (parts.next(), parts.next()) {
            (None, None) => json!({&self.key: self.light(light, name)}),
            (Some(id), None) if id == self.key => self.light(light, name),
            (Some(_), None) => error(3, path, "light not found"),
            _ => json!({}),
        }
    }

    fn light(&self, light: Light, name: &str) -> Value {
        let (mode, hue, sat, xy, ct) = match light.hue {
            HueColor::Rgb if light.color == [0, 0, 0, 255] => {
                let (xy, ct) = light.white_temperature_kelvin().map_or_else(
                    || (rgb_xy(light.color), 284),
                    |kelvin| (temperature_xy(kelvin), mired_from_kelvin(kelvin)),
                );
                ("ct", 0, 0, xy, ct)
            }
            HueColor::Rgb => ("xy", 0, 0, rgb_xy(light.color), 284),
            HueColor::Temperature(ct) => {
                let xy = if light.white_temperature_kelvin().is_some() {
                    temperature_xy(kelvin_from_mired(ct))
                } else {
                    rgb_xy(light.color)
                };
                ("ct", 0, 0, xy, ct)
            }
            HueColor::Hs { hue, sat } => ("hs", hue, sat, rgb_xy(light.color), 284),
            HueColor::Xy(xy) => ("xy", 0, 0, xy, 284),
        };
        let brightness = ((light.effective_brightness() + 127) / 255) as u8;
        json!({
            "state": {
                "on": light.effective_on(), "bri": brightness.saturating_sub(1),
                "hue": hue, "sat": sat, "effect": "none", "xy": xy, "ct": ct,
                "alert": "none", "colormode": mode, "mode": "homeautomation", "reachable": true
            },
            "type":"Extended color light", "name": name,
            "modelid":"LCT015", "manufacturername":"Philips", "productname":"E4",
            "uniqueid": self.unique_id, "swversion":"espalexa-2.7.0"
        })
    }

    pub fn update(&self, path: &str, body: &Value, light: &mut Light) -> Value {
        let valid_path = light_path(path).is_some_and(|mut parts| {
            parts.next() == Some(self.key.as_str())
                && parts.next() == Some("state")
                && parts.next().is_none()
        });
        if !valid_path {
            return error(3, path, "light not found");
        }
        let Some(body) = body.as_object() else {
            return error(2, path, "expected a JSON object");
        };

        match apply(body, *light) {
            Ok(next) => {
                *light = next;
                Value::Array(body.iter().map(|(key, value)|
                    json!({"success": {format!("/lights/{}/state/{key}", self.key): value}})
                ).collect())
            }
            Err(message) => error(7, path, message),
        }
    }
}

fn light_path(path: &str) -> Option<impl Iterator<Item = &str>> {
    let mut parts = path.trim_matches('/').split('/');
    (parts.next() == Some("api") && parts.next().is_some() && parts.next() == Some("lights"))
        .then_some(parts)
}

fn error(code: u8, path: &str, message: &str) -> Value {
    json!([{"error":{"type":code,"address":path,"description":message}}])
}

fn apply(body: &Map<String, Value>, mut light: Light) -> Result<Light, &'static str> {
    if let Some(brightness) = body.get("bri") {
        light.brightness = byte(brightness).ok_or("invalid bri")?.saturating_add(1);
    }
    let on = match body.get("on") {
        Some(on) => Some(on.as_bool().ok_or("invalid on")?),
        None => body.contains_key("bri").then_some(true),
    };
    if let Some(on) = on {
        light.set_hue_power(on);
    }
    if let Some(xy) = body.get("xy") {
        let coords = xy
            .as_array()
            .filter(|coords| coords.len() == 2)
            .ok_or("invalid xy")?;
        let x = coords[0].as_f64().ok_or("invalid x")? as f32;
        let y = coords[1].as_f64().ok_or("invalid y")? as f32;
        if x < 0.0 || y <= 0.0 || x + y > 1.000_01 {
            return Err("invalid xy chromaticity");
        }
        light.color = xy_rgb(x, y);
        light.hue = HueColor::Xy([x, y]);
    }
    if body.contains_key("hue") || body.contains_key("sat") {
        let (mut hue, mut sat) = match light.hue {
            HueColor::Hs { hue, sat } => (hue, sat),
            _ => (0, 0),
        };
        if let Some(value) = body.get("hue") {
            hue = value
                .as_u64()
                .and_then(|value| u16::try_from(value).ok())
                .ok_or("invalid hue")?;
        }
        if let Some(value) = body.get("sat") {
            sat = byte(value)
                .filter(|value| *value <= 254)
                .ok_or("invalid sat")?;
        }
        light.color = hs_rgb(hue, sat);
        light.hue = HueColor::Hs { hue, sat };
    }
    if let Some(ct) = body.get("ct") {
        let ct = ct
            .as_u64()
            .filter(|ct| (153..=500).contains(ct))
            .ok_or("invalid ct")? as u16;
        light.color = temperature_rgbw(ct);
        light.hue = HueColor::Temperature(ct);
    }
    if body.is_empty()
        || body.keys().any(|key| {
            !matches!(
                key.as_str(),
                "on" | "bri" | "xy" | "hue" | "sat" | "ct" | "transitiontime" | "alert" | "effect"
            )
        })
    {
        return Err("unsupported state property");
    }
    Ok(light)
}

fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        power((value + 0.055) / 1.055, 2.4)
    }
}

fn rgb_xy([r, g, b, w]: [u8; 4]) -> [f32; 2] {
    let [r, g, b] = [
        r.saturating_add(w),
        g.saturating_add(w),
        b.saturating_add(w),
    ]
    .map(srgb_to_linear);
    let x = 0.664511 * r + 0.154324 * g + 0.162028 * b;
    let y = 0.283881 * r + 0.668433 * g + 0.047685 * b;
    let z = 0.000088 * r + 0.072310 * g + 0.986039 * b;
    let sum = x + y + z;
    if sum == 0.0 {
        [0.3127, 0.3290]
    } else {
        [x / sum, y / sum]
    }
}

fn xy_rgb(x: f32, y: f32) -> [u8; 4] {
    let z = (1.0 - x - y).max(0.0) / y.max(0.0001);
    let x = x / y.max(0.0001);
    let r = 1.656492 * x - 0.354851 - 0.255038 * z;
    let g = -0.707196 * x + 1.655397 + 0.036152 * z;
    let b = 0.051713 * x - 0.121364 + 1.011530 * z;
    let max = 1.0f32.max(r).max(g).max(b);
    let [r, g, b] = [r, g, b].map(|value| {
        let value = (value / max).clamp(0.0, 1.0);
        let srgb = if value <= 0.0031308 {
            12.92 * value
        } else {
            1.055 * power(value, 1.0 / 2.4) - 0.055
        };
        rounded_byte(srgb * 255.0)
    });
    [r, g, b, 0]
}

fn hs_rgb(hue: u16, sat: u8) -> [u8; 4] {
    let sector = f32::from(hue) * (6.0 / 65536.0);
    let chroma = f32::from(sat) / 254.0;
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let rgb = match sector as u8 {
        0 => [chroma, x, 0.0],
        1 => [x, chroma, 0.0],
        2 => [0.0, chroma, x],
        3 => [0.0, x, chroma],
        4 => [x, 0.0, chroma],
        _ => [chroma, 0.0, x],
    };
    let [r, g, b] = rgb.map(|value| rounded_byte((value + 1.0 - chroma) * 255.0));
    [r, g, b, 0]
}

fn temperature_rgbw(ct: u16) -> [u8; 4] {
    // The WLED RGBW shades for the voice assistant's common white presets.
    const STOPS: [(u16, [u8; 4]); 7] = [
        (153, [190, 220, 255, 255]),
        (199, [255, 255, 255, 255]),
        (234, [127, 127, 127, 255]),
        (284, [0, 0, 0, 255]),
        (350, [130, 90, 0, 255]),
        (383, [255, 153, 0, 255]),
        (500, [255, 105, 0, 220]),
    ];
    for pair in STOPS.windows(2) {
        let [(left, from), (right, to)] = [pair[0], pair[1]];
        if ct <= right {
            let weight = f32::from(ct - left) / f32::from(right - left);
            return core::array::from_fn(|i| {
                rounded_byte(f32::from(from[i]) * (1.0 - weight) + f32::from(to[i]) * weight)
            });
        }
    }
    STOPS[STOPS.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alexa_can_use_the_configured_native_white_temperature() {
        let bridge = Bridge::new([2, 0, 0, 0, 0, 1]);
        let mut light = Light::default();
        light.set_led_count(1);
        light.set_white_temperature_kelvin(Some(4_000));
        let path = "/api/client/lights/128";
        assert_eq!(bridge.get_named(path, light, NAME)["state"]["ct"], 250);
        bridge.update(
            "/api/client/lights/128/state",
            &json!({"on": true, "bri":254, "ct":250}),
            &mut light,
        );
        assert_eq!(light.wire_pixel().0, [0, 0, 0, 255]);
        bridge.update(
            "/api/client/lights/128/state",
            &json!({"ct":333}),
            &mut light,
        );
        assert_ne!(light.wire_pixel().0[..3], [0; 3]);
        assert_eq!(bridge.get_named(path, light, NAME)["state"]["ct"], 333);
    }

    #[test]
    fn hue_can_turn_on_the_only_segment_after_wled_disabled_it() {
        let bridge = Bridge::new([2, 0, 0, 0, 0, 1]);
        let path = "/api/client/lights/128";
        let state = "/api/client/lights/128/state";
        let mut light = Light::default();
        let turn_off_segment = json!({"on": true, "seg": {"on": false}});
        light.update_wled(&turn_off_segment).unwrap();
        assert_eq!(bridge.get_named(path, light, NAME)["state"]["on"], false);

        let reply = bridge.update(state, &json!({"on": true}), &mut light);
        assert_eq!(reply[0]["success"]["/lights/128/state/on"], true);
        assert!(light.effective_on());
        assert_ne!(light.wire_pixel().0, [0; 4]);

        light.update_wled(&turn_off_segment).unwrap();
        bridge.update(state, &json!({"bri": 120, "on": false}), &mut light);
        assert!(!light.effective_on());
        assert_eq!(light.wled()["seg"][0]["on"], false);
        bridge.update(state, &json!({"bri": 120}), &mut light);
        assert!(light.effective_on());
    }

    #[test]
    fn reports_effective_brightness_without_changing_either_wled_level() {
        let bridge = Bridge::new([2, 0, 0, 0, 0, 1]);
        let mut light = Light::default();
        let path = "/api/client/lights/128";

        light
            .update_wled(&json!({"bri": 128, "seg": {"bri": 128}}))
            .unwrap();
        assert_eq!(bridge.get_named(path, light, NAME)["state"]["bri"], 63);
        assert_eq!(light.wled()["bri"], 128);
        assert_eq!(light.wled()["seg"][0]["bri"], 128);

        light.update_wled(&json!({"on": false})).unwrap();
        let state = bridge.get_named(path, light, NAME);
        assert_eq!(state["state"]["on"], false);
        assert_eq!(state["state"]["bri"], 63);

        light
            .update_wled(&json!({"bri": 255, "seg": {"bri": 255}}))
            .unwrap();
        assert_eq!(bridge.get_named(path, light, NAME)["state"]["bri"], 254);
    }

    #[test]
    fn hue_routes_keep_distinct_responses_for_unmatched_paths() {
        let bridge = Bridge::new([2, 0, 0, 0, 0, 1]);
        let mut light = Light::default();
        assert_eq!(
            bridge.get_named("/api/client/lights/128/", light, NAME)["uniqueid"],
            bridge.unique_id
        );
        assert_eq!(
            bridge.get_named("/api/client/lights/bad", light, NAME)[0]["error"]["type"],
            3
        );
        assert_eq!(
            bridge.get_named("/api/client/lights/128/extra", light, NAME),
            json!({})
        );
        let reply = bridge.update(
            "/api/client/lights/128/state/extra",
            &json!({"on": true}),
            &mut light,
        );
        assert_eq!(reply[0]["error"]["type"], 3);
        assert!(!light.on);
    }

    #[test]
    fn derives_alexa_ids_from_a_device_mac() {
        let bridge = Bridge::new([0x02, 0x00, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(bridge.key, "128");
        assert_eq!(bridge.unique_id, "01:02:00:00:00:00:01:AB-01");
        assert_eq!(bridge.bridge_id, "020000FFFE000001");
    }

    #[test]
    fn discovers_and_controls_the_same_light() {
        let bridge = Bridge::new([0x02, 0x00, 0x00, 0x00, 0x00, 0x01]);
        let ip = Ipv4Addr::new(192, 0, 2, 51);
        assert!(
            bridge
                .discovery_response(
                    b"M-SEARCH * HTTP/1.1\r\nMAN: \"ssdp:discover\"\r\nST: ssdp:all\r\n\r\n",
                    ip
                )
                .unwrap()
                .contains("http://192.0.2.51:80/description.xml")
        );
        assert!(
            bridge
                .discovery_response(b"NOTIFY * HTTP/1.1", ip)
                .is_none()
        );

        let mut light = Light::default();
        let path = "/api/client/lights/128/state";
        let result = bridge.update(
            path,
            &json!({"on": true, "bri": 127, "hue": 0, "sat": 254}),
            &mut light,
        );
        assert!(result[0]["success"].is_object());
        assert_eq!(light.brightness, 128);
        assert_eq!(light.color, [255, 0, 0, 0]);
        assert_eq!(
            bridge.get_named("/api/client/lights", light, NAME)[&bridge.key]["state"]["on"],
            true
        );

        bridge.update(path, &json!({"bri": 100, "on": false}), &mut light);
        assert!(!light.on);
        assert_eq!(light.brightness, 101);
    }
}
