//! Single-use pairing between the calibration controller and a local display.
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct DisplaySession(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    generation: u64,
    pending: Option<(String, Instant)>,
    paired: bool,
    dimensions: Option<(u32, DisplayGeometry)>,
}

#[derive(Clone, Copy)]
pub struct DisplayGeometry {
    pub canvas: [u32; 2],
    pub screen: [u32; 2],
}

impl DisplayGeometry {
    fn valid(self) -> bool {
        self.canvas
            .into_iter()
            .chain(self.screen)
            .all(|side| (100..=16384).contains(&side))
    }

    pub fn fills_screen(self) -> bool {
        self.canvas
            .into_iter()
            .zip(self.screen)
            .all(|(canvas, screen)| canvas.abs_diff(screen) <= (screen / 50).max(4))
    }
}

impl DisplaySession {
    pub fn offer(&self, now: Instant) -> io::Result<String> {
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let code = format!("{:016x}", u64::from_ne_bytes(random));
        let mut state = self.0.lock().unwrap();
        state.pending = Some((code.clone(), now + Duration::from_secs(120)));
        state.paired = false;
        state.dimensions = None;
        Ok(code)
    }

    pub fn claim(&self, code: &str, now: Instant) -> Option<u64> {
        let mut state = self.0.lock().unwrap();
        let (expected, expires) = state.pending.as_ref()?;
        if now >= *expires || !secret_matches(expected, code) {
            return None;
        }
        state.pending = None;
        state.generation = state.generation.wrapping_add(1);
        state.paired = true;
        state.dimensions = None;
        Some(state.generation)
    }

    pub fn paired(&self) -> bool {
        self.0.lock().unwrap().paired
    }

    pub fn current(&self, generation: u64) -> bool {
        let state = self.0.lock().unwrap();
        state.paired && state.generation == generation
    }

    pub fn dimensions(&self) -> Option<DisplayGeometry> {
        self.0
            .lock()
            .unwrap()
            .dimensions
            .map(|(_, geometry)| geometry)
    }

    pub fn pattern_geometry(&self, id: u32) -> Option<DisplayGeometry> {
        self.0
            .lock()
            .unwrap()
            .dimensions
            .filter(|(pattern, _)| *pattern == id)
            .map(|(_, geometry)| geometry)
    }

    pub fn acknowledge(
        &self,
        generation: u64,
        id: u32,
        geometry: DisplayGeometry,
        record: impl FnOnce(),
    ) {
        let mut state = self.0.lock().unwrap();
        if state.paired && state.generation == generation && geometry.valid() {
            state.dimensions = Some((id, geometry));
            if geometry.fills_screen() {
                record();
            }
        }
    }

    pub fn disconnect(&self, generation: u64, invalidate: impl FnOnce()) {
        let mut state = self.0.lock().unwrap();
        if state.paired && state.generation == generation {
            state.paired = false;
            state.dimensions = None;
            invalidate();
        }
    }
}

pub fn secret_matches(expected: &str, candidate: &str) -> bool {
    expected.len() == candidate.len()
        && expected
            .bytes()
            .zip(candidate.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_reports_small_rounding_differences_and_ignores_a_short_viewport_ack() {
        let session = DisplaySession::default();
        let now = Instant::now();
        let code = session.offer(now).unwrap();
        let generation = session.claim(&code, now).unwrap();
        session.acknowledge(
            generation,
            1,
            DisplayGeometry {
                canvas: [1920, 1000],
                screen: [1920, 1080],
            },
            || panic!("short viewport accepted"),
        );
        assert!(!session.dimensions().unwrap().fills_screen());

        let mut recorded = false;
        session.acknowledge(
            generation,
            1,
            DisplayGeometry {
                canvas: [1919, 1079],
                screen: [1920, 1080],
            },
            || recorded = true,
        );
        assert!(recorded);
        assert!(session.dimensions().unwrap().fills_screen());
    }
}
