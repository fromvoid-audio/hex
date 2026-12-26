//! Orthographic projection and depth-tested rendering into a native image.
use super::geometry::{ROWS, Surface, depth, frequency};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: -0.22,
            pitch: 0.92,
            zoom: 1.0,
        }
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
            origin: [width as f32 * 0.5, height as f32 * 0.60],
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
            let hz = frequency(j as f32 / ROWS as f32 * depth(surface.mapping.upper));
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
                for j in 0..ROWS {
                    let [p, q, r, s] = [previous[j], points[j], points[j + 1], previous[j + 1]];
                    let dx = slice.z[j] - old[j];
                    let dy = old[j + 1] - old[j];
                    let z = (old[j] + old[j + 1] + slice.z[j] + slice.z[j + 1]) * 0.25;
                    let light = (0.63 - 1.6 * dx + 1.25 * dy + 0.29 * z).clamp(0.34, 1.12);
                    let [red, green, blue] = colors[j].map(|c| (c as f32 * light).round() as u8);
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
}
