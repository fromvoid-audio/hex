//! Bounded retrospective MIDI event ring buffer and continuous phrase segmentation.

use super::{
    CaptureMidiEvent, CaptureMidiEventKind, CaptureTransportClock, CapturedPhrase,
    MAX_CAPTURE_EVENTS, PHRASE_GAP_NS, pairing::pair_phrase_notes,
};
use hex_project::{Project, TrackId};
use std::collections::VecDeque;

/// Bounded retrospective MIDI event ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureMidiBuffer {
    pub(super) events: VecDeque<CaptureMidiEvent>,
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
            if self.events[0].timestamp_ns > event.timestamp_ns {
                return;
            }
            self.events.pop_front();
        }
        // Hardware and keyboard inputs may reach the UI in different batches.
        if self
            .events
            .back()
            .is_some_and(|last| last.timestamp_ns > event.timestamp_ns)
        {
            let index = self
                .events
                .partition_point(|e| e.timestamp_ns <= event.timestamp_ns);
            self.events.insert(index, event);
        } else {
            self.events.push_back(event);
        }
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

    /// Retire the captured track only. Other instruments may have older phrases.
    pub fn consume_track(&mut self, generation: u64, track: TrackId, through_ns: u64) {
        let consumed = |e: &CaptureMidiEvent| {
            e.generation == generation && e.track == track && e.timestamp_ns <= through_ns
        };
        // Keep only the last held pedal per channel, in its original position
        // ahead of any notes that arrived while the capture was pending.
        let mut held = [None; 16];
        for (i, event) in self.events.iter().enumerate() {
            if consumed(event) {
                match event.kind {
                    CaptureMidiEventKind::Sustain { channel, down } => {
                        held[usize::from(channel)] = down.then_some(i);
                    }
                    CaptureMidiEventKind::AllNotesOff => held.fill(None),
                    _ => {}
                }
            }
        }
        let mut index = 0;
        self.events.retain(|e| {
            let keep = !consumed(e) || matches!(e.kind, CaptureMidiEventKind::Sustain {channel,..} if held[usize::from(channel)] == Some(index));
            index += 1;
            keep
        });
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
                    && is_onset(e.kind)
            })
        {
            return Some(pref);
        }
        let candidates = self.events.iter().rev().filter(|e| {
            e.generation == generation
                && Some(e.track) != preferred
                && self.is_unconsumed(e)
                && is_onset(e.kind)
        });
        super::first_eligible(candidates.map(|e| e.track), track_eligible)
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
            .filter(|e| {
                e.generation == generation
                    && e.track == track
                    && (self.is_unconsumed(e)
                        || matches!(
                            e.kind,
                            CaptureMidiEventKind::Sustain { .. }
                                | CaptureMidiEventKind::AllNotesOff
                        ))
            })
            .collect();
        let last_note_on_idx = track_events.iter().rposition(|e| is_onset(e.kind))?;
        let phrase_playing = track_events[last_note_on_idx].transport.playing;

        // Walk backward from the latest NoteOn to find the phrase start boundary.
        let mut phrase_start_idx = last_note_on_idx;
        let mut prev_note_on_ns = track_events[last_note_on_idx].timestamp_ns;
        let mut idx = last_note_on_idx;
        while idx > 0 {
            idx -= 1;
            let ev = track_events[idx];
            if is_onset(ev.kind) {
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
            match ev.kind {
                CaptureMidiEventKind::Sustain { channel, down } => {
                    initial_sustain[usize::from(channel)] = down
                }
                CaptureMidiEventKind::AllNotesOff => initial_sustain.fill(false),
                _ => {}
            }
        }

        let slice = &track_events[phrase_start_idx..];
        let latest_event_ns = track_events.last()?.timestamp_ns;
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

fn is_onset(kind: CaptureMidiEventKind) -> bool {
    matches!(kind,CaptureMidiEventKind::NoteOn{velocity,..}|CaptureMidiEventKind::ComputerKey{velocity,..} if velocity>0)
}

fn event_valid(kind: CaptureMidiEventKind) -> bool {
    match kind {
        CaptureMidiEventKind::ComputerKey { pitch, velocity } => pitch <= 127 && velocity <= 127,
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
