//! Shared post-decode color processing for the live worker and benchmarks.
use std::time::Instant;

use crate::{
    color::{Color, Correction},
    synthetic::Rgb,
    temporal::Filter,
};

/// Transform sampled linear RGB in place and update both display previews.
/// The before preview is never used as controller output.
pub fn render_colors(
    now: Instant,
    samples: &mut [Option<Rgb>],
    corrections: &[Correction],
    color: &Color,
    filter: &mut Filter,
    before: &mut Vec<Option<[u8; 3]>>,
    after: &mut Vec<Option<[u8; 3]>>,
) {
    debug_assert_eq!(samples.len(), corrections.len());
    before.clear();
    before.extend(
        samples
            .iter()
            .map(|sample| sample.map(|rgb| rgb.map(|v| (255.0 * v.clamp(0.0, 1.0)).round() as u8))),
    );
    for (sample, correction) in samples.iter_mut().zip(corrections) {
        *sample = sample.map(|rgb| color.apply(rgb, *correction));
    }
    after.clear();
    after.extend(
        filter
            .apply(now, samples)
            .iter()
            .map(|sample| sample.map(|rgb| color.encode(rgb))),
    );
}
