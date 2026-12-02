//! Bounded retrospective MIDI event ring buffer and continuous phrase segmentation.

use super::{
    CaptureMidiEvent, CaptureMidiEventKind, CaptureTransportClock, CapturedPhrase,
    MAX_CAPTURE_EVENTS, pairing::pair_phrase_notes,
};
use hex_project::{Project, TrackId};
use std::collections::{BTreeMap, VecDeque};

// The pedal state immediately before the first retained event per instrument.
// A release or disconnect removes the entry once no channels remain held.
type HeldPedals = BTreeMap<(u64, TrackId), u16>;

fn carry_pedal(held: &mut HeldPedals, event: &CaptureMidiEvent) {
    let key = (event.generation, event.track);
    match event.kind {
        CaptureMidiEventKind::Sustain {
            channel,
            down: true,
        } => {
            // Bound stale owners even across repeated track creation and deletion.
            if held.len() == MAX_CAPTURE_EVENTS && !held.contains_key(&key) {
                held.pop_first();
            }
            *held.entry(key).or_default() |= 1 << channel;
        }
        CaptureMidiEventKind::Sustain {
            channel,
            down: false,
        } => {
            if let Some(mask) = held.get_mut(&key) {
                *mask &= !(1 << channel);
                if *mask == 0 {
                    held.remove(&key);
                }
            }
        }
        CaptureMidiEventKind::AllNotesOff => {
            held.remove(&key);
        }
        _ => {}
    }
}

/// Bounded retrospective MIDI event ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureMidiBuffer {
    pub(super) events: VecDeque<CaptureMidiEvent>,
    held: HeldPedals,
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
        if let Some(evicted) =
            crate::capture_history::insert(&mut self.events, event, MAX_CAPTURE_EVENTS, |e| {
                e.timestamp_ns
            })
        {
            carry_pedal(&mut self.held, &evicted);
        }
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.held.clear();
        self.consumed_through_ns = None;
    }

    pub fn clear_for_generation(&mut self, generation: u64) {
        self.events.retain(|e| e.generation != generation);
        self.held.retain(|(owner, _), _| *owner != generation);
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
        self.events.retain(|e| {
            if e.generation == generation && e.track == track && e.timestamp_ns <= through_ns {
                carry_pedal(&mut self.held, e);
                false
            } else {
                true
            }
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
        crate::capture_history::first_eligible(candidates.map(|e| e.track), track_eligible)
    }

    /// Extract the latest continuous musical phrase for `(generation, track)`.
    pub fn extract_latest_phrase(
        &self,
        generation: u64,
        track: TrackId,
        now_ns: u64,
        now_transport: CaptureTransportClock,
    ) -> Option<CapturedPhrase> {
        let relevant = |e: &&CaptureMidiEvent| {
            e.generation == generation
                && e.track == track
                && (self.is_unconsumed(e)
                    || matches!(
                        e.kind,
                        CaptureMidiEventKind::Sustain { .. } | CaptureMidiEventKind::AllNotesOff
                    ))
        };
        // Keep deque indices so the phrase can be borrowed even across the
        // ring boundary, without copying the instrument's entire history.
        let mut recent = self
            .events
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, e)| relevant(e));
        let (mut phrase_start_idx, onset) = recent.find(|(_, e)| is_onset(e.kind))?;
        let phrase_playing = onset.transport.playing;
        let mut timeline_rate = (phrase_playing && onset.transport.sample_rate != 0)
            .then_some(onset.transport.sample_rate);
        // Pairing determines stopped silence from actual key and pedal releases.
        for (idx, ev) in recent {
            if ev.transport.playing != phrase_playing {
                break;
            }
            if phrase_playing && ev.transport.sample_rate != 0 {
                if timeline_rate.is_some_and(|rate| rate != ev.transport.sample_rate) {
                    break;
                }
                timeline_rate = Some(ev.transport.sample_rate);
            }
            if is_onset(ev.kind) {
                phrase_start_idx = idx;
            }
        }

        // Carry forward any sustain pedal state already held at `phrase_start_idx`.
        let held = self
            .held
            .get(&(generation, track))
            .copied()
            .unwrap_or_default();
        let mut initial_sustain: [bool; 16] =
            std::array::from_fn(|channel| held & (1 << channel) != 0);
        for ev in self.events.range(..phrase_start_idx).filter(relevant) {
            match ev.kind {
                CaptureMidiEventKind::Sustain { channel, down } => {
                    initial_sustain[usize::from(channel)] = down
                }
                CaptureMidiEventKind::AllNotesOff => initial_sustain.fill(false),
                _ => {}
            }
        }

        let phrase = self.events.range(phrase_start_idx..).filter(relevant);
        let latest_event_ns = phrase.clone().next_back()?.timestamp_ns;
        let close_ns = now_ns.max(latest_event_ns);
        // A release or controller delivered after a rate change must not
        // relabel earlier arrangement anchors with the new sample rate.
        let sample_rate = timeline_rate
            .or_else(|| {
                phrase
                    .clone()
                    .rev()
                    .find_map(|e| (e.transport.sample_rate > 0).then_some(e.transport.sample_rate))
            })
            .or((now_transport.sample_rate != 0).then_some(now_transport.sample_rate))
            .unwrap_or(44_100);

        let notes = pair_phrase_notes(
            phrase,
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
