//! Camera and LED worker. Consumers observe a single replaceable snapshot.
use std::{
    io::{self, ErrorKind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    bars::{Crop, Detector, Settings as BarSettings},
    calibration::Mesh,
    color::{Color, Regional},
    diagnostics::{Level, Log},
    fallback::{LossPolicy, ShutdownPolicy},
    flicker::Meter,
    marker::Session,
    output::Output,
    processing::render_colors,
    sampling::{Method, SamplingMap, Zone},
    scenario::Scenario,
    synthetic::{Camera, Effects, Pattern, Rgb},
    temporal::{Filter, Timing},
};

pub trait Source {
    fn read(&mut self, timeout: Duration, pixels: &mut Vec<Rgb>) -> io::Result<u32>;

    /// Negotiated interval in seconds as a numerator and denominator.
    fn negotiated_interval(&self) -> Option<[u32; 2]> {
        None
    }

    fn read_timed(
        &mut self,
        timeout: Duration,
        pixels: &mut Vec<Rgb>,
        started: Instant,
    ) -> io::Result<(u32, Instant)> {
        self.read(timeout, pixels).map(|skipped| (skipped, started))
    }
}

impl Source for Box<dyn Source> {
    fn negotiated_interval(&self) -> Option<[u32; 2]> {
        (**self).negotiated_interval()
    }

    fn read(&mut self, timeout: Duration, pixels: &mut Vec<Rgb>) -> io::Result<u32> {
        (**self).read(timeout, pixels)
    }

    fn read_timed(
        &mut self,
        timeout: Duration,
        pixels: &mut Vec<Rgb>,
        started: Instant,
    ) -> io::Result<(u32, Instant)> {
        (**self).read_timed(timeout, pixels, started)
    }
}

pub struct SyntheticSource {
    pub camera: Camera,
    pub period: Duration,
    pub effects: Effects,
    next_at: Instant,
    started: Instant,
    calibration: Option<Session>,
    scenario: Option<Scenario>,
    frame_index: u64,
}

impl SyntheticSource {
    pub fn new(camera: Camera, period: Duration, effects: Effects) -> Self {
        let now = Instant::now();
        Self {
            camera,
            period,
            effects,
            next_at: now,
            started: now,
            calibration: None,
            scenario: None,
            frame_index: 0,
        }
    }
}

impl SyntheticSource {
    pub fn with_scenario(mut self, scenario: Scenario) -> Self {
        self.scenario = Some(scenario);
        self
    }

    pub fn with_calibration(mut self, session: Session) -> Self {
        self.calibration = Some(session);
        self
    }
}

impl Source for SyntheticSource {
    fn read(&mut self, timeout: Duration, pixels: &mut Vec<Rgb>) -> io::Result<u32> {
        let deadline = Instant::now() + timeout;
        let mut skipped = 0u32;
        let now = loop {
            let now = Instant::now();
            if self
                .scenario
                .as_ref()
                .is_some_and(|scenario| scenario.offline(now))
            {
                return Err(ErrorKind::NotConnected.into());
            }
            let wait = self.next_at.saturating_duration_since(now);
            if self.next_at > deadline {
                thread::sleep(deadline.saturating_duration_since(now));
                return Err(ErrorKind::TimedOut.into());
            }
            thread::sleep(wait);
            let now = Instant::now();
            if self
                .scenario
                .as_ref()
                .is_some_and(|scenario| scenario.offline(now))
            {
                return Err(ErrorKind::NotConnected.into());
            }
            self.frame_index = self.frame_index.wrapping_add(1);
            self.next_at = (self.next_at + self.period).max(now);
            if self
                .scenario
                .as_ref()
                .is_some_and(|scenario| scenario.drop_frame(self.frame_index))
            {
                skipped = skipped.saturating_add(1);
            } else {
                break now;
            }
        };
        let elapsed = self
            .scenario
            .as_ref()
            .map_or_else(|| self.started.elapsed(), |scenario| scenario.elapsed(now));
        let sequence = elapsed.as_nanos() / self.period.as_nanos().max(1);
        let pattern = match (elapsed.as_secs() / 4) % 3 {
            0 => Pattern::Bars,
            1 => Pattern::Checkerboard,
            _ => Pattern::Solid([0.03, 0.15, 0.45]),
        };
        let pattern = self
            .calibration
            .as_ref()
            .and_then(|session| session.pattern(Instant::now()))
            .unwrap_or(pattern);
        self.camera.render(
            pattern,
            self.effects,
            sequence as u64,
            elapsed.as_secs_f32(),
            pixels,
        );
        Ok(skipped)
    }
}

#[cfg(target_os = "linux")]
impl Source for crate::camera::Camera {
    fn negotiated_interval(&self) -> Option<[u32; 2]> {
        let interval = self.mode().interval;
        (!interval.contains(&0)).then_some(interval)
    }

    fn read(&mut self, timeout: Duration, pixels: &mut Vec<Rgb>) -> io::Result<u32> {
        self.next(timeout, pixels)
            .map(|frame| frame.skipped_since_last)
    }

    fn read_timed(
        &mut self,
        timeout: Duration,
        pixels: &mut Vec<Rgb>,
        started: Instant,
    ) -> io::Result<(u32, Instant)> {
        self.next(timeout, pixels).map(|frame| {
            (
                frame.skipped_since_last,
                frame.captured_at.unwrap_or(started),
            )
        })
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Snapshot {
    pub live: bool,
    pub reconnects: u64,
    pub frames: u64,
    pub captured: u64,
    pub skipped: u64,
    pub invalid_frames: u64,
    pub negotiated_interval: Option<[u32; 2]>,
    pub sent: u64,
    pub network_errors: u64,
    pub fallback_sent: u64,
    pub camera_fallback: Option<LossPolicy>,
    pub crop: Crop,
    pub processing_us: u64,
    pub capture_read_us: Option<u64>,
    pub capture_interval_us: Option<u64>,
    pub last_error: Option<String>,
    pub leds: Vec<Option<[u8; 3]>>,
    pub before_color: Vec<Option<[u8; 3]>>,
    pub color_revision: u64,
    pub preview_revision: u64,
    pub identifying_led: Option<usize>,
    pub profile_name: Option<String>,
    #[serde(skip)]
    pub preview: Option<Arc<[u8]>>,
    #[serde(skip)]
    last_frame: Option<Instant>,
    #[serde(skip)]
    stale_after: Option<Duration>,
    #[serde(skip)]
    pub sampling_map: Option<Arc<SamplingMap>>,
}

#[derive(Clone)]
pub struct Options {
    pub output_period: Duration,
    pub camera_timeout: Duration,
    pub reconnect_delay: Duration,
    pub on_camera_loss: LossPolicy,
    pub on_shutdown: ShutdownPolicy,
    pub color: Color,
    pub log_level: Level,
    pub timing: Timing,
    pub adaptive_sampling: Option<AdaptiveSampling>,
    pub calibration: Option<Session>,
    pub profile_name: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            output_period: Duration::from_micros(16_667),
            camera_timeout: Duration::from_millis(250),
            reconnect_delay: Duration::from_secs(1),
            on_camera_loss: LossPolicy::Release,
            on_shutdown: ShutdownPolicy::Release,
            color: Color::default(),
            log_level: Level::Info,
            timing: Timing::default(),
            adaptive_sampling: None,
            calibration: None,
            profile_name: None,
        }
    }
}

#[derive(Clone)]
pub struct AdaptiveSampling {
    pub mesh: Arc<Mesh>,
    pub layout: Vec<Zone>,
    pub depths: [f32; 2],
    pub density: [usize; 2],
    pub settings: BarSettings,
}

impl AdaptiveSampling {
    fn build(&self, crop: Crop) -> Result<SamplingMap, &'static str> {
        SamplingMap::cropped(
            &self.mesh,
            self.mesh.image_size(),
            &self.layout,
            self.depths,
            self.density,
            crop,
        )
    }
}

pub struct PreparedCalibration {
    name: String,
    base: SamplingMap,
    adaptive: Option<(Detector, AdaptiveSampling)>,
}

#[derive(Clone)]
pub struct CalibrationUpdate {
    pending: Arc<Mutex<Option<PreparedCalibration>>>,
    image_size: [u32; 2],
    count: usize,
}

impl CalibrationUpdate {
    pub fn prepare(
        &self,
        geometry: AdaptiveSampling,
        name: String,
    ) -> Result<PreparedCalibration, &'static str> {
        let base = geometry.build(Crop::default())?;
        if base.image_size() != self.image_size || base.zones().len() != self.count {
            return Err("calibration does not match the running worker");
        }
        let adaptive = if geometry.settings.enabled {
            Some((Detector::new(&geometry.mesh, geometry.settings)?, geometry))
        } else {
            None
        };
        Ok(PreparedCalibration {
            name,
            base,
            adaptive,
        })
    }

    pub fn publish(&self, prepared: PreparedCalibration) {
        *self.pending.lock().unwrap() = Some(prepared);
    }
}

#[derive(Clone)]
pub struct Snapshots(Arc<Mutex<Arc<Snapshot>>>, Duration);

impl Snapshots {
    pub fn read(&self) -> Arc<Snapshot> {
        let snapshot = Arc::clone(&self.0.lock().unwrap());
        if snapshot.live
            && snapshot
                .last_frame
                .is_some_and(|time| time.elapsed() > snapshot.stale_after.unwrap_or(self.1))
        {
            let mut stale = (*snapshot).clone();
            stale.live = false;
            stale.negotiated_interval = None;
            stale.capture_read_us = None;
            stale.capture_interval_us = None;
            stale.identifying_led = None;
            stale.leds.clear();
            stale.before_color.clear();
            stale.preview = None;
            stale.last_error = Some("frame worker stopped publishing".into());
            return Arc::new(stale);
        }
        snapshot
    }
}

#[derive(Clone)]
pub struct ColorControl(Arc<Mutex<(u64, Arc<Color>)>>);

impl ColorControl {
    fn new(initial: Color) -> Self {
        Self(Arc::new(Mutex::new((0, Arc::new(initial)))))
    }

    pub fn read(&self) -> (u64, Arc<Color>) {
        let state = self.0.lock().unwrap();
        (state.0, Arc::clone(&state.1))
    }

    pub fn apply(&self, color: Color) -> Result<u64, &'static str> {
        color.validate()?;
        let mut state = self.0.lock().unwrap();
        state.0 = state.0.wrapping_add(1);
        state.1 = Arc::new(color);
        Ok(state.0)
    }
    pub fn apply_regional(&self, regional: Option<Regional>) -> Result<u64, &'static str> {
        let mut state = self.0.lock().unwrap();
        let color = Color {
            regional,
            ..(*state.1).clone()
        };
        color.validate()?;
        state.0 = state.0.wrapping_add(1);
        state.1 = Arc::new(color);
        Ok(state.0)
    }
}

#[derive(Clone)]
pub struct LedIdentification {
    count: usize,
    request: Arc<Mutex<Option<(usize, Instant)>>>,
}

impl LedIdentification {
    pub fn start(&self, index: usize) -> bool {
        if index >= self.count {
            return false;
        }
        *self.request.lock().unwrap() = Some((index, Instant::now() + Duration::from_secs(2)));
        true
    }

    pub fn cancel(&self) {
        *self.request.lock().unwrap() = None;
    }

    fn active(&self, now: Instant) -> Option<usize> {
        self.request
            .lock()
            .unwrap()
            .and_then(|(index, expires)| (now < expires).then_some(index))
    }
}

pub struct Worker {
    identification: LedIdentification,
    latest: Snapshots,
    calibration_update: CalibrationUpdate,
    color_control: ColorControl,
    diagnostics: Log,
    flicker: Meter,
    shutdown: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
    heartbeat: Arc<Mutex<Instant>>,
}

impl Worker {
    pub fn start<S, F>(
        mut open: F,
        map: SamplingMap,
        method: Method,
        mut output: Option<Output>,
        options: Options,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<Self>
    where
        S: Source + 'static,
        F: FnMut() -> io::Result<S> + Send + 'static,
    {
        if [
            options.output_period,
            options.camera_timeout,
            options.reconnect_delay,
        ]
        .into_iter()
        .any(|duration| duration.is_zero())
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "runtime intervals must be nonzero",
            ));
        }
        options
            .on_camera_loss
            .validate()
            .map_err(|message| io::Error::new(ErrorKind::InvalidInput, message))?;
        options
            .color
            .validate()
            .map_err(|message| io::Error::new(ErrorKind::InvalidInput, message))?;
        let mut filter = Filter::new(options.timing, map.zones().len())
            .map_err(|message| io::Error::new(ErrorKind::InvalidInput, message))?;
        let mut adaptive = options
            .adaptive_sampling
            .as_ref()
            .filter(|adaptive| adaptive.settings.enabled)
            .map(|adaptive| {
                let detector = Detector::new(&adaptive.mesh, adaptive.settings)?;
                let base = adaptive.build(Crop::default())?;
                if base.image_size() != map.image_size() || base.zones().len() != map.zones().len()
                {
                    return Err("adaptive sampling does not match the base map");
                }
                Ok((detector, adaptive.clone()))
            })
            .transpose()
            .map_err(|message| io::Error::new(ErrorKind::InvalidInput, message))?;

        let calibration_update = CalibrationUpdate {
            pending: Arc::new(Mutex::new(None)),
            image_size: map.image_size(),
            count: map.zones().len(),
        };
        let pending = Arc::clone(&calibration_update.pending);
        let mut map = Arc::new(map);
        let initial = Snapshot {
            sampling_map: Some(Arc::clone(&map)),
            profile_name: options.profile_name.clone(),
            ..Snapshot::default()
        };
        let latest = Arc::new(Mutex::new(Arc::new(initial.clone())));
        let publish_to = Arc::clone(&latest);
        let color_control = ColorControl::new(options.color);
        let color_updates = color_control.clone();
        let diagnostics = Log::new(options.log_level);
        let events = diagnostics.clone();
        let flicker = Meter::default();
        let measure_flicker = flicker.clone();
        let stop = Arc::clone(&shutdown);
        let frame_deadline = options.camera_timeout.max(Duration::from_secs(1));
        let output_tolerance = (options.output_period / 8).min(Duration::from_millis(2));
        let publish_deadline = options.camera_timeout + frame_deadline;
        let identification = LedIdentification {
            count: map.zones().len(),
            request: Arc::default(),
        };
        let identify = identification.clone();
        let heartbeat = Arc::new(Mutex::new(Instant::now()));
        let pulse = Arc::clone(&heartbeat);
        let task = thread::Builder::new()
            .name("vision-light".into())
            .spawn(move || {
                let mut stats = initial;
                let publish = |stats: &Snapshot| {
                    let snapshot = Arc::new(stats.clone());
                    *publish_to.lock().unwrap() = snapshot;
                };
                let (_, mut color) = color_updates.read();
                let corrections_for = |map: &SamplingMap, color: &Color| {
                    map.zones()
                        .iter()
                        .map(|zone| color.correction_at(zone.center))
                        .collect::<Vec<_>>()
                };
                let mut base_corrections = corrections_for(&map, &color);
                let mut active: Option<(Arc<SamplingMap>, Vec<_>)> = None;
                let mut pixels = Vec::new();
                let count = map.zones().len();
                let mut linear = vec![None; count];
                let mut rgb = vec![[0; 3]; count];
                let mut transmitted = vec![[0; 3]; count];
                let mut sending = false;
                let mut sent_identification = false;
                let mut next_output = Instant::now();
                let mut next_preview = next_output;
                let mut calibration_active = false;
                let mut opened_before = false;
                while !stop.load(Ordering::Relaxed) {
                    *pulse.lock().unwrap() = Instant::now();
                    match open() {
                        Ok(mut source) => {
                            stats.negotiated_interval = source.negotiated_interval();
                            // Allow a full frame period when a driver falls back to a lower rate.
                            let camera_timeout = stats
                                .negotiated_interval
                                .filter(|interval| !interval.contains(&0))
                                .map_or(options.camera_timeout, |[numerator, denominator]| {
                                    let period = Duration::from_secs_f64(
                                        f64::from(numerator) / f64::from(denominator),
                                    );
                                    options.camera_timeout.max(
                                        (period + Duration::from_millis(50))
                                            .min(Duration::from_secs(5)),
                                    )
                                });
                            stats.stale_after = Some(camera_timeout + frame_deadline);
                            if opened_before {
                                stats.reconnects += 1;
                            }
                            opened_before = true;
                            let mut invalid_streak = 0;
                            let mut previous_capture: Option<Instant> = None;
                            while !stop.load(Ordering::Relaxed) {
                                let (revision, settings) = color_updates.read();
                                if revision != stats.color_revision {
                                    color = settings;
                                    base_corrections = corrections_for(&map, &color);
                                    if let Some((active_map, corrections)) = &mut active {
                                        *corrections = corrections_for(active_map, &color);
                                    }
                                    filter.reset();
                                    stats.color_revision = revision;
                                }
                                let prepared = pending.lock().unwrap().take();
                                if let Some(prepared) = prepared {
                                    map = Arc::new(prepared.base);
                                    stats.sampling_map = Some(Arc::clone(&map));
                                    adaptive = prepared.adaptive;
                                    base_corrections = corrections_for(&map, &color);
                                    active = None;
                                    filter.reset();
                                    stats.crop = Crop::default();
                                    stats.profile_name = Some(prepared.name);
                                }
                                let capture_started = Instant::now();
                                *pulse.lock().unwrap() = capture_started;
                                let (skipped, captured_at) = match source.read_timed(
                                    camera_timeout,
                                    &mut pixels,
                                    capture_started,
                                ) {
                                    Ok(skipped) => skipped,
                                    Err(error) => {
                                        events.record(
                                            Level::Warn,
                                            "camera",
                                            format!("{:?}", error.kind()),
                                        );
                                        stats.last_error = Some(error.to_string());
                                        if error.kind() == ErrorKind::InvalidData {
                                            stats.invalid_frames += 1;
                                            invalid_streak += 1;
                                            if invalid_streak < 3 {
                                                publish(&stats);
                                                continue;
                                            }
                                        }
                                        break;
                                    }
                                };
                                let start = Instant::now();
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let read_time = start.duration_since(capture_started);
                                if read_time > camera_timeout {
                                    let message = "camera returned a frame after its deadline";
                                    events.record(Level::Warn, "camera", message);
                                    stats.last_error = Some(message.into());
                                    break;
                                }
                                invalid_streak = 0;
                                stats.capture_read_us = Some(read_time.as_micros() as u64);
                                stats.capture_interval_us = previous_capture
                                    .replace(captured_at)
                                    .and_then(|previous| {
                                        captured_at.checked_duration_since(previous)
                                    })
                                    .map(|interval| interval.as_micros() as u64);
                                stats.captured += 1;
                                if !stats.live {
                                    events.record(Level::Info, "camera", "capture available");
                                }
                                stats.last_error = None;
                                if let Some(session) = &options.calibration {
                                    session.offer(captured_at, map.image_size(), &pixels);
                                    let active = session.command(start).is_some();
                                    if active
                                        && !calibration_active
                                        && sending
                                        && let Some(output) = &mut output
                                    {
                                        if let Err(error) = output.stop() {
                                            stats.network_errors += 1;
                                            events.record(
                                                Level::Warn,
                                                "network",
                                                format!("{:?}", error.kind()),
                                            );
                                            stats.last_error = Some(error.to_string());
                                        }
                                        sending = false;
                                    }
                                    calibration_active = active;
                                    if active {
                                        identify.cancel();
                                    }
                                }
                                if let Some((detector, geometry)) = &mut adaptive
                                    && let Some(crop) = detector.update(start, &pixels)
                                {
                                    match geometry.build(crop) {
                                        Ok(cropped) => {
                                            stats.crop = crop;
                                            let corrections = corrections_for(&cropped, &color);
                                            let cropped = Arc::new(cropped);
                                            stats.sampling_map = Some(Arc::clone(&cropped));
                                            active = Some((cropped, corrections));
                                        }
                                        Err(error) => {
                                            stats.last_error = Some(error.into());
                                            break;
                                        }
                                    }
                                }
                                let (active_map, corrections) = active
                                    .as_ref()
                                    .map_or((&map, &base_corrections), |(map, corrections)| {
                                        (map, corrections)
                                    });
                                if let Err(error) = active_map.sample(&pixels, method, &mut linear)
                                {
                                    stats.last_error = Some(error.into());
                                    break;
                                }
                                if !calibration_active {
                                    measure_flicker.capture(
                                        captured_at,
                                        &linear,
                                        map.image_size(),
                                        &pixels,
                                    );
                                }
                                stats.live = true;
                                stats.frames += 1;
                                stats.skipped += u64::from(skipped);
                                render_colors(
                                    start,
                                    &mut linear,
                                    corrections,
                                    &color,
                                    &mut filter,
                                    &mut stats.before_color,
                                    &mut stats.leds,
                                );
                                let processing = start.elapsed();
                                stats.processing_us = processing.as_micros() as u64;
                                if processing > frame_deadline {
                                    let message = "frame processing exceeded its deadline";
                                    events.record(Level::Warn, "processing", message);
                                    stats.last_error = Some(message.into());
                                    break;
                                }
                                stats.identifying_led = if calibration_active {
                                    None
                                } else {
                                    identify.active(Instant::now())
                                };
                                if let Some(index) = stats.identifying_led {
                                    stats.leds.fill(Some([0; 3]));
                                    stats.leds[index] = Some([48, 0, 0]);
                                }
                                // Let a slightly early camera frame fill the next output slot.
                                let scheduling_time = start + output_tolerance;
                                if !calibration_active
                                    && scheduling_time >= next_output
                                    && let Some(output) = &mut output
                                {
                                    let late =
                                        scheduling_time.duration_since(next_output).as_nanos();
                                    let period = options.output_period.as_nanos();
                                    let remainder = Duration::new(
                                        ((late % period) / 1_000_000_000) as u64,
                                        ((late % period) % 1_000_000_000) as u32,
                                    );
                                    next_output =
                                        scheduling_time + options.output_period - remainder;
                                    for (dst, src) in rgb.iter_mut().zip(&stats.leds) {
                                        *dst = src.unwrap_or([0; 3]);
                                    }
                                    match output.send(&rgb) {
                                        Ok(()) => {
                                            stats.sent += 1;
                                            transmitted.copy_from_slice(&rgb);
                                            sending = true;
                                            sent_identification = stats.identifying_led.is_some();
                                        }
                                        Err(error) => {
                                            stats.network_errors += 1;
                                            events.record(
                                                Level::Warn,
                                                "network",
                                                format!("{:?}", error.kind()),
                                            );
                                            stats.last_error = Some(error.to_string());
                                        }
                                    }
                                }
                                if start >= next_preview {
                                    stats.preview =
                                        Some(crate::preview::bmp(map.image_size(), &pixels));
                                    stats.preview_revision = stats.frames;
                                    next_preview = start + Duration::from_millis(200);
                                }
                                stats.last_frame = Some(Instant::now());
                                publish(&stats);
                            }
                        }
                        Err(error) => {
                            events.record(
                                Level::Warn,
                                "camera",
                                format!("open: {:?}", error.kind()),
                            );
                            stats.last_error = Some(error.to_string());
                        }
                    }
                    filter.reset();
                    if let Some((detector, _)) = &mut adaptive {
                        detector.reset();
                    }
                    active = None;
                    stats.crop = Crop::default();
                    stats.sampling_map = Some(Arc::clone(&map));
                    identify.cancel();
                    stats.identifying_led = None;
                    stats.live = false;
                    stats.negotiated_interval = None;
                    stats.capture_read_us = None;
                    stats.capture_interval_us = None;
                    stats.leds.clear();
                    stats.before_color.clear();
                    stats.preview = None;
                    let offline_at = Instant::now();
                    let deadline = offline_at + options.reconnect_delay;
                    publish(&stats);
                    if sending && let Some(output) = &mut output {
                        if !stop.load(Ordering::Relaxed) {
                            let duration = options.on_camera_loss.duration();
                            if !duration.is_zero() && !sent_identification {
                                stats.camera_fallback = Some(options.on_camera_loss);
                                publish(&stats);
                                loop {
                                    if stop.load(Ordering::Relaxed)
                                        || options.calibration.as_ref().is_some_and(|session| {
                                            session.command(Instant::now()).is_some()
                                        })
                                    {
                                        break;
                                    }
                                    let elapsed = offline_at.elapsed();
                                    options
                                        .on_camera_loss
                                        .sample(elapsed, &transmitted, &mut rgb);
                                    match output.send(&rgb) {
                                        Ok(()) => stats.fallback_sent += 1,
                                        Err(error) => {
                                            stats.network_errors += 1;
                                            events.record(
                                                Level::Warn,
                                                "network",
                                                format!("fallback: {:?}", error.kind()),
                                            );
                                        }
                                    }
                                    if elapsed >= duration {
                                        break;
                                    }
                                    thread::sleep(
                                        (duration - elapsed).min(Duration::from_millis(40)),
                                    );
                                }
                            }
                        }
                        if sent_identification
                            || !stop.load(Ordering::Relaxed)
                            || matches!(options.on_shutdown, ShutdownPolicy::Release)
                        {
                            if let Err(error) = output.stop() {
                                stats.network_errors += 1;
                                stats.last_error = Some(error.to_string());
                            }
                            sending = false;
                        }
                        stats.camera_fallback = None;
                        publish(&stats);
                    }
                    while !stop.load(Ordering::Relaxed) {
                        let wait = deadline.saturating_duration_since(Instant::now());
                        if wait.is_zero() {
                            break;
                        }
                        *pulse.lock().unwrap() = Instant::now();
                        thread::sleep(wait.min(Duration::from_millis(25)));
                    }
                }
            })?;
        Ok(Self {
            identification,
            latest: Snapshots(latest, publish_deadline),
            calibration_update,
            color_control,
            diagnostics,
            flicker,
            shutdown,
            task: Some(task),
            heartbeat,
        })
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.latest.read()
    }

    pub fn flicker(&self) -> Meter {
        self.flicker.clone()
    }

    pub fn diagnostics(&self) -> Log {
        self.diagnostics.clone()
    }

    pub fn color_control(&self) -> ColorControl {
        self.color_control.clone()
    }

    pub fn calibration_update(&self) -> CalibrationUpdate {
        self.calibration_update.clone()
    }

    pub fn identification(&self) -> LedIdentification {
        self.identification.clone()
    }

    pub fn snapshots(&self) -> Snapshots {
        self.latest.clone()
    }

    pub fn heartbeat(&self) -> Arc<Mutex<Instant>> {
        Arc::clone(&self.heartbeat)
    }

    pub fn stop(&mut self) -> thread::Result<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        self.task.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_worker_clears_live_data_for_snapshot_readers() {
        let last_frame = Instant::now() - Duration::from_secs(2);
        let snapshot = Snapshot {
            live: true,
            last_frame: Some(last_frame),
            frames: 7,
            leds: vec![Some([1, 2, 3])],
            preview: Some(Arc::from([1, 2, 3])),
            ..Snapshot::default()
        };
        let snapshots = Snapshots(
            Arc::new(Mutex::new(Arc::new(snapshot))),
            Duration::from_secs(1),
        );

        let stale = snapshots.read();
        assert!(!stale.live);
        assert_eq!(stale.frames, 7);
        assert!(stale.leds.is_empty());
        assert!(stale.preview.is_none());

        let mut stored = snapshots.0.lock().unwrap();
        Arc::make_mut(&mut stored).last_frame = Some(Instant::now());
        drop(stored);
        assert!(snapshots.read().live);
    }
}
