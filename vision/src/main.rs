use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use rustrgb_vision::config::PixelFormat;
use rustrgb_vision::{
    calibration::{Mesh, Point},
    color::Color,
    config::{Camera, Config},
    diagnostics::ResourcesMonitor,
    marker::Session,
    output::Output,
    profile::{CaptureIdentity, Profile, Store},
    replay::Replay,
    runtime::{AdaptiveSampling, Options, Source, SyntheticSource, Worker},
    sampling::SamplingMap,
    scenario::Scenario,
    synthetic,
    web::{self, AppState, ProfileState},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let mut save_path = None;
    let mut check = false;
    let mut recovered = false;
    let config = match first.as_deref() {
        Some(value) if value == "--config" => {
            let path = args.next().ok_or("a JSON file path is required")?;
            let (config, used_backup) = Config::read_for_startup(Path::new(&path))?;
            recovered = used_backup;
            if recovered {
                eprintln!(
                    "Startup configuration is missing or damaged. Using its previous version with UDP output disabled."
                );
            }
            config
        }
        Some(value) if value == "--check-config" || value == "--apply-config" => {
            check = true;
            let path = args.next().ok_or("a JSON file path is required")?;
            if value == "--apply-config" {
                save_path = Some(
                    args.next()
                        .ok_or("a destination configuration path is required")?,
                );
            }
            Config::read(Path::new(&path))?
        }
        Some(value) if value == "--help" => {
            println!(
                "Usage: rustrgb-vision [--config FILE | --check-config FILE | --apply-config INPUT DESTINATION]\nDefault: synthetic camera, UDP output disabled."
            );
            return Ok(());
        }
        None => Config::default(),
        _ => return Err("expected --config, --check-config, --apply-config or --help".into()),
    };
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    config.validate()?;
    let startup_config = serde_json::to_value(&config)?;
    let mut layout = config.startup_layout()?;
    let (depths, density, sampling_method) = config.startup_sampling();
    let camera = config.startup_camera()?.clone();
    let store = config.profile_directory.clone().map(Store::new);
    let mut profile_warnings = Vec::new();
    let saved = store.as_ref().and_then(|store| match store.active() {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("Could not load the saved calibration selection: {error}");
            profile_warnings.push("Could not load the saved calibration selection.".to_owned());
            None
        }
    });
    let strict_profile = check || config.output_enabled;
    let configured = match config
        .calibration_profile
        .as_deref()
        .map(Profile::read)
        .transpose()
    {
        Ok(profile) => profile,
        Err(error) if !strict_profile => {
            eprintln!("Could not load the configured calibration profile: {error}");
            profile_warnings.push("Could not load the configured calibration profile.".to_owned());
            None
        }
        Err(error) => return Err(error.into()),
    };
    let marker_session = Session::default();
    let mut options = Options {
        output_period: Duration::from_secs_f64(1.0 / f64::from(config.output_fps)),
        camera_timeout: Duration::from_millis(config.camera_timeout_ms),
        reconnect_delay: Duration::from_millis(config.reconnect_ms),
        on_camera_loss: config.on_camera_loss,
        on_shutdown: config.on_shutdown,
        log_level: config.log_level,
        color: config.color,
        timing: config.timing,
        adaptive_sampling: None,
        calibration: Some(marker_session.clone()),
        profile_name: None,
    };
    let (mesh, capture, source, requested_fps, calibrated, profile_name) = match camera {
        Camera::Synthetic {
            size,
            fps,
            effects,
            geometry,
            seed,
            faults,
        } => {
            effects.validate()?;
            let period = camera_period(fps)?;
            let simulation_session = marker_session.clone();
            if faults.drop_every.is_some() {
                options.camera_timeout = options
                    .camera_timeout
                    .max(period * 2 + Duration::from_millis(50));
            }
            let scenario = Scenario::new(Instant::now(), faults)?;
            let camera = synthetic::Camera::with_geometry(size, geometry, seed)?;
            let capture = CaptureIdentity {
                backend: "synthetic".into(),
                device: geometry.identity(),
                size,
                encoding: "linear_rgb".into(),
            };
            let profile = choose_profile(
                &capture,
                saved.as_ref(),
                configured.as_ref(),
                strict_profile,
                &mut profile_warnings,
            )?;
            let mesh = match profile {
                Some(profile) => compatible_mesh(profile, &capture)?,
                None => camera.calibration(33, 21)?,
            };
            let source: Box<dyn FnMut() -> io::Result<Box<dyn Source>> + Send> =
                Box::new(move || {
                    if scenario.offline(Instant::now()) {
                        return Err(io::ErrorKind::NotConnected.into());
                    }
                    Ok(Box::new(
                        SyntheticSource::new(camera.clone(), period, effects)
                            .with_calibration(simulation_session.clone())
                            .with_scenario(scenario.clone()),
                    ))
                });
            (
                mesh,
                capture,
                source,
                fps,
                true,
                profile.map(|p| p.name.clone()),
            )
        }
        Camera::File { path, size, fps } => {
            let period = camera_period(fps)?;
            if check {
                Replay::open(&path, size, period)
                    .and_then(|mut replay| replay.read(Duration::from_secs(1), &mut Vec::new()))
                    .map_err(|error| {
                        io::Error::new(
                            error.kind(),
                            format!("Could not validate the replay source: {error}"),
                        )
                    })?;
            }
            let capture = CaptureIdentity {
                backend: "file".into(),
                device: Some(path.to_string_lossy().into_owned()),
                size,
                encoding: "mjpeg".into(),
            };
            let profile = choose_profile(
                &capture,
                saved.as_ref(),
                configured.as_ref(),
                strict_profile,
                &mut profile_warnings,
            )?;
            let mesh = match profile {
                Some(profile) => compatible_mesh(profile, &capture)?,
                None => preview_mesh(size)?,
            };
            let source: Box<dyn FnMut() -> io::Result<Box<dyn Source>> + Send> =
                Box::new(move || Ok(Box::new(Replay::open(&path, size, period)?)));
            (
                mesh,
                capture,
                source,
                fps,
                profile.is_some(),
                profile.map(|p| p.name.clone()),
            )
        }
        #[cfg(target_os = "linux")]
        Camera::V4l2 {
            device,
            size,
            fps,
            encoding,
            grid,
            observations,
        } => {
            use rustrgb_vision::camera::{Camera as V4l2, Encoding, Mode};
            camera_period(fps)?;
            let encoding = match encoding {
                PixelFormat::Mjpeg => Encoding::Mjpeg,
                PixelFormat::Yuyv => Encoding::Yuyv,
            };
            let capture = CaptureIdentity {
                backend: "v4l2".into(),
                device: Some(device.to_string_lossy().into_owned()),
                size,
                encoding: match encoding {
                    Encoding::Mjpeg => "mjpeg",
                    Encoding::Yuyv => "yuyv",
                }
                .into(),
            };
            let profile = choose_profile(
                &capture,
                saved.as_ref(),
                configured.as_ref(),
                strict_profile,
                &mut profile_warnings,
            )?;
            let (mesh, calibrated) = match (profile, grid, observations) {
                (Some(profile), _, _) => (compatible_mesh(profile, &capture)?, true),
                (None, Some(grid), Some(observations)) => (
                    Mesh::new(grid[0], grid[1], size, &observations, 0.05)?,
                    true,
                ),
                (None, None, None) => (preview_mesh(size)?, false),
                _ => return Err("provide a calibration profile or both inline grid fields".into()),
            };
            let source: Box<dyn FnMut() -> io::Result<Box<dyn Source>> + Send> =
                Box::new(move || {
                    let camera = V4l2::open(
                        &device,
                        Mode {
                            size,
                            interval: [1, u32::from(fps)],
                            encoding,
                        },
                    )?;
                    if camera.mode().size != size || camera.mode().encoding != encoding {
                        return Err(io::Error::other(
                            "negotiated camera mode does not match calibration",
                        ));
                    }
                    Ok(Box::new(camera))
                });
            (
                mesh,
                capture,
                source,
                fps,
                calibrated,
                profile.map(|p| p.name.clone()),
            )
        }
    };
    // The watchdog must allow at least one nominal frame period at low FPS.
    options.camera_timeout = options
        .camera_timeout
        .max(camera_period(requested_fps)? + Duration::from_millis(50));
    if !calibrated && config.output_enabled {
        return Err("a matching calibration is required before enabling camera output".into());
    }
    let configured_layout = layout.clone();
    if !calibrated {
        for zone in &mut layout {
            zone.enabled = false;
        }
    }
    let size = capture.size;
    let map = SamplingMap::new(&mesh, size, &layout, depths, density)?;
    if config.black_bars.enabled && calibrated {
        options.adaptive_sampling = Some(AdaptiveSampling {
            mesh: Arc::new(mesh),
            layout,
            depths,
            density,
            settings: config.black_bars,
        });
    }
    if let Some(path) = save_path {
        Config::from_json(&serde_json::to_vec(&startup_config)?)?.save(Path::new(&path))?;
        println!("Configuration validated and saved. Restart Vision to apply it.");
        return Ok(());
    }
    if check {
        println!("Configuration and selected calibration validated.");
        return Ok(());
    }
    let output = if config.output_enabled {
        let mut random = [0; 4];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        Some(Output::connect(
            config.destination.unwrap(),
            map.zones().len(),
            u32::from_ne_bytes(random),
        )?)
    } else {
        None
    };
    options.profile_name = profile_name.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&shutdown))?;
    }
    let mut worker = Worker::start(
        source,
        map,
        sampling_method,
        output,
        options,
        Arc::clone(&shutdown),
    )?;
    let mode = serde_json::json!({
        "backend": match capture.backend.as_str() { "v4l2" => "V4L2", "file" => "Replay", _ => "Synthetic" },
        "capture": capture,
        "calibrated": calibrated,
        "profile_name": profile_name,
        "calibration_warnings": profile_warnings,
        "profile_storage": store.is_some(),
        "width": size[0],
        "height": size[1],
        "requested_fps": requested_fps,
        "output_enabled": config.output_enabled,
        "configuration_recovered": recovered,
        "destination": config.destination,
        "counts": config.counts,
        "start_index": config.start_index,
        "clockwise": config.clockwise,
        "led_layout": configured_layout,
        "active_camera_profile": config.active_camera_profile,
        "active_led_layout": config.active_led_layout,
        "sampling_depths": depths,
        "sampling_density": density,
        "sampling_method": sampling_method,
    });
    let mut color_profiles = BTreeMap::from([
        ("SDR".to_string(), Color::default()),
        (
            "HDR optical".to_string(),
            Color {
                brightness: 0.8,
                highlight_knee: 0.45,
                highlight_compression: 2.5,
                saturation: 0.95,
                ..Color::default()
            },
        ),
    ]);
    for (name, color) in config.color_profiles {
        if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
            return Err("invalid color profile name".into());
        }
        color.validate()?;
        color_profiles.insert(name, color);
    }
    if color_profiles.len() > 16 {
        return Err("too many color profiles".into());
    }
    let calibration_key = calibration_key();
    let state = AppState {
        snapshots: worker.snapshots(),
        identification: worker.identification(),
        shutdown: Arc::clone(&shutdown),
        mode,
        startup_config,
        calibration: marker_session,
        display: Default::default(),
        scan: Default::default(),
        calibration_key,
        color: worker.color_control(),
        diagnostics: worker.diagnostics(),
        flicker: worker.flicker(),
        camera_controls: Default::default(),
        resources: ResourcesMonitor::default(),
        color_profiles: Arc::new(color_profiles),
        profiles: store.map(|store| {
            ProfileState::new(
                store,
                capture,
                configured_layout,
                depths,
                density,
                config.black_bars,
                worker.calibration_update(),
            )
        }),
    };
    let heartbeat = worker.heartbeat();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if heartbeat.lock().unwrap().elapsed() >= Duration::from_secs(10) {
                eprintln!(
                    "Vision capture or processing worker stalled. Exiting for supervisor restart."
                );
                std::process::exit(1);
            }
        }
    });
    let result = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((config.web_bind, config.web_port)).await?;
        println!("RustRGB Vision http://{}", listener.local_addr()?);
        axum::serve(listener, web::router(state))
            .with_graceful_shutdown(async move {
                while !shutdown.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
    });
    worker.stop().map_err(|_| "lighting worker panicked")?;
    result?;
    Ok(())
}

fn calibration_key() -> Option<Arc<str>> {
    let from_env = || std::env::var("RUSTRGB_VISION_CALIBRATION_KEY").ok();
    let key = match std::env::var_os("CREDENTIALS_DIRECTORY") {
        Some(directory) => {
            let path = Path::new(&directory).join("calibration-key");
            match std::fs::read_to_string(path) {
                Ok(key) => Some(key),
                Err(error) if error.kind() == io::ErrorKind::NotFound => from_env(),
                Err(_) => {
                    eprintln!("Vision could not read its calibration credential.");
                    None
                }
            }
        }
        None => from_env(),
    }?;
    let key = key.trim_end_matches(['\r', '\n']);
    if (32..=128).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic()) {
        Some(Arc::from(key))
    } else {
        eprintln!(
            "Vision calibration key must contain 32–128 printable ASCII characters without spaces."
        );
        None
    }
}

fn camera_period(fps: u16) -> Result<Duration, &'static str> {
    if !(1..=120).contains(&fps) {
        return Err("camera FPS must be between 1 and 120");
    }
    Ok(Duration::from_secs_f64(1.0 / f64::from(fps)))
}

fn compatible_mesh(profile: &Profile, capture: &CaptureIdentity) -> Result<Mesh, &'static str> {
    if profile.capture != *capture {
        return Err("calibration belongs to a different camera or capture mode");
    }
    profile.mesh()
}

fn choose_profile<'a>(
    capture: &CaptureIdentity,
    saved: Option<&'a Profile>,
    configured: Option<&'a Profile>,
    strict: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<&'a Profile>, &'static str> {
    let configured = match configured {
        Some(profile) => match compatible_mesh(profile, capture) {
            Ok(_) => Some(profile),
            Err(error) if !strict => {
                let warning = format!("Skipping configured calibration profile: {error}.");
                eprintln!("{warning}");
                warnings.push(warning);
                None
            }
            Err(error) => return Err(error),
        },
        None => None,
    };
    if let Some(saved) = saved {
        if &saved.capture == capture && saved.mesh().is_ok() {
            return Ok(Some(saved));
        }
        let warning =
            "Saved calibration does not match the configured camera mode or has invalid geometry.";
        eprintln!("{warning}");
        warnings.push(warning.to_owned());
    }
    Ok(configured)
}

fn preview_mesh(size: [u32; 2]) -> Result<Mesh, &'static str> {
    let [width, height] = size;
    if width < 2 || height < 2 {
        return Err("camera dimensions are too small");
    }
    let points = [
        (0, 0),
        (width - 1, 0),
        (0, height - 1),
        (width - 1, height - 1),
    ]
    .map(|(x, y)| {
        Some(Point {
            x: x as f32,
            y: y as f32,
        })
    });
    Mesh::new(2, 2, size, &points, 0.05)
}
