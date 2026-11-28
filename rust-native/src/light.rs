use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{PIXELS, color};

pub const DEFAULT_CURRENT_LIMIT_MA: u32 = 2_000;
#[cfg(any(target_os = "none", test))]
pub const MAX_CURRENT_LIMIT_MA: u32 = 4_000;
#[cfg(any(target_os = "none", test))]
pub const MAX_PIXELS: usize = 600;
const CONTROLLER_MA: u32 = 120;
const FULL_PIXEL_MA: u32 = 55;
const COLOR_UNITS_PER_PIXEL: u32 = 4 * 255;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Light {
    pub on: bool,
    pub brightness: u8,
    pub color: [u8; 4],
    segment_on: bool,
    segment_brightness: u8,
    led_count: usize,
    #[serde(default = "default_current_limit_ma")]
    current_limit_ma: u32,
    pub hue: HueColor,
    #[serde(default)]
    white_temperature_kelvin: Option<u16>,
}

pub struct LightControls {
    pub on: bool,
    pub brightness: u8,
    pub color: [u8; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum HueColor {
    Rgb,
    Temperature(u16),
    Hs { hue: u16, sat: u8 },
    Xy([f32; 2]),
}

impl Default for Light {
    fn default() -> Self {
        Self {
            on: false,
            brightness: 128,
            color: [0, 0, 0, 255],
            segment_on: true,
            segment_brightness: 255,
            led_count: PIXELS,
            current_limit_ma: default_current_limit_ma(),
            hue: HueColor::Rgb,
            white_temperature_kelvin: None,
        }
    }
}

impl Light {
    #[cfg(any(target_os = "none", test))]
    pub fn current_limit_ma(&self) -> u32 {
        self.current_limit_ma
    }

    #[cfg(any(target_os = "none", test))]
    pub fn set_current_limit_ma(&mut self, limit: u32) {
        assert!((1..=MAX_CURRENT_LIMIT_MA).contains(&limit));
        self.current_limit_ma = limit;
    }

    #[cfg(any(target_os = "none", test))]
    pub fn led_count(&self) -> usize {
        self.led_count
    }

    #[cfg(any(target_os = "none", test))]
    pub fn set_led_count(&mut self, count: usize) {
        assert!((1..=MAX_PIXELS).contains(&count));
        self.led_count = count;
    }

    pub fn set_white_temperature_kelvin(&mut self, kelvin: Option<u16>) {
        self.white_temperature_kelvin = kelvin.filter(|&value| color::valid_white_kelvin(value));
    }

    pub fn white_temperature_kelvin(self) -> Option<u16> {
        self.white_temperature_kelvin
    }

    #[cfg(target_os = "none")]
    pub(crate) fn visible_color(self) -> Option<([u8; 4], HueColor, Option<u16>)> {
        (self.on && self.segment_on).then_some((
            self.color,
            self.hue,
            self.white_temperature_kelvin,
        ))
    }

    #[cfg(target_os = "none")]
    pub(crate) fn frame_channel_budget(self) -> u32 {
        self.current_limit_ma.saturating_sub(self.standby_ma()) * COLOR_UNITS_PER_PIXEL
            / FULL_PIXEL_MA
    }

    #[cfg(target_os = "none")]
    pub(crate) fn frame_current_ma(self, channel_sum: u32) -> u32 {
        self.standby_ma() + (channel_sum * FULL_PIXEL_MA).div_ceil(COLOR_UNITS_PER_PIXEL)
    }

    fn standby_ma(self) -> u32 {
        self.led_count as u32 + CONTROLLER_MA
    }

    pub fn wled(self) -> Value {
        #[cfg(target_os = "none")]
        let transition = crate::animation::DURATION_MS / 100;
        #[cfg(not(target_os = "none"))]
        let transition = 0;
        json!({
            "on": self.on, "bri": self.brightness, "transition": transition,
            "ps": -1, "pl": -1, "mainseg": 0,
            "seg": [{
                "id": 0, "start": 0, "stop": self.led_count, "len": self.led_count,
                "grp": 1, "spc": 0, "of": 0, "on": self.segment_on, "bri": self.segment_brightness,
                "col": [self.color, [0, 0, 0, 0], [0, 0, 0, 0]],
                "lc": 3, "fx": 0, "pal": 0, "sel": true, "rev": false, "mi": false
            }]
        })
    }

    pub fn apply_controls(&mut self, shown: LightControls, edited: LightControls) {
        if shown.on != edited.on {
            self.on = edited.on;
        }
        if shown.brightness != edited.brightness {
            self.brightness = edited.brightness;
        }
        let mut color = self.color;
        let rgb_changed = shown.color[..3] != edited.color[..3];
        if rgb_changed {
            color[..3].copy_from_slice(&edited.color[..3]);
        }
        if shown.color[3] != edited.color[3] {
            color[3] = edited.color[3];
        } else if rgb_changed
            && self.white_temperature_kelvin.is_some()
            && color[3] == shown.color[3]
        {
            // Start a new RGB color with automatic white unless the user edited White.
            color[3] = 0;
        }
        if color != self.color {
            self.set_color(color);
        }
    }

    fn set_color(&mut self, rgbw: [u8; 4]) {
        self.hue = HueColor::Rgb;
        self.color = rgbw;
    }

    pub fn update_wled(&mut self, body: &Value) -> Result<(), &'static str> {
        let object = body.as_object().ok_or("Expected a JSON object")?;
        let mut next = *self;
        if let Some(brightness) = object.get("bri") {
            let brightness = byte(brightness).ok_or("Brightness must be between 0 and 255")?;
            next.on = brightness > 0;
            if next.on {
                next.brightness = brightness;
            }
        }
        if let Some(power) = object.get("on") {
            next.on = match power {
                Value::Bool(on) => *on,
                Value::String(toggle) if toggle == "t" => !self.on,
                _ => return Err("Invalid on value"),
            };
        }

        if let Some(segment) = object.get("seg") {
            match segment {
                Value::Array(segments) => {
                    for segment in segments {
                        next.update_segment(segment)?;
                    }
                }
                segment => next.update_segment(segment)?,
            }
        }
        *self = next;
        Ok(())
    }

    fn update_segment(&mut self, segment: &Value) -> Result<(), &'static str> {
        let segment = segment.as_object().ok_or("Expected a segment object")?;
        if segment
            .get("id")
            .is_some_and(|value| value.as_u64() != Some(0))
        {
            return Err("Only segment 0 is available");
        }
        for (key, expected) in [
            ("fx", 0),
            ("pal", 0),
            ("start", 0),
            ("stop", self.led_count as u64),
        ] {
            if segment
                .get(key)
                .is_some_and(|value| value.as_u64() != Some(expected))
            {
                return Err("Only Solid on the full strip is available");
            }
        }
        if let Some(brightness) = segment.get("bri") {
            let brightness =
                byte(brightness).ok_or("Segment brightness must be between 0 and 255")?;
            self.segment_on = brightness > 0;
            if self.segment_on {
                self.segment_brightness = brightness;
            }
        }
        if let Some(power) = segment.get("on") {
            self.segment_on = power.as_bool().ok_or("Invalid segment on value")?;
        }
        if let Some(colors) = segment.get("col") {
            let color = colors
                .get(0)
                .and_then(Value::as_array)
                .ok_or("Expected RGB or RGBW channels")?;
            if !(3..=4).contains(&color.len()) {
                return Err("Expected three or four color channels");
            }
            let mut rgbw = [0; 4];
            for (channel, value) in rgbw.iter_mut().zip(color) {
                *channel = byte(value).ok_or("Color channels must be between 0 and 255")?;
            }
            self.set_color(rgbw);
        }
        Ok(())
    }

    pub fn wire_pixel(self) -> ([u8; 4], u32) {
        let standby_ma = self.standby_ma();
        if !self.on || !self.segment_on {
            return ([0; 4], standby_ma);
        }

        let [red, green, blue, white] = match self.white_temperature_kelvin {
            Some(native) => match self.hue {
                HueColor::Temperature(mired) => {
                    color::render_temperature(color::kelvin_from_mired(mired), native)
                }
                HueColor::Xy(xy) => color::render_xy(xy, native),
                HueColor::Rgb | HueColor::Hs { .. } => {
                    let [r, g, b, w] = self.color;
                    color::render_rgb([r, g, b], w, native)
                }
            },
            None => {
                let [r, g, b, w] = self.color.map(gamma);
                [
                    r,
                    g,
                    b,
                    if self.color[3] == 0 {
                        r.min(g).min(b)
                    } else {
                        w
                    },
                ]
            }
        };
        let brightness = u32::from(self.brightness) * u32::from(self.segment_brightness);
        let desired = [green, red, blue, white]
            .map(|channel| (u32::from(channel) * brightness + 32_512) / 65_025);
        let sum: u32 = desired.iter().sum();
        let coefficient = self.led_count as u32 * FULL_PIXEL_MA;
        let budget = self.current_limit_ma.saturating_sub(standby_ma) * COLOR_UNITS_PER_PIXEL;
        let output = if sum * coefficient > budget {
            desired.map(|channel| channel * budget / (sum * coefficient))
        } else {
            desired
        };
        let used_ma = (output.iter().sum::<u32>() * coefficient).div_ceil(COLOR_UNITS_PER_PIXEL);
        (output.map(|channel| channel as u8), standby_ma + used_ma)
    }
}

pub(crate) const fn default_current_limit_ma() -> u32 {
    DEFAULT_CURRENT_LIMIT_MA
}

pub(crate) fn byte(value: &Value) -> Option<u8> {
    u8::try_from(value.as_u64()?).ok()
}

fn gamma(value: u8) -> u8 {
    rounded_byte(255.0 * power(f32::from(value) / 255.0, 2.2))
}

pub(crate) fn rounded_byte(value: f32) -> u8 {
    (value + 0.5) as u8
}

#[cfg(target_os = "none")]
pub(crate) fn power(base: f32, exponent: f32) -> f32 {
    libm::powf(base, exponent)
}

#[cfg(not(target_os = "none"))]
pub(crate) fn power(base: f32, exponent: f32) -> f32 {
    base.powf(exponent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dim_explicit_white_does_not_reenable_automatic_white() {
        let mut light = Light::default();
        light.on = true;
        light.brightness = 255;
        light.set_led_count(1);
        light.color = [180, 180, 180, 0];
        assert_eq!(light.wire_pixel().0[3], 119);
        for (white, expected) in [(1, 0), (14, 0), (15, 1)] {
            light.color[3] = white;
            assert_eq!(light.wire_pixel().0[3], expected);
        }
    }

    #[test]
    fn stale_controls_preserve_other_changes_and_hue_metadata() {
        let mut light = Light::default();
        let bridge = crate::hue::Bridge::new([2, 0, 0, 0, 0, 1]);
        let path = "/api/client/lights/128/state";
        let original = || LightControls {
            on: true,
            brightness: 128,
            color: [30, 60, 90, 5],
        };

        bridge.update(path, &json!({"on": false, "ct": 450}), &mut light);
        let from_alexa = light;
        light.apply_controls(
            original(),
            LightControls {
                brightness: 70,
                ..original()
            },
        );
        assert_eq!(light.brightness, 70);
        assert!(!light.on);
        assert_eq!(light.color, from_alexa.color);
        assert_eq!(light.hue, HueColor::Temperature(450));

        light.apply_controls(
            original(),
            LightControls {
                color: [30, 60, 90, 120],
                ..original()
            },
        );
        assert_eq!(light.color[..3], from_alexa.color[..3]);
        assert_eq!(light.color[3], 120);
        assert_eq!(light.brightness, 70);
    }

    #[test]
    fn calibrated_color_picker_does_not_carry_full_white_into_a_new_color() {
        let mut light = Light::default();
        light.set_white_temperature_kelvin(Some(3_000));
        let shown = || LightControls {
            on: false,
            brightness: 128,
            color: [0, 0, 0, 255],
        };
        light.apply_controls(
            shown(),
            LightControls {
                color: [255, 128, 0, 255],
                ..shown()
            },
        );
        assert_eq!(light.color, [255, 128, 0, 0]);
        light.apply_controls(
            shown(),
            LightControls {
                color: [255, 128, 0, 120],
                ..shown()
            },
        );
        assert_eq!(light.color, [255, 128, 0, 120]);
        light.apply_controls(
            shown(),
            LightControls {
                color: [255, 255, 0, 255],
                ..shown()
            },
        );
        assert_eq!(light.color, [255, 255, 0, 120]);
    }

    #[test]
    fn calibrated_hue_white_uses_the_selected_strip_temperature_and_current_limit() {
        let mut light = Light::default();
        light.set_white_temperature_kelvin(Some(4_000));
        light.set_current_limit_ma(650);
        let bridge = crate::hue::Bridge::new([2, 0, 0, 0, 0, 1]);
        bridge.update(
            "/api/client/lights/128/state",
            &json!({"on": true, "ct": 250}),
            &mut light,
        );
        let (pixel, draw) = light.wire_pixel();
        assert_eq!(pixel[..3], [0; 3]);
        assert!(pixel[3] > 0);
        assert!(draw <= 650);
    }

    #[test]
    fn configured_white_boot_is_dark_and_turns_on_to_white_only() {
        let mut light = Light::default();
        assert_eq!(light.wire_pixel().0, [0; 4]);
        light.update_wled(&json!({"on": true})).unwrap();
        assert_eq!(light.wire_pixel().0, [0, 0, 0, 110]);
    }

    #[test]
    fn output_uses_grbw_and_caps_estimated_current() {
        let mut light = Light {
            on: true,
            brightness: 40,
            color: [255, 0, 0, 0],
            ..Light::default()
        };
        assert_eq!(light.wire_pixel().0, [0, 40, 0, 0]);
        light.color = [255; 4];
        light.brightness = 255;
        let (channels, draw) = light.wire_pixel();
        assert_eq!(channels, [27; 4]);
        assert!(draw <= DEFAULT_CURRENT_LIMIT_MA);
    }

    #[test]
    fn dual_white_preserves_rgb_with_automatic_or_explicit_white() {
        let mut light = Light {
            on: true,
            brightness: 32,
            color: [255, 128, 64, 0],
            ..Light::default()
        };
        assert_eq!(light.wire_pixel().0, [7, 32, 2, 2]);
        light.color[3] = 128;
        assert_eq!(light.wire_pixel().0, [7, 32, 2, 7]);
    }

    #[test]
    fn configured_count_sets_segment_bounds_and_current_budget() {
        let mut light = Light {
            on: true,
            brightness: 255,
            color: [255; 4],
            ..Light::default()
        };
        light.set_led_count(10);
        assert_eq!(light.wled()["seg"][0]["stop"], 10);
        assert_eq!(light.wled()["seg"][0]["len"], 10);
        assert!(light.update_wled(&json!({"seg": {"stop": 270}})).is_err());
        light.update_wled(&json!({"seg": {"stop": 10}})).unwrap();
        assert_eq!(light.wire_pixel(), ([255; 4], 680));

        light.set_led_count(MAX_PIXELS);
        assert_eq!(light.led_count(), 600);
        let (pixel, estimated_ma) = light.wire_pixel();
        assert!(pixel[0] < 27);
        assert!(estimated_ma <= DEFAULT_CURRENT_LIMIT_MA);
    }

    #[test]
    fn current_limit_controls_output_and_accounts_for_standby() {
        let mut light = Light {
            on: true,
            brightness: 255,
            color: [255; 4],
            ..Light::default()
        };
        assert_eq!(light.current_limit_ma(), 2_000);
        let (default_pixel, _) = light.wire_pixel();
        light.set_current_limit_ma(MAX_CURRENT_LIMIT_MA);
        let (pixel, draw) = light.wire_pixel();
        assert_eq!(light.current_limit_ma(), 4_000);
        assert!(pixel[0] > default_pixel[0] && (3_900..=4_000).contains(&draw));
        light.set_current_limit_ma(100);
        assert_eq!(light.wire_pixel(), ([0; 4], 390));
    }

    #[test]
    fn brightness_and_explicit_power_have_wled_precedence() {
        let mut light = Light::default();
        light.update_wled(&json!({"bri": 63})).unwrap();
        assert!(light.on);
        assert_eq!(light.wire_pixel().0, [0, 0, 0, 63]);
        light.update_wled(&json!({"on": false, "bri": 13})).unwrap();
        assert!(!light.on);
        assert_eq!(light.brightness, 13);
        light
            .update_wled(&json!({"on": "t", "seg": {"on": false}}))
            .unwrap();
        assert!(light.on);
        assert_eq!(light.wire_pixel().0, [0; 4]);
        assert_eq!(light.wled()["seg"][0]["on"], false);
    }

    #[test]
    fn invalid_segment_updates_leave_state_untouched() {
        let mut light = Light::default();
        assert!(
            light
                .update_wled(&json!({"on": true, "seg": [{"id":0,"col":[[255,0,0]]}, {"id":1}]}))
                .is_err()
        );
        assert_eq!(light, Light::default());
    }
}
