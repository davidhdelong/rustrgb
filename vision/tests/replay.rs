use std::{fs, path::PathBuf, time::Duration};

use rustrgb_vision::{replay::Replay, runtime::Source};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn mjpeg_video_plays_both_distinct_frames_and_loops() {
    let mut random = [0; 16];
    getrandom::fill(&mut random).unwrap();
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "vision-replay-{:032x}.mjpg",
        u128::from_ne_bytes(random)
    )));
    let red = include_bytes!("fixtures/solid.jpg");
    let green = include_bytes!("fixtures/green.jpg");
    fs::write(&fixture.0, [red.as_slice(), green.as_slice()].concat()).unwrap();
    let mut replay = Replay::open(&fixture.0, [8, 8], Duration::from_millis(5)).unwrap();
    let mut pixels = Vec::new();
    let timeout = Duration::from_millis(50);
    for channel in [0, 1, 0, 1] {
        assert_eq!(replay.read(timeout, &mut pixels).unwrap(), 0);
        assert_eq!(pixels.len(), 64);
        assert!(pixels[0][channel] > 0.6);
        assert!(pixels[0][1 - channel] < 0.05);
    }
}

#[test]
fn jpeg_replay_refuses_frames_that_do_not_match_the_configured_mode() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/solid.jpg");
    let mut replay = Replay::open(&source, [16, 8], Duration::from_millis(10)).unwrap();
    assert!(
        replay
            .read(Duration::from_millis(100), &mut Vec::new())
            .is_err()
    );
}
