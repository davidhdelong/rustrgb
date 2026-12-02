use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub listen: SocketAddr,
    pub movie_dirs: Vec<PathBuf>,
    pub track_dir: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub concurrency: usize,
    pub threads: usize,
    pub acceleration: Acceleration,
    pub processing: Processing,
    pub controller: Controller,
    pub plex: Plex,
    pub intensity: f32,
    pub offset_ms: i64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".parse().unwrap(),
            movie_dirs: vec![],
            track_dir: "tracks".into(),
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            concurrency: 1,
            threads: 2,
            acceleration: Acceleration::Auto,
            processing: Processing::default(),
            controller: Controller::default(),
            plex: Plex::default(),
            intensity: 1.0,
            offset_ms: 0,
        }
    }
}
impl Config {
    pub async fn load(path: &Path) -> Result<Self> {
        match tokio::fs::read(path).await {
            Ok(bytes) => serde_json::from_slice(&bytes).context("Invalid config.json"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.concurrency),
            "Concurrency must be 1–8"
        );
        ensure!(
            (1..=32).contains(&self.threads),
            "FFmpeg thread limit must be 1–32"
        );
        ensure!(
            (0.0..=1.0).contains(&self.intensity),
            "Intensity must be 0–100%"
        );
        ensure!(
            (-5000..=5000).contains(&self.offset_ms) && self.offset_ms % 25 == 0,
            "Offset must be in 25 ms steps between -5000 and 5000"
        );
        ensure!(
            (1.0..=60.0).contains(&self.plex.idle_poll_seconds),
            "Plex idle poll must be 1–60 seconds"
        );
        self.controller.validate()?;
        self.processing.validate()
    }
}

#[derive(Default, Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceleration {
    #[default]
    Auto,
    Software,
    Qsv,
    Vaapi,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Controller {
    pub host: String,
    pub manual: bool,
    pub port: u16,
    pub edges: [usize; 4],
    pub start_corner: usize,
    pub start_offset: usize,
    pub clockwise: bool,
    pub bottom_gap: f32,
    pub blend_corners: bool,
}
impl Default for Controller {
    fn default() -> Self {
        Self {
            host: String::new(),
            manual: false,
            port: 19447,
            edges: [128, 71, 0, 71],
            start_corner: 3,
            start_offset: 0,
            clockwise: true,
            bottom_gap: 0.0,
            blend_corners: true,
        }
    }
}
impl Controller {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.edges.iter().all(|n| *n <= 387),
            "Edge counts exceed firmware capacity"
        );
        let count: usize = self.edges.iter().sum();
        ensure!(
            (1..=387).contains(&count) && self.start_offset < count && self.start_corner < 4,
            "LED count must be 1–387 with a valid start corner and offset"
        );
        ensure!(
            self.port != 0 && (0.0..=0.9).contains(&self.bottom_gap),
            "Invalid UDP port or bottom gap"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Plex {
    pub url: String,
    pub token: String,
    pub client: String,
    pub mappings: Vec<PathMapping>,
    pub automatic: bool,
    pub idle_poll_seconds: f32,
}
impl Default for Plex {
    fn default() -> Self {
        Self {
            url: String::new(),
            token: String::new(),
            client: String::new(),
            mappings: vec![],
            automatic: true,
            idle_poll_seconds: 4.0,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PathMapping {
    pub plex: String,
    pub local: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Processing {
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub zones: [usize; 4],
    pub black_bars: CropMode,
    pub black_threshold: u8,
    pub manual_crop: [f32; 4],
    pub sample_depth: f32,
    pub spatial_smoothing: f32,
    pub temporal_smoothing: f32,
    pub tone: Tone,
    pub target_nits: f32,
    pub exposure: f32,
    pub desaturation: f32,
    pub saturation: f32,
}
impl Default for Processing {
    fn default() -> Self {
        Self {
            fps: 24,
            width: 320,
            height: 180,
            zones: [20, 10, 20, 10],
            black_bars: CropMode::Adaptive,
            black_threshold: 12,
            manual_crop: [0.0; 4],
            sample_depth: 0.08,
            spatial_smoothing: 0.18,
            temporal_smoothing: 0.28,
            tone: Tone::Auto,
            target_nits: 100.0,
            exposure: 0.0,
            desaturation: 2.0,
            saturation: 1.0,
        }
    }
}
impl Processing {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            [10, 15, 20, 24, 25, 30, 60].contains(&self.fps),
            "Unsupported lighting frame rate"
        );
        ensure!(
            (64..=960).contains(&self.width) && (36..=540).contains(&self.height),
            "Invalid analysis resolution"
        );
        ensure!(
            self.zones.iter().all(|n| (1..=120).contains(n)),
            "Each virtual edge must have 1–120 zones"
        );
        ensure!(
            (2..=48).contains(&self.black_threshold),
            "Invalid black threshold"
        );
        ensure!(
            self.manual_crop.iter().all(|n| (0.0..=0.45).contains(n)),
            "Crop sides must be 0–45%"
        );
        ensure!(
            (0.02..=0.30).contains(&self.sample_depth)
                && (0.0..=1.0).contains(&self.spatial_smoothing)
                && (0.0..=0.98).contains(&self.temporal_smoothing),
            "Invalid sampling or smoothing"
        );
        ensure!(
            (40.0..=300.0).contains(&self.target_nits)
                && (-3.0..=3.0).contains(&self.exposure)
                && (0.0..=10.0).contains(&self.desaturation)
                && (0.0..=2.0).contains(&self.saturation),
            "Invalid color settings"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CropMode {
    Adaptive,
    Fixed,
    Manual,
    Disabled,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Auto,
    Bt2390,
    Mobius,
    Hable,
    Reinhard,
}
