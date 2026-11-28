use crate::light::{power, rounded_byte};

pub const MIN_WHITE_KELVIN: u16 = 2_400;
pub const MAX_WHITE_KELVIN: u16 = 10_000;

pub(crate) fn valid_white_kelvin(kelvin: u16) -> bool {
    (MIN_WHITE_KELVIN..=MAX_WHITE_KELVIN).contains(&kelvin)
}

pub(crate) fn kelvin_from_mired(mired: u16) -> u16 {
    (1_000_000 / u32::from(mired.max(1))).min(u32::from(MAX_WHITE_KELVIN)) as u16
}

// Linear sRGB to CIE XYZ (D65).
const SRGB_TO_XYZ: [[f32; 3]; 3] = [
    [0.412_391, 0.357_584, 0.180_481],
    [0.212_639, 0.715_169, 0.072_192],
    [0.019_331, 0.119_195, 0.950_532],
];

// Typical SK6812 full-drive RGB in CIE XYZ. The model uses the datasheet's dominant
// wavelengths (625, 523, 468 nm) and mid-bin luminous intensities (400, 1250, 300 mcd).
// XYZ is scaled so a Y of 1 represents 1000 mcd. See the firmware README for sources.
const XYZ_TO_SK6812: [[f32; 3]; 3] = [
    [1.118_183, -0.117_402, -0.168_645],
    [-0.359_646, 0.841_862, 0.005_838],
    [0.007_616, -0.017_890, 0.200_537],
];
const SK6812_TO_XYZ: [[f32; 3]; 3] = [
    [0.936_324, 0.147_217, 0.783_132],
    [0.4, 1.25, 0.3],
    [0.000_125, 0.105_923, 4.983_625],
];
const WHITE_LUMINANCE: f32 = 4.15;

pub(crate) fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        power((value + 0.055) / 1.055, 2.4)
    }
}

pub(crate) fn render_rgb([r, g, b]: [u8; 3], explicit_white: u8, white_kelvin: u16) -> [u8; 4] {
    let linear = [r, g, b].map(srgb_to_linear);
    let peak = peak(linear);
    let rgb = fit_peak(sk6812(multiply(SRGB_TO_XYZ, linear)), peak);
    if explicit_white > 0 {
        return to_bytes(rgb, power(f32::from(explicit_white) / 255.0, 2.2));
    }
    let neutral = linear[0].min(linear[1]).min(linear[2]);
    mix_white(
        rgb,
        white_kelvin,
        if peak > 0.0 { neutral / peak } else { 0.0 },
    )
}

pub(crate) fn render_xy(xy: [f32; 2], white_kelvin: u16) -> [u8; 4] {
    let rgb = fit_peak(sk6812(xy_to_xyz(xy, 1.0)), 1.0);
    let neutral = rgb[0].min(rgb[1]).min(rgb[2]);
    mix_white(rgb, white_kelvin, neutral)
}

pub(crate) fn render_temperature(kelvin: u16, white_kelvin: u16) -> [u8; 4] {
    let rgb = sk6812(xy_to_xyz(temperature_xy(kelvin), WHITE_LUMINANCE));
    mix_white(rgb, white_kelvin, 1.0)
}

pub(crate) fn rgb_xy([r, g, b, w]: [u8; 4], white_kelvin: u16) -> [f32; 2] {
    let xyz = if w == 0 {
        multiply(SRGB_TO_XYZ, [r, g, b].map(srgb_to_linear))
    } else {
        let [r, g, b, white] =
            render_rgb([r, g, b], w, white_kelvin).map(|value| f32::from(value) / 255.0);
        let rgb = multiply(SK6812_TO_XYZ, [r, g, b]);
        let white = xy_to_xyz(temperature_xy(white_kelvin), WHITE_LUMINANCE * white);
        core::array::from_fn(|i| rgb[i] + white[i])
    };
    xyz_to_xy(xyz)
}

fn xyz_to_xy([x, y, z]: [f32; 3]) -> [f32; 2] {
    let sum = x + y + z;
    if sum > 0.0 {
        [x / sum, y / sum]
    } else {
        [0.3127, 0.3290]
    }
}

fn mix_white(rgb: [f32; 3], white_kelvin: u16, fraction: f32) -> [u8; 4] {
    let weights = sk6812(xy_to_xyz(temperature_xy(white_kelvin), WHITE_LUMINANCE));
    // Replace only the RGB contribution that this particular white emitter can supply.
    let white = rgb
        .iter()
        .zip(weights)
        .fold(1.0f32, |limit, (drive, weight)| limit.min(drive / weight))
        * fraction;
    let residual = core::array::from_fn(|i| (rgb[i] - white * weights[i]).max(0.0));
    to_bytes(residual, white)
}

fn to_bytes(rgb: [f32; 3], white: f32) -> [u8; 4] {
    let scale = peak(rgb).max(white).max(1.0);
    [rgb[0], rgb[1], rgb[2], white].map(|value| rounded_byte(value * 255.0 / scale))
}

fn fit_peak(rgb: [f32; 3], target: f32) -> [f32; 3] {
    let peak = peak(rgb);
    if peak > 0.0 {
        rgb.map(|drive| drive * target / peak)
    } else {
        rgb
    }
}

fn peak([r, g, b]: [f32; 3]) -> f32 {
    r.max(g).max(b)
}

fn sk6812(xyz: [f32; 3]) -> [f32; 3] {
    multiply(XYZ_TO_SK6812, xyz).map(|value| value.max(0.0))
}

fn multiply(matrix: [[f32; 3]; 3], [x, y, z]: [f32; 3]) -> [f32; 3] {
    matrix.map(|[a, b, c]| a * x + b * y + c * z)
}

fn xy_to_xyz([x, y]: [f32; 2], luminance: f32) -> [f32; 3] {
    let scale = luminance / y.max(0.0001);
    [x * scale, luminance, (1.0 - x - y).max(0.0) * scale]
}

pub(crate) fn temperature_xy(kelvin: u16) -> [f32; 2] {
    // Planck spectra integrated against the CIE 1931 2-degree observer, every 500 K.
    const XY: [[f32; 2]; 17] = [
        [0.526_677, 0.413_297],
        [0.476_995, 0.413_675],
        [0.436_931, 0.404_074],
        [0.405_304, 0.390_716],
        [0.380_440, 0.376_747],
        [0.360_788, 0.363_544],
        [0.345_101, 0.351_608],
        [0.332_434, 0.341_035],
        [0.322_083, 0.331_753],
        [0.313_526, 0.323_628],
        [0.306_374, 0.316_513],
        [0.300_335, 0.310_266],
        [0.295_187, 0.304_765],
        [0.290_761, 0.299_901],
        [0.286_926, 0.295_583],
        [0.283_577, 0.291_734],
        [0.280_634, 0.288_288],
    ];
    let offset = kelvin.clamp(2_000, MAX_WHITE_KELVIN) - 2_000;
    let low = usize::from(offset / 500).min(XY.len() - 2);
    let fraction = f32::from(offset - low as u16 * 500) / 500.0;
    core::array::from_fn(|i| XY[low][i] + (XY[low + 1][i] - XY[low][i]) * fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xy_error(a: [f32; 2], b: [f32; 2]) -> f32 {
        (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
    }

    #[test]
    fn models_yellow_and_orange_closer_to_the_requested_chromaticity() {
        for [r, g, b] in [[255, 255, 0], [255, 128, 0]] {
            let requested = rgb_xy([r, g, b, 0], 4_000);
            let [red, green, blue, white] = render_rgb([r, g, b], 0, 4_000);
            assert_eq!(white, 0);
            let adjusted = xyz_to_xy(multiply(SK6812_TO_XYZ, [red, green, blue].map(f32::from)));
            let legacy = xyz_to_xy(multiply(
                SK6812_TO_XYZ,
                [r, g, b].map(|value| power(f32::from(value) / 255.0, 2.2)),
            ));
            assert!(xy_error(adjusted, requested) < xy_error(legacy, requested) / 20.0);
        }
    }

    #[test]
    fn preserves_chromaticity_when_replacing_neutral_rgb_with_white() {
        let input = [190, 175, 160];
        let requested = rgb_xy([input[0], input[1], input[2], 0], 4_000);
        for kelvin in [MIN_WHITE_KELVIN, 3_000, 4_000, 6_500, MAX_WHITE_KELVIN] {
            let [r, g, b, w] = render_rgb(input, 0, kelvin).map(f32::from);
            assert!(w > 0.0);
            let rgb = multiply(SK6812_TO_XYZ, [r, g, b]);
            let white = xy_to_xyz(temperature_xy(kelvin), WHITE_LUMINANCE * w);
            let expected = xyz_to_xy(core::array::from_fn(|i| rgb[i] + white[i]));
            assert!(xy_error(expected, requested) < 0.00015);
        }
    }

    #[test]
    fn temperature_uses_the_dedicated_white_channel_when_it_matches() {
        for kelvin in [MIN_WHITE_KELVIN, 3_000, 4_000, 6_500, MAX_WHITE_KELVIN] {
            assert_eq!(render_temperature(kelvin, kelvin), [0, 0, 0, 255]);
            assert_eq!(render_rgb([0, 0, 0], 255, kelvin), [0, 0, 0, 255]);
            assert_eq!(render_rgb([0, 0, 0], 0, kelvin), [0; 4]);
        }
        assert_ne!(
            render_temperature(3_000, 6_500),
            render_temperature(3_000, 3_000)
        );
    }
}
