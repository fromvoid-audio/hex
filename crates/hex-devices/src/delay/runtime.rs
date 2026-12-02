//! Bounded owned rings with O(written interval) commit/rollback and O(1) reset.
//! A live retiring-donor transfer exchanges preallocated buffers; ordinary copy
//! inheritance remains available for independent control/offline oracles.
//! Musical delays use exact host local tempo, falling back to the last observed
//! tempo (initially 120 bpm) only when the borrowed clock is unavailable. Sync
//! times are bounded to 16 seconds; free time remains 1 ms–5 s. No callback work,
//! storage or tail duration grows with project duration. Repitch is a 10 ms
//! one-pole (20 ms with high quality); Fade crossfades taps over 50 ms, Jump
//! is immediate. Feedback, mix, filter enable/frequency/width ramp over 10 ms
//! on compatible authored edits. Mapped feedback and mix adopt their canonical
//! values on the same sample without restarting another control's ramp. Mapped
//! oscillator depth and free rate also adopt each sample's value. The internal
//! oscillator scales time by 1 + depth * oscillator and
//! filter center by 2^(4 * depth * oscillator); both are range-clamped. Filter
//! coefficients update every 16 frames independent of block partitions.
//! Ping-pong averages stereo input into the left line and crossfeeds outputs.
//! Linear and equal-power mix laws preserve exact dry/wet endpoints. Freeze is deliberately
//! unbounded until released/Stop/seek; it suppresses input, bypasses loop filtering
//! and uses integer taps to preserve a cycle without interpolation decay.
use super::*;
use super::{filter::BandPass, lfo::Lfo};
mod settled;
pub(super) const MAX_SECONDS: usize = 16;

/// Minimum assumed host tempo (BPM) when sizing static sync delay ring tiers.
const MIN_SYNC_TIER_BPM: f64 = 20.0;

pub struct Factory {
    pub(super) settings: Settings,
    pub(super) rate: u32,
    pub(super) admitted: [bool; automation::COUNT],
}

impl Factory {
    /// Bounded tiered ring duration in seconds (`1`, `2`, `4`, `8`, or `16`).
    /// Avoids unconditionally allocating 12.3 MB (48 kHz) / 49.2 MB (192 kHz)
    /// twin rings for short delays while preserving full 16 s sync/automated
    /// headroom whenever timing/sync/LFO-delay is automated or configured long.
    pub(super) fn ring_seconds(&self) -> usize {
        let dynamic_timing = [
            TIME,
            RIGHT_TIME,
            LEFT_SYNC,
            RIGHT_SYNC,
            LEFT_DIVISION,
            RIGHT_DIVISION,
            LEFT_OFFSET,
            RIGHT_OFFSET,
            LINK,
            LFO_DELAY,
        ]
        .into_iter()
        .any(|id| automation::slot(id).is_some_and(|i| self.admitted[i]));
        if dynamic_timing || self.settings.flag(FREEZE) {
            return MAX_SECONDS;
        }
        let timing = automation::TimingControls::new(self.settings);
        let lfo_scale = 1.0 + f64::from(self.settings.value(LFO_DELAY)).abs();
        let divisions = [1.0_f64, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 16.0];
        let mut needed = 0.0_f64;
        for lane in 0..2 {
            let sync = if timing.link {
                timing.sync[0]
            } else {
                timing.sync[lane]
            };
            let base = if sync {
                let div_idx = if timing.link {
                    timing.division[0]
                } else {
                    timing.division[lane]
                } as usize;
                let offset = f64::from(timing.offset[lane]);
                (60.0 / MIN_SYNC_TIER_BPM)
                    * (divisions[div_idx.min(divisions.len() - 1)] / 4.0)
                    * (1.0 + offset.max(0.0) / 100.0)
            } else {
                let time_ms = if timing.link {
                    timing.time[0]
                } else {
                    timing.time[lane]
                };
                f64::from(time_ms) / 1000.0
            };
            needed = needed.max(base * lfo_scale);
        }
        match needed {
            s if s <= 1.0 => 1,
            s if s <= 2.0 => 2,
            s if s <= 4.0 => 4,
            s if s <= 8.0 => 8,
            _ => MAX_SECONDS,
        }
    }

    pub(super) fn ring_len(&self) -> usize {
        self.rate as usize * self.ring_seconds() + 4
    }
}
impl PreparedOwnedProcessorRuntime for Factory {
    fn supports_parameter_automation(&self, id: hex_lattice_contract::ParameterId) -> bool {
        automation::slot(id).is_some_and(|i| self.admitted[i])
    }
    fn parameter_automation_descriptor(
        &self,
        id: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterDescriptor> {
        self.supports_parameter_automation(id)
            .then(|| automation::descriptor(id))
            .flatten()
    }

    fn parameter_modulation_semantics(
        &self,
        id: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.supports_parameter_automation(id)
            .then(|| automation::semantics(id))
            .flatten()
            .filter(|semantics| {
                semantics.modulation == hex_lattice_contract::ParameterModulation::SampleRate
            })
    }

    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn runtime_version(&self) -> u32 {
        2
    }
    fn declared_pair_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>() + self.ring_len() * 2 * std::mem::size_of::<StereoFrame>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let length = self.ring_len();
        let ring = || {
            let mut v = Vec::new();
            v.try_reserve_exact(length)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            v.resize(length, [0.0; 2]);
            Ok(v)
        };
        let max_delay_frames = length.saturating_sub(4) as f64;
        let scalar = Scalar::new(self.settings, self.rate, self.admitted, max_delay_frames);
        let runtime = Runtime {
            settings: self.settings,
            rate: self.rate,
            undo: ring()?,
            scratch: ring()?,
            primary: scalar,
            speculative: scalar,
            dirty_start: 0,
            dirty_len: 0,
            open: false,
            releasing: false,
            pristine: true,
            direct_commit: false,
        };
        if runtime.fixed_storage_pair_bytes() != Some(self.declared_pair_bytes()) {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Unbounded
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
}
#[derive(Clone, Copy, Debug)]
struct Scalar {
    controls: crate::parameter_binding::Controls<automation::ControlValues, { automation::COUNT }>,
    next: usize,
    valid: usize,
    nonzero: usize,
    timing: automation::TimingControls,
    times: [f64; 2],
    old_times: [f64; 2],
    fade_left: u32,
    feedback: f64,
    mix: f64,
    dry_gain: f64,
    wet_gain: f64,
    filter_mix: f64,
    frequency: f64,
    width: f64,
    ramps_left: [u32; 5],
    tempo: u32,
    filters: [BandPass; 2],
    tuned_frequency: f64,
    tuned_width: f64,
    filter_tick: u32,
    stale_slots: bool,
    lfo: Lfo,
}
impl Scalar {
    fn new(
        s: Settings,
        rate: u32,
        admitted: [bool; automation::COUNT],
        max_delay_frames: f64,
    ) -> Self {
        let timing = automation::TimingControls::new(s);
        let times = timing_times(timing, rate, 120_000_000, max_delay_frames);
        let mix = f64::from(s.value(DRY_WET));
        let (dry_gain, wet_gain) = mix_gains(mix, s.flag(EQUAL_LOUDNESS));
        let frequency = f64::from(s.value(FREQUENCY));
        let width = f64::from(s.value(WIDTH));
        let mut filters = [BandPass::default(); 2];
        for f in &mut filters {
            f.tune(frequency, width, rate);
        }
        Self {
            controls: crate::parameter_binding::Controls::new(
                automation::ControlValues::new(s),
                admitted,
            ),
            next: 0,
            valid: 0,
            nonzero: 0,
            timing,
            times,
            old_times: times,
            fade_left: 0,
            feedback: f64::from(s.value(FEEDBACK)),
            mix,
            dry_gain,
            wet_gain,
            filter_mix: f64::from(s.flag(FILTER)),
            frequency,
            width,
            ramps_left: [0; 5],
            tempo: 120_000_000,
            filters,
            tuned_frequency: frequency,
            tuned_width: width,
            filter_tick: 0,
            stale_slots: false,
            lfo: Lfo::default(),
        }
    }
    fn quiet(self, freeze: bool) -> bool {
        self.nonzero == 0 && (freeze || self.filters.iter().all(|f| f.quiet()))
    }
    fn retime_changed(
        &mut self,
        old: &automation::ControlValues,
        new: &automation::ControlValues,
        immediate: automation::ImmediateControls,
        ramp_frames: u32,
    ) {
        if !immediate.feedback && old.feedback != new.feedback {
            self.ramps_left[0] = ramp_frames;
        }
        if !immediate.mix && old.mix != new.mix {
            self.ramps_left[1] = ramp_frames;
        }
        if old.flags.filter != new.flags.filter {
            self.ramps_left[2] = ramp_frames;
        }
        if old.frequency != new.frequency {
            self.ramps_left[3] = ramp_frames;
        }
        if old.width != new.width {
            self.ramps_left[4] = ramp_frames;
        }
    }
    fn retime_all_mismatched(&mut self, ramp_frames: u32) {
        let targets = *self.controls.effective_ref();
        if self.feedback != f64::from(targets.feedback) {
            self.ramps_left[0] = ramp_frames;
        }
        if self.mix != f64::from(targets.mix) {
            self.ramps_left[1] = ramp_frames;
        }
        if self.filter_mix != f64::from(targets.flags.filter) {
            self.ramps_left[2] = ramp_frames;
        }
        if self.frequency != f64::from(targets.frequency) {
            self.ramps_left[3] = ramp_frames;
        }
        if self.width != f64::from(targets.width) {
            self.ramps_left[4] = ramp_frames;
        }
    }
}
fn mix_gains(mix: f64, equal_loudness: bool) -> (f64, f64) {
    if equal_loudness {
        let (wet, dry) = (mix * std::f64::consts::FRAC_PI_2).sin_cos();
        (dry, wet)
    } else {
        (1.0 - mix, mix)
    }
}
fn timing_times(
    s: automation::TimingControls,
    rate: u32,
    tempo: u32,
    max_delay_frames: f64,
) -> [f64; 2] {
    let divisions = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 16.0];
    std::array::from_fn(|i| {
        let seconds = if s.sync[i] {
            60_000_000.0 / f64::from(tempo.max(1)) * divisions[s.division[i] as usize] / 4.0
                * (1.0 + f64::from(s.offset[i]) / 100.0)
        } else {
            f64::from(s.time[i]) / 1000.0
        };
        (seconds * f64::from(rate)).clamp(f64::from(rate) / 1000.0, max_delay_frames)
    })
}
fn lfo_increment(s: automation::LfoControls, rate: u32, tempo: u32) -> f64 {
    let mode = s.mode;
    let hz = match mode {
        0 => f64::from(s.rate),
        1 => 1000.0 / f64::from(s.time),
        _ => {
            let quarters = [
                0.0625, 0.125, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0,
            ][s.division as usize];
            let period = quarters
                * match mode {
                    3 => 2.0 / 3.0,
                    4 => 1.5,
                    5 => 0.25,
                    _ => 1.0,
                };
            f64::from(tempo) / 60_000_000.0 / period
        }
    };
    hz / f64::from(rate)
}
pub struct Runtime {
    settings: Settings,
    rate: u32,
    /// L1-hot speculative rollback undo log of the same fixed ring capacity as
    /// `scratch`. While an open block overwrites `scratch` sequentially from
    /// `dirty_start`, the overwritten committed slots are saved into
    /// `undo[0..dirty_len]` (typically the same 2 KiB L1-resident prefix),
    /// making `commit_block()` zero-copy and leaving `scratch` as the canonical
    /// committed ring whenever `!open`.
    undo: Vec<StereoFrame>,
    scratch: Vec<StereoFrame>,
    primary: Scalar,
    speculative: Scalar,
    dirty_start: usize,
    dirty_len: usize,
    open: bool,
    releasing: bool,
    // Reset intentionally leaves old bytes in the rings; only constructor-owned
    // rings are known to be empty without a callback-time scan.
    pristine: bool,
    direct_commit: bool,
}
fn time_alpha(rate: u32, hq: bool) -> f64 {
    1.0 - (-1.0 / (f64::from(rate) * if hq { 0.02 } else { 0.01 })).exp()
}
fn finite(v: f64) -> f32 {
    v.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
}
#[inline(always)]
fn sample(ring: &[StereoFrame], s: &Scalar, age: usize, lane: usize) -> f64 {
    if age == 0 || age > s.valid {
        return 0.0;
    }
    let len = ring.len();
    let idx = if s.next >= age {
        s.next - age
    } else {
        s.next + len - age
    };
    f64::from(ring[idx][lane])
}

#[inline(always)]
fn cubic_interp(previous: f64, a: f64, b: f64, next: f64, f: f64) -> f64 {
    a + 0.5
        * f
        * (b - previous
            + f * (2.0 * previous - 5.0 * a + 4.0 * b - next
                + f * (3.0 * (a - b) + next - previous)))
}

#[inline(always)]
fn tap(ring: &[StereoFrame], s: &Scalar, time: f64, lane: usize, hq: bool, freeze: bool) -> f64 {
    if freeze {
        return sample(ring, s, time.round() as usize, lane);
    }
    let whole = time.floor() as usize;
    let f = time - whole as f64;
    if hq && f != 0.0 && whole >= 2 && whole + 2 <= s.valid {
        let len = ring.len();
        let lag0 = whole - 1;
        let i0 = if s.next >= lag0 {
            s.next - lag0
        } else {
            s.next + len - lag0
        };
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return cubic_interp(
                f64::from(slice[3][lane]),
                f64::from(slice[2][lane]),
                f64::from(slice[1][lane]),
                f64::from(slice[0][lane]),
                f,
            );
        }
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        return cubic_interp(
            f64::from(ring[i0][lane]),
            f64::from(ring[i1][lane]),
            f64::from(ring[i2][lane]),
            f64::from(ring[i3][lane]),
            f,
        );
    }
    let a = sample(ring, s, whole, lane);
    let b = sample(ring, s, whole + 1, lane);
    if !hq || f == 0.0 {
        return a + (b - a) * f;
    }
    let previous = sample(ring, s, whole - 1, lane);
    let next = sample(ring, s, whole + 2, lane);
    cubic_interp(previous, a, b, next, f)
}

#[inline(always)]
fn tap_stereo(
    ring: &[StereoFrame],
    s: &Scalar,
    times: [f64; 2],
    hq: bool,
    freeze: bool,
) -> [f64; 2] {
    if !freeze && times[0] == times[1] {
        let whole = times[0].floor() as usize;
        let f = times[0] - whole as f64;
        if hq && f != 0.0 && whole >= 2 && whole + 2 <= s.valid {
            let len = ring.len();
            let lag0 = whole - 1;
            let i0 = if s.next >= lag0 {
                s.next - lag0
            } else {
                s.next + len - lag0
            };
            if i0 >= 3 {
                let slice = &ring[i0 - 3..=i0];
                return [
                    cubic_interp(
                        f64::from(slice[3][0]),
                        f64::from(slice[2][0]),
                        f64::from(slice[1][0]),
                        f64::from(slice[0][0]),
                        f,
                    ),
                    cubic_interp(
                        f64::from(slice[3][1]),
                        f64::from(slice[2][1]),
                        f64::from(slice[1][1]),
                        f64::from(slice[0][1]),
                        f,
                    ),
                ];
            }
            let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
            let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
            let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
            return [
                cubic_interp(
                    f64::from(ring[i0][0]),
                    f64::from(ring[i1][0]),
                    f64::from(ring[i2][0]),
                    f64::from(ring[i3][0]),
                    f,
                ),
                cubic_interp(
                    f64::from(ring[i0][1]),
                    f64::from(ring[i1][1]),
                    f64::from(ring[i2][1]),
                    f64::from(ring[i3][1]),
                    f,
                ),
            ];
        }
        if (!hq || f == 0.0) && whole >= 1 && whole < s.valid {
            let len = ring.len();
            let i1 = if s.next >= whole {
                s.next - whole
            } else {
                s.next + len - whole
            };
            let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
            let a0 = f64::from(ring[i1][0]);
            let b0 = f64::from(ring[i2][0]);
            let a1 = f64::from(ring[i1][1]);
            let b1 = f64::from(ring[i2][1]);
            return [a0 + (b0 - a0) * f, a1 + (b1 - a1) * f];
        }
    }
    [
        tap(ring, s, times[0], 0, hq, freeze),
        tap(ring, s, times[1], 1, hq, freeze),
    ]
}
impl Runtime {
    #[cfg(test)]
    pub(super) fn committed_frequency_and_feedback(&self) -> (f64, f64) {
        (self.primary.frequency, self.primary.feedback)
    }
    #[cfg(test)]
    pub(super) fn process_block_per_frame_oracle(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
    ) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.releasing {
            self.restore_controls();
        }
        let block = self.block_settings();
        if frames.is_empty() {
            return;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = *self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        for frame in frames.iter_mut() {
            self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
        }
    }
    fn copy_interval(
        source: &[StereoFrame],
        destination: &mut [StereoFrame],
        start: usize,
        length: usize,
    ) {
        let first = length.min(source.len() - start);
        destination[start..start + first].copy_from_slice(&source[start..start + first]);
        destination[..length - first].copy_from_slice(&source[..length - first]);
    }
    #[inline(always)]
    pub(super) fn record_undo_span(&mut self, start: usize, count: usize) {
        if self.direct_commit {
            return;
        }
        let ring_len = self.scratch.len();
        let save = count.min(ring_len - self.dirty_len);
        if save == 0 {
            return;
        }
        let dst = self.dirty_len;
        let first = save.min(ring_len - start);
        self.undo[dst..dst + first].copy_from_slice(&self.scratch[start..start + first]);
        let rest = save - first;
        if rest > 0 {
            self.undo[dst + first..dst + save].copy_from_slice(&self.scratch[..rest]);
        }
        self.dirty_len = dst + save;
    }
    fn restore_undo_interval(
        undo: &[StereoFrame],
        destination: &mut [StereoFrame],
        start: usize,
        length: usize,
    ) {
        if length == 0 {
            return;
        }
        let first = length.min(destination.len() - start);
        destination[start..start + first].copy_from_slice(&undo[..first]);
        let rest = length - first;
        if rest > 0 {
            destination[..rest].copy_from_slice(&undo[first..length]);
        }
    }
    fn inherit_scalars(&mut self, old: Scalar, old_settings: Settings) {
        self.pristine = false;
        let mut controls = self.primary.controls;
        controls.inherit(&old.controls);
        self.primary = old;
        self.primary.controls = controls;
        (self.primary.dry_gain, self.primary.wet_gain) = mix_gains(
            self.primary.mix,
            self.primary.controls.effective_ref().flags.equal_loudness,
        );
        // Bound targets are installed by the next borrowed sample/fallback.
        // Only unbound canonical controls retime this shared ramp immediately.
        let mut unbound = old_settings;
        for binding in &automation::BINDINGS {
            let id = binding.descriptor.id;
            unbound.set(id, self.settings.value(id));
        }
        if self.settings != unbound {
            let ramp_frames = self.rate.div_ceil(100);
            self.primary.retime_all_mismatched(ramp_frames);
        }
        self.speculative = self.primary;
        self.dirty_start = self.primary.next;
        self.dirty_len = 0;
        self.open = false;
    }
    fn block_settings(&self) -> BlockSettings {
        let flags = self.speculative.controls.effective_ref().flags;
        let hq = flags.high_quality;
        BlockSettings {
            immediate: automation::ImmediateControls::default(),
            freeze: flags.freeze && !self.releasing,
            hq,
            alpha: time_alpha(self.rate, hq),
            fade_frames: self.rate.div_ceil(20),
        }
    }
    fn restore_controls(&mut self) {
        let old = self.speculative.controls.effective();
        self.speculative.controls.reset();
        self.speculative.timing = automation::timing(&self.speculative.controls);
        let new = *self.speculative.controls.effective_ref();
        let ramp_frames = self.rate.div_ceil(100);
        self.speculative.retime_changed(
            &old,
            &new,
            automation::ImmediateControls::default(),
            ramp_frames,
        );
        if old.flags.equal_loudness != new.flags.equal_loudness {
            (self.speculative.dry_gain, self.speculative.wet_gain) =
                mix_gains(self.speculative.mix, new.flags.equal_loudness);
        }
    }
    fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        bypassed: bool,
    ) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.releasing {
            self.restore_controls();
        }
        let block = self.block_settings();
        if frames.is_empty() {
            return;
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo)
        };
        if let Some(tempo) = constant_tempo {
            self.process_constant_block(frames, bypassed, block, tempo);
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.process_frame(
                frame,
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                bypassed,
                block,
            );
        }
    }
    fn process_constant_block(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        block: BlockSettings,
        tempo: u32,
    ) {
        if tempo > 0 {
            self.speculative.tempo = tempo;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = *self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        let min_time = f64::from(rate) / 1000.0;
        let clamped_times = [
            base_times[0].clamp(min_time, max_time),
            base_times[1].clamp(min_time, max_time),
        ];
        let ring_len = self.scratch.len();
        let s = &mut self.speculative;
        if s.ramps_left == [0; 5] {
            if block.immediate.feedback {
                s.feedback = f64::from(targets.feedback);
            }
            if block.immediate.mix && s.mix != f64::from(targets.mix) {
                s.mix = f64::from(targets.mix);
                (s.dry_gain, s.wet_gain) = mix_gains(s.mix, targets.flags.equal_loudness);
            }
            if !block.freeze
                && s.nonzero == 0
                && !s.stale_slots
                && s.fade_left == 0
                && s.filters[0].quiet()
                && s.filters[1].quiet()
                && targets.lfo.delay == 0.0
                && targets.lfo.filter == 0.0
                && (s.valid == 0 || s.times == clamped_times)
                && frames
                    .iter()
                    .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
            {
                if s.valid == 0 {
                    s.times = clamped_times;
                    s.old_times = clamped_times;
                }
                let frequency = s.frequency.clamp(20.0, 20000.0);
                let hits_tick = s.filter_tick == 0 || (s.filter_tick as usize + frames.len()) > 16;
                if hits_tick && (frequency != s.tuned_frequency || s.width != s.tuned_width) {
                    let coeffs = BandPass::design(frequency, s.width, rate);
                    s.filters[0].set_coefficients(coeffs);
                    s.filters[1].set_coefficients(coeffs);
                    s.tuned_frequency = frequency;
                    s.tuned_width = s.width;
                }
                s.filter_tick = ((s.filter_tick as usize + frames.len()) & 15) as u32;
                let clamped_inc = lfo_inc.clamp(0.0, 0.49);
                for _ in 0..frames.len() {
                    s.lfo.advance_only_clamped(clamped_inc);
                }
                let old_next = s.next;
                s.valid = s.valid.saturating_add(frames.len()).min(ring_len);
                s.next = (s.next + frames.len()) % ring_len;
                let new_next = s.next;
                if self.dirty_len == 0 {
                    self.dirty_start = new_next;
                } else {
                    self.record_undo_span(old_next, frames.len());
                }
                return;
            }
            if !block.freeze
                && s.fade_left == 0
                && s.valid == ring_len
                && !s.stale_slots
                && s.nonzero > 0
                && min_time >= 2.0
            {
                if targets.lfo.delay == 0.0
                    && targets.lfo.filter == 0.0
                    && s.times == clamped_times
                    && clamped_times[0] >= 2.0
                    && clamped_times[1] >= 2.0
                    && clamped_times[0] <= max_time
                    && clamped_times[1] <= max_time
                    && s.frequency.clamp(20.0, 20000.0) == s.tuned_frequency
                    && s.width == s.tuned_width
                {
                    self.process_settled_unmodulated_block(
                        frames,
                        bypassed,
                        block.hq,
                        targets.flags.ping_pong,
                        lfo_inc,
                        clamped_times,
                    );
                    return;
                }
                if !bypassed
                    && (targets.lfo.delay != 0.0 || targets.lfo.filter != 0.0)
                    && targets.flags.smoothing == 0
                    && s.times[0] >= 2.0
                    && s.times[1] >= 2.0
                    && s.times[0] <= max_time
                    && s.times[1] <= max_time
                {
                    self.process_settled_modulated_block(
                        frames, block, targets, lfo_inc, base_times, min_time, max_time,
                    );
                    return;
                }
            }
        }
        for frame in frames.iter_mut() {
            self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
        }
    }

    fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&automation::BINDINGS, values, frames.len())?;
        let mut block = self.block_settings();
        block.immediate = automation::ImmediateControls {
            feedback: values.has_sample_rate_modulation(FEEDBACK),
            mix: values.has_sample_rate_modulation(DRY_WET),
        };
        if frames.is_empty() {
            return Ok(());
        }
        let flags_admitted = [11, 12, 13, 14, 25, 26]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        let mut refresh_flags = true;
        let timing_admitted = [0, 3, 4, 5, 6, 7, 8, 9, 10]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        let lfo_rate_admitted = [19, 20, 21, 22]
            .iter()
            .any(|&i| self.speculative.controls.admitted(i));
        // An incoming factory without timing lanes may still inherit a donor's
        // targets. Refresh once after its first installed fallback; thereafter
        // no borrowed value can change timing when it was not admitted.
        let mut refresh_timing = true;
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo)
        };
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&automation::BINDINGS, &mut resolved, values, 0)?
            {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                let ramp_frames = self.rate.div_ceil(100);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                let timing = automation::timing(&self.speculative.controls);
                self.speculative.timing = timing;
                let flags = self.speculative.controls.effective_ref().flags;
                if old.flags.equal_loudness != flags.equal_loudness {
                    (self.speculative.dry_gain, self.speculative.wet_gain) =
                        mix_gains(self.speculative.mix, flags.equal_loudness);
                }
                block.freeze = flags.freeze && !self.releasing;
                if block.hq != flags.high_quality {
                    block.hq = flags.high_quality;
                    block.alpha = time_alpha(self.rate, block.hq);
                }
            }
            if let Some(tempo) = constant_tempo {
                self.process_constant_block(frames, bypassed, block, tempo);
                return Ok(());
            }
            for (offset, frame) in frames.iter_mut().enumerate() {
                self.process_frame(
                    frame,
                    clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                    bypassed,
                    block,
                );
            }
            return Ok(());
        }
        let ramp_frames = self.rate.div_ceil(100);
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            if let Some(next) = self.speculative.controls.sample_single_varying(
                &automation::BINDINGS,
                &mut resolved,
                varying_slot,
                lane_values[0],
            )? {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                let timing = automation::timing(&self.speculative.controls);
                self.speculative.timing = timing;
                let flags = self.speculative.controls.effective_ref().flags;
                if old.flags.equal_loudness != flags.equal_loudness {
                    (self.speculative.dry_gain, self.speculative.wet_gain) =
                        mix_gains(self.speculative.mix, flags.equal_loudness);
                }
                block.freeze = flags.freeze && !self.releasing;
                if block.hq != flags.high_quality {
                    block.hq = flags.high_quality;
                    block.alpha = time_alpha(self.rate, block.hq);
                }
            }
            let varying_binding = resolved.slot_binding_index(varying_slot);
            let varying_is_timing = matches!(varying_binding, 0 | 3..=10);
            let varying_is_flags = matches!(varying_binding, 11..=14 | 25 | 26);
            let varying_is_lfo_rate = matches!(varying_binding, 19..=22);
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo = tempo;
                }
                let rate = self.rate;
                let max_time = self.max_delay_frames();
                let mut lfo_inc = lfo_increment(
                    self.speculative.controls.effective_ref().lfo,
                    rate,
                    self.speculative.tempo,
                );
                let mut base_times = timing_times(
                    self.speculative.timing,
                    rate,
                    self.speculative.tempo,
                    max_time,
                );
                self.process_frame_cached(&mut frames[0], bypassed, block, lfo_inc, base_times);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    let old = *self.speculative.controls.effective_ref();
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &automation::BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let new = *self.speculative.controls.effective_ref();
                        self.speculative
                            .retime_changed(&old, &new, block.immediate, ramp_frames);
                        if varying_is_timing {
                            self.speculative.timing =
                                automation::timing(&self.speculative.controls);
                            base_times = timing_times(
                                self.speculative.timing,
                                rate,
                                self.speculative.tempo,
                                max_time,
                            );
                        }
                        if varying_is_flags {
                            let flags = new.flags;
                            if old.flags.equal_loudness != flags.equal_loudness {
                                (self.speculative.dry_gain, self.speculative.wet_gain) =
                                    mix_gains(self.speculative.mix, flags.equal_loudness);
                            }
                            block.freeze = flags.freeze && !self.releasing;
                            if block.hq != flags.high_quality {
                                block.hq = flags.high_quality;
                                block.alpha = time_alpha(self.rate, block.hq);
                            }
                        }
                        if varying_is_lfo_rate {
                            lfo_inc = lfo_increment(new.lfo, rate, self.speculative.tempo);
                        }
                    }
                    self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
                }
                return Ok(());
            }
            self.process_frame(
                &mut frames[0],
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(0)),
                bypassed,
                block,
            );
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                let old = *self.speculative.controls.effective_ref();
                if self
                    .speculative
                    .controls
                    .update_initialized_single_varying(
                        &automation::BINDINGS,
                        &mut resolved,
                        varying_slot,
                        lane_values[offset],
                    )?
                    .is_some()
                {
                    let new = *self.speculative.controls.effective_ref();
                    self.speculative
                        .retime_changed(&old, &new, block.immediate, ramp_frames);
                    if varying_is_timing {
                        self.speculative.timing = automation::timing(&self.speculative.controls);
                    }
                    if varying_is_flags {
                        let flags = new.flags;
                        if old.flags.equal_loudness != flags.equal_loudness {
                            (self.speculative.dry_gain, self.speculative.wet_gain) =
                                mix_gains(self.speculative.mix, flags.equal_loudness);
                        }
                        block.freeze = flags.freeze && !self.releasing;
                        if block.hq != flags.high_quality {
                            block.hq = flags.high_quality;
                            block.alpha = time_alpha(self.rate, block.hq);
                        }
                    }
                }
                self.process_frame(
                    frame,
                    clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                    bypassed,
                    block,
                );
            }
            return Ok(());
        }
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo = tempo;
            }
            let rate = self.rate;
            let max_time = self.max_delay_frames();
            let mut lfo_inc = lfo_increment(
                self.speculative.controls.effective_ref().lfo,
                rate,
                self.speculative.tempo,
            );
            let mut base_times = timing_times(
                self.speculative.timing,
                rate,
                self.speculative.tempo,
                max_time,
            );
            let mut refresh_lfo = true;
            for (offset, frame) in frames.iter_mut().enumerate() {
                if let Some(next) = self.speculative.controls.sample(
                    &automation::BINDINGS,
                    &mut resolved,
                    values,
                    offset,
                )? {
                    let old = *self.speculative.controls.effective_ref();
                    let new = *next.effective_ref();
                    self.speculative.controls.install(next);
                    self.speculative
                        .retime_changed(&old, &new, block.immediate, ramp_frames);
                    if refresh_timing {
                        let timing = automation::timing(&self.speculative.controls);
                        self.speculative.timing = timing;
                        base_times = timing_times(timing, rate, self.speculative.tempo, max_time);
                        refresh_timing = timing_admitted;
                    }
                    if refresh_flags {
                        let flags = self.speculative.controls.effective_ref().flags;
                        if old.flags.equal_loudness != flags.equal_loudness {
                            (self.speculative.dry_gain, self.speculative.wet_gain) =
                                mix_gains(self.speculative.mix, flags.equal_loudness);
                        }
                        block.freeze = flags.freeze && !self.releasing;
                        if block.hq != flags.high_quality {
                            block.hq = flags.high_quality;
                            block.alpha = time_alpha(self.rate, block.hq);
                        }
                        refresh_flags = flags_admitted;
                    }
                    if refresh_lfo {
                        lfo_inc = lfo_increment(new.lfo, rate, self.speculative.tempo);
                        refresh_lfo = lfo_rate_admitted;
                    }
                }
                self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self.speculative.controls.sample(
                &automation::BINDINGS,
                &mut resolved,
                values,
                offset,
            )? {
                let old = *self.speculative.controls.effective_ref();
                let new = *next.effective_ref();
                self.speculative.controls.install(next);
                self.speculative
                    .retime_changed(&old, &new, block.immediate, ramp_frames);
                if refresh_timing {
                    let timing = automation::timing(&self.speculative.controls);
                    self.speculative.timing = timing;
                    refresh_timing = timing_admitted;
                }
                if refresh_flags {
                    let flags = self.speculative.controls.effective_ref().flags;
                    if old.flags.equal_loudness != flags.equal_loudness {
                        (self.speculative.dry_gain, self.speculative.wet_gain) =
                            mix_gains(self.speculative.mix, flags.equal_loudness);
                    }
                    block.freeze = flags.freeze && !self.releasing;
                    if block.hq != flags.high_quality {
                        block.hq = flags.high_quality;
                        block.alpha = time_alpha(self.rate, block.hq);
                    }
                    refresh_flags = flags_admitted;
                }
            }
            self.process_frame(
                frame,
                clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset)),
                bypassed,
                block,
            );
        }
        Ok(())
    }
    // Preserve block-loop optimization: an out-of-line call here regresses
    // canonical processing. The measured old/new kernel comparison covers it.
    #[inline(always)]
    fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        tempo: Option<u32>,
        bypassed: bool,
        block: BlockSettings,
    ) {
        if let Some(tempo) = tempo.filter(|v| *v > 0) {
            self.speculative.tempo = tempo;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
    }

    #[inline(always)]
    fn process_frame_cached(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        block: BlockSettings,
        lfo_inc: f64,
        base_times: [f64; 2],
    ) {
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let BlockSettings {
            freeze,
            hq,
            alpha,
            fade_frames,
            immediate:
                automation::ImmediateControls {
                    feedback: feedback_routed,
                    mix: mix_routed,
                    ..
                },
        } = block;
        let s = &mut self.speculative;
        let targets = s.controls.effective_ref();
        let oscillator = if targets.lfo.delay == 0.0 && targets.lfo.filter == 0.0 {
            s.lfo.advance_only(lfo_inc);
            0.0
        } else {
            s.lfo
                .process(targets.lfo.wave, f64::from(targets.lfo.morph), lfo_inc)
        };
        let min_time = f64::from(rate) / 1000.0;
        let lfo_scale = 1.0 + oscillator * f64::from(targets.lfo.delay);
        let requested = [
            (base_times[0] * lfo_scale).clamp(min_time, max_time),
            (base_times[1] * lfo_scale).clamp(min_time, max_time),
        ];
        if s.valid == 0 {
            s.times = requested;
            s.old_times = requested;
        }
        match targets.flags.smoothing {
            0 => {
                for (time, target) in s.times.iter_mut().zip(requested) {
                    *time += alpha * (target - *time);
                    if (target - *time).abs() < 1e-8 {
                        *time = target;
                    }
                }
                s.fade_left = 0;
            }
            1 => {
                if s.fade_left == 0
                    && s.times
                        .iter()
                        .zip(requested)
                        .any(|(a, b)| (a - b).abs() > 1e-8)
                {
                    s.old_times = s.times;
                    s.fade_left = fade_frames;
                }
                s.times = requested;
            }
            _ => {
                s.times = requested;
                s.fade_left = 0;
            }
        }
        let mut update_mix = false;
        if s.ramps_left != [0; 5] {
            if s.ramps_left[0] > 0 {
                if !feedback_routed {
                    s.feedback +=
                        (f64::from(targets.feedback) - s.feedback) / f64::from(s.ramps_left[0]);
                }
                s.ramps_left[0] -= 1;
                if s.ramps_left[0] == 0 {
                    s.feedback = f64::from(targets.feedback);
                }
            }
            if s.ramps_left[1] > 0 {
                update_mix = true;
                if !mix_routed {
                    s.mix += (f64::from(targets.mix) - s.mix) / f64::from(s.ramps_left[1]);
                }
                s.ramps_left[1] -= 1;
                if s.ramps_left[1] == 0 {
                    s.mix = f64::from(targets.mix);
                }
            }
            if s.ramps_left[2] > 0 {
                s.filter_mix +=
                    (f64::from(targets.flags.filter) - s.filter_mix) / f64::from(s.ramps_left[2]);
                s.ramps_left[2] -= 1;
                if s.ramps_left[2] == 0 {
                    s.filter_mix = f64::from(targets.flags.filter);
                }
            }
            if s.ramps_left[3] > 0 {
                s.frequency +=
                    (f64::from(targets.frequency) - s.frequency) / f64::from(s.ramps_left[3]);
                s.ramps_left[3] -= 1;
                if s.ramps_left[3] == 0 {
                    s.frequency = f64::from(targets.frequency);
                }
            }
            if s.ramps_left[4] > 0 {
                s.width += (f64::from(targets.width) - s.width) / f64::from(s.ramps_left[4]);
                s.ramps_left[4] -= 1;
                if s.ramps_left[4] == 0 {
                    s.width = f64::from(targets.width);
                }
            }
        }
        if feedback_routed {
            s.feedback = f64::from(targets.feedback);
        }
        if mix_routed && s.mix != f64::from(targets.mix) {
            s.mix = f64::from(targets.mix);
            update_mix = true;
        }
        if update_mix {
            (s.dry_gain, s.wet_gain) = mix_gains(s.mix, targets.flags.equal_loudness);
        }
        let scalar = &*s;
        let mut wet = if scalar.nonzero == 0 {
            [0.0; 2]
        } else {
            tap_stereo(&self.scratch, scalar, s.times, hq, freeze)
        };
        if s.fade_left > 0 && !freeze {
            if s.nonzero != 0 {
                let weight = 1.0 - f64::from(s.fade_left) / f64::from(fade_frames);
                let scalar = &*s;
                let old = tap_stereo(&self.scratch, scalar, s.old_times, hq, false);
                wet[0] = old[0] * (1.0 - weight) + wet[0] * weight;
                wet[1] = old[1] * (1.0 - weight) + wet[1] * weight;
            }
            s.fade_left -= 1;
        }
        if s.filter_tick == 0 {
            let frequency = if targets.lfo.filter == 0.0 {
                s.frequency.clamp(20.0, 20000.0)
            } else {
                (s.frequency * 2.0_f64.powf(oscillator * f64::from(targets.lfo.filter) * 4.0))
                    .clamp(20.0, 20000.0)
            };
            if frequency != s.tuned_frequency || s.width != s.tuned_width {
                let coeffs = BandPass::design(frequency, s.width, rate);
                s.filters[0].set_coefficients(coeffs);
                s.filters[1].set_coefficients(coeffs);
                s.tuned_frequency = frequency;
                s.tuned_width = s.width;
            }
        }
        s.filter_tick = (s.filter_tick + 1) & 15;
        let dry = [
            if frame[0].is_finite() {
                f64::from(frame[0])
            } else {
                0.0
            },
            if frame[1].is_finite() {
                f64::from(frame[1])
            } else {
                0.0
            },
        ];
        let mut write = [0.0; 2];
        for lane in 0..2 {
            let feedback = if targets.flags.ping_pong {
                wet[1 - lane]
            } else {
                wet[lane]
            };
            let input = if targets.flags.ping_pong {
                if lane == 0 {
                    (dry[0] + dry[1]) * 0.5
                } else {
                    0.0
                }
            } else {
                dry[lane]
            };
            let loop_input = if freeze {
                feedback
            } else {
                input + feedback * s.feedback
            };
            let filtered = s.filters[lane].process(if freeze { 0.0 } else { loop_input });
            let value = finite(if freeze {
                loop_input
            } else {
                loop_input * (1.0 - s.filter_mix) + filtered * s.filter_mix
            });
            write[lane] = if value.abs() < 1e-12 { 0.0 } else { value };
        }
        if !bypassed {
            *frame = [
                finite(dry[0] * s.dry_gain + wet[0] * s.wet_gain),
                finite(dry[1] * s.dry_gain + wet[1] * s.wet_gain),
            ];
        }
        let ring_len = self.scratch.len();
        if s.nonzero == 0 && !s.stale_slots && write == [0.0; 2] && self.dirty_len == 0 {
            if s.valid < ring_len {
                s.valid += 1;
            }
            s.next += 1;
            if s.next == ring_len {
                s.next = 0;
            }
            self.dirty_start = s.next;
        } else {
            if !self.direct_commit && self.dirty_len < ring_len {
                self.undo[self.dirty_len] = self.scratch[s.next];
                self.dirty_len += 1;
            }
            if s.valid == ring_len {
                s.nonzero -= usize::from(self.scratch[s.next] != [0.0; 2]);
                s.stale_slots = false;
            } else {
                s.valid += 1;
            }
            s.nonzero += usize::from(write != [0.0; 2]);
            self.scratch[s.next] = write;
            s.next += 1;
            if s.next == ring_len {
                s.next = 0;
            }
        }
    }
}
#[derive(Clone, Copy)]
struct BlockSettings {
    immediate: automation::ImmediateControls,
    freeze: bool,
    hq: bool,
    alpha: f64,
    fade_frames: u32,
}
impl Runtime {
    #[inline(always)]
    fn max_delay_frames(&self) -> f64 {
        self.scratch.len().saturating_sub(4) as f64
    }

    /// Actual exclusive box and both independently reserved ring capacities.
    /// This read-only accounting view exposes no ring contents or custody.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        let bytes = |ring: &Vec<StereoFrame>| {
            ring.capacity()
                .checked_mul(std::mem::size_of::<StereoFrame>())
        };
        Some((
            std::mem::size_of::<Self>(),
            [bytes(&self.undo)?, bytes(&self.scratch)?],
        ))
    }
}

impl OwnedProcessorRuntime for Runtime {
    fn supports_parameter_automation(&self, id: hex_lattice_contract::ParameterId) -> bool {
        self.primary.controls.supports(&automation::BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [committed, scratch]) = self.control_storage()?;
        inline.checked_add(committed)?.checked_add(scratch)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.dirty_start = self.speculative.next;
        self.dirty_len = 0;
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process(frames, None, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process(frames, clock, false);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process(frames, clock, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.primary = self.speculative;
        self.dirty_len = 0;
        self.open = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        Self::restore_undo_interval(
            &self.undo,
            &mut self.scratch,
            self.dirty_start,
            self.dirty_len,
        );
        self.speculative = self.primary;
        self.dirty_len = 0;
        self.open = false;
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                self.primary = self.speculative;
                self.dirty_len = 0;
                self.open = false;
            }
        }
        true
    }
    fn begin_output_tail(&mut self) {
        self.pristine = false;
        self.releasing = true;
    }
    fn reset(&mut self) {
        self.pristine = false;
        self.releasing = false;
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        let mut s = Scalar::new(self.settings, self.rate, admitted, self.max_delay_frames());
        s.stale_slots = true;
        self.primary = s;
        self.speculative = s;
        self.dirty_start = 0;
        self.dirty_len = 0;
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        let scalar = if self.direct_commit {
            &self.speculative
        } else {
            &self.primary
        };
        scalar.quiet(scalar.controls.effective_ref().flags.freeze && !self.releasing)
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative
            .quiet(self.speculative.controls.effective_ref().flags.freeze && !self.releasing)
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| !self.open && !old.open && self.rate == old.rate)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            if self.scratch.len() == old.scratch.len() {
                let start =
                    (old.primary.next + old.scratch.len() - old.primary.valid) % old.scratch.len();
                Self::copy_interval(&old.scratch, &mut self.scratch, start, old.primary.valid);
                self.inherit_scalars(old.primary, old.settings);
            } else {
                // Cross-tier inheritance: copy the most recent chronological frames
                // that fit the new ring and re-index cursor/valid/nonzero cleanly.
                let new_len = self.scratch.len();
                let old_len = old.scratch.len();
                let copy_len = old.primary.valid.min(new_len);
                let start = (old.primary.next + old_len - copy_len) % old_len;
                let first = copy_len.min(old_len - start);
                self.scratch[..first].copy_from_slice(&old.scratch[start..start + first]);
                self.scratch[first..copy_len].copy_from_slice(&old.scratch[..copy_len - first]);
                let mut inherited = old.primary;
                inherited.next = copy_len % new_len;
                inherited.valid = copy_len;
                if copy_len < old.primary.valid {
                    inherited.nonzero = self.scratch[..copy_len]
                        .iter()
                        .filter(|f| **f != [0.0; 2])
                        .count();
                }
                let max_time = self.max_delay_frames();
                inherited.times = [
                    inherited.times[0].min(max_time),
                    inherited.times[1].min(max_time),
                ];
                inherited.old_times = [
                    inherited.old_times[0].min(max_time),
                    inherited.old_times[1].min(max_time),
                ];
                self.inherit_scalars(inherited, old.settings);
            }
            self.primary.stale_slots = true;
            self.speculative.stale_slots = true;
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        let same_len = old
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|o| self.scratch.len() == o.scratch.len());
        if !same_len {
            self.inherit_from(old);
            if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
                old.reset();
            }
            return;
        }
        if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
            std::mem::swap(&mut self.undo, &mut old.undo);
            std::mem::swap(&mut self.scratch, &mut old.scratch);
            self.inherit_scalars(old.primary, old.settings);
            old.reset();
        }
    }
    fn can_fork_timing_without_signal_history_from(
        &self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.pristine
                && self.primary.valid == 0
                && self.speculative.valid == 0
                && !self.open
                && !old.open
                && !old.releasing
                && self.rate == old.rate
                && self.settings == old.settings
                && !self.settings.flag(FREEZE)
                && !old.primary.controls.effective_ref().flags.freeze
                && self.undo.len() == old.undo.len()
                && self.scratch.len() == old.scratch.len()
        })
    }
    fn fork_timing_without_signal_history_from(
        &mut self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        if !self.can_fork_timing_without_signal_history_from(previous) {
            return false;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let mut controls = self.primary.controls;
        controls.inherit(&old.primary.controls);
        let mut scalar = old.primary;
        scalar.controls = controls;
        scalar.nonzero = 0;
        scalar.filters = scalar.filters.map(BandPass::without_signal_memory);
        self.primary = scalar;
        self.speculative = scalar;
        self.dirty_start = scalar.next;
        self.dirty_len = 0;
        self.pristine = false;
        true
    }
    fn can_split_tail_input_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_fork_timing_without_signal_history_from(previous)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
