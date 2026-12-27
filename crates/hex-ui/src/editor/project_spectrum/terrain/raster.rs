//! Orthographic projection and depth-tested rendering into a native image.
use super::geometry::{ROWS, Surface, depth};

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
            yaw: -0.52,
            pitch: 0.92,
            zoom: 1.0,
            pan: [0.; 2],
        }
    }
}

impl Camera {
    const ORIGIN: [f32; 2] = [0.5, 0.5];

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
        // Center the full weighted height (0 to 1.05) on the orbit pivot.
        let height_span = 1.05 * 1.55 * cp;
        let scale = (width as f32 / 7.42)
            .min(height as f32 / 4.5_f32.max((extent + height_span) * 1.065))
            * camera.zoom;
        Self {
            origin: [
                (Camera::ORIGIN[0] + camera.pan[0]) * width as f32,
                (Camera::ORIGIN[1] + camera.pan[1]) * height as f32 + height_span * scale * 0.5,
            ],
            scale,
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

#[derive(Clone, Copy)]
pub(super) enum Axis {
    Time,
    Frequency,
}

pub(super) struct Raster {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    z_buffer: Vec<f32>,
    projection: Projection,
    step: [f32; 2],
    alignment: [f32; 2],
    shaded: bool,
}

// Fixed in the full frequency scale, so a band keeps its color when isolated.
fn frequency_color(at: f32) -> [f32; 3] {
    const STOPS: [(f32, [u8; 3]); 7] = [
        (0., [130, 106, 239]),
        (0.175, [103, 139, 242]),
        (0.365, [98, 196, 250]),
        (0.56, [161, 214, 220]),
        (0.76, [236, 216, 180]),
        (0.90, [253, 171, 134]),
        (1., [245, 129, 116]),
    ];
    let i = STOPS
        .partition_point(|(d, _)| *d < at)
        .clamp(1, STOPS.len() - 1);
    let (a, low) = STOPS[i - 1];
    let (b, high) = STOPS[i];
    let t = ((at - a) / (b - a)).clamp(0., 1.);
    std::array::from_fn(|k| low[k] as f32 + t * (high[k] as f32 - low[k] as f32))
}

// Smooth directional contrast on the time axis. A broad local comparison
// separates a peak from a sustained note at the same measured height.
fn shade(color: [f32; 3], z: f32, dx: f32, dy: f32, body: f32) -> [f32; 3] {
    let relief = (z - body) / (0.10 + z + body);
    let light = (0.55 + 0.35 * z + 0.57 * relief - 0.73 * dx + 0.38 * dy).clamp(0., 1.);
    let direction = dx / (dx.abs() + 0.011 + 0.049 * z);
    let gain = 1. + direction * if direction > 0. { 0.51 } else { 0.87 };
    let strength = (0.036 + 0.59 * (0.35 + 0.86 * light)) * gain;
    let highlight = 0.59 * (18. * light * gain + 33. * direction.max(0.));
    std::array::from_fn(|k| {
        let base = [19., 20., 23.][k];
        base + (color[k] - base) * strength + highlight
    })
}

#[derive(Clone, Copy, Default)]
struct Tone {
    rgb: [f32; 3],
    slope: f32,
    curvature: f32,
    alpha: f32,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

// Interpolate the signed derivative before deciding which face is rising.
// This keeps the crest on the peak even when it crosses a facet diagonally.
fn paint([a, b, c]: &[Tone; 3], u: f32, v: f32, shaded: bool) -> [u8; 4] {
    let mix = |a: f32, b: f32, c: f32| a + u * (b - a) + v * (c - a);
    let (factor, offset, accent) = if shaded {
        (1., 0., 0.)
    } else {
        let slope = mix(a.slope, b.slope, c.slope);
        let curve = mix(a.curvature, b.curvature, c.curvature);
        let rise = smooth(0.5 + slope * (0.5 / 0.0015));
        // A zero slope also occurs at a valley or on a plateau. Only
        // local maxima get a narrow accent, tapered by prominence.
        let crest = if curve > 0.0015 && slope.abs() < 0.64 * curve {
            smooth(1. - slope.abs() / (0.64 * curve)) * ((curve - 0.0015) / 0.009).min(1.) * 0.79
        } else {
            0.
        };
        (
            (0.272 + 0.537 * rise) * (1. - crest),
            (9. + 18. * rise) * (1. - crest),
            crest,
        )
    };
    let channel = |k: usize, white: f32| {
        (mix(a.rgb[k], b.rgb[k], c.rgb[k]) * factor + offset + white * accent + 0.5) as u8
    };
    let alpha = (mix(a.alpha, b.alpha, c.alpha) + 0.5) as u8;
    [channel(2, 255.), channel(1, 250.), channel(0, 246.), alpha]
}

impl Raster {
    pub fn draw(
        camera: Camera,
        width: usize,
        height: usize,
        surface: &Surface,
        count: usize,
        shaded: bool,
        end: u64,
    ) -> Self {
        let mut projection = Projection::new(camera, width, height);
        let a = projection.project(0., 0., 0.);
        let b = projection.project(1., 0., 0.);
        let step = [0, 1].map(|i| (a[i] - b[i]) / (count - 1) as f32);
        // The compositor snaps image origins to whole pixels. Keep recurring
        // peaks on the same raster grid across pictures and undo the fractional
        // correction at paint time. Use f64 for long-running streams.
        let alignment = step.map(|delta| {
            let travel = f64::from(delta) * end as f64;
            (travel.round() - travel) as f32
        });
        projection.origin[0] += alignment[0];
        projection.origin[1] += alignment[1];
        let mut raster = Self {
            width,
            height,
            pixels: vec![0; width * height * 4],
            z_buffer: vec![f32::NEG_INFINITY; width * height],
            projection,
            step,
            alignment,
            shaded,
        };
        let mut previous = [[0.0; 3]; ROWS + 1];
        let mut previous_tones = [Tone::default(); ROWS + 1];
        let n = surface.columns.len().min(count);
        let first = surface.columns.len() - n;
        let (low, high) = surface.mapping.range();
        let start = depth(low);
        let span = depth(high) - start;
        let colors: [_; ROWS + 1] =
            std::array::from_fn(|j| frequency_color(start + span * j as f32 / ROWS as f32));
        let bands: [_; ROWS + 1] = std::array::from_fn(|j| surface.band(j as f32 / ROWS as f32));
        // Walk from the front so hidden parts of steep views fail the
        // depth test before we interpolate colors. Preserve the same diagonal.
        let reverse = projection.yaw.0 > 0.;
        for step in 0..n {
            let i = if reverse { n - 1 - step } else { step };
            let slice = &surface.columns[first + i];
            let x = (count - n + i) as f32 / (count - 1) as f32;
            let points =
                std::array::from_fn(|j| projection.project(x, j as f32 / ROWS as f32, slice.z[j]));
            let at = |offset: isize| {
                &surface.columns[first + i.saturating_add_signed(offset).min(n - 1)].z
            };
            let (before, after) = (at(-1), at(1));
            let radius = if shaded { 4 } else { 2 };
            let (left, right) = (at(-radius), at(radius));
            // Taper the first and last 200 ms of actual history, including
            // a partially filled pane. Leave geometry and raw picks untouched.
            let alpha = 255. * smooth(i.min(n - 1 - i) as f32 / 10.);
            let tones = std::array::from_fn(|j: usize| {
                let z = slice.z[j];
                let slope = (after[j] - before[j]) * 0.5;
                let body = (left[j] + right[j]) * 0.5;
                let rgb = if shaded {
                    let dy = (slice.z[(j + 1).min(ROWS)] - slice.z[j.saturating_sub(1)]) * 0.5;
                    shade(colors[j], z, slope, dy, body)
                } else {
                    colors[j]
                };
                let rgb = if surface.colors.is_empty() {
                    rgb
                } else if let Some((id, level)) = slice.activity.at(bands[j], surface.spotlight)
                    && let Ok(index) = surface.colors.binary_search_by_key(&id, |(key, _)| *key)
                {
                    let color = surface.colors[index].1;
                    let strength = (f32::from(level) / 55.).min(1.).sqrt();
                    std::array::from_fn(|k| {
                        let tint = ((color >> (16 - k * 8)) & 255) as f32;
                        rgb[k] * (1. - 0.86 * strength) + tint * strength
                    })
                } else {
                    rgb.map(|channel| channel * 0.62)
                };
                Tone {
                    rgb,
                    slope,
                    curvature: (z - body) * 0.5,
                    alpha,
                }
            });
            if step > 0 {
                let (p, q, a, b) = if reverse {
                    (&points, &previous, &tones, &previous_tones)
                } else {
                    (&previous, &points, &previous_tones, &tones)
                };
                for j in 0..ROWS {
                    raster.triangle(p[j], q[j], q[j + 1], [a[j], b[j], b[j + 1]]);
                    raster.triangle(p[j], q[j + 1], p[j + 1], [a[j], b[j + 1], a[j + 1]]);
                }
            }
            previous = points;
            previous_tones = tones;
        }
        raster
    }

    fn triangle(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], tones: [Tone; 3]) {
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
                    self.pixels[idx * 4..idx * 4 + 4].copy_from_slice(&paint(
                        &tones,
                        u,
                        v,
                        self.shaded,
                    ));
                }
            }
        }
    }

    pub fn translation(&self, hops: f32) -> (f32, f32) {
        let [x, y] = [0, 1].map(|i| self.step[i] * hops - self.alignment[i]);
        (x / self.width as f32, y / self.height as f32)
    }

    fn axis(&self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, _] = self.projection.project(x, y, 0.);
        (
            (a - self.alignment[0]) / self.width as f32,
            (b - self.alignment[1]) / self.height as f32,
        )
    }

    // Label the near edge of the floor. Its outward normal always has
    // a downward screen component, so even a tall peak stays behind it.
    pub fn label(&self, axis: Axis, t: f32, w: f32, h: f32) -> (f32, f32) {
        let (sin, cos) = self.projection.yaw;
        let pitch = self.projection.pitch.0;
        let (x, y, nx, ny) = match axis {
            Axis::Time => (
                t,
                if cos.is_sign_positive() { 1. } else { 0. },
                -sin * pitch * cos.signum(),
                cos.abs(),
            ),
            Axis::Frequency => (
                if sin.is_sign_positive() { 1. } else { 0. },
                t,
                cos * pitch * sin.signum(),
                sin.abs(),
            ),
        };
        let norm = nx.hypot(ny);
        let (nx, ny) = (nx / norm, ny / norm);
        let (a, b) = self.axis(x, y);
        // Keep the entire 38 × 12 logical pixel text box outside the plot.
        let margin = 19. * nx.abs() + 6. * ny + 5.;
        (a * w + margin * nx - 19., b * h + margin * ny - 6.)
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
    fn selection_tints_both_styles_without_moving_the_mix_or_its_pick() {
        use super::super::highlights::History;
        use hex_audio::spectrum::SpectrumFrame;
        let mut history = History::default();
        history.prepare(&[2, 9], true);
        let mut surface = Surface::new(16_000.);
        let mut frame = SpectrumFrame::silent(48_000);
        for i in 0..48 {
            for (id, db) in [(2, -8.), (9, -18.)] {
                frame.bins_dbfs.fill(db);
                history.measure(id, i * 960, &frame, 16_000., 960);
            }
            surface.push_mix(
                Column {
                    bands: [[-23.; 2]; BANDS],
                    power: [0.005; 2],
                },
                history.advance(),
            );
        }
        let mut marked = surface.clone();
        marked.colors = vec![(2, 0xff4020), (9, 0x20bbff)];
        for shaded in [false, true] {
            let draw = |s: &Surface| Raster::draw(Camera::default(), 320, 160, s, 48, shaded, 48);
            marked.spotlight = None;
            let plain = draw(&surface);
            let tint = draw(&marked);
            assert_eq!(plain.z_buffer, tint.z_buffer);
            assert_ne!(plain.pixels, tint.pixels);
            assert_eq!(surface.track_at(0.5, 0.5, 48), None);
            assert_eq!(marked.track_at(0.5, 0.5, 48), Some(2));
            marked.spotlight = Some(9);
            assert_ne!(tint.pixels, draw(&marked).pixels);
            assert_eq!(marked.track_at(0.5, 0.5, 48), Some(9));
            assert_eq!(marked.read(0.5, 0.5, 48), surface.read(0.5, 0.5, 48));
        }
    }

    #[test]
    fn swapping_pictures_preserves_the_screen_pixel_of_a_scrolling_peak() {
        let surface = Surface::new(16_000.);
        let (w, h) = (480, 240);
        for yaw in [-0.52, 1.31, 2.52] {
            let camera = Camera {
                yaw,
                ..Camera::default()
            };
            // The compositor snaps the image origin down to device pixels.
            // Compare the same observation presented from two different images.
            let screen = |end: u64, now: f32| {
                let r = Raster::draw(camera, w, h, &surface, 340, false, end);
                let [x, y, _] = r.projection.project((200. - end as f32) / 339., 0.4, 0.5);
                let (dx, dy) = r.translation(now - end as f32);
                [x + (dx * w as f32).floor(), y + (dy * h as f32).floor()]
            };
            for end in 1..=8 {
                let now = end as f32 + 0.37;
                let old = screen(end - 1, now);
                let new = screen(end, now);
                for i in 0..2 {
                    assert!(
                        (old[i] - new[i]).abs() < 0.001,
                        "jump at {yaw}: {old:?} to {new:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn both_styles_fade_at_the_measured_time_edges_only() {
        let mut surface = Surface::new(16_000.);
        for _ in 0..170 {
            surface.push(Column {
                bands: [[-25.; 2]; BANDS],
                power: [0.01; 2],
            });
        }
        for (yaw, count) in [(0., 170), (std::f32::consts::PI, 340)] {
            let camera = Camera {
                yaw,
                pitch: 1.4,
                ..Camera::default()
            };
            for shaded in [false, true] {
                let raster = Raster::draw(camera, 1200, 720, &surface, count, shaded, 0);
                let alpha = |i: usize| {
                    let x = (count - 170 + i) as f32 / (count - 1) as f32;
                    let [x, y, _] =
                        raster
                            .projection
                            .project(x, 0.5, surface.columns[i].z[ROWS / 2]);
                    let (x, y) = (x as usize, y as usize);
                    let (t, f) = raster.pick(x, y).expect("fading leaves depth intact");
                    assert_eq!(surface.read(t, f, count).unwrap().2, -25.);
                    raster.pixels[(y * raster.width + x) * 4 + 3]
                };
                for edge in [0, 169_usize] {
                    let near = alpha(edge.abs_diff(1));
                    let inside = alpha(edge.abs_diff(4));
                    assert!(
                        near < 32 && near < inside && inside < 255,
                        "{near} {inside}"
                    );
                }
                assert_eq!(alpha(85), 255);
            }
        }
    }

    #[test]
    fn steep_clipped_and_vertical_facets_match_exhaustive_pixel_coverage() {
        let (w, h) = (48, 56);
        let mut raster = Raster::draw(
            Camera::default(),
            w,
            h,
            &Surface::new(16_000.),
            340,
            false,
            0,
        );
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
            raster.triangle(a, b, c, [Tone::default(); 3]);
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
            let left = Raster::draw(camera, w, h, &a, 340, false, 0);
            let right = Raster::draw(camera, w, h, &b, 340, false, 0);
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
        let color = frequency_color(0.2);
        let cut = shade(color, 0.23, 0., 0., 0.08);
        let held = shade(color, 0.23, 0., 0., 0.23);
        let gap = shade(color, 0.23, 0., 0., 0.41);
        for k in 0..3 {
            assert!(cut[k] > held[k] && held[k] > gap[k]);
        }
        let crest = |curvature| {
            paint(
                &[Tone {
                    rgb: color,
                    slope: 0.,
                    curvature,
                    alpha: 255.,
                }; 3],
                0.,
                0.,
                false,
            )
        };
        assert!(crest(0.1)[1] > crest(0.)[1]);
        assert_eq!(crest(0.), crest(-0.1));
    }

    #[test]
    fn crest_separates_attack_from_decay_and_keeps_a_continuous_palette() {
        let mut a = Surface::new(16_000.);
        for i in 0..171 {
            let db = -20. - (i as f32 - 85.).abs() * 0.30;
            a.push(Column {
                bands: [[db; 2]; BANDS],
                power: [0.01; 2],
            });
        }
        let camera = Camera {
            yaw: 0.,
            pitch: 1.4,
            ..Camera::default()
        };
        let r = Raster::draw(camera, 880, 530, &a, 171, false, 0);
        let sample = |i: usize, j: usize| {
            let v =
                r.projection
                    .project(i as f32 / 170., j as f32 / ROWS as f32, a.columns[i].z[j]);
            let idx = (v[1] as usize * r.width + v[0] as usize) * 4;
            assert_eq!(r.pixels[idx + 3], 255);
            i32::from(r.pixels[idx + 1])
        };
        assert!(
            sample(59, 12) > sample(111, 12) + 70,
            "the rise must be distinctly brighter than an equally loud decay"
        );
        for j in 2..ROWS - 1 {
            assert!(
                (sample(59, j) - sample(59, j - 1)).abs() < 22,
                "frequency color should change continuously"
            );
        }
    }

    #[test]
    fn steep_and_reverse_views_remain_solid_and_pick_the_same_surface_in_both_styles() {
        let mut a = Surface::new(16_000.);
        for i in 0..340 {
            a.push(Column {
                bands: std::array::from_fn(|j| [-16. - ((i + j / 4) % 17) as f32 * 2.5; 2]),
                power: [0.01; 2],
            });
        }
        let (w, h) = (396, 228);
        for yaw in [1.31, std::f32::consts::FRAC_PI_2, 2.52, -0.52] {
            let camera = Camera {
                yaw,
                ..Camera::default()
            };
            let crest = Raster::draw(camera, w, h, &a, 340, false, 0);
            let shaded = Raster::draw(camera, w, h, &a, 340, true, 0);
            assert!(crest.pixels != shaded.pixels);
            assert!(crest.z_buffer == shaded.z_buffer);
            // At a fixed screen x the orthographic projection of a
            // continuous surface occupies one unbroken vertical span.
            for x in 0..w {
                let mut hits = (0..h).filter(|&y| crest.pick(x, y).is_some());
                if let Some(first) = hits.next() {
                    for (expected, actual) in (first + 1..).zip(hits) {
                        assert_eq!(expected, actual, "gap in column {x} at yaw {yaw}");
                    }
                }
            }
        }
    }

    #[test]
    fn reset_and_orbit_fit_the_entire_weighted_range() {
        assert!((Camera::default().yaw + 0.52).abs() < 0.0001);
        for yaw in [-0.52, 0., 1.31, std::f32::consts::FRAC_PI_2, 2.52, 3.8] {
            for pitch in [0.16, 0.92, 1.4] {
                let p = Projection::new(
                    Camera {
                        yaw,
                        pitch,
                        ..Camera::default()
                    },
                    800,
                    500,
                );
                for x in [0., 1.] {
                    for y in [0., 1.] {
                        for z in [0., 1.05] {
                            let [x, y, _] = p.project(x, y, z);
                            assert!((0.0..800.).contains(&x) && (0.0..500.).contains(&y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn axis_labels_clear_the_surface_as_the_camera_turns() {
        let mut a = Surface::new(16_000.);
        for _ in 0..170 {
            a.push(Column {
                bands: [[-16.; 2]; BANDS],
                power: [0.02; 2],
            });
        }
        let (w, h) = (662, 390);
        for yaw in [-0.52, -0.0, 0.0, 1.31, 2.52, 3.8] {
            let camera = Camera {
                yaw,
                ..Camera::default()
            };
            let r = Raster::draw(camera, w, h, &a, 170, false, 0);
            for axis in [Axis::Frequency, Axis::Time] {
                for step in 0..=8 {
                    let (left, top) = r.label(axis, step as f32 / 8., w as f32, h as f32);
                    for y in top as usize..(top + 12.) as usize {
                        for x in left as usize..(left + 38.) as usize {
                            assert!(
                                r.pick(x, y).is_none(),
                                "label on the surface at {x},{y} yaw {yaw}"
                            );
                        }
                    }
                }
            }
        }
    }
}
