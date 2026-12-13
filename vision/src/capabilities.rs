//! V4L2 enumeration and scalar UVC controls, separate from the streaming queue.
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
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
    Ok(CameraCapabilities {
        mode,
        description,
        formats,
        controls,
    })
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
    let dev = Device::open(path)?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
