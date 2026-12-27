//! The height and frequency transforms are visual weights, not loudness units.
use super::analysis::{BANDS, Column};
use super::highlights::Activity;
use std::collections::VecDeque;

pub(super) const ROWS: usize = 36;
pub(super) const LIMIT: usize = 510;

fn log_position(hz: f32) -> f32 {
    (hz / 25.0).ln() / 640.0_f32.ln()
}

pub(super) fn depth(hz: f32) -> f32 {
    let u = log_position(hz);
    if u < 0.385 {
        u * 0.47 / 0.385
    } else if u < 0.745 {
        0.47 + (u - 0.385) * 0.35 / 0.36
    } else {
        0.82 + (u - 0.745) * 0.18 / 0.255
    }
}

pub(super) fn frequency(y: f32) -> f32 {
    let u = if y < 0.47 {
        y * 0.385 / 0.47
    } else if y < 0.82 {
        0.385 + (y - 0.47) * 0.36 / 0.35
    } else {
        0.745 + (y - 0.82) * 0.255 / 0.18
    };
    25.0 * 640.0_f32.powf(u)
}

fn height(db: f32, hz: f32, detail: f32) -> f32 {
    let level = ((db + 76.) / 63.).clamp(0., 1.).powf(1.25);
    let weight = 1.05 - 0.85 * log_position(hz).powf(1.35);
    level * weight * if hz >= 3000. { detail } else { 1. }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Focus {
    #[default]
    All,
    Sub,
    Body,
    Mids,
    Highs,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Mapping {
    pub upper: f32,
    pub focus: Focus,
    pub mono: bool,
    pub gain: f32,
    pub detail: f32,
}

impl Mapping {
    pub fn range(self) -> (f32, f32) {
        match self.focus {
            Focus::All => (25., self.upper),
            Focus::Sub => (25., 80.),
            Focus::Body => (80., 300.),
            Focus::Mids => (300., 3000.),
            Focus::Highs => (3000., self.upper),
        }
    }

    pub fn frequency(self, y: f32) -> f32 {
        let (lo, hi) = self.range();
        let start = depth(lo);
        frequency(start + y * (depth(hi) - start)).clamp(lo, hi)
    }

    pub fn position(self, hz: f32) -> Option<f32> {
        let (lo, hi) = self.range();
        let start = depth(lo);
        (lo..=hi)
            .contains(&hz)
            .then(|| (depth(hz) - start) / (depth(hi) - start))
    }

    fn coordinate(self, hz: f32) -> f32 {
        log_position(hz) / log_position(self.upper) * BANDS as f32 - 0.5
    }

    // Only use centers inside the selected range. At its edges, extend
    // the last available sample instead of leaking in the neighboring band.
    fn bins(self) -> std::ops::Range<usize> {
        let (lo, hi) = self.range();
        let first = (self.coordinate(lo).ceil() as usize).min(BANDS - 1);
        let end = (self.coordinate(hi).ceil() as usize).clamp(first + 1, BANDS);
        first..end
    }

    fn index(self, hz: f32) -> f32 {
        let bins = self.bins();
        self.coordinate(hz)
            .clamp(bins.start as f32, (bins.end - 1) as f32)
    }

    fn heights(self, column: &Column) -> [f32; ROWS + 1] {
        let signal = usize::from(self.mono);
        std::array::from_fn(|j| {
            let hz = self.frequency(j as f32 / ROWS as f32);
            let x = self.index(hz);
            let k = x as usize;
            let a = column.bands[k][signal];
            let b = column.bands[(k + 1).min(BANDS - 1)][signal];
            height(a + (b - a) * x.fract() + self.gain, hz, self.detail)
        })
    }
}

#[derive(Clone)]
pub(super) struct Slice {
    pub raw: Column,
    pub z: [f32; ROWS + 1],
    pub activity: Activity,
}

#[derive(Clone)]
pub(super) struct Surface {
    pub columns: VecDeque<Slice>,
    pub mapping: Mapping,
    pub colors: Vec<(u64, u32)>,
    pub spotlight: Option<u64>,
}

impl Surface {
    pub fn new(upper: f32) -> Self {
        Self {
            columns: VecDeque::new(),
            colors: Vec::new(),
            spotlight: None,
            mapping: Mapping {
                upper,
                focus: Focus::All,
                mono: false,
                gain: 0.,
                detail: 1.,
            },
        }
    }

    pub fn push(&mut self, raw: Column) {
        self.push_mix(raw, Activity::default());
    }

    pub fn push_mix(&mut self, raw: Column, activity: Activity) {
        if self.columns.len() == LIMIT {
            self.columns.pop_front();
        }
        let z = self.mapping.heights(&raw);
        self.columns.push_back(Slice { raw, z, activity });
    }

    pub fn band(&self, y: f32) -> usize {
        self.mapping
            .index(self.mapping.frequency(y.clamp(0., 1.)))
            .round() as usize
    }

    pub fn track_at(&self, x: f32, y: f32, count: usize) -> Option<u64> {
        if self.colors.is_empty() {
            return None;
        }
        let t = (x.clamp(0., 1.) * (count - 1) as f32).round() as usize;
        let idx = (self.columns.len() + t).checked_sub(count)?;
        let (id, _) = self
            .columns
            .get(idx)?
            .activity
            .at(self.band(y), self.spotlight)?;
        Some(id)
    }

    /// Rebuild older slices only when the user changes a display parameter.
    pub fn remap(&mut self, mapping: Mapping) {
        if self.mapping != mapping {
            self.mapping = mapping;
            for slice in &mut self.columns {
                slice.z = mapping.heights(&slice.raw);
            }
        }
    }

    pub fn match_gain(&self, count: usize) -> Option<f32> {
        let n = self.columns.len().min(count);
        if n < 50 {
            return None;
        }
        let power = self
            .columns
            .iter()
            .rev()
            .take(n)
            .map(|s| s.raw.power[usize::from(self.mapping.mono)])
            .sum::<f64>()
            / n as f64;
        (power.is_finite() && power > 1e-12).then(|| -15.0 - 10.0 * power.log10() as f32)
    }

    /// Relative band energy over this history, independent of display
    /// trim and high-frequency detail. Only differences across panes are
    /// meaningful, since neighboring filter responses overlap.
    pub fn balance(&self, count: usize) -> Option<f32> {
        if self.mapping.focus == Focus::All {
            return None;
        }
        let gain = self.match_gain(count)?;
        let bins = self.mapping.bins();
        let signal = usize::from(self.mapping.mono);
        let n = self.columns.len().min(count);
        let energy = self
            .columns
            .iter()
            .rev()
            .take(n)
            .flat_map(|s| &s.raw.bands[bins.clone()])
            .map(|band| 10.0_f64.powf(f64::from(band[signal]) / 10.0))
            .sum::<f64>()
            / n as f64;
        (energy.is_finite() && energy > 1e-12).then(|| 10.0 * energy.log10() as f32 + gain)
    }

    /// Snap the pick to a real, untrimmed observation. Blank leading history
    /// has no observation and must never report a fictitious silent band.
    pub fn read(&self, x: f32, y: f32, count: usize) -> Option<(usize, f32, f32)> {
        let t = (x.clamp(0., 1.) * (count - 1) as f32).round() as usize;
        let idx = (self.columns.len() + t).checked_sub(count)?;
        let hz = self.mapping.frequency(y.clamp(0., 1.));
        let k = self.mapping.index(hz).round() as usize;
        let center = 25. * (self.mapping.upper / 25.).powf((k as f32 + 0.5) / BANDS as f32);
        Some((
            t,
            center,
            self.columns.get(idx)?.raw.bands[k][usize::from(self.mapping.mono)],
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_uses_only_in_range_measurements_for_height_and_pick() {
        for upper in [3800., 16000.] {
            for (focus, lo, hi) in [
                (Focus::Sub, 25., 80.),
                (Focus::Body, 80., 300.),
                (Focus::Mids, 300., 3000.),
                (Focus::Highs, 3000., upper),
            ] {
                let mut s = Surface::new(upper);
                s.remap(Mapping { focus, ..s.mapping });
                let mut column = Column {
                    bands: [[-140.; 2]; BANDS],
                    power: [1.; 2],
                };
                for (k, values) in column.bands.iter_mut().enumerate() {
                    let hz = 25. * (upper / 25.).powf((k as f32 + 0.5) / BANDS as f32);
                    *values = if (lo..hi).contains(&hz) {
                        [-40.; 2]
                    } else {
                        [-4.; 2]
                    };
                }
                s.push(column);
                for i in 0..=ROWS {
                    let y = i as f32 / ROWS as f32;
                    let (_, hz, db) = s.read(1., y, 340).unwrap();
                    assert!((lo..hi).contains(&hz));
                    assert_eq!(db, -40.);
                    assert!(
                        (s.columns[0].z[i] - height(-40., s.mapping.frequency(y), 1.)).abs()
                            < 0.00001
                    );
                    assert!(
                        (s.mapping.position(s.mapping.frequency(y)).unwrap() - y).abs() < 0.0001
                    );
                }
            }
        }
    }

    #[test]
    fn balance_uses_only_the_visible_history_and_cancels_broadband_gain() {
        let mut s = Surface::new(16_000.);
        s.remap(Mapping {
            focus: Focus::Sub,
            ..s.mapping
        });
        let block = |s: &mut Surface, gain: f32, bass: f32| {
            let mut bands = [[-60. + gain, -140.]; BANDS];
            for v in &mut bands[..5] {
                v[0] = bass + gain;
            }
            for _ in 0..170 {
                s.push(Column {
                    bands,
                    power: [10.0_f64.powf(f64::from(gain) / 10.), 0.],
                });
            }
        };
        assert_eq!(s.balance(170), None);
        block(&mut s, 0., -27.);
        let first = s.balance(170).unwrap();
        block(&mut s, 6., -27.);
        assert!((s.balance(170).unwrap() - first).abs() < 0.001);
        block(&mut s, 0., -30.);
        s.remap(Mapping {
            gain: 11.,
            ..s.mapping
        });
        assert!((s.balance(170).unwrap() - first + 3.).abs() < 0.001);
        s.remap(Mapping {
            mono: true,
            ..s.mapping
        });
        assert_eq!(s.balance(170), None);
    }
    #[test]
    fn weighted_axis_and_common_db_scale_preserve_measurements() {
        for hz in [25., 80., 300., 1000., 3000., 8000., 16000.] {
            assert!((frequency(depth(hz)) / hz - 1.0).abs() < 0.00001);
        }
        assert!((depth(300.) - 0.47).abs() < 0.002);
        assert!((depth(3000.) - 0.82).abs() < 0.01);
        assert!(depth(80.) - depth(40.) > depth(12_000.) - depth(6000.));
        assert_eq!(height(-76., 25., 1.), 0.);
        assert!((height(-13., 25., 1.) - 1.05).abs() < 1e-6);
        assert!((height(-13., 16000., 1.) - 0.2).abs() < 1e-6);
        assert!(height(-30., 60., 1.) > height(-30., 8000., 1.));
        assert_eq!(height(-30., 3000., 0.), 0.);
        assert_eq!(height(-30., 2999., 0.), height(-30., 2999., 2.));
    }

    #[test]
    fn matching_is_a_single_held_gain_and_picking_reads_unweighted_samples() {
        let mut surface = Surface::new(16_000.);
        let column = Column {
            bands: [[-25., -140.]; BANDS],
            power: [0.01, 0.],
        };
        assert!(surface.match_gain(340).is_none());
        for _ in 0..600 {
            surface.push(column.clone());
        }
        assert_eq!(surface.columns.len(), LIMIT);
        let gain = surface.match_gain(340).unwrap();
        assert!((gain - 5.).abs() < 0.0001);
        let before = surface.columns[0].z;
        surface.remap(Mapping {
            gain,
            detail: 0.,
            ..surface.mapping
        });
        assert!(surface.columns[0].z[0] > before[0]);
        assert_eq!(surface.columns[0].z[ROWS], 0.);
        assert_eq!(surface.read(1., 1., 340).unwrap().2, -25.);
        surface.push(Column {
            power: [1., 0.],
            ..column.clone()
        });
        assert_eq!(surface.mapping.gain, gain);
        assert_eq!(surface.columns[0].raw, column);
        surface.remap(Mapping {
            mono: true,
            ..surface.mapping
        });
        assert!(surface.match_gain(340).is_none());
        assert_eq!(surface.read(0., 0., 340).unwrap().2, -140.);
    }
}
