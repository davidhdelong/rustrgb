//! Server-owned grid scan. The administrator client observes the scan and sends commands.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    calibration::{Mesh, Point},
    color::Regional,
    decode::Transfer,
    display::DisplaySession,
    marker::{PatternValidation, Session, Target},
    regional::{GRID, Measurements, Patch, Sampler},
    runtime::Snapshots,
    synthetic::Rgb,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Idle,
    Running,
    Paused,
    Complete,
    Canceled,
    Failed,
}

#[derive(Clone, Default, Serialize)]
pub struct Status {
    phase: Phase,
    grid: [usize; 2],
    completed: usize,
    observations: Vec<Option<Point>>,
    error: Option<&'static str>,
    gray_code: Option<Vec<GrayResult>>,
    color: Option<ColorStatus>,
    total: usize,
}

#[derive(Clone, Serialize)]
struct GrayResult {
    id: u32,
    target: Target,
    validation: PatternValidation,
}

#[derive(Clone, Default, Serialize)]
struct ColorStatus {
    result: Option<Regional>,
    rejected: Vec<[u8; 3]>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Pause,
    Resume,
    Cancel,
    Restart,
}

#[derive(Default)]
struct State {
    status: Status,
    worker_alive: bool,
    outstanding: Option<(u32, Target)>,
    need_baseline: bool,
    plan: Option<Plan>,
    measurements: Option<Measurements>,
}

#[derive(Clone)]
pub enum Plan {
    Grid([usize; 2]),
    GrayCode(Arc<Mesh>),
    Color(Arc<Sampler>),
}

const GRAY_PATTERNS: usize = 32;
const COLOR_PATCHES: [[u8; 3]; 10] = [
    [0, 0, 0],
    [188, 0, 0],
    [0, 188, 0],
    [0, 0, 188],
    [188, 188, 0],
    [0, 188, 188],
    [188, 0, 188],
    [188, 188, 188],
    [128, 128, 128],
    [96, 96, 96],
];

#[derive(Clone, Default)]
pub struct GridScan(Arc<Mutex<State>>);

impl GridScan {
    pub fn status(&self) -> Status {
        self.0.lock().unwrap().status.clone()
    }

    pub fn while_idle<T>(&self, action: impl FnOnce() -> T) -> Option<T> {
        let state = self.0.lock().unwrap();
        (!matches!(state.status.phase, Phase::Running | Phase::Paused)).then(action)
    }

    pub fn control(
        &self,
        action: Action,
        plan: Option<Plan>,
        session: Session,
        display: DisplaySession,
        snapshots: Snapshots,
        shutdown: Arc<AtomicBool>,
    ) -> Result<Status, &'static str> {
        let mut state = self.0.lock().unwrap();
        let phase = state.status.phase;
        match action {
            Action::Start | Action::Restart => {
                if matches!(action, Action::Start)
                    && matches!(phase, Phase::Running | Phase::Paused)
                {
                    return Err("a calibration scan is already active");
                }
                if !display.paired() || !snapshots.read().live {
                    return Err("pair the display and wait for live camera capture");
                }
                let plan = plan
                    .or_else(|| state.plan.clone())
                    .unwrap_or(Plan::Grid(state.status.grid));
                let status = match &plan {
                    Plan::Grid(grid) => {
                        if !grid.iter().all(|side| (2..=65).contains(side)) {
                            return Err("grid must contain 2–65 points per axis");
                        }
                        let total = grid[0] * grid[1];
                        Status {
                            grid: *grid,
                            total,
                            observations: vec![None; total],
                            ..Status::default()
                        }
                    }
                    Plan::GrayCode(_) => Status {
                        total: GRAY_PATTERNS,
                        gray_code: Some(Vec::with_capacity(GRAY_PATTERNS)),
                        ..Status::default()
                    },
                    Plan::Color(_) => Status {
                        total: COLOR_PATCHES.len(),
                        color: Some(ColorStatus::default()),
                        ..Status::default()
                    },
                };
                session.cancel();
                state.status = status;
                state.status.phase = Phase::Running;
                state.plan = Some(plan);
                state.measurements = None;
                state.outstanding = None;
                state.need_baseline = true;
            }
            Action::Pause if phase == Phase::Running => {
                session.cancel();
                state.status.phase = Phase::Paused;
                state.outstanding = None;
                state.need_baseline = true;
            }
            Action::Resume if phase == Phase::Paused => {
                if !display.paired() || !snapshots.read().live {
                    return Err("pair the display and wait for live camera capture");
                }
                state.status.phase = Phase::Running;
            }
            Action::Cancel if matches!(phase, Phase::Running | Phase::Paused) => {
                session.cancel();
                state.outstanding = None;
                state.status.phase = Phase::Canceled;
            }
            _ => return Err("scan command is unavailable in the current state"),
        }
        if state.status.phase == Phase::Running && !state.worker_alive {
            state.worker_alive = true;
            let scan = self.clone();
            tokio::task::spawn_blocking(move || {
                loop {
                    {
                        let mut state = scan.0.lock().unwrap();
                        if shutdown.load(Ordering::Relaxed) {
                            state.status.phase = Phase::Canceled;
                            session.cancel();
                        }
                        if state.status.phase == Phase::Running
                            && let Err(error) = advance(&mut state, &session, &display, &snapshots)
                        {
                            state.status.phase = Phase::Failed;
                            state.status.error = Some(error);
                            session.cancel();
                        }
                        if state.status.phase != Phase::Running {
                            state.worker_alive = false;
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            });
        }
        Ok(state.status.clone())
    }
}

fn advance(
    state: &mut State,
    session: &Session,
    display: &DisplaySession,
    snapshots: &Snapshots,
) -> Result<(), &'static str> {
    if !display.paired() {
        return Err("calibration display disconnected");
    }
    if let Some((id, _)) = state.outstanding
        && display
            .pattern_geometry(id)
            .is_some_and(|geometry| !geometry.fills_screen())
    {
        return Err("the browser viewport does not fill the reported screen");
    }
    if !snapshots.read().live {
        return Err("camera stopped providing live frames");
    }
    let now = Instant::now();
    match state.plan.clone() {
        Some(Plan::GrayCode(mesh)) => return advance_gray_code(state, session, now, &mesh),
        Some(Plan::Color(sampler)) => return advance_color(state, session, now, &sampler),
        _ => {}
    }
    let index = state.status.completed;
    if let Some((id, target)) = state.outstanding {
        match session.result(id, now) {
            Ok(None) => return Ok(()),
            Ok(Some(observation)) => {
                if matches!(target, Target::Black) {
                    state.need_baseline = false;
                } else {
                    state.status.observations[index] =
                        observation.map(|observation| observation.point);
                    state.status.completed += 1;
                }
            }
            Err(
                "marker has insufficient contrast"
                | "too much of the image changed to isolate a marker"
                | "marker is too small or ambiguous",
            ) if matches!(target, Target::Marker { .. }) => {
                state.status.completed += 1;
            }
            Err(error) => return Err(error),
        }
        state.outstanding = None;
        if state.status.completed == state.status.total {
            session.cancel();
            state.status.phase = Phase::Complete;
        } else if state.status.completed != index && state.status.completed.is_multiple_of(40) {
            state.need_baseline = true;
        }
        return Ok(());
    }
    let [columns, rows] = state.status.grid;
    let target = if state.need_baseline {
        Target::Black
    } else {
        Target::Marker {
            x: (index % columns) as f32 / (columns - 1) as f32,
            y: (index / columns) as f32 / (rows - 1) as f32,
        }
    };
    let command = session.issue(target, now)?;
    state.outstanding = Some((command.id, target));
    Ok(())
}

fn advance_gray_code(
    state: &mut State,
    session: &Session,
    now: Instant,
    mesh: &Mesh,
) -> Result<(), &'static str> {
    if let Some((id, target)) = state.outstanding {
        let Some(validation) = session.validate_pattern(id, now, mesh)? else {
            return Ok(());
        };
        let results = state
            .status
            .gray_code
            .as_mut()
            .ok_or("missing diagnostic results")?;
        results.push(GrayResult {
            id,
            target,
            validation,
        });
        state.status.completed += 1;
        state.outstanding = None;
        if state.status.completed == GRAY_PATTERNS {
            state.status.phase = Phase::Complete;
            session.cancel();
        }
    } else {
        let index = state.status.completed;
        let target = Target::GrayCode {
            vertical: index < GRAY_PATTERNS / 2,
            bit: 7 - ((index / 2) % 8) as u8,
            inverse: !index.is_multiple_of(2),
        };
        let command = session.issue(target, now)?;
        state.outstanding = Some((command.id, target));
    }
    Ok(())
}

fn advance_color(
    state: &mut State,
    session: &Session,
    now: Instant,
    sampler: &Sampler,
) -> Result<(), &'static str> {
    let index = state.status.completed;
    let rgb = if state.need_baseline {
        COLOR_PATCHES[0]
    } else {
        COLOR_PATCHES[index]
    };
    if let Some((id, _)) = state.outstanding {
        let Some(samples) = session.patch_result(id, now)? else {
            return Ok(());
        };
        state.outstanding = None;
        if state.need_baseline {
            if let Some(measurements) = &mut state.measurements {
                // Retain the initial black reference for fitting patches captured before pause.
                // Require the display and camera baseline to remain consistent after resuming.
                let mut differences: Vec<_> = measurements
                    .black
                    .iter()
                    .zip(&samples)
                    .filter_map(|(old, new)| {
                        Some(
                            old.as_ref()?
                                .iter()
                                .zip(new.as_ref()?)
                                .map(|(a, b)| (a - b).abs())
                                .fold(0.0_f32, f32::max),
                        )
                    })
                    .collect();
                differences.sort_unstable_by(f32::total_cmp);
                if differences
                    .get(differences.len() / 2)
                    .is_none_or(|delta| *delta > 0.05)
                {
                    return Err("black reference changed during pause; restart color measurement");
                }
            } else {
                state.measurements = Some(Measurements {
                    grid: GRID,
                    black: samples,
                    patches: Vec::new(),
                });
                state.status.completed += 1;
            }
            state.need_baseline = false;
        } else {
            let expected = rgb.map(|value| Transfer::Srgb.linearize(f32::from(value) / 255.0));
            let measurements = state
                .measurements
                .as_mut()
                .ok_or("missing black reference")?;
            let color = state
                .status
                .color
                .as_mut()
                .ok_or("missing color scan status")?;
            if matches_color(rgb, &measurements.black, &samples) {
                measurements.patches.push(Patch { expected, samples });
            } else {
                color.rejected.push(rgb);
            }
            state.status.completed += 1;
            if state.status.completed == COLOR_PATCHES.len() {
                session.cancel();
                color.result = Some(measurements.fit()?);
                state.status.phase = Phase::Complete;
            }
        }
    } else {
        let command = session.issue_patch(rgb, sampler.clone(), now)?;
        state.outstanding = Some((command.id, command.target));
    }
    Ok(())
}

fn matches_color(rgb: [u8; 3], black: &[Option<Rgb>], samples: &[Option<Rgb>]) -> bool {
    let mut comparable = 0;
    let mut matched = 0;
    for (background, sample) in black.iter().zip(samples) {
        let (Some(background), Some(sample)) = (background, sample) else {
            continue;
        };
        comparable += 1;
        let signal: Rgb =
            std::array::from_fn(|channel| (sample[channel] - background[channel]).max(0.0));
        let active = (0..3)
            .filter(|&channel| rgb[channel] > 0)
            .map(|channel| signal[channel])
            .fold(f32::INFINITY, f32::min);
        let inactive = (0..3)
            .filter(|&channel| rgb[channel] == 0)
            .map(|channel| signal[channel])
            .fold(0.0, f32::max);
        if active > 0.012 && active > inactive * 1.15 {
            matched += 1;
        }
    }
    comparable >= 4 && matched * 3 >= comparable * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_patch_verification_rejects_swapped_and_unlit_patterns() {
        let black = [Some([0.03, 0.02, 0.01]); 6];
        assert!(matches_color(
            [188, 0, 0],
            &black,
            &[Some([0.38, 0.08, 0.04]); 6]
        ));
        assert!(!matches_color(
            [188, 0, 0],
            &black,
            &[Some([0.09, 0.38, 0.04]); 6]
        ));
        assert!(!matches_color([188, 0, 0], &black, &black));
        assert!(!matches_color([188, 0, 0], &black, &[None; 6]));
    }
}
