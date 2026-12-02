use crate::{
    config::{Config, CropMode},
    media::{self, Features, Hdr, Info, Pipeline},
    picture::{self, Analyzer, Extractor, Rect},
    track,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
pub struct Preview {
    width: usize,
    height: usize,
    position: f64,
    original: Vec<u8>,
    processed: Vec<u8>,
    colors: Vec<u8>,
    zones: [usize; 4],
    crop: Rect,
    confidence: f32,
    aspect: f32,
    hdr: Hdr,
    tone: String,
    backend: String,
    note: String,
    sample_depth: f32,
}

pub async fn inspect(config: &Config, path: &Path, seconds: f64) -> Result<Preview> {
    ensure!(
        seconds.is_finite() && seconds >= 0.0,
        "Invalid preview position"
    );
    let video = media::probe(config, path).await?;
    let p = &config.processing;
    let (width, height) = video.dimensions(p.width, p.height);
    let position = seconds.min((video.duration - 1.0 / f64::from(p.fps)).max(0.0));
    let seek = (position - 1.05).max(0.0);
    let target = ((position - seek) * f64::from(p.fps)).round() as u64;
    let features = Features::detect(config).await?;
    let pipelines = media::pipelines(config, &video, &features)?;
    let mut last = String::new();
    for pipeline in pipelines {
        let mut analyzer = Analyzer::new(width, height, p);
        if p.black_bars == CropMode::Fixed && seek > 0.0 {
            let locked = fixed_crop(config, path, &video, &pipeline, width, height).await;
            match locked {
                Ok((crop, confidence)) => analyzer.lock_to(crop, confidence),
                Err(error) => {
                    last = format!("{error:#}");
                    continue;
                }
            }
        }
        let mut child = media::decode(
            config,
            path,
            &video,
            &pipeline,
            Some(seek),
            Some(position - seek + 1.15),
            media::DecodePurpose::Analysis,
        )?;
        let diagnostic = tokio::spawn(track::stderr(child.stderr.take().unwrap()));
        let mut output = child
            .stdout
            .take()
            .context("FFmpeg did not open its output")?;
        let mut buffer = vec![0; pipeline.frame_bytes(width, height)];
        let mut selected = None;
        let mut extractor = Extractor::new(width, p);
        let mut index = 0;
        while track::read_frame(&mut output, &mut buffer).await? {
            if let Some(frame) =
                analyzer.push(index, picture::unpack(&buffer, pipeline.float_output))
            {
                let colors = extractor.colors(&frame);
                if frame.index <= target {
                    selected = Some((frame, colors));
                }
            }
            index += 1;
        }
        for frame in analyzer.finish() {
            let colors = extractor.colors(&frame);
            if frame.index <= target {
                selected = Some((frame, colors));
            }
        }
        let okay = child.wait().await?.success();
        last = diagnostic.await?;
        if okay && let Some((frame, colors)) = selected {
            let original = media::decode(
                config,
                path,
                &video,
                &pipeline,
                Some(position),
                None,
                media::DecodePurpose::Original,
            )?
            .wait_with_output()
            .await?;
            ensure!(
                original.status.success() && original.stdout.len() == width * height * 3,
                "Could not decode the original preview frame"
            );
            return Ok(Preview {
                width,
                height,
                position,
                original: original.stdout,
                processed: picture::preview_rgb(&frame.pixels),
                colors,
                zones: p.zones,
                crop: frame.crop,
                confidence: frame.confidence,
                aspect: frame.crop.ratio(),
                hdr: video.hdr,
                tone: pipeline.name,
                backend: pipeline.backend.into(),
                note: pipeline.note,
                sample_depth: p.sample_depth,
            });
        }
    }
    bail!("FFmpeg could not render the preview: {last}")
}

async fn fixed_crop(
    config: &Config,
    path: &Path,
    video: &Info,
    pipeline: &Pipeline,
    width: usize,
    height: usize,
) -> Result<(Rect, f32)> {
    if track::status(config, path).await.state == "ready"
        && let Ok(track) = track::metadata(config, path).await
        && track.settings == config.processing
        && track.tone == pipeline.name
        && let Some(transition) = track.transitions.last()
    {
        return Ok((transition.crop, transition.confidence));
    }
    let mut child = media::decode(
        config,
        path,
        video,
        pipeline,
        None,
        Some(4.0),
        media::DecodePurpose::Analysis,
    )?;
    let diagnostic = tokio::spawn(track::stderr(child.stderr.take().unwrap()));
    let mut output = child
        .stdout
        .take()
        .context("FFmpeg did not open its output")?;
    let mut buffer = vec![0; pipeline.frame_bytes(width, height)];
    let mut analyzer = Analyzer::new(width, height, &config.processing);
    let mut frame = 0;
    while track::read_frame(&mut output, &mut buffer).await? {
        analyzer.push(frame, picture::unpack(&buffer, pipeline.float_output));
        frame += 1;
    }
    ensure!(
        child.wait().await?.success() && frame > 0,
        "{}",
        diagnostic.await?
    );
    let transition = analyzer
        .transitions
        .last()
        .context("No crop preview detected")?;
    Ok((transition.crop, transition.confidence))
}
