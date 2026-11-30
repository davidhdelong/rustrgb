use crate::light::MAX_PIXELS;

pub const DURATION_MS: u64 = 5_000;
pub const BYTES_PER_PIXEL: usize = 16;
pub const LATCH_BYTES: usize = 64;
pub const LED_SPI_KHZ: u32 = 3_200;
const FRAME_TARGET_US: u64 = 1_000_000u64.div_ceil(60);
const FAST_FRAME_TARGET_US: u64 = 1_000_000u64.div_ceil(80);
const FRAME_HEADROOM_US: u64 = 1_000;
pub const MAX_80_FPS_PIXELS: usize =
    (((FAST_FRAME_TARGET_US - FRAME_HEADROOM_US) * LED_SPI_KHZ as u64 / 8_000) as usize
        - LATCH_BYTES)
        / BYTES_PER_PIXEL;
const BLEND_MS: u32 = 600;
const SWEEP_TRAVEL_MS: u32 = DURATION_MS as u32 - BLEND_MS;
const SCALE: u32 = 1_024;
const RAINBOW_END_MS: u32 = 2_200;
const RAINBOW_EDGE_MS: u32 = 420;
const BURST_END_MS: u32 = 3_700;
const BURST_EDGE_MS: u32 = 400;

pub type Pixel = [u8; 4];
pub type FinePixel = [u16; 4];
pub const PWM_SUBSTEPS: u16 = 16;

// Ranked 1D blue-noise mask optimized offline to reduce clustering of both
// bright and dark steps. Each row contains all 16 thresholds exactly once.
#[rustfmt::skip]
const BLUE_NOISE: [u8; 288] = [
    10, 5, 15, 0, 9, 6, 12, 2, 8, 14, 4, 11, 1, 13, 7, 3,
    12, 8, 4, 15, 0, 7, 10, 3, 13, 5, 9, 1, 14, 6, 11, 2,
    9, 4, 15, 0, 10, 5, 12, 3, 7, 14, 1, 11, 6, 2, 13, 8,
    4, 11, 0, 15, 7, 3, 12, 8, 1, 14, 5, 9, 2, 13, 6, 10,
    0, 15, 8, 3, 11, 5, 13, 1, 9, 6, 14, 2, 10, 4, 12, 7,
    0, 15, 8, 3, 12, 5, 10, 1, 14, 6, 9, 2, 13, 4, 11, 7,
    0, 14, 6, 10, 2, 12, 4, 8, 15, 1, 7, 11, 3, 13, 5, 9,
    0, 14, 7, 10, 2, 13, 4, 8, 11, 1, 15, 6, 9, 3, 12, 5,
    10, 0, 14, 8, 4, 12, 2, 11, 6, 15, 1, 9, 5, 13, 3, 7,
    11, 0, 14, 4, 8, 12, 3, 7, 15, 1, 9, 5, 13, 2, 10, 6,
    12, 4, 9, 0, 15, 6, 11, 2, 8, 13, 5, 10, 1, 14, 7, 3,
    11, 5, 13, 0, 9, 6, 15, 2, 10, 4, 12, 7, 1, 14, 8, 3,
    11, 6, 0, 15, 8, 3, 12, 5, 10, 1, 14, 7, 4, 13, 2, 9,
    6, 15, 0, 11, 7, 3, 13, 5, 10, 1, 14, 8, 4, 12, 9, 2,
    15, 6, 10, 0, 12, 4, 8, 14, 2, 7, 11, 1, 13, 5, 9, 3,
    15, 7, 0, 12, 5, 9, 2, 14, 4, 10, 6, 13, 1, 8, 11, 3,
    8, 15, 4, 11, 0, 7, 13, 3, 9, 5, 14, 1, 10, 6, 12, 2,
    9, 5, 15, 0, 11, 8, 3, 13, 6, 10, 1, 14, 4, 7, 12, 2,
];

pub fn uses_80_fps(led_count: usize, enabled: bool) -> bool {
    enabled && led_count <= MAX_80_FPS_PIXELS
}

pub fn wire_time_us(bytes: usize) -> u64 {
    (bytes as u64 * 8_000).div_ceil(u64::from(LED_SPI_KHZ))
}

pub fn frame_interval_us(frame_bytes: usize, animation_80_fps: bool) -> u64 {
    let required_us = wire_time_us(frame_bytes) + FRAME_HEADROOM_US;
    if animation_80_fps && required_us <= FAST_FRAME_TARGET_US {
        FAST_FRAME_TARGET_US
    } else {
        FRAME_TARGET_US.max(required_us)
    }
}

pub struct Sweep {
    from: [Pixel; MAX_PIXELS],
    started: Option<u64>,
    power_on: bool,
    delays_ms: [u16; MAX_PIXELS.div_ceil(2)],
    max_distance: usize,
}

impl Sweep {
    pub const fn new() -> Self {
        Self {
            from: [[0; 4]; MAX_PIXELS],
            started: None,
            power_on: false,
            delays_ms: [0; MAX_PIXELS.div_ceil(2)],
            max_distance: 0,
        }
    }

    pub fn start(&mut self, displayed: &[Pixel], now_ms: u64) {
        self.from[..displayed.len()].copy_from_slice(displayed);
        let max_distance = displayed.len().saturating_sub(1) / 2;
        if max_distance != self.max_distance {
            self.max_distance = max_distance;
            if max_distance > 0 {
                // The two halves share the same delays, measured from the nearest end.
                for (distance, delay) in self.delays_ms[..=max_distance].iter_mut().enumerate() {
                    *delay = (distance as u32 * SWEEP_TRAVEL_MS / max_distance as u32) as u16;
                }
            }
        }
        self.started = Some(now_ms);
        self.power_on = false;
    }

    pub fn start_power_on(&mut self, displayed: &[Pixel], now_ms: u64) {
        self.start(displayed, now_ms);
        self.power_on = true;
    }

    pub fn can_update_power_on_target(&self, now_ms: u64) -> bool {
        self.power_on
            && self
                .started
                .is_some_and(|start| now_ms.saturating_sub(start) <= u64::from(BURST_END_MS))
    }

    pub fn cancel(&mut self) {
        self.started = None;
    }

    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    pub fn render(&mut self, now_ms: u64, target: Pixel, pixels: &mut [Pixel]) {
        self.render_samples::<1>(
            now_ms,
            target.map(u16::from),
            pixels.len(),
            |index, sample| {
                pixels[index] = sample.map(|value| value as u8);
            },
        );
    }

    pub fn render_fine(&mut self, now_ms: u64, target: FinePixel, pixels: &mut [FinePixel]) {
        self.render_samples::<PWM_SUBSTEPS>(now_ms, target, pixels.len(), |index, sample| {
            pixels[index] = sample;
        });
    }

    fn render_samples<const SUBSTEPS: u16>(
        &mut self,
        now_ms: u64,
        target: FinePixel,
        count: usize,
        mut write: impl FnMut(usize, FinePixel),
    ) {
        let elapsed = self.started.map(|start| now_ms.saturating_sub(start));
        let Some(elapsed) = elapsed.filter(|elapsed| *elapsed < DURATION_MS) else {
            self.cancel();
            for index in 0..count {
                write(index, target);
            }
            return;
        };

        let elapsed = elapsed as u32;
        if self.power_on {
            self.render_power_on::<SUBSTEPS>(elapsed, target, count, write);
            return;
        }
        let last = count.saturating_sub(1);
        for index in 0..count {
            let blend = if self.max_distance == 0 {
                smooth_blend(elapsed, DURATION_MS as u32)
            } else {
                let distance = index.min(last - index);
                smooth_blend(
                    elapsed.saturating_sub(u32::from(self.delays_ms[distance])),
                    BLEND_MS,
                )
            };
            write(
                index,
                blend_pixel(scale_pixel::<SUBSTEPS>(self.from[index]), target, blend),
            );
        }
    }

    fn render_power_on<const SUBSTEPS: u16>(
        &self,
        elapsed: u32,
        target: FinePixel,
        count: usize,
        mut write: impl FnMut(usize, FinePixel),
    ) {
        let white = [0, 0, 0, 255 * SUBSTEPS];
        if elapsed >= BURST_END_MS {
            let blend = smooth_blend(elapsed - BURST_END_MS, DURATION_MS as u32 - BURST_END_MS);
            let sample = blend_pixel(white, target, blend);
            for index in 0..count {
                write(index, sample);
            }
            return;
        }

        let last = count.saturating_sub(1);
        for index in 0..count {
            let distance = index.min(last - index);
            let position = u32::from(self.delays_ms[distance]);
            let rainbow = rainbow_pixel::<SUBSTEPS>(position);
            let sample = if elapsed < RAINBOW_END_MS {
                let start = position * (RAINBOW_END_MS - RAINBOW_EDGE_MS) / SWEEP_TRAVEL_MS;
                let blend = smooth_blend(elapsed.saturating_sub(start), RAINBOW_EDGE_MS);
                blend_pixel(scale_pixel::<SUBSTEPS>(self.from[index]), rainbow, blend)
            } else {
                let from_center = if self.max_distance == 0 {
                    0
                } else {
                    SWEEP_TRAVEL_MS - position
                };
                let travel_ms = BURST_END_MS - RAINBOW_END_MS - BURST_EDGE_MS;
                let start = RAINBOW_END_MS + from_center * travel_ms / SWEEP_TRAVEL_MS;
                let blend = smooth_blend(elapsed.saturating_sub(start), BURST_EDGE_MS);
                blend_pixel(rainbow, white, blend)
            };
            write(index, sample);
        }
    }
}

fn rainbow_pixel<const SUBSTEPS: u16>(position: u32) -> FinePixel {
    // The output buffer is in GRBW order.
    const COLORS: [Pixel; 7] = [
        [0, 165, 0, 0],
        [45, 165, 0, 0],
        [145, 150, 0, 0],
        [165, 0, 0, 0],
        [125, 0, 145, 0],
        [0, 0, 175, 0],
        [0, 120, 175, 0],
    ];
    let phase = position * (COLORS.len() - 1) as u32 * SCALE / SWEEP_TRAVEL_MS;
    let band = (phase as usize / SCALE as usize).min(COLORS.len() - 2);
    blend_pixel(
        scale_pixel::<SUBSTEPS>(COLORS[band]),
        scale_pixel::<SUBSTEPS>(COLORS[band + 1]),
        phase - band as u32 * SCALE,
    )
}

fn scale_pixel<const SUBSTEPS: u16>(pixel: Pixel) -> FinePixel {
    pixel.map(|value| u16::from(value) * SUBSTEPS)
}

fn blend_pixel(from: FinePixel, to: FinePixel, blend: u32) -> FinePixel {
    core::array::from_fn(|channel| {
        let from = u32::from(from[channel]);
        let to = u32::from(to[channel]);
        ((from * (SCALE - blend) + to * blend) / SCALE) as u16
    })
}

fn smooth_blend(elapsed: u32, duration: u32) -> u32 {
    let t = elapsed.min(duration) * SCALE / duration;
    t * t * (3 * SCALE - 2 * t) / (SCALE * SCALE)
}

pub fn cap_frame(pixels: &mut [Pixel], budget: u32) -> u32 {
    let sum = pixels
        .iter()
        .flatten()
        .map(|&value| u32::from(value))
        .sum::<u32>();
    if sum <= budget {
        return sum;
    }
    // An interrupted sweep can mix different start pixels into the same power budget.
    pixels
        .iter_mut()
        .flatten()
        .map(|value| {
            *value = (u32::from(*value) * budget / sum) as u8;
            u32::from(*value)
        })
        .sum()
}

pub fn dither_frame(samples: &[FinePixel], pixels: &mut [Pixel], budget: u32) -> u32 {
    const SCALE_BITS: u32 = 20;
    let units = u32::from(PWM_SUBSTEPS);
    let sum: u32 = samples
        .iter()
        .flatten()
        .map(|&value| u32::from(value))
        .sum();
    let fine_budget = budget.saturating_mul(units);
    let scale = if sum > fine_budget {
        ((u64::from(fine_budget) << SCALE_BITS) / u64::from(sum)) as u32
    } else {
        1 << SCALE_BITS
    };

    // Share the threshold across channels so neutral pixels round together.
    let mut round_ups = 0;
    let mut channel_sum = 0;
    for ((sample, pixel), &rank) in samples
        .iter()
        .zip(pixels.iter_mut())
        .zip(BLUE_NOISE.iter().cycle())
    {
        let offset = units - 1 - u32::from(rank);
        for (&sample, output) in sample.iter().zip(pixel) {
            let value = (u32::from(sample) * scale) >> SCALE_BITS;
            let rounded = (value + offset) / units;
            round_ups += rounded - value / units;
            *output = rounded as u8;
            channel_sum += rounded;
        }
    }

    let excess = channel_sum.saturating_sub(budget);
    if excess == 0 {
        return channel_sum;
    }

    // Floors alone always fit the budget. Spread any necessary reductions over
    // the rounded-up channels while leaving whole PWM steps untouched.
    let mut spread = round_ups / 2;
    for (&sample, output) in samples.iter().flatten().zip(pixels.iter_mut().flatten()) {
        let value = (u32::from(sample) * scale) >> SCALE_BITS;
        if u32::from(*output) * units > value {
            spread += excess;
            if spread >= round_ups {
                spread -= round_ups;
                *output -= 1;
            }
        }
    }
    budget
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_interval_targets_sixty_fps_when_the_strip_fits() {
        assert_eq!(
            frame_interval_us(270 * BYTES_PER_PIXEL + LATCH_BYTES, false),
            16_667
        );
        assert_eq!(
            frame_interval_us(387 * BYTES_PER_PIXEL + LATCH_BYTES, false),
            16_667
        );
        assert_eq!(
            frame_interval_us(600 * BYTES_PER_PIXEL + LATCH_BYTES, false),
            25_160
        );
    }

    #[test]
    fn eighty_fps_requires_room_for_the_frame_and_processing() {
        assert_eq!(MAX_80_FPS_PIXELS, 283);
        assert!(!uses_80_fps(270, false));
        assert!(uses_80_fps(283, true));
        assert!(!uses_80_fps(284, true));
        for (count, interval) in [
            (270, 12_500),
            (283, 12_500),
            (284, 16_667),
            (387, 16_667),
            (600, 25_160),
        ] {
            assert_eq!(
                frame_interval_us(count * BYTES_PER_PIXEL + LATCH_BYTES, true),
                interval
            );
        }
    }

    #[test]
    fn spatial_dither_preserves_fractional_levels_in_one_stable_frame() {
        let samples = [[1, 100 * PWM_SUBSTEPS + 4, 0, 255 * PWM_SUBSTEPS]; 16];
        let mut pixels = [[0; 4]; 16];
        let sum = dither_frame(&samples, &mut pixels, u32::MAX / 16);
        assert_eq!(sum, 1 + 1_604 + 4_080);
        assert_eq!(pixels.iter().filter(|pixel| pixel[0] == 1).count(), 1);
        assert_eq!(pixels.iter().filter(|pixel| pixel[1] == 101).count(), 4);
        assert!(pixels.iter().all(|pixel| pixel[2..] == [0, 255]));
        let mut next = [[0; 4]; 16];
        assert_eq!(dither_frame(&samples, &mut next, u32::MAX / 16), sum);
        assert_eq!(next, pixels);
    }

    #[test]
    fn blue_noise_spreads_fractional_steps_without_a_repeating_tile() {
        let mut pixels = [[0; 4]; MAX_80_FPS_PIXELS];
        for fraction in 1..PWM_SUBSTEPS {
            let samples = [[fraction; 4]; MAX_80_FPS_PIXELS];
            let sum = dither_frame(&samples, &mut pixels, u32::MAX);
            let expected = u32::from(fraction) * MAX_80_FPS_PIXELS as u32;
            assert!((sum * u32::from(PWM_SUBSTEPS)).abs_diff(expected * 4) <= 64);
            assert!(pixels.iter().all(|pixel| *pixel == [pixel[0]; 4]));
            for tile in pixels.as_chunks::<16>().0 {
                assert_eq!(
                    tile.iter().filter(|pixel| pixel[0] == 1).count(),
                    usize::from(fraction)
                );
            }
        }
        dither_frame(&[[4; 4]; MAX_80_FPS_PIXELS], &mut pixels, u32::MAX);
        let (tiles, _) = pixels.as_chunks::<16>();
        assert!(tiles[1..].iter().any(|tile| tile != &tiles[0]));
    }

    #[test]
    fn blue_noise_removes_only_round_ups_if_the_frame_exceeds_its_budget() {
        let mut samples = [[0; 4]; 48];
        let mut pixels = [[0; 4]; 48];
        for (index, sample) in samples.iter_mut().enumerate() {
            if BLUE_NOISE[index] == 0 {
                *sample = [40 * PWM_SUBSTEPS + 1; 4];
            }
        }
        assert_eq!(dither_frame(&samples, &mut pixels, 483), 483);
        for (index, pixel) in pixels.iter().enumerate() {
            if BLUE_NOISE[index] == 0 {
                assert_eq!(
                    pixel.iter().map(|&value| u32::from(value)).sum::<u32>(),
                    161
                );
                assert!(pixel.iter().all(|&value| (40..=41).contains(&value)));
            } else {
                assert_eq!(*pixel, [0; 4]);
            }
        }
    }

    #[test]
    fn dithered_animations_keep_fractional_color_and_respect_frame_budget() {
        let mut sweep = Sweep::new();
        let start = [[0; 4]; MAX_80_FPS_PIXELS];
        let target = [0, 5, 0, 0];
        let mut fine = [[0; 4]; MAX_80_FPS_PIXELS];
        let mut output = [[0; 4]; MAX_80_FPS_PIXELS];
        for power_on in [false, true] {
            if power_on {
                sweep.start_power_on(&start, 0);
            } else {
                sweep.start(&start, 0);
            }
            for now in (0..=DURATION_MS).step_by(13) {
                sweep.render_fine(now, target, &mut fine);
                assert!(dither_frame(&fine, &mut output, 9_001) <= 9_001);
            }
            sweep.render_fine(DURATION_MS, target, &mut fine);
            assert_eq!(fine, [target; MAX_80_FPS_PIXELS]);
            assert_eq!(dither_frame(&fine, &mut output, 9_001), 88);
            assert!(!sweep.is_active());
        }
    }

    #[test]
    fn changing_frame_rate_during_animation_preserves_the_five_second_duration() {
        let start = [0, 125, 0, 0];
        let target = [40, 0, 90, 10];
        let bytes = 270 * BYTES_PER_PIXEL + LATCH_BYTES;
        for power_on in [false, true] {
            let mut sweep = Sweep::new();
            let mut pixels = [start; 270];
            if power_on {
                sweep.start_power_on(&pixels, 0);
            } else {
                sweep.start(&pixels, 0);
            }

            let mut elapsed_us = 0;
            while elapsed_us < DURATION_MS * 1_000 {
                sweep.render(elapsed_us / 1_000, target, &mut pixels);
                assert!(sweep.is_active());
                let fast = (1_000_000..4_000_000).contains(&elapsed_us);
                elapsed_us += frame_interval_us(bytes, fast);
            }
            sweep.render(DURATION_MS, target, &mut pixels);
            assert_eq!(pixels, [target; 270]);
            assert!(!sweep.is_active());
        }
    }

    #[test]
    fn power_on_brings_color_in_and_white_out_before_fading_to_the_target() {
        let white = [0, 0, 0, 255];
        let target = [32, 0, 175, 20];
        let mut sweep = Sweep::new();
        for count in [5, 6] {
            let mut frame = [[0; 4]; 6];
            let frame = &mut frame[..count];
            let first_center = (count - 1) / 2;
            let last_center = count / 2;
            sweep.start_power_on(frame, 0);

            sweep.render(500, target, frame);
            assert_ne!(frame[0], [0; 4]);
            assert_eq!(frame[0], frame[count - 1]);
            assert!(
                frame[first_center..=last_center]
                    .iter()
                    .all(|pixel| *pixel == [0; 4])
            );

            sweep.render(u64::from(RAINBOW_END_MS), target, frame);
            let full_rainbow = frame.to_vec();
            assert_ne!(frame[0], frame[first_center]);
            assert!(frame.iter().all(|pixel| *pixel != [0; 4] && pixel[3] == 0));

            sweep.render(u64::from(RAINBOW_END_MS + BURST_EDGE_MS), target, frame);
            assert!(
                frame[first_center..=last_center]
                    .iter()
                    .all(|pixel| *pixel == white)
            );
            assert_eq!(frame[0], full_rainbow[0]);
            assert_eq!(frame[count - 1], full_rainbow[count - 1]);

            sweep.render(u64::from(BURST_END_MS), target, frame);
            assert!(frame.iter().all(|pixel| *pixel == white));
            sweep.render(4_350, target, frame);
            assert_eq!(frame[0], [16, 0, 87, 137]);
            assert!(frame.iter().all(|pixel| *pixel == frame[0]));
            sweep.render(DURATION_MS, target, frame);
            assert!(frame.iter().all(|pixel| *pixel == target));
            assert!(!sweep.is_active());
        }
    }

    #[test]
    fn power_on_supports_short_strips_and_can_be_interrupted_without_jumping() {
        let mut sweep = Sweep::new();
        let mut frame = [[1, 2, 3, 4]; 2];
        sweep.start_power_on(&frame, 100);
        sweep.render(100, [0; 4], &mut frame);
        assert_eq!(frame, [[1, 2, 3, 4]; 2]);
        assert!(sweep.can_update_power_on_target(3_800));
        assert!(!sweep.can_update_power_on_target(3_801));
        sweep.render(2_700, [0; 4], &mut frame);
        assert_eq!(frame, [[0, 0, 0, 255]; 2]);
        let displayed = frame;
        sweep.start(&displayed, 2_700);
        sweep.render(2_700, [0; 4], &mut frame);
        assert_eq!(frame, displayed);
        sweep.render(7_700, [0; 4], &mut frame);
        assert_eq!(frame, [[0; 4]; 2]);
    }

    #[test]
    fn blends_from_both_ends_and_reaches_the_center_at_five_seconds() {
        let mut sweep = Sweep::new();
        let mut frame = [[0; 4]; 5];
        let white = [0, 0, 0, 100];
        sweep.start(&frame, 900);
        sweep.render(1_200, white, &mut frame);
        assert_eq!(
            frame,
            [[0, 0, 0, 50], [0; 4], [0; 4], [0; 4], [0, 0, 0, 50]]
        );
        sweep.render(3_400, white, &mut frame);
        assert_eq!(frame, [white, [0, 0, 0, 50], [0; 4], [0, 0, 0, 50], white]);
        sweep.render(5_600, white, &mut frame);
        assert_eq!(frame, [white, white, [0, 0, 0, 50], white, white]);
        sweep.render(5_900, white, &mut frame);
        assert_eq!(frame, [white; 5]);
        assert!(!sweep.is_active());
    }

    #[test]
    fn retargets_from_the_displayed_frame_without_a_jump() {
        let mut sweep = Sweep::new();
        let mut frame = [[0; 4]; 6];
        sweep.start(&frame, 0);
        sweep.render(2_500, [0, 100, 0, 0], &mut frame);
        let displayed = frame;
        sweep.start(&displayed, 2_500);
        sweep.render(2_500, [0, 0, 0, 0], &mut frame);
        assert_eq!(frame, displayed);
        sweep.render(2_800, [0; 4], &mut frame);
        assert_eq!(frame[0], [0, 50, 0, 0]);
        assert_eq!(frame[0], frame[5]);
        assert_eq!(frame[2], displayed[2]);
    }

    #[test]
    fn brightness_sweeps_inward_when_dimming_and_brightening() {
        use crate::light::Light;
        use serde_json::json;

        let mut light = Light::default();
        light.set_led_count(5);
        light.update_wled(&json!({"bri": 200})).unwrap();
        let bright = light.wire_pixel().0;
        let mut frame = [bright; 5];
        let mut sweep = Sweep::new();

        let previous = light.visible_color_and_brightness::<1>();
        light.update_wled(&json!({"bri": 60})).unwrap();
        assert_ne!(light.visible_color_and_brightness::<1>(), previous);
        let dim = light.wire_pixel().0;
        sweep.start(&frame, 0);
        sweep.render(300, dim, &mut frame);
        assert!(dim[3] < frame[0][3] && frame[0][3] < bright[3]);
        assert_eq!(frame[0], frame[4]);
        assert_eq!(frame[1..4], [bright; 3]);
        sweep.render(DURATION_MS, dim, &mut frame);
        assert_eq!(frame, [dim; 5]);

        sweep.start(&frame, DURATION_MS);
        sweep.render(DURATION_MS + 300, bright, &mut frame);
        assert!(dim[3] < frame[0][3] && frame[0][3] < bright[3]);
        assert_eq!(frame[0], frame[4]);
        assert_eq!(frame[1..4], [dim; 3]);
        sweep.render(2 * DURATION_MS, bright, &mut frame);
        assert_eq!(frame, [bright; 5]);
    }

    #[test]
    fn one_pixel_uses_the_full_duration() {
        let mut sweep = Sweep::new();
        let mut frame = [[0; 4]; 1];
        sweep.start(&frame, 0);
        sweep.render(2_500, [200, 0, 0, 0], &mut frame);
        assert_eq!(frame, [[100, 0, 0, 0]]);
        sweep.render(5_000, [200, 0, 0, 0], &mut frame);
        assert_eq!(frame, [[200, 0, 0, 0]]);
    }

    #[test]
    fn cached_delays_match_original_frames_for_all_strip_lengths() {
        let from: [Pixel; MAX_PIXELS] =
            core::array::from_fn(|index| [index as u8, 255, (index / 3) as u8, 0]);
        let target = [251, 0, 17, 200];
        let mut sweep = Sweep::new();
        let mut frame = [[0; 4]; MAX_PIXELS];

        for count in (1..=MAX_PIXELS).rev() {
            let last = count - 1;
            let max_distance = (last / 2) as u64;
            sweep.start(&from[..count], 100);
            for elapsed in (0..=DURATION_MS).step_by(25) {
                sweep.render(100 + elapsed, target, &mut frame[..count]);
                for (index, &pixel) in frame[..count].iter().enumerate() {
                    let distance = index.min(last - index) as u64;
                    let delay =
                        (distance * (DURATION_MS - u64::from(BLEND_MS))).checked_div(max_distance);
                    let (local_elapsed, duration) = match delay {
                        Some(delay) => (elapsed.saturating_sub(delay), u64::from(BLEND_MS)),
                        None => (elapsed, DURATION_MS),
                    };
                    let scale = u64::from(SCALE);
                    let t = local_elapsed.min(duration) * scale / duration;
                    let blend = t * t * (3 * scale - 2 * t) / (scale * scale);
                    let expected = core::array::from_fn(|channel| {
                        let from = u64::from(from[index][channel]);
                        let to = u64::from(target[channel]);
                        ((from * (scale - blend) + to * blend) / scale) as u8
                    });
                    assert_eq!(
                        pixel, expected,
                        "count {count}, elapsed {elapsed}, pixel {index}"
                    );
                }
            }
        }
    }

    #[test]
    fn scales_an_interrupted_frame_to_its_current_budget() {
        let mut pixels = [[255, 255, 0, 0], [0, 0, 255, 255]];
        assert_eq!(cap_frame(&mut pixels, 400), 400);
        assert_eq!(pixels, [[100, 100, 0, 0], [0, 0, 100, 100]]);
        assert_eq!(cap_frame(&mut pixels, 0), 0);
        assert_eq!(pixels, [[0; 4]; 2]);
    }
}
