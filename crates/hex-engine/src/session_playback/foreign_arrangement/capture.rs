//! Callback-side MIDI capture ownership for prepared VST3 instrument tracks.
//! Storage is preallocated on control with the keyboard root; no allocation
//! occurs during callback rendering.
use super::ForeignArrangement;
use crate::{
    Invalid,
    live_keyboard_runtime::KeyboardActivationClock,
    midi_capture::{CaptureStorage, MidiCaptureBinding, MidiCaptureFault, MidiCaptureRender},
};

impl ForeignArrangement {
    pub(in crate::session_playback) fn has_recording_monitor(&self) -> bool {
        self.has_capture()
            && !self.midi_capture_active()
            && self.keyboard.as_ref().is_some_and(|input| {
                !input.detached && input.root.is_output_bound() && !input.root.is_cancelled()
            })
    }

    pub(in crate::session_playback) fn has_capture(&self) -> bool {
        self.capture.is_some()
    }

    pub(in crate::session_playback) fn midi_capture_active(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|capture| capture.is_active())
    }

    pub(in crate::session_playback) fn capture_ref(&self) -> Option<&CaptureStorage> {
        self.capture.as_deref()
    }

    pub(in crate::session_playback) fn capture_mut(&mut self) -> Option<&mut CaptureStorage> {
        self.capture.as_deref_mut()
    }

    pub(in crate::session_playback) fn swap_capture(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.capture, &mut other.capture);
    }

    pub(in crate::session_playback) fn can_carry_capture_from(&self, previous: &Self) -> bool {
        let Some(binding) = previous.capture_binding() else {
            return false;
        };
        self.capture.is_some()
            && self.shares_keyboard(previous)
            && self.validate_capture_input(binding, None)
    }

    pub(in crate::session_playback) fn capture_binding(&self) -> Option<MidiCaptureBinding> {
        self.capture
            .as_deref()
            .filter(|capture| capture.is_active())
            .and_then(CaptureStorage::route_binding)
    }

    pub(in crate::session_playback) fn capture_route_index(&self) -> Option<usize> {
        self.capture
            .as_ref()
            .filter(|capture| capture.is_active())
            .map(|capture| capture.route)
    }

    pub(in crate::session_playback) fn capture_binding_for(
        &self,
        take_id: u64,
    ) -> Option<MidiCaptureBinding> {
        self.capture
            .as_ref()
            .and_then(|capture| capture.binding)
            .filter(|binding| binding.take_id == take_id)
    }

    pub(in crate::session_playback) fn validate_capture_input(
        &self,
        binding: MidiCaptureBinding,
        clock: Option<&KeyboardActivationClock>,
    ) -> bool {
        let Some(input) = self.keyboard.as_ref().filter(|input| !input.detached) else {
            return false;
        };
        let root = &input.root;
        let instrument_matches = self.generators.iter().flatten().any(|generator| {
            generator.track == binding.track && generator.instrument_id == Some(binding.device)
        });
        input.track == binding.track
            && instrument_matches
            && root.validate_output_and_hardware_for_capture(
                binding.output_epoch,
                binding.hardware,
                clock,
            )
    }

    pub(in crate::session_playback) fn arm_capture(
        &mut self,
        binding: MidiCaptureBinding,
        clock: &KeyboardActivationClock,
        route: usize,
        latency_frames: u64,
    ) -> Result<(), Invalid> {
        if !self.validate_capture_input(binding, Some(clock))
            || self.midi_capture_active()
            || self.capture.is_none()
        {
            return Err(Invalid("midi capture input is unavailable or stale"));
        }
        let first_occurrence = self
            .generators
            .iter()
            .flatten()
            .find(|generator| generator.track == binding.track)
            .map(|generator| generator.committed.next_id)
            .ok_or(Invalid("midi capture route is unavailable"))?;
        let queue = self
            .keyboard
            .as_ref()
            .and_then(|input| input.root.ordered_keys.as_ref())
            .ok_or(Invalid("midi recording input was not prepared"))?;
        queue.accept(binding.keys, binding.output_epoch)?;
        let capture = self
            .capture
            .as_mut()
            .ok_or(Invalid("midi capture storage is unavailable"))?;
        capture.invalidate();
        capture.bind(binding);
        capture.active = true;
        capture.faulted = None;
        capture.route = route;
        capture.first_occurrence = first_occurrence;
        capture.latency_frames = latency_frames;
        Ok(())
    }

    pub(in crate::session_playback) fn hide_capture_render(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            capture.begin_render();
        }
    }

    pub(in crate::session_playback) fn begin_capture_render(
        &mut self,
        content_frame: u64,
        performance_frame: u64,
        loop_pass: u64,
        frames: usize,
    ) {
        if let Some(capture) = self.capture.as_mut()
            && capture
                .begin(content_frame, performance_frame, loop_pass, frames)
                .is_err()
        {
            capture.fail(MidiCaptureFault::Clock);
        }
    }

    pub(super) fn begin_capture_block(&mut self) {
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        let active_input = self
            .keyboard
            .as_ref()
            .filter(|input| !input.detached && !input.root.is_cancelled());
        capture.key_batch = active_input
            .and_then(|input| input.root.ordered_keys.as_ref())
            .and_then(|queue| queue.snapshot());
        capture.keys_consumed = 0;
        capture.scratch_next_keys = capture.next_keys;
        if !capture.is_active() {
            return;
        }
        let Some(binding) = capture.binding else {
            capture.fail(MidiCaptureFault::InputChanged);
            return;
        };
        let key_changed = active_input
            .and_then(|input| input.root.ordered_keys.as_ref())
            .is_none_or(|queue| !queue.active(binding.keys))
            || capture
                .key_batch
                .as_ref()
                .is_some_and(|batch| batch.activation != binding.keys);
        let hardware_changed = match binding.hardware {
            Some(token) => self.hardware_batch.activation() != Some(token),
            None => self.hardware_batch.activation().is_some(),
        };
        if key_changed || hardware_changed {
            let overflow = active_input.is_some_and(|input| {
                input.root.ordered_keys_faulted(binding.keys)
                    || binding.hardware.is_some_and(|token| {
                        input
                            .root
                            .live_notes()
                            .is_some_and(|live| live.activation_rejected(token))
                    })
            });
            capture.fail(if overflow {
                MidiCaptureFault::Capacity
            } else {
                MidiCaptureFault::InputChanged
            });
        }
    }

    pub(super) fn commit_capture_block(&mut self) {
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        if let Some((queue, batch)) = self
            .keyboard
            .as_ref()
            .and_then(|input| input.root.ordered_keys.as_ref())
            .zip(capture.key_batch.as_ref())
        {
            queue.commit(batch, capture.keys_consumed);
        }
        capture.next_keys = capture.scratch_next_keys;
    }

    pub(in crate::session_playback) fn seal_capture_render(&mut self) {
        let Some(binding) = self.capture_binding() else {
            return;
        };
        let fault = match self.keyboard.as_ref().filter(|input| !input.detached) {
            None => Some(MidiCaptureFault::InputChanged),
            Some(input) => {
                let root = &input.root;
                if root.is_cancelled() {
                    Some(MidiCaptureFault::InputChanged)
                } else if root.ordered_keys_faulted(binding.keys)
                    || binding.hardware.is_some_and(|token| {
                        root.live_notes()
                            .is_some_and(|live| live.activation_rejected(token))
                    })
                {
                    Some(MidiCaptureFault::Capacity)
                } else if root
                    .ordered_keys
                    .as_ref()
                    .is_none_or(|queue| !queue.active(binding.keys))
                    || match binding.hardware {
                        Some(token) => root
                            .live_notes()
                            .is_none_or(|live| !live.same_current_activation(token)),
                        None => root.live_notes().is_some_and(|live| !live.is_cancelled()),
                    }
                {
                    Some(MidiCaptureFault::InputChanged)
                } else {
                    None
                }
            }
        };
        if let Some(fault) = fault {
            self.fail_capture(fault);
            return;
        }
        if let Some(capture) = self.capture.as_mut() {
            capture.seal();
        }
    }

    pub(in crate::session_playback) fn fail_capture(&mut self, fault: MidiCaptureFault) {
        if let Some(capture) = self.capture.as_mut() {
            if capture.active {
                capture.fail(fault);
            } else {
                capture.invalidate();
            }
        }
    }

    pub(in crate::session_playback) fn capture_input_fault(
        &self,
        binding: MidiCaptureBinding,
    ) -> MidiCaptureFault {
        if self.keyboard.as_ref().is_some_and(|input| {
            !input.detached
                && !input.root.is_cancelled()
                && (input.root.ordered_keys_faulted(binding.keys)
                    || binding.hardware.is_some_and(|token| {
                        input
                            .root
                            .live_notes()
                            .is_some_and(|live| live.activation_rejected(token))
                    }))
        }) {
            MidiCaptureFault::Capacity
        } else {
            MidiCaptureFault::InputChanged
        }
    }

    pub(in crate::session_playback) fn capture_ordered_keys_active(
        &self,
        binding: MidiCaptureBinding,
    ) -> bool {
        self.keyboard
            .as_ref()
            .filter(|input| !input.detached)
            .and_then(|input| input.root.ordered_keys.as_ref())
            .is_some_and(|queue| queue.active(binding.keys))
    }

    pub(in crate::session_playback) fn capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<MidiCaptureRender<'_>>, Invalid> {
        self.capture
            .as_ref()
            .map_or(Ok(None), |capture| capture.render(take_id))
    }

    pub(in crate::session_playback) fn capture_fault(
        &self,
        take_id: u64,
    ) -> Option<MidiCaptureFault> {
        self.capture
            .as_ref()?
            .binding
            .filter(|binding| binding.take_id == take_id)?;
        self.capture.as_ref()?.faulted
    }

    pub(in crate::session_playback) fn capture_finish_fault(
        &self,
        take_id: u64,
    ) -> Option<MidiCaptureFault> {
        let capture = self.capture.as_ref().filter(|capture| {
            capture
                .binding
                .is_some_and(|binding| binding.take_id == take_id)
        })?;
        if let Some(fault) = capture.faulted {
            return Some(fault);
        }
        let binding = capture.binding?;
        if self.keyboard.as_ref().is_some_and(|input| {
            !input.detached
                && (input.root.ordered_keys_faulted(binding.keys)
                    || binding.hardware.is_some_and(|token| {
                        input
                            .root
                            .live_notes()
                            .is_some_and(|live| live.activation_rejected(token))
                    }))
        }) {
            return Some(MidiCaptureFault::Capacity);
        }
        (!self.validate_capture_input(binding, None)).then_some(MidiCaptureFault::InputChanged)
    }

    pub(in crate::session_playback) fn finish_capture(
        &mut self,
        take_id: u64,
    ) -> Result<(), Invalid> {
        let Some(capture) = self.capture.as_mut() else {
            return Err(Invalid("midi capture storage is unavailable"));
        };
        let Some(binding) = capture.binding.filter(|binding| binding.take_id == take_id) else {
            return Err(Invalid("midi capture take is not armed"));
        };
        if capture.faulted.is_some() {
            return Err(Invalid("midi capture was interrupted"));
        }
        if self.keyboard.as_ref().is_some_and(|input| {
            input.root.ordered_keys_faulted(binding.keys)
                || binding.hardware.is_some_and(|token| {
                    input
                        .root
                        .live_notes()
                        .is_some_and(|live| live.activation_rejected(token))
                })
        }) {
            capture.fail(MidiCaptureFault::Capacity);
            return Err(Invalid("midi capture was interrupted"));
        }
        capture.active = false;
        capture.invalidate();
        Ok(())
    }
}

pub(super) fn alloc_capture_storage() -> Box<CaptureStorage> {
    Box::new(CaptureStorage::default())
}
