//! Signed depths are stored in basis points. The runtime compiles nonzero
//! cells once in row order, so feedback has a deterministic one-frame delay.
pub const TARGETS: [&str; 25] = [
    "fine",
    "pitch",
    "pitch steps",
    "macro 1",
    "macro 2",
    "cutoff",
    "filter 1",
    "filter 2",
    "lfo 1 rate",
    "lfo shape",
    "lfo width",
    "fx 1",
    "fx 2",
    "lfo 2 rate",
    "attack",
    "decay",
    "release",
    "sustain",
    "mod attack",
    "mod decay",
    "mod release",
    "mod sustain",
    "tone",
    "pan",
    "level",
];
pub const SOURCES: [&str; 19] = [
    "amp",
    "mod",
    "lfo 1",
    "fx",
    "lfo 2",
    "spread",
    "velocity",
    "key",
    "bend",
    "press",
    "wheel",
    "random",
    "note bend",
    "slide",
    "other amp",
    "other mod",
    "other lfo 1",
    "other fx",
    "other lfo 2",
];
pub const ROWS: usize = TARGETS.len();
pub const COLS: usize = SOURCES.len();
#[derive(Clone, Copy, PartialEq, Default)]
#[repr(transparent)]
pub struct Matrix(pub(super) [[[i16; COLS]; ROWS]; 2]);
impl Matrix {
    pub fn depth(&self, side: usize, row: usize, col: usize) -> Option<f64> {
        Some(f64::from(*self.0.get(side)?.get(row)?.get(col)?) / 10000.)
    }
    pub fn set(&mut self, side: usize, row: usize, col: usize, depth: f64) -> bool {
        if !(-1.0..=1.0).contains(&depth) {
            return false;
        }
        let Some(cell) = self
            .0
            .get_mut(side)
            .and_then(|s| s.get_mut(row))
            .and_then(|r| r.get_mut(col))
        else {
            return false;
        };
        *cell = (depth * 10000.).round() as i16;
        true
    }
    pub fn copy_to_other(&mut self, from: usize) {
        if from < 2 {
            self.0[1 - from] = self.0[from];
        }
    }
    pub fn clear(&mut self, side: usize) {
        if let Some(bank) = self.0.get_mut(side) {
            *bank = [[0; COLS]; ROWS];
        }
    }
}
#[derive(Clone, Copy, Default)]
struct Cell {
    row: u8,
    col: u8,
    depth: i16,
}
#[derive(Clone)]
pub(super) struct Routes {
    cells: [Cell; ROWS * COLS],
    len: usize,
}
impl Routes {
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub(super) fn compile(matrix: &Matrix, side: usize) -> Self {
        let mut routes = Self {
            cells: [Cell::default(); ROWS * COLS],
            len: 0,
        };
        for (row, depths) in matrix.0[side].iter().enumerate() {
            for (col, &depth) in depths.iter().enumerate() {
                if depth != 0 {
                    routes.cells[routes.len] = Cell {
                        row: row as u8,
                        col: col as u8,
                        depth,
                    };
                    routes.len += 1;
                }
            }
        }
        routes
    }
    pub(super) fn apply(&self, sources: [f64; COLS]) -> [f64; ROWS] {
        let mut out = [0.; ROWS];
        for cell in &self.cells[..self.len] {
            out[cell.row as usize] += sources[cell.col as usize] * f64::from(cell.depth) / 10000.;
        }
        out
    }
}
use super::{Model, voices::Layer};
fn time(frames: u32, amount: f64, rate: u32) -> u32 {
    if amount == 0. {
        return frames;
    }
    ((frames as f64 * (4. * amount.clamp(-1., 1.)).exp2()).round() as u32)
        .min(rate.saturating_mul(20))
}
pub(super) fn modulate(l: &mut Layer, d: [f64; ROWS], rate: u32) {
    l.cents += 100. * d[0] + 4800. * d[1];
    l.transpose = l.transpose.saturating_add((48. * d[2]).round() as i16);
    l.shape = (l.shape + d[3]).clamp(0., 1.);
    let value = match &mut l.model {
        Model::Shape { width } => width,
        Model::Dual { detune } => detune,
        Model::Macro { amount, .. } => amount,
    };
    *value = (*value + d[4]).clamp(0., 1.);
    if d[5] != 0. {
        l.filter.hz = (l.filter.hz * (10. * d[5]).exp2()).clamp(20., 20000.);
    }
    l.filter.a = (l.filter.a + d[6]).clamp(0., 1.);
    l.filter.b = (l.filter.b + d[7]).clamp(0., 1.);
    let m = &mut l.motion;
    for (lfo, amount) in m.lfos.iter_mut().zip([d[8], d[13]]) {
        if amount != 0. {
            let factor = (5. * amount.clamp(-1., 1.)).exp2();
            lfo.hz /= factor;
            lfo.beats *= factor;
        }
    }
    for i in 0..2 {
        m.macros[i] = (m.macros[i] + d[9 + i]).clamp(0., 1.);
        m.fx[i].1 = (m.fx[i].1 + d[11 + i]).clamp(0., 1.);
    }
    l.attack = time(l.attack, d[14], rate);
    m.amp.decay = time(m.amp.decay, d[15], rate);
    l.release = time(l.release, d[16], rate);
    m.amp.sustain = (m.amp.sustain + d[17]).clamp(0., 1.);
    m.attack = time(m.attack, d[18], rate);
    m.modulation.decay = time(m.modulation.decay, d[19], rate);
    m.release = time(m.release, d[20], rate);
    m.modulation.sustain = (m.modulation.sustain + d[21]).clamp(-1., 1.);
    l.tone = (l.tone + d[22]).clamp(-1., 1.);
    l.pan = (l.pan + d[23]).clamp(-1., 1.);
    l.level *= (1. + d[24]).clamp(0., 2.);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_cells_are_independent_across_both_layers() {
        let mut matrix = Matrix::default();
        for side in 0..2 {
            for row in 0..ROWS {
                for col in 0..COLS {
                    matrix.0[side][row][col] = if side == 0 { -5000 } else { 7500 };
                    let mut input = [0.; COLS];
                    input[col] = 0.5;
                    let delta = Routes::compile(&matrix, side).apply(input);
                    assert_eq!(delta[row], if side == 0 { -0.25 } else { 0.375 });
                    matrix.0[side][row][col] = 0;
                    assert_eq!(Routes::compile(&matrix, side).apply(input), [0.; ROWS]);
                }
            }
        }
    }
}
