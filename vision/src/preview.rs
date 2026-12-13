use std::sync::{Arc, OnceLock};

use crate::synthetic::Rgb;

static SRGB: OnceLock<[u8; 4097]> = OnceLock::new();

pub fn bmp([width, height]: [u32; 2], pixels: &[Rgb]) -> Arc<[u8]> {
    let max_side = width.max(height);
    let scale = max_side.min(384);
    let out_w = (width * scale / max_side).max(1);
    let out_h = (height * scale / max_side).max(1);
    let stride = (out_w as usize * 3).next_multiple_of(4);
    let size = 54 + stride * out_h as usize;
    let mut buf = vec![0; size];
    buf[0..2].copy_from_slice(b"BM");
    buf[2..6].copy_from_slice(&(size as u32).to_le_bytes());
    buf[10..14].copy_from_slice(&54u32.to_le_bytes());
    buf[14..18].copy_from_slice(&40u32.to_le_bytes());
    buf[18..22].copy_from_slice(&out_w.to_le_bytes());
    buf[22..26].copy_from_slice(&(-(out_h as i32)).to_le_bytes());
    buf[26..28].copy_from_slice(&1u16.to_le_bytes());
    buf[28..30].copy_from_slice(&24u16.to_le_bytes());
    let lut = SRGB.get_or_init(|| {
        std::array::from_fn(|i| {
            let linear = i as f32 / 4096.0;
            let srgb = if linear <= 0.0031308 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (255.0 * srgb).round() as u8
        })
    });
    for y in 0..out_h as usize {
        for x in 0..out_w as usize {
            let source = (y * height as usize / out_h as usize) * width as usize
                + x * width as usize / out_w as usize;
            let offset = 54 + y * stride + x * 3;
            let [r, g, b] =
                pixels[source].map(|v| lut[(v.clamp(0.0, 1.0) * 4096.0).round() as usize]);
            buf[offset..offset + 3].copy_from_slice(&[b, g, r]);
        }
    }
    Arc::from(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_has_top_down_rows_and_bgr_channels() {
        let bytes = bmp([1, 2], &[[1., 0., 0.], [0., 0., 1.]]);
        assert_eq!(&bytes[..2], b"BM");
        assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()), -2);
        assert_eq!(&bytes[54..], &[0, 0, 255, 0, 255, 0, 0, 0]);
    }
}
