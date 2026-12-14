use std::{
    io::{self, ErrorKind},
    net::UdpSocket,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rustrgb_vision::{
    calibration::{Mesh, Point},
    fallback::{LossPolicy, ShutdownPolicy},
    output::Output,
    runtime::{Options, Source, Worker},
    sampling::{Method, SamplingMap, perimeter},
};

struct Camera {
    generation: usize,
    phase: Arc<AtomicUsize>,
    late_frame: bool,
}

impl Source for Camera {
    fn negotiated_interval(&self) -> Option<[u32; 2]> {
        Some(if self.generation == 0 {
            [1, 60]
        } else {
            [1, 8]
        })
    }

    fn read(&mut self, timeout: Duration, frame: &mut Vec<[f32; 3]>) -> io::Result<u32> {
        if self.generation == 0
            && self
                .phase
                .compare_exchange(3, 0, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if self.generation == 0 && self.phase.load(Ordering::Relaxed) != 0 {
            if !self.late_frame {
                return Err(ErrorKind::NotConnected.into());
            }
            thread::sleep(timeout + Duration::from_millis(30));
        }
        thread::sleep(Duration::from_millis(if self.generation == 0 {
            5
        } else {
            125
        }));
        let color = if self.generation == 0 {
            [1., 0., 0.]
        } else {
            [0., 1., 0.]
        };
        frame.resize(64, color);
        frame.fill(color);
        Ok(0)
    }
}

#[test]
fn worker_clears_stale_preview_stops_udp_and_resumes_after_reopen() {
    check_loss(LossPolicy::Release, false);
}

#[test]
fn output_fades_during_a_camera_outage_then_releases() {
    check_loss(LossPolicy::Fade { duration_ms: 125 }, false);
}

#[test]
fn output_briefly_holds_during_a_camera_outage_then_releases() {
    check_loss(LossPolicy::Hold { duration_ms: 125 }, false);
}

#[test]
fn late_frame_is_discarded_and_capture_reopens() {
    check_loss(LossPolicy::Release, true);
}

fn check_loss(policy: LossPolicy, late_frame: bool) {
    let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
    mock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let output = Output::connect(mock.local_addr().unwrap(), 1, 123).unwrap();
    let size = [8, 8];
    let observations = [(0., 0.), (7., 0.), (0., 7.), (7., 7.)].map(|(x, y)| Some(Point { x, y }));
    let mesh = Mesh::new(2, 2, size, &observations, 1.0).unwrap();
    let layout = perimeter([1, 0, 0, 0], 0, true).unwrap();
    let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
    let phase = Arc::new(AtomicUsize::new(0));
    let camera_phase = Arc::clone(&phase);
    let mut opened = false;
    let mut worker = Worker::start(
        move || {
            let generation = if opened {
                if camera_phase.load(Ordering::Relaxed) < 2 {
                    return Err(ErrorKind::NotConnected.into());
                }
                1
            } else {
                opened = true;
                0
            };
            Ok(Camera {
                generation,
                phase: Arc::clone(&camera_phase),
                late_frame,
            })
        },
        map,
        Method::Mean,
        Some(output),
        Options {
            reconnect_delay: Duration::from_millis(25),
            on_camera_loss: policy,
            camera_timeout: Duration::from_millis(80),
            ..Options::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();

    let mut bytes = [0; 64];
    let length = mock.recv(&mut bytes).unwrap();
    assert_eq!(&bytes[12..length], &[255, 0, 0]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !worker.snapshot().live {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    if !late_frame && matches!(policy, LossPolicy::Release) {
        phase.store(3, Ordering::Relaxed);
        let initial = worker.snapshot().frames;
        while worker.snapshot().invalid_frames == 0 || worker.snapshot().frames <= initial + 1 {
            assert!(
                Instant::now() < deadline,
                "capture did not continue after a corrupt frame"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(worker.snapshot().reconnects, 0);
    }
    let retained = worker.snapshot();
    assert_eq!(retained.negotiated_interval, Some([1, 60]));
    assert!(retained.capture_read_us.is_some());
    phase.store(1, Ordering::Relaxed);
    let mut offline_red = Vec::new();
    loop {
        let length = mock.recv(&mut bytes).unwrap();
        if length == 12 {
            break;
        }
        assert_eq!(length, 15);
        offline_red.push(bytes[12]);
        if worker.snapshot().camera_fallback.is_some() {
            assert!(!worker.snapshot().live && worker.snapshot().preview.is_none());
        }
    }
    match policy {
        LossPolicy::Fade { .. } => {
            assert!(offline_red.iter().any(|&v| (1..255).contains(&v)));
            assert_eq!(offline_red.last(), Some(&0));
            assert!(offline_red.windows(2).all(|pair| pair[0] >= pair[1]));
        }
        LossPolicy::Hold { .. } => {
            assert!(!offline_red.is_empty() && offline_red.iter().all(|&v| v == 255));
        }
        LossPolicy::Release if late_frame => assert!(offline_red.is_empty()),
        LossPolicy::Release => {}
    }
    while worker.snapshot().live {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    assert!(worker.snapshot().leds.is_empty());
    assert_eq!(worker.snapshot().negotiated_interval, None);
    assert_eq!(worker.snapshot().capture_read_us, None);
    assert!(retained.live);
    phase.store(2, Ordering::Relaxed);
    let length = mock.recv(&mut bytes).unwrap();
    assert_eq!(&bytes[12..length], &[0, 255, 0]);
    worker.stop().unwrap();
    assert_eq!(worker.snapshot().reconnects, 1);
    assert!(!worker.snapshot().live);
    while mock.recv(&mut bytes).unwrap() != 12 {}
}

#[test]
fn shutdown_can_let_the_controller_expire_output_without_a_stop_packet() {
    let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
    mock.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let output = Output::connect(mock.local_addr().unwrap(), 1, 123).unwrap();
    let size = [8, 8];
    let observations = [(0., 0.), (7., 0.), (0., 7.), (7., 7.)].map(|(x, y)| Some(Point { x, y }));
    let mesh = Mesh::new(2, 2, size, &observations, 1.).unwrap();
    let layout = perimeter([1, 0, 0, 0], 0, true).unwrap();
    let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
    let mut worker = Worker::start(
        || {
            Ok(Camera {
                generation: 0,
                phase: Arc::new(AtomicUsize::new(0)),
                late_frame: false,
            })
        },
        map,
        Method::Mean,
        Some(output),
        Options {
            on_shutdown: ShutdownPolicy::ControllerTimeout,
            ..Options::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let mut bytes = [0; 64];
    assert_eq!(mock.recv(&mut bytes).unwrap(), 15);
    worker.stop().unwrap();
    loop {
        match mock.recv(&mut bytes) {
            Ok(length) => assert_eq!(length, 15, "must not send a stop packet"),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                break;
            }
            Err(error) => panic!("{error}"),
        }
    }
}
