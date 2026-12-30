//! An oblique wireframe with one cross section per position along the body.
//! Displacement is a slow visualization of the model's strike response,
//! independent of the realtime resonator and of transport state.
use super::{Settings, alloy};
use gpui::{Bounds, Hsla, PathBuilder, Pixels, Window, fill, point, px, rgb, size};
use std::f32::consts::{PI, TAU};

const COLUMNS: usize = 32;
const ROWS: usize = 8;

pub(super) fn field_bounds(b: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        b.origin + point(px(11.), px(6.)),
        size(b.size.width - px(17.), b.size.height - px(17.)),
    )
}

// u follows the length of the body. v runs from the far edge to the front.
// The final projection is shared by the wireframe and both rim outlines.
fn project(p: &Settings, u: f32, v: f32, displacement: f32) -> (f32, f32) {
    let a = 2. * u - 1.;
    let b = 2. * v - 1.;
    let (x, depth, height) = match p.body {
        0 => (a, b * 0.52, displacement),
        1 => {
            let neck = (1. - a * a) * (0.35 + 0.35 * p.geometry);
            (a, b * (0.78 - neck), displacement - 0.18 * neck)
        }
        2 => (a, 0.12 * b, displacement * (1. - b.abs() * 0.55)),
        3 => (
            a * (1. - 0.5 * b * b).sqrt(),
            b * (1. - 0.5 * a * a).sqrt(),
            displacement * (1. - b * b),
        ),
        4 => (
            a,
            b * (0.5 + 0.5 * p.geometry),
            displacement * (PI * v).sin(),
        ),
        _ => {
            let radius = (0.46 + 0.36 * p.material)
                * if p.body == 6 {
                    0.64 + 0.75 * p.geometry * u.powi(3)
                } else {
                    1.
                };
            let (y, z) = (TAU * v).sin_cos();
            (a, y * radius, z * radius * 0.73 + displacement)
        }
    };
    (
        0.5 + 0.397 * x - 0.074 * depth,
        0.5 - 0.115 * x + 0.24 * depth - height * 0.29,
    )
}

fn response_time(p: &Settings, elapsed: Option<f32>) -> Option<f32> {
    elapsed.filter(|t| *t < (p.decay * 1.25).clamp(0.35, 2.4))
}

fn response(p: &Settings, rate: u32, time: Option<f32>) -> ([f32; COLUMNS + 1], f32) {
    let phase = time.unwrap_or(0.);
    let frame = time.map_or(rate / 60, |t| (t * rate as f32) as u32);
    let mut wave = [0_f32; COLUMNS + 1];
    let mut sympathetic = 0_f32;
    for (i, response) in alloy::strike_response(p, rate, frame).enumerate() {
        let n = 1. + i as f32;
        // Show the families of nodes at a legible rate. Actual amplitudes
        // include the hit, pickup, tuning, decay and exchange between bodies.
        let amplitude = response.primary / 0.026 * (phase * TAU * (2. + n.sqrt())).cos();
        sympathetic += response.secondary;
        for (k, y) in wave.iter_mut().enumerate() {
            *y += amplitude * (PI * n * k as f32 / COLUMNS as f32).sin();
        }
    }
    let nodes = wave.map(|d| d.tanh() * 0.54);

    (nodes, sympathetic)
}

pub(super) fn paint(
    window: &mut Window,
    b: Bounds<Pixels>,
    p: &Settings,
    rate: u32,
    elapsed: Option<f32>,
    hit: u32,
    listen: u32,
) {
    let field = field_bounds(b);
    if field.size.width <= px(0.) || field.size.height <= px(0.) {
        return;
    }
    let at = |x: f32, y: f32| {
        point(
            field.left() + field.size.width * x,
            field.top() + field.size.height * y,
        )
    };
    let primary = Hsla::from(rgb(hit));
    let secondary = Hsla::from(rgb(listen));
    let time = response_time(p, elapsed);
    if time.is_some() {
        window.request_animation_frame();
    }
    let (nodes, sympathetic) = response(p, rate, time);
    let pos = |i: usize, j: usize| {
        let (x, y) = project(
            p,
            i as f32 / COLUMNS as f32,
            j as f32 / ROWS as f32,
            nodes[i],
        );
        at(x, y)
    };
    // Tint the top and the front face separately. A pipe has a closed
    // left end, while a tube is open on both sides.
    let mut top = PathBuilder::fill();
    let (back, front) = if p.body >= 5 {
        (0, ROWS / 2)
    } else {
        (0, ROWS)
    };
    top.move_to(pos(0, back));
    for i in 1..=COLUMNS {
        top.line_to(pos(i, back));
    }
    for i in (0..=COLUMNS).rev() {
        top.line_to(pos(i, front));
    }
    top.close();
    if let Ok(path) = top.build() {
        window.paint_path(path, primary.opacity(0.13));
    }
    if p.body <= 1 || p.body == 4 {
        let mut face = PathBuilder::fill();
        face.move_to(pos(0, front));
        for i in 1..=COLUMNS {
            face.line_to(pos(i, front));
        }
        for i in (0..=COLUMNS).rev() {
            let t = PI * i as f32 / COLUMNS as f32;
            let thickness = match p.body {
                0 => 5.,
                1 => 8. - 5.5 * t.sin().powi(2),
                _ => 2.,
            };
            face.line_to(pos(i, front) + point(px(0.), px(thickness)));
        }
        face.close();
        if let Ok(path) = face.build() {
            window.paint_path(path, primary.opacity(0.36));
        }
    } else if p.body == 5 {
        let mut cap = PathBuilder::fill();
        cap.move_to(pos(0, 0));
        for j in 1..=ROWS {
            cap.line_to(pos(0, j));
        }
        cap.close();
        if let Ok(path) = cap.build() {
            window.paint_path(path, primary.opacity(0.5));
        }
    }
    let mut mesh = PathBuilder::stroke(px(0.7));
    let mut rim = PathBuilder::stroke(px(1.35));
    for j in 0..=ROWS {
        let path = if j == 0 || j == ROWS || (p.body == 2 && j == ROWS / 2) {
            &mut rim
        } else {
            &mut mesh
        };
        path.move_to(pos(0, j));
        for i in 1..=COLUMNS {
            path.line_to(pos(i, j));
        }
    }
    for i in (0..=COLUMNS).step_by(2) {
        let path = if i == 0 || i == COLUMNS {
            &mut rim
        } else {
            &mut mesh
        };
        path.move_to(pos(i, 0));
        for j in 1..=ROWS {
            path.line_to(pos(i, j));
        }
    }
    if let Ok(path) = mesh.build() {
        window.paint_path(path, primary.opacity(0.35));
    }
    if let Ok(path) = rim.build() {
        window.paint_path(path, primary.opacity(0.85));
    }
    if sympathetic > 0. {
        let mut glow = PathBuilder::stroke(px(2.));
        glow.move_to(pos(0, ROWS / 2));
        for i in 1..=COLUMNS {
            glow.line_to(pos(i, ROWS / 2));
        }
        if let Ok(path) = glow.build() {
            window.paint_path(
                path,
                secondary.opacity((sympathetic / 0.015).sqrt().min(1.)),
            );
        }
    }

    let cursor = at(p.strike, 1. - p.pickup);
    window.paint_quad(fill(
        Bounds::new(
            point(cursor.x, field.top()),
            size(px(1.), field.size.height),
        ),
        primary.opacity(0.65),
    ));
    window.paint_quad(fill(
        Bounds::new(
            point(field.left(), cursor.y),
            size(field.size.width, px(1.)),
        ),
        secondary.opacity(0.65),
    ));
    let hit_tab = Bounds::new(
        point(cursor.x - px(5.), field.bottom() + px(2.)),
        size(px(10.), px(5.)),
    );
    let listen_tab = Bounds::new(
        point(field.left() - px(7.), cursor.y - px(5.)),
        size(px(5.), px(10.)),
    );
    window.paint_quad(fill(hit_tab, primary).corner_radii(px(2.)));
    window.paint_quad(fill(listen_tab, secondary).corner_radii(px(2.)));
    let ring = Bounds::new(cursor - point(px(5.), px(5.)), size(px(10.), px(10.)));
    window.paint_quad(
        fill(ring, secondary)
            .corner_radii(px(5.))
            .border_widths(px(2.))
            .border_color(primary),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seven_resonators_have_distinct_projections_and_bounded_ring_out() {
        let mut silhouettes = Vec::new();
        for body in 0..7 {
            let p = Settings {
                body,
                quality: 2,
                decay: 0.35,
                coupling: 0.6,
                ..Settings::default()
            };
            let (onset, other) = response(&p, 44_100, Some(0.02));
            let (late, _) = response(&p, 44_100, Some(0.35));
            let energy = |values: &[f32]| values.iter().map(|x| x * x).sum::<f32>();
            assert!(other > 0. && energy(&onset) > energy(&late));
            assert!(response_time(&p, Some(0.1)).is_some());
            assert!(response_time(&p, Some(0.5)).is_none());
            assert!(response_time(&p, None).is_none());
            let mut profile = Vec::new();
            for (i, &height) in onset.iter().enumerate() {
                let x = i as f32 / COLUMNS as f32;
                for j in 0..=ROWS {
                    let y = j as f32 / ROWS as f32;
                    let (u, v) = project(&p, x, y, height);
                    assert!((0.0..=1.).contains(&u) && (0.0..=1.).contains(&v));
                    profile.push(project(&p, x, y, 0.));
                }
            }
            assert!(!silhouettes.contains(&profile));
            silhouettes.push(profile);
        }
    }

    #[test]
    fn projected_strike_follows_both_positions_and_the_second_body() {
        let p = Settings {
            coupling: 0.,
            ..Settings::default()
        };
        let (base, other) = response(&p, 48_000, None);
        assert_eq!(other, 0.);
        for changed in [Settings { strike: 0.1, ..p }, Settings { pickup: 0.9, ..p }] {
            assert_ne!(base, response(&changed, 48_000, None).0);
        }
        assert!(response(&Settings { coupling: 0.5, ..p }, 48_000, None).1 > 0.);
    }
}
