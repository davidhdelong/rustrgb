use rustrgb_vision::decode::{Decoder, Transfer};

#[test]
fn mjpeg_uses_srgb_linear_light_and_checks_negotiated_size() {
    let jpeg = include_bytes!("fixtures/solid.jpg");
    let mut frame = Vec::new();
    let mut decoder = Decoder::new([8, 8], Transfer::Srgb).unwrap();
    decoder.mjpeg(jpeg, &mut frame).unwrap();
    assert_eq!(frame.len(), 64);
    for [r, g, b] in frame {
        assert!(
            (0.80..0.85).contains(&r) && (0.01..0.02).contains(&g) && (0.07..0.09).contains(&b)
        );
    }
    assert!(
        Decoder::new([9, 9], Transfer::Srgb)
            .unwrap()
            .mjpeg(jpeg, &mut Vec::new())
            .is_err()
    );
}
