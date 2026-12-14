//! Native single-plane V4L2 capture with a fixed mmap queue.
use std::{
    io::{self, ErrorKind},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use linux_video::{Device, Stream, types::*};
use nix::{
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, poll},
    time::{ClockId, clock_gettime},
};

use crate::{
    capabilities::write_control,
    config::CameraControl,
    decode::{Decoder, Matrix, Range, Transfer},
};

const BUFFERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Mjpeg,
    Yuyv,
}

impl Encoding {
    fn fourcc(self) -> FourCc {
        match self {
            Self::Mjpeg => FourCc::Mjpeg,
            Self::Yuyv => FourCc::Yuyv,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub size: [u32; 2],
    pub encoding: Encoding,
    pub interval: [u32; 2],
}

impl Default for Mode {
    fn default() -> Self {
        Self {
            size: [1920, 1200],
            encoding: Encoding::Mjpeg,
            interval: [1, 60],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameStamp {
    pub sequence: u32,
    pub received_at: Instant,
    pub driver_monotonic: Option<Duration>,
    pub captured_at: Option<Instant>,
    pub skipped_since_last: u32,
}

pub struct Camera {
    device: Device,
    stream: Stream<In, Mmap>,
    mode: Mode,
    decoder: Decoder,
    stride: usize,
    matrix: Matrix,
    range: Range,
    sequence: Option<u32>,
}

pub fn devices() -> io::Result<Vec<PathBuf>> {
    let mut devices = Vec::new();
    for path in Device::list()? {
        let path = path?;
        if let Ok(device) = Device::open(&path)
            && device.format(BufferType::VideoCapture).is_ok()
        {
            devices.push(path);
        }
    }
    devices.sort();
    Ok(devices)
}

impl Camera {
    pub fn open(path: &Path, requested: Mode) -> io::Result<Self> {
        Self::open_with_controls(path, requested, &[])
    }

    pub fn open_with_controls(
        path: &Path,
        requested: Mode,
        controls: &[CameraControl],
    ) -> io::Result<Self> {
        if requested.interval.contains(&0)
            || requested.size.into_iter().any(|n| !(1..=4096).contains(&n))
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid requested camera mode",
            ));
        }
        let device = Device::open(path)?;
        let fd = device.as_raw_fd();
        let flags = OFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFL)?);
        fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let mut format = device.format(BufferType::VideoCapture)?;
        format
            .try_mut::<PixFormat>()
            .unwrap()
            .set_width(requested.size[0])
            .set_height(requested.size[1])
            .set_pixel_format(requested.encoding.fourcc());
        device.set_format(&mut format)?;
        let format = format.try_ref::<PixFormat>().unwrap();
        let encoding = match format.pixel_format() {
            FourCc::Mjpeg => Encoding::Mjpeg,
            FourCc::Yuyv => Encoding::Yuyv,
            _ => {
                return Err(io::Error::new(
                    ErrorKind::Unsupported,
                    "driver negotiated an unsupported format",
                ));
            }
        };
        let size = [format.width(), format.height()];
        let mut parameters = device.param(BufferType::VideoCapture)?;
        let [numerator, denominator] = requested.interval;
        let mut interval = Fract::default();
        interval
            .set_numerator(numerator)
            .set_denominator(denominator);
        parameters
            .try_mut::<CaptureParm>()
            .unwrap()
            .set_time_per_frame(interval);
        device.set_param(&mut parameters)?;
        let actual = parameters
            .try_ref::<CaptureParm>()
            .unwrap()
            .time_per_frame();
        let (matrix, range, transfer) = metadata(format)?;
        let decoder = Decoder::new(size.map(|n| n as usize), transfer)?;
        if size == requested.size && encoding == requested.encoding {
            for control in controls {
                write_control(&device, control.id, control.value).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("camera control {}: {error}", control.id),
                    )
                })?;
            }
        }
        let stream = device.stream::<In, Mmap>(ContentType::Video, BUFFERS)?;
        Ok(Self {
            device,
            stream,
            mode: Mode {
                size,
                encoding,
                interval: [actual.numerator(), actual.denominator()],
            },
            decoder,
            stride: format.bytes_per_line() as usize,
            matrix,
            range,
            sequence: None,
        })
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Waits at most the supplied time for data, then drains a bounded batch
    /// before decoding, so slow processing never accumulates an application queue.
    pub fn next(
        &mut self,
        timeout: Duration,
        output: &mut Vec<[f32; 3]>,
    ) -> io::Result<FrameStamp> {
        let deadline = Instant::now() + timeout;
        let mut frame = loop {
            match self.stream.next() {
                Ok(frame) => break frame,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock
                        || error.kind() == ErrorKind::Interrupted =>
                {
                    let wait_ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis();
                    if wait_ms == 0 {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    let mut fd = [PollFd::new(self.device.as_raw_fd(), PollFlags::POLLIN)];
                    match poll(&mut fd, wait_ms.min(i32::MAX as u128) as i32) {
                        Ok(0) => return Err(ErrorKind::TimedOut.into()),
                        Ok(_)
                            if fd[0].revents().is_some_and(|f| {
                                f.intersects(
                                    PollFlags::POLLHUP | PollFlags::POLLNVAL | PollFlags::POLLERR,
                                )
                            }) =>
                        {
                            return Err(ErrorKind::NotConnected.into());
                        }
                        Ok(_) | Err(nix::errno::Errno::EINTR) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error),
            }
        };
        for _ in 1..BUFFERS {
            match self.stream.next() {
                Ok(newer) => frame = newer,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        let received_at = Instant::now();
        let buffer = frame.lock();
        if buffer.is_empty()
            || buffer.len() > buffer.capacity()
            || buffer.flags().contains(BufferFlag::Error)
        {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "V4L2 returned an invalid buffer",
            ));
        }
        let sequence = buffer.sequence();
        let driver_monotonic =
            (buffer.flags().timestamp() == Timestamp::Monotonic).then(|| buffer.timestamp());
        let captured_at = driver_monotonic.and_then(capture_instant);
        match self.mode.encoding {
            Encoding::Mjpeg => self.decoder.mjpeg(buffer.as_ref(), output)?,
            Encoding::Yuyv => self.decoder.yuyv(
                buffer.as_ref(),
                self.stride,
                self.matrix,
                self.range,
                output,
            )?,
        }
        let skipped_since_last = self.sequence.replace(sequence).map_or(0, |previous| {
            sequence.wrapping_sub(previous).saturating_sub(1)
        });
        Ok(FrameStamp {
            sequence,
            received_at,
            driver_monotonic,
            captured_at,
            skipped_since_last,
        })
    }
}

fn capture_instant(driver: Duration) -> Option<Instant> {
    if driver.is_zero() {
        return None;
    }
    let now = clock_gettime(ClockId::CLOCK_MONOTONIC).ok()?;
    let sampled_at = Instant::now();
    let monotonic = Duration::new(
        now.tv_sec().try_into().ok()?,
        now.tv_nsec().try_into().ok()?,
    );
    sampled_at.checked_sub(monotonic.checked_sub(driver)?)
}

fn metadata(format: &PixFormat) -> io::Result<(Matrix, Range, Transfer)> {
    if format.pixel_format() == FourCc::Mjpeg {
        return Ok((Matrix::Bt601, Range::Full, Transfer::Srgb));
    }
    let space = format.color_space();
    let unsupported = || io::Error::new(ErrorKind::Unsupported, "unsupported V4L2 color metadata");
    let matrix = match format.ycbcr_enc().unwrap_or(YcbcrEncoding::Default) {
        YcbcrEncoding::Default => match space {
            ColorSpace::Rec709 => Matrix::Bt709,
            ColorSpace::Bt2020 => Matrix::Bt2020,
            _ => Matrix::Bt601,
        },
        YcbcrEncoding::E601 | YcbcrEncoding::Sycc => Matrix::Bt601,
        YcbcrEncoding::E709 => Matrix::Bt709,
        YcbcrEncoding::Bt2020 => Matrix::Bt2020,
        _ => return Err(unsupported()),
    };
    let range = if format.quantization() == Quantization::FullRange
        || (format.quantization() == Quantization::Default && space == ColorSpace::Jpeg)
    {
        Range::Full
    } else {
        Range::Limited
    };
    let transfer = match format.xfer_func() {
        XferFunc::Default => match space {
            ColorSpace::Srgb | ColorSpace::Jpeg => Transfer::Srgb,
            ColorSpace::Raw => Transfer::Linear,
            ColorSpace::Oprgb | ColorSpace::DciP3 | ColorSpace::Smpte240M => {
                return Err(unsupported());
            }
            _ => Transfer::Bt709,
        },
        XferFunc::Srgb => Transfer::Srgb,
        XferFunc::F709 => Transfer::Bt709,
        XferFunc::None => Transfer::Linear,
        _ => return Err(unsupported()),
    };
    Ok((matrix, range, transfer))
}
