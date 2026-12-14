//! V4L2 enumeration and scalar UVC controls, separate from the streaming queue.
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use linux_video::{Device, types::*};
use serde::Serialize;

#[derive(Serialize)]
pub struct CameraIdentity {
    pub device: PathBuf,
    pub stable_paths: Vec<PathBuf>,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
    pub serial: Option<String>,
    pub description: String,
}

pub fn discover() -> io::Result<Vec<CameraIdentity>> {
    let mut stable_links = Vec::new();
    for folder in ["/dev/v4l/by-id", "/dev/v4l/by-path"] {
        if let Ok(entries) = fs::read_dir(folder) {
            for entry in entries.filter_map(Result::ok) {
                if let Ok(target) = fs::canonicalize(entry.path()) {
                    stable_links.push((target, entry.path()));
                }
            }
        }
    }
    stable_links.sort_unstable();
    let mut result = Vec::new();
    for path in crate::camera::devices()? {
        let Ok(description) = Device::open(&path).and_then(|device| device.capabilities()) else {
            continue;
        };
        let description = description.to_string();
        let stable_paths = stable_links
            .iter()
            .filter(|(target, _)| target == &path)
            .map(|(_, path)| path.clone())
            .collect();
        let (vendor_id, product_id, serial) = path
            .file_name()
            .and_then(|node| {
                fs::canonicalize(
                    Path::new("/sys/class/video4linux")
                        .join(node)
                        .join("device"),
                )
                .ok()
            })
            .map_or((None, None, None), |device| usb_identity(&device));
        result.push(CameraIdentity {
            device: path,
            stable_paths,
            vendor_id,
            product_id,
            serial,
            description,
        });
    }
    Ok(result)
}

fn usb_identity(path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    fn attribute(path: &Path, name: &str) -> Option<String> {
        fs::read_to_string(path.join(name))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    for parent in path.ancestors() {
        if let (Some(vendor), Some(product)) = (
            attribute(parent, "idVendor"),
            attribute(parent, "idProduct"),
        ) {
            return (Some(vendor), Some(product), attribute(parent, "serial"));
        }
    }
    (None, None, None)
}

#[derive(Serialize)]
pub struct CameraCapabilities {
    pub mode: String,
    pub description: String,
    pub formats: Vec<FormatInfo>,
    pub controls: Vec<ControlInfo>,
    pub can_lock_color: bool,
    pub exposure_us: Option<u64>,
}

#[derive(Serialize)]
pub struct FormatInfo {
    pub fourcc: String,
    pub sizes: Vec<SizeInfo>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SizeInfo {
    Discrete {
        size: [u32; 2],
        intervals: Vec<Interval>,
    },
    Range {
        min: [u32; 2],
        max: [u32; 2],
        step: [u32; 2],
    },
    DriverReported {
        description: String,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Interval {
    Discrete {
        seconds: [u32; 2],
    },
    Range {
        min: [u32; 2],
        max: [u32; 2],
        step: [u32; 2],
    },
    DriverReported {
        description: String,
    },
}

#[derive(Serialize)]
pub struct ControlInfo {
    pub id: u32,
    pub name: String,
    pub kind: String,
    pub min: String,
    pub max: String,
    pub step: String,
    pub value: Option<String>,
    pub editable: bool,
    pub choices: Vec<Choice>,
    pub exposure_presets: Vec<Choice>,
}

#[derive(Serialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

pub fn capabilities(path: &Path) -> io::Result<CameraCapabilities> {
    let dev = Device::open(path)?;
    let mode = dev.format(BufferType::VideoCapture)?.to_string();
    let description = dev.capabilities()?.to_string();
    let formats = dev
        .formats(BufferType::VideoCapture)
        .take(32)
        .map(|format| {
            let fourcc = format?.pixel_format();
            let sizes = dev
                .sizes(fourcc)
                .take(128)
                .map(|size| {
                    let size = size?;
                    if let Some(area) = size.try_ref::<FrmSizeDiscrete>() {
                        let [w, h] = [area.width(), area.height()];
                        let intervals = dev
                            .intervals(fourcc, w, h)
                            .take(64)
                            .map(|interval| interval.map(|ival| parse_interval(&ival)))
                            .collect::<io::Result<Vec<_>>>()?;
                        Ok(SizeInfo::Discrete {
                            size: [w, h],
                            intervals,
                        })
                    } else if let Some(range) = size.try_ref::<FrmSizeStepwise>() {
                        Ok(SizeInfo::Range {
                            min: [range.min_width(), range.min_height()],
                            max: [range.max_width(), range.max_height()],
                            step: [range.step_width(), range.step_height()],
                        })
                    } else {
                        Ok(SizeInfo::DriverReported {
                            description: size.to_string(),
                        })
                    }
                })
                .collect::<io::Result<Vec<_>>>()?;
            Ok(FormatInfo {
                fourcc: fourcc.to_string(),
                sizes,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let controls = dev
        .controls(None)
        .take(256)
        .map(|control| {
            let control = control?;
            let query: &QueryExtCtrl = control.as_ref();
            let flags = query.flags();
            let value = if scalar(query)
                && !flags.contains(CtrlFlag::WriteOnly)
                && !flags.contains(CtrlFlag::Disabled)
            {
                let mut value = Value::from(query);
                if dev.get_control(&mut value).is_ok() {
                    value
                        .try_ref::<i32>()
                        .map(ToString::to_string)
                        .or_else(|| value.try_ref::<i64>().map(ToString::to_string))
                        .or_else(|| value.try_ref::<u32>().map(ToString::to_string))
                        .or_else(|| value.try_ref::<bool>().map(|b| u8::from(*b).to_string()))
                } else {
                    None
                }
            } else {
                None
            };
            let choices = if matches!(query.type_(), CtrlType::Menu | CtrlType::IntegerMenu) {
                dev.control_items(&control)
                    .into_iter()
                    .flatten()
                    .take(128)
                    .filter_map(Result::ok)
                    .map(|item| Choice {
                        value: item.index().to_string(),
                        label: item
                            .name()
                            .map(str::to_owned)
                            .or_else(|| item.value().map(|v| v.to_string()))
                            .unwrap_or_else(|| item.index().to_string()),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let exposure_presets = if query.id() == u32::from(CtrlId::ExposureAbsolute) {
                exposure_presets(query.min(), query.max(), query.step())
            } else {
                Vec::new()
            };
            Ok(ControlInfo {
                id: query.id(),
                name: query.name().to_owned(),
                kind: query.type_().to_string(),
                min: query.min().to_string(),
                max: query.max().to_string(),
                step: query.step().to_string(),
                value,
                editable: writable(query),
                choices,
                exposure_presets,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let exposure_us = controls
        .iter()
        .find(|control| control.id == EXPOSURE)
        .and_then(|control| control.value.as_deref()?.parse::<u64>().ok())
        .filter(|duration| *duration > 0)
        .and_then(|duration| duration.checked_mul(100));
    Ok(CameraCapabilities {
        mode,
        description,
        formats,
        can_lock_color: automatic_exposure_mode(&dev).is_ok()
            && [EXPOSURE, AUTO_BALANCE, TEMPERATURE]
                .into_iter()
                .all(|id| dev.control(id).is_ok()),
        controls,
        exposure_us,
    })
}

pub fn validate_capture_mode(
    path: &Path,
    size: [u32; 2],
    fps: u16,
    encoding: crate::config::PixelFormat,
) -> io::Result<()> {
    let dev = Device::open(path)?;
    let fourcc = match encoding {
        crate::config::PixelFormat::Mjpeg => FourCc::Mjpeg,
        crate::config::PixelFormat::Yuyv => FourCc::Yuyv,
    };
    let invalid = || {
        io::Error::new(
            ErrorKind::InvalidInput,
            "camera does not advertise this mode",
        )
    };
    if !dev
        .formats(BufferType::VideoCapture)
        .take(32)
        .any(|format| format.is_ok_and(|format| format.pixel_format() == fourcc))
    {
        return Err(invalid());
    }
    let [w, h] = size;
    let mut supported = false;
    for area in dev.sizes(fourcc).take(128) {
        let area = area?;
        if let Some(mode) = area.try_ref::<FrmSizeDiscrete>() {
            supported = [mode.width(), mode.height()] == size;
        } else if let Some(mode) = area.try_ref::<FrmSizeStepwise>() {
            supported = on_step(
                w.into(),
                mode.min_width().into(),
                mode.max_width().into(),
                mode.step_width().into(),
            ) && on_step(
                h.into(),
                mode.min_height().into(),
                mode.max_height().into(),
                mode.step_height().into(),
            );
        }
        if supported {
            break;
        }
    }
    if supported {
        for interval in dev.intervals(fourcc, w, h).take(64) {
            if supports_rate(parse_interval(&interval?), fps) {
                return Ok(());
            }
        }
    }
    Err(invalid())
}

fn supports_rate(interval: Interval, fps: u16) -> bool {
    if fps == 0 {
        return false;
    }
    let fps = i128::from(fps);
    let rational = |[num, den]: [u32; 2]| (i128::from(num), i128::from(den));
    match interval {
        Interval::Discrete { seconds } => {
            let (num, den) = rational(seconds);
            den != 0 && num * fps == den
        }
        Interval::Range { min, max, step } => {
            let (min_num, min_den) = rational(min);
            let (max_num, max_den) = rational(max);
            let (step_num, step_den) = rational(step);
            let offset = min_den - min_num * fps;
            min_den != 0
                && max_den != 0
                && offset >= 0
                && max_den <= max_num * fps
                && (step_num == 0
                    || (step_den != 0 && (offset * step_den) % (min_den * fps * step_num) == 0))
        }
        Interval::DriverReported { .. } => false,
    }
}

fn parse_interval(interval: &FrmIvalEnum) -> Interval {
    let pair = |value: Fract| [value.numerator(), value.denominator()];
    if let Some(value) = interval.try_ref::<Fract>() {
        Interval::Discrete {
            seconds: pair(*value),
        }
    } else if let Some(range) = interval.try_ref::<FrmIvalStepwise>() {
        Interval::Range {
            min: pair(range.min()),
            max: pair(range.max()),
            step: pair(range.step()),
        }
    } else {
        Interval::DriverReported {
            description: interval.to_string(),
        }
    }
}

fn exposure_presets(min: i64, max: i64, step: u64) -> Vec<Choice> {
    [30, 60, 120, 240]
        .into_iter()
        .filter_map(|denominator| {
            let value = (10_000 + denominator / 2) / denominator;
            on_step(value, min, max, step).then(|| Choice {
                value: value.to_string(),
                label: format!("1/{denominator} s"),
            })
        })
        .collect()
}

fn scalar(query: &QueryExtCtrl) -> bool {
    !query.has_payload()
        && matches!(
            query.type_(),
            CtrlType::Integer
                | CtrlType::Integer64
                | CtrlType::Boolean
                | CtrlType::Menu
                | CtrlType::IntegerMenu
        )
}

fn writable(query: &QueryExtCtrl) -> bool {
    scalar(query)
        && ![
            CtrlFlag::ReadOnly,
            CtrlFlag::Inactive,
            CtrlFlag::Disabled,
            CtrlFlag::Grabbed,
            CtrlFlag::ModifyLayout,
        ]
        .into_iter()
        .any(|flag| query.flags().contains(flag))
}

fn on_step(value: i64, min: i64, max: i64, step: u64) -> bool {
    (min..=max).contains(&value)
        && u64::try_from(i128::from(value) - i128::from(min))
            .is_ok_and(|offset| offset.is_multiple_of(step.max(1)))
}

pub fn set_control(path: &Path, id: u32, next: i64) -> io::Result<()> {
    write_control(&Device::open(path)?, id, next)
}

pub(crate) fn write_control(dev: &Device, id: u32, next: i64) -> io::Result<()> {
    let control = dev.control(id)?;
    let query: &QueryExtCtrl = control.as_ref();
    let invalid = || {
        io::Error::new(
            ErrorKind::InvalidInput,
            "control value is unavailable or unsupported",
        )
    };
    if !writable(query) || !on_step(next, query.min(), query.max(), query.step()) {
        return Err(invalid());
    }
    if let Some(items) = dev.control_items(&control)
        && !items
            .take(128)
            .filter_map(Result::ok)
            .any(|item| i64::from(item.index()) == next)
    {
        return Err(invalid());
    }
    let mut value = Value::from(query);
    if let Some(field) = value.try_mut::<i32>() {
        *field = i32::try_from(next).map_err(|_| invalid())?;
    } else if let Some(field) = value.try_mut::<i64>() {
        *field = next;
    } else if let Some(field) = value.try_mut::<bool>() {
        *field = next == 1;
    } else if let Some(field) = value.try_mut::<u32>() {
        *field = u32::try_from(next).map_err(|_| invalid())?;
    } else {
        return Err(invalid());
    }
    dev.set_control(&value)
}

const EXPOSURE_MODE: u32 = CtrlId::ExposureAuto as u32;
const EXPOSURE: u32 = CtrlId::ExposureAbsolute as u32;
const AUTO_BALANCE: u32 = CtrlId::AutoWhiteBalance as u32;
const TEMPERATURE: u32 = CtrlId::WhiteBalanceTemperature as u32;
const MANUAL_EXPOSURE: i64 = ExposureAutoType::Manual as i64;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LockedColor {
    pub exposure_us: i64,
    pub temperature_kelvin: i64,
}

impl LockedColor {
    pub fn startup_controls(&self) -> [crate::config::CameraControl; 4] {
        [
            (EXPOSURE_MODE, MANUAL_EXPOSURE),
            (AUTO_BALANCE, 0),
            (EXPOSURE, self.exposure_us / 100),
            (TEMPERATURE, self.temperature_kelvin),
        ]
        .map(|(id, value)| crate::config::CameraControl { id, value })
    }
}

fn automatic_exposure_mode(dev: &Device) -> io::Result<i64> {
    let control = dev.control(EXPOSURE_MODE)?;
    let query: &QueryExtCtrl = control.as_ref();
    let choices: Vec<_> = dev
        .control_items(&control)
        .into_iter()
        .flatten()
        .take(128)
        .filter_map(Result::ok)
        .map(|item| i64::from(item.index()))
        .collect();
    if writable(query) && choices.contains(&MANUAL_EXPOSURE) {
        for mode in [ExposureAutoType::Auto, ExposureAutoType::AperturePriority] {
            if choices.contains(&(mode as i64)) {
                return Ok(mode as i64);
            }
        }
    }
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "automatic and manual exposure are required",
    ))
}

fn read_control(dev: &Device, id: u32) -> io::Result<i64> {
    let control = dev.control(id)?;
    let query: &QueryExtCtrl = control.as_ref();
    let mut value = Value::from(query);
    dev.get_control(&mut value)?;
    value
        .try_ref::<i32>()
        .map(|&value| i64::from(value))
        .or_else(|| value.try_ref::<bool>().map(|&value| i64::from(value)))
        .or_else(|| value.try_ref::<u32>().map(|&value| i64::from(value)))
        .ok_or_else(|| io::Error::new(ErrorKind::Unsupported, "expected a scalar camera control"))
}

pub fn lock_color(path: &Path) -> io::Result<LockedColor> {
    let dev = Device::open(path)?;
    lock_color_controls(
        automatic_exposure_mode(&dev)?,
        |id| read_control(&dev, id),
        |id, value| write_control(&dev, id, value),
        thread::sleep,
    )
}

fn lock_color_controls(
    automatic_exposure: i64,
    read: impl Fn(u32) -> io::Result<i64>,
    write: impl Fn(u32, i64) -> io::Result<()>,
    pause: impl Fn(Duration),
) -> io::Result<LockedColor> {
    let initial_exposure_mode = read(EXPOSURE_MODE)?;
    let initial_balance_mode = read(AUTO_BALANCE)?;
    let initial_exposure = read(EXPOSURE)?;
    let initial_temperature = read(TEMPERATURE)?;
    let set = |id, value| {
        write(id, value)?;
        if read(id)? == value {
            Ok(())
        } else {
            Err(io::Error::other(
                "camera did not retain the requested setting",
            ))
        }
    };
    let result = (|| {
        set(EXPOSURE_MODE, automatic_exposure)?;
        set(AUTO_BALANCE, 1)?;
        pause(Duration::from_millis(1500));
        let mut previous = (read(EXPOSURE)?, read(TEMPERATURE)?);
        let mut stable = 0;
        for _ in 0..10 {
            pause(Duration::from_millis(250));
            let measured = (read(EXPOSURE)?, read(TEMPERATURE)?);
            if measured.0 > 0
                && measured.1 > 0
                && measured.0.abs_diff(previous.0) <= (measured.0 as u64 / 100).max(1)
                && measured.1.abs_diff(previous.1) <= 100
            {
                stable += 1;
            } else {
                stable = 0;
            }
            previous = measured;
            if stable == 2 {
                set(EXPOSURE_MODE, MANUAL_EXPOSURE)?;
                set(AUTO_BALANCE, 0)?;
                set(EXPOSURE, measured.0)?;
                set(TEMPERATURE, measured.1)?;
                if read(EXPOSURE)? != measured.0 {
                    return Err(io::Error::other(
                        "exposure changed when white balance was locked",
                    ));
                }
                return Ok(LockedColor {
                    exposure_us: measured.0.saturating_mul(100),
                    temperature_kelvin: measured.1,
                });
            }
        }
        Err(io::Error::new(
            ErrorKind::TimedOut,
            "camera readings did not settle",
        ))
    })();
    if let Err(error) = result {
        let exposure_restored = set(EXPOSURE_MODE, initial_exposure_mode).and_then(|()| {
            if initial_exposure_mode == MANUAL_EXPOSURE {
                set(EXPOSURE, initial_exposure)?;
            }
            Ok(())
        });
        let balance_restored = set(AUTO_BALANCE, initial_balance_mode).and_then(|()| {
            if initial_balance_mode == 0 {
                set(TEMPERATURE, initial_temperature)?;
            }
            Ok(())
        });
        if exposure_restored.is_err() || balance_restored.is_err() {
            return Err(io::Error::other(format!(
                "{error}. Camera settings could not be fully restored"
            )));
        }
        return Err(error);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_rate_requires_an_advertised_interval() {
        assert!(supports_rate(Interval::Discrete { seconds: [2, 120] }, 60));
        assert!(!supports_rate(
            Interval::Discrete {
                seconds: [1001, 30000]
            },
            30
        ));
        let range = || Interval::Range {
            min: [1, 120],
            max: [1, 30],
            step: [1, 120],
        };
        assert!(supports_rate(range(), 120));
        assert!(supports_rate(range(), 60));
        assert!(supports_rate(range(), 30));
        assert!(!supports_rate(range(), 90));
        assert!(!supports_rate(range(), 20));
        assert!(!supports_rate(range(), 0));
        assert!(supports_rate(
            Interval::Range {
                min: [1, 120],
                max: [1, 30],
                step: [0, 1],
            },
            90
        ));
    }

    #[test]
    fn color_lock_copies_automatic_values_into_manual_controls() {
        let values = std::cell::RefCell::new([MANUAL_EXPOSURE, 0, 100, 4000]);
        let slot = |id| {
            [EXPOSURE_MODE, AUTO_BALANCE, EXPOSURE, TEMPERATURE]
                .iter()
                .position(|&control| control == id)
                .unwrap()
        };
        let automatic = ExposureAutoType::AperturePriority as i64;
        let result = lock_color_controls(
            automatic,
            |id| Ok(values.borrow()[slot(id)]),
            |id, value| {
                let mut values = values.borrow_mut();
                values[slot(id)] = value;
                match (id, value) {
                    (EXPOSURE_MODE, MANUAL_EXPOSURE) => values[2] = 150,
                    (EXPOSURE_MODE, _) => values[2] = 83,
                    (AUTO_BALANCE, 0) => values[3] = 4000,
                    (AUTO_BALANCE, _) => values[3] = 5300,
                    _ => {}
                }
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            result,
            LockedColor {
                exposure_us: 8300,
                temperature_kelvin: 5300
            }
        );
        assert_eq!(*values.borrow(), [MANUAL_EXPOSURE, 0, 83, 5300]);
    }

    #[test]
    fn failed_color_lock_restores_initial_manual_settings() {
        let values = std::cell::RefCell::new([MANUAL_EXPOSURE, 0, 100, 4000]);
        let slot = |id| {
            [EXPOSURE_MODE, AUTO_BALANCE, EXPOSURE, TEMPERATURE]
                .iter()
                .position(|&control| control == id)
                .unwrap()
        };
        let result = lock_color_controls(
            ExposureAutoType::Auto as i64,
            |id| Ok(values.borrow()[slot(id)]),
            |id, value| {
                if id == TEMPERATURE && value == 5300 {
                    return Err(io::Error::other("failed to apply measured temperature"));
                }
                let mut values = values.borrow_mut();
                values[slot(id)] = value;
                if id == EXPOSURE_MODE && value != MANUAL_EXPOSURE {
                    values[2] = 83;
                }
                if id == AUTO_BALANCE && value == 1 {
                    values[3] = 5300;
                }
                Ok(())
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(*values.borrow(), [MANUAL_EXPOSURE, 0, 100, 4000]);
    }

    #[test]
    fn exposure_presets_only_include_supported_steps() {
        let exact = exposure_presets(1, 200, 1);
        assert_eq!(
            exact
                .iter()
                .map(|choice| choice.value.as_str())
                .collect::<Vec<_>>(),
            ["167", "83", "42"]
        );
        let coarse = exposure_presets(2, 200, 2);
        assert_eq!(coarse.len(), 1);
        assert_eq!(coarse[0].label, "1/240 s");
        assert!(on_step(i64::MAX, i64::MIN, i64::MAX, 1));
    }
}
