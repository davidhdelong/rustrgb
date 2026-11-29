use alloc::{
    format,
    string::{String, ToString},
};
use core::net::Ipv4Addr;

use crate::{
    NAME,
    animation::MAX_80_FPS_PIXELS,
    light::{Light, MAX_CURRENT_LIMIT_MA, MAX_PIXEL_CURRENT_MA, MAX_PIXELS},
    settings::Settings,
    white_temperature::{MAX_WHITE_KELVIN, MIN_WHITE_KELVIN},
};

enum View {
    Light,
    Settings,
    Setup,
    Message,
}

fn escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn layout(view: View, body: &str) -> String {
    let name = escape(NAME);
    let light = if matches!(view, View::Light) {
        " aria-current=\"page\""
    } else {
        ""
    };
    let settings = if matches!(view, View::Settings) {
        " aria-current=\"page\""
    } else {
        ""
    };
    let (navigation, uptime) = if matches!(view, View::Setup) {
        (String::new(), "")
    } else {
        (
            format!(
                "<nav aria-label=\"Controller\"><a href=\"/\"{light}>Light</a><a href=\"/settings\"{settings}>Settings</a></nav>"
            ),
            if matches!(view, View::Light | View::Settings) {
                r#"<span class="live-uptime" hidden>Uptime <code></code></span><noscript><iframe title="Controller uptime" src="/uptime"></iframe></noscript>"#
            } else {
                r#"<iframe title="Controller uptime" src="/uptime"></iframe>"#
            },
        )
    };
    let version = env!("CARGO_PKG_VERSION");
    let script = if matches!(view, View::Light | View::Settings) {
        format!(r#"<script src="/ui.js?v={version}" defer></script>"#)
    } else {
        String::new()
    };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{name}</title><link rel="stylesheet" href="/ui.css?v={version}">{script}</head>
<body><div class="shell"><header class="topbar">
<a class="brand" href="/"><span class="brand-mark" aria-hidden="true"></span><span>{name}</span></a>{uptime}
</header>{navigation}<main>{body}</main></div></body></html>"#
    )
}

fn feedback(message: &str) -> String {
    let hidden = if message.is_empty() { " hidden" } else { "" };
    format!(
        r#"<p class="notice" role="status" data-feedback{hidden}>{}</p>"#,
        escape(message)
    )
}

fn notice(message: &str) -> String {
    if message.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"notice\" role=\"status\">{}</p>",
            escape(message)
        )
    }
}

pub(crate) fn page(message: &str, setup: bool) -> String {
    layout(
        if setup { View::Setup } else { View::Message },
        &format!(
            "<section class=\"panel compact\"><h1>{}</h1><a class=\"button secondary\" href=\"/\">Back</a></section>",
            escape(message)
        ),
    )
}

pub(crate) fn setup_page(message: &str) -> String {
    layout(
        View::Setup,
        &format!(
            "<section class=\"panel compact\"><h1>Wi-Fi setup</h1><p class=\"muted\">Connect to your 2.4 GHz Wi-Fi network.</p>{}{}</section>",
            notice(message),
            wifi_form("Connect", "")
        ),
    )
}

pub(crate) fn uptime_page(seconds: u64) -> String {
    format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta http-equiv="refresh" content="5">
<style>html{{color-scheme:dark}}body{{margin:0;color:#adb8c7;font:600 12px/24px system-ui,sans-serif;white-space:nowrap}}span{{color:#eef3f9;font-family:ui-monospace,monospace;margin-inline-start:6px}}</style>
<body>Uptime <span>{}d {:02}h {:02}m {:02}s</span></body></html>"#,
        seconds / 86400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn wifi_form(action: &str, ssid: &str) -> String {
    format!(
        r#"<form class="stack" action="/wifi" method="post">
<label>Network name<input name="ssid" value="{}" required maxlength="32"></label>
<label>Wi-Fi password<input name="password" type="password" required minlength="8" maxlength="64"></label>
<button>{action}</button></form>"#,
        escape(ssid)
    )
}

pub(crate) fn controls(light: Light, message: &str) -> String {
    let [r, g, b, w] = light.color;
    let checked = if light.on { "checked" } else { "" };
    let on = u8::from(light.on);
    let brightness = light.brightness;
    let brightness_percent = (u16::from(brightness) * 100 + 127) / 255;
    let color = format!("#{r:02X}{g:02X}{b:02X}");
    let segment_on = light.segment_on();
    let state = if light.effective_on() { "On" } else { "Off" };
    let preview_color = if !light.effective_on() {
        "#252c3a"
    } else if [r, g, b] == [0, 0, 0] && w > 0 {
        "#eff4ff"
    } else {
        color.as_str()
    };
    let message = feedback(message);
    layout(
        View::Light,
        &format!(
            r#"<div class="page-title"><h1>Lighting</h1></div>{message}
<div class="light-grid">
<section class="scene panel" aria-label="Current light state" data-preview data-segment-on="{segment_on}" style="--preview:{preview_color}">
<div class="scene-header"><h2>Current light</h2><span class="state"><i aria-hidden="true"></i><span data-power>{state}</span></span></div>
<div class="scene-display" aria-hidden="true"><div class="screen"></div></div>
<div class="scene-footer"><span class="swatch" data-swatch style="--swatch:{color}" aria-hidden="true"></span><code data-rgb>{color}</code><span class="muted" data-white>White {w}/255</span></div>
</section>
<form class="panel controls stack" data-light method="post" action="/light">
<input type="hidden" name="shown_on" value="{on}">
<input type="hidden" name="shown_brightness" value="{brightness}">
<input type="hidden" name="shown_rgb" value="{color}">
<input type="hidden" name="shown_white" value="{w}">
<label class="inline-field"><span>Power</span><input class="switch" type="checkbox" name="on" value="1" {checked}></label>
<label><span class="field-title">Brightness <span data-brightness aria-hidden="true">{brightness_percent}%</span></span><input type="range" name="brightness" min="1" max="255" value="{brightness}"></label>
<label class="inline-field"><span>RGB color</span><input type="color" name="rgb" value="{color}"></label>
<label>White channel<input type="range" name="white" min="0" max="255" value="{w}"></label>
<button>Apply changes</button>
</form></div>"#
        ),
    )
}

pub(crate) fn settings_page(settings: &Settings, ip: Ipv4Addr, message: &str) -> String {
    let ssid = settings.wifi.as_ref().map_or("", |wifi| wifi.ssid.as_str());
    let temperature = settings
        .white_temperature_kelvin
        .map_or_else(String::new, |kelvin| kelvin.to_string());
    let led_count = settings.led_count;
    let current = settings.current_limit_ma;
    let pixel_current = settings.pixel_current_ma;
    let fast_checked = if settings.animation_80_fps {
        " checked"
    } else {
        ""
    };
    let alexa_name = escape(&settings.alexa_name);
    let wifi = wifi_form("Change network", ssid);
    let message = feedback(message);
    layout(
        View::Settings,
        &format!(
            r#"<div class="page-title"><h1>Settings</h1><div class="address"><span>Controller IP</span> <code>{ip}</code></div></div>
{message}<div class="settings-grid"><div class="settings-column">
<section class="panel settings-card">
<h2>LED strip</h2>
<form class="setting-row" data-setting action="/settings/leds" method="post"><label>LED count
<input type="number" name="led_count" min="1" max="{MAX_PIXELS}" step="1" value="{led_count}" required></label>
<button class="secondary">Save LED count</button></form>
<form class="setting-row" data-setting action="/settings/frame-rate" method="post"><div>
<label class="inline-field"><span>80 FPS animation</span><input class="switch" type="checkbox" name="animation_80_fps" value="1" aria-describedby="frame-rate-help"{fast_checked}></label>
<p class="hint" id="frame-rate-help">Enables 12-bit color processing and spatial dithering on strips up to {MAX_80_FPS_PIXELS} LEDs. Longer strips use 60 FPS and 8-bit color.</p>
</div><button class="secondary">Save frame rate</button></form>
<form class="setting-row" data-setting action="/settings/current-limit" method="post"><label>Current limit (mA)
<input type="number" name="current_limit_ma" min="1" max="{MAX_CURRENT_LIMIT_MA}" step="1" value="{current}" required></label>
<button class="secondary">Save current limit</button></form>
<form class="setting-row" data-setting action="/settings/pixel-current" method="post"><div><label>Pixel current at full RGBW (mA)
<input type="number" name="pixel_current_ma" min="1" max="{MAX_PIXEL_CURRENT_MA}" step="1" value="{pixel_current}" aria-describedby="pixel-current-help" required></label>
<p class="hint" id="pixel-current-help">Use the active draw of one addressable pixel with all four channels at full output. Idle current is estimated separately.</p></div>
<button class="secondary">Save pixel current</button></form>
<form class="stack" data-setting action="/settings/white-temperature" method="post"><label>White LED temperature (K)
<input type="number" name="white_temperature_kelvin" min="{MIN_WHITE_KELVIN}" max="{MAX_WHITE_KELVIN}" step="1" value="{temperature}" aria-describedby="white-temperature-help"></label>
<p class="hint" id="white-temperature-help">Use the strip’s white LED rating for Alexa’s warm and cool white commands. Leave blank for the default mix.</p>
<button class="secondary">Save white LED temperature</button></form>
</section>
<section class="panel settings-card">
<h2>Alexa</h2><form class="stack" data-setting action="/settings/name" method="post"><label>Device name
<input name="name" value="{alexa_name}" required maxlength="32"></label><button class="secondary">Save name</button></form>
</section></div><div class="settings-column">
<section class="panel settings-card">
<h2>Wi-Fi</h2>{wifi}</section>
<section class="panel settings-card">
<h2>Firmware update</h2><form class="stack" action="/update" method="post" enctype="multipart/form-data">
<label>Update key<input type="password" name="key" required autocomplete="off"></label>
<label>OTA firmware<input type="file" name="file" accept=".bin" required></label>
<button class="secondary">Upload firmware</button></form>
</section></div></div>"#
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_page_supports_live_updates_and_regular_form_submission() {
        let html = controls(Light::default(), "");
        assert!(html.contains("/ui.js?v="));
        assert!(html.contains("data-light method=\"post\" action=\"/light\""));
        assert!(html.contains("name=\"shown_rgb\""));
        assert!(html.contains("data-preview data-segment-on=\"true\""));
        assert!(html.contains("data-feedback hidden"));
    }

    #[test]
    fn settings_enable_live_saves_only_for_forms_that_keep_the_connection() {
        let html = settings_page(&Settings::default(), Ipv4Addr::LOCALHOST, "Settings saved.");
        assert_eq!(html.matches("data-setting action=").count(), 6);
        assert!(html.contains(r#"name="pixel_current_ma" min="1" max="1000" step="1" value="55""#));
        assert!(!html.contains("data-setting action=\"/wifi\""));
        assert!(!html.contains("data-setting action=\"/update\""));
        assert!(html.contains("data-feedback>Settings saved."));
        assert!(!setup_page("").contains("/ui.js"));
        assert!(page("<unavailable>", false).contains("&lt;unavailable&gt;"));
        assert!(uptime_page(3_600).contains("0d 01h 00m 00s"));
    }

    #[test]
    fn settings_show_the_saved_frame_rate_and_led_limit() {
        let mut settings = Settings::default();
        let checkbox = r#"name="animation_80_fps" value="1" aria-describedby="frame-rate-help""#;
        let html = settings_page(&settings, Ipv4Addr::LOCALHOST, "");
        assert!(html.contains(&format!("{checkbox}>")));
        assert!(html.contains(
            "spatial dithering on strips up to 283 LEDs. Longer strips use 60 FPS and 8-bit color."
        ));
        settings.animation_80_fps = true;
        let html = settings_page(&settings, Ipv4Addr::LOCALHOST, "");
        assert!(html.contains(&format!("{checkbox} checked>")));
    }
}
