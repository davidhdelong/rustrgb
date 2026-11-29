pub const MIN_WHITE_KELVIN: u16 = 2_400;
pub const MAX_WHITE_KELVIN: u16 = 10_000;

pub(crate) fn valid_white_kelvin(kelvin: u16) -> bool {
    (MIN_WHITE_KELVIN..=MAX_WHITE_KELVIN).contains(&kelvin)
}

pub(crate) fn kelvin_from_mired(mired: u16) -> u16 {
    let mired = u32::from(mired.max(1));
    ((1_000_000 + mired / 2) / mired).min(u32::from(MAX_WHITE_KELVIN)) as u16
}

pub(crate) fn mired_from_kelvin(kelvin: u16) -> u16 {
    let kelvin = u32::from(kelvin);
    ((1_000_000 + kelvin / 2) / kelvin) as u16
}

// Approximate native emitter levels are used only to mix requested white temperatures.
const XYZ_TO_LED: [[f32; 3]; 3] = [
    [1.277_924, -0.134_174, -0.192_737],
    [-0.428_151, 1.002_217, 0.006_949],
    [0.010_155, -0.023_853, 0.267_383],
];
const WHITE_LUMINANCE: f32 = 3.0;

pub(crate) fn white_pwm(mired: u16, native_kelvin: u16, full_scale: u16) -> [u16; 4] {
    if mired == mired_from_kelvin(native_kelvin) {
        return [0, 0, 0, full_scale];
    }
    let rgb = equivalent_rgb(kelvin_from_mired(mired));
    let native = equivalent_rgb(native_kelvin);
    let white = rgb
        .iter()
        .zip(native)
        .filter(|(_, weight)| *weight > 0.0)
        .fold(1.0f32, |limit, (value, weight)| limit.min(value / weight));
    let [r, g, b] = core::array::from_fn(|i| (rgb[i] - white * native[i]).max(0.0));
    let scale = r.max(g).max(b).max(white).max(1.0);
    [r, g, b, white].map(|value| (value * f32::from(full_scale) / scale + 0.5) as u16)
}

fn equivalent_rgb(kelvin: u16) -> [f32; 3] {
    let [x, y] = temperature_xy(kelvin);
    let scale = WHITE_LUMINANCE / y;
    let [x, y, z] = [x * scale, WHITE_LUMINANCE, (1.0 - x - y) * scale];
    XYZ_TO_LED.map(|[a, b, c]| (a * x + b * y + c * z).max(0.0))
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

    #[test]
    fn native_white_uses_only_the_white_emitter() {
        for kelvin in [2_400, 2_700, 3_000, 4_000, 6_500, 10_000] {
            assert_eq!(
                white_pwm(mired_from_kelvin(kelvin), kelvin, 255),
                [0, 0, 0, 255]
            );
        }
    }

    #[test]
    fn non_native_requests_mix_rgb_with_white_in_the_expected_direction() {
        let [red, _, blue, warm_white] = white_pwm(333, 6_500, 255);
        assert!(red > blue && warm_white > 0);
        let [red, _, blue, cool_white] = white_pwm(154, 3_000, 255);
        assert!(blue > red && cool_white > 0);
    }
}
