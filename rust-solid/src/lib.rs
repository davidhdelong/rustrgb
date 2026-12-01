#![cfg(test)]

extern crate alloc;

#[path = "../../rust-native/src/animation.rs"]
mod animation;
#[path = "../../rust-native/src/capture.rs"]
mod capture;
#[path = "../../rust-native/src/http_origin.rs"]
mod http_origin;
#[path = "../../rust-native/src/hue.rs"]
pub mod hue;
#[path = "../../rust-native/src/light.rs"]
pub mod light;
#[path = "../../rust-native/src/ota_metadata.rs"]
mod ota_metadata;
#[path = "../../rust-native/src/settings.rs"]
mod settings;

#[path = "../../rust-native/src/web_ui.rs"]
mod web_ui;
#[path = "../../rust-native/src/white_temperature.rs"]
mod white_temperature;

const NAME: &str = "WLED Solid";
const PIXELS: usize = 270;
