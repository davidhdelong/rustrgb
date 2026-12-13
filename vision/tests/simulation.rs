use std::{net::UdpSocket, time::Duration};

use rustrgb_vision::{
    output::Output,
    sampling::{Method, SamplingMap, perimeter},
    synthetic::{Camera, Effects, Pattern},
};

#[test]
fn simulated_fisheye_screen_reaches_mock_controller_in_strip_order() {
    let size = [640, 480];
    let camera = Camera::new(size, 200.0, 55.0, 42).unwrap();
    let mesh = camera.calibration(65, 41).unwrap();
    assert_eq!(mesh.coverage().missing_points, 0);
    let layout = perimeter([4, 0, 0, 0], 0, true).unwrap();
    let map = SamplingMap::new(&mesh, size, &layout, [0.06, 0.13], [8, 4]).unwrap();
    let mut frame = Vec::new();
    camera.render(Pattern::Bars, Effects::default(), 1, 0., &mut frame);
    let mut colors = [None; 4];
    map.sample(&frame, Method::Mean, &mut colors).unwrap();
    let pwm = colors.map(|color| {
        color
            .unwrap()
            .map(|channel| (channel * 255.0).round() as u8)
    });
    assert!(pwm[0][0] > 230 && pwm[0][2] == 0, "{pwm:?}");
    assert!(pwm[1][1] > 230 && pwm[1][2] == 0, "{pwm:?}");
    assert!(pwm[3][2] > 230 && pwm[3][1] == 0, "{pwm:?}");

    let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
    mock.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    Output::connect(mock.local_addr().unwrap(), 4, 42)
        .unwrap()
        .send(&pwm)
        .unwrap();
    let mut bytes = [0; 24];
    assert_eq!(mock.recv(&mut bytes).unwrap(), bytes.len());
    assert_eq!(&bytes[..4], b"RGB1");
    assert_eq!(&bytes[12..], pwm.as_flattened());
}

#[test]
fn cropping_the_camera_leaves_missing_calibration_points() {
    let camera = Camera::new([640, 480], 125.0, 55.0, 42).unwrap();
    let mesh = camera.calibration(33, 21).unwrap();
    assert!(mesh.coverage().missing_points > 0);
    assert!(mesh.coverage().valid_triangles > 0);
}
