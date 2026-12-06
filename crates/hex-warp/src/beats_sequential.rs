//! Sequential control-side scheduling for bounded Beats transient-anchored WSOLA warp.
//!
//! Supports `Tail::Forward`, `Tail::Alternating`, `Tail::Off`, `decay: 0..=100`,
//! `division_frames`, explicit `attacks`, unity copy/decay, and automatic streaming
//! transient detection over arbitrary streamed `TimeMap` extents up to
//! `MAX_STREAMED_OUTPUT_FRAMES` within `MAX_SCRATCH_BYTES = 32 MiB`.
//!
//! All core Beats DSP (onset scanning, WSOLA bed synthesis, candidate search,
//! `Tail::Off` stop synthesis, chosen-group synthesis, and reflection) lives in
//! `crate::beats` and is shared directly with resident `beats::render`.
pub(crate) mod checkpoint;
mod chosen;
mod physical;
mod state;
mod stop;
mod unity;

pub use self::checkpoint::BeatsCheckpoint;
use self::state::{
    ChosenPhase, ChosenStreamState, EnginePhase, PhysicalPhase, PhysicalStreamState, StopPhase,
};
use crate::{
    Error, Frame, GranularOverlap, GranularSource, MAX_POINTS, MAX_SCRATCH_BYTES,
    MAX_STREAMED_OUTPUT_FRAMES, MAX_WORK_UNITS, Mode, Q32, Resampler, Tail, TimeMap, V2_MAX_TAPS,
    Work,
    beats::{
        Anchor, AttackGuardStep, BeatsSource, Boundary, CancelBudget, Correlation, OverlapSink,
        compute_anchor_guards, decay_scale,
        groups::{
            GroupCursor, GroupHistory, GroupPassChunk, GroupPlanInput, next_group_history,
            plan_group, step_group_first_pass,
        },
        is_unity_map,
        onsets::{MAX_CACHED_LOOP_REGION, OnsetScanner},
        plan::ChosenStreamConfig,
        push_physical_anchor, step_attack_guard,
        stop::{AttackBounds, StopChunk, StopSegmentConfig, plan_stop_segment, step_stop_chunk},
        synthesis::{
            BedContext, BedState, BoundaryView, Continuation, DrainedHistory, Span, init_bed,
            step_bed,
        },
    },
    finite,
    granular_sequential::next_renderer_id,
    resample::Bandlimited,
};

/// Maximum source-frame lookahead when searching for the next physical attack on a
/// long non-looping file before inserting a bounded virtual split. Any segment within
/// this horizon matches resident `beats::render` bit-for-bit.
const MAX_SEGMENT_HORIZON_FRAMES: u64 = 262_144;
const COPY_CHUNK_FRAMES: u64 = 1_024;
const FIRST_PASS_CHUNK_FRAMES: u64 = 512;
const TAP_WINDOW_PAD: i128 = (V2_MAX_TAPS / 2 + 2) as i128;

/// Contiguous preloaded source slice in bounded caller-owned `scratch` memory.
/// Serves all in-window tap reads in O(1) without per-tap `source.frame()` calls,
/// falling back to `source.frame()` only for out-of-window indices.
pub(super) struct ScratchWindow<'a> {
    start: i128,
    data: &'a [[f64; 2]],
}

impl<'a> ScratchWindow<'a> {
    pub(super) fn load<S: GranularSource>(
        source: &mut S,
        scratch: &'a mut [[f64; 2]],
        start: i128,
        end: i128,
    ) -> Result<Option<Self>, S::Error> {
        if end <= start {
            return Ok(None);
        }
        let Ok(len) = usize::try_from(end - start) else {
            return Ok(None);
        };
        if len > scratch.len() {
            return Ok(None);
        }
        let slice = &mut scratch[..len];
        source.window(start, slice)?;
        Ok(Some(Self { start, data: slice }))
    }

    pub(super) fn load_tap_window<S: GranularSource>(
        source: &mut S,
        scratch: &'a mut [[f64; 2]],
        pos_start: f64,
        pos_end: f64,
        min_bound: i128,
        max_bound: i128,
    ) -> Result<Option<Self>, S::Error> {
        let win_start = (pos_start.floor() as i128 - TAP_WINDOW_PAD).max(min_bound);
        let win_end = (pos_end.ceil() as i128 + TAP_WINDOW_PAD).min(max_bound) + 1;
        Self::load(source, scratch, win_start, win_end)
    }

    #[inline]
    pub(super) fn frame<S: GranularSource>(
        &self,
        at: i128,
        source: &mut S,
    ) -> Result<[f64; 2], S::Error> {
        if at >= self.start {
            let idx = (at - self.start) as usize;
            if let Some(&sample) = self.data.get(idx) {
                return Ok(sample);
            }
        }
        source.frame(at)
    }
}

/// Zero-overhead adapter exposing any [`GranularSource`] as a [`BeatsSource`].
pub(super) struct StreamSource<'a, S>(pub(super) &'a mut S);

impl<S: GranularSource> GranularSource for StreamSource<'_, S> {
    type Error = S::Error;

    #[inline]
    fn frame(&mut self, position: i128) -> Result<[f64; 2], Self::Error> {
        self.0.frame(position)
    }

    #[inline]
    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
        self.0.window(start, output)
    }
}

impl<S: GranularSource> BeatsSource for StreamSource<'_, S> {}

/// [`BeatsSource`] adapter backed by an optional preloaded [`ScratchWindow`].
pub(super) struct WindowedSource<'a, S> {
    pub(super) source: &'a mut S,
    pub(super) window: Option<ScratchWindow<'a>>,
}

impl<S: GranularSource> GranularSource for WindowedSource<'_, S> {
    type Error = S::Error;

    #[inline]
    fn frame(&mut self, position: i128) -> Result<[f64; 2], Self::Error> {
        match &self.window {
            Some(win) => win.frame(position, self.source),
            None => self.source.frame(position),
        }
    }

    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
        self.source.window(start, output)
    }
}

impl<S: GranularSource> BeatsSource for WindowedSource<'_, S> {}

/// [`OverlapSink`] adapter pairing sequential [`GranularOverlap`] with [`DrainedHistory`].
pub(super) struct SequentialOverlap<'a> {
    pub(super) overlap: &'a mut GranularOverlap,
    pub(super) history: &'a DrainedHistory,
}

impl OverlapSink for SequentialOverlap<'_> {
    #[inline]
    fn preview(&self, frame: i128) -> Option<[f64; 2]> {
        self.overlap.preview(frame)
    }

    #[inline]
    fn reference(&self, frame: i128) -> Option<[f64; 2]> {
        self.history.reference(self.overlap, frame)
    }

    #[inline]
    fn add(&mut self, frame: i128, sample: [f64; 2], weight: f64) -> Result<(), Error> {
        self.overlap.add(frame, sample, weight)
    }

    #[inline]
    fn add_correlated(
        &mut self,
        frame: i128,
        sample: [f64; 2],
        weight: f64,
        corr: Correlation,
    ) -> Result<(), Error> {
        self.overlap.add_correlated(
            frame,
            sample,
            weight,
            corr.correlation,
            corr.previous_mean,
            corr.next_mean,
        )
    }
}

/// Parameters for a sequential Beats transient-anchored WSOLA render.
pub struct SequentialBeatsConfig {
    pub map: TimeMap,
    pub sample_rate: u32,
    pub mode: Mode,
    pub pitch_cents: i16,
    pub resampler: Resampler,
    pub region_length: u64,
    pub looping: bool,
    pub attacks: Vec<u64>,
}

/// Bounded control-side Beats scheduler and overlap owner.
///
/// Each `advance` performs one bounded onset-scan chunk, WSOLA grain, attack guard,
/// or copy chunk. Drain every completed frame before advancing again. Do not run on
/// an audio callback.
pub struct SequentialBeats {
    config: SequentialBeatsConfig,
    owner: u64,
    bank: Option<Bandlimited>,
    overlap: GranularOverlap,
    history: DrainedHistory,
    scanner: Option<OnsetScanner>,
    total: u64,
    pitch: f64,
    division_frames: Option<u64>,
    tail: Tail,
    decay: u8,
    source_only: bool,
    first_source_q32: i128,
    end_source_q32: i128,
    last_cycle: i128,
    physical_anchors: Vec<Anchor>,
    chosen_boundaries: Vec<Boundary>,
    env_boundaries: Vec<Boundary>,
    bed_boundaries: Vec<Boundary>,
    physical_stream: PhysicalStreamState,
    chosen_stream: ChosenStreamState,
    phase: EnginePhase,
    ready_end: u64,
    max_source_frames: usize,
    pristine: bool,
    poisoned: bool,
}

impl SequentialBeats {
    /// Validate configuration and allocate only bounded filter, scanner, and overlap state.
    pub fn new(
        config: SequentialBeatsConfig,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        let Mode::Beats {
            division_frames,
            tail,
            decay,
        } = config.mode
        else {
            return Err(Error::Invalid("invalid sequential beats mode"));
        };
        if decay > 100 || division_frames == Some(0) {
            return Err(Error::Invalid("invalid transient division or decay"));
        }
        if !crate::is_supported_warp_sample_rate(config.sample_rate)
            || config.region_length == 0
            || config.region_length > MAX_STREAMED_OUTPUT_FRAMES
        {
            return Err(Error::Invalid("invalid sequential beats source"));
        }
        if config.attacks.len() > MAX_POINTS
            || config.attacks.capacity() > MAX_POINTS
            || (!config.attacks.is_empty() && config.attacks.first() != Some(&0))
            || config
                .attacks
                .iter()
                .any(|&frame| frame >= config.region_length)
            || config.attacks.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Error::Invalid(
                "explicit beat attacks must be sorted within the source region and begin at zero",
            ));
        }
        config
            .map
            .validate_stretch(config.mode, config.pitch_cents)?;
        let Some((first_seg, rest_segs)) = config.map.segments().split_first() else {
            return Err(Error::Invalid("empty beats map"));
        };
        let last_seg = rest_segs.last().unwrap_or(first_seg);
        let total = last_seg.output_end;
        if total == 0 || total > MAX_STREAMED_OUTPUT_FRAMES {
            return Err(Error::Invalid("invalid sequential beats extent"));
        }
        let pitch = 2.0_f64.powf(f64::from(config.pitch_cents) / 1_200.0);
        let unity = is_unity_map(&config.map, pitch);
        let source_only = !config.attacks.is_empty() || division_frames.is_some();
        let owner = next_renderer_id()?;
        let max_grain = (config.sample_rate as usize / 20).max(4);
        let ring = if unity && decay == 100 {
            COPY_CHUNK_FRAMES as usize + 4
        } else {
            max_grain * 2 + 4
        };
        let overlap = GranularOverlap::new(total, ring)?;
        let history = DrainedHistory::new(config.sample_rate)?;
        let bank = if unity {
            None
        } else {
            let mut work = Work {
                cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler: config.resampler,
            };
            work.check(0)?;
            Some(Bandlimited::new(pitch, &mut work)?)
        };
        let needs_scanner = !(unity && (decay == 100 || source_only));
        let scanner = if needs_scanner {
            Some(OnsetScanner::new(
                config.sample_rate,
                config.region_length,
                config.looping,
            )?)
        } else {
            None
        };
        let first_source_q32 = first_seg.source_start_q32;
        let end_source_q32 = last_seg.source_end_q32;
        let region = i128::from(config.region_length);
        let raw_first_cycle = first_source_q32.div_euclid(Q32).div_euclid(region);
        let first_cycle = if config.looping {
            raw_first_cycle
        } else {
            raw_first_cycle.max(0)
        };
        let last_cycle = end_source_q32.div_euclid(Q32).div_euclid(region);
        let phase = if unity && decay == 100 {
            EnginePhase::UnityCopy { cursor: 0 }
        } else if unity {
            EnginePhase::UnityDecay {
                cursor: 0,
                seg_index: 0,
            }
        } else if source_only {
            EnginePhase::Chosen(ChosenPhase::NeedGroup {
                group_index: 0,
                history: GroupHistory::INITIAL,
                cursor: GroupCursor::new(),
            })
        } else if tail == Tail::Off {
            EnginePhase::Stop(StopPhase::NeedSegment {
                seg_index: 0,
                previous_gap: false,
                prev_seg_source: first_source_q32 as f64 / Q32 as f64,
            })
        } else {
            EnginePhase::Physical(PhysicalPhase::NeedFirst)
        };
        let max_source_frames = (((config.sample_rate as f64 / 25.0).max(4.0) * pitch)
            .ceil()
            .max(4096.0) as usize)
            + V2_MAX_TAPS
            + 8;
        let mut bed_boundaries = Vec::new();
        if matches!(phase, EnginePhase::Physical(_)) {
            bed_boundaries
                .try_reserve_exact(32)
                .map_err(|_| Error::Allocation)?;
        }
        let result = Self {
            config,
            owner,
            bank,
            overlap,
            history,
            scanner,
            total,
            pitch,
            division_frames,
            tail,
            decay,
            source_only,
            first_source_q32,
            end_source_q32,
            last_cycle,
            physical_anchors: Vec::new(),
            chosen_boundaries: Vec::new(),
            env_boundaries: Vec::new(),
            bed_boundaries,
            physical_stream: PhysicalStreamState {
                next_cycle: first_cycle,
                next_onset_local: 0,
                emitted_first: false,
                emitted_last: false,
                last_emitted_source: first_source_q32.div_euclid(Q32),
            },
            chosen_stream: ChosenStreamState::new(first_cycle, first_source_q32),
            phase,
            ready_end: 0,
            max_source_frames,
            pristine: true,
            poisoned: false,
        };
        let aggregate = result
            .backing_bytes()
            .and_then(|bytes| {
                max_source_frames
                    .checked_mul(std::mem::size_of::<[f64; 2]>())
                    .and_then(|scratch| bytes.checked_add(scratch))
            })
            .ok_or(Error::ScratchLimit)?;
        if aggregate > MAX_SCRATCH_BYTES {
            return Err(Error::ScratchLimit);
        }
        Ok(result)
    }

    pub fn is_pristine(&self) -> bool {
        !self.poisoned && self.pristine && self.position() == 0
    }

    pub fn total_frames(&self) -> u64 {
        self.total
    }

    pub fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    pub fn max_source_frames(&self) -> usize {
        self.max_source_frames
    }

    pub fn available(&self) -> usize {
        (self.ready_end - self.overlap.position()) as usize
    }

    pub fn position(&self) -> u64 {
        self.overlap.position()
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn is_complete(&self) -> bool {
        !self.poisoned && self.position() == self.total
    }

    /// Retained heap allocations, excluding this inline object.
    pub fn backing_bytes(&self) -> Option<usize> {
        let mut total = self
            .config
            .map
            .backing_bytes()?
            .checked_add(
                self.config
                    .attacks
                    .capacity()
                    .checked_mul(std::mem::size_of::<u64>())?,
            )?
            .checked_add(self.overlap.backing_bytes()?)?
            .checked_add(self.history.backing_bytes()?)?;
        if let Some(bank) = &self.bank {
            total = total.checked_add(bank.backing_bytes()?)?;
        }
        if let Some(scanner) = &self.scanner {
            total = total.checked_add(scanner.backing_bytes()?)?;
        }
        total = total.checked_add(
            self.physical_anchors
                .capacity()
                .checked_mul(std::mem::size_of::<Anchor>())?,
        )?;
        total = total.checked_add(
            self.chosen_boundaries
                .capacity()
                .checked_mul(std::mem::size_of::<Boundary>())?,
        )?;
        total = total.checked_add(
            self.env_boundaries
                .capacity()
                .checked_mul(std::mem::size_of::<Boundary>())?,
        )?;
        total = total.checked_add(
            self.bed_boundaries
                .capacity()
                .checked_mul(std::mem::size_of::<Boundary>())?,
        )?;
        Some(total)
    }

    /// Perform one bounded Beats synthesis or onset-scan step.
    pub fn advance<S: GranularSource>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<bool, S::Error> {
        if self.poisoned {
            return Err(Error::Invalid("beats renderer is poisoned").into());
        }
        if self.available() != 0 {
            return Err(Error::Invalid("beats output must be drained first").into());
        }
        if self.is_complete() {
            return Ok(false);
        }
        if scratch.len() < self.max_source_frames
            || self
                .backing_bytes()
                .and_then(|bytes| {
                    scratch
                        .len()
                        .checked_mul(std::mem::size_of::<[f64; 2]>())
                        .and_then(|n| bytes.checked_add(n))
                })
                .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit.into());
        }
        if cancel() {
            return Err(Error::Cancelled.into());
        }
        self.pristine = false;
        let step_result = match self.phase {
            EnginePhase::UnityCopy { cursor } => {
                self.step_unity_copy(cursor, source, scratch, cancel)
            }
            EnginePhase::UnityDecay { cursor, seg_index } => {
                self.step_unity_decay(cursor, seg_index, source, scratch, cancel)
            }
            EnginePhase::Physical(p) => self.step_physical(p, source, scratch, cancel),
            EnginePhase::Stop(p) => self.step_stop(p, source, scratch, cancel),
            EnginePhase::Chosen(p) => self.step_chosen(p, source, scratch, cancel),
        };
        if let Err(err) = step_result {
            self.poisoned = true;
            return Err(err);
        }
        Ok(true)
    }

    /// Drain at most `available()` frames, recording pre-decay history and applying
    /// logical segment decay envelopes when `decay < 100`.
    pub fn drain(&mut self, output: &mut [Frame]) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("beats renderer is poisoned"));
        }
        if output.len() > self.available() {
            return Err(Error::Invalid("beats drain exceeds completed frames"));
        }
        let start_pos = self.overlap.position();
        if let Err(error) = self.overlap.drain(output) {
            self.poisoned = true;
            return Err(error);
        }
        if self.decay == 100 || self.env_boundaries.len() < 2 {
            for frame in output.iter() {
                self.history.push(*frame);
            }
            return Ok(());
        }

        // Locate the initial envelope segment once and advance linearly with a
        // multiplicative per-sample decay step (resynced every 4096 samples to
        // bound floating-point drift on very long segments).
        let scale = decay_scale(self.decay);
        let last_seg = self.env_boundaries.len() - 1;
        let mut seg_idx = {
            let mut lo = 0;
            let mut hi = last_seg;
            while lo + 1 < hi {
                let mid = (lo + hi) / 2;
                if self.env_boundaries[mid].output <= start_pos {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        };
        let mut active_seg: Option<(u64, u64, f64, f64, f64, u32)> = None;

        for (i, frame) in output.iter_mut().enumerate() {
            self.history.push(*frame);
            let pos = start_pos + i as u64;
            while seg_idx + 1 < last_seg && self.env_boundaries[seg_idx + 1].output <= pos {
                seg_idx += 1;
                active_seg = None;
            }
            let a = self.env_boundaries[seg_idx].output;
            let b = self.env_boundaries[seg_idx + 1].output;
            if b > a && pos >= a && pos < b {
                let (seg_start, seg_end, rate, step_factor, gain, steps_since_sync) =
                    match active_seg {
                        Some(state) if state.0 == a && state.1 == b => state,
                        _ => {
                            let rate = scale / (b - a) as f64;
                            let step_factor = rate.exp();
                            let gain = (rate * (pos - a) as f64).exp();
                            (a, b, rate, step_factor, gain, 0_u32)
                        }
                    };
                match finite(frame.map(|x| f64::from(x) * gain)) {
                    Ok(scaled) => *frame = scaled,
                    Err(error) => {
                        self.poisoned = true;
                        return Err(error);
                    }
                }
                let next_steps = steps_since_sync + 1;
                let next_gain = if next_steps >= 4096 {
                    (rate * (pos + 1 - seg_start) as f64).exp()
                } else {
                    gain * step_factor
                };
                active_seg = Some((
                    seg_start,
                    seg_end,
                    rate,
                    step_factor,
                    next_gain,
                    if next_steps >= 4096 { 0 } else { next_steps },
                ));
            } else {
                active_seg = None;
            }
        }
        let cursor = self.overlap.position();
        let drop_count = self
            .env_boundaries
            .iter()
            .skip(1)
            .take(self.env_boundaries.len().saturating_sub(2))
            .take_while(|b| b.output <= cursor)
            .count();
        if drop_count > 0 {
            self.env_boundaries.drain(..drop_count);
        }
        Ok(())
    }

    pub(super) fn init_bed_state(
        &self,
        span: Span,
        continuation: Option<Continuation>,
    ) -> Result<Option<BedState>, Error> {
        init_bed(
            span,
            continuation,
            self.config.sample_rate,
            self.pitch,
            &self.config.map,
            self.history.previous(),
        )
    }

    pub(super) fn step_bed_state<S: GranularSource>(
        &mut self,
        bed: &mut BedState,
        use_chosen_boundaries: bool,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<bool, S::Error> {
        let Some(bank) = self.bank.as_ref() else {
            return Err(Error::Invalid("beats filter bank missing").into());
        };
        let boundaries = if use_chosen_boundaries {
            BoundaryView::Boundaries(&self.chosen_boundaries)
        } else {
            BoundaryView::Boundaries(&self.bed_boundaries)
        };
        let ctx = BedContext {
            sample_rate: self.config.sample_rate,
            mode: self.config.mode,
            pitch: self.pitch,
            map: &self.config.map,
            bank,
            boundaries,
        };
        let mut sink = SequentialOverlap {
            overlap: &mut self.overlap,
            history: &self.history,
        };
        let (ready, finished) = step_bed(
            bed,
            &ctx,
            &mut sink,
            &mut StreamSource(source),
            scratch,
            &mut CancelBudget(cancel),
        )?;
        self.ready_end = ready;
        Ok(finished)
    }

    fn record_env_boundary(&mut self, boundary: Boundary) -> Result<(), Error> {
        if self.decay == 100 {
            return Ok(());
        }
        if let Some(last) = self.env_boundaries.last()
            && last.output >= boundary.output
        {
            return Ok(());
        }
        self.env_boundaries
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        self.env_boundaries.push(boundary);
        Ok(())
    }
}
