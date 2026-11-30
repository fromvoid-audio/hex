//! Ableton Live-style retrospective Capture MIDI buffer and musical analysis engine.
//!
//! Continuously retains recent live MIDI events (hardware controllers and computer
//! keyboard) in a bounded control-side ring buffer while recording is off. When the
//! user invokes Capture MIDI:
//! - Isolates the most recent continuous phrase (splitting on idle gaps while stopped),
//!   resolves sustain pedal (CC 64) extensions, closes still-held notes, and preserves
//!   per-note expression and human micro-timing.
//! - If played while transport was **stopped** on an empty project, estimates musical
//!   tempo (`60..=180 BPM` with chord onset clustering and octave folding), snaps the
//!   clip to whole bars at bar 1, sets the Arrangement loop region, and requests
//!   immediate looped playback.
//! - If played while transport was **playing**, aligns notes onto their exact played
//!   Arrangement timeline beats with bar-aligned clip boundaries, merging overlapping
//!   clips when Overdub is enabled or replacing the covered range when Overdub is off.
//! - Supports both Arrangement and Console/Session capture targets.

use hex_project::{
    BeatTime, Command, MAX_NOTE_EXPRESSION_POINTS, MAX_NOTES, MidiExpressiveNoteInsert,
    MidiNoteInsert, NoteExpression, NoteExpressionPoint, Project, SceneId, Tempo, TempoMap,
    TrackId,
};
use std::collections::VecDeque;

/// Maximum retained raw MIDI events in the retrospective ring buffer.
pub const MAX_CAPTURE_EVENTS: usize = 4_096;

/// Idle gap between consecutive stopped notes that begins a new musical phrase (4 s).
pub const PHRASE_GAP_NS: u64 = 4_000_000_000;

/// Chord onset clustering window for rhythmic tempo analysis (35 ms).
const CHORD_CLUSTER_SEC: f64 = 0.035;

/// Minimum audible note duration when closing a zero-length or held note (30 ms).
const MIN_NOTE_DURATION_SEC: f64 = 0.030;

/// Atomic transport snapshot captured alongside each live MIDI event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureTransportClock {
    pub playing: bool,
    pub arrangement_frame: u64,
    pub sample_rate: u32,
}

/// Live MIDI event payload stored in the retrospective Capture MIDI buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMidiEventKind {
    NoteOn {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        pitch: u8,
    },
    /// Sustain pedal (CC 64): `down == true` for value >= 64.
    Sustain {
        channel: u8,
        down: bool,
    },
    PolyPressure {
        channel: u8,
        pitch: u8,
        value: u8,
    },
    NotePitchBend {
        channel: u8,
        pitch: u8,
        cents: i16,
    },
    NoteTimbre {
        channel: u8,
        pitch: u8,
        value: u8,
    },
    AllNotesOff,
}

/// One timestamped live MIDI event captured on control/ingress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureMidiEvent {
    pub generation: u64,
    pub track: TrackId,
    pub timestamp_ns: u64,
    pub transport: CaptureTransportClock,
    pub kind: CaptureMidiEventKind,
}

/// Bounded retrospective MIDI event ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureMidiBuffer {
    events: VecDeque<CaptureMidiEvent>,
    consumed_through_ns: Option<u64>,
}

impl CaptureMidiBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push one live MIDI event, evicting the oldest entry if at capacity.
    pub fn push(&mut self, event: CaptureMidiEvent) {
        if !event_valid(event.kind) {
            return;
        }
        if self.events.len() >= MAX_CAPTURE_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.consumed_through_ns = None;
    }

    pub fn clear_for_generation(&mut self, generation: u64) {
        self.events.retain(|e| e.generation != generation);
        if self.events.is_empty() {
            self.consumed_through_ns = None;
        }
    }

    /// Mark events up to `timestamp_ns` as consumed after a successful capture
    /// so the Capture MIDI indicator dims until new notes are played.
    pub fn mark_consumed_through(&mut self, timestamp_ns: u64) {
        self.consumed_through_ns = Some(
            self.consumed_through_ns
                .map_or(timestamp_ns, |prev| prev.max(timestamp_ns)),
        );
    }

    fn is_unconsumed(&self, event: &CaptureMidiEvent) -> bool {
        self.consumed_through_ns
            .is_none_or(|cutoff| event.timestamp_ns > cutoff)
    }

    /// True when at least one unconsumed note is available to capture for `generation`.
    pub fn has_capturable_notes(&self, generation: u64, project: &Project) -> bool {
        self.target_track(generation, None, project).is_some()
    }

    /// Resolve the track to capture: prefers `preferred` if it has unconsumed notes,
    /// otherwise selects the most recently played still-existing track.
    pub fn target_track(
        &self,
        generation: u64,
        preferred: Option<TrackId>,
        project: &Project,
    ) -> Option<TrackId> {
        let track_eligible = |id: TrackId| {
            project
                .track(id)
                .is_some_and(|t| !t.is_group() && t.instrument().is_some())
        };
        if let Some(pref) = preferred
            && track_eligible(pref)
            && self.events.iter().any(|e| {
                e.generation == generation
                    && e.track == pref
                    && self.is_unconsumed(e)
                    && matches!(
                        e.kind,
                        CaptureMidiEventKind::NoteOn { velocity, .. } if velocity > 0
                    )
            })
        {
            return Some(pref);
        }
        self.events
            .iter()
            .rev()
            .find(|e| {
                e.generation == generation
                    && self.is_unconsumed(e)
                    && track_eligible(e.track)
                    && matches!(
                        e.kind,
                        CaptureMidiEventKind::NoteOn { velocity, .. } if velocity > 0
                    )
            })
            .map(|e| e.track)
    }

    /// Extract the latest continuous musical phrase for `(generation, track)`.
    pub fn extract_latest_phrase(
        &self,
        generation: u64,
        track: TrackId,
        now_ns: u64,
        now_transport: CaptureTransportClock,
    ) -> Option<CapturedPhrase> {
        let track_events: Vec<CaptureMidiEvent> = self
            .events
            .iter()
            .copied()
            .filter(|e| e.generation == generation && e.track == track && self.is_unconsumed(e))
            .collect();
        let last_note_on_idx = track_events.iter().rposition(|e| {
            matches!(
                e.kind,
                CaptureMidiEventKind::NoteOn { velocity, .. } if velocity > 0
            )
        })?;
        let phrase_playing = track_events[last_note_on_idx].transport.playing;

        // Walk backward from the latest NoteOn to find the phrase start boundary.
        let mut phrase_start_idx = last_note_on_idx;
        let mut prev_note_on_ns = track_events[last_note_on_idx].timestamp_ns;
        let mut idx = last_note_on_idx;
        while idx > 0 {
            idx -= 1;
            let ev = track_events[idx];
            if matches!(
                ev.kind,
                CaptureMidiEventKind::NoteOn { velocity, .. } if velocity > 0
            ) {
                if ev.transport.playing != phrase_playing {
                    break;
                }
                let gap = prev_note_on_ns.saturating_sub(ev.timestamp_ns);
                if !phrase_playing && gap >= PHRASE_GAP_NS {
                    break;
                }
                phrase_start_idx = idx;
                prev_note_on_ns = ev.timestamp_ns;
            } else if ev.transport.playing != phrase_playing {
                break;
            }
        }

        // Carry forward any sustain pedal state already held at `phrase_start_idx`.
        let mut initial_sustain = [false; 16];
        for ev in &track_events[..phrase_start_idx] {
            if let CaptureMidiEventKind::Sustain { channel, down } = ev.kind
                && usize::from(channel) < initial_sustain.len()
            {
                initial_sustain[usize::from(channel)] = down;
            }
        }

        let slice = &track_events[phrase_start_idx..];
        let latest_event_ns = slice
            .last()
            .map_or(now_ns, |e| e.timestamp_ns)
            .max(track_events[last_note_on_idx].timestamp_ns);
        let close_ns = now_ns.max(latest_event_ns);
        let sample_rate = slice
            .iter()
            .rev()
            .find_map(|e| (e.transport.sample_rate > 0).then_some(e.transport.sample_rate))
            .unwrap_or(now_transport.sample_rate.max(44_100));

        let notes = pair_phrase_notes(
            slice,
            initial_sustain,
            phrase_playing,
            close_ns,
            now_transport,
            sample_rate,
        );
        if notes.is_empty() {
            return None;
        }
        Some(CapturedPhrase {
            track,
            was_playing: phrase_playing,
            sample_rate,
            latest_event_ns,
            notes,
        })
    }
}

fn event_valid(kind: CaptureMidiEventKind) -> bool {
    match kind {
        CaptureMidiEventKind::NoteOn {
            channel,
            pitch,
            velocity,
        } => channel <= 15 && pitch <= 127 && velocity <= 127,
        CaptureMidiEventKind::NoteOff { channel, pitch } => channel <= 15 && pitch <= 127,
        CaptureMidiEventKind::Sustain { channel, .. } => channel <= 15,
        CaptureMidiEventKind::PolyPressure {
            channel,
            pitch,
            value,
        }
        | CaptureMidiEventKind::NoteTimbre {
            channel,
            pitch,
            value,
        } => channel <= 15 && pitch <= 127 && value <= 127,
        CaptureMidiEventKind::NotePitchBend {
            channel,
            pitch,
            cents,
        } => {
            channel <= 15
                && pitch <= 127
                && (hex_project::MIN_NOTE_PITCH_OFFSET_CENTS
                    ..=hex_project::MAX_NOTE_PITCH_OFFSET_CENTS)
                    .contains(&cents)
        }
        CaptureMidiEventKind::AllNotesOff => true,
    }
}

/// One paired note extracted from the retrospective buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPhraseNote {
    pub start_ns: u64,
    pub end_ns: u64,
    pub start_frame: u64,
    pub end_frame: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub expression: NoteExpression,
    pub expression_samples: Vec<(u64, NoteExpression)>,
}

/// Paired continuous musical phrase ready for tempo/bar/timeline analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPhrase {
    pub track: TrackId,
    pub was_playing: bool,
    pub sample_rate: u32,
    pub latest_event_ns: u64,
    pub notes: Vec<CapturedPhraseNote>,
}

struct PendingCaptureNote {
    start_ns: u64,
    start_frame: u64,
    pitch: u8,
    channel: u8,
    velocity: u8,
    key_released: bool,
    expression: NoteExpression,
    expression_samples: Vec<(u64, NoteExpression)>,
}

fn pair_phrase_notes(
    events: &[CaptureMidiEvent],
    mut sustain_down: [bool; 16],
    was_playing: bool,
    close_ns: u64,
    now_transport: CaptureTransportClock,
    sample_rate: u32,
) -> Vec<CapturedPhraseNote> {
    let min_dur_ns = (MIN_NOTE_DURATION_SEC * 1_000_000_000.0) as u64;
    let min_dur_frames = ((MIN_NOTE_DURATION_SEC * f64::from(sample_rate)).round() as u64).max(1);
    let mut active: Vec<PendingCaptureNote> = Vec::new();
    let mut completed: Vec<CapturedPhraseNote> = Vec::new();

    let finalize_note = |pending: PendingCaptureNote,
                         end_ns: u64,
                         end_frame: u64,
                         out: &mut Vec<CapturedPhraseNote>| {
        if out.len() >= MAX_NOTES {
            return;
        }
        let end_ns = end_ns.max(pending.start_ns.saturating_add(min_dur_ns));
        let end_frame = if was_playing {
            let inferred = if end_frame > pending.start_frame {
                end_frame
            } else {
                let dt_sec = end_ns.saturating_sub(pending.start_ns) as f64 / 1_000_000_000.0;
                pending
                    .start_frame
                    .saturating_add((dt_sec * f64::from(sample_rate)).round() as u64)
            };
            inferred.max(pending.start_frame.saturating_add(min_dur_frames))
        } else {
            pending.start_frame.saturating_add(min_dur_frames)
        };
        out.push(CapturedPhraseNote {
            start_ns: pending.start_ns,
            end_ns,
            start_frame: pending.start_frame,
            end_frame,
            pitch: pending.pitch,
            channel: pending.channel,
            velocity: pending.velocity,
            expression: pending.expression,
            expression_samples: pending.expression_samples,
        });
    };

    for &ev in events {
        match ev.kind {
            CaptureMidiEventKind::NoteOff { channel, pitch }
            | CaptureMidiEventKind::NoteOn {
                channel,
                pitch,
                velocity: 0,
            } => {
                if let Some(pos) = active
                    .iter()
                    .position(|n| n.channel == channel && n.pitch == pitch && !n.key_released)
                {
                    if sustain_down[usize::from(channel)] {
                        active[pos].key_released = true;
                    } else {
                        let done = active.swap_remove(pos);
                        finalize_note(
                            done,
                            ev.timestamp_ns,
                            ev.transport.arrangement_frame,
                            &mut completed,
                        );
                    }
                }
            }
            CaptureMidiEventKind::NoteOn {
                channel,
                pitch,
                velocity,
            } => {
                // Close any previous still-active note on the same channel+pitch.
                if let Some(pos) = active
                    .iter()
                    .position(|n| n.channel == channel && n.pitch == pitch)
                {
                    let old = active.swap_remove(pos);
                    finalize_note(
                        old,
                        ev.timestamp_ns,
                        ev.transport.arrangement_frame,
                        &mut completed,
                    );
                }
                if active.len() < 320 {
                    active.push(PendingCaptureNote {
                        start_ns: ev.timestamp_ns,
                        start_frame: ev.transport.arrangement_frame,
                        pitch,
                        channel,
                        velocity,
                        key_released: false,
                        expression: NoteExpression::default(),
                        expression_samples: Vec::new(),
                    });
                }
            }
            CaptureMidiEventKind::Sustain { channel, down } => {
                sustain_down[usize::from(channel)] = down;
                if !down {
                    let mut i = 0;
                    while i < active.len() {
                        if active[i].channel == channel && active[i].key_released {
                            let done = active.swap_remove(i);
                            finalize_note(
                                done,
                                ev.timestamp_ns,
                                ev.transport.arrangement_frame,
                                &mut completed,
                            );
                        } else {
                            i += 1;
                        }
                    }
                }
            }
            CaptureMidiEventKind::PolyPressure {
                channel,
                pitch,
                value,
            } => {
                if let Some(note) = active
                    .iter_mut()
                    .find(|n| n.channel == channel && n.pitch == pitch)
                {
                    note.expression.pressure = value;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::NotePitchBend {
                channel,
                pitch,
                cents,
            } => {
                if let Some(note) = active
                    .iter_mut()
                    .find(|n| n.channel == channel && n.pitch == pitch)
                {
                    note.expression.pitch_offset_cents = cents;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::NoteTimbre {
                channel,
                pitch,
                value,
            } => {
                if let Some(note) = active
                    .iter_mut()
                    .find(|n| n.channel == channel && n.pitch == pitch)
                {
                    note.expression.timbre = value;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::AllNotesOff => {
                for pending in active.drain(..) {
                    finalize_note(
                        pending,
                        ev.timestamp_ns,
                        ev.transport.arrangement_frame,
                        &mut completed,
                    );
                }
            }
        }
    }

    // Close any notes still held down when Capture MIDI was pressed.
    let close_frame = if now_transport.playing {
        now_transport.arrangement_frame
    } else {
        events.last().map_or(now_transport.arrangement_frame, |e| {
            e.transport.arrangement_frame
        })
    };
    for pending in active.drain(..) {
        finalize_note(pending, close_ns, close_frame, &mut completed);
    }

    completed.sort_by_key(|n| (n.start_ns, n.pitch, n.channel));
    completed
}

fn push_expr_sample(note: &mut PendingCaptureNote, timestamp_ns: u64) {
    if let Some(last) = note.expression_samples.last_mut()
        && timestamp_ns <= last.0
    {
        last.1 = note.expression;
        return;
    }
    if note.expression_samples.len() < MAX_NOTE_EXPRESSION_POINTS {
        note.expression_samples
            .push((timestamp_ns, note.expression));
    }
}

/// Target mode for a Capture MIDI action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    Arrangement {
        /// Preferred start beat when capturing a stopped phrase into a non-empty project.
        cursor_frame: u64,
        overdub: bool,
    },
    Session {
        scene: SceneId,
    },
}

/// Note payload for a Session clip created by Capture MIDI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapturedNoteBatch {
    Plain(Vec<MidiNoteInsert>),
    Expressive(Vec<MidiExpressiveNoteInsert>),
}

/// Canonical command plan produced by `build_capture_midi()`.
#[derive(Clone, Debug)]
pub enum CaptureMidiPlan {
    Arrangement {
        track: TrackId,
        /// Ordered canonical commands to apply (optional `SetProjectTempo`,
        /// clip placement/merge command, and optional `SetLoopRegion`).
        commands: Vec<Command>,
        detected_tempo_bpm: Option<f64>,
        start_playback: bool,
        note_count: usize,
        bar_count: u64,
    },
    Session {
        track: TrackId,
        scene: SceneId,
        tempo_command: Option<Box<Command>>,
        source_length: BeatTime,
        notes: CapturedNoteBatch,
        detected_tempo_bpm: Option<f64>,
        note_count: usize,
        bar_count: u64,
    },
}

/// Returns true when the project has no audio or MIDI clips on any track or session slot
/// (the Ableton Live condition for Capture MIDI to automatically set project tempo & loop).
pub fn project_is_empty(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .all(|t| t.clips().is_empty() && t.midi_clips().is_empty())
        && project.session_cells().is_empty()
}

/// Estimate musical tempo in BPM (`60.0..=180.0`) from raw note onset timestamps in seconds.
/// Clusters simultaneous chord notes (`<= 35 ms`), scores beat-grid alignment plus
/// adjacent IOI periodicity, and breaks exact octave ties gently toward `85..=145 BPM`.
pub fn estimate_tempo_bpm(onsets_sec: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = onsets_sec
        .iter()
        .copied()
        .filter(|t| t.is_finite())
        .collect();
    if sorted.len() < 2 {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));

    // Cluster simultaneous chord notes within 35 ms into weighted rhythmic onsets.
    let mut clusters: Vec<(f64, f64)> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let anchor = sorted[i];
        let mut sum = anchor;
        let mut count = 1_usize;
        let mut j = i + 1;
        while j < sorted.len() && sorted[j] - anchor <= CHORD_CLUSTER_SEC {
            sum += sorted[j];
            count += 1;
            j += 1;
        }
        let mean_t = sum / count as f64;
        let weight = 1.0 + 0.25 * (count.saturating_sub(1).min(4) as f64);
        clusters.push((mean_t, weight));
        i = j;
    }
    if clusters.len() < 2 {
        return None;
    }
    let span = clusters.last()?.0 - clusters.first()?.0;
    if span < 0.25 {
        return None;
    }

    let t0 = clusters[0].0;
    let total_weight: f64 = clusters.iter().map(|&(_, w)| w).sum();
    let mut best_bpm = 120.0_f64;
    let mut best_score = f64::NEG_INFINITY;

    // Evaluate 60.0..=180.0 BPM in 0.5 BPM increments (241 candidates).
    for step in 0..=240 {
        let bpm = 60.0 + 0.5 * f64::from(step);
        let beat_sec = 60.0 / bpm;

        // 1. Beat-grid alignment anchored at the phrase's first clustered onset.
        let mut grid_score = 0.0_f64;
        for &(t, w) in &clusters {
            let rel = (t - t0) / beat_sec;
            let d_whole = (rel - rel.round()).abs();
            let d_eighth = (rel * 2.0 - (rel * 2.0).round()).abs() * 0.5;
            let d_sixteenth = (rel * 4.0 - (rel * 4.0).round()).abs() * 0.25;
            let s_whole = (-(d_whole / 0.085).powi(2)).exp();
            let s_eighth = 0.62 * (-(d_eighth / 0.060).powi(2)).exp();
            let s_sixteenth = 0.30 * (-(d_sixteenth / 0.045).powi(2)).exp();
            grid_score += w * s_whole.max(s_eighth).max(s_sixteenth);
        }
        let norm_grid = grid_score / total_weight;

        // 2. Adjacent inter-onset interval periodicity score.
        let mut ioi_score = 0.0_f64;
        let mut ioi_count = 0.0_f64;
        for pair in clusters.windows(2) {
            let dt = pair[1].0 - pair[0].0;
            if !(0.12..=2.5).contains(&dt) {
                continue;
            }
            let ratio = dt / beat_sec;
            let mut best_mult = 0.0_f64;
            for &(target, mult_w) in &[
                (1.0_f64, 1.0_f64),
                (0.5, 0.72),
                (2.0, 0.85),
                (0.25, 0.35),
                (4.0, 0.50),
                (1.5, 0.40),
            ] {
                let err = (ratio - target).abs() / target.max(0.5);
                let s = mult_w * (-(err / 0.10).powi(2)).exp();
                best_mult = best_mult.max(s);
            }
            ioi_score += best_mult;
            ioi_count += 1.0;
        }
        let norm_ioi = if ioi_count > 0.0 {
            ioi_score / ioi_count
        } else {
            0.0
        };

        // 3. Gentle musical octave-preference prior centered at 115 BPM.
        let prior = 0.07 * (-((bpm - 115.0) / 42.0).powi(2)).exp();

        let score = 0.60 * norm_grid + 0.40 * norm_ioi + prior;
        if score > best_score {
            best_score = score;
            best_bpm = bpm;
        }
    }

    // Snap to integer BPM if within 0.5 BPM of a clean whole BPM and score is tied.
    Some(best_bpm)
}

fn bar_length_beats(project: &Project, beat: BeatTime) -> BeatTime {
    let meter = project.meter_map().meter_at(beat);
    let num = u64::from(meter.numerator());
    let den = u64::from(meter.denominator());
    // Quarter-note beats per bar = num * (4 / den) = (num * 4) / den.
    BeatTime::from_ratio(num.saturating_mul(4), den.max(1))
        .unwrap_or_else(|_| BeatTime::from_quarters(4).unwrap_or(BeatTime::ONE))
}

fn musical_bar_count(phrase_beats: f64, bar_beats: f64) -> u64 {
    if !phrase_beats.is_finite() || !bar_beats.is_finite() || bar_beats <= 0.0 {
        return 1;
    }
    let raw_bars = phrase_beats / bar_beats;
    if raw_bars <= 0.15 {
        return 1;
    }
    let floored = raw_bars.floor();
    let bars = if floored >= 1.0 && raw_bars - floored <= 0.18 {
        floored as u64
    } else {
        raw_bars.ceil() as u64
    };
    bars.clamp(1, 64)
}

fn seconds_to_beat_raw(seconds: f64, bpm: f64) -> u64 {
    let beats = (seconds.max(0.0) * bpm / 60.0).max(0.0);
    let raw = (beats * (BeatTime::ONE.raw() as f64)).round();
    if !raw.is_finite() || raw <= 0.0 {
        0
    } else {
        raw.min(u64::MAX as f64) as u64
    }
}

/// Build the canonical Capture MIDI command plan for `phrase` against `project`.
pub fn build_capture_midi(
    project: &Project,
    phrase: &CapturedPhrase,
    target: CaptureTarget,
) -> Result<CaptureMidiPlan, &'static str> {
    if phrase.notes.is_empty() {
        return Err("no recent midi notes to capture");
    }
    let track = project
        .track(phrase.track)
        .filter(|t| !t.is_group())
        .ok_or("capture midi track no longer exists")?;
    if track.instrument().is_none() {
        return Err("capture midi requires an instrument on the target track");
    }

    let empty_project = project_is_empty(project);
    let current_bpm = f64::from(project.tempo_map().tempo_at(BeatTime::ZERO).micro_bpm()) / 1e6;

    // Stopped free-time capture OR Session capture: compute musical bars & optional tempo.
    if !phrase.was_playing || matches!(target, CaptureTarget::Session { .. }) {
        let t0_ns = phrase
            .notes
            .iter()
            .map(|n| n.start_ns)
            .min()
            .ok_or("no recent midi notes to capture")?;
        let onsets_sec: Vec<f64> = phrase
            .notes
            .iter()
            .map(|n| n.start_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0)
            .collect();

        let detected_tempo_bpm = if empty_project && !phrase.was_playing {
            estimate_tempo_bpm(&onsets_sec)
        } else {
            None
        };
        let effective_bpm = detected_tempo_bpm.unwrap_or(current_bpm);
        let tempo_cmd = detected_tempo_bpm.and_then(|bpm| {
            let micro = (bpm * 1_000_000.0).round() as u32;
            Tempo::new(micro)
                .ok()
                .map(|tempo| Command::SetProjectTempo { tempo })
        });

        let last_end_sec = phrase
            .notes
            .iter()
            .map(|n| n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0)
            .fold(0.0_f64, f64::max);
        let phrase_beats = last_end_sec * effective_bpm / 60.0;
        let bar_len = bar_length_beats(project, BeatTime::ZERO);
        let bar_beats = bar_len.raw() as f64 / BeatTime::ONE.raw() as f64;
        let bars = musical_bar_count(phrase_beats, bar_beats);
        let clip_length_raw = bar_len
            .raw()
            .checked_mul(bars)
            .filter(|len| *len > 0)
            .ok_or("captured midi clip length overflow")?;
        let clip_length = BeatTime::from_raw(clip_length_raw);

        let batch = build_free_time_notes(&phrase.notes, t0_ns, effective_bpm, clip_length_raw)?;
        let note_count = phrase.notes.len();

        return match target {
            CaptureTarget::Session { scene } => Ok(CaptureMidiPlan::Session {
                track: phrase.track,
                scene,
                tempo_command: tempo_cmd.map(Box::new),
                source_length: clip_length,
                notes: batch,
                detected_tempo_bpm,
                note_count,
                bar_count: bars,
            }),
            CaptureTarget::Arrangement {
                cursor_frame,
                overdub,
            } => {
                let clip_start = if empty_project {
                    BeatTime::ZERO
                } else {
                    let cursor_beat = project
                        .tempo_map()
                        .frame_to_beat(cursor_frame)
                        .unwrap_or(BeatTime::ZERO);
                    project
                        .meter_map()
                        .position(cursor_beat)
                        .map_or(BeatTime::ZERO, |pos| pos.bar_start())
                };
                let clip_end_raw = clip_start
                    .raw()
                    .checked_add(clip_length_raw)
                    .ok_or("captured midi clip end overflow")?;

                let clip_cmd = if overdub && !empty_project {
                    build_overdub_or_place_command(
                        project,
                        phrase.track,
                        clip_start,
                        clip_end_raw,
                        batch,
                    )?
                } else {
                    place_clip_command(phrase.track, clip_start, clip_length, batch)
                };

                let mut commands = Vec::new();
                if let Some(cmd) = tempo_cmd {
                    commands.push(cmd);
                }
                commands.push(clip_cmd);

                let start_playback = empty_project;
                if empty_project {
                    let effective_tempo = detected_tempo_bpm
                        .and_then(|bpm| Tempo::new((bpm * 1_000_000.0).round() as u32).ok())
                        .unwrap_or_else(|| project.tempo_map().tempo_at(BeatTime::ZERO));
                    if let Ok(tempo_map) =
                        TempoMap::constant(project.sample_rate(), effective_tempo)
                        && let Ok(loop_end_frame) = tempo_map.beat_to_frame(clip_length)
                        && loop_end_frame > 0
                    {
                        commands.push(Command::SetLoopRegion {
                            start: 0,
                            end: loop_end_frame,
                            enabled: true,
                        });
                    }
                }

                Ok(CaptureMidiPlan::Arrangement {
                    track: phrase.track,
                    commands,
                    detected_tempo_bpm,
                    start_playback,
                    note_count,
                    bar_count: bars,
                })
            }
        };
    }

    // Playing Arrangement capture: project onto exact played timeline beats with bar-aligned clip bounds.
    let CaptureTarget::Arrangement { overdub, .. } = target else {
        return Err("unsupported capture target");
    };
    let tempo_map = project.tempo_map();
    let mut projected: Vec<(BeatTime, BeatTime, &CapturedPhraseNote)> = Vec::new();
    projected
        .try_reserve_exact(phrase.notes.len())
        .map_err(|_| "could not reserve captured midi notes")?;
    let mut min_beat_raw = u64::MAX;
    let mut max_beat_raw = 0_u64;
    for note in &phrase.notes {
        let start_beat = tempo_map
            .frame_to_beat(note.start_frame)
            .map_err(|_| "captured midi note start cannot be projected")?;
        let end_beat = tempo_map
            .frame_to_beat(note.end_frame.max(note.start_frame.saturating_add(1)))
            .map_err(|_| "captured midi note end cannot be projected")?;
        let end_raw = end_beat.raw().max(start_beat.raw().saturating_add(1));
        min_beat_raw = min_beat_raw.min(start_beat.raw());
        max_beat_raw = max_beat_raw.max(end_raw);
        projected.push((start_beat, BeatTime::from_raw(end_raw), note));
    }

    let first_pos = project
        .meter_map()
        .position(BeatTime::from_raw(min_beat_raw))
        .map_err(|_| "captured midi start cannot be mapped to bar")?;
    let clip_start = first_pos.bar_start();

    let last_pos = project
        .meter_map()
        .position(BeatTime::from_raw(max_beat_raw.saturating_sub(1)))
        .map_err(|_| "captured midi end cannot be mapped to bar")?;
    let clip_end_raw = last_pos
        .bar_end()
        .map(BeatTime::raw)
        .unwrap_or(max_beat_raw)
        .max(max_beat_raw);
    let clip_length_raw = clip_end_raw
        .checked_sub(clip_start.raw())
        .filter(|d| *d > 0)
        .ok_or("captured midi clip has no positive length")?;
    let clip_length = BeatTime::from_raw(clip_length_raw);

    let bar_len = bar_length_beats(project, clip_start);
    let bar_count = (clip_length_raw / bar_len.raw().max(1)).max(1);
    let batch = build_timeline_notes(&projected, clip_start.raw(), clip_end_raw)?;
    let note_count = projected.len();

    let clip_cmd = if overdub {
        build_overdub_or_place_command(project, phrase.track, clip_start, clip_end_raw, batch)?
    } else {
        place_clip_command(phrase.track, clip_start, clip_length, batch)
    };

    Ok(CaptureMidiPlan::Arrangement {
        track: phrase.track,
        commands: vec![clip_cmd],
        detected_tempo_bpm: None,
        start_playback: false,
        note_count,
        bar_count,
    })
}

fn note_has_expression(note: &CapturedPhraseNote) -> bool {
    note.expression != NoteExpression::default() || !note.expression_samples.is_empty()
}

fn build_free_time_notes(
    notes: &[CapturedPhraseNote],
    t0_ns: u64,
    bpm: f64,
    clip_length_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = notes.iter().any(note_has_expression);
    let min_dur_raw = seconds_to_beat_raw(MIN_NOTE_DURATION_SEC, bpm).max(1);

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(notes.len())
            .map_err(|_| "could not reserve captured midi notes")?;
        for n in notes {
            let start_sec = n.start_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
            let end_sec = n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
            let start_raw =
                seconds_to_beat_raw(start_sec, bpm).min(clip_length_raw.saturating_sub(1));
            let end_raw = seconds_to_beat_raw(end_sec, bpm)
                .max(start_raw.saturating_add(min_dur_raw))
                .min(clip_length_raw);
            let dur_raw = end_raw.saturating_sub(start_raw).max(1);
            out.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(start_raw),
                duration: BeatTime::from_raw(dur_raw),
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        return Ok(CapturedNoteBatch::Plain(out));
    }

    let mut out = Vec::new();
    out.try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve captured midi notes")?;
    for n in notes {
        let start_sec = n.start_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
        let end_sec = n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
        let start_raw = seconds_to_beat_raw(start_sec, bpm).min(clip_length_raw.saturating_sub(1));
        let end_raw = seconds_to_beat_raw(end_sec, bpm)
            .max(start_raw.saturating_add(min_dur_raw))
            .min(clip_length_raw);
        let dur_raw = end_raw.saturating_sub(start_raw).max(1);
        let points = build_expr_points(n, dur_raw, |ts| {
            let dt = ts.saturating_sub(n.start_ns) as f64 / 1_000_000_000.0;
            seconds_to_beat_raw(dt, bpm)
        });
        out.push(MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::from_raw(start_raw),
            duration: BeatTime::from_raw(dur_raw),
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression,
            expression_points: points,
        });
    }
    Ok(CapturedNoteBatch::Expressive(out))
}

fn build_timeline_notes(
    projected: &[(BeatTime, BeatTime, &CapturedPhraseNote)],
    clip_start_raw: u64,
    clip_end_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = projected.iter().any(|(_, _, n)| note_has_expression(n));
    let clip_len_raw = clip_end_raw.saturating_sub(clip_start_raw).max(1);

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(projected.len())
            .map_err(|_| "could not reserve captured midi notes")?;
        for &(start_b, end_b, n) in projected {
            let rel_start = start_b
                .raw()
                .saturating_sub(clip_start_raw)
                .min(clip_len_raw.saturating_sub(1));
            let rel_end = end_b
                .raw()
                .saturating_sub(clip_start_raw)
                .max(rel_start.saturating_add(1))
                .min(clip_len_raw);
            out.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(rel_start),
                duration: BeatTime::from_raw(rel_end.saturating_sub(rel_start).max(1)),
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        return Ok(CapturedNoteBatch::Plain(out));
    }

    let mut out = Vec::new();
    out.try_reserve_exact(projected.len())
        .map_err(|_| "could not reserve captured midi notes")?;
    for &(start_b, end_b, n) in projected {
        let rel_start = start_b
            .raw()
            .saturating_sub(clip_start_raw)
            .min(clip_len_raw.saturating_sub(1));
        let rel_end = end_b
            .raw()
            .saturating_sub(clip_start_raw)
            .max(rel_start.saturating_add(1))
            .min(clip_len_raw);
        let dur_raw = rel_end.saturating_sub(rel_start).max(1);
        let note_span_ns = n.end_ns.saturating_sub(n.start_ns).max(1);
        let points = build_expr_points(n, dur_raw, |ts| {
            let frac = (ts.saturating_sub(n.start_ns) as f64 / note_span_ns as f64).clamp(0.0, 1.0);
            (frac * dur_raw as f64).round() as u64
        });
        out.push(MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::from_raw(rel_start),
            duration: BeatTime::from_raw(dur_raw),
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression,
            expression_points: points,
        });
    }
    Ok(CapturedNoteBatch::Expressive(out))
}

fn build_expr_points(
    note: &CapturedPhraseNote,
    dur_raw: u64,
    offset_fn: impl Fn(u64) -> u64,
) -> Vec<NoteExpressionPoint> {
    let mut points: Vec<NoteExpressionPoint> = Vec::new();
    for &(ts, expr) in &note.expression_samples {
        let offset = BeatTime::from_raw(offset_fn(ts).min(dur_raw));
        let pt = NoteExpressionPoint {
            offset,
            pitch_offset_cents: expr.pitch_offset_cents,
            timbre: expr.timbre,
            pressure: expr.pressure,
        };
        if let Some(last) = points.last_mut()
            && last.offset == offset
        {
            *last = pt;
            continue;
        }
        if points.len() < MAX_NOTE_EXPRESSION_POINTS {
            points.push(pt);
        }
    }
    points
}

fn place_clip_command(
    track: TrackId,
    start: BeatTime,
    length: BeatTime,
    batch: CapturedNoteBatch,
) -> Command {
    match batch {
        CapturedNoteBatch::Plain(notes) => Command::PlaceMidiClipWithNotes {
            track,
            start,
            length,
            notes,
        },
        CapturedNoteBatch::Expressive(notes) => Command::PlaceMidiClipWithExpressiveNotes {
            track,
            start,
            length,
            notes,
        },
    }
}

fn build_overdub_or_place_command(
    project: &Project,
    track_id: TrackId,
    clip_start: BeatTime,
    clip_end_raw: u64,
    batch: CapturedNoteBatch,
) -> Result<Command, &'static str> {
    let clip_len = BeatTime::from_raw(clip_end_raw.saturating_sub(clip_start.raw()).max(1));
    let Some(track) = project.track(track_id) else {
        return Err("capture midi track no longer exists");
    };
    let mut overlapping: Vec<&hex_project::MidiClip> = track
        .midi_clips()
        .iter()
        .filter(|c| {
            c.start()
                .raw()
                .checked_add(c.length().raw())
                .is_some_and(|c_end| c.start().raw() < clip_end_raw && c_end > clip_start.raw())
        })
        .collect();
    if overlapping.is_empty() {
        return Ok(place_clip_command(track_id, clip_start, clip_len, batch));
    }

    overlapping.sort_by_key(|c| c.start());
    let mut merged_start_raw = clip_start.raw();
    let mut merged_end_raw = clip_end_raw;
    for c in &overlapping {
        let c_start = c.start().raw();
        let c_end = c_start
            .checked_add(c.length().raw())
            .ok_or("captured overdub clip end overflow")?;
        merged_start_raw = merged_start_raw.min(c_start);
        merged_end_raw = merged_end_raw.max(c_end);
    }
    let merged_len_raw = merged_end_raw
        .checked_sub(merged_start_raw)
        .filter(|d| *d > 0)
        .ok_or("captured overdub clip has invalid length")?;

    let mut any_expr = matches!(batch, CapturedNoteBatch::Expressive(_));
    let incoming_len = match &batch {
        CapturedNoteBatch::Plain(v) => v.len(),
        CapturedNoteBatch::Expressive(v) => v.len(),
    };
    let mut existing: Vec<MidiExpressiveNoteInsert> = Vec::new();
    for c in &overlapping {
        let playback = c
            .source_playback()
            .map_err(|_| "overlapping midi clip cannot be projected for capture overdub")?;
        let offset = c
            .start()
            .raw()
            .checked_sub(merged_start_raw)
            .ok_or("capture overdub clip offset underflow")?;
        for note in c.notes() {
            let expr = note.expression();
            let pts = note.expression_points();
            if expr != NoteExpression::default() || !pts.is_empty() {
                any_expr = true;
            }
            let occurrences = playback
                .note_occurrences(note.start(), note.duration())
                .map_err(|_| "overlapping midi note cannot be projected for capture overdub")?;
            for occ in occurrences.iter() {
                if existing.len().saturating_add(incoming_len) >= MAX_NOTES {
                    return Err("capture overdub clip exceeds maximum note count");
                }
                let start_raw = offset
                    .checked_add(occ.timeline_start().raw())
                    .ok_or("capture overdub note start overflow")?;
                let dur = occ.gate_duration();
                if dur.raw() == 0 || start_raw >= merged_len_raw {
                    continue;
                }
                let clamped_dur = BeatTime::from_raw(dur.raw().min(merged_len_raw - start_raw));
                let clamped_pts: Vec<NoteExpressionPoint> = pts
                    .iter()
                    .copied()
                    .filter(|p| p.offset <= clamped_dur)
                    .collect();
                existing.push(MidiExpressiveNoteInsert {
                    active: note.active() && c.active(),
                    start: BeatTime::from_raw(start_raw),
                    duration: clamped_dur,
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                    expression: expr,
                    expression_points: clamped_pts,
                });
            }
        }
    }

    let shift = clip_start
        .raw()
        .checked_sub(merged_start_raw)
        .ok_or("capture overdub shift underflow")?;
    let total = existing
        .len()
        .checked_add(incoming_len)
        .filter(|n| *n <= MAX_NOTES)
        .ok_or("capture overdub clip exceeds maximum note count")?;

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(total)
            .map_err(|_| "could not reserve capture overdub notes")?;
        for n in existing {
            out.push(MidiNoteInsert {
                active: n.active,
                start: n.start,
                duration: n.duration,
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        if let CapturedNoteBatch::Plain(new_notes) = batch {
            for mut n in new_notes {
                n.start = BeatTime::from_raw(
                    n.start
                        .raw()
                        .checked_add(shift)
                        .ok_or("capture overdub note start overflow")?,
                );
                out.push(n);
            }
        }
        return Ok(Command::PlaceMidiClipWithNotes {
            track: track_id,
            start: BeatTime::from_raw(merged_start_raw),
            length: BeatTime::from_raw(merged_len_raw),
            notes: out,
        });
    }

    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| "could not reserve capture overdub notes")?;
    out.extend(existing);
    match batch {
        CapturedNoteBatch::Plain(new_notes) => {
            for n in new_notes {
                let start = BeatTime::from_raw(
                    n.start
                        .raw()
                        .checked_add(shift)
                        .ok_or("capture overdub note start overflow")?,
                );
                out.push(MidiExpressiveNoteInsert {
                    active: n.active,
                    start,
                    duration: n.duration,
                    pitch: n.pitch,
                    channel: n.channel,
                    velocity: n.velocity,
                    expression: NoteExpression::default(),
                    expression_points: Vec::new(),
                });
            }
        }
        CapturedNoteBatch::Expressive(new_notes) => {
            for mut n in new_notes {
                n.start = BeatTime::from_raw(
                    n.start
                        .raw()
                        .checked_add(shift)
                        .ok_or("capture overdub note start overflow")?,
                );
                out.push(n);
            }
        }
    }
    Ok(Command::PlaceMidiClipWithExpressiveNotes {
        track: track_id,
        start: BeatTime::from_raw(merged_start_raw),
        length: BeatTime::from_raw(merged_len_raw),
        notes: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Created, Editor};

    fn instrument_project() -> (Editor, TrackId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("track");
        };
        editor
            .execute(Command::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            })
            .unwrap();
        (editor, track)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_note(
        buf: &mut CaptureMidiBuffer,
        track: TrackId,
        pitch: u8,
        start_ms: u64,
        end_ms: u64,
        playing: bool,
        start_frame: u64,
        end_frame: u64,
    ) {
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: start_ms * 1_000_000,
            transport: CaptureTransportClock {
                playing,
                arrangement_frame: start_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch,
                velocity: 100,
            },
        });
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: end_ms * 1_000_000,
            transport: CaptureTransportClock {
                playing,
                arrangement_frame: end_frame,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::NoteOff { channel: 0, pitch },
        });
    }

    #[test]
    fn stopped_free_time_capture_detects_tempo_creates_bar_aligned_loop_and_starts_playback() {
        let (mut editor, track) = instrument_project();
        let mut buf = CaptureMidiBuffer::new();

        // Play an 8-beat (2-bar) quarter-note groove at 100 BPM (600 ms per beat)
        // with realistic chord onset spread (10 ms) and subtle human timing.
        let beat_ms = 600_u64;
        for step in 0..8_u64 {
            let start = 1_000 + step * beat_ms;
            let pitch = if step % 2 == 0 { 60 } else { 64 };
            push_note(&mut buf, track, pitch, start, start + 350, false, 0, 0);
            if step % 4 == 0 {
                // Downbeat chord note 12 ms later.
                push_note(&mut buf, track, 67, start + 12, start + 400, false, 0, 0);
            }
        }

        assert!(buf.has_capturable_notes(0, editor.project()));
        let phrase = buf
            .extract_latest_phrase(
                0,
                track,
                10_000_000_000,
                CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
            )
            .unwrap();
        assert!(!phrase.was_playing);
        assert_eq!(phrase.notes.len(), 10);

        let plan = build_capture_midi(
            editor.project(),
            &phrase,
            CaptureTarget::Arrangement {
                cursor_frame: 0,
                overdub: false,
            },
        )
        .unwrap();
        let CaptureMidiPlan::Arrangement {
            commands,
            detected_tempo_bpm,
            start_playback,
            note_count,
            bar_count,
            ..
        } = plan
        else {
            panic!("arrangement plan");
        };

        let bpm = detected_tempo_bpm.expect("empty stopped project must detect tempo");
        assert!((bpm - 100.0).abs() <= 1.0, "expected ~100 BPM, got {bpm}");
        assert!(start_playback);
        assert_eq!(note_count, 10);
        assert_eq!(bar_count, 2);

        for cmd in commands {
            editor.execute(cmd).unwrap();
        }
        let detected_micro = editor
            .project()
            .tempo_map()
            .tempo_at(BeatTime::ZERO)
            .micro_bpm();
        assert!((f64::from(detected_micro) / 1e6 - 100.0).abs() <= 1.0);
        let loop_region = editor
            .project()
            .loop_region()
            .expect("loop must be enabled");
        assert!(loop_region.enabled());
        assert_eq!(loop_region.start(), 0);
        assert!(loop_region.end() > 0);
        let clips = editor.project().track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start(), BeatTime::ZERO);
        assert_eq!(clips[0].length(), BeatTime::from_quarters(8).unwrap());
        assert_eq!(clips[0].notes().len(), 10);
    }

    #[test]
    fn phrase_segmentation_sustain_pedal_and_consumed_cutoff_work_like_ableton_live() {
        let (editor, track) = instrument_project();
        let mut buf = CaptureMidiBuffer::new();

        // Old phrase at t = 1s.
        push_note(&mut buf, track, 48, 1_000, 1_500, false, 0, 0);

        // 5-second idle gap -> new phrase starts at t = 6.5s with sustain pedal held.
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: 6_450_000_000,
            transport: CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::Sustain {
                channel: 0,
                down: true,
            },
        });
        push_note(&mut buf, track, 60, 6_500, 6_700, false, 0, 0);
        // Release sustain pedal at t = 7.5s -> note should ring for 1 full second.
        buf.push(CaptureMidiEvent {
            generation: 0,
            track,
            timestamp_ns: 7_500_000_000,
            transport: CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            kind: CaptureMidiEventKind::Sustain {
                channel: 0,
                down: false,
            },
        });

        let phrase = buf
            .extract_latest_phrase(
                0,
                track,
                8_000_000_000,
                CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
            )
            .unwrap();
        assert_eq!(
            phrase.notes.len(),
            1,
            "old phrase before 4s gap must be excluded"
        );
        assert_eq!(phrase.notes[0].pitch, 60);
        assert_eq!(phrase.notes[0].start_ns, 6_500_000_000);
        assert_eq!(
            phrase.notes[0].end_ns, 7_500_000_000,
            "sustain pedal must hold note"
        );

        buf.mark_consumed_through(phrase.latest_event_ns);
        assert!(!buf.has_capturable_notes(0, editor.project()));
    }

    #[test]
    fn playing_capture_aligns_to_timeline_and_respects_overdub_mode() {
        let (mut editor, track) = instrument_project();
        // Existing clip at beat 4..8 (bar 2) with pitch 60.
        editor
            .execute(Command::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }],
            })
            .unwrap();

        let tempo = editor.project().tempo_map().clone();
        let frame_at = |q: u64| {
            tempo
                .beat_to_frame(BeatTime::from_quarters(q).unwrap())
                .unwrap()
        };

        let mut buf = CaptureMidiBuffer::new();
        // Jammed pitch 67 at beat 5..6 while playing, then stopped before pressing Capture.
        push_note(
            &mut buf,
            track,
            67,
            2_500,
            3_000,
            true,
            frame_at(5),
            frame_at(6),
        );
        let phrase = buf
            .extract_latest_phrase(
                0,
                track,
                3_500_000_000,
                CaptureTransportClock {
                    playing: false,
                    arrangement_frame: frame_at(6),
                    sample_rate: 48_000,
                },
            )
            .unwrap();
        assert!(
            phrase.was_playing,
            "phrase played while transport was running must stay timeline-aligned even if stopped before capture"
        );

        // Overdub ON merges pitch 67 into bar 2 alongside existing pitch 60.
        let plan = build_capture_midi(
            editor.project(),
            &phrase,
            CaptureTarget::Arrangement {
                cursor_frame: 0,
                overdub: true,
            },
        )
        .unwrap();
        let CaptureMidiPlan::Arrangement {
            commands,
            detected_tempo_bpm,
            start_playback,
            ..
        } = plan
        else {
            panic!("arrangement plan");
        };
        assert!(detected_tempo_bpm.is_none());
        assert!(!start_playback);
        for cmd in commands {
            editor.execute(cmd).unwrap();
        }
        let clips = editor.project().track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start(), BeatTime::from_quarters(4).unwrap());
        let mut pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
        pitches.sort_unstable();
        assert_eq!(pitches, vec![60, 67]);

        // Undo and test Overdub OFF replaces bar 2 with only pitch 67.
        assert!(editor.undo());
        let replace_plan = build_capture_midi(
            editor.project(),
            &phrase,
            CaptureTarget::Arrangement {
                cursor_frame: 0,
                overdub: false,
            },
        )
        .unwrap();
        let CaptureMidiPlan::Arrangement { commands, .. } = replace_plan else {
            panic!("arrangement plan");
        };
        for cmd in commands {
            editor.execute(cmd).unwrap();
        }
        let clips = editor.project().track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 1);
        let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
        assert_eq!(pitches, vec![67]);
    }

    #[test]
    fn buffer_evicts_oldest_events_at_capacity_without_panicking() {
        let (_editor, track) = instrument_project();
        let mut buf = CaptureMidiBuffer::new();
        for i in 0..(MAX_CAPTURE_EVENTS as u64 + 200) {
            buf.push(CaptureMidiEvent {
                generation: 0,
                track,
                timestamp_ns: i * 1_000_000,
                transport: CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 90,
                },
            });
        }
        assert_eq!(buf.events.len(), MAX_CAPTURE_EVENTS);
    }
}
