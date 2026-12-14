use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::{
    bars::Settings as BarSettings,
    calibration::{Mesh, Point},
    color::Color,
    diagnostics::Level,
    fallback::{LossPolicy, ShutdownPolicy},
    output::CONTROLLER_MAX_LEDS,
    sampling::{Method, Zone},
    scenario::{Faults, Scenario},
    synthetic::{Effects, Geometry},
    temporal::{Filter, Timing},
};

pub const MAX_CONFIG_BYTES: usize = 1 << 20;

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub camera: Camera,
    pub camera_profiles: BTreeMap<String, Camera>,
    pub active_camera_profile: Option<String>,
    pub counts: [usize; 4],
    pub start_index: usize,
    pub clockwise: bool,
    pub corner_offsets: [[f32; 2]; 4],
    pub bottom_center_gap: f32,
    pub led_layout: Option<Vec<Zone>>,
    pub led_layouts: BTreeMap<String, NamedLayout>,
    pub active_led_layout: Option<String>,
    pub sampling_depths: [f32; 2],
    pub sampling_density: [usize; 2],
    pub sampling_method: Method,
    pub output_enabled: bool,
    pub destination: Option<SocketAddr>,
    pub output_fps: u16,
    pub camera_timeout_ms: u64,
    pub reconnect_ms: u64,
    pub on_camera_loss: LossPolicy,
    pub on_shutdown: ShutdownPolicy,
    pub log_level: Level,
    pub web_port: u16,
    pub web_bind: IpAddr,
    pub color: Color,
    pub color_profiles: BTreeMap<String, Color>,
    pub active_color_profile: Option<String>,
    pub timing: Timing,
    pub black_bars: BarSettings,
    pub calibration_profile: Option<PathBuf>,
    pub profile_directory: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum NamedLayout {
    Zones(Vec<Zone>),
    WithSampling(LayoutSettings),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutSettings {
    pub zones: Vec<Zone>,
    pub sampling_depths: [f32; 2],
    pub sampling_density: [usize; 2],
    pub sampling_method: Method,
}

impl NamedLayout {
    fn zones(&self) -> &[Zone] {
        match self {
            Self::Zones(zones) => zones,
            Self::WithSampling(layout) => &layout.zones,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum Camera {
    Synthetic {
        size: [u32; 2],
        fps: u16,
        #[serde(default)]
        effects: Effects,
        #[serde(default)]
        geometry: Geometry,
        #[serde(default = "default_seed")]
        seed: u64,
        #[serde(default)]
        faults: Faults,
    },
    File {
        path: PathBuf,
        size: [u32; 2],
        fps: u16,
    },
    #[cfg(target_os = "linux")]
    V4l2 {
        device: PathBuf,
        size: [u32; 2],
        fps: u16,
        encoding: PixelFormat,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        controls: Vec<CameraControl>,
        #[serde(default)]
        grid: Option<[usize; 2]>,
        #[serde(default)]
        observations: Option<Vec<Option<Point>>>,
    },
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Mjpeg,
    Yuyv,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CameraControl {
    pub id: u32,
    pub value: i64,
}

const fn default_seed() -> u64 {
    42
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            camera: Camera::Synthetic {
                size: [640, 480],
                fps: 60,
                effects: Effects::default(),
                geometry: Geometry::default(),
                seed: default_seed(),
                faults: Faults::default(),
            },
            camera_profiles: BTreeMap::new(),
            active_camera_profile: None,
            counts: [86, 49, 86, 49],
            start_index: 0,
            clockwise: true,
            corner_offsets: [[0.; 2]; 4],
            bottom_center_gap: 0.,
            led_layout: None,
            led_layouts: BTreeMap::new(),
            active_led_layout: None,
            sampling_depths: [0.02, 0.06],
            sampling_density: [8, 4],
            sampling_method: Method::Mean,
            output_enabled: false,
            destination: None,
            output_fps: 60,
            camera_timeout_ms: 250,
            reconnect_ms: 1000,
            on_camera_loss: LossPolicy::Release,
            on_shutdown: ShutdownPolicy::Release,
            log_level: Level::Info,
            web_port: 8080,
            web_bind: Ipv4Addr::UNSPECIFIED.into(),
            color: Color::default(),
            color_profiles: BTreeMap::new(),
            active_color_profile: None,
            timing: Timing::default(),
            black_bars: BarSettings::default(),
            calibration_profile: None,
            profile_directory: None,
        }
    }
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        Self::from_json(&read_bytes(path)?)
    }

    /// Read the primary or, if damaged or missing, its last validated backup.
    pub fn read_for_startup(path: &Path) -> io::Result<(Self, bool)> {
        match Self::read(path) {
            Ok(config) => Ok((config, false)),
            Err(error) if missing_or_invalid(&error) => {
                match Self::read(&sidecar(path, ".previous")?) {
                    Ok(mut backup) => {
                        backup.output_enabled = false;
                        Ok((backup, true))
                    }
                    Err(backup_error) => Err(io::Error::new(
                        error.kind(),
                        format!(
                            "could not load configuration ({error}) or its backup ({backup_error})"
                        ),
                    )),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Save a validated configuration and retain the previous valid version.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "configuration exceeds 1 MiB",
            ));
        }
        Self::from_json(&bytes)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sidecar(path, ".lock")?)?;
        lock.lock()?;
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "configuration destination must be a regular file",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let previous = read_bytes(path).and_then(|bytes| {
            Self::from_json(&bytes)?;
            Ok(bytes)
        });
        match previous {
            Ok(bytes) => crate::atomic_file::write(&sidecar(path, ".previous")?, &bytes)?,
            Err(error) if missing_or_invalid(&error) => {}
            Err(error) => return Err(error),
        }
        crate::atomic_file::write(path, &bytes)
    }

    pub fn from_json(bytes: &[u8]) -> io::Result<Self> {
        let mut config: Self = serde_json::from_slice(bytes)?;
        // Version zero denotes the same field names before the schema version was required.
        if config.version == 0 {
            config.version = 1;
        }
        config
            .validate()
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        Ok(config)
    }

    pub fn startup_camera(&self) -> Result<&Camera, &'static str> {
        match &self.active_camera_profile {
            Some(name) => self
                .camera_profiles
                .get(name)
                .ok_or("unknown camera profile"),
            None => Ok(&self.camera),
        }
    }

    pub fn startup_layout(&self) -> Result<Vec<Zone>, &'static str> {
        if let Some(name) = &self.active_led_layout {
            return self
                .led_layouts
                .get(name)
                .map(|layout| layout.zones().to_vec())
                .ok_or("unknown LED layout");
        }
        match &self.led_layout {
            Some(zones) => Ok(zones.clone()),
            None => self.generated_perimeter(),
        }
    }

    fn generated_perimeter(&self) -> Result<Vec<Zone>, &'static str> {
        crate::sampling::perimeter_with_gaps(
            self.counts,
            self.start_index,
            self.clockwise,
            self.corner_offsets,
            self.bottom_center_gap,
        )
    }

    pub fn available_color_profiles(&self) -> BTreeMap<String, Color> {
        builtin_color_profiles()
            .into_iter()
            .map(|(name, color)| (name.to_owned(), color))
            .chain(
                self.color_profiles
                    .iter()
                    .map(|(name, color)| (name.clone(), color.clone())),
            )
            .collect()
    }

    pub fn startup_color(&self) -> Result<Color, &'static str> {
        let Some(name) = &self.active_color_profile else {
            return Ok(self.color.clone());
        };
        self.color_profiles
            .get(name)
            .cloned()
            .or_else(|| {
                builtin_color_profiles()
                    .into_iter()
                    .find_map(|(preset, color)| (preset == name).then_some(color))
            })
            .ok_or("unknown color profile")
    }

    pub fn startup_sampling(&self) -> ([f32; 2], [usize; 2], Method) {
        if let Some(NamedLayout::WithSampling(layout)) = self
            .active_led_layout
            .as_ref()
            .and_then(|name| self.led_layouts.get(name))
        {
            return (
                layout.sampling_depths,
                layout.sampling_density,
                layout.sampling_method,
            );
        }
        (
            self.sampling_depths,
            self.sampling_density,
            self.sampling_method,
        )
    }

    #[cfg(target_os = "linux")]
    pub fn select_capture(
        &mut self,
        device: PathBuf,
        size: [u32; 2],
        fps: u16,
        encoding: PixelFormat,
    ) -> bool {
        let current = self.startup_camera().unwrap_or(&self.camera);
        self.camera = current.clone();
        self.active_camera_profile = None;
        if let Camera::V4l2 {
            device: current_device,
            size: current_size,
            fps: current_fps,
            encoding: current_encoding,
            ..
        } = &mut self.camera
            && *current_device == device
            && *current_size == size
            && *current_encoding == encoding
        {
            *current_fps = fps;
            return false;
        }
        self.camera = Camera::V4l2 {
            device,
            size,
            fps,
            encoding,
            controls: Vec::new(),
            grid: None,
            observations: None,
        };
        self.calibration_profile = None;
        self.output_enabled = false;
        true
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != 1 {
            return Err("unsupported configuration version");
        }
        if !(1..=120).contains(&self.output_fps)
            || !(50..=5000).contains(&self.camera_timeout_ms)
            || !(25..=60_000).contains(&self.reconnect_ms)
            || (self.output_enabled
                && self
                    .destination
                    .is_none_or(|addr| addr.port() == 0 || addr.ip().is_unspecified()))
        {
            return Err("invalid camera timeouts or UDP output configuration");
        }
        validate_sampling(self.sampling_depths, self.sampling_density)?;
        if self.camera_profiles.len() > 16 || self.led_layouts.len() > 16 {
            return Err("too many camera profiles or LED layouts");
        }
        for (name, camera) in &self.camera_profiles {
            validate_name(name)?;
            camera.validate()?;
        }
        for (name, layout) in &self.led_layouts {
            validate_name(name)?;
            validate_zones(layout.zones())?;
            if let NamedLayout::WithSampling(settings) = layout {
                validate_sampling(settings.sampling_depths, settings.sampling_density)?;
            }
        }
        if let Some(zones) = &self.led_layout {
            validate_zones(zones)?;
        } else {
            self.generated_perimeter()?;
        }
        self.camera.validate()?;
        self.startup_camera()?;
        let count = self.startup_layout()?.len();
        if self.output_enabled && count > CONTROLLER_MAX_LEDS {
            return Err("layout exceeds the RustRGB firmware LED limit");
        }
        self.on_camera_loss.validate()?;
        self.color.validate()?;
        self.black_bars.validate()?;
        Filter::new(self.timing, 0)?;
        if self.color_profiles.len() > 14 {
            return Err("too many custom color profiles");
        }
        for (name, color) in &self.color_profiles {
            validate_name(name)?;
            color.validate()?;
        }
        self.startup_color()?.validate()?;
        Ok(())
    }
}

impl Camera {
    fn validate(&self) -> Result<(), &'static str> {
        let (size, fps) = match self {
            Camera::Synthetic {
                size,
                fps,
                effects,
                geometry,
                faults,
                ..
            } => {
                effects.validate()?;
                geometry.validate()?;
                Scenario::new(Instant::now(), faults.clone())?;
                (*size, *fps)
            }
            Camera::File { size, fps, path } => {
                if path.as_os_str().is_empty() {
                    return Err("replay file path is required");
                }
                (*size, *fps)
            }
            #[cfg(target_os = "linux")]
            Camera::V4l2 {
                device,
                size,
                fps,
                grid,
                observations,
                controls,
                ..
            } => {
                if !device.starts_with("/dev") {
                    return Err("camera device must be under /dev");
                }
                if controls.len() > 64
                    || controls.iter().enumerate().any(|(index, control)| {
                        control.id == 0
                            || controls[..index]
                                .iter()
                                .any(|previous| previous.id == control.id)
                    })
                {
                    return Err("invalid or duplicate camera controls");
                }
                match (grid, observations) {
                    (Some(grid), Some(observations)) => {
                        if !grid.iter().all(|n| (2..=129).contains(n)) {
                            return Err("invalid inline calibration grid");
                        }
                        Mesh::new(grid[0], grid[1], *size, observations, 0.05)?;
                    }
                    (None, None) => {}
                    _ => return Err("provide both inline calibration fields"),
                }
                (*size, *fps)
            }
        };
        if !size.into_iter().all(|side| (2..=4096).contains(&side)) || !(1..=120).contains(&fps) {
            return Err("invalid capture dimensions or frame rate");
        }
        Ok(())
    }
}

fn builtin_color_profiles() -> [(&'static str, Color); 2] {
    [
        ("SDR", Color::default()),
        (
            "HDR optical",
            Color {
                brightness: 0.8,
                highlight_knee: 0.45,
                highlight_compression: 2.5,
                saturation: 0.95,
                ..Color::default()
            },
        ),
    ]
}

fn validate_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        return Err("invalid profile or layout name");
    }
    Ok(())
}

fn validate_sampling(depths: [f32; 2], density: [usize; 2]) -> Result<(), &'static str> {
    if !(0.0..depths[1]).contains(&depths[0])
        || !(0.0..=0.5).contains(&depths[1])
        || !density.into_iter().all(|n| (1..=32).contains(&n))
    {
        return Err("invalid sampling configuration");
    }
    Ok(())
}

fn validate_zones(zones: &[Zone]) -> Result<(), &'static str> {
    if zones.is_empty() || zones.len() > 1000 || zones.iter().any(|zone| !zone.is_valid()) {
        return Err("invalid custom LED layout");
    }
    Ok(())
}

fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "configuration exceeds 1 MiB",
        ));
    }
    Ok(bytes)
}

fn missing_or_invalid(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::UnexpectedEof
    )
}

fn sidecar(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "configuration file name is required",
        )
    })?;
    let mut name = name.to_os_string();
    name.push(suffix);
    Ok(path.with_file_name(name))
}

#[cfg(test)]
mod named_tests {
    use super::*;
    use crate::sampling::perimeter;

    #[test]
    fn named_selections_are_resolved_and_missing_names_are_rejected() {
        let mut input = serde_json::to_value(Config::default()).unwrap();
        input["camera_profiles"] = serde_json::json!({
            "Desk": {"backend":"synthetic","size":[320,240],"fps":30}
        });
        input["led_layouts"] = serde_json::json!({
            "Desk strip": perimeter([4, 2, 4, 2], 0, true).unwrap()
        });
        input["active_camera_profile"] = "Desk".into();
        input["active_color_profile"] = "HDR optical".into();
        input["active_led_layout"] = "Desk strip".into();
        let config = Config::from_json(&serde_json::to_vec(&input).unwrap()).unwrap();
        assert!(matches!(
            config.startup_camera().unwrap(),
            Camera::Synthetic {
                size: [320, 240],
                fps: 30,
                ..
            }
        ));
        assert_eq!(config.startup_layout().unwrap().len(), 12);
        assert_eq!(config.startup_color().unwrap().highlight_knee, 0.45);
        assert!(matches!(
            config.camera,
            Camera::Synthetic {
                size: [640, 480],
                ..
            }
        ));
        assert_eq!(config.startup_sampling().1, [8, 4]);
        let zones = input["led_layouts"]["Desk strip"].take();
        input["led_layouts"]["Desk strip"] = serde_json::json!({
            "zones": zones,
            "sampling_depths": [0.01, 0.07],
            "sampling_density": [12, 5],
            "sampling_method": "median"
        });
        let config = Config::from_json(&serde_json::to_vec(&input).unwrap()).unwrap();
        assert!(matches!(
            config.startup_sampling(),
            ([0.01, 0.07], [12, 5], Method::Median)
        ));
        input["active_led_layout"] = "missing".into();
        assert!(Config::from_json(&serde_json::to_vec(&input).unwrap()).is_err());
    }

    #[test]
    fn firmware_limit_applies_to_the_selected_named_layout() {
        let mut config = Config {
            output_enabled: true,
            destination: Some("127.0.0.1:19447".parse().unwrap()),
            active_led_layout: Some("Large test".into()),
            ..Config::default()
        };
        config.led_layouts.insert(
            "Large test".into(),
            NamedLayout::Zones(perimeter([100; 4], 0, true).unwrap()),
        );
        assert_eq!(
            config.validate(),
            Err("layout exceeds the RustRGB firmware LED limit")
        );
        config.output_enabled = false;
        config.validate().unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn configuration_preserves_calibration_for_rate_changes_only() {
        let device = PathBuf::from("/dev/video1");
        let mut config = Config::default();
        assert!(config.select_capture(device.clone(), [640, 480], 60, PixelFormat::Mjpeg));
        config.calibration_profile = Some("calibration.json".into());
        config.output_enabled = true;
        if let Camera::V4l2 { controls, .. } = &mut config.camera {
            controls.push(CameraControl {
                id: 10094849,
                value: 1,
            });
        }

        assert!(!config.select_capture(device.clone(), [640, 480], 30, PixelFormat::Mjpeg));
        assert!(config.output_enabled);
        assert!(config.calibration_profile.is_some());
        assert!(matches!(config.camera,
            Camera::V4l2 { fps: 30, ref controls, .. } if controls.len() == 1
        ));

        assert!(config.select_capture(device, [1280, 800], 30, PixelFormat::Mjpeg));
        assert!(!config.output_enabled);
        assert!(config.calibration_profile.is_none());
        assert!(matches!(
            config.camera,
            Camera::V4l2 {
                grid: None,
                observations: None,
                ref controls,
                ..
            } if controls.is_empty()
        ));
        config.validate().unwrap();
    }
}
