use std::{
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use rustrgb_vision::{
    calibration::Point,
    marker::{Observation, Session, Target},
    runtime::{Options, SyntheticSource, Worker},
    sampling::{Method, SamplingMap, perimeter},
    synthetic::{Camera, Effects},
};

#[test]
fn synchronized_marker_scan_localizes_points_in_the_simulated_fisheye_frame() {
    let session = Session::default();
    let source_session = session.clone();
    let size = [640, 480];
    let camera = Camera::new(size, 200., 55., 42).unwrap();
    let mesh = camera.calibration(33, 21).unwrap();
    let layout = perimeter([2, 2, 2, 2], 0, true).unwrap();
    let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
    let mut worker = Worker::start(
        move || {
            Ok(SyntheticSource::new(
                Camera::new(size, 200., 55., 42).unwrap(),
                Duration::from_millis(16),
                Effects::default(),
            )
            .with_calibration(source_session.clone()))
        },
        map,
        Method::Mean,
        None,
        Options {
            calibration: Some(session.clone()),
            ..Options::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let capture = |target| -> Option<Observation> {
        let start = Instant::now();
        let command = session.issue(target, start).unwrap();
        assert_eq!(session.command(start).unwrap().id, command.id);
        assert!(session.acknowledge(command.id, start));
        assert!(session.result(command.id, start).unwrap().is_none());
        loop {
            let result = session.result(command.id, Instant::now()).unwrap();
            if let Some(frame) = result {
                break frame;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(20));
        }
    };
    assert!(capture(Target::Black).is_none());
    for (x, y) in [(0.3, 0.25), (0.55, 0.55), (0.75, 0.8)] {
        let observed = capture(Target::Marker { x, y }).unwrap().point;
        let target = camera.project(Point { x, y }).unwrap();
        let error = (target.x - observed.x).hypot(target.y - observed.y);
        assert!(error < 4., "error {error} pixels at {x},{y}");
    }
    session.cancel();
    worker.stop().unwrap();
    assert_eq!(worker.snapshot().sent, 0);
}

#[test]
fn synchronized_regional_patches_fit_optical_shading() {
    use rustrgb_vision::{
        color::Color,
        regional::{GRID, Measurements, Patch, Sampler},
    };
    let size = [320, 240];
    let camera = || Camera::new([320, 240], 200., 55., 42).unwrap();
    let mesh = camera().calibration(65, 41).unwrap();
    let sampler = Sampler::new(&mesh, GRID).unwrap();
    let layout = perimeter([1, 1, 1, 1], 0, true).unwrap();
    let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
    let session = Session::default();
    let source_session = session.clone();
    let mut worker = Worker::start(
        move || {
            Ok(SyntheticSource::new(
                camera(),
                Duration::from_millis(16),
                Effects {
                    exposure: 0.75,
                    vignetting: 0.15,
                    regional_shift: 0.2,
                    ..Effects::default()
                },
            )
            .with_calibration(source_session.clone()))
        },
        map,
        Method::Mean,
        None,
        Options {
            calibration: Some(session.clone()),
            ..Options::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let read = |rgb| {
        let start = Instant::now();
        let command = session.issue_patch(rgb, sampler.clone(), start).unwrap();
        session.acknowledge(command.id, start);
        loop {
            if let Some(data) = session.patch_result(command.id, Instant::now()).unwrap() {
                return data;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(20));
        }
    };
    let black = read([0, 0, 0]);
    let tests = [[188, 0, 0], [0, 188, 0], [0, 0, 188], [188; 3], [128; 3]];
    let to_linear = |v| ((f32::from(v) / 255. + 0.055) / 1.055).powf(2.4);
    let patches: Vec<_> = tests
        .into_iter()
        .map(|rgb| Patch {
            expected: rgb.map(|v| if v == 0 { 0. } else { to_linear(v) }),
            samples: read(rgb),
        })
        .collect();
    let center = (GRID[1] / 2) * GRID[0] + GRID[0] / 2;
    let uncorrected = patches[3].samples[center].unwrap();
    let expected = patches[3].expected[0];
    let measured = Measurements {
        grid: GRID,
        black,
        patches,
    };
    let regional = measured.fit().unwrap();
    assert!(regional.regions.iter().filter(|r| r.is_some()).count() >= 25);
    let color = Color {
        regional: Some(regional),
        ..Color::default()
    };
    color.validate().unwrap();
    let corrected = color.apply(uncorrected, color.correction_at(Point { x: 0.5, y: 0.5 }));
    assert!((corrected[0] - expected).abs() < (uncorrected[0] - expected).abs() / 3.);
    worker.stop().unwrap();
    assert_eq!(worker.snapshot().sent, 0);
}
