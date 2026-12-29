//! Interactive transport click; samples are allocated/prepared on control.
//! Eight mono hits total 282 ms, at most 216,576 sample bytes at 192 kHz.
//! The click is mixed after Main processing, so it passes through a mono delay
//! ring of exactly the graph's Main output latency: a click scheduled at content
//! frame F is heard with the music of F. The ring holds at most
//! `MAX_COMPENSATION_FRAMES` samples (256 KiB) and is empty at zero latency.
//! It delays the output stream itself, so loop wraps need no special case.
//! All buffers are retained by Playback through callback retirement and freed on
//! control with the owning graph, separately from Session runtime/preroll
//! scratch. Preroll and linear export do not allocate or mix this click.
use crate::{Frame, Invalid, PreparedTempoMap};
use hex_project::{BeatTime, LoopRegion, MeterMap};

mod scene;
mod sounds;
pub use hex_project::{MetronomePattern, MetronomeSettings, MetronomeSound};
pub use scene::MetronomeLoop;
use sounds::{Hit, Sounds};

/// One native output quantum. The device splits larger buffers before rendering.
pub const METRONOME_BLOCK_FRAMES: usize = 256;

/// A separate mono send within the existing prepared allocation. One block
/// can contain multiple transport parts and streamed renders of this graph.
struct MonitorClick {
    samples: [f32; METRONOME_BLOCK_FRAMES],
    start: usize,
    cursor: usize,
}

pub(super) struct Metronome {
    monitor: Option<MonitorClick>,
    sounds: Sounds,
    rate: u32,
    settings: MetronomeSettings,
    gain: f32,
    hit: Hit,
    hit_gain: f32,
    enabled: bool,
    // A cursor outside the current hit (including usize::MAX) is silent.
    sample: usize,
    expected_frame: Option<u64>,
    /// Main-latency delay ring; `delay.len()` is the latency in frames.
    delay: Vec<f32>,
    delay_cursor: usize,
    /// The ring may hold nonzero samples, so a reset must clear it. This avoids
    /// a full clear on every stopped block.
    delay_dirty: bool,
}

impl Metronome {
    pub(super) fn visit_candidate_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        let Self {
            monitor: _,
            sounds:
                Sounds {
                    wood,
                    accent,
                    click,
                    kick,
                    hat,
                    low,
                    high,
                    both,
                },
            rate: _,
            settings: _,
            gain: _,
            hit: _,
            hit_gain: _,
            enabled: _,
            sample: _,
            expected_frame: _,
            delay,
            delay_cursor: _,
            delay_dirty: _,
        } = self;
        for samples in [wood, accent, click, kick, hat, low, high, both] {
            ledger.vec(samples)?;
        }
        if delay.capacity() > 0 {
            ledger.vec(delay)?;
        }
        Ok(())
    }
    /// Prepare the click for a graph whose Main output arrives `latency_frames`
    /// after its content frame.
    pub(super) fn prepare(rate: u32, latency_frames: u32) -> Result<Self, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            return Err(Invalid("metronome sample rate must be 8000..192000 hz"));
        }
        if latency_frames > crate::compensation::MAX_COMPENSATION_FRAMES {
            return Err(Invalid(
                "metronome latency exceeds the compensation frame limit",
            ));
        }
        let mut delay = Vec::new();
        delay
            .try_reserve_exact(latency_frames as usize)
            .map_err(|_| Invalid("metronome delay allocation refused"))?;
        delay.resize(latency_frames as usize, 0.0);
        Ok(Self {
            monitor: None,
            sounds: Sounds::prepare(rate)?,
            rate,
            settings: MetronomeSettings::default(),
            gain: 1.0,
            hit: Hit::Wood,
            hit_gain: 1.0,
            enabled: false,
            sample: usize::MAX,
            expected_frame: None,
            delay,
            delay_cursor: 0,
            delay_dirty: false,
        })
    }

    pub(super) fn begin_monitor(&mut self, frames: usize) -> bool {
        self.monitor = (frames <= METRONOME_BLOCK_FRAMES
            && self.enabled
            && self.settings.sound != MetronomeSound::Custom)
            .then_some(MonitorClick {
                samples: [0.0; METRONOME_BLOCK_FRAMES],
                start: 0,
                cursor: 0,
            });
        self.monitor.is_some()
    }

    pub(super) fn monitor_part(&mut self, frames: usize) -> Option<&mut [f32]> {
        let send = self.monitor.as_mut()?;
        // Paused parts are silent but still occupy their output range.
        let end = send.start.checked_add(frames)?;
        let samples = send.samples.get_mut(send.start..end)?;
        send.start = end;
        send.cursor = end;
        Some(samples)
    }

    pub(super) fn finish_monitor(&mut self, output: &mut [f32]) {
        if let Some(send) = &self.monitor
            && let Some(samples) = send.samples.get(..output.len())
        {
            output.copy_from_slice(samples);
        }
        self.monitor = None;
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Latch the sound at the next pulse. Keep any current tail in its own voice.
    pub(super) fn set_settings(&mut self, settings: MetronomeSettings) {
        if settings.sound == MetronomeSound::Custom && self.settings.sound != settings.sound {
            // The output owns custom audio. Clear any pending built-in hit.
            self.reset();
        }
        self.settings = settings;
        if self.expected_frame.is_none() {
            self.gain = settings.gain();
        }
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.reset();
        }
        self.enabled = enabled;
    }

    /// Bounded: clears at most the latency ring, and only when it may hold a
    /// click. Stop, seek and graph epoch changes reset the Main delays too.
    pub(super) fn reset(&mut self) {
        self.reset_generator();
        self.gain = self.settings.gain();
        if self.delay_dirty {
            self.delay.fill(0.0);
            self.delay_cursor = 0;
            self.delay_dirty = false;
        }
    }

    fn reset_generator(&mut self) {
        self.sample = usize::MAX;
        self.expected_frame = None;
    }

    /// A compatible handoff keeps the in-flight click and its delayed samples.
    /// Copying the ring is bounded by the latency and does not allocate.
    pub(super) fn inherit(&mut self, previous: &Self, same_timing: bool) {
        self.enabled = previous.enabled;
        self.settings = previous.settings;
        if same_timing && self.rate == previous.rate && self.delay.len() == previous.delay.len() {
            self.sample = previous.sample;
            self.hit = previous.hit;
            self.hit_gain = previous.hit_gain;
            self.gain = previous.gain;
            self.expected_frame = previous.expected_frame;
            self.delay.copy_from_slice(&previous.delay);
            self.delay_cursor = previous.delay_cursor;
            self.delay_dirty = previous.delay_dirty;
        } else {
            self.delay_dirty = true;
            self.reset();
        }
    }

    /// Preserve the in-flight delayed click ring across a warm quantized jump
    /// while re-anchoring `expected_frame` so the destination downbeat triggers.
    pub(super) fn inherit_for_quantized_jump(&mut self, previous: &Self) {
        self.inherit(previous, true);
        self.expected_frame = None;
    }

    /// Push one undelayed click sample and return the one now audible.
    fn delayed(&mut self, sample: f32) -> f32 {
        let Some(slot) = self.delay.get_mut(self.delay_cursor) else {
            return sample;
        };
        let audible = std::mem::replace(slot, sample);
        self.delay_cursor += 1;
        if self.delay_cursor == self.delay.len() {
            self.delay_cursor = 0;
        }
        if sample != 0.0 {
            self.delay_dirty = true;
        }
        audible
    }

    /// Arrangement transport beat is the click clock, including Session routes.
    /// Loop wraps cut the old tail before delay; exact loop-start pulses retrigger. Meter
    /// denominator beats start at each marker, with a stronger first beat/bar.
    pub(super) fn mix(
        &mut self,
        timing: &PreparedTempoMap,
        meter: &MeterMap,
        mut frame: u64,
        region: Option<LoopRegion>,
        output: &mut [Frame],
    ) {
        if !self.enabled || self.settings.sound == MetronomeSound::Custom || output.is_empty() {
            return;
        }
        let region = region.filter(|region| region.enabled() && frame < region.end());
        let mut offset = 0;
        while offset < output.len() {
            if let Some(region) = region
                && frame >= region.end()
            {
                frame = region.start() + (frame - region.start()) % (region.end() - region.start());
            }
            let remaining = output.len() - offset;
            let count = region.map_or(remaining, |region| {
                remaining.min(usize::try_from(region.end() - frame).unwrap_or(usize::MAX))
            });
            if self.expected_frame != Some(frame) {
                // A loop wrap or other content jump restarts the click clock,
                // but already-delayed clicks still sound with the music that
                // is in flight through Main processing.
                self.reset_generator();
            }
            self.mix_span(timing, meter, frame, &mut output[offset..offset + count]);
            offset += count;
            let Some(end) = frame.checked_add(count as u64) else {
                self.reset_generator();
                return;
            };
            frame = end;
            self.expected_frame = Some(frame);
        }
    }

    fn mix_span(
        &mut self,
        timing: &PreparedTempoMap,
        meter: &MeterMap,
        start: u64,
        output: &mut [Frame],
    ) {
        // Even a 1/64 bar at 1000 bpm and 8 kHz spans 30 frames for at most
        // 16 steps, apart from the bounded meter-marker boundaries.
        let sound = self.settings.sound;
        let mut next = timing
            .beat_lower_bound_for_frame(start)
            .ok()
            .and_then(|raw| u64::try_from(raw).ok())
            .and_then(|raw| next_pulse(timing, meter, raw, sound));
        let mut offset = 0;
        while let Some((beat, frame, index)) = next {
            if let Some(at) = frame.checked_sub(start) {
                if at >= output.len() as u64 {
                    break;
                }
                if let Some(hit) = sounds::hit(sound, index) {
                    let at = at as usize;
                    self.mix_tail(&mut output[offset..at]);
                    offset = at;
                    self.sample = 0;
                    (self.hit, self.hit_gain) = hit;
                }
            }
            next = beat
                .raw()
                .checked_add(1)
                .and_then(|raw| next_pulse(timing, meter, raw, sound));
        }
        self.mix_tail(&mut output[offset..]);
    }

    fn mix_tail(&mut self, output: &mut [Frame]) {
        let target = self.settings.gain();
        // Five milliseconds per unit of gain prevents steps during live edits.
        let step = 200.0 / self.rate as f32;
        for frame in output {
            let click = match self.sounds.samples(self.hit).get(self.sample) {
                Some(sample) => {
                    self.sample += 1;
                    *sample * self.hit_gain
                }
                None => 0.0,
            };
            if self.gain != target {
                self.gain += (target - self.gain).clamp(-step, step);
            }
            let audible = self.delayed(click) * self.gain;
            if let Some(send) = &mut self.monitor
                && let Some(sample) = send.samples.get_mut(send.cursor)
            {
                *sample = audible;
                send.cursor += 1;
            } else {
                frame[0] += audible;
                frame[1] += audible;
            }
        }
    }
}

fn next_pulse(
    timing: &PreparedTempoMap,
    meter: &MeterMap,
    raw: u64,
    sound: MetronomeSound,
) -> Option<(BeatTime, u64, u16)> {
    let points = meter.points();
    let index = points
        .partition_point(|point| point.beat().raw() <= raw)
        .saturating_sub(1);
    let point = points.get(index)?;
    let beat = u128::from(4 * BeatTime::ONE.raw() / u64::from(point.meter().denominator()));
    let beats = u128::from(point.meter().numerator());
    let delta = u128::from(raw - point.beat().raw());
    let (offset, position) = if let MetronomeSound::Pattern(pattern) = sound {
        let period = beat * beats * u128::from(pattern.bars());
        let steps = u128::from(pattern.steps());
        // Find the first grid point at or after raw. Scale from the meter
        // marker each time so non-divisible step counts never accumulate drift.
        let ordinal = (delta * steps).div_ceil(period);
        (ordinal * period / steps, ordinal % steps)
    } else {
        let divisions = if matches!(sound, MetronomeSound::KickHat | MetronomeSound::LowHigh) {
            2
        } else {
            1
        };
        let step = beat / divisions;
        let ordinal = delta.div_ceil(step);
        (ordinal * step, ordinal % (beats * divisions))
    };
    let candidate = u128::from(point.beat().raw()) + offset;
    let next_marker = points.get(index + 1).map(|point| point.beat().raw());
    let (raw, position) =
        if let Some(marker) = next_marker.filter(|marker| u128::from(*marker) <= candidate) {
            (marker, 0)
        } else {
            (
                u64::try_from(candidate).ok()?,
                u16::try_from(position).ok()?,
            )
        };
    let beat = BeatTime::from_raw(raw);
    Some((beat, timing.beat_to_frame(beat).ok()?, position))
}

#[cfg(test)]
mod latency_tests;
#[cfg(test)]
mod tests;
