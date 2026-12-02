use crate::config::Controller;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    hash::{BuildHasher, Hasher, RandomState},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::net::UdpSocket;

#[derive(Clone)]
struct Pixel {
    first: usize,
    second: usize,
    mix: f32,
}
pub struct Mapping(Vec<Pixel>);
impl Mapping {
    pub fn new(settings: &Controller, zones: [usize; 4]) -> Result<Self> {
        settings.validate()?;
        ensure!(
            zones.iter().all(|n| (1..=120).contains(n)),
            "Invalid virtual zone layout"
        );
        let starts = [
            0,
            zones[0],
            zones[0] + zones[1],
            zones[0] + zones[1] + zones[2],
        ];
        let mut pixels = vec![];
        for step in 0..4 {
            let edge = if settings.clockwise {
                (settings.start_corner + step) % 4
            } else {
                (settings.start_corner + 7 - step) % 4
            };
            let n = settings.edges[edge];
            for index in 0..n {
                let mut t = (index as f32 + 0.5) / n as f32;
                if !settings.clockwise {
                    t = 1.0 - t;
                }
                if edge == 2 && settings.bottom_gap > 0.0 {
                    t = t * (1.0 - settings.bottom_gap)
                        + if t >= 0.5 { settings.bottom_gap } else { 0.0 };
                }
                let position = t * zones[edge] as f32 - 0.5;
                let low = position.floor() as isize;
                let zone = |v: isize| {
                    if v < 0 && settings.blend_corners && settings.edges[(edge + 3) % 4] > 0 {
                        let previous = (edge + 3) % 4;
                        starts[previous] + zones[previous] - 1
                    } else if v >= zones[edge] as isize
                        && settings.blend_corners
                        && settings.edges[(edge + 1) % 4] > 0
                    {
                        starts[(edge + 1) % 4]
                    } else {
                        starts[edge] + v.clamp(0, zones[edge] as isize - 1) as usize
                    }
                };
                pixels.push(Pixel {
                    first: zone(low),
                    second: zone(low + 1),
                    mix: position - low as f32,
                });
            }
        }
        pixels.rotate_left(settings.start_offset);
        Ok(Self(pixels))
    }
    pub fn colors(&self, virtual_rgb: &[u8], intensity: f32, physical: &mut Vec<u8>) {
        physical.clear();
        for pixel in &self.0 {
            for c in 0..3 {
                let first = f32::from(virtual_rgb[pixel.first * 3 + c]);
                let second = f32::from(virtual_rgb[pixel.second * 3 + c]);
                physical.push(((first + (second - first) * pixel.mix) * intensity).round() as u8);
            }
        }
    }
}

#[derive(Serialize)]
pub struct ControllerStatus {
    pub host: String,
    pub port: u16,
    pub led_count: usize,
    pub capture_enabled: bool,
    pub capture_active: bool,
    pub powered: Option<bool>,
}
fn host_url(host: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(&format!("http://{host}"))
        .context("Enter a controller hostname or IPv4 address")?;
    ensure!(
        url.has_host()
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter a controller hostname or address"
    );
    Ok(url)
}
pub async fn discover(client: &reqwest::Client, settings: &Controller) -> Result<ControllerStatus> {
    let url = host_url(&settings.host)?;
    let response: serde_json::Value = client
        .get(url.join("json/settings")?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let count = response["led_count"]
        .as_u64()
        .context("Controller does not report its LED count")? as usize;
    let enabled = response["capture_enabled"]
        .as_bool()
        .context("Controller does not report its capture setting")?;
    let powered = if let Ok(result) = client.get(url.join("json/state")?).send().await {
        result.json::<serde_json::Value>().await.ok().and_then(|v| {
            v["on"]
                .as_bool()
                .map(|on| on && v["seg"][0]["on"].as_bool().unwrap_or(true))
        })
    } else {
        None
    };
    Ok(ControllerStatus {
        host: settings.host.clone(),
        port: response["capture_udp_port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(settings.port),
        led_count: count,
        capture_enabled: enabled,
        capture_active: response["capture_active"].as_bool().unwrap_or(false),
        powered,
    })
}

pub struct Encoder {
    pub session: u32,
    pub sequence: u32,
}
impl Encoder {
    pub fn new() -> Self {
        let mut hash = RandomState::new().build_hasher();
        hash.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        Self {
            session: hash.finish() as u32,
            sequence: 0,
        }
    }
    pub fn packet(&mut self, colors: &[u8], out: &mut Vec<u8>) {
        self.sequence = self.sequence.wrapping_add(1);
        out.clear();
        out.extend_from_slice(b"RGB1");
        out.extend_from_slice(&self.session.to_be_bytes());
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(colors);
    }
}

struct Brightness {
    client: reqwest::Client,
    url: reqwest::Url,
    restore: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    )>,
}

impl Brightness {
    async fn read(client: &reqwest::Client, url: &reqwest::Url) -> Result<u64> {
        let state: serde_json::Value = client
            .get(url.clone())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        state["bri"]
            .as_u64()
            .filter(|value| (1..=255).contains(value))
            .context("Controller did not report master brightness")
    }

    async fn write(client: &reqwest::Client, url: &reqwest::Url, brightness: u64) -> Result<()> {
        client
            .post(url.clone())
            .json(&serde_json::json!({"bri":brightness}))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    async fn start(&mut self) -> Result<()> {
        if self.restore.is_some() {
            return Ok(());
        }
        let (client, url) = (self.client.clone(), self.url.clone());
        let previous = Self::read(&client, &url).await?;
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = tokio::time::sleep(tokio::time::Duration::from_secs(2)) => {
                        if Self::read(&client, &url).await.is_ok_and(|value| value != 255) {
                            let _ = Self::write(&client, &url, 255).await;
                        }
                    }
                }
            }
            if previous != 255
                && let Err(error) = Self::write(&client, &url, previous).await
            {
                eprintln!("Could not restore controller brightness: {error:#}");
            }
        });
        self.restore = Some((stop, worker));
        if previous != 255 {
            Self::write(&self.client, &self.url, 255).await?;
        }
        Ok(())
    }

    async fn stop(&mut self) {
        if let Some((stop, worker)) = self.restore.take() {
            let _ = stop.send(());
            let _ = worker.await;
        }
    }
}

pub struct Output {
    socket: UdpSocket,
    encoder: Encoder,
    packet: Vec<u8>,
    leds: usize,
    pub settings: Controller,
    brightness: Option<Brightness>,
}
impl Output {
    pub async fn open(client: &reqwest::Client, settings: &Controller) -> Result<Self> {
        settings.validate()?;
        let host = host_url(&settings.host)?
            .host_str()
            .context("Controller address is missing")?
            .to_owned();
        let leds = settings.edges.iter().sum();
        let port = if settings.manual {
            settings.port
        } else {
            let probe = discover(client, settings).await?;
            ensure!(
                probe.led_count == leds,
                "Configured LEDs ({leds}) differ from the controller ({})",
                probe.led_count
            );
            ensure!(
                probe.capture_enabled,
                "Enable Camera capture on the controller"
            );
            ensure!(
                probe.powered != Some(false),
                "Turn on the controller before sending live colors"
            );
            ensure!(
                !probe.capture_active,
                "Another source is already streaming to the controller"
            );
            probe.port
        };
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        socket.connect((host.as_str(), port)).await?;
        Ok(Self {
            socket,
            encoder: Encoder::new(),
            packet: Vec::with_capacity(12 + leds * 3),
            leds,
            settings: settings.clone(),
            brightness: if settings.manual {
                None
            } else {
                Some(Brightness {
                    client: client.clone(),
                    url: host_url(&settings.host)?.join("json/state")?,
                    restore: None,
                })
            },
        })
    }
    pub async fn send(&mut self, colors: &[u8]) -> Result<()> {
        ensure!(colors.len() == self.leds * 3, "Wrong number of LED colors");
        if let Some(brightness) = &mut self.brightness {
            brightness.start().await?;
        }
        self.encoder.packet(colors, &mut self.packet);
        self.socket.send(&self.packet).await?;
        Ok(())
    }
    pub async fn stop(mut self) {
        self.release().await;
    }
    pub async fn release(&mut self) {
        self.encoder.packet(&[], &mut self.packet);
        let _ = self.socket.send(&self.packet).await;
        if let Some(brightness) = &mut self.brightness {
            brightness.stop().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packet_matches_firmware_and_wraps_sequence() {
        let mut enc = Encoder {
            session: 0x01020304,
            sequence: u32::MAX - 1,
        };
        let mut out = vec![];
        enc.packet(&[18, 19, 20].repeat(270), &mut out);
        assert_eq!(out.len(), 822);
        assert_eq!(
            &out[..15],
            b"RGB1\x01\x02\x03\x04\xff\xff\xff\xff\x12\x13\x14"
        );
        enc.packet(&[], &mut out);
        assert_eq!(out, b"RGB1\x01\x02\x03\x04\0\0\0\0");
    }
    #[test]
    fn remaps_three_sides_in_both_directions() -> Result<()> {
        let settings = Controller {
            edges: [2, 1, 0, 1],
            blend_corners: false,
            ..Default::default()
        };
        let mut out = vec![];
        let input = [[255, 0, 0], [0, 255, 0], [0, 0, 0], [0, 0, 255]].concat();
        Mapping::new(&settings, [1; 4])?.colors(&input, 1.0, &mut out);
        assert_eq!(
            out,
            [[0, 0, 255], [255, 0, 0], [255, 0, 0], [0, 255, 0]].concat()
        );
        let reverse = Controller {
            clockwise: false,
            start_corner: 2,
            ..settings
        };
        Mapping::new(&reverse, [1; 4])?.colors(&input, 1.0, &mut out);
        assert_eq!(
            out,
            [[0, 255, 0], [255, 0, 0], [255, 0, 0], [0, 0, 255]].concat()
        );
        Ok(())
    }
}
