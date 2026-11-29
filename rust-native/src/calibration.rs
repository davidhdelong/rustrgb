use serde::{Deserialize, Serialize};

use crate::light::{power, rounded_byte};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorCalibration {
    MeasuredWarm,
    FullRgb,
    #[default]
    #[serde(other)]
    Off,
}

// Estimated SK6812 primaries at 625, 523 and 468 nm. The relative intensities
// (350, 1050 and 225 mcd) average the midpoints of the Normand and BTF tables.
// See README for the source tables and CIE observer used to derive both matrices.
const XYZ_TO_LED: [[f32; 3]; 3] = [
    [1.277_924, -0.134_174, -0.192_737],
    [-0.428_151, 1.002_217, 0.006_949],
    [0.010_155, -0.023_853, 0.267_383],
];
const LINEAR_SRGB_TO_LED: [[f32; 3]; 3] = [
    [0.494_748, 0.338_035, 0.037_751],
    [0.036_679, 0.564_483, 0.001_685],
    [0.004_284, 0.018_443, 0.254_267],
];
const XYZ_TO_LINEAR_SRGB: [[f32; 3]; 3] = [
    [3.240_970, -1.537_383, -0.498_611],
    [-0.969_244, 1.875_968, 0.041_555],
    [0.055_630, -0.203_977, 1.056_972],
];
// Normalize once against the maximum possible drive for any sRGB color.
const SRGB_MAX_DRIVE: f32 = 0.870_534;

pub(crate) fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        power((value + 0.055) / 1.055, 2.4)
    }
}

pub(crate) fn srgb_pwm(rgb: [u8; 3]) -> [u8; 3] {
    let drive = multiply(LINEAR_SRGB_TO_LED, rgb.map(srgb_to_linear));
    drive.map(|value| rounded_byte(255.0 * value / SRGB_MAX_DRIVE))
}

pub(crate) fn xy_pwm([x, y]: [f32; 2]) -> [u8; 3] {
    // Hue xy omits luminance. Match the RGB profile at the peak of the sRGB gamut
    // and limit the drive proportionally if the requested color extends beyond it.
    let xyz = [x, y, (1.0 - x - y).max(0.0)];
    let drive = multiply(XYZ_TO_LED, xyz);
    let srgb = multiply(XYZ_TO_LINEAR_SRGB, xyz);
    let nominal = srgb[0].max(srgb[1]).max(srgb[2]) * SRGB_MAX_DRIVE;
    let scale = nominal.max(drive[0]).max(drive[1]).max(drive[2]);
    if scale > 0.0 {
        drive.map(|value| rounded_byte(255.0 * value.max(0.0) / scale))
    } else {
        [0; 3]
    }
}

fn multiply(matrix: [[f32; 3]; 3], [x, y, z]: [f32; 3]) -> [f32; 3] {
    matrix.map(|[a, b, c]| a * x + b * y + c * z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_profile_maps_primaries_and_secondary_colors() {
        assert_eq!(srgb_pwm([0, 0, 0]), [0, 0, 0]);
        assert_eq!(srgb_pwm([255, 0, 0]), [145, 11, 1]);
        assert_eq!(srgb_pwm([0, 255, 0]), [99, 165, 5]);
        assert_eq!(srgb_pwm([0, 0, 255]), [11, 0, 74]);
        assert_eq!(srgb_pwm([255, 255, 0]), [244, 176, 7]);
        assert_eq!(srgb_pwm([255, 0, 255]), [156, 11, 76]);
        assert_eq!(srgb_pwm([0, 255, 255]), [110, 166, 80]);
        assert_eq!(srgb_pwm([255, 255, 255]), [255, 177, 81]);
    }

    #[test]
    fn hue_chromaticity_maps_toward_the_target_and_clips_out_of_gamut_drive() {
        assert_eq!(xy_pwm([0.419_306, 0.505_257]), [244, 176, 7]);
        assert_eq!(xy_pwm([0.0, 1.0])[0], 0);
    }
}
