//! Synchronize a TV pattern with one fresh camera frame, and locate its marker.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    calibration::Point,
    color::luminance,
    decode::Transfer,
    regional::Sampler,
    synthetic::{Pattern, Rgb},
};

const LEASE: Duration = Duration::from_secs(15);
const SETTLE: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Black,
    Marker { x: f32, y: f32 },
    Patch { rgb: [u8; 3] },
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Command {
    pub id: u32,
    pub target: Target,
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
}

#[derive(Default)]
struct State {
    serial: u32,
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
        request.ready_at.get_or_insert(now + SETTLE);
        true
    }

    pub fn cancel(&self) {
        self.0.lock().unwrap().active = None;
    }

    pub(crate) fn pattern(&self, now: Instant) -> Option<Pattern> {
        self.command(now).map(|command| match command.target {
            Target::Black => Pattern::Solid([0.; 3]),
            Target::Marker { x, y } => Pattern::Marker(Point { x, y }),
            Target::Patch { rgb } => {
                Pattern::Solid(rgb.map(|v| Transfer::Srgb.linearize(f32::from(v) / 255.0)))
            }
        })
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
                request.samples = Some(samples);
            }
            return;
        }
        let frame = Arc::new(Frame {
            size,
            at,
            light: rgb
                .iter()
                .map(|&rgb| (255. * luminance(rgb).clamp(0., 1.)).round() as u8)
                .collect(),
        });
        let mut state = self.0.lock().unwrap();
        if let Some(request) = state
            .active
            .as_mut()
            .filter(|request| request.command.id == id && eligible(request))
        {
            request.frame = Some(Arc::clone(&frame));
            if matches!(request.command.target, Target::Black) {
                state.baseline = Some(frame);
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
            Target::Black => Ok(Some(None)),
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
