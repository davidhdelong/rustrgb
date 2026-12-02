use crate::{
    config::{Config, Processing},
    media::{self, Features, Info, Pipeline},
    picture::{self, Analyzer, Extractor, Transition},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    fs::{self, File},
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter},
};

const VERSION: u32 = 1;
const DECODER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct DecoderStalled;

impl std::fmt::Display for DecoderStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FFmpeg produced no complete frame or exit status for {} seconds", DECODER_TIMEOUT.as_secs())
    }
}

impl std::error::Error for DecoderStalled {}

async fn with_decoder_timeout<T>(duration: Duration, operation: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(duration, operation)
        .await
        .map_err(|_| DecoderStalled.into())
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn modified(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}
fn id(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes()))
}
fn index(config: &Config, path: &Path) -> PathBuf {
    config.track_dir.join(format!("{}.json", id(path)))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Metadata {
    pub version: u32,
    pub source: PathBuf,
    pub filename: String,
    pub source_bytes: u64,
    pub source_modified_ms: u64,
    pub fingerprint: String,
    pub duration: f64,
    pub fps: [u32; 2],
    pub frames: u64,
    pub zones: [usize; 4],
    pub encoding: String,
    pub generated_at: u64,
    pub resolution: [u32; 2],
    pub hdr: String,
    pub tone: String,
    pub note: String,
    pub backend: String,
    pub settings: Processing,
    pub transitions: Vec<Transition>,
    pub data: String,
}
impl Metadata {
    fn supported(&self) -> bool {
        self.version == VERSION
            && self.frames > 0
            && self.encoding == "rgb8_linear_pwm"
            && self.fps[0] > 0
            && self.fps[1] > 0
            && self.zones.iter().all(|v| (1..=120).contains(v))
            && self.transitions.iter().all(|t| {
                t.frame < self.frames && t.crop.right > t.crop.left && t.crop.bottom > t.crop.top
            })
            && self.transitions.windows(2).all(|t| t[0].frame < t[1].frame)
    }
    pub fn frame_bytes(&self) -> usize {
        self.zones.iter().sum::<usize>() * 3
    }
    pub fn track_duration(&self) -> f64 {
        self.frames as f64 * f64::from(self.fps[1]) / f64::from(self.fps[0])
    }
    fn data_path(&self, config: &Config) -> Result<PathBuf> {
        let path = Path::new(&self.data);
        ensure!(
            path.file_name() == Some(path.as_os_str())
                && path.extension().is_some_and(|s| s == "amb"),
            "Invalid track filename"
        );
        Ok(config.track_dir.join(path))
    }
}
#[derive(Default, Serialize)]
pub struct Status {
    pub state: &'static str,
    pub bytes: u64,
    pub generated_at: Option<u64>,
}
impl Status {
    fn missing() -> Self {
        Self {
            state: "not_processed",
            ..Default::default()
        }
    }
}
pub async fn metadata(config: &Config, path: &Path) -> Result<Metadata> {
    Ok(serde_json::from_slice(
        &fs::read(index(config, path))
            .await
            .context("No generated lighting track")?,
    )?)
}
#[derive(Serialize)]
pub struct LibraryTrack {
    pub id: String,
    pub filename: String,
    pub source: PathBuf,
    pub fps: [u32; 2],
    pub duration: f64,
    pub status: Status,
    pub selection: Option<crate::library::Selection>,
}

pub async fn indexed(config: &Config, key: &str) -> Result<Metadata> {
    ensure!(
        key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid track ID"
    );
    let path = config.track_dir.join(format!("{key}.json"));
    ensure!(
        fs::symlink_metadata(&path).await?.is_file(),
        "Invalid track index"
    );
    let track: Metadata = serde_json::from_slice(&fs::read(path).await?)?;
    ensure!(
        id(&track.source) == key,
        "Track index does not match the movie"
    );
    ensure!(
        track.data.starts_with(&format!("{key}-")),
        "Track data does not match the movie"
    );
    Ok(track)
}

pub async fn list(config: &Config) -> Result<Vec<LibraryTrack>> {
    let mut folder = match fs::read_dir(&config.track_dir).await {
        Ok(folder) => folder,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let mut roots = Vec::new();
    for (index, root) in config.movie_dirs.iter().enumerate() {
        if let Ok(root) = fs::canonicalize(root).await {
            roots.push((index, root));
        }
    }
    let mut tracks = Vec::new();
    while let Some(entry) = folder.next_entry().await? {
        let file = entry.file_name();
        let Some(key) = file.to_str().and_then(|file| file.strip_suffix(".json")) else {
            continue;
        };
        let Ok(track) = indexed(config, key).await else {
            continue;
        };
        let status = inspect_track(config, &track.source, &track).await;
        let selection = roots.iter().find_map(|(index, root)| {
            let path = track.source.strip_prefix(root).ok()?;
            Some(crate::library::Selection {
                root: *index,
                path: path.to_path_buf(),
            })
        });
        tracks.push(LibraryTrack {
            id: key.to_owned(),
            filename: track.filename,
            source: track.source,
            fps: track.fps,
            duration: track.duration,
            status,
            selection,
        });
    }
    tracks.sort_by(|a, b| {
        a.filename
            .to_lowercase()
            .cmp(&b.filename.to_lowercase())
            .then_with(|| a.source.cmp(&b.source))
    });
    Ok(tracks)
}

pub async fn status(config: &Config, path: &Path) -> Status {
    let Ok(track) = metadata(config, path).await else {
        return Status::missing();
    };
    inspect_track(config, path, &track).await
}

async fn inspect_track(config: &Config, path: &Path, track: &Metadata) -> Status {
    let expected = if track.supported() {
        track
            .frames
            .checked_mul(track.frame_bytes() as u64)
            .unwrap_or(0)
    } else {
        0
    };
    let file = if let Ok(path) = track.data_path(config) {
        fs::metadata(path).await.ok()
    } else {
        None
    };
    let bytes = file.as_ref().map_or(0, std::fs::Metadata::len);
    let state = if track.source != path || bytes == 0 || bytes != expected {
        "failed"
    } else if fs::metadata(path)
        .await
        .is_ok_and(|m| m.len() == track.source_bytes && modified(&m) == track.source_modified_ms)
    {
        "ready"
    } else {
        "outdated"
    };
    Status {
        state,
        bytes,
        generated_at: Some(track.generated_at),
    }
}
async fn fingerprint(path: &Path, bytes: u64) -> Result<String> {
    let mut source = File::open(path).await?;
    let mut hash = Sha256::new();
    hash.update(bytes.to_le_bytes());
    let mut buffer = vec![0; bytes.min(65536) as usize];
    source.read_exact(&mut buffer).await?;
    hash.update(&buffer);
    if bytes > 65536 {
        source.seek(SeekFrom::End(-65536)).await?;
        source.read_exact(&mut buffer).await?;
        hash.update(&buffer);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub struct Reader {
    pub meta: Metadata,
    file: BufReader<File>,
    index: u64,
}
impl Reader {
    pub async fn open(config: &Config, path: &Path) -> Result<Self> {
        let meta = metadata(config, path).await?;
        ensure!(meta.supported(), "Unsupported lighting track");
        let source = fs::metadata(path).await?;
        ensure!(
            meta.source == path
                && source.len() == meta.source_bytes
                && modified(&source) == meta.source_modified_ms
                && fingerprint(path, source.len()).await? == meta.fingerprint,
            "Lighting track is outdated"
        );
        let file = File::open(meta.data_path(config)?).await?;
        ensure!(
            file.metadata().await?.len()
                == meta
                    .frames
                    .checked_mul(meta.frame_bytes() as u64)
                    .context("Invalid frame count")?,
            "Lighting track has an incorrect length"
        );
        Ok(Self {
            file: BufReader::new(file),
            meta,
            index: 0,
        })
    }
    pub async fn frame_index(&mut self, index: u64, bytes: &mut Vec<u8>) -> Result<u64> {
        ensure!(
            index < self.meta.frames,
            "Frame is outside the lighting track"
        );
        let size = self.meta.frame_bytes();
        if self.index != index {
            self.file.seek(SeekFrom::Start(index * size as u64)).await?;
        }
        bytes.resize(size, 0);
        self.file.read_exact(bytes).await?;
        self.index = index + 1;
        Ok(index)
    }
}
#[derive(Clone, Serialize)]
pub struct Progress {
    pub stage: String,
    pub percent: f32,
    pub speed: f32,
    pub elapsed_seconds: f32,
    pub remaining_seconds: Option<f32>,
    pub backend: String,
}
pub struct Temporary(pub PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub async fn replace_file(temp: &Path, final_path: &Path) -> Result<()> {
    match fs::rename(temp, final_path).await {
        Ok(()) => Ok(()),
        Err(_err) if cfg!(windows) && final_path.exists() => {
            let backup = final_path.with_extension("previous");
            fs::rename(final_path, &backup).await?;
            if let Err(e) = fs::rename(temp, final_path).await {
                let _ = fs::rename(backup, final_path).await;
                return Err(e.into());
            }
            let _ = fs::remove_file(backup).await;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
pub async fn delete(config: &Config, path: &Path) -> Result<()> {
    let old = indexed(config, &id(path)).await?;
    let binary = old.data_path(config)?;
    match fs::remove_file(binary).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::remove_file(index(config, path)).await?;
    Ok(())
}
pub async fn read_frame(input: &mut (impl AsyncRead + Unpin), buffer: &mut [u8]) -> Result<bool> {
    if input.read(&mut buffer[..1]).await? == 0 {
        return Ok(false);
    }
    input
        .read_exact(&mut buffer[1..])
        .await
        .context("FFmpeg emitted a partial frame")?;
    Ok(true)
}
pub async fn stderr(mut source: impl AsyncRead + Unpin) -> String {
    let mut tail = Vec::new();
    let mut buffer = [0; 4096];
    while let Ok(n) = source.read(&mut buffer).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&buffer[..n]);
        if tail.len() > 8192 {
            tail.drain(..tail.len() - 8192);
        }
    }
    String::from_utf8_lossy(&tail).trim().to_string()
}

pub struct Prepared {
    info: Metadata,
    previous_data: Option<PathBuf>,
    data_temp: Temporary,
    data_path: PathBuf,
    index_temp: Temporary,
    index_path: PathBuf,
}
impl Prepared {
    pub async fn publish(self) -> Result<Metadata> {
        fs::rename(&self.data_temp.0, &self.data_path).await?;
        if let Err(error) = replace_file(&self.index_temp.0, &self.index_path).await {
            let _ = fs::remove_file(&self.data_path).await;
            return Err(error);
        }
        if let Some(path) = self.previous_data {
            let _ = fs::remove_file(path).await;
        }
        Ok(self.info)
    }
}
pub async fn prepare(config: &Config, path: &Path, report: impl Fn(Progress)) -> Result<Prepared> {
    let started = std::time::Instant::now();
    report(Progress {
        stage: "Inspecting movie".into(),
        percent: 0.0,
        speed: 0.0,
        elapsed_seconds: 0.0,
        remaining_seconds: None,
        backend: String::new(),
    });
    let video = media::probe(config, path).await?;
    let features = Features::detect(config).await?;
    let source = fs::metadata(path).await?;
    let fingerprint = fingerprint(path, source.len()).await?;
    fs::create_dir_all(&config.track_dir).await?;
    let generation = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let name = format!("{}-{generation}.amb", id(path));
    let data = config.track_dir.join(&name);
    let config_path = index(config, path);
    let temporary = Temporary(data.with_extension("amb.tmp"));
    let mut errors = vec![];
    let mut hardware_stalled = false;
    for pipeline in media::pipelines(config, &video, &features)? {
        if hardware_stalled && pipeline.backend != "software" {
            continue;
        }
        report(Progress {
            stage: if errors.is_empty() {
                "Starting decoder"
            } else {
                "Trying fallback decoder"
            }
            .into(),
            percent: 0.0,
            speed: 0.0,
            elapsed_seconds: started.elapsed().as_secs_f32(),
            remaining_seconds: None,
            backend: pipeline.backend.into(),
        });
        match encode(
            config,
            path,
            &video,
            &pipeline,
            &temporary.0,
            &report,
            started,
        )
        .await
        {
            Ok((frames, transitions)) => {
                let expected = frames * config.processing.zones.iter().sum::<usize>() as u64 * 3;
                ensure!(
                    source.len() == fs::metadata(path).await?.len()
                        && modified(&source) == modified(&fs::metadata(path).await?),
                    "Movie changed while processing"
                );
                ensure!(
                    fs::metadata(&temporary.0).await?.len() == expected,
                    "Generated data has an incorrect length"
                );
                let old = metadata(config, path).await.ok();
                let info = Metadata {
                    version: VERSION,
                    source: path.into(),
                    filename: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    source_bytes: source.len(),
                    source_modified_ms: modified(&source),
                    fingerprint,
                    duration: video.duration,
                    fps: [config.processing.fps, 1],
                    frames,
                    zones: config.processing.zones,
                    encoding: "rgb8_linear_pwm".into(),
                    generated_at: now(),
                    resolution: [video.width, video.height],
                    hdr: format!("{:?}", video.hdr),
                    tone: pipeline.name,
                    note: pipeline.note,
                    backend: pipeline.backend.into(),
                    settings: config.processing.clone(),
                    transitions,
                    data: name,
                };
                let metadata_tmp =
                    Temporary(config_path.with_extension(format!("{generation}.json.tmp")));
                fs::write(&metadata_tmp.0, serde_json::to_vec_pretty(&info)?).await?;
                return Ok(Prepared {
                    info,
                    previous_data: old.and_then(|old| old.data_path(config).ok()),
                    data_temp: temporary,
                    data_path: data,
                    index_temp: metadata_tmp,
                    index_path: config_path,
                });
            }
            Err(error) => {
                let stalled = error.is::<DecoderStalled>();
                hardware_stalled |= stalled;
                let diagnostic = format!("{} / {}: {error:#}", pipeline.backend, pipeline.name);
                eprintln!(
                    "Track generation fallback for {}: {diagnostic}",
                    path.display()
                );
                errors.push(diagnostic);
                if stalled && pipeline.backend == "software" {
                    break;
                }
            }
        }
    }
    bail!(
        "FFmpeg could not generate a lighting track:
{}",
        errors.join(
            "
"
        )
    )
}

async fn encode(
    config: &Config,
    path: &Path,
    video: &Info,
    pipeline: &Pipeline,
    out: &Path,
    report: &impl Fn(Progress),
    started: std::time::Instant,
) -> Result<(u64, Vec<Transition>)> {
    let attempt_started = std::time::Instant::now();
    let p = &config.processing;
    let (w, h) = video.dimensions(p.width, p.height);
    let mut child = media::decode(
        config,
        path,
        video,
        pipeline,
        None,
        None,
        media::DecodePurpose::Background,
    )?;
    let mut diagnostics = tokio::spawn(stderr(child.stderr.take().unwrap()));
    let mut input = BufReader::with_capacity(65536, child.stdout.take().unwrap());
    let mut writer = BufWriter::new(File::create(out).await?);
    let mut analyzer = Analyzer::new(w, h, p);
    let mut extract = Extractor::new(w, p);
    let mut buffer = vec![0; pipeline.frame_bytes(w, h)];
    let mut frames = 0;
    let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let read_result = loop {
        match with_decoder_timeout(DECODER_TIMEOUT, read_frame(&mut input, &mut buffer)).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => break Ok(()),
            Ok(Err(error)) | Err(error) => break Err(error),
        }
        if let Some(frame) = analyzer.push(frames, picture::unpack(&buffer, pipeline.float_output))
        {
            writer.write_all(&extract.colors(&frame)).await?;
        }
        frames += 1;
        if last.elapsed().as_millis() >= 250 {
            last = std::time::Instant::now();
            let elapsed = started.elapsed().as_secs_f32();
            let seconds = frames as f32 / p.fps as f32;
            let speed = seconds / attempt_started.elapsed().as_secs_f32().max(0.01);
            report(Progress {
                stage: "Analyzing picture and writing zones".into(),
                percent: (seconds / video.duration as f32 * 100.0).min(99.9),
                speed,
                elapsed_seconds: elapsed,
                remaining_seconds: Some((video.duration as f32 - seconds).max(0.0) / speed),
                backend: pipeline.backend.into(),
            });
        }
    };
    drop(input);
    if let Err(error) = &read_result
        && error.is::<DecoderStalled>()
    {
        diagnostics.abort();
        child.start_kill().ok();
        return Err(DecoderStalled.into());
    }
    let completion = with_decoder_timeout(DECODER_TIMEOUT, async {
        let status = child.wait().await?;
        let errors = (&mut diagnostics).await?;
        Ok::<_, anyhow::Error>((status, errors))
    }).await;
    let (status, errors) = match completion {
        Ok(result) => result?,
        Err(error) => {
            diagnostics.abort();
            child.start_kill().ok();
            return Err(error);
        }
    };
    if let Err(error) = read_result {
        return if errors.is_empty() {
            Err(error)
        } else {
            Err(error.context(errors))
        };
    }
    ensure!(
        status.success() && frames > 0,
        "{}",
        if errors.is_empty() {
            "FFmpeg produced no video"
        } else {
            &errors
        }
    );
    for frame in analyzer.finish() {
        writer.write_all(&extract.colors(&frame)).await?;
    }
    writer.flush().await?;
    Ok((frames, analyzer.transitions))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn times_out_when_a_decoder_leaves_a_partial_frame() -> Result<()> {
        let (mut writer, mut reader) = tokio::io::duplex(8);
        writer.write_all(&[1]).await?;
        let result = with_decoder_timeout(
            Duration::from_millis(25),
            read_frame(&mut reader, &mut [0; 2]),
        )
        .await;
        assert!(result.unwrap_err().is::<DecoderStalled>());
        Ok(())
    }

    #[tokio::test]
    async fn generates_and_seeks_real_ffmpeg_tracks() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rustrgb-track-test-{}", std::process::id()));
        fs::create_dir_all(&dir).await?;
        let config = Config {
            track_dir: dir.clone(),
            movie_dirs: vec![dir.clone()],
            acceleration: crate::config::Acceleration::Software,
            ..Default::default()
        };
        let source = dir.join("bars.mkv");
        let status = tokio::process::Command::new(&config.ffmpeg)
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=red:size=320x132:rate=24:duration=2",
                "-vf",
                "pad=320:180:0:24,format=yuv420p",
                "-c:v",
                "ffv1",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
            ])
            .arg(&source)
            .status()
            .await?;
        assert!(status.success());
        let source = source.canonicalize()?;
        let generated = async { prepare(&config, &source, |_| {}).await?.publish().await }.await;
        let result = async {
            let meta = generated?;
            assert_eq!(meta.frames, 48);
            assert_eq!(meta.frame_bytes(), 180);
            assert!(meta.transitions[0].crop.top.abs_diff(24) <= 2);
            let mut reader = Reader::open(&config, &source).await?;
            let mut data = vec![];
            assert_eq!(reader.frame_index(30, &mut data).await?, 30);
            assert_eq!(reader.frame_index(0, &mut data).await?, 0);
            assert!(
                data.as_chunks::<3>()
                    .0
                    .iter()
                    .all(|p| p[0] > 180 && p[1] < 15 && p[2] < 15)
            );
            let mut live = crate::live::Live::new(config.clone(), source.clone());
            let sample = tokio::time::timeout(std::time::Duration::from_secs(8), async {
                loop {
                    if let Some(frame) = live.sample(30)?
                        && frame.index == 30
                    {
                        return Ok::<_, anyhow::Error>(frame);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await??;
            assert_eq!(sample.colors.len(), 180);
            assert!(sample.colors[0] > 180);
            drop(live);
            drop(reader);
            let shortened = fs::OpenOptions::new()
                .write(true)
                .open(meta.data_path(&config)?)
                .await?;
            shortened.set_len(180).await?;
            assert!(Reader::open(&config, &source).await.is_err());
            assert_eq!(crate::track::status(&config, &source).await.state, "failed");
            drop(shortened);
            let library = list(&config).await?;
            assert_eq!(library.len(), 1);
            assert_eq!(library[0].status.state, "failed");
            assert_eq!(
                library[0].selection.as_ref().unwrap().path,
                Path::new("bars.mkv")
            );
            assert!(indexed(&config, "../bars").await.is_err());
            delete(&config, &source).await?;
            assert!(list(&config).await?.is_empty());
            assert!(source.is_file());
            Ok(())
        }
        .await;
        let _ = fs::remove_dir_all(dir).await;
        result
    }
}
