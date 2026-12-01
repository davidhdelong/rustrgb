use core::net::SocketAddr;

use crate::{animation::Pixel, light::MAX_PIXELS};

#[cfg(target_os = "none")]
pub const PORT: u16 = 19447;
pub const HEADER: usize = 12;
#[cfg(target_os = "none")]
pub const MAX_DATAGRAM: usize = HEADER + MAX_PIXELS * 3;
const TIMEOUT_MS: u64 = 500;

struct Sender {
    address: SocketAddr,
    session: u32,
    sequence: u32,
    last_ms: u64,
}

pub struct Capture {
    enabled: bool,
    sender: Option<Sender>,
    revision: u32,
    count: usize,
    frame: [Pixel; MAX_PIXELS],
}

impl Capture {
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            sender: None,
            revision: 0,
            count: 0,
            frame: [[0; 4]; MAX_PIXELS],
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.sender = None;
    }

    pub fn revision(&self, now_ms: u64, count: usize) -> Option<u32> {
        (self.enabled && self.count == count && self.fresh_sender(now_ms).is_some())
            .then_some(self.revision)
    }

    fn fresh_sender(&self, now_ms: u64) -> Option<&Sender> {
        self.sender
            .as_ref()
            .filter(|sender| now_ms.saturating_sub(sender.last_ms) < TIMEOUT_MS)
    }

    pub fn receive(&mut self, bytes: &[u8], address: SocketAddr, now_ms: u64, count: usize) {
        if !self.enabled || !(1..=MAX_PIXELS).contains(&count) {
            return;
        }
        let Some((header, rgb)) = bytes.split_first_chunk::<HEADER>() else {
            return;
        };
        if &header[..4] != b"RGB1" || (!rgb.is_empty() && rgb.len() != count * 3) {
            return;
        }

        let session = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let sequence = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        if let Some(sender) = self.sender.as_ref() {
            if sender.address == address && sender.session == session {
                let delta = sequence.wrapping_sub(sender.sequence);
                if delta == 0 || delta >= (1 << 31) {
                    return;
                }
            } else if rgb.is_empty() || self.fresh_sender(now_ms).is_some() {
                return;
            }
        } else if rgb.is_empty() {
            return;
        }

        // Keep the latest sequence after a stop so delayed datagrams cannot restart it.
        self.sender = Some(Sender {
            address,
            session,
            sequence,
            last_ms: now_ms,
        });
        self.count = rgb.len() / 3;
        self.revision = self.revision.wrapping_add(1);
        for (pixel, [red, green, blue]) in self.frame.iter_mut().zip(rgb.as_chunks::<3>().0) {
            let white = (*red).min(*green).min(*blue);
            *pixel = [green - white, red - white, blue - white, white];
        }
    }

    pub fn render(&self, brightness: u32, output: &mut [Pixel]) {
        for (out, pixel) in output.iter_mut().zip(self.frame.iter()) {
            *out = pixel.map(|channel| ((u32::from(channel) * brightness + 32_512) / 65_025) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(session: u32, sequence: u32, rgb: &[u8]) -> alloc::vec::Vec<u8> {
        [
            b"RGB1",
            session.to_be_bytes().as_slice(),
            sequence.to_be_bytes().as_slice(),
            rgb,
        ]
        .concat()
    }

    #[test]
    fn accepts_only_fresh_complete_frames_and_releases_stopped_or_silent_senders() {
        let mut capture = Capture::new(false);
        let source = "192.168.1.2:1234".parse().unwrap();
        let other = "192.168.1.3:1234".parse().unwrap();
        let frame = packet(10, u32::MAX, &[91, 63, 31]);
        capture.receive(&frame, source, 0, 1);
        assert_eq!(capture.revision(0, 1), None);
        capture.set_enabled(true);
        capture.receive(&frame, source, 0, 2);
        assert_eq!(capture.revision(0, 1), None);
        capture.receive(&frame, source, 1, 1);
        let active = capture.revision(1, 1).unwrap();
        let mut pixels = [[0; 4]];
        capture.render(65_025, &mut pixels);
        assert_eq!(pixels, [[32, 60, 0, 31]]);
        capture.receive(&packet(11, 0, &[1, 2, 3]), other, 2, 1);
        capture.receive(&packet(10, u32::MAX - 1, &[1, 2, 3]), source, 2, 1);
        assert_eq!(capture.revision(2, 1), Some(active));
        capture.receive(&packet(10, 0, &[]), source, 3, 1);
        capture.receive(&frame, source, 4, 1);
        assert_eq!(capture.revision(4, 1), None);
        capture.receive(&packet(11, 0, &[1, 2, 3]), other, 503, 1);
        assert!(capture.revision(503, 1).is_some());
        assert_eq!(capture.revision(1003, 1), None);
        capture.set_enabled(false);
        assert_eq!(capture.revision(504, 1), None);
    }
}
