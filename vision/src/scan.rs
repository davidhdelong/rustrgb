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
    calibration::Point,
    display::DisplaySession,
    marker::{Session, Target},
    runtime::Snapshots,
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
}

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
        grid: Option<[usize; 2]>,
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
                    return Err("a grid scan is already active");
                }
                let grid = grid.unwrap_or(state.status.grid);
                if !grid.into_iter().all(|side| (2..=65).contains(&side)) {
                    return Err("grid must contain 2–65 points per axis");
                }
                if !display.paired() || !snapshots.read().live {
                    return Err("pair the display and wait for live camera capture");
                }
                session.cancel();
                state.status = Status {
                    phase: Phase::Running,
                    grid,
                    observations: vec![None; grid[0] * grid[1]],
                    ..Status::default()
                };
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
    if !snapshots.read().live {
        return Err("camera stopped providing live frames");
    }
    let now = Instant::now();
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
        if state.status.completed == state.status.observations.len() {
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
