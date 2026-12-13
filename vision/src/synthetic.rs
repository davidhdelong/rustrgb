//! Deterministic optical simulation of a flat screen viewed through a fisheye.
use crate::calibration::{Mesh, Point};

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Geometry {
    pub screen_mm: [f32; 2],
    pub distance_mm: f32,
    pub above_mm: f32,
    pub horizontal_offset_mm: f32,
    pub horizontal_fov_deg: f32,
    pub tilt_deg: f32,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            screen_mm: [2170.0, 1220.0],
            distance_mm: 152.4,
            above_mm: 65.0,
            horizontal_offset_mm: 0.0,
            horizontal_fov_deg: 200.0,
            tilt_deg: 55.0,
        }
    }
}

impl Geometry {
    pub fn validate(self) -> Result<(), &'static str> {
        if self
            .screen_mm
            .into_iter()
            .all(|side| (10.0..=10_000.0).contains(&side))
            && (1.0..=20_000.0).contains(&self.distance_mm)
            && (-10_000.0..=10_000.0).contains(&self.above_mm)
            && (-10_000.0..=10_000.0).contains(&self.horizontal_offset_mm)
            && (30.0..=240.0).contains(&self.horizontal_fov_deg)
            && (-90.0..=90.0).contains(&self.tilt_deg)
        {
            Ok(())
        } else {
            Err("invalid synthetic camera geometry")
        }
    }

    pub fn identity(self) -> Option<String> {
        if self == Self::default() {
            return None;
        }
        let [width, height] = self.screen_mm;
        Some(format!(
            "simulation:equidistant:{width}:{height}:{}:{}:{}:{}:{}",
            self.distance_mm,
            self.above_mm,
            self.horizontal_offset_mm,
            self.horizontal_fov_deg,
            self.tilt_deg
        ))
    }
}

pub type Rgb = [f32; 3];

#[derive(Clone, Copy, Debug)]
pub enum Pattern {
    Bars,
    Checkerboard,
    Boundary,
    Ramp,
    GrayCode {
        vertical: bool,
        bit: u8,
        inverse: bool,
    },
    Solid(Rgb),
    Marker(Point),
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Effects {
    pub letterbox: f32,
    pub pillarbox: f32,
    pub vignetting: f32,
    pub regional_shift: f32,
    pub noise: f32,
    pub exposure: f32,
    pub flicker: f32,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            letterbox: 0.0,
            pillarbox: 0.0,
            vignetting: 0.0,
            regional_shift: 0.0,
            noise: 0.0,
            exposure: 1.0,
            flicker: 0.0,
        }
    }
}

impl Effects {
    pub fn validate(self) -> Result<(), &'static str> {
        let valid = (0.0..=0.4).contains(&self.letterbox)
            && (0.0..=0.4).contains(&self.pillarbox)
            && [
                self.vignetting,
                self.regional_shift,
                self.noise,
                self.flicker,
            ]
            .into_iter()
            .all(|value| (0.0..=1.0).contains(&value))
            && (0.0..=4.0).contains(&self.exposure);
        if valid {
            Ok(())
        } else {
            Err("invalid synthetic optical effects")
        }
    }
}

#[derive(Clone)]
pub struct Camera {
    geometry: Geometry,
    size: [u32; 2],
    focal: f32,
    sin: f32,
    cos: f32,
    screen_coordinates: Arc<Vec<Option<Point>>>,
    seed: u64,
}

impl Camera {
    pub fn new(
        size: [u32; 2],
        horizontal_fov: f32,
        tilt: f32,
        seed: u64,
    ) -> Result<Self, &'static str> {
        Self::with_geometry(
            size,
            Geometry {
                horizontal_fov_deg: horizontal_fov,
                tilt_deg: tilt,
                ..Geometry::default()
            },
            seed,
        )
    }

    pub fn with_geometry(
        size: [u32; 2],
        geometry: Geometry,
        seed: u64,
    ) -> Result<Self, &'static str> {
        geometry.validate()?;
        if size.contains(&0) || size.into_iter().any(|side| side > 4096) {
            return Err("invalid synthetic camera dimensions");
        }
        let (sin, cos) = geometry.tilt_deg.to_radians().sin_cos();
        let focal = size[0] as f32 / geometry.horizontal_fov_deg.to_radians();
        let mut camera = Self {
            geometry,
            size,
            focal,
            sin,
            cos,
            screen_coordinates: Arc::default(),
            seed,
        };
        let mut mapping = Vec::with_capacity(size[0] as usize * size[1] as usize);
        for y in 0..size[1] {
            for x in 0..size[0] {
                mapping.push(camera.unproject(Point {
                    x: x as f32,
                    y: y as f32,
                }));
            }
        }
        camera.screen_coordinates = Arc::new(mapping);
        Ok(camera)
    }

    fn center(&self) -> [f32; 2] {
        self.size.map(|side| (side - 1) as f32 * 0.5)
    }

    pub fn project(&self, screen: Point) -> Option<Point> {
        let [width, height] = self.geometry.screen_mm;
        let world_x = (screen.x - 0.5) * width - self.geometry.horizontal_offset_mm;
        let world_y = self.geometry.above_mm + screen.y * height;
        let camera_y = world_y * self.cos - self.geometry.distance_mm * self.sin;
        let camera_z = world_y * self.sin + self.geometry.distance_mm * self.cos;
        let radius = world_x.hypot(camera_y);
        let scale = if radius == 0.0 {
            if camera_z <= 0.0 {
                return None;
            }
            0.0
        } else {
            self.focal * radius.atan2(camera_z) / radius
        };
        let [cx, cy] = self.center();
        let pixel = Point {
            x: cx + world_x * scale,
            y: cy + camera_y * scale,
        };
        ((0.0..=(self.size[0] - 1) as f32).contains(&pixel.x)
            && (0.0..=(self.size[1] - 1) as f32).contains(&pixel.y))
        .then_some(pixel)
    }

    fn unproject(&self, pixel: Point) -> Option<Point> {
        let [cx, cy] = self.center();
        let dx = pixel.x - cx;
        let dy = pixel.y - cy;
        let radius = dx.hypot(dy);
        let theta = radius / self.focal;
        if theta >= std::f32::consts::PI {
            return None;
        }
        let radial = if radius == 0.0 {
            0.0
        } else {
            theta.sin() / radius
        };
        let camera_y = dy * radial;
        let camera_z = theta.cos();
        let world_z = camera_z * self.cos - camera_y * self.sin;
        if world_z <= 0.0 {
            return None;
        }
        let scale = self.geometry.distance_mm / world_z;
        let [width, height] = self.geometry.screen_mm;
        let screen = Point {
            x: 0.5 + (dx * radial * scale + self.geometry.horizontal_offset_mm) / width,
            y: ((camera_y * self.cos + camera_z * self.sin) * scale - self.geometry.above_mm)
                / height,
        };
        ((0.0..=1.0).contains(&screen.x) && (0.0..=1.0).contains(&screen.y)).then_some(screen)
    }

    pub fn calibration(&self, columns: usize, rows: usize) -> Result<Mesh, &'static str> {
        if !(2..=129).contains(&columns) || !(2..=129).contains(&rows) {
            return Err("invalid synthetic calibration grid");
        }
        let observations: Vec<_> = (0..rows)
            .flat_map(|y| {
                (0..columns).map(move |x| {
                    self.project(Point {
                        x: x as f32 / (columns - 1) as f32,
                        y: y as f32 / (rows - 1) as f32,
                    })
                })
            })
            .collect();
        Mesh::new(columns, rows, self.size, &observations, 0.05)
    }

    pub fn render(
        &self,
        pattern: Pattern,
        effects: Effects,
        sequence: u64,
        seconds: f32,
        frame: &mut Vec<Rgb>,
    ) {
        frame.resize(self.screen_coordinates.len(), [0.0; 3]);
        let mut random = (self.seed ^ sequence).wrapping_add(1);
        let flicker = 1.0 + effects.flicker * (seconds * std::f32::consts::TAU * 59.94).sin();
        for (pixel, location) in frame.iter_mut().zip(self.screen_coordinates.iter()) {
            let Some(p) = location else {
                *pixel = [0.0; 3];
                continue;
            };
            let color = if p.x < effects.pillarbox
                || p.x > 1.0 - effects.pillarbox
                || p.y < effects.letterbox
                || p.y > 1.0 - effects.letterbox
            {
                [0.0; 3]
            } else {
                pattern_color(pattern, *p)
            };
            let radial = (p.x - 0.5).powi(2) + (p.y - 0.5).powi(2);
            let shading = (1.0 - 2.0 * radial * effects.vignetting).max(0.0);
            let shift = effects.regional_shift * (p.x - 0.5);
            let gain = effects.exposure * shading * flicker;
            *pixel = std::array::from_fn(|channel| {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let noise = ((random >> 40) as f32 / 16_777_216.0 - 0.5) * effects.noise;
                (color[channel] * gain * (1.0 + shift * (channel as f32 - 1.0)) + noise)
                    .clamp(0.0, 1.0)
            });
        }
    }
}

pub(crate) fn pattern_color(pattern: Pattern, p: Point) -> Rgb {
    match pattern {
        Pattern::Solid(color) => color,
        Pattern::Checkerboard => {
            let light = ((p.x * 12.0) as usize + (p.y * 8.0) as usize).is_multiple_of(2);
            [if light { 0.9 } else { 0.01 }; 3]
        }
        Pattern::Boundary => {
            let margin = p.x.min(1.0 - p.x).min(p.y.min(1.0 - p.y));
            [if (0.008..0.016).contains(&margin) || (0.04..0.048).contains(&margin) {
                1.0
            } else {
                0.0
            }; 3]
        }
        Pattern::Ramp => {
            let level = ((p.x * 16.0) as u32).min(15);
            [crate::decode::Transfer::Srgb.linearize(level as f32 / 15.0); 3]
        }
        Pattern::GrayCode {
            vertical,
            bit,
            inverse,
        } => {
            let coordinate = if vertical { p.x } else { p.y };
            let index = ((coordinate * 256.0) as u32).min(255);
            let gray = index ^ (index >> 1);
            let lit = (gray & 1u32.checked_shl(u32::from(bit)).unwrap_or(0)) != 0;
            [if lit ^ inverse { 1.0 } else { 0.0 }; 3]
        }
        Pattern::Marker(target) => {
            if (p.x - target.x).hypot(p.y - target.y) < 0.028 {
                [1.0; 3]
            } else {
                [0.0; 3]
            }
        }
        Pattern::Bars => {
            const BARS: [Rgb; 6] = [
                [1., 0., 0.],
                [1., 1., 0.],
                [0., 1., 0.],
                [0., 1., 1.],
                [0., 0., 1.],
                [1., 0., 1.],
            ];
            BARS[((p.x * 6.) as usize).min(5)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_mount_projects_and_unprojects_consistently() {
        let geometry = Geometry {
            screen_mm: [1200., 750.],
            horizontal_offset_mm: 220.,
            distance_mm: 650.,
            above_mm: 45.,
            horizontal_fov_deg: 110.,
            tilt_deg: 25.,
        };
        let camera = Camera::with_geometry([640, 480], geometry, 123).unwrap();
        let reference = Camera::with_geometry(
            [640, 480],
            Geometry {
                horizontal_offset_mm: 0.,
                ..geometry
            },
            123,
        )
        .unwrap();
        for screen in [Point { x: 0.25, y: 0.23 }, Point { x: 0.67, y: 0.76 }] {
            let pixel = camera.project(screen).unwrap();
            assert!(pixel.x < reference.project(screen).unwrap().x);
            let round_trip = camera.unproject(pixel).unwrap();
            assert!((screen.x - round_trip.x).abs() < 0.00001);
            assert!((screen.y - round_trip.y).abs() < 0.00001);
        }
        assert_ne!(geometry.identity(), reference.geometry.identity());
        assert_eq!(Geometry::default().identity(), None);
    }

    #[test]
    fn narrower_lens_leaves_missing_calibration_points() {
        let camera = Camera::with_geometry(
            [640, 480],
            Geometry {
                horizontal_fov_deg: 115.,
                ..Geometry::default()
            },
            42,
        )
        .unwrap();
        let coverage = camera.calibration(17, 11).unwrap().coverage();
        assert!(coverage.missing_points > 0);
        assert!(coverage.valid_triangles > 0);
        let mut frame = Vec::new();
        camera.render(
            Pattern::Solid([0.5; 3]),
            Effects::default(),
            0,
            0.,
            &mut frame,
        );
        assert!(frame.contains(&[0.5; 3]));
        assert!(frame.contains(&[0.; 3]));
    }
}
