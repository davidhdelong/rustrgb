//! Detect letterbox and pillarbox bars from a sparse, calibrated screen grid.
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{
    calibration::{Mesh, Point},
    color::luminance,
    synthetic::Rgb,
};

const WIDTH: usize = 64;
const HEIGHT: usize = 40;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bands {
    x: usize,
    y: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Crop {
    pub horizontal: f32,
    pub vertical: f32,
}

impl Crop {
    pub fn map(self, point: Point) -> Point {
        Point {
            x: self.horizontal + point.x * (1. - 2. * self.horizontal),
            y: self.vertical + point.y * (1. - 2. * self.vertical),
        }
    }

    pub(crate) fn valid(self) -> bool {
        [self.horizontal, self.vertical]
            .into_iter()
            .all(|v| (0.0..=0.35).contains(&v))
    }
}

impl From<Bands> for Crop {
    fn from(bands: Bands) -> Self {
        Self {
            horizontal: bands.x as f32 / WIDTH as f32,
            vertical: bands.y as f32 / HEIGHT as f32,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub dark_luminance: f32,
    pub min_picture_luminance: f32,
    pub bright_fraction_in_bar: f32,
    pub acquire_ms: u64,
    pub release_ms: u64,
    pub max_crop: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            dark_luminance: 0.018,
            min_picture_luminance: 0.055,
            bright_fraction_in_bar: 0.15,
            acquire_ms: 700,
            release_ms: 1800,
            max_crop: 0.32,
        }
    }
}

impl Settings {
    pub fn validate(self) -> Result<(), &'static str> {
        if !(0.001..=0.1).contains(&self.dark_luminance)
            || !(self.dark_luminance..=0.5).contains(&self.min_picture_luminance)
            || !(0.0..=0.30).contains(&self.bright_fraction_in_bar)
            || !(50..=30_000).contains(&self.acquire_ms)
            || !(50..=30_000).contains(&self.release_ms)
            || !(0.05..=0.35).contains(&self.max_crop)
        {
            return Err("invalid black bar detection settings");
        }
        Ok(())
    }
}

pub struct Detector {
    settings: Settings,
    pixels: Vec<Option<usize>>,
    expected_len: usize,
    luminance: Vec<Option<f32>>,
    active: Bands,
    pending: Option<(Bands, Instant)>,
}

impl Detector {
    pub fn new(mesh: &Mesh, settings: Settings) -> Result<Self, &'static str> {
        settings.validate()?;
        let [width, height] = mesh.image_size().map(|n| n as usize);
        let mut pixels = Vec::with_capacity(WIDTH * HEIGHT);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                pixels.push(
                    mesh.map(Point {
                        x: (x as f32 + 0.5) / WIDTH as f32,
                        y: (y as f32 + 0.5) / HEIGHT as f32,
                    })
                    .map(|p| p.y.round() as usize * width + p.x.round() as usize),
                );
            }
        }
        Ok(Self {
            settings,
            pixels,
            expected_len: width
                .checked_mul(height)
                .ok_or("image dimensions overflow")?,
            luminance: vec![None; WIDTH * HEIGHT],
            active: Bands::default(),
            pending: None,
        })
    }

    pub fn reset(&mut self) {
        self.active = Bands::default();
        self.pending = None;
    }

    /// Return a crop only when a persistent change has been accepted.
    pub fn update(&mut self, now: Instant, frame: &[Rgb]) -> Option<Crop> {
        if frame.len() != self.expected_len {
            self.pending = None;
            return None;
        }
        for (value, index) in self.luminance.iter_mut().zip(&self.pixels) {
            *value = index.map(|i| luminance(frame[i]));
        }
        let detector = &*self;
        let center = (HEIGHT / 4..HEIGHT * 3 / 4)
            .flat_map(|y| (WIDTH / 4..WIDTH * 3 / 4).filter_map(move |x| self_at(detector, x, y)));
        // A nearly black scene or insufficient optical coverage cannot establish
        // the active picture, so hold the current crop and invalidate candidates.
        let (seen, bright) = center.fold((0, 0), |(seen, bright), value| {
            (
                seen + 1,
                bright + usize::from(value >= self.settings.min_picture_luminance),
            )
        });
        if seen < WIDTH * HEIGHT / 5 || bright * 5 < seen {
            self.pending = None;
            return None;
        }
        let measured = Bands {
            x: self.axis(true).unwrap_or(self.active.x),
            y: self.axis(false).unwrap_or(self.active.y),
        };
        let close = |a: usize, b: usize| a == b || (a >= 2 && b >= 2 && a.abs_diff(b) <= 1);
        let candidate = Bands {
            x: if close(measured.x, self.active.x) {
                self.active.x
            } else {
                measured.x
            },
            y: if close(measured.y, self.active.y) {
                self.active.y
            } else {
                measured.y
            },
        };
        if candidate == self.active {
            self.pending = None;
            return None;
        }
        if let Some((pending, since)) = self.pending
            && close(candidate.x, pending.x)
            && close(candidate.y, pending.y)
        {
            let delay = if candidate.x < self.active.x || candidate.y < self.active.y {
                self.settings.release_ms
            } else {
                self.settings.acquire_ms
            };
            if now.saturating_duration_since(since) >= Duration::from_millis(delay) {
                self.active = candidate;
                self.pending = None;
                return Some(candidate.into());
            }
        } else {
            self.pending = Some((candidate, now));
        }
        None
    }

    fn axis(&self, horizontal: bool) -> Option<usize> {
        let (length, across) = if horizontal {
            (WIDTH, HEIGHT)
        } else {
            (HEIGHT, WIDTH)
        };
        let classify = |position| {
            let extent = across / 5..across - across / 5;
            let expected = extent.len();
            let (seen, lit, active) = extent
                .filter_map(|offset| {
                    if horizontal {
                        self_at(self, position, offset)
                    } else {
                        self_at(self, offset, position)
                    }
                })
                .fold((0, 0, 0), |(seen, lit, active), v| {
                    (
                        seen + 1,
                        lit + usize::from(v > self.settings.dark_luminance),
                        active + usize::from(v >= self.settings.min_picture_luminance),
                    )
                });
            let visible = seen * 5 >= expected * 4;
            let dark = visible && lit as f32 <= seen as f32 * self.settings.bright_fraction_in_bar;
            let picture = visible && active * 4 >= seen;
            (dark, picture)
        };
        let max = (self.settings.max_crop * length as f32).floor() as usize;
        let scan = |offset: fn(usize, usize) -> usize| {
            let first = (0..=max).find(|&i| !classify(offset(length, i)).0)?;
            (first..=(first + 2))
                .any(|i| classify(offset(length, i)).1)
                .then_some(if first < 2 { 0 } else { first })
        };
        let a = scan(|_, i| i);
        let b = scan(|n, i| n - 1 - i);
        match (a, b) {
            (Some(0), Some(0)) => Some(0),
            (Some(a @ 2..), Some(b @ 2..)) if a.abs_diff(b) <= 2 => Some(a.min(b)),
            _ => None,
        }
    }
}

fn self_at(detector: &Detector, x: usize, y: usize) -> Option<f32> {
    detector.luminance[y * WIDTH + x]
}
