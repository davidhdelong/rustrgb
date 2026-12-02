use crate::{
    config::Config,
    media,
    picture::{self, Analyzer, Extractor},
    track,
};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use tokio::{sync::mpsc, task::JoinHandle};

pub struct Frame {
    pub index: u64,
    pub colors: Vec<u8>,
    pub aspect: f32,
}

pub struct Live {
    config: Config,
    path: PathBuf,
    worker: Option<JoinHandle<()>>,
    rx: Option<mpsc::Receiver<Result<Frame>>>,
    cursor: u64,
    pending: Option<Frame>,
}

impl Live {
    pub fn new(config: Config, path: PathBuf) -> Self {
        Self {
            config,
            path,
            worker: None,
            rx: None,
            cursor: 0,
            pending: None,
        }
    }

    pub fn reset(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        self.rx = None;
        self.pending = None;
    }

    pub fn sample(&mut self, index: u64) -> Result<Option<Frame>> {
        let fps = u64::from(self.config.processing.fps);
        if self.rx.is_none()
            || index < self.cursor.saturating_sub(fps)
            || index > self.cursor + fps * 4
        {
            self.reset();
            let (tx, rx) = mpsc::channel((3 * fps) as usize);
            self.rx = Some(rx);
            self.cursor = index;
            let config = self.config.clone();
            let path = self.path.clone();
            // Start before the requested frame to give crop and color history time to settle.
            let start = index.saturating_sub(fps / 2);
            self.worker = Some(tokio::spawn(async move {
                if let Err(error) = decode(&config, &path, start, &tx).await {
                    let _ = tx.send(Err(error)).await;
                }
            }));
        }
        let rx = self.rx.as_mut().unwrap();
        let mut frame = None;
        loop {
            let next = match self.pending.take() {
                Some(next) => next,
                None => match rx.try_recv() {
                    Ok(result) => result?,
                    Err(_) => break,
                },
            };
            if next.index > index {
                self.pending = Some(next);
                break;
            }
            self.cursor = self.cursor.max(next.index);
            frame = Some(next);
        }
        Ok(frame)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.reset();
    }
}

async fn decode(
    config: &Config,
    path: &Path,
    start: u64,
    tx: &mpsc::Sender<Result<Frame>>,
) -> Result<()> {
    let video = media::probe(config, path).await?;
    let features = media::Features::detect(config).await?;
    let settings = &config.processing;
    let (width, height) = video.dimensions(settings.width, settings.height);
    let mut last_error = String::new();
    for pipeline in media::pipelines(config, &video, &features)? {
        let mut child = media::decode(
            config,
            path,
            &video,
            &pipeline,
            Some(start as f64 / f64::from(settings.fps)),
            None,
            media::DecodePurpose::Analysis,
        )?;
        let diagnostic = tokio::spawn(track::stderr(child.stderr.take().unwrap()));
        let mut output = child
            .stdout
            .take()
            .context("FFmpeg did not open its output")?;
        let mut analyzer = Analyzer::new(width, height, settings);
        let mut extractor = Extractor::new(width, settings);
        let mut buffer = vec![0; pipeline.frame_bytes(width, height)];
        let mut index = start;
        let mut emitted = false;
        let result = loop {
            match track::read_frame(&mut output, &mut buffer).await {
                Ok(true) => {
                    if let Some(frame) =
                        analyzer.push(index, picture::unpack(&buffer, pipeline.float_output))
                    {
                        emitted = true;
                        tx.send(Ok(Frame {
                            index: frame.index,
                            aspect: frame.crop.ratio(),
                            colors: extractor.colors(&frame),
                        }))
                        .await?;
                    }
                    index += 1;
                }
                other => break other,
            }
        };
        drop(output);
        let status = child.wait().await?;
        last_error = diagnostic.await?;
        if status.success() && result.is_ok() && index > start {
            for frame in analyzer.finish() {
                tx.send(Ok(Frame {
                    index: frame.index,
                    aspect: frame.crop.ratio(),
                    colors: extractor.colors(&frame),
                }))
                .await?;
            }
            return Ok(());
        }
        if emitted {
            result?;
            bail!("Live FFmpeg decoding stopped: {last_error}");
        }
    }
    bail!("Live FFmpeg could not decode the movie: {last_error}")
}
