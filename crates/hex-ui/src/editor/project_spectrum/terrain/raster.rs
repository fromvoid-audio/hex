//! Orthographic projection and depth-tested rendering into a native image.
use super::geometry::{ROWS, Surface};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: -0.22,
            pitch: 0.92,
            zoom: 1.0,
            pan: [0.; 2],
        }
    }
}

impl Camera {
    const ORIGIN: [f32; 2] = [0.5, 0.60];

    pub fn zoom_at(self, anchor: [f32; 2], zoom: f32) -> Self {
        if !zoom.is_finite() || zoom <= 0. || !anchor.iter().all(|v| v.is_finite()) {
            return self;
        }

        let ratio = zoom / self.zoom;
        let delta =
            std::array::from_fn(|i| (anchor[i] - Self::ORIGIN[i] - self.pan[i]) * (1. - ratio));
        Self { zoom, ..self }.translated(delta)
    }

    pub fn translated(self, delta: [f32; 2]) -> Self {
        let limit = 0.36 * self.zoom;
        let pan = std::array::from_fn(|i| (self.pan[i] + delta[i]).clamp(-limit, limit));
        Self { pan, ..self }
    }
}

#[derive(Clone, Copy)]
struct Projection {
    origin: [f32; 2],
    scale: f32,
    yaw: (f32, f32),
    pitch: (f32, f32),
}

impl Projection {
    fn new(camera: Camera, width: usize, height: usize) -> Self {
        let (sin, cos) = camera.yaw.sin_cos();
        let (sp, cp) = camera.pitch.sin_cos();
        let extent = (6.25 * sin.abs() + 2.65 * cos.abs()) * sp;
        let scale = (width as f32 / 7.9).min(height as f32 / 4.7_f32.max(extent * 1.3 + 0.7 * cp));
        Self {
            origin: [
                (Camera::ORIGIN[0] + camera.pan[0]) * width as f32,
                (Camera::ORIGIN[1] + camera.pan[1]) * height as f32,
            ],
            scale: scale * camera.zoom,
            yaw: (sin, cos),
            pitch: (sp, cp),
        }
    }

    fn project(&self, x: f32, y: f32, z: f32) -> [f32; 3] {
        let a = (x - 0.5) * 6.25;
        let b = (y - 0.5) * 2.65;
        let (sin, cos) = self.yaw;
        let (sp, cp) = self.pitch;
        let axis = a * sin + b * cos;
        [
            self.origin[0] + (a * cos - b * sin) * self.scale,
            self.origin[1] + (axis * sp - z * 1.55 * cp) * self.scale,
            axis * cp + z * 1.55 * sp,
        ]
    }
}

pub(super) struct Raster {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    z_buffer: Vec<f32>,
    projection: Projection,
}

const PALETTE: [[u8; 3]; 6] = [
    [95, 145, 255],
    [46, 201, 196],
    [162, 216, 134],
    [230, 196, 111],
    [243, 161, 133],
    [215, 140, 218],
];

// A short, symmetric contrast filter brings out separate hits and the
// space between them. It changes illumination only, never z or picking.
fn shade(z: f32, dx: f32, dy: f32, body: f32) -> (f32, f32) {
    let relief = (z - body) / (0.10 + z + body);
    let base = 0.49 + 0.39 * z;
    let light = (base - 1.5 * dx + 1.4 * dy + 0.62 * relief).clamp(0.21, 1.1);
    let gleam = (relief * 1.2 + (dy - dx) - 0.22).clamp(0., 0.38);
    (light, gleam)
}

impl Raster {
    pub fn draw(
        camera: Camera,
        width: usize,
        height: usize,
        surface: &Surface,
        count: usize,
    ) -> Self {
        let projection = Projection::new(camera, width, height);
        let mut raster = Self {
            width,
            height,
            pixels: vec![0; width * height * 4],
            z_buffer: vec![f32::NEG_INFINITY; width * height],
            projection,
        };
        let mut previous = [[0.0; 3]; ROWS + 1];
        let mut last_z = None;
        let n = surface.columns.len().min(count);
        let colors: [_; ROWS] = std::array::from_fn(|j| {
            let hz = surface.mapping.frequency(j as f32 / ROWS as f32);
            PALETTE[[80., 300., 1000., 3000., 8000.].partition_point(|edge| *edge <= hz)]
        });
        for (i, slice) in surface
            .columns
            .iter()
            .skip(surface.columns.len() - n)
            .enumerate()
        {
            let x = (count - n + i) as f32 / (count - 1) as f32;
            let points =
                std::array::from_fn(|j| projection.project(x, j as f32 / ROWS as f32, slice.z[j]));
            if let Some(old) = last_z {
                let old: &[f32; ROWS + 1] = old;
                // Each face is centered between two 20 ms samples. Compare it
                // with observations 70 ms either side, within the visible span.
                let index = surface.columns.len() - n + i;
                let ahead = &surface.columns[(index + 3).min(surface.columns.len() - 1)].z;
                let behind =
                    &surface.columns[index.saturating_sub(4).max(surface.columns.len() - n)].z;
                for j in 0..ROWS {
                    let [p, q, r, s] = [previous[j], points[j], points[j + 1], previous[j + 1]];

                    let dx = (slice.z[j] - old[j] + slice.z[j + 1] - old[j + 1]) * 0.5;
                    let dy = (slice.z[j + 1] - slice.z[j] + old[j + 1] - old[j]) * 0.5;
                    let z = (old[j] + old[j + 1] + slice.z[j] + slice.z[j + 1]) * 0.25;

                    let body = (behind[j] + ahead[j] + behind[j + 1] + ahead[j + 1]) * 0.25;
                    let (light, gleam) = shade(z, dx, dy, body);
                    let [red, green, blue] = colors[j].map(|c| {
                        let value = c as f32 * light;
                        (value + (255. - value) * gleam).round() as u8
                    });
                    let bgra = [blue, green, red, 255];
                    raster.triangle(p, q, r, bgra);
                    raster.triangle(p, r, s, bgra);
                }
            }
            previous = points;
            last_z = Some(&slice.z);
        }
        raster
    }

    fn triangle(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], color: [u8; 4]) {
        let (bx, by) = (b[0] - a[0], b[1] - a[1]);
        let (cx, cy) = (c[0] - a[0], c[1] - a[1]);
        let area = bx * cy - cx * by;
        if area.abs() < 1e-6 {
            return;
        }
        // A steep facet can cover only a sliver of its bounding box. Walk
        // the spans between its projected edges, keeping the original
        // winding and barycentric calculation for depth and shared edges.
        let mut vertices = [a, b, c];
        vertices.sort_unstable_by(|p, q| p[0].total_cmp(&q[0]));
        let [left, mid, right] = vertices;

        // Two barycentric weights can each be -EPSILON. Include that
        // distance on each axis plus room for subpixel rounding.
        const EPSILON: f32 = 0.0001;
        let padding = |extent: f32| 2.0 * EPSILON * extent + 0.001;
        let pad_x = padding(right[0] - left[0]);
        let start = (left[0] + 0.5 - pad_x) as usize;
        let end = ((right[0] + 0.5 + pad_x) as usize).min(self.width);
        if start >= end {
            return;
        }
        let top = a[1].min(b[1]).min(c[1]);
        let bottom = a[1].max(b[1]).max(c[1]);
        let pad_y = padding(bottom - top);
        let slope = |l: [f32; 3], r: [f32; 3]| (r[1] - l[1]) / (r[0] - l[0]).max(f32::EPSILON);
        let long = slope(left, right);
        let first = slope(left, mid);
        let last = slope(mid, right);
        for x in start..end {
            let at = x as f32 + 0.5;
            let dx = at - a[0];
            // Use the full height at a corner, including vertical edges.
            let (low, high) = if (at - mid[0]).abs() <= pad_x || at <= left[0] || at >= right[0] {
                (top - pad_y, bottom + pad_y)
            } else {
                let edge = if at < mid[0] { first } else { last };
                let line = left[1] + (at - left[0]) * long;
                let other = mid[1] + (at - mid[0]) * edge;
                let extra = pad_y + pad_x * long.abs().max(edge.abs());
                (line.min(other) - extra, line.max(other) + extra)
            };
            let begin = ((low + 0.5) as usize).max(top as usize);
            let stop = ((high + 0.5) as usize)
                .min(bottom.ceil() as usize)
                .min(self.height);
            for y in begin..stop {
                let dy = y as f32 + 0.5 - a[1];
                let u = (dx * cy - dy * cx) / area;
                let v = (bx * dy - by * dx) / area;
                if u.min(v) < -EPSILON || u + v > 1.0 + EPSILON {
                    continue;
                }
                let z = a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]);
                let idx = y * self.width + x;
                if z > self.z_buffer[idx] {
                    self.z_buffer[idx] = z;
                    self.pixels[idx * 4..idx * 4 + 4].copy_from_slice(&color);
                }
            }
        }
    }

    pub fn axis(&self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, _] = self.projection.project(x, y, 0.);
        (a / self.width as f32, b / self.height as f32)
    }

    /// The depth buffer picks the frontmost triangle even at grazing angles.
    pub fn pick(&self, x: usize, y: usize) -> Option<(f32, f32)> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let z = self.z_buffer[y * self.width + x];
        if !z.is_finite() {
            return None;
        }
        let p = self.projection;
        let horizontal = (x as f32 + 0.5 - p.origin[0]) / p.scale;
        let vertical = (y as f32 + 0.5 - p.origin[1]) / p.scale;
        let axis = vertical * p.pitch.0 + z * p.pitch.1;
        let (sin, cos) = p.yaw;
        Some((
            0.5 + (horizontal * cos + axis * sin) / 6.25,
            0.5 + (axis * cos - horizontal * sin) / 2.65,
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::super::analysis::{BANDS, Column};
    use super::*;
    #[test]
    fn steep_clipped_and_vertical_facets_match_exhaustive_pixel_coverage() {
        let (w, h) = (48, 56);
        let mut raster = Raster::draw(Camera::default(), w, h, &Surface::new(16_000.), 340);
        for [a, b, c] in [
            [[2.5, 0.5, -1.], [2.5, 55.5, 2.], [4.3, 43., 0.]],
            [[0.5, 17.5, 0.], [37.5, 17.5, 2.], [43.2, 18.1, 4.]],
            [[19.5001, 15., 3.], [21., 41., 2.], [19.5001, 50., 1.]],
            [[14., 7., 2.], [24.5, 42., 0.], [1., 42.5, 1.]],
            [[54., 185., 0.], [40.3, -300., 1.], [37., 39., 0.]],
            [[-3., 90., 1.], [33.7, -15., 2.], [16., 45., 3.]],
            [[24., 64., 0.], [24., 16., 1.], [24., 4., 0.]],
        ] {
            raster.z_buffer.fill(f32::NEG_INFINITY);
            raster.triangle(a, b, c, [255; 4]);
            let (bx, by) = (b[0] - a[0], b[1] - a[1]);
            let (cx, cy) = (c[0] - a[0], c[1] - a[1]);
            let area = bx * cy - cx * by;
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 + 0.5 - a[0];
                    let dy = y as f32 + 0.5 - a[1];
                    let u = (dx * cy - dy * cx) / area;
                    let v = (bx * dy - by * dx) / area;
                    let expected = if area.abs() >= 1e-6 && u.min(v) >= -0.0001 && u + v <= 1.0001 {
                        a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2])
                    } else {
                        f32::NEG_INFINITY
                    };
                    assert_eq!(
                        raster.z_buffer[y * w + x],
                        expected,
                        "at {x}, {y} in {a:?} {b:?} {c:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn both_cameras_draw_the_same_visible_measurements_after_orbit_and_resize() {
        let mut a = Surface::new(16_000.);
        for i in 0..340 {
            a.push(Column {
                bands: [[-25. - (i % 8) as f32, -140.]; BANDS],
                power: [0.01, 0.],
            });
        }
        let b = a.clone();
        for (yaw, w, h) in [(-0.22, 400, 220), (1.6, 230, 150), (3.1, 310, 180)] {
            let camera = Camera {
                yaw,
                ..Camera::default()
            };
            let left = Raster::draw(camera, w, h, &a, 340);
            let right = Raster::draw(camera, w, h, &b, 340);
            assert!(left.pixels == right.pixels);
            assert_eq!(left.pick(w, h), None);
            let (x, y) = left.pick(w / 2, h / 2).expect("pick visible surface");
            let (column, _, db) = a.read(x, y, 340).unwrap();
            assert_eq!(db, -25. - (column % 8) as f32);
            assert_ne!(left.pixels[4 * (h / 2 * w + w / 2) + 3], 0);
        }
    }
    #[test]
    fn wheel_zoom_keeps_the_projection_under_the_cursor() {
        let start = Camera::default();
        let p = Projection::new(start, 960, 480);
        let point = p.project(0.65, 0.29, 0.46);
        let anchor = [point[0] / 960., point[1] / 480.];
        let closer = start.zoom_at(anchor, 1.52);
        let after = Projection::new(closer, 960, 480).project(0.65, 0.29, 0.46);
        assert!(closer.zoom > 1.);
        for i in 0..2 {
            assert!((point[i] - after[i]).abs() < 0.001);
        }
        let back = closer.zoom_at(anchor, 1.);
        assert!(back.pan.iter().all(|v| v.abs() < 0.00001));
        assert!(start.zoom_at(anchor, f32::NAN) == start);
    }
    #[test]
    fn light_separates_a_peak_from_a_tail_at_the_same_measured_height() {
        let cut = shade(0.23, 0., 0., 0.08);
        let held = shade(0.23, 0., 0., 0.23);
        let gap = shade(0.23, 0., 0., 0.41);
        assert!(cut.0 > held.0 && held.0 > gap.0);
        assert!(cut.1 > held.1 && gap.1 == 0.);
        assert_eq!(shade(0., 0., 0., 0.).1, 0.);
    }
}
