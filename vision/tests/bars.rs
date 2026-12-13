use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use rustrgb_vision::{
    bars::{Crop, Detector, Settings},
    calibration::{Mesh, Point},
    runtime::{AdaptiveSampling, Options, SyntheticSource, Worker},
    sampling::{Method, SamplingMap, perimeter},
    synthetic::{Camera, Effects},
};

fn mesh() -> Mesh {
    let observations =
        [(0., 0.), (127., 0.), (0., 79.), (127., 79.)].map(|(x, y)| Some(Point { x, y }));
    Mesh::new(2, 2, [128, 80], &observations, 1.).unwrap()
}

fn screen(px: usize, py: usize, subtitles: bool) -> Vec<[f32; 3]> {
    let mut frame = vec![[0.; 3]; 128 * 80];
    for y in py..80 - py {
        for x in px..128 - px {
            frame[y * 128 + x] = [0.6, 0.1, 0.0];
        }
    }
    if subtitles {
        for y in 72..75 {
            for x in 60..67 {
                frame[y * 128 + x] = [1.; 3];
            }
        }
    }
    frame
}

#[test]
fn holds_crop_through_black_frames_and_subtitles_then_releases_on_picture() {
    let mesh = mesh();
    let mut detector = Detector::new(
        &mesh,
        Settings {
            acquire_ms: 100,
            release_ms: 200,
            ..Settings::default()
        },
    )
    .unwrap();
    let letterboxed = screen(0, 12, true);
    let now = Instant::now();
    assert_eq!(detector.update(now, &letterboxed), None);
    let crop = detector
        .update(now + Duration::from_millis(105), &letterboxed)
        .unwrap();
    assert_eq!(crop.horizontal, 0.);
    assert!((crop.vertical - 0.15).abs() < 0.026);
    for ms in [200, 500, 900] {
        assert_eq!(
            detector.update(now + Duration::from_millis(ms), &vec![[0.; 3]; 128 * 80]),
            None
        );
    }
    let layout = perimeter([8, 0, 0, 0], 0, true).unwrap();
    let cropped =
        SamplingMap::cropped(&mesh, [128, 80], &layout, [0.02, 0.06], [8, 4], crop).unwrap();
    let mut colors = [None; 8];
    cropped
        .sample(&letterboxed, Method::Mean, &mut colors)
        .unwrap();
    assert!(colors.iter().all(|c| c.unwrap()[0] > 0.58));
    let full = screen(0, 0, false);
    assert_eq!(
        detector.update(now + Duration::from_millis(1000), &full),
        None
    );
    assert_eq!(
        detector.update(now + Duration::from_millis(1190), &full),
        None
    );
    assert_eq!(
        detector.update(now + Duration::from_millis(1200), &full),
        Some(Crop::default())
    );
}

#[test]
fn accepts_both_axes_and_moves_sampling_on_live_fisheye_source() {
    let mesh = mesh();
    let mut detector = Detector::new(
        &mesh,
        Settings {
            acquire_ms: 50,
            ..Settings::default()
        },
    )
    .unwrap();
    let frame = screen(20, 12, false);
    let now = Instant::now();
    detector.update(now, &frame);
    let crop = detector
        .update(now + Duration::from_millis(55), &frame)
        .unwrap();
    assert!(crop.horizontal > 0.12 && crop.vertical > 0.12);

    let size = [640, 480];
    let camera = Camera::new(size, 200., 55., 3).unwrap();
    let optical_mesh = Arc::new(camera.calibration(65, 41).unwrap());
    let layout = perimeter([8, 0, 0, 0], 0, true).unwrap();
    let depths = [0.02, 0.06];
    let density = [8, 4];
    let map = SamplingMap::new(&optical_mesh, size, &layout, depths, density).unwrap();
    let mut camera = Some(camera);
    let mut worker = Worker::start(
        move || {
            Ok(SyntheticSource::new(
                camera
                    .take()
                    .ok_or_else(|| std::io::Error::other("already opened"))?,
                Duration::from_millis(16),
                Effects {
                    letterbox: 0.15,
                    ..Effects::default()
                },
            ))
        },
        map,
        Method::Mean,
        None,
        Options {
            adaptive_sampling: Some(AdaptiveSampling {
                mesh: optical_mesh,
                layout,
                depths,
                density,
                settings: Settings {
                    enabled: true,
                    acquire_ms: 100,
                    ..Settings::default()
                },
            }),
            ..Options::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let snapshot = worker.snapshot();
        if snapshot.crop.vertical > 0.1 {
            assert!(
                snapshot
                    .leds
                    .iter()
                    .any(|rgb| rgb.is_some_and(|rgb| rgb.into_iter().any(|channel| channel > 40)))
            );
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot:?}");
        std::thread::sleep(Duration::from_millis(15));
    }
    worker.stop().unwrap();
}
