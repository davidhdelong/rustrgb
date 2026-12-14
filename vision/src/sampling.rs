//! Equal-area screen sampling, with camera offsets computed when geometry changes.
use crate::{
    bars::Crop,
    calibration::{Mesh, Point},
};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Top,
    Right,
    Bottom,
    Left,
}

impl Edge {
    pub(crate) fn position(self, along: f32, inward: f32) -> Point {
        let (x, y) = match self {
            Self::Top => (along, inward),
            Self::Right => (1.0 - inward, along),
            Self::Bottom => (1.0 - along, 1.0 - inward),
            Self::Left => (inward, 1.0 - along),
        };
        Point { x, y }
    }
}

/// Extents use clockwise coordinates along the chosen edge. Adjacent zones
/// need not touch, allowing for gaps and offsets.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    pub edge: Edge,
    pub start: f32,
    pub end: f32,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Zone {
    pub fn is_valid(self) -> bool {
        match self.area {
            Some(area) => {
                (0.0..1.0).contains(&area.x)
                    && (0.0..1.0).contains(&area.y)
                    && (0.0..=1.0 - area.x).contains(&area.width)
                    && (0.0..=1.0 - area.y).contains(&area.height)
                    && area.width > 0.0
                    && area.height > 0.0
            }
            None => (0.0..self.end).contains(&self.start) && (0.0..=1.0).contains(&self.end),
        }
    }

    fn point(self, along: f32, inward: f32, depths: [f32; 2]) -> Point {
        if let Some(area) = self.area {
            Point {
                x: area.x + along * area.width,
                y: area.y + inward * area.height,
            }
        } else {
            let [near, far] = depths;
            self.edge.position(
                self.start + along * (self.end - self.start),
                near + inward * (far - near),
            )
        }
    }
}

pub fn perimeter(
    counts: [usize; 4],
    start_index: usize,
    clockwise: bool,
) -> Result<Vec<Zone>, &'static str> {
    perimeter_with_gaps(counts, start_index, clockwise, [[0.; 2]; 4], 0.)
}

pub fn perimeter_with_gaps(
    counts: [usize; 4],
    start_index: usize,
    clockwise: bool,
    offsets: [[f32; 2]; 4],
    bottom_gap: f32,
) -> Result<Vec<Zone>, &'static str> {
    if !(0.0..1.0).contains(&bottom_gap)
        || offsets.iter().any(|&[start, end]| {
            !(0.0..1.0).contains(&start) || !(0.0..1.0).contains(&end) || start + end >= 1.0
        })
    {
        return Err("invalid perimeter offsets or bottom gap");
    }
    let [bottom_start, bottom_end] = offsets[2];
    let left_of_gap = (1.0 - bottom_gap) * 0.5;
    let right_of_gap = 1.0 - left_of_gap;
    if bottom_gap > 0.0 && (bottom_start >= left_of_gap || 1.0 - bottom_end <= right_of_gap) {
        return Err("bottom gap overlaps a corner offset");
    }
    let total = counts.into_iter().try_fold(0usize, usize::checked_add);
    let Some(total @ 1..=1000) = total else {
        return Err("expected 1 to 1000 LEDs");
    };
    if start_index >= total {
        return Err("starting LED is outside the layout");
    }
    let edges = [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left];
    let mut zones = Vec::with_capacity(total);
    for ((edge, count), [start, end_offset]) in edges.into_iter().zip(counts).zip(offsets) {
        let end = 1.0 - end_offset;
        let mut append = |count: usize, start: f32, end: f32| {
            for i in 0..count {
                let span = end - start;
                zones.push(Zone {
                    edge,
                    start: start + span * (i as f32 / count as f32),
                    end: start + span * ((i + 1) as f32 / count as f32),
                    enabled: true,
                    area: None,
                });
            }
        };
        if matches!(edge, Edge::Bottom) && bottom_gap > 0.0 && count > 0 {
            let before = left_of_gap - start;
            let after = end - right_of_gap;
            let split = (count as f32 * before / (before + after)).round() as usize;
            let split = if count > 1 {
                split.clamp(1, count - 1)
            } else {
                split
            };
            append(split, start, left_of_gap);
            append(count - split, right_of_gap, end);
        } else {
            append(count, start, end);
        }
    }
    zones.rotate_left(start_index);
    if !clockwise {
        zones[1..].reverse();
    }
    Ok(zones)
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Mean,
    Median,
    TrimmedMean,
    Dominant,
    SaturationWeighted,
    BrightnessWeighted,
    Robust,
}

#[derive(Clone, Debug)]
pub struct SampleZone {
    pub offsets: Vec<usize>,
    pub missing: usize,
    pub enabled: bool,
    pub center: Point,
}

#[derive(Debug)]
pub struct SamplingMap {
    zones: Vec<SampleZone>,
    frame_pixels: usize,
    image_size: [u32; 2],
}

impl SamplingMap {
    /// Each sample represents the same area on the screen, even when several
    /// samples project onto the same pixel in a compressed region.
    pub fn new(
        mesh: &Mesh,
        image_size: [u32; 2],
        layout: &[Zone],
        depths: [f32; 2],
        density: [usize; 2],
    ) -> Result<Self, &'static str> {
        Self::cropped(mesh, image_size, layout, depths, density, Crop::default())
    }

    pub fn cropped(
        mesh: &Mesh,
        image_size: [u32; 2],
        layout: &[Zone],
        depths: [f32; 2],
        density: [usize; 2],
        crop: Crop,
    ) -> Result<Self, &'static str> {
        let [width, height] = image_size.map(|side| side as usize);
        let [columns, rows] = density;
        let [near, far] = depths;
        if !crop.valid()
            || image_size != mesh.image_size()
            || layout.is_empty()
            || layout.len() > 1000
            || !(0.0..far).contains(&near)
            || !(0.0..=0.5).contains(&far)
            || ![columns, rows].into_iter().all(|n| (1..=32).contains(&n))
        {
            return Err("invalid sampling dimensions or depth");
        }
        let frame_pixels = width
            .checked_mul(height)
            .ok_or("image dimensions overflow")?;
        let mut zones = Vec::with_capacity(layout.len());
        for zone in layout {
            if !zone.is_valid() {
                return Err("invalid LED zone extent");
            }
            let mut offsets = Vec::new();
            let mut missing = 0;
            if zone.enabled {
                for y in 0..rows {
                    let inward = (y as f32 + 0.5) / rows as f32;
                    for x in 0..columns {
                        let along = (x as f32 + 0.5) / columns as f32;
                        let index = mesh
                            .map(crop.map(zone.point(along, inward, depths)))
                            .and_then(|point| {
                                let x = point.x.round() as usize;
                                let y = point.y.round() as usize;
                                (x < width && y < height).then(|| y * width + x)
                            });
                        if let Some(index) = index {
                            offsets.push(index);
                        } else {
                            missing += 1;
                        }
                    }
                }
            }
            zones.push(SampleZone {
                offsets,
                missing,
                enabled: zone.enabled,
                center: crop.map(zone.point(0.5, 0.5, depths)),
            });
        }
        Ok(Self {
            zones,
            frame_pixels,
            image_size,
        })
    }

    pub fn image_size(&self) -> [u32; 2] {
        self.image_size
    }

    pub fn zones(&self) -> &[SampleZone] {
        &self.zones
    }

    /// Inputs and outputs use linear-light RGB in the range 0 to 1.
    /// A partially invisible zone is returned as None so a caller can select
    /// an explicit policy for missing coverage.
    pub fn sample(
        &self,
        frame: &[[f32; 3]],
        method: Method,
        output: &mut [Option<[f32; 3]>],
    ) -> Result<(), &'static str> {
        if frame.len() != self.frame_pixels || output.len() != self.zones.len() {
            return Err("frame or output size does not match sampling map");
        }
        let mut scratch = Vec::new();
        for (zone, destination) in self.zones.iter().zip(output) {
            if !zone.enabled || zone.missing != 0 || zone.offsets.is_empty() {
                *destination = None;
                continue;
            }
            let pixels = || zone.offsets.iter().map(|&i| frame[i]);
            *destination = Some(match method {
                Method::Mean => weighted(pixels(), |_| 1.0),
                Method::SaturationWeighted => weighted(pixels(), |rgb| {
                    0.05 + rgb.into_iter().fold(0.0, f32::max) - rgb.into_iter().fold(1.0, f32::min)
                }),
                Method::BrightnessWeighted => weighted(pixels(), |rgb| 0.05 + luminance(rgb)),
                Method::Dominant => {
                    let mut count = [0u16; 64];
                    let bucket = |p: [f32; 3]| p.map(|v| ((4.0 * v) as usize).min(3));
                    let index = |p| {
                        let [r, g, b] = bucket(p);
                        r * 16 + g * 4 + b
                    };
                    for pixel in pixels() {
                        count[index(pixel)] += 1;
                    }
                    let peak = count.iter().enumerate().max_by_key(|(_, n)| *n).unwrap().0;
                    weighted(pixels().filter(|&pixel| index(pixel) == peak), |_| 1.0)
                }
                Method::Median | Method::TrimmedMean | Method::Robust => {
                    scratch.clear();
                    scratch.extend(pixels());
                    let len = scratch.len();
                    std::array::from_fn(|channel| {
                        scratch.sort_unstable_by(|a, b| a[channel].total_cmp(&b[channel]));
                        let median =
                            0.5 * (scratch[len / 2][channel] + scratch[(len - 1) / 2][channel]);
                        match method {
                            Method::Median => median,
                            Method::TrimmedMean => {
                                let trim = len / 10;
                                scratch[trim..len - trim]
                                    .iter()
                                    .map(|p| p[channel])
                                    .sum::<f32>()
                                    / (len - trim * 2) as f32
                            }
                            _ => {
                                let low = scratch[len / 4][channel];
                                let high = scratch[len - 1 - len / 4][channel];
                                let radius = (high - low).max(0.01) * 2.0;
                                scratch
                                    .iter()
                                    .map(|p| p[channel].clamp(median - radius, median + radius))
                                    .sum::<f32>()
                                    / len as f32
                            }
                        }
                    })
                }
            });
        }
        Ok(())
    }
}

fn weighted(pixels: impl Iterator<Item = [f32; 3]>, weight: impl Fn([f32; 3]) -> f32) -> [f32; 3] {
    let mut accum = [0.; 3];
    let mut total = 0.;
    for color in pixels {
        let weight = weight(color);
        total += weight;
        for (sum, channel) in accum.iter_mut().zip(color) {
            *sum += weight * channel;
        }
    }
    accum.map(|sum| sum / total)
}

fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perimeter_respects_corner_offsets_and_bottom_gap() {
        let zones = perimeter_with_gaps(
            [2, 0, 5, 0],
            0,
            true,
            [[0.1, 0.2], [0.; 2], [0.05, 0.05], [0.; 2]],
            0.2,
        )
        .unwrap();
        assert_eq!(zones.len(), 7);
        assert!((zones[0].start - 0.1).abs() < 0.0001);
        assert!((zones[1].end - 0.8).abs() < 0.0001);
        assert!(
            zones[2..]
                .iter()
                .all(|zone| zone.end <= 0.40001 || zone.start >= 0.59999)
        );
        assert!(perimeter_with_gaps([1; 4], 0, true, [[0.3, 0.]; 4], 0.5).is_err());
    }

    #[test]
    fn layout_starts_at_physical_index_and_reverses_around_it() {
        let clockwise = perimeter([2, 1, 2, 1], 2, true).unwrap();
        let reversed = perimeter([2, 1, 2, 1], 2, false).unwrap();
        assert!(matches!(clockwise[0].edge, Edge::Right));
        assert!(matches!(clockwise[1].edge, Edge::Bottom));
        assert!(matches!(reversed[0].edge, Edge::Right));
        assert!(matches!(reversed[1].edge, Edge::Top));
        assert_eq!(reversed[1].start, 0.5);
    }

    #[test]
    fn custom_area_is_sampled_in_physical_order_and_must_fit() {
        let size = [20, 20];
        let corners =
            [(0., 0.), (19., 0.), (0., 19.), (19., 19.)].map(|(x, y)| Some(Point { x, y }));
        let mesh = Mesh::new(2, 2, size, &corners, 1.).unwrap();
        let mut layout = perimeter([2, 0, 0, 0], 0, true).unwrap();
        layout[0].area = Some(Area {
            x: 0.5,
            y: 0.5,
            width: 0.3,
            height: 0.3,
        });
        layout[1].enabled = false;
        let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
        assert!(
            map.zones()[0]
                .offsets
                .iter()
                .all(|offset| offset / 20 >= 10 && offset % 20 >= 10)
        );
        assert!(map.zones()[1].offsets.is_empty());
        layout[0].area.as_mut().unwrap().width = 0.6;
        assert!(SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).is_err());
    }

    #[test]
    fn direct_samples_use_linear_rgb_and_report_disabled_or_invisible_zones() {
        let corner = |x, y| Some(Point { x, y });
        let mesh = Mesh::new(
            2,
            2,
            [10, 10],
            &[corner(0.0, 0.0), None, corner(0.0, 9.0), corner(9.0, 9.0)],
            1.0,
        )
        .unwrap();
        let mut layout = perimeter([1, 1, 1, 1], 0, true).unwrap();
        layout[3].enabled = false;
        let map = SamplingMap::new(&mesh, [10, 10], &layout, [0.01, 0.1], [4, 4]).unwrap();
        let mut out = [None; 4];
        let frame = [[0.25, 0.5, 0.75]; 100];
        for method in [
            Method::Mean,
            Method::Median,
            Method::TrimmedMean,
            Method::Dominant,
            Method::SaturationWeighted,
            Method::BrightnessWeighted,
            Method::Robust,
        ] {
            map.sample(&frame, method, &mut out).unwrap();
            assert_eq!(out[0], None);
            assert_eq!(out[1], None);
            for (actual, expected) in out[2].unwrap().into_iter().zip(frame[0]) {
                assert!((actual - expected).abs() < 1e-6);
            }
            assert_eq!(out[3], None);
        }
        assert!(map.sample(&frame[..99], Method::Mean, &mut out).is_err());
    }
}
