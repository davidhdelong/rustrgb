//! Sparse regional measurements and regularized linear color fits.
use serde::Deserialize;

use crate::{
    calibration::{Mesh, Point},
    color::{IDENTITY, Region, Regional},
    synthetic::Rgb,
};

pub const GRID: [usize; 2] = [7, 5];
const MAX_PATCHES: usize = 24;

#[derive(Clone)]
pub struct Sampler {
    size: [u32; 2],
    offsets: Vec<Vec<usize>>,
}

impl Sampler {
    pub fn new(mesh: &Mesh, grid: [usize; 2]) -> Result<Self, &'static str> {
        if !grid.into_iter().all(|size| (2..=17).contains(&size)) {
            return Err("regional grid must have 2 to 17 points per side");
        }
        let [columns, rows] = grid;
        let size = mesh.image_size();
        let mut offsets = Vec::with_capacity(columns * rows);
        for row in 0..rows {
            for column in 0..columns {
                let mut zone = Vec::with_capacity(9);
                let x = column as f32 / (columns - 1) as f32;
                let y = row as f32 / (rows - 1) as f32;
                for dy in [-0.02, 0.0, 0.02] {
                    for dx in [-0.02, 0.0, 0.02] {
                        if let Some(point) = mesh.map(Point {
                            x: (x + dx).clamp(0.0, 1.0),
                            y: (y + dy).clamp(0.0, 1.0),
                        }) {
                            let index = point.y.round() as usize * size[0] as usize
                                + point.x.round() as usize;
                            if !zone.contains(&index) {
                                zone.push(index);
                            }
                        }
                    }
                }
                offsets.push(zone);
            }
        }
        Ok(Self { size, offsets })
    }

    pub fn measure(&self, size: [u32; 2], frame: &[Rgb]) -> Result<Vec<Option<Rgb>>, &'static str> {
        if size != self.size || frame.len() != size[0] as usize * size[1] as usize {
            return Err("measurement frame does not match calibration");
        }
        Ok(self
            .offsets
            .iter()
            .map(|offsets| {
                if offsets.len() < 3 {
                    return None;
                }
                Some(std::array::from_fn(|channel| {
                    let mut values = [0.0; 9];
                    for (&index, value) in offsets.iter().zip(&mut values) {
                        *value = frame[index][channel];
                    }
                    let used = &mut values[..offsets.len()];
                    used.sort_unstable_by(f32::total_cmp);
                    used[used.len() / 2]
                }))
            })
            .collect())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub expected: Rgb,
    pub samples: Vec<Option<Rgb>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurements {
    pub grid: [usize; 2],
    pub black: Vec<Option<Rgb>>,
    pub patches: Vec<Patch>,
}

impl Measurements {
    pub fn fit(&self) -> Result<Regional, &'static str> {
        let [columns, rows] = self.grid;
        if !self.grid.into_iter().all(|n| (2..=17).contains(&n))
            || self.black.len() != columns * rows
            || !(4..=MAX_PATCHES).contains(&self.patches.len())
            || self
                .patches
                .iter()
                .any(|p| p.samples.len() != self.black.len() || !valid(p.expected))
            || self.black.iter().flatten().any(|&rgb| !valid(rgb))
            || self
                .patches
                .iter()
                .flat_map(|patch| patch.samples.iter().flatten())
                .any(|&rgb| !valid(rgb))
        {
            return Err("invalid regional measurements");
        }
        let regions = self
            .black
            .iter()
            .enumerate()
            .map(|(i, &black)| {
                let black = black?;
                let pairs: Vec<_> = self
                    .patches
                    .iter()
                    .filter_map(|patch| {
                        let observed = patch.samples[i]?;
                        if observed.into_iter().any(|v| v >= 0.99) {
                            return None;
                        }
                        let corrected =
                            std::array::from_fn(|ch| (observed[ch] - black[ch]).max(0.));
                        Some((corrected, patch.expected))
                    })
                    .collect();
                fit_region(black, &pairs)
            })
            .collect();
        Ok(Regional {
            size: self.grid,
            regions,
        })
    }
}

fn valid(rgb: Rgb) -> bool {
    rgb.into_iter().all(|v| (0.0..=1.0).contains(&v))
}

fn fit_region(black: Rgb, pairs: &[(Rgb, Rgb)]) -> Option<Region> {
    if pairs.len() < 4 || black.into_iter().any(|v| v > 0.2) {
        return None;
    }
    let mut normal = [[0f32; 3]; 3];
    let mut rhs = [[0f32; 3]; 3];
    for &(observed, expected) in pairs {
        for i in 0..3 {
            for j in 0..3 {
                normal[i][j] += observed[i] * observed[j];
                rhs[i][j] += observed[i] * expected[j];
            }
        }
    }
    // An identity prior keeps noisy color channels from causing high-gain fits.
    // Check conditioning before applying that prior so it cannot hide lost channels.
    let power = (normal[0][0] * normal[1][1] * normal[2][2]).max(1e-9);
    let determinant = normal[0][0] * (normal[1][1] * normal[2][2] - normal[1][2] * normal[2][1])
        - normal[0][1] * (normal[1][0] * normal[2][2] - normal[1][2] * normal[2][0])
        + normal[0][2] * (normal[1][0] * normal[2][1] - normal[1][1] * normal[2][0]);
    if determinant / power < 0.005 || (0..3).any(|i| normal[i][i] < 0.01) {
        return None;
    }
    let weight = 0.008;
    for i in 0..3 {
        normal[i][i] += weight;
        rhs[i][i] += weight;
    }
    let mut augmented = [[0.0; 6]; 3];
    for row in 0..3 {
        augmented[row][..3].copy_from_slice(&normal[row]);
        augmented[row][3..].copy_from_slice(&rhs[row]);
    }
    for column in 0..3 {
        let pivot = (column..3).max_by(|&a, &b| {
            augmented[a][column]
                .abs()
                .total_cmp(&augmented[b][column].abs())
        })?;
        augmented.swap(column, pivot);
        let divisor = augmented[column][column];
        if divisor.abs() < 1e-7 {
            return None;
        }
        for cell in &mut augmented[column] {
            *cell /= divisor;
        }
        let pivot = augmented[column];
        for (i, row) in augmented.iter_mut().enumerate() {
            if i == column {
                continue;
            }
            let scale = row[column];
            for (cell, factor) in row.iter_mut().zip(pivot) {
                *cell -= scale * factor;
            }
        }
    }
    let mut matrix = IDENTITY;
    for i in 0..3 {
        for j in 0..3 {
            matrix[i][j] = augmented[j][3 + i].clamp(-1.5, 2.0);
        }
    }
    let error = pairs
        .iter()
        .map(|&(observed, expected)| {
            (0..3)
                .map(|i| {
                    let predicted = matrix[i]
                        .into_iter()
                        .zip(observed)
                        .map(|(a, b)| a * b)
                        .sum::<f32>();
                    (predicted - expected[i]).powi(2)
                })
                .sum::<f32>()
        })
        .sum::<f32>()
        / (3 * pairs.len()) as f32;
    if error > 0.025 {
        return None;
    }
    let confidence =
        (1.0 - error.sqrt() / 0.2).clamp(0.0, 1.0) * (determinant / power / 0.15).clamp(0.0, 1.0);
    Some(Region {
        matrix,
        black,
        gain: 1.,
        confidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_recovers_a_measured_cast_and_rejects_lost_channels() {
        let black = [0.015; 3];
        let expected = [
            [0.5, 0., 0.],
            [0., 0.5, 0.],
            [0., 0., 0.5],
            [0.5; 3],
            [0.2, 0.35, 0.45],
        ];
        let pairs = expected.map(|rgb| {
            (
                [0.65 * rgb[0] + 0.04 * rgb[1], 0.8 * rgb[1], 0.9 * rgb[2]],
                rgb,
            )
        });
        let fit = fit_region(black, &pairs).unwrap();
        assert!(fit.confidence > 0.9);
        assert!((fit.matrix[0][0] - 1.0 / 0.65).abs() < 0.06);
        assert!(fit.matrix[0][1] < -0.025);
        assert!(fit_region(black, &expected.map(|rgb| ([0.5 * rgb[0]; 3], rgb))).is_none());
    }
}
