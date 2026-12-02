use crate::{
    config::Config,
    stream::{Mapping, Output},
    track::Reader,
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::fmt;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{RwLock, mpsc},
    time::{Instant, sleep_until},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Stopped,
    Playing,
    Paused,
    Buffering,
}
impl Mode {
    fn moving(self) -> bool {
        self == Self::Playing
    }
}

pub struct Observation {
    pub title: String,
    pub filename: String,
    pub device: String,
    pub fire_tv_address: Option<std::net::IpAddr>,
    pub path: Option<PathBuf>,
    pub position: f64,
    pub duration: f64,
    pub mode: Mode,
    pub issue: Option<String>,
    pub observed: Instant,
}
pub enum Command {
    Start(PathBuf),
    Pause,
    Resume,
    Seek(f64),
    Stop,
    Test(String),
    Plex(Option<Observation>),
    PlexError(String),
    FireTv(std::net::IpAddr, Instant, crate::fire_tv::Sample),
    Configured,
    Shutdown(tokio::sync::oneshot::Sender<()>),
}
#[derive(Clone, Serialize, Default)]
pub struct Status {
    pub owner: String,
    pub title: String,
    pub filename: String,
    pub device: String,
    pub state: Mode,
    pub seconds: f64,
    pub duration: f64,
    pub hdr: String,
    pub aspect: Option<f32>,
    pub available: bool,
    pub streaming: bool,
    pub live: bool,
    pub fps: f64,
    pub offset_ms: i64,
    pub drift_ms: i64,
    pub fire_tv_timing: bool,
    pub colors: Vec<u8>,
    pub error: Option<String>,
}
impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Observation")
            .field("device", &self.device)
            .field("filename", &self.filename)
            .finish()
    }
}

#[derive(Clone)]
pub struct Player {
    pub command: mpsc::Sender<Command>,
    pub status: Arc<RwLock<Status>>,
}
#[derive(Clone)]
struct Clock {
    position: f64,
    anchor: Instant,
    mode: Mode,
    rate_adjustment: f64,
    adjust_for: f64,
    last_plex_report: Option<(f64, Instant)>,
    plex_samples: std::collections::VecDeque<(f64, Instant)>,
}
impl Clock {
    fn new(position: f64, anchor: Instant, mode: Mode) -> Self {
        Self {
            position,
            anchor,
            mode,
            rate_adjustment: 0.0,
            adjust_for: 0.0,
            last_plex_report: None,
            plex_samples: Default::default(),
        }
    }
    fn at(&self, now: Instant) -> f64 {
        if !self.mode.moving() {
            return self.position;
        }
        let elapsed = now.saturating_duration_since(self.anchor).as_secs_f64();
        self.position + elapsed + elapsed.min(self.adjust_for) * self.rate_adjustment
    }
    fn rate(&self, now: Instant) -> f64 {
        if now.saturating_duration_since(self.anchor).as_secs_f64() < self.adjust_for {
            1.0 + self.rate_adjustment
        } else {
            1.0
        }
    }
    fn mode(&mut self, mode: Mode, now: Instant) {
        *self = Self::new(self.at(now), now, mode);
    }
    fn seek(&mut self, position: f64, now: Instant) {
        *self = Self::new(position, now, self.mode);
    }
    fn resync(&mut self, position: f64, now: Instant, mode: Mode) -> f64 {
        let current = self.at(now);
        let drift = position - current;
        if self.mode != mode || drift.abs() > 1.5 || (!mode.moving() && drift.abs() > 0.05) {
            *self = Self::new(position, now, mode);
        } else if mode.moving() {
            let adjust_for = (drift.abs() / 0.08).max(3.0);
            *self = Self::new(current, now, mode);
            self.adjust_for = adjust_for;
            self.rate_adjustment = drift / adjust_for;
        }
        drift
    }

    fn follow_plex(
        &mut self,
        position: f64,
        observed: Instant,
        now: Instant,
        mode: Mode,
        prefer_device_clock: bool,
    ) -> Option<(f64, bool)> {
        let mode_changed = self.mode != mode;
        // Plex can return a cached position for several polls while the client
        // is playing. Keep the local clock running until the client reports again.
        let previous = self.last_plex_report.replace((position, observed));
        if !mode_changed && previous.is_some_and(|(time, _)| time == position) {
            return None;
        }
        let since_prior_poll = previous
            .map(|(_, past)| observed.saturating_duration_since(past))
            .unwrap_or_default();
        // A regular update arrived somewhere between two polls. Compensate
        // half of that window without guessing after a gap or a state change.
        let sample_age = if !mode_changed && since_prior_poll <= Duration::from_millis(500) {
            since_prior_poll.as_secs_f64() / 2.0
        } else {
            0.0
        };
        let sample_time = observed
            .checked_sub(Duration::from_secs_f64(sample_age))
            .unwrap_or(observed);
        let mut position_now = position
            + if mode.moving() {
                now.saturating_duration_since(sample_time).as_secs_f64()
            } else {
                0.0
            };
        let backward_seek =
            !mode_changed && previous.is_some_and(|(last, _)| last - position > 0.5);
        let mut samples = std::mem::take(&mut self.plex_samples);
        let forward_seek = samples.back().is_some_and(|&(last, time)| {
            position - last > sample_time.saturating_duration_since(time).as_secs_f64() + 2.0
        });
        if mode_changed || backward_seek || forward_seek {
            samples.clear();
        }
        if mode.moving() {
            samples.push_back((position, sample_time));
            if samples.len() > 3 {
                samples.pop_front();
            }
            // Compare fresh reports at the same instant so one late report
            // cannot drag the lighting clock away from the other two.
            if samples.len() == 3 {
                let mut predictions = [0.0; 3];
                for (value, &(offset, time)) in predictions.iter_mut().zip(&samples) {
                    *value = offset + now.saturating_duration_since(time).as_secs_f64();
                }
                predictions.sort_by(f64::total_cmp);
                position_now = predictions[1];
            }
        }
        let seek = backward_seek || forward_seek;
        let use_plex_clock = !prefer_device_clock || mode_changed || seek;
        let drift = if !use_plex_clock {
            position_now - self.at(now)
        } else if seek {
            let drift = position_now - self.at(now);
            *self = Self::new(position_now, now, mode);
            drift
        } else {
            self.resync(position_now, now, mode)
        };
        self.plex_samples = samples;
        self.last_plex_report = Some((position, observed));
        Some((
            drift,
            mode_changed || seek || (use_plex_clock && drift.abs() > 1.5),
        ))
    }
}

struct Active {
    reader: Option<Reader>,
    live: Option<crate::live::Live>,
    mapping: Mapping,
    output: Output,
    clock: Clock,
    fire_tv_address: Option<std::net::IpAddr>,
    last_fire_tv: Option<Instant>,
    meta: Status,
    due: Instant,
    last_frame: Option<u64>,
    zone_rgb: Vec<u8>,
    pattern: Option<String>,
    physical: Vec<u8>,
}
impl Active {
    async fn start(
        config: &Config,
        client: &reqwest::Client,
        path: Option<PathBuf>,
        obs: Option<&Observation>,
        pattern: Option<String>,
        active: &mut Option<Self>,
    ) -> Result<Self> {
        let source = async {
            let (reader, live) = match path {
                Some(path) => match Reader::open(config, &path).await {
                    Ok(reader) => (Some(reader), None),
                    Err(_)
                        if obs.is_some_and(|value| {
                            value.duration.is_finite() && value.duration > 0.0
                        }) =>
                    {
                        (None, Some(crate::live::Live::new(config.clone(), path)))
                    }
                    Err(error) => return Err(error),
                },
                None => (None, None),
            };
            let zones = reader.as_ref().map_or_else(
                || {
                    if live.is_some() {
                        config.processing.zones
                    } else {
                        [1; 4]
                    }
                },
                |reader| reader.meta.zones,
            );
            let mut layout = config.controller.clone();
            if pattern.is_some() {
                layout.blend_corners = false;
            }
            Ok::<_, anyhow::Error>((reader, live, Mapping::new(&layout, zones)?))
        }
        .await;
        let (reader, live, mapping) = match source {
            Ok(source) => source,
            Err(error) => {
                stop(active).await;
                return Err(error);
            }
        };
        // Reuse our socket and sequence during a handoff. A new session would
        // have to wait for the firmware's 500 ms lease even after a stop.
        let output = match active.take() {
            Some(previous) if previous.output.settings == config.controller => previous.output,
            previous => {
                if let Some(previous) = previous {
                    let same_host = previous.output.settings.host == config.controller.host;
                    previous.output.stop().await;
                    if same_host {
                        tokio::time::sleep(Duration::from_millis(510)).await;
                    }
                }
                Output::open(client, &config.controller).await?
            }
        };
        let now = Instant::now();
        let clock = obs.map_or_else(
            || Clock::new(0.0, now, Mode::Playing),
            |v| Clock {
                last_plex_report: Some((v.position, v.observed)),
                ..Clock::new(v.position, v.observed, v.mode)
            },
        );
        let (filename, hdr, duration, fps) = if let (true, Some(obs)) = (live.is_some(), obs) {
            (
                obs.filename.clone(),
                String::new(),
                obs.duration,
                f64::from(config.processing.fps),
            )
        } else {
            reader.as_ref().map_or_else(
                || ("Test pattern".into(), String::new(), 120.0, 24.0),
                |r| {
                    (
                        r.meta.filename.clone(),
                        r.meta.hdr.clone(),
                        r.meta.track_duration(),
                        f64::from(r.meta.fps[0]) / f64::from(r.meta.fps[1]),
                    )
                },
            )
        };
        let meta = Status {
            live: live.is_some(),
            owner: if obs.is_some() { "plex" } else { "manual" }.into(),
            title: obs.map_or_else(|| filename.clone(), |v| v.title.clone()),
            filename,
            device: obs.map_or_else(String::new, |v| v.device.clone()),
            state: clock.mode,
            seconds: clock.at(now),
            duration,
            hdr,
            available: live.is_none(),
            streaming: true,
            fps,
            ..Default::default()
        };
        Ok(Self {
            reader,
            live,
            mapping,
            output,
            clock,
            fire_tv_address: obs.and_then(|value| value.fire_tv_address),
            last_fire_tv: None,
            meta,
            due: now,
            last_frame: None,
            zone_rgb: vec![],
            pattern,
            physical: vec![],
        })
    }
    async fn tick(&mut self, config: &Config) -> Result<bool> {
        let now = Instant::now();
        let at = self.clock.at(now);
        self.meta.fire_tv_timing = self.clock.mode.moving()
            && self
                .last_fire_tv
                .is_some_and(|sample| now - sample < Duration::from_secs(2));
        if at >= self.meta.duration && self.clock.mode.moving() {
            return Ok(false);
        }
        if self.meta.owner == "plex" && self.clock.mode == Mode::Paused {
            if self.meta.streaming {
                self.output.release().await;
            }
            self.meta.streaming = false;
            self.meta.colors.clear();
            self.meta.seconds = at.clamp(0.0, self.meta.duration);
            self.meta.state = Mode::Paused;
            self.due = now + Duration::from_millis(200);
            return Ok(true);
        }
        let fps = self.meta.fps;
        let shifted = at
            + if self.pattern.is_none() {
                config.offset_ms as f64 / 1000.0
            } else {
                0.0
            };
        let seconds = shifted.clamp(0.0, self.meta.duration);
        let mut stream_index = (seconds * fps).floor() as u64;
        if let Some(reader) = self.reader.as_mut() {
            stream_index = stream_index.min(reader.meta.frames - 1);
            if self.last_frame != Some(stream_index) {
                self.last_frame = Some(reader.frame_index(stream_index, &mut self.zone_rgb).await?);
            }
            self.meta.aspect = reader
                .meta
                .transitions
                .get(
                    reader
                        .meta
                        .transitions
                        .partition_point(|t| t.frame <= stream_index)
                        .saturating_sub(1),
                )
                .map(|t| t.crop.ratio());
        } else if let Some(live) = self.live.as_mut() {
            stream_index = stream_index.min((self.meta.duration * fps).ceil() as u64 - 1);
            if let Some(frame) = live.sample(stream_index)? {
                self.last_frame = Some(frame.index);
                self.zone_rgb = frame.colors;
                self.meta.aspect = Some(frame.aspect);
            }
            let ready = self.last_frame.is_some_and(|last| {
                last <= stream_index && stream_index - last <= (fps / 6.0) as u64
            });
            if !ready {
                if self.meta.streaming {
                    self.output.release().await;
                }
                self.meta.streaming = false;
                self.meta.colors.clear();
                self.meta.seconds = at;
                self.meta.state = self.clock.mode;
                self.meta.offset_ms = config.offset_ms;
                self.due = now + Duration::from_millis(25);
                return Ok(true);
            }
        } else if let Some(pattern) = &self.pattern {
            self.zone_rgb = test_colors(pattern);
        }
        self.mapping
            .colors(&self.zone_rgb, config.intensity, &mut self.physical);
        if self.pattern.as_deref() == Some("moving") {
            let pixels = self.physical.len() / 3;
            self.physical.fill(0);
            let led = (at * fps / 2.0) as usize % pixels;
            self.physical[led * 3..][..3].fill((90.0 * config.intensity).round() as u8);
        }
        self.output.send(&self.physical).await?;
        self.meta.streaming = true;
        self.meta.seconds = at.clamp(0.0, self.meta.duration);
        self.meta.state = self.clock.mode;
        self.meta.offset_ms = config.offset_ms;
        self.meta.colors = self.physical.clone();
        // Calculate the next presentation boundary from the anchored clock.
        // When late, send the current frame once and skip the missed frames.
        self.due = if self.clock.mode.moving() {
            let next = if self.pattern.is_none() && shifted >= self.meta.duration {
                shifted + 1.0 / fps
            } else {
                (stream_index + 1) as f64 / fps
            };
            now + Duration::from_secs_f64(
                ((next - shifted) / self.clock.rate(now)).clamp(0.001, 0.15),
            )
        } else {
            now + Duration::from_millis(200)
        };
        Ok(true)
    }
}
fn test_colors(kind: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for edge in 0..4 {
        let color = match kind {
            "red" => [90, 0, 0],
            "green" => [0, 90, 0],
            "blue" => [0, 0, 90],
            "edges" => [[90, 0, 0], [0, 90, 0], [0, 0, 90], [90, 50, 0]][edge],
            "top" | "right" | "bottom" | "left" => {
                if ["top", "right", "bottom", "left"][edge] == kind {
                    [90; 3]
                } else {
                    [0; 3]
                }
            }
            "full" => [255; 3],
            _ => [90; 3],
        };
        out.extend_from_slice(&color);
    }
    out
}

impl Player {
    pub fn new(config: Arc<RwLock<Config>>, client: reqwest::Client) -> Self {
        let (command, rx) = mpsc::channel(32);
        let status = Arc::new(RwLock::new(Status::default()));
        tokio::spawn(run(config, client, rx, status.clone()));
        Self { command, status }
    }
    pub async fn send(&self, command: Command) -> Result<()> {
        self.command
            .send(command)
            .await
            .map_err(|_| anyhow::anyhow!("Playback task stopped"))
    }
}

async fn stop(active: &mut Option<Active>) {
    if let Some(session) = active.take() {
        session.output.stop().await;
    }
}
fn observed(o: &Observation, error: Option<String>) -> Status {
    Status {
        owner: "plex".into(),
        title: o.title.clone(),
        filename: o.filename.clone(),
        device: o.device.clone(),
        state: o.mode,
        seconds: o.position,
        duration: o.duration,
        error,
        ..Default::default()
    }
}
async fn run(
    config: Arc<RwLock<Config>>,
    client: reqwest::Client,
    mut rx: mpsc::Receiver<Command>,
    status: Arc<RwLock<Status>>,
) {
    let mut active: Option<Active> = None;
    let mut plex_path: Option<PathBuf> = None;
    let mut retry_after = Instant::now();
    let mut errors_since = None;
    loop {
        let due = active
            .as_ref()
            .map_or(Instant::now() + Duration::from_secs(86400), |v| v.due);
        tokio::select! {
            _=sleep_until(due),if active.is_some()=>{
                let config=config.read().await;
                let result=active.as_mut().unwrap().tick(&config).await;
                match result {
                    Ok(true)=>*status.write().await=active.as_ref().unwrap().meta.clone(),
                    result=>{
                        let error=result.err().map(|e|format!("{e:#}"));
                        let previous = active.as_ref().unwrap().meta.clone();
                        stop(&mut active).await;
                        retry_after = Instant::now() + Duration::from_secs(4);
                        *status.write().await=Status{error, streaming:false, colors:vec![], ..previous};
                    }
                }
            }
            command=rx.recv()=>{
                let Some(command)=command else {stop(&mut active).await;break};
                let is_manual=active.as_ref().is_some_and(|v| v.meta.owner=="manual");
                let now=Instant::now();
                match command {
                    Command::Start(path)=>{
                        let config=config.read().await.clone();
                        match Active::start(&config,&client,Some(path),None,None,&mut active).await {
                            Ok(value)=>{*status.write().await=value.meta.clone();active=Some(value);}
                            Err(e)=>*status.write().await=Status{error:Some(format!("{e:#}")),..Default::default()},
                        }
                    }
                    Command::Test(pattern)=>{
                        let config=config.read().await.clone();
                        match Active::start(&config,&client,None,None,Some(pattern),&mut active).await {
                            Ok(value)=>{*status.write().await=value.meta.clone();active=Some(value);}
                            Err(e)=>*status.write().await=Status{error:Some(format!("{e:#}")),..Default::default()},
                        }
                    }
                    Command::Pause|Command::Resume|Command::Seek(_) if is_manual=>{
                        let value=active.as_mut().unwrap();
                        match command {
                            Command::Pause=>value.clock.mode(Mode::Paused,now),
                            Command::Resume=>value.clock.mode(Mode::Playing,now),
                            Command::Seek(v)=>value.clock.seek(v.clamp(0.0,(value.meta.duration-1.0/value.meta.fps).max(0.0)),now),
                            _=>{}
                        }
                        value.due=now;
                    }
                    Command::Shutdown(done)=>{
                        stop(&mut active).await;
                        let _ = done.send(());
                        break;
                    }
                    Command::Stop=>{
                        stop(&mut active).await;
                        plex_path=None;
                        retry_after=now+Duration::from_millis(550);
                        *status.write().await=Status::default();
                    }
                    Command::Configured=>{
                        let config = config.read().await;
                        if let Some(value) = active.as_mut() {
                            let controller_changed = value.output.settings != config.controller;
                            if controller_changed || (!is_manual && !config.plex.automatic) {
                                let mut visible = value.meta.clone();
                                visible.streaming = false;
                                visible.colors.clear();
                                stop(&mut active).await;
                                plex_path = None;
                                *status.write().await = visible;
                            } else {
                                value.due = now;
                            }
                        }
                    }
                    Command::FireTv(peer, received, sample) if !is_manual=>{
                        if let Some(value) = active.as_mut()
                            && value.clock.mode.moving()
                            && value.fire_tv_address.map(|ip| ip.to_canonical()) == Some(peer)
                            && let Some(correction) = sample.correction(
                                &value.meta.title, value.meta.duration, value.clock.at(now),
                                now.saturating_duration_since(received),
                            )
                        {
                            value.clock.position = value.clock.at(now);
                            value.clock.anchor = now;
                            value.clock.adjust_for = 2.0;
                            value.clock.rate_adjustment = correction / 2.0;
                            value.last_fire_tv = Some(now);
                        }
                    }
                    Command::Plex(observation) if !is_manual=>{
                        errors_since=None;
                        let Some(obs)=observation else {
                            stop(&mut active).await;
                            plex_path=None;
                            *status.write().await=Status::default();
                            continue
                        };
                        let config=config.read().await.clone();
                        if !config.plex.automatic || obs.path.is_none() {
                            stop(&mut active).await;
                            plex_path=None;
                            *status.write().await=observed(&obs,obs.issue.clone());
                            continue
                        }
                        if plex_path==obs.path && let Some(value)=active.as_mut() {
                            let prefer_fire_tv = value.last_fire_tv.is_some_and(|at| now - at < Duration::from_secs(2));
                            if let Some((drift, refresh)) = value.clock.follow_plex(obs.position, obs.observed, now, obs.mode, prefer_fire_tv) {
                                value.meta.drift_ms=(drift*1000.0) as i64;
                                if refresh {
                                    value.last_fire_tv = None;
                                    if let Some(live) = value.live.as_mut()
                                        && (drift.abs() > 0.5 || (value.last_frame.is_some() && value.meta.seconds > value.clock.at(now)))
                                    {
                                        live.reset();
                                        value.last_frame = None;
                                    }
                                    value.due=now;
                                }
                            }
                            value.meta.error=None;
                        }else if now>=retry_after || plex_path!=obs.path {
                            plex_path=obs.path.clone();
                            match Active::start(&config,&client,obs.path.clone(),Some(&obs),None,&mut active).await {
                                Ok(value)=>{*status.write().await=value.meta.clone();active=Some(value);}
                                Err(error)=>{
                                    *status.write().await=observed(&obs,Some(format!("{error:#}")));
                                    retry_after=now+Duration::from_secs(4);
                                }
                            }
                        }
                    }
                    Command::PlexError(error) if !is_manual=>{
                        let since=*errors_since.get_or_insert(now);
                        if now-since>=Duration::from_secs(4) {
                            stop(&mut active).await;
                            plex_path=None;
                            let mut visible=status.write().await;
                            visible.streaming=false;
                            visible.colors.clear();
                        }else if let Some(value)=active.as_mut() {
                            value.clock.mode(Mode::Buffering,now);
                            value.meta.error=Some(error.clone());
                        }
                        status.write().await.error=Some(error);
                    }
                    _=>{}
                }
            }
        }
    }
}

pub fn checked_seek(seconds: f64) -> Result<Command> {
    ensure!(
        seconds.is_finite() && seconds >= 0.0,
        "Invalid seek position"
    );
    Ok(Command::Seek(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_freezes_slews_and_seeks_both_ways() {
        let now = Instant::now();
        let mut clock = Clock::new(20.0, now, Mode::Playing);
        let then = now + Duration::from_secs(2);
        assert_eq!(clock.at(then), 22.0);
        assert!((clock.resync(22.2, then, Mode::Playing) - 0.2).abs() < 0.001);
        assert!(clock.rate(then) > 1.0 && clock.at(then) == 22.0);
        let later = then + Duration::from_secs(10);
        assert_eq!(clock.rate(later), 1.0);
        assert!((clock.at(later) - 32.2).abs() < 0.001);
        clock.resync(8.0, then, Mode::Paused);
        assert_eq!(clock.at(then + Duration::from_secs(3)), 8.0);
        clock.resync(65.0, then, Mode::Playing);
        assert_eq!(clock.at(then), 65.0);
    }

    #[test]
    fn plex_clock_advances_between_repeated_positions_and_handles_pause_and_seek() {
        let start = Instant::now();
        let mut clock = Clock::new(30.0, start, Mode::Playing);
        clock.follow_plex(30.0, start, start, Mode::Playing, false);
        for seconds in 1..10 {
            let now = start + Duration::from_secs(seconds);
            assert!(
                clock
                    .follow_plex(30.0, now, now, Mode::Playing, false)
                    .is_none()
            );
            assert_eq!(clock.at(now), 30.0 + seconds as f64);
        }
        let next = start + Duration::from_secs(10);
        assert_eq!(
            clock.follow_plex(40.0, next, next, Mode::Playing, false),
            Some((0.0, false))
        );
        let now = next + Duration::from_secs(1);
        assert_eq!(
            clock.follow_plex(40.0, now, now, Mode::Paused, false),
            Some((-1.0, true))
        );
        let seek = now + Duration::from_secs(1);
        assert_eq!(
            clock.follow_plex(20.0, seek, seek, Mode::Playing, false),
            Some((-20.0, true))
        );
    }

    #[test]
    fn plex_clock_accounts_for_the_poll_window_between_fresh_reports() {
        let start = Instant::now();
        let mut clock = Clock::new(20.0, start, Mode::Playing);
        clock.follow_plex(20.0, start, start, Mode::Playing, false);
        let before = start + Duration::from_millis(9_875);
        assert!(
            clock
                .follow_plex(20.0, before, before, Mode::Playing, false)
                .is_none()
        );
        let after = start + Duration::from_millis(10_125);
        let (drift, seek) = clock
            .follow_plex(30.0, after, after, Mode::Playing, false)
            .unwrap();
        assert!(drift.abs() < 0.001 && !seek);
        assert_eq!(clock.rate(after), 1.0);
    }

    #[test]
    fn plex_clock_filters_a_late_report_but_accepts_a_forward_seek() {
        let start = Instant::now();
        let mut clock = Clock::new(30.0, start, Mode::Playing);
        for (elapsed, position) in [(0, 30.0), (10, 40.0), (21, 50.0)] {
            let now = start + Duration::from_secs(elapsed);
            let (drift, seek) = clock
                .follow_plex(position, now, now, Mode::Playing, false)
                .unwrap();
            assert!(drift.abs() < 0.001 && !seek);
        }
        let now = start + Duration::from_secs(22);
        let (_, seek) = clock
            .follow_plex(80.0, now, now, Mode::Playing, false)
            .unwrap();
        assert!(seek);
        assert_eq!(clock.at(now), 80.0);
    }

    #[test]
    fn fresh_fire_tv_clock_ignores_plex_jitter_but_plex_still_handles_seeks() {
        let at = Instant::now();
        let mut clock = Clock::new(30.0, at, Mode::Playing);
        clock.follow_plex(30.0, at, at, Mode::Playing, false);
        let now = at + Duration::from_secs(10);
        assert!(
            !clock
                .follow_plex(39.4, now, now, Mode::Playing, true)
                .unwrap()
                .1
        );
        assert_eq!(clock.at(now), 40.0);
        assert_eq!(clock.rate(now), 1.0);
        let seek = now + Duration::from_secs(1);
        assert!(
            clock
                .follow_plex(90.0, seek, seek, Mode::Playing, true)
                .unwrap()
                .1
        );
        assert_eq!(clock.at(seek), 90.0);
    }

    #[tokio::test]
    async fn udp_handoff_preserves_session_and_sends_stop() -> Result<()> {
        use tokio::{net::UdpSocket, time::timeout};
        let udp = UdpSocket::bind("127.0.0.1:0").await?;
        let mut config = Config::default();
        config.controller.host = "127.0.0.1".into();
        config.controller.manual = true;
        config.controller.port = udp.local_addr()?.port();
        let player = Player::new(Arc::new(RwLock::new(config)), reqwest::Client::new());
        let mut bytes = [0; 1232];
        let wait = Duration::from_secs(2);
        player.send(Command::Test("red".into())).await?;
        let (n, addr) = timeout(wait, udp.recv_from(&mut bytes)).await??;
        assert_eq!(n, 822);
        assert_eq!(&bytes[..4], b"RGB1");
        assert_eq!(&bytes[8..12], &1u32.to_be_bytes());
        assert!(
            bytes[12..n]
                .as_chunks::<3>()
                .0
                .iter()
                .all(|c| *c == [90, 0, 0])
        );
        let session = <[u8; 4]>::try_from(&bytes[4..8])?;
        player.send(Command::Test("green".into())).await?;
        loop {
            let (n, next) = timeout(wait, udp.recv_from(&mut bytes)).await??;
            assert_eq!(next, addr);
            assert_eq!(&bytes[4..8], &session);
            assert_eq!(n, 822);
            if bytes[12..15] == [0, 90, 0] {
                break;
            }
        }
        player.send(Command::Stop).await?;
        while timeout(wait, udp.recv(&mut bytes)).await?? != 12 {}
        assert_eq!(&bytes[..8], &[b"RGB1", session.as_slice()].concat());
        Ok(())
    }
}
