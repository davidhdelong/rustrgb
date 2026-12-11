use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    PIXELS,
    animation::{FinePixel, PWM_SUBSTEPS},
    white_temperature,
};

pub const DEFAULT_CURRENT_LIMIT_MA: u32 = 2_000;
#[cfg(any(target_os = "none", test))]
pub const MAX_CURRENT_LIMIT_MA: u32 = 4_000;
#[cfg(any(target_os = "none", test))]
pub const MAX_PIXELS: usize = 387;
#[cfg(any(target_os = "none", test))]
pub const LEGACY_MAX_PIXELS: usize = 600;
const CONTROLLER_MA: u32 = 120;
const DEFAULT_PIXEL_CURRENT_MA: u32 = 55;
#[cfg(any(target_os = "none", test))]
pub const MAX_PIXEL_CURRENT_MA: u32 = 1_000;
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
    #[serde(default = "default_pixel_current_ma")]
    pixel_current_ma: u32,
    #[serde(default)]
    white_temperature_kelvin: Option<u16>,
    pub hue: HueColor,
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
            pixel_current_ma: default_pixel_current_ma(),
            white_temperature_kelvin: None,
            hue: HueColor::Rgb,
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
    pub fn set_pixel_current_ma(&mut self, current: u32) {
        assert!((1..=MAX_PIXEL_CURRENT_MA).contains(&current));
        self.pixel_current_ma = current;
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

    pub(crate) fn set_white_temperature_kelvin(&mut self, kelvin: Option<u16>) {
        self.white_temperature_kelvin =
            kelvin.filter(|&value| white_temperature::valid_white_kelvin(value));
    }

    pub(crate) fn white_temperature_kelvin(self) -> Option<u16> {
        self.white_temperature_kelvin
    }

    #[cfg(any(target_os = "none", test))]
    pub(crate) fn segment_on(self) -> bool {
        self.segment_on
    }

    #[cfg(any(target_os = "none", test))]
    pub(crate) fn segment_brightness(self) -> u8 {
        self.segment_brightness
    }

    pub(crate) fn effective_on(self) -> bool {
        self.on && self.segment_on
    }

    #[cfg(any(target_os = "none", test))]
    pub(crate) fn toggle_power(&mut self) {
        self.set_hue_power(!self.effective_on());
    }

    pub(crate) fn set_hue_power(&mut self, on: bool) {
        self.on = on;
        if on {
            self.segment_on = true;
        }
    }

    #[cfg(any(target_os = "none", test))]
    pub(crate) fn visible_color_and_brightness<const SUBSTEPS: u16>(
        self,
    ) -> Option<(FinePixel, u32)> {
        self.effective_on()
            .then(|| (self.output_pwm::<SUBSTEPS>(), self.effective_brightness()))
    }

    pub(crate) fn effective_brightness(self) -> u32 {
        u32::from(self.brightness) * u32::from(self.segment_brightness)
    }

    #[cfg(any(target_os = "none", test))]
    pub(crate) fn frame_channel_budget(self) -> u32 {
        self.channel_budget_numerator() / self.pixel_current_ma
    }

    pub(crate) fn frame_current_ma(self, channel_sum: u32) -> u32 {
        self.standby_ma() + (channel_sum * self.pixel_current_ma).div_ceil(COLOR_UNITS_PER_PIXEL)
    }

    fn channel_budget_numerator(self) -> u32 {
        self.current_limit_ma.saturating_sub(self.standby_ma()) * COLOR_UNITS_PER_PIXEL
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
        if shown.color[..3] != edited.color[..3] {
            color[..3].copy_from_slice(&edited.color[..3]);
        }
        if shown.color[3] != edited.color[3] {
            color[3] = edited.color[3];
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

    fn output_pwm<const SUBSTEPS: u16>(self) -> FinePixel {
        let full_scale = 255 * SUBSTEPS;
        if let (Some(native), HueColor::Temperature(mired)) =
            (self.white_temperature_kelvin(), self.hue)
        {
            return white_temperature::white_pwm(mired, native, full_scale);
        }
        let [red, green, blue, white] = self.color.map(|value| {
            (f32::from(full_scale) * power(f32::from(value) / 255.0, 2.2) + 0.5) as u16
        });
        if self.color[3] == 0 {
            // Transfer the shared RGB intensity to white in PWM space.
            let neutral = red.min(green).min(blue);
            [red - neutral, green - neutral, blue - neutral, neutral]
        } else {
            [red, green, blue, white]
        }
    }

    fn dimmed_pwm<const SUBSTEPS: u16>(self) -> FinePixel {
        let [red, green, blue, white] = self.output_pwm::<SUBSTEPS>();
        let brightness = self.effective_brightness();
        [green, red, blue, white]
            .map(|channel| ((u32::from(channel) * brightness + 32_512) / 65_025) as u16)
    }

    pub(crate) fn fine_wire_pixel(self) -> FinePixel {
        if self.effective_on() {
            self.dimmed_pwm::<PWM_SUBSTEPS>()
        } else {
            [0; 4]
        }
    }

    pub fn wire_pixel(self) -> ([u8; 4], u32) {
        let standby_ma = self.standby_ma();
        if !self.effective_on() {
            return ([0; 4], standby_ma);
        }

        let desired = self.dimmed_pwm::<1>().map(u32::from);
        let sum: u32 = desired.iter().sum();
        let coefficient = self.led_count as u32 * self.pixel_current_ma;
        let budget = self.channel_budget_numerator();
        let output = if sum * coefficient > budget {
            desired.map(|channel| channel * budget / (sum * coefficient))
        } else {
            desired
        };
        let channel_sum = output.iter().sum::<u32>() * self.led_count as u32;
        (
            output.map(|channel| channel as u8),
            self.frame_current_ma(channel_sum),
        )
    }
}

pub(crate) const fn default_current_limit_ma() -> u32 {
    DEFAULT_CURRENT_LIMIT_MA
}

pub(crate) const fn default_pixel_current_ma() -> u32 {
    DEFAULT_PIXEL_CURRENT_MA
}

pub(crate) fn byte(value: &Value) -> Option<u8> {
    u8::try_from(value.as_u64()?).ok()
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
    fn fine_gamma_and_brightness_retain_values_below_one_wire_step() {
        let mut light = Light {
            on: true,
            brightness: 255,
            color: [12, 0, 0, 0],
            ..Light::default()
        };
        assert_eq!(light.wire_pixel().0, [0; 4]);
        assert_eq!(light.fine_wire_pixel(), [0, 5, 0, 0]);
        light.brightness = 128;
        assert_eq!(light.fine_wire_pixel(), [0, 3, 0, 0]);
        light.on = false;
        assert_eq!(light.fine_wire_pixel(), [0; 4]);
    }

    #[test]
    fn white_temperature_has_no_effect_on_rgb_or_the_manual_white_channel() {
        let mut light = Light::default();
        light.set_led_count(1);
        for rgbw in [
            [255, 255, 0, 0],
            [120, 150, 190, 0],
            [200, 100, 0, 60],
            [0, 0, 0, 255],
        ] {
            light.set_white_temperature_kelvin(None);
            light
                .update_wled(&json!({"on":true,"bri":255,"seg":{"col":[rgbw]}}))
                .unwrap();
            let pixel = light.wire_pixel();
            light.set_white_temperature_kelvin(Some(3_000));
            assert_eq!(light.wire_pixel(), pixel);
        }
    }

    #[test]
    fn visible_brightness_tracks_global_and_segment_dimming() {
        let mut light = Light {
            on: true,
            ..Light::default()
        };
        let initial = light.visible_color_and_brightness::<1>();
        light.update_wled(&json!({"bri": 64})).unwrap();
        let dimmed = light.visible_color_and_brightness::<1>();
        assert_ne!(dimmed, initial);

        light.update_wled(&json!({"seg": {"bri": 96}})).unwrap();
        let segment_dimmed = light.visible_color_and_brightness::<1>();
        assert_ne!(segment_dimmed, dimmed);
        light.set_current_limit_ma(900);
        assert_eq!(light.visible_color_and_brightness::<1>(), segment_dimmed);

        light.update_wled(&json!({"on": false})).unwrap();
        light
            .update_wled(&json!({"on": false, "bri": 240}))
            .unwrap();
        assert_eq!(light.visible_color_and_brightness::<1>(), None);
    }

    #[test]
    fn dim_explicit_white_does_not_reenable_automatic_white() {
        let mut light = Light {
            on: true,
            brightness: 255,
            color: [180, 180, 180, 0],
            ..Light::default()
        };
        light.set_led_count(1);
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
    fn power_toggle_turns_on_a_disabled_segment_and_preserves_the_look() {
        let mut light = Light::default();
        light
            .update_wled(
                &json!({"on": true, "bri": 80, "seg": {"on": false, "col": [[32, 64, 128, 16]]}}),
            )
            .unwrap();
        assert!(!light.effective_on());
        light.toggle_power();
        assert!(light.effective_on());
        assert_eq!(light.brightness, 80);
        assert_eq!(light.color, [32, 64, 128, 16]);
        light.toggle_power();
        assert!(!light.effective_on());
        assert!(light.segment_on());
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
    fn automatic_white_replaces_shared_rgb_in_both_output_modes() {
        let mut light = Light {
            on: true,
            brightness: 255,
            color: [255, 128, 64, 0],
            ..Light::default()
        };
        light.set_led_count(1);
        assert_eq!(light.wire_pixel().0, [44, 243, 0, 12]);
        let [green, red, blue, white] = light.fine_wire_pixel();
        assert_eq!(blue, 0);
        assert!(white > 0);

        light.color[3] = 128;
        assert_eq!(light.wire_pixel().0, [56, 255, 12, 56]);
        assert_eq!(
            light.fine_wire_pixel()[..3],
            [green + white, red + white, white]
        );

        light.color = [255, 255, 0, 0];
        assert_eq!(light.wire_pixel().0, [255, 255, 0, 0]);

        light.color = [255, 255, 255, 0];
        assert_eq!(light.wire_pixel().0, [0, 0, 0, 255]);
        let automatic_white = light.fine_wire_pixel();
        light.color = [0, 0, 0, 255];
        assert_eq!(light.wire_pixel().0, [0, 0, 0, 255]);
        assert_eq!(light.fine_wire_pixel(), automatic_white);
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
        assert_eq!(light.led_count(), MAX_PIXELS);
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
    fn pixel_current_updates_estimates_and_limits_in_both_rendering_modes() {
        use crate::animation::{cap_frame, dither_frame};

        let mut light = Light {
            on: true,
            brightness: 255,
            color: [255; 4],
            ..Light::default()
        };
        light.set_led_count(16);
        assert_eq!(light.wire_pixel(), ([255; 4], 136 + 16 * 55));
        light.set_pixel_current_ma(80);
        assert_eq!(light.wire_pixel(), ([255; 4], 136 + 16 * 80));
        assert_eq!(light.frame_current_ma(0), 136);

        light.set_current_limit_ma(1_000);
        let budget = light.frame_channel_budget();
        assert_eq!(budget, (1_000 - 136) * COLOR_UNITS_PER_PIXEL / 80);
        let (pixel, estimated_ma) = light.wire_pixel();
        assert!(pixel[0] < 255);
        let mut standard = [[255; 4]; 16];
        let sum = cap_frame(&mut standard, budget);
        assert_eq!(light.frame_current_ma(sum), estimated_ma);
        assert_eq!(standard, [pixel; 16]);
        let sum = dither_frame(&[light.fine_wire_pixel(); 16], &mut standard, budget);
        assert!(sum <= budget);
        assert!(light.frame_current_ma(sum) <= 1_000);

        light.set_led_count(MAX_PIXELS);
        light.set_pixel_current_ma(MAX_PIXEL_CURRENT_MA);
        let (_, estimated_ma) = light.wire_pixel();
        assert!(estimated_ma <= 1_000);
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
