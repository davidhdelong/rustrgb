use std::io;
use std::net::{SocketAddr, UdpSocket};

pub const DEFAULT_PORT: u16 = 19_447;
pub const CONTROLLER_MAX_LEDS: usize = 387;
pub const HEADER_BYTES: usize = 12;

/// RGB components are controller PWM levels in physical strip order.
pub struct Output {
    socket: UdpSocket,
    session: u32,
    sequence: u32,
    led_count: usize,
    packet: Vec<u8>,
}

impl Output {
    pub fn connect(destination: SocketAddr, led_count: usize, session: u32) -> io::Result<Self> {
        if !(1..=CONTROLLER_MAX_LEDS).contains(&led_count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported controller LED count",
            ));
        }
        let bind_address = if destination.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind_address)?;
        socket.connect(destination)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            session,
            sequence: 0,
            led_count,
            packet: Vec::with_capacity(HEADER_BYTES + led_count * 3),
        })
    }

    pub fn send(&mut self, pixels: &[[u8; 3]]) -> io::Result<()> {
        if pixels.len() != self.led_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame does not match the controller LED count",
            ));
        }
        self.begin_packet();
        for pixel in pixels {
            self.packet.extend_from_slice(pixel);
        }
        self.transmit()
    }

    pub fn stop(&mut self) -> io::Result<()> {
        self.begin_packet();
        self.transmit()
    }

    fn begin_packet(&mut self) {
        self.sequence = self.sequence.wrapping_add(1);
        self.packet.clear();
        self.packet.extend_from_slice(b"RGB1");
        self.packet.extend_from_slice(&self.session.to_be_bytes());
        self.packet.extend_from_slice(&self.sequence.to_be_bytes());
    }

    fn transmit(&self) -> io::Result<()> {
        let sent = self.socket.send(&self.packet)?;
        if sent == self.packet.len() {
            Ok(())
        } else {
            Err(io::ErrorKind::WriteZero.into())
        }
    }
}
