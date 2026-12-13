//! Linear-light correction and controller PWM encoding.
use crate::{calibration::Point, synthetic::Rgb};
use serde::Deserialize;

pub const IDENTITY: [Rgb; 3] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputTransfer {
    #[default]
    Linear,
    Srgb,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Color {
    pub black: Rgb,
    pub response_gamma: Rgb,
    pub white_balance: Rgb,
    pub matrix: [Rgb; 3],
    pub brightness: f32,
    pub saturation: f32,
    pub contrast: f32,
    pub highlight_knee: f32,
    pub highlight_compression: f32,
    pub near_black: f32,
    pub pwm_limit: f32,
    pub output_transfer: OutputTransfer,
    pub regional: Option<Regional>,
}

impl Default for Color {
    fn default() -> Self {
        Self {
            black: [0.; 3],
            response_gamma: [1.; 3],
            white_balance: [1.; 3],
            matrix: IDENTITY,
            brightness: 1.,
            saturation: 1.,
            contrast: 1.,
            highlight_knee: 0.75,
            highlight_compression: 0.,
            near_black: 0.,
            pwm_limit: 1.,
            output_transfer: OutputTransfer::Linear,
            regional: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Region {
    #[serde(default)]
    pub black: Rgb,
    pub matrix: [Rgb; 3],
    pub gain: f32,
    pub confidence: f32,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Regional {
    pub size: [usize; 2],
    pub regions: Vec<Option<Region>>,
}

#[derive(Clone, Copy)]
pub struct Correction {
    black: Rgb,
    matrix: [Rgb; 3],
    gain: f32,
}

impl Default for Correction {
    fn default() -> Self {
        Self {
            black: [0.; 3],
            matrix: IDENTITY,
            gain: 1.,
        }
    }
}

impl Color {
    pub fn validate(&self) -> Result<(), &'static str> {
        let ok = |v, lo, hi| (lo..=hi).contains(&v);
        if !self.black.into_iter().all(|v| ok(v, 0., 0.9))
            || !self.response_gamma.into_iter().all(|v| ok(v, 0.25, 4.))
            || !self.white_balance.into_iter().all(|v| ok(v, 0.25, 4.))
            || !self.matrix.iter().flatten().all(|&v| ok(v, -4., 4.))
            || !ok(self.brightness, 0., 4.)
            || !ok(self.saturation, 0., 3.)
            || !ok(self.contrast, 0.1, 4.)
            || !ok(self.highlight_knee, 0., 1.)
            || !ok(self.highlight_compression, 0., 16.)
            || !ok(self.near_black, 0., 0.25)
            || !ok(self.pwm_limit, 0., 1.)
        {
            return Err("invalid color settings");
        }
        if let Some(regional) = &self.regional {
            let [columns, rows] = regional.size;
            if !(2..=33).contains(&columns)
                || !(2..=33).contains(&rows)
                || regional.regions.len() != columns * rows
                || regional.regions.iter().flatten().any(|r| {
                    !ok(r.gain, 0.5, 2.)
                        || !ok(r.confidence, 0., 1.)
                        || !r.black.into_iter().all(|value| ok(value, 0., 0.2))
                        || !r.matrix.iter().flatten().all(|&v| ok(v, -2., 2.))
                })
            {
                return Err("invalid regional color calibration");
            }
        }
        Ok(())
    }

    pub fn correction_at(&self, position: Point) -> Correction {
        let Some(regional) = &self.regional else {
            return Correction::default();
        };
        let [columns, rows] = regional.size;
        let x = position.x.clamp(0., 1.) * (columns - 1) as f32;
        let y = position.y.clamp(0., 1.) * (rows - 1) as f32;
        let column = (x as usize).min(columns - 2);
        let row = (y as usize).min(rows - 2);
        let (u, v) = (x - column as f32, y - row as f32);
        let i = row * columns + column;
        let mut result = Correction::default();
        for (i, w) in [
            (i, (1. - u) * (1. - v)),
            (i + 1, u * (1. - v)),
            (i + columns, (1. - u) * v),
            (i + columns + 1, u * v),
        ] {
            if let Some(region) = regional.regions[i] {
                let weight = w * region.confidence;
                result.gain += weight * (region.gain - 1.);
                for (dst, value) in result.black.iter_mut().zip(region.black) {
                    *dst += weight * value;
                }
                for (row, (actual, default)) in result
                    .matrix
                    .iter_mut()
                    .zip(region.matrix.into_iter().zip(IDENTITY))
                {
                    for (entry, (matrix, identity)) in
                        row.iter_mut().zip(actual.into_iter().zip(default))
                    {
                        *entry += weight * (matrix - identity);
                    }
                }
            }
        }
        result
    }

    pub fn apply(&self, color: Rgb, correction: Correction) -> Rgb {
        let balanced = std::array::from_fn(|i| {
            let linear =
                ((color[i] - self.black[i] - correction.black[i]) / (1. - self.black[i])).max(0.);
            let gamma = self.response_gamma[i];
            (if gamma == 1. {
                linear
            } else {
                linear.powf(gamma)
            }) * self.white_balance[i]
        });
        let corrected = multiply(correction.matrix, multiply(self.matrix, balanced));
        let gray = luminance(corrected);
        let mut color = corrected.map(|v| {
            let saturated = gray + (v - gray) * self.saturation;
            let contrasted = if self.contrast == 1. {
                saturated
            } else {
                0.18 * (saturated.max(0.) / 0.18).powf(self.contrast)
            };
            (contrasted * correction.gain * self.brightness).max(0.)
        });
        let peak = color.into_iter().fold(0., f32::max);
        if peak <= self.near_black {
            return [0.; 3];
        }
        if peak > self.highlight_knee && self.highlight_compression > 0. {
            let excess = peak - self.highlight_knee;
            let limited = self.highlight_knee + excess / (1. + excess * self.highlight_compression);
            color = color.map(|v| v * limited / peak);
        }
        color.map(|v| v.clamp(0., 1.))
    }

    pub fn encode(&self, color: Rgb) -> [u8; 3] {
        color.map(|v| {
            let v = v.clamp(0., 1.);
            let encoded = match self.output_transfer {
                OutputTransfer::Linear => v,
                OutputTransfer::Srgb if v <= 0.0031308 => 12.92 * v,
                OutputTransfer::Srgb => 1.055 * v.powf(1. / 2.4) - 0.055,
            };
            (255. * self.pwm_limit * encoded).round() as u8
        })
    }
}

fn multiply(matrix: [Rgb; 3], [r, g, b]: Rgb) -> Rgb {
    matrix.map(|row| row[0] * r + row[1] * g + row[2] * b)
}

pub fn luminance([r, g, b]: Rgb) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_uses_linear_pwm_once() {
        let settings = Color::default();
        assert_eq!(
            settings.encode(settings.apply([0.25, 0.5, 0.75], Correction::default())),
            [64, 128, 191]
        );
    }

    #[test]
    fn low_confidence_region_blends_toward_identity() {
        let mut settings = Color {
            regional: Some(Regional {
                size: [2, 2],
                regions: vec![
                    Some(Region {
                        matrix: IDENTITY,
                        black: [0.; 3],
                        gain: 2.,
                        confidence: 0.5,
                    }),
                    None,
                    None,
                    None,
                ],
            }),
            ..Color::default()
        };
        settings.validate().unwrap();
        assert_eq!(
            settings.apply([0.25; 3], settings.correction_at(Point { x: 0., y: 0. })),
            [0.375; 3]
        );
        assert_eq!(
            settings.apply([0.25; 3], settings.correction_at(Point { x: 0.5, y: 0.5 })),
            [0.28125; 3]
        );
        settings.regional.as_mut().unwrap().regions[0]
            .as_mut()
            .unwrap()
            .gain = f32::NAN;
        assert!(settings.validate().is_err());
    }
}
