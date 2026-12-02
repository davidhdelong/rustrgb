use crate::config::{CropMode, Processing};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}
impl Rect {
    pub fn full(w: usize, h: usize) -> Self {
        Self {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    }
    pub fn ratio(self) -> f32 {
        (self.right - self.left) as f32 / (self.bottom - self.top) as f32
    }
    fn near(self, other: Self) -> bool {
        self.left.abs_diff(other.left) <= 2
            && self.right.abs_diff(other.right) <= 2
            && self.top.abs_diff(other.top) <= 2
            && self.bottom.abs_diff(other.bottom) <= 2
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Transition {
    pub frame: u64,
    pub milliseconds: u64,
    pub crop: Rect,
    pub confidence: f32,
}

pub fn unpack(frame: &[u8], float_output: bool) -> Vec<[u16; 3]> {
    if float_output {
        let len = frame.len() / 3;
        let floats = |plane: usize| {
            frame[plane * len..(plane + 1) * len]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| f32::from_le_bytes(*p))
        };
        return floats(2)
            .zip(floats(0))
            .zip(floats(1))
            .map(|((red, green), blue)| compress_gamut([red, green, blue]))
            .collect();
    }
    frame
        .as_chunks::<6>()
        .0
        .iter()
        .map(|p| {
            [
                u16::from_le_bytes([p[0], p[1]]),
                u16::from_le_bytes([p[2], p[3]]),
                u16::from_le_bytes([p[4], p[5]]),
            ]
        })
        .collect()
}

fn compress_gamut(rgb: [f32; 3]) -> [u16; 3] {
    let mut rgb = rgb.map(|v| if v.is_finite() { v } else { 0.0 });
    let min = rgb.into_iter().fold(0.0, f32::min);
    let max = rgb.into_iter().fold(1.0, f32::max);
    if min < 0.0 || max > 1.0 {
        // Pull chroma toward the same luminance until the pixel fits BT.709.
        let gray = (rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722).clamp(0.0, 1.0);
        let dark = if min < 0.0 { gray / (gray - min) } else { 1.0 };
        let bright = if max > 1.0 {
            (1.0 - gray) / (max - gray)
        } else {
            1.0
        };
        let chroma = dark.min(bright);
        rgb = rgb.map(|v| gray + chroma * (v - gray));
    }
    rgb.map(|v| (v * 65535.0).round() as u16)
}
fn gamma_table() -> &'static [u8; 65536] {
    static TABLE: OnceLock<[u8; 65536]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let x = i as f32 / 65535.0;
            let e = if x <= 0.0031308 {
                12.92 * x
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            (255.0 * e).round() as u8
        })
    })
}
pub fn preview_rgb(frame: &[[u16; 3]]) -> Vec<u8> {
    frame
        .iter()
        .flat_map(|pixel| pixel.map(|n| gamma_table()[usize::from(n)]))
        .collect()
}

#[derive(Default, Clone, Copy)]
struct Line {
    total: u32,
    dark: u32,
    near_total: u32,
    near_square: u32,
    samples: u32,
}
impl Line {
    fn push(&mut self, n: u8, t: u8) {
        let n = u32::from(n);
        self.samples += 1;
        self.total += n;
        if n <= u32::from(t) {
            self.dark += 1;
            self.near_total += n;
            self.near_square += n * n;
        }
    }
    fn dark(self, t: u8) -> bool {
        if self.samples == 0 || self.dark * 100 < self.samples * 72 {
            return false;
        }
        let near = self.near_total as f32 / self.dark as f32;
        let variance = self.near_square as f32 / self.dark as f32 - near * near;
        // Cap the effect of bright outliers so subtitles and logos cannot turn
        // a mostly dark row into picture content on their own.
        let cutoff = u32::from(t) * 4;
        let robust_mean = (self.near_total
            + (self.total - self.near_total).min((self.samples - self.dark) * cutoff))
            as f32
            / self.samples as f32;
        near <= f32::from(t) * 0.9
            && variance <= f32::from(t).powi(2) * 0.24
            && robust_mean <= f32::from(t) * 2.1
    }
    fn mean(self) -> f32 {
        self.total as f32 / self.samples.max(1) as f32
    }
}
fn boundary(lines: &[Line], threshold: u8, reverse: bool) -> (usize, f32) {
    let line = |i| lines[if reverse { lines.len() - 1 - i } else { i }];
    let limit = lines.len() * 44 / 100;
    let mut best = 0;
    let mut bad = 0;
    for i in 0..limit {
        if line(i).dark(threshold) {
            best = i + 1;
            bad = 0;
        } else {
            bad += 1;
            if bad >= 2 {
                break;
            }
        }
    }
    if best < 2 || best >= limit {
        return (0, 0.0);
    }
    let inner = (line(best).mean() + line(best + 1).mean()) / 2.0;
    let outer = (line(best - 1).mean() + line(0).mean()) / 2.0;
    let contrast = inner - outer;
    if contrast < 5.0 {
        return (0, 0.0);
    }
    (best, (contrast / 34.0).clamp(0.2, 1.0))
}

fn detect(frame: &[[u16; 3]], w: usize, h: usize, t: u8) -> Option<(Rect, f32, [u8; 16])> {
    let mut rows = vec![Line::default(); h];
    let mut cols = vec![Line::default(); w];
    let mut scene = [0u8; 16];
    let mut counts = [0u32; 16];
    let mut cells = [0u32; 16];
    let lut = gamma_table();
    for (y, row) in frame.chunks_exact(w).enumerate() {
        for (x, p) in row.iter().enumerate() {
            let n = lut[((54 * u32::from(p[0]) + 183 * u32::from(p[1]) + 19 * u32::from(p[2])) >> 8)
                as usize];
            if (w / 7..w - w / 7).contains(&x) {
                rows[y].push(n, t);
            }
            if (h / 7..h - h / 7).contains(&y) {
                cols[x].push(n, t);
            }
            let i = (y * 4 / h) * 4 + x * 4 / w;
            counts[i] += 1;
            cells[i] += u32::from(n);
        }
    }
    for i in 0..16 {
        scene[i] = (cells[i] / counts[i].max(1)) as u8;
    }
    if [5, 6, 9, 10]
        .into_iter()
        .all(|i| scene[i] < t.saturating_add(7))
    {
        return None;
    }
    let (top, a) = boundary(&rows, t, false);
    let (bottom, b) = boundary(&rows, t, true);
    let (left, c) = boundary(&cols, t, false);
    let (right, d) = boundary(&cols, t, true);
    let crop = Rect {
        left,
        top,
        right: w - right,
        bottom: h - bottom,
    };
    if crop.right - crop.left < w / 4 || crop.bottom - crop.top < h / 4 {
        return None;
    }
    let scores = [a, b, c, d];
    let confidence = if crop == Rect::full(w, h) {
        let sample = [
            rows[0],
            rows[1],
            rows[h - 1],
            rows[h - 2],
            cols[0],
            cols[1],
            cols[w - 1],
            cols[w - 2],
        ];
        let evident = sample
            .iter()
            .filter(|line| line.mean() > f32::from(t) * 1.4)
            .count();
        if evident < 6 {
            return None;
        }
        0.85
    } else {
        scores.into_iter().filter(|x| *x > 0.0).fold(1.0, f32::min)
    };
    Some((crop, confidence, scene))
}

pub struct Frame {
    pub index: u64,
    pub pixels: Vec<[u16; 3]>,
    pub crop: Rect,
    pub confidence: f32,
}
pub struct Analyzer {
    w: usize,
    h: usize,
    fps: u32,
    mode: CropMode,
    threshold: u8,
    active: Rect,
    confidence: f32,
    pending: Option<(Rect, u64, bool)>,
    scene: Option<[u8; 16]>,
    queue: VecDeque<Frame>,
    pub transitions: Vec<Transition>,
    fixed: bool,
}
impl Analyzer {
    pub fn new(w: usize, h: usize, p: &Processing) -> Self {
        let crop = p.manual_crop;
        let active = if p.black_bars == CropMode::Manual {
            Rect {
                left: (crop[0] * w as f32).round() as usize,
                top: (crop[1] * h as f32).round() as usize,
                right: w - (crop[2] * w as f32).round() as usize,
                bottom: h - (crop[3] * h as f32).round() as usize,
            }
        } else {
            Rect::full(w, h)
        };
        Self {
            w,
            h,
            fps: p.fps,
            mode: p.black_bars,
            threshold: p.black_threshold,
            active,
            confidence: 1.0,
            pending: None,
            scene: None,
            queue: VecDeque::new(),
            transitions: vec![Transition {
                frame: 0,
                milliseconds: 0,
                crop: active,
                confidence: 1.0,
            }],
            fixed: false,
        }
    }
    pub fn push(&mut self, index: u64, pixels: Vec<[u16; 3]>) -> Option<Frame> {
        if matches!(self.mode, CropMode::Adaptive | CropMode::Fixed) && !self.fixed {
            if let Some((rect, confidence, scene)) = detect(&pixels, self.w, self.h, self.threshold)
            {
                let cut = self.scene.replace(scene).is_some_and(|previous| {
                    previous
                        .into_iter()
                        .zip(scene)
                        .map(|(a, b)| u32::from(a.abs_diff(b)))
                        .sum::<u32>()
                        > 16 * 36
                });
                if rect.near(self.active) {
                    self.pending = None;
                    self.confidence = confidence;
                    if self.mode == CropMode::Fixed && index >= u64::from(self.fps) {
                        self.fixed = true;
                    }
                } else {
                    let (candidate, start, candidate_at_cut) =
                        *self.pending.get_or_insert((rect, index, cut));
                    if !candidate.near(rect) {
                        self.pending = Some((rect, index, cut));
                    } else {
                        let delay = if confidence < 0.55 {
                            1.0
                        } else if candidate_at_cut {
                            0.16
                        } else {
                            0.37
                        };
                        if index - start + 1 >= (delay * f64::from(self.fps)).ceil() as u64 {
                            self.active = rect;
                            self.confidence = confidence;
                            self.pending = None;
                            if self.mode == CropMode::Fixed {
                                self.fixed = true;
                            }
                            for frame in &mut self.queue {
                                if frame.index >= start {
                                    frame.crop = rect;
                                    frame.confidence = confidence;
                                }
                            }
                            if start == 0 {
                                self.transitions.clear();
                            }
                            self.transitions.push(Transition {
                                frame: start,
                                milliseconds: start * 1000 / u64::from(self.fps),
                                crop: rect,
                                confidence,
                            });
                        }
                    }
                }
            } else {
                self.pending = None;
            }
        }
        self.queue.push_back(Frame {
            index,
            pixels,
            crop: self.active,
            confidence: self.confidence,
        });
        if self.queue.len() > self.fps as usize {
            self.queue.pop_front()
        } else {
            None
        }
    }

    pub fn lock_to(&mut self, crop: Rect, confidence: f32) {
        self.active = crop;
        self.confidence = confidence;
        self.fixed = true;
    }
    pub fn finish(&mut self) -> impl Iterator<Item = Frame> + '_ {
        self.queue.drain(..)
    }
}

pub struct Extractor {
    pub(crate) w: usize,
    layout: [usize; 4],
    p: Processing,
    previous: Vec<[f32; 3]>,
    crop: Option<Rect>,
}
impl Extractor {
    pub fn new(w: usize, p: &Processing) -> Self {
        Self {
            w,
            layout: p.zones,
            p: p.clone(),
            previous: vec![],
            crop: None,
        }
    }
    pub fn colors(&mut self, frame: &Frame) -> Vec<u8> {
        let r = frame.crop;
        let width = (r.right - r.left) as f32;
        let height = (r.bottom - r.top) as f32;
        let mut colors = Vec::with_capacity(self.layout.iter().sum());
        for (edge, n) in self.layout.into_iter().enumerate() {
            for i in 0..n {
                let mut samples = [[0u16; 3]; 40];
                for (s, p) in samples.iter_mut().enumerate() {
                    let a = (i as f32 + (s % 8) as f32 / 8.0 + 1.0 / 16.0) / n as f32;
                    let d = 0.012 + self.p.sample_depth * ((s / 8) as f32 + 0.5) / 5.0;
                    let (u, v) = match edge {
                        0 => (a, d),
                        1 => (1.0 - d, a),
                        2 => (1.0 - a, 1.0 - d),
                        _ => (d, 1.0 - a),
                    };
                    let x = r.left + ((u * width) as usize).min(r.right - r.left - 1);
                    let y = r.top + ((v * height) as usize).min(r.bottom - r.top - 1);
                    *p = frame.pixels[y * self.w + x];
                }
                samples.sort_unstable_by_key(|p| {
                    54 * u32::from(p[0]) + 183 * u32::from(p[1]) + 19 * u32::from(p[2])
                });
                let value = std::array::from_fn(|channel| {
                    samples[..37]
                        .iter()
                        .map(|p| f32::from(p[channel]))
                        .sum::<f32>()
                        / (65535.0 * 37.0)
                });
                colors.push(value);
            }
        }
        let strength = self.p.spatial_smoothing * 0.5;
        let original = colors.clone();
        let n = colors.len();
        for (i, color) in colors.iter_mut().enumerate() {
            for (c, value) in color.iter_mut().enumerate() {
                *value = *value * (1.0 - strength)
                    + strength * 0.5 * (original[(i + n - 1) % n][c] + original[(i + 1) % n][c]);
            }
        }
        let difference = colors
            .iter()
            .zip(&self.previous)
            .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs()))
            .sum::<f32>()
            / (n * 3) as f32;
        let black = colors.iter().flatten().all(|v| *v < 0.00018);
        if self.crop == Some(r) && difference < 0.11 && !black {
            for (color, old) in colors.iter_mut().zip(&self.previous) {
                for (a, b) in color.iter_mut().zip(old) {
                    *a += (b - *a) * self.p.temporal_smoothing;
                }
            }
        }
        self.previous = colors.clone();
        self.crop = Some(r);
        colors
            .into_iter()
            .flat_map(|color| {
                let l = color[0] * 0.2126 + color[1] * 0.7152 + color[2] * 0.0722;
                color.map(|v| {
                    ((l + (v - l) * self.p.saturation).clamp(0.0, 1.0) * 255.0).round() as u8
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn software_gamut_mapping_keeps_gray_and_preserves_luminance() {
        assert_eq!(compress_gamut([0.0; 3]), [0; 3]);
        assert_eq!(compress_gamut([0.5; 3]), [32768; 3]);
        let linear = [1.48, 0.22, -0.14];
        let result = compress_gamut(linear).map(|v| f32::from(v) / 65535.0);
        let luma = |v: [f32; 3]| v[0] * 0.2126 + v[1] * 0.7152 + v[2] * 0.0722;
        assert!((luma(linear) - luma(result)).abs() < 0.0001);
        assert!(result[0] > result[1] && result[1] > result[2]);
    }
    #[test]
    fn retains_crop_through_black_and_backdates_expansion() {
        let p = Processing {
            fps: 10,
            ..Default::default()
        };
        let mut analyzer = Analyzer::new(100, 60, &p);
        let mut output = vec![];
        for i in 0..40 {
            let mut pixels = vec![[0; 3]; 6000];
            if i < 15 {
                pixels[1000..5000].fill([35000; 3]);
            }
            if i >= 22 {
                pixels.fill([35000; 3]);
            }
            output.extend(analyzer.push(i, pixels));
        }
        output.extend(analyzer.finish());
        assert_eq!(output[0].crop.top, 10);
        assert_eq!(output[20].crop.top, 10);
        assert_eq!(output[22].crop.top, 0);
        let black = Extractor::new(100, &p).colors(&output[18]);
        assert!(black.iter().all(|v| *v == 0));
    }

    #[test]
    fn samples_consistent_perimeter_through_letterbox_pillarbox_and_subtitles() {
        let settings = Processing {
            fps: 10,
            ..Default::default()
        };
        let (w, h) = (192, 108);
        let layouts = [
            Rect::full(w, h),
            Rect {
                left: 0,
                top: 3,
                right: w,
                bottom: 106,
            },
            Rect {
                left: 0,
                top: 14,
                right: w,
                bottom: 94,
            },
            Rect {
                left: 24,
                top: 0,
                right: 168,
                bottom: h,
            },
            Rect {
                left: 12,
                top: 10,
                right: 160,
                bottom: 92,
            },
        ];
        let mut analyzer = Analyzer::new(w, h, &settings);
        let mut extractor = Extractor::new(w, &settings);
        let content = [33_000, 18_000, 8_000];
        let mut reference = None;
        let mut frames = vec![];
        for (scene, crop) in layouts.into_iter().enumerate() {
            for step in 0..12 {
                let mut pixels = vec![[90; 3]; w * h];
                for y in crop.top..crop.bottom {
                    pixels[y * w + crop.left..y * w + crop.right].fill(content);
                }
                if scene == 2 {
                    for y in 97..100 {
                        pixels[y * w + 81..y * w + 110].fill([60_000; 3]);
                    }
                }
                frames.extend(analyzer.push((scene * 12 + step) as u64, pixels));
            }
        }
        frames.extend(analyzer.finish());
        for (scene, crop) in layouts.into_iter().enumerate() {
            let frame = &frames[scene * 12 + 7];
            assert!(
                frame.crop.near(crop),
                "{scene}: {:?} != {crop:?}",
                frame.crop
            );
            let colors = extractor.colors(frame);
            assert_eq!(reference.get_or_insert_with(|| colors.clone()), &colors);
        }
    }
}
