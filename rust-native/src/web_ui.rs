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

const SETTINGS_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="M9.7 3h4.6l.6 2.6 1.7 1 2.6-.8 2.3 4-2 1.8v2l2 1.8-2.3 4-2.6-.8-1.7 1-.6 2.4H9.7l-.6-2.4-1.7-1-2.6.8-2.3-4 2-1.8v-2l-2-1.8 2.3-4 2.6.8 1.7-1z"/><circle cx="12" cy="12" r="3"/></svg>"#;
const POWER_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true"><path d="M12 2v9m4.8-6.6a8.5 8.5 0 1 1-9.6 0"/></svg>"#;
const CHECK_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 12 4 4 8-8"/></svg>"#;
const UPTIME: &str = r#"<span class="live-uptime" hidden>Uptime <code></code></span><noscript><iframe title="Controller uptime" src="/uptime"></iframe></noscript>"#;

fn layout(view: View, body: &str) -> String {
    let current = r#" aria-current="page""#;
    let brand_current = if matches!(view, View::Light) {
        current
    } else {
        ""
    };
    let settings_current = if matches!(view, View::Settings) {
        current
    } else {
        ""
    };
    let setup = matches!(view, View::Setup);
    let name = if setup {
        escape(NAME)
    } else {
        "TV Backlight".into()
    };
    let navigation = if setup {
        String::new()
    } else {
        format!(
            r#"<nav aria-label="Controller"><a class="settings-link" href="/settings"{settings_current}>{SETTINGS_ICON}Settings</a></nav>"#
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
<a class="brand" href="/"{brand_current}>{name}</a>{navigation}
</header><main>{body}</main></div></body></html>"#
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
<style>html{{color-scheme:light}}body{{margin:0;color:#584b43;font:600 12px/24px system-ui,sans-serif;white-space:nowrap}}span{{color:#eef3f9;font-family:ui-monospace,monospace;margin-inline-start:6px}}</style>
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

struct Preset {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    percent: u8,
    rgb: &'static str,
    white: u8,
    icon: &'static str,
}

const PRESETS: [Preset; 4] = [
    Preset {
        id: "reference",
        title: "Reference",
        description: "Color-critical viewing",
        percent: 20,
        rgb: "#000000",
        white: 255,
        icon: r#"<path d="M2 12s3.8-6.5 10-6.5S22 12 22 12s-3.8 6.5-10 6.5S2 12 2 12z"/><circle cx="12" cy="12" r="2.6"/>"#,
    },
    Preset {
        id: "movie",
        title: "Movie",
        description: "Low light for films",
        percent: 12,
        rgb: "#000000",
        white: 255,
        icon: r#"<path d="M3 11h18v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zm0 0L2 6l18-4 1 5zm3-6 3 4m3-5 3 4m2-5 3 4"/>"#,
    },
    Preset {
        id: "evening",
        title: "Evening",
        description: "Warm ambient glow",
        percent: 8,
        rgb: "#914b00",
        white: 235,
        icon: r#"<path d="M21 14.5A9.5 9.5 0 0 1 9.5 3 9.5 9.5 0 1 0 21 14.5z"/>"#,
    },
    Preset {
        id: "room-light",
        title: "Room light",
        description: "Brighter between shows",
        percent: 45,
        rgb: "#000000",
        white: 255,
        icon: r#"<circle cx="12" cy="12" r="5"/><path d="M12 1.5v3m0 15v3m10.5-10.5h-3m-15 0h-3m18-7.5L17.3 6.7M6.7 17.3l-2.2 2.2m15 0-2.2-2.2M6.7 6.7 4.5 4.5"/>"#,
    },
];

fn preset_tiles() -> String {
    use core::fmt::Write as _;
    let mut tiles = String::new();
    for preset in PRESETS {
        let _ = write!(
            tiles,
            r#"<button class="preset" type="button" data-preset="{id}" data-title="{title}" data-percent="{percent}" data-rgbw="{rgb},{white}" aria-pressed="false"><svg class="preset-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{icon}</svg><span class="preset-check" aria-hidden="true">{CHECK_ICON}</span><strong>{title}</strong><span>{description}</span></button>"#,
            id = preset.id,
            title = preset.title,
            description = preset.description,
            percent = preset.percent,
            rgb = preset.rgb,
            white = preset.white,
            icon = preset.icon,
        );
    }
    tiles
}

pub(crate) fn controls(light: Light, message: &str) -> String {
    let [r, g, b, w] = light.color;
    let on = u8::from(light.on);
    let brightness = light.brightness;
    let brightness_percent = (u16::from(brightness) * 100 + 127) / 255;
    let color = format!("#{r:02X}{g:02X}{b:02X}");
    let segment_on = light.segment_on();
    let segment_brightness = light.segment_brightness();
    let effective_on = light.effective_on();
    let state = if effective_on { "On" } else { "Off" };
    let (glow, opacity) = {
        // Treat the white emitter as neutral in the initial, pre-script preview.
        let rgb = [r, g, b].map(|channel| channel.saturating_add(w));
        let strength = u32::from(*rgb.iter().max().unwrap_or(&0)) * light.effective_brightness();
        let opacity = if effective_on {
            strength * 100 / 16_581_375
        } else {
            0
        };
        (format!("{}, {}, {}", rgb[0], rgb[1], rgb[2]), opacity)
    };
    let message = feedback(message);
    let presets = preset_tiles();
    let power_action = if effective_on {
        "Turn backlight off"
    } else {
        "Turn backlight on"
    };
    let version = env!("CARGO_PKG_VERSION");
    layout(
        View::Light,
        &format!(
            r#"{message}<form class="dashboard" data-light method="post" action="/light">
<input type="hidden" name="shown_on" value="{on}">
<input type="hidden" name="shown_brightness" value="{brightness}">
<input type="hidden" name="shown_rgb" value="{color}">
<input type="hidden" name="shown_white" value="{w}">
<input type="hidden" name="on" value="{on}">
<section class="scene" data-preview data-segment-on="{segment_on}" data-segment-brightness="{segment_brightness}" style="--glow-rgb:{glow};--glow-opacity:{opacity}%;--room-image:url('/room.webp?v={version}')">
<div class="screen-wrap" aria-hidden="true"><div class="screen"></div></div>
<div class="scene-copy"><h1>TV bias lighting</h1><p class="scene-status"><span data-active-preset>Custom</span><span aria-hidden="true"> · </span><span data-power>{state}</span></p>
<button class="power" type="submit" name="toggle_power" value="1" data-power-button aria-label="{power_action}" aria-pressed="{effective_on}">{POWER_ICON}</button></div>
</section>
<div class="brightness-row"><label for="brightness">Brightness</label><input id="brightness" type="range" name="brightness" min="1" max="255" value="{brightness}" aria-valuetext="{brightness_percent}%"><output for="brightness" data-brightness>{brightness_percent}%</output></div>
<section class="presets" data-presets aria-labelledby="preset-title" hidden><h2 id="preset-title">Presets</h2><div class="preset-grid">{presets}</div></section>
<details class="fine-tune" data-fine-tune open><summary>Fine-tune</summary><div class="fine-fields">
<div class="fine-row"><label for="rgb">RGB color</label><div class="color-field"><input id="rgb" type="color" name="rgb" value="{color}"><output for="rgb" data-rgb>{color}</output></div></div>
<div class="fine-row"><label for="white">White channel</label><div class="white-field"><input id="white" type="range" name="white" min="0" max="255" value="{w}" aria-valuetext="{w} out of 255"><output for="white" data-white>{w} / 255</output></div></div>
</div></details>
<button class="apply" type="submit" data-apply>Apply changes</button>
</form>"#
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
    let capture_checked = if settings.capture_enabled {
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
            r#"<div class="page-title"><h1>Settings</h1><div class="device-meta">{UPTIME}<div class="address"><span>Controller IP</span> <code>{ip}</code></div></div></div>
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
<form class="setting-row" data-setting action="/settings/capture" method="post"><div>
<label class="inline-field"><span>Camera capture</span><input class="switch" type="checkbox" name="capture_enabled" value="1" aria-describedby="capture-help"{capture_checked}></label>
<p class="hint" id="capture-help">Accept live colors from the laptop on your local network. The normal light settings resume when capture stops.</p>
</div><button class="secondary">Save capture setting</button></form>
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
        assert_eq!(html.matches("data-setting action=").count(), 7);
        assert!(html.contains(r#"name="pixel_current_ma" min="1" max="1000" step="1" value="55""#));
        assert!(html.contains("data-setting action=\"/settings/capture\""));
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
