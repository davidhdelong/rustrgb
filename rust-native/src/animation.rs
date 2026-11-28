use crate::light::MAX_PIXELS;

pub const DURATION_MS: u64 = 5_000;
const BLEND_MS: u64 = 600;
const SCALE: u32 = 1_024;

pub type Pixel = [u8; 4];

pub struct Sweep {
    from: [Pixel; MAX_PIXELS],
    started: Option<u64>,
}

impl Sweep {
    pub const fn new() -> Self {
        Self {
            from: [[0; 4]; MAX_PIXELS],
            started: None,
        }
    }

    pub fn start(&mut self, displayed: &[Pixel], now_ms: u64) {
        self.from[..displayed.len()].copy_from_slice(displayed);
        self.started = Some(now_ms);
    }

    pub fn cancel(&mut self) {
        self.started = None;
    }

    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    pub fn render(&mut self, now_ms: u64, target: Pixel, pixels: &mut [Pixel]) {
        let elapsed = self.started.map(|start| now_ms.saturating_sub(start));
        let Some(elapsed) = elapsed.filter(|elapsed| *elapsed < DURATION_MS) else {
            self.cancel();
            pixels.fill(target);
            return;
        };

        let last = pixels.len() - 1;
        let max_distance = last as u64 / 2;
        for (index, pixel) in pixels.iter_mut().enumerate() {
            let blend = if max_distance == 0 {
                smooth_blend(elapsed, DURATION_MS)
            } else {
                let distance = index.min(last - index) as u64;
                let start = distance * (DURATION_MS - BLEND_MS) / max_distance;
                smooth_blend(elapsed.saturating_sub(start), BLEND_MS)
            };
            *pixel = core::array::from_fn(|channel| {
                let from = u32::from(self.from[index][channel]);
                let to = u32::from(target[channel]);
                ((from * (SCALE - blend) + to * blend) / SCALE) as u8
            });
        }
    }
}

fn smooth_blend(elapsed: u64, duration: u64) -> u32 {
    let t = (elapsed.min(duration) * u64::from(SCALE) / duration) as u32;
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

#[cfg(test)]
mod tests {
    use super::*;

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

        let previous = light.visible_color_and_brightness();
        light.update_wled(&json!({"bri": 60})).unwrap();
        assert_ne!(light.visible_color_and_brightness(), previous);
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
    fn scales_an_interrupted_frame_to_its_current_budget() {
        let mut pixels = [[255, 255, 0, 0], [0, 0, 255, 255]];
        assert_eq!(cap_frame(&mut pixels, 400), 400);
        assert_eq!(pixels, [[100, 100, 0, 0], [0, 0, 100, 100]]);
        assert_eq!(cap_frame(&mut pixels, 0), 0);
        assert_eq!(pixels, [[0; 4]; 2]);
    }
}
