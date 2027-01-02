use super::*;
use hex_engine::tuning_audition::{KEY_SLOTS, TuningAuditionInput};
use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicU16, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

// The UI and the serialized MIDI pump each own a disjoint set of keys.
// Claim before publishing and clear the note before making its slot available.
// A new audition gets a fresh pool so a late callback cannot touch its keys.
#[derive(Default)]
pub(super) struct AuditionSlots {
    owners: [AtomicU16; KEY_SLOTS],
    token: AtomicU64,
    full: AtomicBool,
}

const MIDI_BASE: u16 = KEY_SLOTS as u16 + 1;
fn midi_owner(channel: u8, pitch: u8) -> u16 {
    MIDI_BASE + u16::from(channel) * 128 + u16::from(pitch)
}

impl AuditionSlots {
    fn find(&self, owner: u16) -> Option<usize> {
        self.owners
            .iter()
            .position(|key| key.load(Relaxed) == owner)
    }

    fn press(
        &self,
        input: &TuningAuditionInput,
        owner: u16,
        pitch: u8,
        velocity: u8,
        retrigger: bool,
    ) {
        let slot = match self.find(owner) {
            Some(_) if !retrigger => return,
            Some(slot) => slot,
            None => {
                let Some(slot) = self
                    .owners
                    .iter()
                    .position(|key| key.compare_exchange(0, owner, Acquire, Relaxed).is_ok())
                else {
                    self.full.store(true, Relaxed);
                    return;
                };
                slot
            }
        };
        let token = self.token.fetch_add(1, Relaxed).wrapping_add(1);
        if input.set_key(slot, Some((pitch, velocity, token))).is_err() {
            input.cancel();
        }
    }

    fn release(&self, input: &TuningAuditionInput, owner: u16) {
        if let Some(slot) = self.find(owner) {
            self.clear(input, slot);
        }
    }

    fn clear(&self, input: &TuningAuditionInput, slot: usize) {
        if input.set_key(slot, None).is_err() {
            input.cancel();
        }
        self.owners[slot].store(0, Release);
    }

    fn release_midi(&self, input: &TuningAuditionInput) {
        for (slot, key) in self.owners.iter().enumerate() {
            if key.load(Relaxed) >= MIDI_BASE {
                self.clear(input, slot);
            }
        }
    }
}

impl TuningState {
    pub(super) fn degree_activity(&self, degree: usize) -> (bool, bool) {
        let scale = self.value.scale();
        let mut held = false;
        let mut recent = false;
        for key in 0..128 {
            let mapped = (key as i32 - i32::from(scale.root_key()) + scale.root_degree() as i32)
                .rem_euclid(scale.count() as i32) as usize;
            if mapped == degree {
                held |= (self.held_keys[key / 64] | self.midi_keys[key / 64])
                    & (1_u64 << (key % 64))
                    != 0;
                recent |= self.recent_keys[key].is_some();
            }
        }
        (held, recent)
    }
}
impl EditorView {
    pub(in crate::editor) fn tuning_audition_accepts(
        &self,
        key: &str,
        modifiers: gpui::Modifiers,
        window: &Window,
    ) -> bool {
        self.settings.tuning.open
            && self.settings.tuning.focus.is_focused(window)
            && !modifiers.modified()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && self.settings.tuning.audition_keyboard.accepts_key(key)
    }
    pub(in crate::editor) fn cancel_tuning_audition(&mut self) {
        self.disconnect_tuning_controller();
        self.settings.tuning.audition_preparing = false;
        if let Some(input) = self.settings.tuning.audition_input.take() {
            input.cancel();
        }
        self.settings.tuning.audition_keyboard.release_all();
        self.settings.tuning.held_keys = [0; 2];
        self.settings.tuning.midi_keys = [0; 2];
        self.settings.tuning.midi_last_query = None;
        self.settings.tuning.recent_keys = [None; 128];
    }
    pub(in crate::editor) fn tuning_audition_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tuning_audition_accepts(&event.keystroke.key, event.keystroke.modifiers, window) {
            return false;
        }
        if !self
            .settings
            .tuning
            .audition_keyboard
            .key_down(&event.keystroke.key, event.is_held)
        {
            return false;
        }
        if self
            .settings
            .tuning
            .audition_input
            .as_ref()
            .is_none_or(|input| input.is_cancelled())
        {
            // Autorepeat after Stop/focus loss must not revive a held key.
            if event.is_held {
                return true;
            }
            self.prepare_tuning_audition();
        }
        self.publish_tuning_audition();
        cx.stop_propagation();
        cx.notify();
        true
    }
    pub(in crate::editor) fn tuning_audition_up(&mut self, key: &str) -> bool {
        let released = self.settings.tuning.audition_keyboard.key_up(key);
        if released {
            self.publish_tuning_audition();
        }
        released
    }
    pub(in crate::editor) fn prepare_tuning_audition(&mut self) {
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return;
        };
        let input = Arc::new(TuningAuditionInput::new(self.project_generation));
        if self.enqueue(Request::PrepareTuningAudition {
            revision,
            input: Arc::clone(&input),
        }) {
            self.settings.tuning.slots_in_use = Arc::default();
            self.settings.tuning.audition_input = Some(input);
            self.settings.tuning.audition_preparing = true;
        } else {
            input.cancel();
            self.settings.tuning.error = Some("audition preparation queue is full".into());
        }
    }

    fn publish_tuning_audition(&mut self) {
        let tuning = &self.settings.tuning;
        if let Some(input) = &tuning.audition_input {
            for (key, note) in tuning
                .audition_keyboard
                .desired_notes()
                .into_iter()
                .enumerate()
            {
                let owner = key as u16 + 1;
                if let Some((pitch, velocity, _)) = note {
                    tuning
                        .slots_in_use
                        .press(input, owner, pitch, velocity, false);
                } else {
                    tuning.slots_in_use.release(input, owner);
                }
            }
        }
    }

    pub(in crate::editor) fn tuning_midi_sink(&self) -> Option<hex_midi::Sink> {
        let tuning = &self.settings.tuning;
        let input = tuning.audition_input.as_ref()?.clone();
        let writer = input.clone();
        let cancel = input.clone();
        let slots = tuning.slots_in_use.clone();
        Some(hex_midi::Sink {
            notes: Arc::default(),
            publish: Box::new(|_| {}),
            note: Box::new(move |timed| {
                use hex_midi::NoteEvent;
                if writer.is_cancelled() {
                    return;
                }
                match timed.event {
                    NoteEvent::On {
                        channel,
                        pitch,
                        velocity,
                    } => slots.press(&writer, midi_owner(channel, pitch), pitch, velocity, true),
                    NoteEvent::Off { channel, pitch, .. } => {
                        slots.release(&writer, midi_owner(channel, pitch))
                    }
                    NoteEvent::AllNotesOff => slots.release_midi(&writer),
                    NoteEvent::InputLost(_) => writer.cancel(),
                    _ => {}
                }
            }),
            cancel: Box::new(move || cancel.cancel()),
            is_cancelled: Box::new(move || input.is_cancelled()),
        })
    }

    pub(in crate::editor) fn tick_tuning_audition(&mut self) -> bool {
        let Some(input) = self.settings.tuning.audition_input.as_ref() else {
            return false;
        };
        if input.is_cancelled() {
            // Worker refusal cancels before sending its completion. Keep this
            // owner until receive consumes that completion, even across ticks.
            // Explicit Stop/focus/close cancellation takes the owner immediately.
            if self.settings.tuning.audition_preparing {
                return false;
            }
            self.cancel_tuning_audition();
            return true;
        }
        let held = input.held_keys();
        let now = Instant::now();
        let mut changed = held != self.settings.tuning.held_keys;
        for key in 0..128 {
            if held[key / 64] & (1_u64 << (key % 64)) != 0 {
                self.settings.tuning.recent_keys[key] = Some(now);
            } else if self.settings.tuning.recent_keys[key]
                .is_some_and(|at| now.duration_since(at) > Duration::from_millis(400))
            {
                self.settings.tuning.recent_keys[key] = None;
                changed = true;
            }
        }
        self.settings.tuning.held_keys = held;
        if (input.take_rejection() | self.settings.tuning.slots_in_use.full.swap(false, Relaxed))
            && self.settings.tuning.error.as_deref()
                != Some("audition note refused · pitch or voice limit")
        {
            self.settings.tuning.error =
                Some("audition note refused · pitch or voice limit".into());
            changed = true;
        }
        changed
    }
}
