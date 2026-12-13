//! Replay a JPEG still or a concatenated MJPEG stream without subprocesses.
use std::{
    fs::File,
    io::{self, BufRead, BufReader, ErrorKind, Read, Seek},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crate::{
    decode::{Decoder, Transfer},
    runtime::Source,
    synthetic::Rgb,
};

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub struct Replay {
    input: BufReader<File>,
    packet: Vec<u8>,
    decoder: Decoder,
    period: Duration,
    next_at: Instant,
}

impl Replay {
    pub fn open(path: &Path, size: [u32; 2], period: Duration) -> io::Result<Self> {
        if period.is_zero() || !path.metadata()?.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let input = BufReader::new(File::open(path)?);
        Ok(Self {
            input,
            packet: Vec::new(),
            decoder: Decoder::new(size.map(|n| n as usize), Transfer::Srgb)?,
            period,
            next_at: Instant::now(),
        })
    }
}

impl Source for Replay {
    fn read(&mut self, timeout: Duration, pixels: &mut Vec<Rgb>) -> io::Result<u32> {
        let pause = self.next_at.saturating_duration_since(Instant::now());
        if pause > timeout {
            thread::sleep(timeout);
            return Err(ErrorKind::TimedOut.into());
        }
        thread::sleep(pause);
        if !next_jpeg(&mut self.input, &mut self.packet)? {
            self.input.rewind()?;
            if !next_jpeg(&mut self.input, &mut self.packet)? {
                return Err(io::Error::new(ErrorKind::InvalidData, "empty replay file"));
            }
        }
        self.decoder.mjpeg(&self.packet, pixels)?;
        self.next_at = Instant::now().max(self.next_at + self.period);
        Ok(0)
    }
}

/// Split on real JPEG markers. An EOI byte pair in APP metadata or a
/// byte-stuffed entropy segment must not be mistaken for a frame boundary.
fn next_jpeg(input: &mut impl BufRead, packet: &mut Vec<u8>) -> io::Result<bool> {
    packet.clear();
    let mut soi = [0; 2];
    if input.read(&mut soi[..1])? == 0 {
        return Ok(false);
    }
    input.read_exact(&mut soi[1..])?;
    if soi != [0xff, 0xd8] {
        return Err(invalid("expected concatenated JPEG images"));
    }
    packet.extend_from_slice(&soi);
    let mut entropy = false;
    loop {
        if entropy {
            let bytes = input.fill_buf()?;
            if bytes.is_empty() {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            let count = bytes
                .iter()
                .position(|&byte| byte == 0xff)
                .unwrap_or(bytes.len());
            extend(packet, &bytes[..count])?;
            input.consume(count);
            if count > 0 {
                continue;
            }
        }
        if read_byte(input, packet)? != 0xff {
            return Err(invalid("invalid JPEG marker"));
        }
        let mut marker = read_byte(input, packet)?;
        while marker == 0xff {
            marker = read_byte(input, packet)?;
        }
        match marker {
            0xd9 => return Ok(true),
            0 | 0xd0..=0xd7 if entropy => continue,
            0 | 0xd0..=0xd8 => return Err(invalid("unexpected JPEG marker")),
            0x01 => {
                entropy = false;
            }
            _ => {
                let length =
                    u16::from_be_bytes([read_byte(input, packet)?, read_byte(input, packet)?]);
                let payload = usize::from(
                    length
                        .checked_sub(2)
                        .ok_or_else(|| invalid("invalid JPEG marker length"))?,
                );
                let end = packet
                    .len()
                    .checked_add(payload)
                    .filter(|&end| end <= MAX_FRAME_BYTES)
                    .ok_or_else(|| invalid("JPEG frame exceeds the replay limit"))?;
                let start = packet.len();
                packet.resize(end, 0);
                input.read_exact(&mut packet[start..end])?;
                entropy = marker == 0xda || (entropy && marker == 0xdc);
            }
        }
    }
}

fn read_byte(input: &mut impl Read, packet: &mut Vec<u8>) -> io::Result<u8> {
    let mut byte = [0];
    input.read_exact(&mut byte)?;
    extend(packet, &byte)?;
    Ok(byte[0])
}

fn extend(packet: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_FRAME_BYTES - packet.len() {
        return Err(invalid("JPEG frame exceeds the replay limit"));
    }
    packet.extend_from_slice(bytes);
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn jpeg_framing_ignores_metadata_and_stuffed_markers() {
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 0xff, 0xd9, 0xff, 0xda, 0, 2, 17, 0xff, 0, 0xd9, 0xff,
            0xd0, 19, 0xff, 0xd9,
        ];
        let mut input = Cursor::new([jpeg, jpeg].concat());
        let mut frame = Vec::new();
        for _ in 0..2 {
            assert!(next_jpeg(&mut input, &mut frame).unwrap());
            assert_eq!(frame, jpeg);
        }
        assert!(!next_jpeg(&mut input, &mut frame).unwrap());
        assert!(next_jpeg(&mut Cursor::new(&jpeg[..18]), &mut frame).is_err());
    }
}
