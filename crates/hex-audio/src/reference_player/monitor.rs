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

    pub fn response_db(self, rate: u32) -> impl Fn(f64) -> f32 {
        MonitorSelection::from(self).response_db(rate)
    }
}

/// A listening preset and its actual cutoffs in whole Hz. Zero encodes an open edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonitorSelection {
    band: MonitorBand,
    low: u16,
    high: u16,
}

impl From<MonitorBand> for MonitorSelection {
    fn from(band: MonitorBand) -> Self {
        let (low, high) = match band {
            MonitorBand::Full => (0, 0),
            MonitorBand::Sub => (0, 60),
            MonitorBand::Low => (60, 250),
            MonitorBand::Mid => (250, 2000),
            MonitorBand::Presence => (2000, 6000),
            MonitorBand::High => (6000, 0),
        };
        Self { band, low, high }
    }
}

impl MonitorSelection {
    pub fn new(band: MonitorBand, low: Option<u16>, high: Option<u16>) -> Result<Self, Invalid> {
        if band == MonitorBand::Full
            || low.unwrap_or(20) >= high.unwrap_or(20000)
            || low.is_some_and(|hz| hz < 20)
            || high.is_some_and(|hz| hz > 20000)
        {
            return Err(Invalid("invalid listening range"));
        }
        Ok(Self {
            band,
            low: low.unwrap_or_default(),
            high: high.unwrap_or_default(),
        })
    }

    pub fn band(self) -> MonitorBand {
        self.band
    }

    pub fn modified(self) -> bool {
        self != self.band.into()
    }

    pub fn cutoffs_hz(self) -> (Option<u16>, Option<u16>) {
        (
            (self.low != 0).then_some(self.low),
            (self.high != 0).then_some(self.high),
        )
    }

    /// Control-side steady-state gain for the listening overlay. Reuse the
    /// monitor's actual coefficients, including the low-rate Nyquist rules.
    pub fn response_db(self, rate: u32) -> impl Fn(f64) -> f32 {
        let rate = f64::from(rate);
        let sections = self.sections(rate);
        move |hz| {
            let gain = sections
                .iter()
                .map(|section| section.magnitude_at_hz(hz, rate).unwrap_or(0.0))
                .product::<f64>();
            (20.0 * gain.clamp(1e-8, 1.0).log10()) as f32
        }
    }

    fn sections(self, rate: f64) -> Sections {
        let (low, high) = self.cutoffs_hz();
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
    coefficients: [[AtomicU64; 5]; 4],
}

impl Mailbox {
    pub(super) fn publish(&self, selection: MonitorSelection, rate: u32) -> Result<(), Invalid> {
        let sections = selection.sections(f64::from(rate));
        let epoch = self.epoch.load(SeqCst);
        if epoch & 1 != 0
            || self
                .epoch
                .compare_exchange(epoch, epoch.wrapping_add(1), SeqCst, SeqCst)
                .is_err()
        {
            return Err(Invalid("listening filter update in progress"));
        }
        for (row, c) in self.coefficients.iter().zip(sections) {
            for (slot, value) in row.iter().zip([c.b0, c.b1, c.b2, c.a1, c.a2]) {
                slot.store(value.to_bits(), SeqCst);
            }
        }
        self.key.store(
            (selection.band as u64) << 32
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
            band: MonitorBand::ALL
                .get((key >> 32) as usize)
                .copied()
                .unwrap_or_default(),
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
        let sections = self.coefficients.each_ref().map(|row| {
            let [b0, b1, b2, a1, a2] = row.each_ref().map(|slot| f64::from_bits(slot.load(SeqCst)));
            BiquadCoefficients { b0, b1, b2, a1, a2 }
        });
        (self.epoch.load(SeqCst) == epoch).then_some(Path {
            selection,
            sections,
            ..Path::default()
        })
    }
}

#[derive(Default)]
struct Path {
    selection: MonitorSelection,
    sections: Sections,
    states: [[[f64; 2]; 2]; 4],
}

impl Path {
    fn filter(&mut self, input: Frame) -> Frame {
        if self.selection.band == MonitorBand::Full {
            return input;
        }
        let mut pair = input.map(f64::from);
        for (coeff, states) in self.sections.iter().zip(&mut self.states) {
            for (sample, state) in pair.iter_mut().zip(states) {
                *sample = coeff.process_tdf2(*sample, state);
            }
        }
        pair.map(|s| s as f32)
    }
}

/// Coefficients are prepared on control. Finish each 10 ms transition
/// before taking the latest request, bounding callback work to two stereo paths.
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
                } else if self.current.selection.band == MonitorBand::Full {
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
