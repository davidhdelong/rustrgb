extern crate alloc;

mod animation {
    pub type Pixel = [u8; 4];
}

mod light {
    pub const MAX_PIXELS: usize = rustrgb_vision::output::CONTROLLER_MAX_LEDS;
}

#[path = "../../rust-native/src/capture.rs"]
mod capture;

use std::net::UdpSocket;
use std::time::Duration;

use rustrgb_vision::output::{CONTROLLER_MAX_LEDS, Output};

#[test]
fn sends_firmware_compatible_frames_and_stop_to_loopback() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let destination = receiver.local_addr().unwrap();
    assert!(Output::connect(destination, CONTROLLER_MAX_LEDS + 1, 42).is_err());
    let mut output = Output::connect(destination, 2, 42).unwrap();
    assert!(output.send(&[[1, 2, 3]]).is_err());
    output.send(&[[17, 89, 3], [10, 11, 12]]).unwrap();
    let mut packet = [0; 64];
    let (length, source) = receiver.recv_from(&mut packet).unwrap();
    assert_eq!(
        &packet[..length],
        b"RGB1\0\0\0\x2a\0\0\0\x01\x11\x59\x03\x0a\x0b\x0c"
    );
    let mut firmware = capture::Capture::new(false);
    firmware.set_enabled(true);
    assert!(firmware.receive(&packet[..length], source, 0, 2));
    assert!(firmware.revision(499, 2).is_some());
    assert!(firmware.revision(500, 2).is_none());
    let mut grbw = [[0; 4]; 2];
    firmware.render(65_025, &mut grbw);
    assert_eq!(grbw, [[86, 14, 0, 3], [1, 0, 2, 10]]);
    output.stop().unwrap();
    let (length, stop_source) = receiver.recv_from(&mut packet).unwrap();
    assert_eq!(stop_source, source);
    assert_eq!(&packet[..length], b"RGB1\0\0\0\x2a\0\0\0\x02");
}

#[test]
fn controller_limit_fits_one_udp_datagram() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut output =
        Output::connect(receiver.local_addr().unwrap(), CONTROLLER_MAX_LEDS, 8).unwrap();
    output.send(&[[255, 0, 0]; CONTROLLER_MAX_LEDS]).unwrap();
    let mut packet = [0; 1200];
    assert_eq!(receiver.recv(&mut packet).unwrap(), 1173);
}
