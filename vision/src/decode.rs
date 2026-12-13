//! Decode native UVC video formats into the sampler's linear RGB representation.
use std::io::{self, ErrorKind};

use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Full,
    Limited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Srgb,
    Bt709,
    Linear,
}

impl Transfer {
    pub(crate) fn linearize(self, encoded: f32) -> f32 {
        match self {
            Self::Linear => encoded,
            Self::Srgb if encoded <= 0.04045 => encoded / 12.92,
            Self::Srgb => ((encoded + 0.055) / 1.055).powf(2.4),
            Self::Bt709 if encoded < 0.081 => encoded / 4.5,
            Self::Bt709 => ((encoded + 0.099) / 1.099).powf(1.0 / 0.45),
        }
    }
}

pub struct Decoder {
    size: [usize; 2],
    transfer: [f32; 4097],
    srgb: [f32; 256],
    jpeg_rgb: Vec<u8>,
}

impl Decoder {
    pub fn new(size: [usize; 2], transfer: Transfer) -> io::Result<Self> {
        if size.into_iter().any(|side| !(1..=4096).contains(&side)) {
            return Err(invalid("invalid frame dimensions"));
        }
        Ok(Self {
            size,
            transfer: std::array::from_fn(|i| transfer.linearize(i as f32 / 4096.0)),
            srgb: std::array::from_fn(|i| Transfer::Srgb.linearize(i as f32 / 255.0)),
            jpeg_rgb: Vec::new(),
        })
    }

    pub fn mjpeg(&mut self, payload: &[u8], output: &mut Vec<[f32; 3]>) -> io::Result<()> {
        let [width, height] = self.size;
        let options = DecoderOptions::default()
            .set_max_width(width)
            .set_max_height(height)
            .jpeg_set_out_colorspace(ColorSpace::RGB);
        let mut jpeg = JpegDecoder::new_with_options(ZCursor::new(payload), options);
        jpeg.decode_headers()
            .map_err(|err| invalid(err.to_string()))?;
        let info = jpeg
            .info()
            .ok_or_else(|| invalid("JPEG frame has no image header"))?;
        if [usize::from(info.width), usize::from(info.height)] != self.size {
            return Err(invalid("JPEG frame does not match negotiated dimensions"));
        }
        self.jpeg_rgb.resize(width * height * 3, 0);
        jpeg.decode_into(&mut self.jpeg_rgb)
            .map_err(|err| invalid(err.to_string()))?;
        output.clear();
        output.extend(
            self.jpeg_rgb
                .as_chunks::<3>()
                .0
                .iter()
                .map(|rgb| rgb.map(|v| self.srgb[usize::from(v)])),
        );
        Ok(())
    }

    pub fn yuyv(
        &self,
        payload: &[u8],
        stride: usize,
        matrix: Matrix,
        range: Range,
        output: &mut Vec<[f32; 3]>,
    ) -> io::Result<()> {
        let [width, height] = self.size;
        let row_bytes = width * 2;
        let required = stride
            .checked_mul(height - 1)
            .and_then(|offset| offset.checked_add(row_bytes));
        if !width.is_multiple_of(2)
            || stride < row_bytes
            || required.is_none_or(|len| len > payload.len())
        {
            return Err(invalid("invalid YUYV stride, width, or frame length"));
        }
        let (kr, kb) = match matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (black, y_range, c_range) = match range {
            Range::Full => (0.0, 255.0, 255.0),
            Range::Limited => (16.0, 219.0, 224.0),
        };
        output.clear();
        output.reserve(width * height);
        for row in 0..height {
            let start = row * stride;
            for &[y0, u, y1, v] in payload[start..start + row_bytes].as_chunks::<4>().0 {
                let cb = (f32::from(u) - 128.0) / c_range;
                let cr = (f32::from(v) - 128.0) / c_range;
                let red = 2.0 * (1.0 - kr) * cr;
                let blue = 2.0 * (1.0 - kb) * cb;
                let green = -(kr * red + kb * blue) / kg;
                for y in [y0, y1] {
                    let y = (f32::from(y) - black) / y_range;
                    output.push([red, green, blue].map(|delta| {
                        let value = (y + delta).clamp(0.0, 1.0) * 4096.0;
                        self.transfer[value.round() as usize]
                    }));
                }
            }
        }
        Ok(())
    }
}

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_range_yuyv_converts_levels_and_skips_row_padding() {
        let decoder = Decoder::new([2, 2], Transfer::Bt709).unwrap();
        let mut output = Vec::new();
        let data = [16, 128, 235, 128, 0, 0, 126, 128, 16, 128];
        decoder
            .yuyv(&data, 6, Matrix::Bt709, Range::Limited, &mut output)
            .unwrap();
        assert_eq!(output[0], [0.0; 3]);
        assert_eq!(output[1], [1.0; 3]);
        assert!((output[2][0] - 0.261).abs() < 0.004);
        assert_eq!(output[3], [0.0; 3]);
        assert!(
            decoder
                .yuyv(&data[..9], 6, Matrix::Bt709, Range::Limited, &mut output)
                .is_err()
        );
    }

    #[test]
    fn full_range_bt601_chroma_preserves_red_channel_order() {
        let decoder = Decoder::new([2, 1], Transfer::Linear).unwrap();
        let mut output = Vec::new();
        decoder
            .yuyv(
                &[76, 85, 76, 255],
                4,
                Matrix::Bt601,
                Range::Full,
                &mut output,
            )
            .unwrap();
        assert_eq!(output[0], output[1]);
        assert!(output[0][0] > 0.99 && output[0][1] < 0.01 && output[0][2] < 0.01);
    }

    #[test]
    fn malformed_mjpeg_is_rejected() {
        let mut decoder = Decoder::new([2, 2], Transfer::Srgb).unwrap();
        assert!(decoder.mjpeg(&[255, 216, 255], &mut Vec::new()).is_err());
    }
}
