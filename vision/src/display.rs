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
    dimensions: Option<[u32; 2]>,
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

    pub fn dimensions(&self) -> Option<[u32; 2]> {
        self.0.lock().unwrap().dimensions
    }

    pub fn acknowledge(&self, generation: u64, dimensions: [u32; 2], record: impl FnOnce()) {
        let mut state = self.0.lock().unwrap();
        if state.paired
            && state.generation == generation
            && dimensions
                .into_iter()
                .all(|side| (100..=16384).contains(&side))
        {
            state.dimensions = Some(dimensions);
            record();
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
