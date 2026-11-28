extern crate alloc;

pub mod hue;
pub mod light;

#[cfg(test)]
#[path = "../../rust-native/src/animation.rs"]
mod animation;

pub const NAME: &str = "WLED Solid";
pub const PIXELS: usize = 270;
