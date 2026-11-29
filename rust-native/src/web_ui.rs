use alloc::{
    format,
    string::{String, ToString},
};
use core::net::Ipv4Addr;

use crate::{
    NAME,
    light::{Light, MAX_CURRENT_LIMIT_MA, MAX_PIXELS},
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
            "<iframe title=\"Controller uptime\" src=\"/uptime\"></iframe>",
        )
    };
    let version = env!("CARGO_PKG_VERSION");
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{name}</title><link rel="stylesheet" href="/ui.css?v={version}"></head>
<body><div class="shell"><header class="topbar">
<a class="brand" href="/"><span class="brand-mark" aria-hidden="true"></span><span>{name}</span></a>{uptime}
</header>{navigation}<main>{body}</main></div></body></html>"#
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
    let color = format!("#{r:02X}{g:02X}{b:02X}");
    let state = if light.effective_on() { "On" } else { "Off" };
    let preview_color = if !light.effective_on() {
        "#252c3a"
    } else if [r, g, b] == [0, 0, 0] && w > 0 {
        "#eff4ff"
    } else {
        color.as_str()
    };
    let message = notice(message);
    layout(
        View::Light,
        &format!(
            r#"<div class="page-title"><h1>Lighting</h1></div>{message}
<div class="light-grid">
<section class="scene panel" aria-label="Current light state" style="--preview:{preview_color}">
<div class="scene-header"><h2>Current light</h2><span class="state"><i aria-hidden="true"></i>{state}</span></div>
<div class="scene-display" aria-hidden="true"><div class="screen"></div></div>
<div class="scene-footer"><span class="swatch" style="--swatch:{color}" aria-hidden="true"></span><code>{color}</code><span class="muted">White {w}/255</span></div>
</section>
<form class="panel controls stack" method="post" action="/light">
<input type="hidden" name="shown_on" value="{on}">
<input type="hidden" name="shown_brightness" value="{brightness}">
<input type="hidden" name="shown_rgb" value="{color}">
<input type="hidden" name="shown_white" value="{w}">
<label class="inline-field"><span>Power</span><input class="switch" type="checkbox" name="on" value="1" {checked}></label>
<label>Brightness<input type="range" name="brightness" min="1" max="255" value="{brightness}"></label>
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
    let alexa_name = escape(&settings.alexa_name);
    let wifi = wifi_form("Change network", ssid);
    let message = notice(message);
    layout(
        View::Settings,
        &format!(
            r#"<div class="page-title"><h1>Settings</h1><div class="address"><span>Controller IP</span> <code>{ip}</code></div></div>
{message}<div class="settings-grid"><div class="settings-column">
<section class="panel settings-card">
<h2>LED strip</h2>
<form class="setting-row" action="/settings/leds" method="post"><label>LED count
<input type="number" name="led_count" min="1" max="{MAX_PIXELS}" step="1" value="{led_count}" required></label>
<button class="secondary">Save LED count</button></form>
<form class="setting-row" action="/settings/current-limit" method="post"><label>Current limit (mA)
<input type="number" name="current_limit_ma" min="1" max="{MAX_CURRENT_LIMIT_MA}" step="1" value="{current}" required></label>
<button class="secondary">Save current limit</button></form>
<form class="stack" action="/settings/white-temperature" method="post"><label>White LED temperature (K)
<input type="number" name="white_temperature_kelvin" min="{MIN_WHITE_KELVIN}" max="{MAX_WHITE_KELVIN}" step="1" value="{temperature}" aria-describedby="white-temperature-help"></label>
<p class="hint" id="white-temperature-help">Use the strip’s white LED rating for Alexa’s warm and cool white commands. Leave blank for the default mix.</p>
<button class="secondary">Save white LED temperature</button></form>
</section>
<section class="panel settings-card">
<h2>Alexa</h2><form class="stack" action="/settings/name" method="post"><label>Device name
<input name="name" value="{alexa_name}" required maxlength="32"></label><button class="secondary">Save name</button></form>
</section></div><div class="settings-column">
<section class="panel settings-card">
<h2>Wi-Fi</h2>{wifi}</section>
<section class="panel settings-card">
<h2>Firmware update</h2><form class="stack" action="/update" method="post" enctype="multipart/form-data">
<label>Update key<input type="password" name="key" required autocomplete="off"></label>
<label>OTA firmware<input type="file" name="file" accept=".bin" required></label>
<button class="secondary">Upload firmware</button></form>
</section></div>"#
        ),
    )
}
