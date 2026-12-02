use crate::config::{Acceleration, Config, Tone};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{path::Path, process::Stdio};
use tokio::process::{Child, Command};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Hdr {
    Sdr,
    Hdr10,
    Hdr10Plus,
    Hlg,
    DolbyVision,
}
#[derive(Clone, Debug, Serialize)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub display_width: f64,
    pub display_height: f64,
    pub duration: f64,
    pub start: f64,
    pub codec: String,
    pub hdr: Hdr,
    pub primaries: String,
    pub transfer: String,
    pub matrix: String,
    pub range: String,
    pub depth: u32,
    pub dolby_profile: Option<u64>,
    pub dolby_base: Option<u64>,
    pub mastering: Option<Value>,
    pub max_cll: Option<u64>,
    pub max_fall: Option<u64>,
    #[serde(skip)]
    pub index: u64,
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
}
fn integer(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn tag(v: &Value, key: &str) -> Option<String> {
    v[key]
        .as_str()
        .filter(|s| !matches!(*s, "" | "unknown" | "unspecified" | "reserved"))
        .filter(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        })
        .map(str::to_owned)
}
fn ratio(value: &Value) -> Option<f64> {
    let (a, b) = value.as_str()?.split_once(':')?;
    let result = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (result.is_finite() && result > 0.0).then_some(result)
}

impl Info {
    fn from_probe(probe: &Value, frames: &Value) -> Result<Self> {
        let video = probe["streams"]
            .as_array()
            .context("FFprobe returned no streams")?
            .iter()
            .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
            .context("Source contains no playable video")?;
        let width = integer(&video["width"]).unwrap_or(0) as u32;
        let height = integer(&video["height"]).unwrap_or(0) as u32;
        ensure!(width > 0 && height > 0, "Invalid video dimensions");
        let mut display_width =
            f64::from(width) * ratio(&video["sample_aspect_ratio"]).unwrap_or(1.0);
        let mut display_height = f64::from(height);
        let side = |v: &Value| -> Vec<Value> {
            v["side_data_list"].as_array().cloned().unwrap_or_default()
        };
        let mut data = side(video);
        data.extend(
            frames["frames"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(side),
        );
        let rotation = data
            .iter()
            .find_map(|d| number(&d["rotation"]))
            .or_else(|| number(&video["tags"]["rotate"]))
            .unwrap_or(0.0);
        if (rotation.abs() as i32) % 180 == 90 {
            std::mem::swap(&mut display_width, &mut display_height);
        }
        let start = number(&probe["format"]["start_time"])
            .or_else(|| number(&video["start_time"]))
            .unwrap_or(0.0);
        let is_matroska = probe["format"]["format_name"].as_str().is_some_and(|name| {
            name.split(',')
                .any(|name| matches!(name, "matroska" | "webm"))
        });
        let duration = number(&probe["format"]["duration"])
            .map(|duration| {
                if is_matroska {
                    duration - start.max(0.0)
                } else {
                    duration
                }
            })
            .filter(|duration| *duration > 0.0)
            .or_else(|| number(&video["duration"]).filter(|duration| *duration > 0.0))
            .context("FFprobe could not determine the movie duration")?;
        let transfer = tag(video, "color_transfer").unwrap_or_else(|| "bt709".into());
        let dolby = data.iter().find(|d| integer(&d["dv_profile"]).is_some());
        let dolby_profile = dolby.and_then(|d| integer(&d["dv_profile"]));
        let dolby_base = dolby.and_then(|d| integer(&d["dv_bl_signal_compatibility_id"]));
        let dynamic = data.iter().any(|d| {
            d["side_data_type"]
                .as_str()
                .is_some_and(|s| s.contains("2094-40") || s.contains("HDR10+"))
        });
        let hdr = if dolby_profile.is_some() {
            Hdr::DolbyVision
        } else if transfer == "arib-std-b67" {
            Hdr::Hlg
        } else if transfer == "smpte2084" {
            if dynamic { Hdr::Hdr10Plus } else { Hdr::Hdr10 }
        } else {
            Hdr::Sdr
        };
        let sdr = hdr == Hdr::Sdr;
        let sd = sdr && height <= 576;
        let pal = sd && height > 480;
        let pixel = video["pix_fmt"].as_str().unwrap_or_default();
        let rgb = pixel.contains("rgb") || pixel.starts_with("gbr");
        let primaries = tag(video, "color_primaries").unwrap_or_else(|| {
            if !sdr {
                "bt2020"
            } else if pal {
                "bt470bg"
            } else if sd {
                "smpte170m"
            } else {
                "bt709"
            }
            .into()
        });
        let matrix = tag(video, "color_space").unwrap_or_else(|| {
            if rgb {
                "gbr"
            } else if !sdr {
                "bt2020nc"
            } else if pal {
                "bt470bg"
            } else if sd {
                "smpte170m"
            } else {
                "bt709"
            }
            .into()
        });
        let range = tag(video, "color_range").unwrap_or_else(|| {
            if rgb || pixel.starts_with("yuvj") {
                "pc"
            } else {
                "tv"
            }
            .into()
        });
        let depth = integer(&video["bits_per_raw_sample"])
            .filter(|n| *n != 0)
            .or_else(|| {
                [16, 14, 12, 10, 9].into_iter().find(|bits| {
                    pixel.contains(&format!("{bits}le")) || pixel.contains(&format!("{bits}be"))
                })
            })
            .unwrap_or(if pixel.starts_with("p010") { 10 } else { 8 }) as u32;
        Ok(Self {
            width,
            height,
            display_width,
            display_height,
            duration,
            start,
            codec: video["codec_name"].as_str().unwrap_or("unknown").into(),
            hdr,
            primaries,
            transfer,
            matrix,
            range,
            depth,
            dolby_profile,
            dolby_base,
            mastering: data
                .iter()
                .find(|d| d["side_data_type"] == "Mastering display metadata")
                .cloned(),
            max_cll: data.iter().find_map(|d| integer(&d["max_content"])),
            max_fall: data.iter().find_map(|d| integer(&d["max_average"])),
            index: integer(&video["index"]).unwrap_or(0),
        })
    }

    pub fn dimensions(&self, width: u32, height: u32) -> (usize, usize) {
        let scale =
            (f64::from(width) / self.display_width).min(f64::from(height) / self.display_height);
        let even = |n: f64| ((n * scale / 2.0).round() as usize).max(2) * 2;
        (even(self.display_width), even(self.display_height))
    }
}

async fn capture_output(mut cmd: Command) -> Result<Vec<u8>> {
    cmd.kill_on_drop(true).stdin(Stdio::null());
    let out = cmd
        .output()
        .await
        .context("Could not execute FFmpeg or FFprobe")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}
pub async fn probe(config: &Config, path: &Path) -> Result<Info> {
    let mut cmd = Command::new(&config.ffprobe);
    cmd.args([
        "-v",
        "error",
        "-show_streams",
        "-show_format",
        "-of",
        "json",
        "-i",
    ])
    .arg(path);
    let probe: Value = serde_json::from_slice(&capture_output(cmd).await?)?;
    let basic = Info::from_probe(&probe, &Value::Null)?;
    if basic.hdr == Hdr::Hdr10 || basic.hdr == Hdr::DolbyVision || basic.hdr == Hdr::Hlg {
        let mut cmd = Command::new(&config.ffprobe);
        cmd.args([
            "-v",
            "error",
            "-read_intervals",
            "%+#12",
            "-select_streams",
            &basic.index.to_string(),
            "-show_frames",
            "-show_entries",
            "frame=side_data_list:frame_side_data",
            "-of",
            "json",
            "-i",
        ])
        .arg(path);
        if let Ok(bytes) = capture_output(cmd).await
            && let Ok(frames) = serde_json::from_slice(&bytes)
        {
            return Info::from_probe(&probe, &frames);
        }
    }
    Ok(basic)
}

#[derive(Clone, Default, Serialize)]
pub struct Features {
    pub placebo: bool,
    pub zscale: bool,
    pub tonemap: bool,
    pub exposure: bool,
    pub qsv: bool,
    pub qsv_scale: bool,
    pub vaapi: bool,
    pub vulkan: bool,
}
impl Features {
    pub async fn detect(config: &Config) -> Result<Self> {
        let mut filters = Command::new(&config.ffmpeg);
        filters.args(["-hide_banner", "-filters"]);
        let filters = String::from_utf8_lossy(&capture_output(filters).await?).into_owned();
        let mut acceleration = Command::new(&config.ffmpeg);
        acceleration.args(["-hide_banner", "-hwaccels"]);
        let acceleration =
            String::from_utf8_lossy(&capture_output(acceleration).await?).into_owned();
        let filter = |name| {
            filters
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some(name))
        };
        let hw = |name| acceleration.lines().any(|l| l.trim() == name);
        let mut placebo = Command::new(&config.ffmpeg);
        placebo.args(["-hide_banner", "-h", "filter=libplacebo"]);
        let bt2390 = filter("libplacebo")
            && capture_output(placebo)
                .await
                .ok()
                .is_some_and(|out| String::from_utf8_lossy(&out).contains("bt.2390"));
        Ok(Self {
            placebo: bt2390,
            zscale: filter("zscale"),
            tonemap: filter("tonemap"),
            exposure: filter("exposure"),
            qsv: hw("qsv"),
            qsv_scale: filter("scale_qsv"),
            vaapi: hw("vaapi"),
            vulkan: hw("vulkan"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Pipeline {
    pub name: String,
    pub note: String,
    pub backend: &'static str,
    pub filter: String,
    pub float_output: bool,
}
impl Pipeline {
    pub fn frame_bytes(&self, width: usize, height: usize) -> usize {
        width * height * if self.float_output { 12 } else { 6 }
    }
}
pub fn pipelines(config: &Config, video: &Info, features: &Features) -> Result<Vec<Pipeline>> {
    let p = &config.processing;
    let (w, h) = video.dimensions(p.width, p.height);
    let hdr = video.hdr != Hdr::Sdr;
    let dv = video.hdr == Hdr::DolbyVision;
    // Both Intel hardware decode paths hung on sustained Profile 7 input.
    let hardware_decode = video.dolby_profile != Some(7);
    let compatible = matches!(
        (video.dolby_profile, video.dolby_base),
        (Some(7), _) | (Some(8), Some(1))
    ) && video.transfer == "smpte2084";
    if dv && !compatible {
        bail!(
            "Dolby Vision profile {:?} has no verified HDR10-compatible base layer",
            video.dolby_profile
        );
    }
    let format = "format=gbrpf32le";
    let levels = if video.range == "pc" || video.range == "jpeg" {
        "full"
    } else {
        "limited"
    };
    let input = format!(
        "pin={}:tin={}:min={}:rin={levels}",
        video.primaries, video.transfer, video.matrix
    );
    let size = format!("w={w}:h={h}");
    let fps = format!("fps=fps={}:start_time=0:round=near", p.fps);
    let mut choices = vec![];
    let mut preferred = Vec::new();
    ensure!(features.zscale, "FFmpeg must provide the zscale filter");
    if !hdr {
        choices.push((
            "SDR",
            "",
            format!("zscale={input}:{size}:p=bt709:t=linear:m=gbr:r=full,{format},setsar=1"),
            false,
        ));
    } else {
        if matches!(p.tone, Tone::Auto | Tone::Bt2390) && features.placebo {
            let note = if video.hdr == Hdr::Hdr10Plus {
                "Dynamic HDR10+ metadata follows the installed libplacebo pipeline"
            } else if dv {
                "HDR10-compatible base layer"
            } else {
                ""
            };
            let tone = format!(
                "libplacebo={size}:colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv:tonemapping=bt.2390:gamut_mode=perceptual:apply_dolbyvision=0:format=yuv444p16le"
            );
            let linear = format!("zscale=p=bt709:t=linear:m=gbr:r=full,{format},setsar=1");
            if hardware_decode
                && vaapi_available(config, features)
                && features.vulkan
            {
                preferred.push(Pipeline {
                    name: "BT.2390".into(),
                    note: note.into(),
                    backend: "vaapi+vulkan",
                    filter: format!(
                        "{tone},hwdownload,format=yuv444p16le,{fps},{linear},format=rgb48le"
                    ),
                    float_output: false,
                });
            }
            if hardware_decode
                && video.depth == 10
                && matches!(config.acceleration, Acceleration::Auto | Acceleration::Qsv)
                && features.qsv
                && features.qsv_scale
            {
                preferred.push(Pipeline {
                    name: "BT.2390".into(),
                    note: note.into(),
                    backend: "qsv+scale",
                    filter: format!("scale_qsv={size}:format=p010le,hwdownload,format=p010le,{fps},{tone},{linear},format=rgb48le"),
                    float_output: false,
                });
            }
            let filter = if hardware_decode {
                format!("{tone},{linear}")
            } else {
                format!("zscale={input}:{size},format=yuv420p10le,{tone},{linear}")
            };
            choices.push(("BT.2390", note, filter, false));
        }
        if !matches!(p.tone, Tone::Bt2390)
            && features.tonemap
            && (p.exposure == 0.0 || features.exposure)
        {
            let algorithm = match p.tone {
                Tone::Hable => "hable",
                Tone::Reinhard => "reinhard",
                _ => "mobius",
            };
            let note = if video.hdr == Hdr::Hdr10Plus {
                "HDR10 base presentation. Dynamic metadata was not applied."
            } else if dv {
                "HDR10-compatible base layer"
            } else {
                ""
            };
            let adjust = if p.exposure == 0.0 {
                String::new()
            } else {
                format!("exposure=exposure={},", p.exposure)
            };
            choices.push((algorithm,note,format!("zscale={input}:{size}:t=linear:npl={},{format},{adjust}tonemap=tonemap={algorithm}:desat={},zscale=p=bt709:t=linear:m=gbr:r=full,{format},setsar=1",p.target_nits,p.desaturation),true));
        }
        ensure!(
            !choices.is_empty(),
            "No available HDR tone mapping backend for {:?}",
            p.tone
        );
    }
    let mut backends = vec![];
    if hardware_decode && matches!(config.acceleration, Acceleration::Auto | Acceleration::Qsv) && features.qsv {
        backends.push("qsv")
    }
    if hardware_decode && vaapi_available(config, features) {
        backends.push("vaapi")
    }
    backends.push("software");
    preferred.extend(
        choices
            .into_iter()
            .flat_map(|(name, note, filter, float_output)| {
                let fps = &fps;
                backends.iter().map(move |backend| {
                    let download = if *backend == "software" {
                        String::new()
                    } else {
                        format!(
                            "hwdownload,format={},",
                            if video.depth > 8 { "p010le" } else { "nv12" }
                        )
                    };
                    Pipeline {
                        name: name.into(),
                        note: note.into(),
                        backend,
                        filter: if float_output {
                            format!("{download}{fps},{filter}")
                        } else {
                            format!("{download}{fps},{filter},format=rgb48le")
                        },
                        float_output,
                    }
                })
            }),
    );
    Ok(preferred)
}

fn vaapi_available(config: &Config, features: &Features) -> bool {
    matches!(
        config.acceleration,
        Acceleration::Auto | Acceleration::Vaapi
    ) && features.vaapi
        && cfg!(target_os = "linux")
        && Path::new("/dev/dri/renderD128").exists()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DecodePurpose {
    Analysis,
    Background,
    Original,
}

pub fn decode(
    config: &Config,
    path: &Path,
    video: &Info,
    pipeline: &Pipeline,
    seek: Option<f64>,
    limit: Option<f64>,
    purpose: DecodePurpose,
) -> Result<Child> {
    let original = purpose == DecodePurpose::Original;
    let mut cmd = if purpose == DecodePurpose::Background
        && cfg!(target_os = "linux")
        && Path::new("/usr/bin/nice").is_file()
    {
        let mut cmd = Command::new("/usr/bin/nice");
        cmd.args(["-n", "10", "--"]).arg(&config.ffmpeg);
        cmd
    } else {
        Command::new(&config.ffmpeg)
    };
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-filter_threads",
        &config.threads.to_string(),
        "-threads",
        &config.threads.to_string(),
    ]);
    if pipeline.backend != "software" && !original {
        let backend = match pipeline.backend {
            "vaapi+vulkan" => {
                cmd.args(["-init_hw_device", "vulkan=vk", "-filter_hw_device", "vk"]);
                "vaapi"
            }
            "qsv+scale" => "qsv",
            backend => backend,
        };
        cmd.args(["-hwaccel", backend, "-hwaccel_output_format", backend]);
        if backend == "vaapi" {
            cmd.args(["-hwaccel_device", "/dev/dri/renderD128"]);
        }
    }
    if let Some(seek) = seek {
        cmd.args(["-ss", &format!("{seek:.6}")]);
    }
    cmd.arg("-i")
        .arg(path)
        .args(["-map", &format!("0:{}", video.index), "-an", "-sn", "-dn"]);
    if let Some(limit) = limit {
        cmd.args(["-t", &format!("{limit:.6}")]);
    }
    let (w, h) = video.dimensions(config.processing.width, config.processing.height);
    let original_filter = format!("scale={w}:{h},setsar=1,format=rgb24");
    cmd.args([
        "-vf",
        if original {
            &original_filter
        } else {
            &pipeline.filter
        },
        "-fps_mode",
        "passthrough",
        "-threads",
        "1",
    ]);
    if original {
        cmd.args(["-frames:v", "1"]);
    }
    cmd.args([
        "-c:v",
        "rawvideo",
        "-pix_fmt",
        if original {
            "rgb24"
        } else if pipeline.float_output {
            "gbrpf32le"
        } else {
            "rgb48le"
        },
        "-f",
        "rawvideo",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .context("Could not start FFmpeg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profile_seven_uses_software_and_scales_before_bt2390() -> Result<()> {
        let container = json!({"streams":[{
            "codec_type":"video", "width":3840, "height":2160,
            "color_transfer":"smpte2084", "color_primaries":"bt2020",
            "color_space":"bt2020nc", "pix_fmt":"yuv420p10le",
            "side_data_list":[{"dv_profile":7}]
        }], "format":{"duration":"60"}});
        let video = Info::from_probe(&container, &json!({}))?;
        let features = Features {
            zscale: true,
            placebo: true,
            qsv: true,
            qsv_scale: true,
            ..Default::default()
        };
        let choices = pipelines(&Config::default(), &video, &features)?;
        assert_eq!(video.dolby_profile, Some(7));
        assert!(choices.iter().all(|pipeline| pipeline.backend == "software"));
        assert!(choices[0].filter.contains("format=yuv420p10le,libplacebo="));
        assert!(choices[0].filter.contains("apply_dolbyvision=0"));
        Ok(())
    }

    #[test]
    fn normalizes_matroska_start_and_identifies_hdr_metadata() -> Result<()> {
        let stream = json!({ "codec_type":"video", "width":3840, "height":2160,
            "color_transfer":"smpte2084", "color_space":"bt2020nc", "color_range":"tv",
            "pix_fmt":"p010le", "side_data_list":[{"rotation":90}] });
        let container = json!({"streams":[stream],
            "format":{"format_name":"matroska,webm","start_time":"2.000000","duration":"4.500000"}});
        let frames = json!({"frames":[{"side_data_list":[
            {"side_data_type":"HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"},
            {"side_data_type":"Mastering display metadata","max_luminance":"10000000/10000"},
            {"side_data_type":"Content light level metadata","max_content":760,"max_average":220}]}]});
        let info = Info::from_probe(&container, &frames)?;
        assert_eq!(info.hdr, Hdr::Hdr10Plus);
        assert_eq!(info.depth, 10);
        assert_eq!(info.start, 2.0);
        assert_eq!(info.duration, 2.5);
        assert_eq!(info.dimensions(320, 180), (102, 180));
        assert!(info.mastering.is_some());
        assert_eq!((info.max_cll, info.max_fall), (Some(760), Some(220)));
        Ok(())
    }
}
