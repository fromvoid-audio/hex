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
        let left = a[0].min(b[0]).min(c[0]) as usize;
        let right = (a[0].max(b[0]).max(c[0]).ceil() as usize).min(self.width);
        let top = a[1].min(b[1]).min(c[1]) as usize;
        let bottom = (a[1].max(b[1]).max(c[1]).ceil() as usize).min(self.height);
        for y in top..bottom {
            let dy = y as f32 + 0.5 - a[1];
            for x in left..right {
                let dx = x as f32 + 0.5 - a[0];
                let u = (dx * cy - dy * cx) / area;
                let v = (bx * dy - by * dx) / area;
                if u.min(v) < -0.0001 || u + v > 1.0001 {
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
