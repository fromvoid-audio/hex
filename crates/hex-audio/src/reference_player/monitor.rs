use hex_dsp::BiquadCoefficients;
use hex_engine::{Frame, Invalid};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

type Sections = [BiquadCoefficients; 4];

/// Temporary listening filter shared by the project mix and reference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorBand {
    #[default]
    Full,
    Sub,
    Low,
    Mid,
    Presence,
    High,
}

impl MonitorBand {
    pub(super) const ALL: [Self; 6] = [
        Self::Full,
        Self::Sub,
        Self::Low,
        Self::Mid,
        Self::Presence,
        Self::High,
    ];

    fn bit(self) -> u8 {
        if self == Self::Full {
            0
        } else {
            1 << (self as u8 - 1)
        }
    }

    pub fn response_db(self, rate: u32) -> impl Fn(f64) -> f32 {
        MonitorSelection::from(self).response_db(rate)
    }
}

/// Five buttons can form at most three separated runs (sub + mid + high).
const MAX_RUNS: usize = 3;
const EDGES: [u16; 6] = [0, 60, 250, 2000, 6000, 0];

/// Selected presets and the two draggable outside cutoffs, packed together
/// for atomic publication. Zero denotes an open edge or an empty (bypass) mask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonitorSelection {
    mask: u8,
    low: u16,
    high: u16,
}

impl From<MonitorBand> for MonitorSelection {
    fn from(band: MonitorBand) -> Self {
        Self::presets(band.bit())
    }
}

impl MonitorSelection {
    fn presets(mask: u8) -> Self {
        if mask == 0 {
            return Self::default();
        }
        Self {
            mask,
            low: EDGES[mask.trailing_zeros() as usize],
            high: EDGES[(u8::BITS - mask.leading_zeros()) as usize],
        }
    }

    pub fn contains(self, band: MonitorBand) -> bool {
        if band == MonitorBand::Full {
            self.mask == 0
        } else {
            self.mask & band.bit() != 0
        }
    }

    /// Clicking a modified preset restores the selected cutoffs before bypass.
    pub fn toggle(self, band: MonitorBand) -> Self {
        if band == MonitorBand::Full {
            return Self::default();
        }
        if self.contains(band) && self.modified() {
            return Self::presets(self.mask);
        }
        Self::presets(self.mask ^ band.bit())
    }

    pub fn new(band: MonitorBand, low: Option<u16>, high: Option<u16>) -> Result<Self, Invalid> {
        Self::from(band).with_cutoffs(low, high)
    }

    pub fn with_cutoffs(self, low: Option<u16>, high: Option<u16>) -> Result<Self, Invalid> {
        let selection = Self {
            mask: self.mask,
            low: low.unwrap_or_default(),
            high: high.unwrap_or_default(),
        };
        if self.mask == 0
            || low.is_some_and(|hz| hz < 20)
            || high.is_some_and(|hz| !(21..=20000).contains(&hz))
            || selection
                .ranges()
                .any(|(lo, hi)| lo.unwrap_or(20) >= hi.unwrap_or(20000))
        {
            return Err(Invalid("invalid listening range"));
        }
        Ok(selection)
    }

    /// Lowest selected preset, or Full when bypassed. Use contains for button state.
    pub fn band(self) -> MonitorBand {
        if self.mask == 0 {
            MonitorBand::Full
        } else {
            MonitorBand::ALL[self.mask.trailing_zeros() as usize + 1]
        }
    }

    pub fn modified(self) -> bool {
        self != Self::presets(self.mask)
    }

    pub fn cutoffs_hz(self) -> (Option<u16>, Option<u16>) {
        (
            (self.low != 0).then_some(self.low),
            (self.high != 0).then_some(self.high),
        )
    }

    /// Ordered audible ranges. Merge neighboring bands before designing filters
    /// so there is no crossover at a shared boundary.
    pub fn ranges(self) -> impl Iterator<Item = (Option<u16>, Option<u16>)> {
        let mut remaining = self.mask;
        std::iter::from_fn(move || {
            if remaining == 0 {
                return None;
            }
            let start = remaining.trailing_zeros();
            let end = start + (remaining >> start).trailing_ones();
            let low = if remaining == self.mask {
                self.low
            } else {
                EDGES[start as usize]
            };
            remaining &= u8::MAX << end;
            let high = if remaining == 0 {
                self.high
            } else {
                EDGES[end as usize]
            };
            Some(((low != 0).then_some(low), (high != 0).then_some(high)))
        })
    }

    fn banks(self, rate: f64) -> impl Iterator<Item = Sections> {
        self.ranges()
            .map(move |(low, high)| Self::sections(low, high, rate))
    }

    /// Sum complex responses just as the monitor sums parallel sample paths.
    pub fn response_db(self, rate: u32) -> impl Fn(f64) -> f32 {
        let rate = f64::from(rate);
        let banks: Vec<_> = self.banks(rate).collect();
        move |hz| {
            if banks.is_empty() {
                return 0.;
            }
            if !hz.is_finite() || hz < 0. || hz > rate * 0.5 || rate == 0. {
                return -160.;
            }
            let omega = std::f64::consts::TAU * hz / rate;
            let (s, c) = omega.sin_cos();
            let (s2, c2) = (2. * omega).sin_cos();
            let mut sum = (0., 0.);
            for bank in &banks {
                let mut gain = (1., 0.);
                for b in bank {
                    let nr = b.b0 + b.b1 * c + b.b2 * c2;
                    let ni = -b.b1 * s - b.b2 * s2;
                    let dr = 1. + b.a1 * c + b.a2 * c2;
                    let di = -b.a1 * s - b.a2 * s2;
                    let norm = dr * dr + di * di;
                    let re = (nr * dr + ni * di) / norm;
                    let im = (ni * dr - nr * di) / norm;
                    gain = (gain.0 * re - gain.1 * im, gain.0 * im + gain.1 * re);
                }
                sum.0 += gain.0;
                sum.1 += gain.1;
            }
            (20. * sum.0.hypot(sum.1).max(1e-8).log10()) as f32
        }
    }

    fn sections(low: Option<u16>, high: Option<u16>, rate: f64) -> Sections {
        let (low, high) = (low.map(f64::from), high.map(f64::from));
        let mut sections = [BiquadCoefficients::IDENTITY; 4];
        // Fourth-order Butterworth at each edge. At low device rates an upper
        // edge beyond Nyquist is redundant, a lower edge there has no passband.
        let mute = BiquadCoefficients {
            b0: 0.0,
            ..BiquadCoefficients::IDENTITY
        };
        for (i, q) in [0.541_196_100_146_197, 1.306_562_964_876_377]
            .into_iter()
            .enumerate()
        {
            if let Some(hz) = low {
                sections[i] = BiquadCoefficients::high_pass(hz, rate, q).unwrap_or(mute);
            }
            if let Some(hz) = high.filter(|hz| *hz < rate * 0.5) {
                sections[i + 2] = BiquadCoefficients::low_pass(hz, rate, q).unwrap_or(mute);
            }
        }
        sections
    }
}

/// One coalescing slot. Control designs coefficients before publication. The
/// callback makes one bounded attempt per block, keeping its current path on
/// overlap. Sequential consistency orders all payload words between epochs.
#[derive(Default)]
pub(super) struct Mailbox {
    epoch: AtomicU64,
    key: AtomicU64,
    coefficients: [[[AtomicU64; 5]; 4]; MAX_RUNS],
}

impl Mailbox {
    pub(super) fn publish(&self, selection: MonitorSelection, rate: u32) -> Result<(), Invalid> {
        let mut banks = selection.banks(f64::from(rate));
        let prepared: [_; MAX_RUNS] = std::array::from_fn(|_| banks.next());
        let epoch = self.epoch.load(SeqCst);
        if epoch & 1 != 0
            || self
                .epoch
                .compare_exchange(epoch, epoch.wrapping_add(1), SeqCst, SeqCst)
                .is_err()
        {
            return Err(Invalid("listening filter update in progress"));
        }
        for (bank, sections) in self.coefficients.iter().zip(prepared.into_iter().flatten()) {
            for (row, c) in bank.iter().zip(sections) {
                for (slot, value) in row.iter().zip([c.b0, c.b1, c.b2, c.a1, c.a2]) {
                    slot.store(value.to_bits(), SeqCst);
                }
            }
        }
        self.key.store(
            u64::from(selection.mask) << 32
                | u64::from(selection.low) << 16
                | u64::from(selection.high),
            SeqCst,
        );
        self.epoch.store(epoch.wrapping_add(2), SeqCst);
        Ok(())
    }

    pub(super) fn reset(&self) {
        self.key.store(0, SeqCst);
    }

    pub(super) fn selection(&self) -> MonitorSelection {
        let key = self.key.load(SeqCst);
        MonitorSelection {
            mask: (key >> 32) as u8,
            low: (key >> 16) as u16,
            high: key as u16,
        }
    }

    fn changed(&self, current: MonitorSelection) -> Option<Path> {
        let epoch = self.epoch.load(SeqCst);
        let selection = self.selection();
        if selection == current || epoch & 1 != 0 {
            return None;
        }
        let mut path = Path {
            selection,
            ..Path::default()
        };
        for (bank, slots) in path
            .banks
            .iter_mut()
            .zip(&self.coefficients)
            .take(selection.ranges().count())
        {
            bank.sections = slots.each_ref().map(|row| {
                let [b0, b1, b2, a1, a2] =
                    row.each_ref().map(|slot| f64::from_bits(slot.load(SeqCst)));
                BiquadCoefficients { b0, b1, b2, a1, a2 }
            });
            path.count += 1;
        }
        (self.epoch.load(SeqCst) == epoch).then_some(path)
    }
}

#[derive(Default)]
struct Bank {
    sections: Sections,
    states: [[[f64; 2]; 2]; 4],
}

#[derive(Default)]
struct Path {
    selection: MonitorSelection,
    banks: [Bank; MAX_RUNS],
    count: usize,
}

impl Path {
    fn filter(&mut self, input: Frame) -> Frame {
        if self.count == 0 {
            return input;
        }
        let mut sum = [0.; 2];
        for bank in self.banks.iter_mut().take(self.count) {
            let mut pair = input.map(f64::from);
            for (coeff, states) in bank.sections.iter().zip(&mut bank.states) {
                for (sample, state) in pair.iter_mut().zip(states) {
                    *sample = coeff.process_tdf2(*sample, state);
                }
            }
            sum[0] += pair[0];
            sum[1] += pair[1];
        }
        sum.map(|s| s as f32)
    }
}

/// Coefficients are prepared on control. Finish each 10 ms transition
/// before taking the latest request, bounding callback work to two paths of at most three stereo banks each.
pub(super) struct Monitor {
    current: Path,
    next: Path,
    remaining: u32,
    duration: u32,
}

impl Monitor {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            current: Path::default(),
            next: Path::default(),
            remaining: 0,
            duration: (rate / 100).max(1),
        }
    }

    pub(super) fn reset(&mut self) {
        self.current = Path::default();
        self.next = Path::default();
        self.remaining = 0;
    }

    pub(super) fn process(&mut self, frames: &mut [Frame], target: &Mailbox) {
        let active = if self.remaining == 0 {
            self.current.selection
        } else {
            self.next.selection
        };
        let mut pending = target.changed(active);
        for frame in frames {
            if self.remaining == 0 {
                if let Some(path) = pending.take() {
                    self.next = path;
                    self.remaining = self.duration;
                } else if self.current.count == 0 {
                    return;
                }
            }
            let old = self.current.filter(*frame);
            if self.remaining == 0 {
                *frame = old;
                continue;
            }
            let new = self.next.filter(*frame);
            self.remaining -= 1;
            let mix = 1.0 - self.remaining as f32 / self.duration as f32;
            *frame = std::array::from_fn(|i| old[i] * (1.0 - mix) + new[i] * mix);
            if self.remaining == 0 {
                std::mem::swap(&mut self.current, &mut self.next);
            }
        }
    }
}
