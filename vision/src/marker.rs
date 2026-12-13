//! Synchronize a TV pattern with one fresh camera frame, and locate its marker.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    calibration::{Mesh, Point},
    color::luminance,
    decode::Transfer,
    regional::Sampler,
    synthetic::{Pattern, Rgb, pattern_color},
};

const LEASE: Duration = Duration::from_secs(15);
const DEFAULT_SETTLING_MS: u64 = 400;
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementSettings {
    pub settling_ms: u64,
    pub frames: u8,
}

impl Default for MeasurementSettings {
    fn default() -> Self {
        Self {
            settling_ms: DEFAULT_SETTLING_MS,
            frames: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Black,
    Checkerboard,
    Boundary,
    Ramp,
    GrayCode {
        vertical: bool,
        bit: u8,
        inverse: bool,
    },
    Marker {
        x: f32,
        y: f32,
    },
    Patch {
        rgb: [u8; 3],
    },
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Command {
    pub id: u32,
    pub target: Target,
}

#[derive(Clone, Debug, Serialize)]
pub struct PatternValidation {
    pub samples: usize,
    pub spatial_correlation: f64,
    pub matched: bool,
    pub edges: Option<[Option<f64>; 4]>,
    pub boundary: Option<[BoundaryEdge; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryStatus {
    Visible,
    OuterClipped,
    LocalObstruction,
    WeakSignal,
    InsufficientCoverage,
}

#[derive(Clone, Debug, Serialize)]
pub struct BoundaryEdge {
    pub status: BoundaryStatus,
    pub outer_visible: usize,
    pub inner_visible: usize,
    pub sampled: usize,
    pub expected: usize,
}

#[derive(Clone)]
struct Frame {
    size: [u32; 2],
    light: Vec<u8>,
    at: Instant,
}

struct Request {
    command: Command,
    expires: Instant,
    ready_at: Option<Instant>,
    frame: Option<Arc<Frame>>,
    regional: Option<Arc<Sampler>>,
    samples: Option<Result<Vec<Option<Rgb>>, &'static str>>,
    settings: MeasurementSettings,
    captured: u8,
    light_sum: Vec<u16>,
    regional_sum: Vec<Option<Rgb>>,
}

#[derive(Default)]
struct State {
    serial: u32,
    settings: MeasurementSettings,
    active: Option<Request>,
    baseline: Option<Arc<Frame>>,
}

#[derive(Clone, Default)]
pub struct Session(Arc<Mutex<State>>);

#[derive(Serialize)]
pub struct Observation {
    pub point: Point,
    pub strength: f32,
    pub area_pixels: usize,
}

impl Session {
    pub fn configure(&self, settings: MeasurementSettings) -> bool {
        if !(100..=3000).contains(&settings.settling_ms) || !(1..=12).contains(&settings.frames) {
            return false;
        }
        self.0.lock().unwrap().settings = settings;
        true
    }

    pub fn issue(&self, target: Target, now: Instant) -> Result<Command, &'static str> {
        self.request(target, None, now)
    }

    pub fn issue_patch(
        &self,
        rgb: [u8; 3],
        sampler: Sampler,
        now: Instant,
    ) -> Result<Command, &'static str> {
        self.request(Target::Patch { rgb }, Some(Arc::new(sampler)), now)
    }

    fn request(
        &self,
        target: Target,
        regional: Option<Arc<Sampler>>,
        now: Instant,
    ) -> Result<Command, &'static str> {
        if matches!(target, Target::Patch { .. }) != regional.is_some() {
            return Err("regional patch requires a sampling map");
        }
        if matches!(target, Target::GrayCode { bit: 8.., .. }) {
            return Err("Gray-code bit must be between zero and seven");
        }
        let mut state = self.0.lock().unwrap();
        if let Target::Marker { x, y } = target {
            if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                return Err("marker must be inside the screen");
            }
            if state.baseline.as_ref().is_none_or(|frame| {
                now.saturating_duration_since(frame.at) > Duration::from_secs(180)
            }) {
                return Err("capture a black baseline first");
            }
        } else if matches!(target, Target::Black) {
            state.baseline = None;
        }
        state.serial = state.serial.wrapping_add(1);
        let command = Command {
            id: state.serial,
            target,
        };
        state.active = Some(Request {
            command,
            expires: now + LEASE,
            ready_at: None,
            frame: None,
            regional,
            samples: None,
            settings: state.settings,
            captured: 0,
            light_sum: Vec::new(),
            regional_sum: Vec::new(),
        });
        Ok(command)
    }

    pub fn command(&self, now: Instant) -> Option<Command> {
        self.0
            .lock()
            .unwrap()
            .active
            .as_ref()
            .filter(|request| now < request.expires)
            .map(|request| request.command)
    }

    pub fn acknowledge(&self, id: u32, now: Instant) -> bool {
        let mut state = self.0.lock().unwrap();
        let Some(request) = state
            .active
            .as_mut()
            .filter(|request| request.command.id == id && now < request.expires)
        else {
            return false;
        };
        request
            .ready_at
            .get_or_insert(now + Duration::from_millis(request.settings.settling_ms));
        true
    }

    pub fn cancel(&self) {
        self.0.lock().unwrap().active = None;
    }

    pub(crate) fn pattern(&self, now: Instant) -> Option<Pattern> {
        self.command(now)
            .map(|command| render_target(command.target))
    }

    pub fn validate_pattern(
        &self,
        id: u32,
        now: Instant,
        mesh: &Mesh,
    ) -> Result<Option<PatternValidation>, &'static str> {
        let (target, frame) = {
            let state = self.0.lock().unwrap();
            let request = state
                .active
                .as_ref()
                .filter(|request| request.command.id == id && now < request.expires)
                .ok_or("pattern request expired or was replaced")?;
            (request.command.target, request.frame.clone())
        };
        let Some(frame) = frame else { return Ok(None) };
        if frame.size != mesh.image_size() {
            return Err("pattern validation geometry does not match the camera frame");
        }
        if !matches!(
            target,
            Target::Boundary | Target::Ramp | Target::Checkerboard | Target::GrayCode { .. }
        ) {
            return Err("pattern has no spatial validation grid");
        }
        let pattern = render_target(target);
        let observe = |point| {
            let pixel = mesh.map(point)?;
            let offset =
                pixel.y.round() as usize * frame.size[0] as usize + pixel.x.round() as usize;
            let brightness = f64::from(*frame.light.get(offset)?);
            Some((
                f64::from(luminance(pattern_color(pattern, point))),
                brightness,
            ))
        };
        let mut pairs = Vec::new();
        let mut edges = None;
        let mut boundary = None;
        if matches!(target, Target::Boundary) {
            let mut correlations = [None; 4];
            boundary = Some(std::array::from_fn(|side| {
                let mut side_pairs = Vec::new();
                let mut probes = Vec::new();
                for step in 3..38 {
                    let along = step as f32 / 40.0;
                    let observed = [0.012, 0.024, 0.044, 0.065].map(|inset| {
                        let point = match side {
                            0 => Point { x: along, y: inset },
                            1 => Point {
                                x: 1.0 - inset,
                                y: along,
                            },
                            2 => Point {
                                x: along,
                                y: 1.0 - inset,
                            },
                            _ => Point { x: inset, y: along },
                        };
                        observe(point)
                    });
                    side_pairs.extend(observed.into_iter().flatten());
                    probes.push(observed.map(|sample| sample.map(|(_, actual)| actual)));
                }
                pairs.extend(&side_pairs);
                correlations[side] = spatial_correlation(&side_pairs);
                classify_boundary(&probes)
            }));
            edges = Some(correlations);
        } else {
            for y in 0..37 {
                for x in 0..67 {
                    // Offsets deliberately avoid regular divisors in the projected patterns.
                    pairs.extend(observe(Point {
                        x: (x as f32 + 0.37) / 67.0,
                        y: (y as f32 + 0.61) / 37.0,
                    }));
                }
            }
        }
        let spatial_correlation = spatial_correlation(&pairs).unwrap_or(0.0);
        let matched = spatial_correlation >= 0.62
            && edges.is_none_or(|edges| {
                edges
                    .into_iter()
                    .all(|edge| edge.is_some_and(|r| r >= 0.50))
            });
        let matched = matched
            && boundary.as_ref().is_none_or(|edges| {
                edges
                    .iter()
                    .all(|edge| edge.status == BoundaryStatus::Visible)
            });
        Ok(Some(PatternValidation {
            samples: pairs.len(),
            spatial_correlation,
            matched,
            edges,
            boundary,
        }))
    }

    pub(crate) fn offer(&self, at: Instant, size: [u32; 2], rgb: &[Rgb]) {
        let eligible = |request: &Request| {
            request.frame.is_none()
                && request.samples.is_none()
                && at < request.expires
                && request.ready_at.is_some_and(|ready| at >= ready)
        };
        let id = self
            .0
            .lock()
            .unwrap()
            .active
            .as_ref()
            .filter(|request| eligible(request))
            .map(|request| (request.command.id, request.regional.clone()));
        let Some((id, regional)) = id else { return };
        if let Some(sampler) = regional {
            let samples = sampler.measure(size, rgb);
            let mut state = self.0.lock().unwrap();
            if let Some(request) = state
                .active
                .as_mut()
                .filter(|request| request.command.id == id && eligible(request))
            {
                match samples {
                    Err(error) => request.samples = Some(Err(error)),
                    Ok(samples) => {
                        if request.captured == 0 {
                            request.regional_sum = samples;
                        } else {
                            for (sum, sample) in request.regional_sum.iter_mut().zip(samples) {
                                *sum = sum.zip(sample).map(|(sum, sample)| {
                                    std::array::from_fn(|channel| sum[channel] + sample[channel])
                                });
                            }
                        }
                        request.captured += 1;
                        if request.captured == request.settings.frames {
                            let mut sums = std::mem::take(&mut request.regional_sum);
                            for rgb in sums.iter_mut().flatten() {
                                *rgb = rgb.map(|channel| channel / f32::from(request.captured));
                            }
                            request.samples = Some(Ok(sums));
                        }
                    }
                }
            }
            return;
        }
        let light = rgb
            .iter()
            .map(|&rgb| (255. * luminance(rgb).clamp(0., 1.)).round() as u8);
        let mut state = self.0.lock().unwrap();
        if let Some(request) = state
            .active
            .as_mut()
            .filter(|request| request.command.id == id && eligible(request))
        {
            if request.captured == 0 || request.light_sum.len() != rgb.len() {
                request.light_sum.resize(rgb.len(), 0);
                request.light_sum.fill(0);
                request.captured = 0;
            }
            for (sum, value) in request.light_sum.iter_mut().zip(light) {
                *sum += u16::from(value);
            }
            request.captured += 1;
            if request.captured == request.settings.frames {
                let count = u16::from(request.captured);
                let frame = Arc::new(Frame {
                    size,
                    at,
                    light: std::mem::take(&mut request.light_sum)
                        .into_iter()
                        .map(|sum| ((sum + count / 2) / count) as u8)
                        .collect(),
                });
                request.frame = Some(Arc::clone(&frame));
                if matches!(request.command.target, Target::Black) {
                    state.baseline = Some(frame);
                }
            }
        }
    }

    /// None means that the display has not acknowledged the pattern or the
    /// camera has yet to provide a frame after the settling interval.
    pub fn result(
        &self,
        id: u32,
        now: Instant,
    ) -> Result<Option<Option<Observation>>, &'static str> {
        let (frame, baseline, target) = {
            let state = self.0.lock().unwrap();
            let request = state
                .active
                .as_ref()
                .filter(|request| request.command.id == id && now < request.expires)
                .ok_or("pattern request expired or was replaced")?;
            (
                request.frame.clone(),
                state.baseline.clone(),
                request.command.target,
            )
        };
        let Some(frame) = frame else { return Ok(None) };
        match target {
            Target::Black
            | Target::Checkerboard
            | Target::Boundary
            | Target::Ramp
            | Target::GrayCode { .. } => Ok(Some(None)),
            Target::Patch { .. } => Err("use the regional result for color patches"),
            Target::Marker { .. } => {
                let base = baseline.ok_or("baseline was cleared")?;
                locate(&base, &frame).map(|point| Some(Some(point)))
            }
        }
    }
    pub fn patch_result(
        &self,
        id: u32,
        now: Instant,
    ) -> Result<Option<Vec<Option<Rgb>>>, &'static str> {
        let state = self.0.lock().unwrap();
        let request = state
            .active
            .as_ref()
            .filter(|request| {
                request.command.id == id && now < request.expires && request.regional.is_some()
            })
            .ok_or("patch request expired or was replaced")?;
        request.samples.clone().transpose()
    }
}

fn render_target(target: Target) -> Pattern {
    match target {
        Target::Black => Pattern::Solid([0.; 3]),
        Target::Checkerboard => Pattern::Checkerboard,
        Target::Boundary => Pattern::Boundary,
        Target::Ramp => Pattern::Ramp,
        Target::GrayCode {
            vertical,
            bit,
            inverse,
        } => Pattern::GrayCode {
            vertical,
            bit,
            inverse,
        },
        Target::Marker { x, y } => Pattern::Marker(Point { x, y }),
        Target::Patch { rgb } => {
            Pattern::Solid(rgb.map(|v| Transfer::Srgb.linearize(f32::from(v) / 255.0)))
        }
    }
}

fn classify_boundary(probes: &[[Option<f64>; 4]]) -> BoundaryEdge {
    const MIN_CONTRAST: f64 = 12.0;
    let mut sampled = 0;
    let mut outer_visible = 0;
    let mut inner_visible = 0;
    let mut missing_streak = 0;
    let mut longest_gap = 0;
    for probe in probes {
        let [
            Some(outer),
            Some(outer_reference),
            Some(inner),
            Some(inner_reference),
        ] = *probe
        else {
            missing_streak = 0;
            continue;
        };
        sampled += 1;
        let outer = outer - outer_reference >= MIN_CONTRAST;
        let inner = inner - inner_reference >= MIN_CONTRAST;
        outer_visible += usize::from(outer);
        inner_visible += usize::from(inner);
        if outer && inner {
            missing_streak = 0;
        } else {
            missing_streak += 1;
            longest_gap = longest_gap.max(missing_streak);
        }
    }
    let status = if sampled * 4 < probes.len() * 3 {
        BoundaryStatus::InsufficientCoverage
    } else if outer_visible * 4 < sampled && inner_visible * 5 >= sampled * 4 {
        BoundaryStatus::OuterClipped
    } else if outer_visible * 4 < sampled && inner_visible * 4 < sampled {
        BoundaryStatus::WeakSignal
    } else if longest_gap >= 3 || outer_visible * 5 < sampled * 4 || inner_visible * 5 < sampled * 4
    {
        BoundaryStatus::LocalObstruction
    } else {
        BoundaryStatus::Visible
    };
    BoundaryEdge {
        status,
        outer_visible,
        inner_visible,
        sampled,
        expected: probes.len(),
    }
}

fn spatial_correlation(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < 24 {
        return None;
    }
    let count = pairs.len() as f64;
    let (mut expected, mut actual, mut expected_sq, mut actual_sq, mut joint) =
        (0., 0., 0., 0., 0.);
    for &(a, b) in pairs {
        expected += a;
        actual += b;
        expected_sq += a * a;
        actual_sq += b * b;
        joint += a * b;
    }
    let expected_variance = expected_sq - expected * expected / count;
    let actual_variance = actual_sq - actual * actual / count;
    if expected_variance <= 0.0001 || actual_variance / count < 9.0 {
        return None;
    }
    Some(
        ((joint - expected * actual / count) / (expected_variance * actual_variance).sqrt())
            .clamp(-1.0, 1.0),
    )
}

fn locate(base: &Frame, frame: &Frame) -> Result<Observation, &'static str> {
    if base.size != frame.size || base.light.len() != frame.light.len() {
        return Err("camera mode changed during calibration");
    }
    let [width, height] = frame.size.map(|n| n as usize);
    let delta = |i: usize| frame.light[i].saturating_sub(base.light[i]);
    let peak = (0..frame.light.len()).map(delta).max().unwrap_or(0);
    if peak < 28 {
        return Err("marker has insufficient contrast");
    }
    let threshold = (peak / 2).max(24);
    let mut visited = vec![false; frame.light.len()];
    let mut queue = Vec::new();
    let mut largest = (0usize, 0f64, 0f64, 0f64);
    let mut second = 0;
    for start in 0..frame.light.len() {
        if visited[start] || delta(start) < threshold {
            continue;
        }
        visited[start] = true;
        queue.push(start);
        let mut component = (0usize, 0f64, 0f64, 0f64);
        while let Some(i) = queue.pop() {
            let (x, y) = (i % width, i / width);
            let w = f64::from(delta(i));
            component.0 += 1;
            component.1 += w * x as f64;
            component.2 += w * y as f64;
            component.3 += w;
            if component.0 > frame.light.len() / 50 {
                return Err("too much of the image changed to isolate a marker");
            }
            for neighbor in [
                (x > 0).then(|| i - 1),
                (x + 1 < width).then(|| i + 1),
                (y > 0).then(|| i - width),
                (y + 1 < height).then(|| i + width),
            ]
            .into_iter()
            .flatten()
            {
                if !visited[neighbor] && delta(neighbor) >= threshold {
                    visited[neighbor] = true;
                    queue.push(neighbor);
                }
            }
        }
        if component.0 > largest.0 {
            second = largest.0;
            largest = component;
        } else {
            second = second.max(component.0);
        }
    }
    let (area, x, y, weight) = largest;
    if area < 4 || second * 2 >= area {
        return Err("marker is too small or ambiguous");
    }
    Ok(Observation {
        point: Point {
            x: (x / weight) as f32,
            y: (y / weight) as f32,
        },
        strength: weight as f32 / (area as f32 * 255.),
        area_pixels: area,
    })
}

#[cfg(test)]
mod tests {
    const SETTLE: Duration = Duration::from_millis(DEFAULT_SETTLING_MS);

    #[test]
    fn boundary_diagnostics_separate_clipping_obstruction_and_camera_coverage() {
        let size = [480, 300];
        let full = [
            Some(Point { x: 0., y: 0. }),
            Some(Point { x: 479., y: 0. }),
            Some(Point { x: 0., y: 299. }),
            Some(Point { x: 479., y: 299. }),
        ];
        let mesh = Mesh::new(2, 2, size, &full, 1.0).unwrap();
        let partial = Mesh::new(2, 2, size, &[full[0], full[1], None, full[3]], 1.0).unwrap();
        let frame = |altered| {
            (0..size[1])
                .flat_map(|y| {
                    (0..size[0]).map(move |x| {
                        let p = Point {
                            x: x as f32 / 479.0,
                            y: y as f32 / 299.0,
                        };
                        if altered && (p.y < 0.02 || (p.x > 0.93 && (0.3..0.6).contains(&p.y))) {
                            [0.; 3]
                        } else {
                            pattern_color(Pattern::Boundary, p)
                        }
                    })
                })
                .collect::<Vec<_>>()
        };
        let session = Session::default();
        let now = Instant::now();
        let measure = |mesh: &Mesh, altered, now| {
            let id = session.issue(Target::Boundary, now).unwrap().id;
            assert!(session.acknowledge(id, now));
            session.offer(now + SETTLE, size, &frame(altered));
            session
                .validate_pattern(id, now + SETTLE, mesh)
                .unwrap()
                .unwrap()
        };

        let visible = measure(&mesh, false, now);
        assert!(visible.matched);
        let altered = measure(&mesh, true, now + Duration::from_secs(1));
        assert!(!altered.matched);
        let edges = altered.boundary.unwrap();
        assert_eq!(edges[0].status, BoundaryStatus::OuterClipped);
        assert_eq!(edges[1].status, BoundaryStatus::LocalObstruction);
        assert_eq!(edges[2].status, BoundaryStatus::Visible);
        let missing = measure(&partial, false, now + Duration::from_secs(2));
        assert_eq!(
            missing.boundary.unwrap()[3].status,
            BoundaryStatus::InsufficientCoverage
        );
    }

    #[test]
    fn camera_validation_distinguishes_checkerboard_from_an_inverted_pattern() {
        let size = [240, 144];
        let observations = [
            Some(Point { x: 0., y: 0. }),
            Some(Point { x: 239., y: 0. }),
            Some(Point { x: 0., y: 143. }),
            Some(Point { x: 239., y: 143. }),
        ];
        let mesh = Mesh::new(2, 2, size, &observations, 1.0).unwrap();
        let frame = |inverted| {
            (0..size[1])
                .flat_map(|y| {
                    (0..size[0]).map(move |x| {
                        let point = Point {
                            x: x as f32 / 239.0,
                            y: y as f32 / 143.0,
                        };
                        pattern_color(Pattern::Checkerboard, point)
                            .map(|value| if inverted { 1.0 - value } else { value })
                    })
                })
                .collect::<Vec<_>>()
        };
        let session = Session::default();
        let now = Instant::now();
        for (index, inverted) in [false, true].into_iter().enumerate() {
            let now = now + Duration::from_secs(index as u64);
            let id = session.issue(Target::Checkerboard, now).unwrap().id;
            assert!(session.acknowledge(id, now));
            session.offer(now + SETTLE, size, &frame(inverted));
            let result = session
                .validate_pattern(id, now + SETTLE, &mesh)
                .unwrap()
                .unwrap();
            assert_eq!(result.matched, !inverted);
        }
    }

    #[test]
    fn measurement_averages_only_frames_after_acknowledgment_and_settling() {
        let session = Session::default();
        assert!(session.configure(MeasurementSettings {
            settling_ms: 900,
            frames: 3
        }));
        let now = Instant::now();
        let command = session.issue(Target::Black, now).unwrap();
        let size = [2, 2];
        assert!(session.acknowledge(command.id, now));
        session.offer(now + Duration::from_millis(899), size, &[[1.; 3]; 4]);
        for (offset, level) in [(900, 0.0), (910, 0.25), (920, 0.5)] {
            let time = now + Duration::from_millis(offset);
            assert!(session.result(command.id, time).unwrap().is_none());
            session.offer(time, size, &[[level; 3]; 4]);
        }
        let state = session.0.lock().unwrap();
        assert_eq!(state.baseline.as_ref().unwrap().light, [64; 4]);
    }
    use super::*;

    #[test]
    fn only_accepts_matching_ack_and_frames_after_settling() {
        let session = Session::default();
        let t = Instant::now();
        let baseline = session.issue(Target::Black, t).unwrap();
        let size = [100, 100];
        let black = vec![[0.; 3]; 10_000];
        assert!(!session.acknowledge(baseline.id + 1, t));
        session.offer(t + SETTLE, size, &black);
        assert!(session.result(baseline.id, t + SETTLE).unwrap().is_none());
        assert!(session.acknowledge(baseline.id, t));
        session.offer(t + SETTLE - Duration::from_millis(1), size, &black);
        assert!(session.result(baseline.id, t + SETTLE).unwrap().is_none());
        session.offer(t + SETTLE, size, &black);
        assert!(matches!(
            session.result(baseline.id, t + SETTLE),
            Ok(Some(None))
        ));
        let marker = session
            .issue(Target::Marker { x: 0.5, y: 0.25 }, t + SETTLE)
            .unwrap();
        let mut lit = black.clone();
        for row in 24..27 {
            lit[row * 100 + 49..row * 100 + 52].fill([1.; 3]);
        }
        assert!(session.acknowledge(marker.id, t + SETTLE));
        session.offer(t + SETTLE * 2, size, &lit);
        let point = session
            .result(marker.id, t + SETTLE * 2)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(point.point, Point { x: 50., y: 25. });

        let ambiguous = session
            .issue(Target::Marker { x: 0.5, y: 0.25 }, t + SETTLE * 2)
            .unwrap();
        for row in 36..39 {
            lit[row * 100 + 59..row * 100 + 62].fill([1.; 3]);
        }
        session.acknowledge(ambiguous.id, t + SETTLE * 2);
        session.offer(t + SETTLE * 3, size, &lit);
        assert!(session.result(ambiguous.id, t + SETTLE * 3).is_err());
    }
}
