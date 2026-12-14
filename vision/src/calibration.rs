//! Empirical screen-to-camera mapping. Grid observations are camera pixel
//! coordinates for evenly spaced positions on the physical television.

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    fn cross(self, b: Self, c: Self) -> f32 {
        (b.x - self.x) * (c.y - self.y) - (b.y - self.y) * (c.x - self.x)
    }
}

/// Flag interior observations that disagree with interpolation along both axes.
pub(crate) fn interpolation_outliers(
    [columns, rows]: [usize; 2],
    observations: &[Option<Point>],
) -> Vec<usize> {
    let disagrees = |point: Point, a: Point, b: Point| {
        let residual = (point.x - (a.x + b.x) * 0.5).hypot(point.y - (a.y + b.y) * 0.5);
        residual > ((b.x - a.x).hypot(b.y - a.y) * 0.18).max(2.0)
    };
    let mut suspicious = Vec::new();
    for y in 1..rows.saturating_sub(1) {
        for x in 1..columns.saturating_sub(1) {
            let index = y * columns + x;
            let [
                Some(point),
                Some(left),
                Some(right),
                Some(top),
                Some(bottom),
            ] = [
                index,
                index - 1,
                index + 1,
                index - columns,
                index + columns,
            ]
            .map(|i| observations[i])
            else {
                continue;
            };
            if disagrees(point, left, right) && disagrees(point, top, bottom) {
                suspicious.push(index);
            }
        }
    }
    suspicious
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Coverage {
    pub missing_points: usize,
    pub missing_triangles: usize,
    pub folded_triangles: usize,
    pub compressed_triangles: usize,
    pub valid_triangles: usize,
    pub total_triangles: usize,
}

#[derive(Clone, Debug)]
struct Triangle {
    points: [Point; 3],
    area: f32,
}

#[derive(Debug)]
pub struct Mesh {
    columns: usize,
    rows: usize,
    image_size: [u32; 2],
    triangles: Vec<Option<Triangle>>,
    coverage: Coverage,
}

impl Mesh {
    /// A missing observation leaves a hole in every incident triangle. Positive
    /// and negative global orientations are both accepted (camera may be mirrored).
    pub fn new(
        columns: usize,
        rows: usize,
        image_size: [u32; 2],
        observations: &[Option<Point>],
        min_triangle_area_px: f32,
    ) -> Result<Self, &'static str> {
        if columns < 2
            || rows < 2
            || columns.checked_mul(rows) != Some(observations.len())
            || image_size.contains(&0)
            || !min_triangle_area_px.is_finite()
            || min_triangle_area_px <= 0.0
        {
            return Err("invalid calibration grid, image dimensions or area threshold");
        }
        if observations.iter().flatten().any(|p| {
            !p.x.is_finite()
                || !p.y.is_finite()
                || !(0.0..=(image_size[0] - 1) as f32).contains(&p.x)
                || !(0.0..=(image_size[1] - 1) as f32).contains(&p.y)
        }) {
            return Err("calibration point falls outside the image");
        }

        let mut coverage = Coverage {
            missing_points: observations.iter().filter(|point| point.is_none()).count(),
            total_triangles: (columns - 1) * (rows - 1) * 2,
            ..Coverage::default()
        };
        let mut triangles = Vec::with_capacity(coverage.total_triangles);
        for y in 0..rows - 1 {
            for x in 0..columns - 1 {
                let i = y * columns + x;
                let [tl, tr, bl, br] =
                    [i, i + 1, i + columns, i + columns + 1].map(|index| observations[index]);
                for vertices in [[tl, tr, br], [tl, br, bl]] {
                    triangles.push(match vertices {
                        [Some(a), Some(b), Some(c)] => Some(Triangle {
                            points: [a, b, c],
                            area: a.cross(b, c) * 0.5,
                        }),
                        _ => None,
                    });
                }
            }
        }

        let valid_areas = triangles
            .iter()
            .flatten()
            .filter(|triangle| triangle.area.abs() >= min_triangle_area_px);
        let orientation = valid_areas.fold(0i64, |score, triangle| {
            score + if triangle.area > 0.0 { 1 } else { -1 }
        });
        if orientation == 0 {
            return Err("calibration has no consistent orientation");
        }
        for entry in &mut triangles {
            match entry {
                None => coverage.missing_triangles += 1,
                Some(triangle) if triangle.area.abs() < min_triangle_area_px => {
                    coverage.compressed_triangles += 1;
                    *entry = None;
                }
                Some(triangle) if triangle.area.is_sign_positive() != (orientation > 0) => {
                    coverage.folded_triangles += 1;
                    *entry = None;
                }
                Some(_) => coverage.valid_triangles += 1,
            }
        }

        Ok(Self {
            columns,
            rows,
            image_size,
            triangles,
            coverage,
        })
    }

    pub fn image_size(&self) -> [u32; 2] {
        self.image_size
    }

    pub fn coverage(&self) -> Coverage {
        self.coverage
    }

    /// Interpolate within one calibrated triangle. Points outside the physical
    /// screen and points in invisible or invalid triangles have no mapping.
    pub fn map(&self, screen: Point) -> Option<Point> {
        if !(0.0..=1.0).contains(&screen.x) || !(0.0..=1.0).contains(&screen.y) {
            return None;
        }
        let x = screen.x * (self.columns - 1) as f32;
        let y = screen.y * (self.rows - 1) as f32;
        let column = (x as usize).min(self.columns - 2);
        let row = (y as usize).min(self.rows - 2);
        let u = x - column as f32;
        let v = y - row as f32;
        let first = (row * (self.columns - 1) + column) * 2;
        let (offset, weights) = if v <= u {
            (0, [1.0 - u, u - v, v])
        } else {
            (1, [1.0 - v, u, v - u])
        };
        let triangle = self.triangles[first + offset].as_ref()?;
        let mut pixel = Point { x: 0.0, y: 0.0 };
        for (point, weight) in triangle.points.iter().zip(weights) {
            pixel.x += point.x * weight;
            pixel.y += point.y * weight;
        }
        Some(pixel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ground_truth(x: f32, y: f32) -> Point {
        let r = (x - 0.5).powi(2) + (y - 0.5).powi(2);
        Point {
            x: 960.0 + 1540.0 * (x - 0.5) * (1.0 - 0.65 * r),
            y: 600.0 + 1000.0 * (y - 0.5) * (1.0 - 0.65 * r) + 130.0 * (x - 0.5).powi(2),
        }
    }

    fn observations(columns: usize, rows: usize) -> Vec<Option<Point>> {
        (0..rows)
            .flat_map(|y| {
                (0..columns).map(move |x| {
                    Some(ground_truth(
                        x as f32 / (columns - 1) as f32,
                        y as f32 / (rows - 1) as f32,
                    ))
                })
            })
            .collect()
    }

    fn max_error(mesh: &Mesh) -> f32 {
        let mut max_error = 0.0f32;
        for y in 0..=100 {
            for x in 0..=160 {
                let screen = Point {
                    x: x as f32 / 160.0,
                    y: y as f32 / 100.0,
                };
                let target = ground_truth(screen.x, screen.y);
                let sampled = mesh.map(screen).unwrap();
                max_error = max_error.max((sampled.x - target.x).hypot(sampled.y - target.y));
            }
        }
        max_error
    }

    #[test]
    fn interpolation_check_flags_displaced_interior_point() {
        let mut points = [0, 1, 2, 3, 4, 5, 6, 7, 8].map(|index| {
            Some(Point {
                x: (index % 3) as f32 * 20.0,
                y: (index / 3) as f32 * 20.0,
            })
        });
        assert!(interpolation_outliers([3, 3], &points).is_empty());
        points[4] = Some(Point { x: 29.0, y: 20.0 });
        assert_eq!(interpolation_outliers([3, 3], &points), [4]);
        points[1] = None;
        assert!(interpolation_outliers([3, 3], &points).is_empty());
    }

    #[test]
    fn denser_grid_reduces_error_on_curved_ground_truth() {
        let baseline = Mesh::new(17, 11, [1920, 1200], &observations(17, 11), 1.0).unwrap();
        let dense = Mesh::new(33, 21, [1920, 1200], &observations(33, 21), 1.0).unwrap();
        assert_eq!(baseline.coverage().valid_triangles, 320);
        assert_eq!(dense.coverage().valid_triangles, 1280);
        let baseline_error = max_error(&baseline);
        let dense_error = max_error(&dense);
        assert!(
            dense_error < 4.0 && dense_error < baseline_error * 0.3,
            "maximum interpolation error was {baseline_error} px at 17×11 and {dense_error} px at 33×21"
        );
    }

    #[test]
    fn holes_folds_and_invalid_camera_points_are_detected() {
        let mut points = observations(17, 11);
        points[0] = None;
        points.swap(18, 19);
        let mesh = Mesh::new(17, 11, [1920, 1200], &points, 1.0).unwrap();
        assert_eq!(mesh.coverage().missing_points, 1);
        assert_eq!(mesh.coverage().missing_triangles, 2);
        assert!(mesh.coverage().folded_triangles > 0);
        assert!(mesh.map(Point { x: 0.02, y: 0.03 }).is_none());
        assert!(mesh.map(Point { x: 1.1, y: 0.0 }).is_none());
        assert!(mesh.map(Point { x: 0.8, y: 0.8 }).is_some());
        points[0] = Some(Point { x: 1920.0, y: 1.0 });
        assert!(Mesh::new(17, 11, [1920, 1200], &points, 1.0).is_err());
    }
}
