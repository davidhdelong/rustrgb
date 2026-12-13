//! Short, bounded measurements of regional luminance over time.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{color::luminance, synthetic::Rgb};

const WINDOW: Duration = Duration::from_secs(3);
const REGIONS: usize = 12;
const MAX_FRAMES: usize = 512;

#[derive(Clone, Default)]
pub struct Meter(Arc<Mutex<Option<Trial>>>);

struct Trial {
    start: Instant,
    exposure_us: Option<u32>,
    rows: Vec<Row>,
}

#[derive(Clone)]
struct Row {
    time: f64,
    samples: [Option<f32>; REGIONS],
}

#[derive(Serialize)]
pub struct Report {
    pub exposure_us: Option<u32>,
    pub frames: usize,
    pub samples_per_second: f64,
    pub region_relative_rms: Vec<Option<f32>>,
    pub worst_relative_rms: f32,
    pub apparent_frequency_hz: Option<f64>,
}

impl Meter {
    pub fn start(&self, at: Instant, exposure_us: Option<u32>) -> bool {
        if exposure_us.is_some_and(|value| !(100..=1_000_000).contains(&value)) {
            return false;
        }
        let mut guard = self.0.lock().unwrap();
        if guard
            .as_ref()
            .is_some_and(|trial| at.saturating_duration_since(trial.start) < WINDOW)
        {
            return false;
        }
        *guard = Some(Trial {
            start: at,
            exposure_us,
            rows: Vec::with_capacity(MAX_FRAMES),
        });
        true
    }

    pub(crate) fn capture(
        &self,
        at: Instant,
        colors: &[Option<Rgb>],
        size: [u32; 2],
        frame: &[Rgb],
    ) {
        let mut guard = self.0.lock().unwrap();
        let Some(trial) = guard.as_mut() else { return };
        let Some(elapsed) = at.checked_duration_since(trial.start) else {
            return;
        };
        if elapsed >= WINDOW || trial.rows.len() == MAX_FRAMES || colors.is_empty() {
            return;
        }
        let raw = colors.iter().all(Option::is_none);
        let [width, height] = size.map(|side| side as usize);
        trial.rows.push(Row {
            time: elapsed.as_secs_f64(),
            samples: std::array::from_fn(|i| {
                if raw {
                    let (column, row) = (i % 4, i / 4);
                    let mut values = [0.; 9];
                    for (j, value) in values.iter_mut().enumerate() {
                        let x = (column * 6 + j % 3 + 2) * width / 24;
                        let y = (row * 6 + j / 3 + 2) * height / 18;
                        *value = luminance(*frame.get(y * width + x)?);
                    }
                    values.sort_unstable_by(f32::total_cmp);
                    return Some(values[4]);
                }
                let start = i * colors.len() / REGIONS;
                let end = ((i + 1) * colors.len() / REGIONS).max(start + 1);
                let (sum, count) = colors[start..end.min(colors.len())]
                    .iter()
                    .flatten()
                    .fold((0., 0u32), |(sum, count), &rgb| {
                        (sum + luminance(rgb), count + 1)
                    });
                (count > 0).then(|| sum / count as f32)
            }),
        });
    }

    pub fn result(&self, at: Instant) -> Result<Option<Report>, &'static str> {
        let (exposure, rows) = {
            let guard = self.0.lock().unwrap();
            let trial = guard.as_ref().ok_or("start a flicker measurement first")?;
            if at.saturating_duration_since(trial.start) < WINDOW {
                return Ok(None);
            }
            (trial.exposure_us, trial.rows.clone())
        };
        analyze(exposure, &rows).map(Some)
    }
}

fn analyze(exposure_us: Option<u32>, rows: &[Row]) -> Result<Report, &'static str> {
    let span = rows
        .last()
        .zip(rows.first())
        .map_or(0., |(last, first)| last.time - first.time);
    if rows.len() < 20
        || span < 2.0
        || rows
            .windows(2)
            .any(|pair| pair[1].time - pair[0].time > 0.3)
    {
        return Err("insufficient uninterrupted capture for flicker analysis");
    }
    let rate = (rows.len() - 1) as f64 / span;
    let mut levels = Vec::with_capacity(REGIONS);
    for region in 0..REGIONS {
        let (sum, square, count) = rows
            .iter()
            .filter_map(|row| row.samples[region])
            .fold((0., 0., 0usize), |(sum, square, count), value| {
                (sum + value, square + value * value, count + 1)
            });
        let value = (count * 5 >= rows.len() * 4)
            .then(|| {
                let mean = sum / count as f32;
                (mean, (square / count as f32 - mean * mean).max(0.).sqrt())
            })
            .filter(|(mean, _)| *mean >= 0.02);
        levels.push(value);
    }
    let worst = levels
        .iter()
        .enumerate()
        .filter_map(|(i, level)| level.map(|(mean, deviation)| (i, deviation / mean, mean)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .ok_or("show a steady, visible mid-level pattern")?;
    let mut frequency = None;
    let mut best = 0.;
    if worst.1 >= 0.005 {
        for bin in 2..=(0.45 * rate * span) as u32 {
            let hz = f64::from(bin) / span;
            let (cos, sin) = rows
                .iter()
                .filter_map(|row| row.samples[worst.0].map(|value| (row.time, value)))
                .fold((0., 0.), |(cos, sin), (time, value)| {
                    let (s, c) = (std::f64::consts::TAU * hz * time).sin_cos();
                    let value = f64::from(value - worst.2);
                    (cos + c * value, sin + s * value)
                });
            let magnitude = cos.hypot(sin);
            if magnitude > best {
                best = magnitude;
                frequency = Some(hz);
            }
        }
    }
    Ok(Report {
        exposure_us,
        frames: rows.len(),
        samples_per_second: rate,
        region_relative_rms: levels
            .into_iter()
            .map(|level| level.map(|(mean, deviation)| deviation / mean))
            .collect(),
        worst_relative_rms: worst.1,
        apparent_frequency_hz: frequency,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_known_modulation_and_rejects_dark_trials() {
        let rows: Vec<_> = (0..180)
            .map(|i| {
                let time = f64::from(i) / 60.;
                let signal = 0.5 + 0.05 * (std::f64::consts::TAU * 8. * time).sin() as f32;
                Row {
                    time,
                    samples: [Some(signal); REGIONS],
                }
            })
            .collect();
        let result = analyze(Some(8333), &rows).unwrap();
        assert!((result.apparent_frequency_hz.unwrap() - 8.).abs() < 0.1);
        assert!((result.worst_relative_rms - 0.0707).abs() < 0.002);
        let mut dark = rows;
        for row in &mut dark {
            row.samples = [Some(0.01); REGIONS];
        }
        assert!(analyze(None, &dark).is_err());
    }
}
