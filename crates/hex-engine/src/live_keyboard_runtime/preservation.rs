//! Controller-handoff voice continuation, input rebinding, and preservation.
use super::*;

impl ComputerKeyboardRuntime {
    pub(crate) fn request_controller_handoff_preservation(&mut self) {
        self.preserve_on_handoff = true;
    }
    pub(crate) fn has_performance_voices(&self) -> bool {
        self.primary.iter().any(Option::is_some)
            || self.source_input.as_ref().is_some_and(|s| s.pad.is_some())
    }

    fn preserves_input_identity(&self, previous: &Self) -> bool {
        (self.preserve_on_handoff
            || (self.source_input.is_some()
                && previous.source_input.is_some()
                && self.track == previous.track
                && self.instrument_id == previous.instrument_id))
            && self.input.same_lease(&previous.input)
    }
    pub(crate) fn requests_preservation_from(&self, previous: &Self) -> bool {
        self.preserves_input_identity(previous) && !self.input.is_cancelled()
    }
    // Input custody is distinct from voice history. A freshly constructed ordinary monitor
    // may read the same physical keys against a different source; its old voices never move.
    pub(crate) fn can_rebind_input_from(&self, previous: &Self) -> bool {
        self.track == previous.track
            && self.input.same_lease(&previous.input)
            && !self.input.is_cancelled()
            && !self.lease_detached
            && !self.faulted
            && self.age == 0
            && self.primary.iter().all(Option::is_none)
            && self.scratch.iter().all(Option::is_none)
            && !previous.lease_detached
            && !previous.faulted
    }
    pub(crate) fn detach_rebound_input(&mut self) {
        self.lease_detached = true;
    }
    fn continued_voices(&self, previous: &Self) -> Result<[Option<Voice>; VOICES], Invalid> {
        let mut voices = previous.primary;
        for voice in voices.iter_mut().flatten() {
            if !self.supported.get(voice.sampler).copied().unwrap_or(false) {
                return Err(Invalid(
                    "held computer keyboard pitch is unsupported by tuning",
                ));
            }
            if self.mutable.is_none()
                && self.tuning != previous.tuning
                && !self
                    .source_input
                    .as_ref()
                    .is_some_and(|source| source.mutable)
            {
                let target = self.samplers.get(voice.sampler).copied().flatten();
                let source = voice
                    .inline_override
                    .map(Sampler::Inline)
                    .or_else(|| previous.samplers.get(voice.sampler).copied().flatten());
                match (target, source) {
                    (Some(Sampler::Inline(target)), Some(Sampler::Inline(source))) => {
                        voice.inline_override =
                            Some(target.continue_from(&source, voice.age).map_err(|_| {
                                Invalid("computer keyboard pitch continuation was refused")
                            })?);
                    }
                    _ => {
                        return Err(Invalid(
                            "computer keyboard pitch continuation is unsupported",
                        ));
                    }
                }
            }
        }
        Ok(voices)
    }
    fn analytic_seeds(
        previous: &Self,
    ) -> Option<([hex_lattice::NativeInstrumentAnalyticSeed; VOICES], usize)> {
        let mut notes = [hex_lattice::NativeInstrumentAnalyticSeed::default(); VOICES];
        let mut len = 0;
        for voice in previous.primary.iter().flatten() {
            let Some(Sampler::Shared(note)) =
                previous.samplers.get(voice.sampler).copied().flatten()
            else {
                return None;
            };
            notes[len] = hex_lattice::NativeInstrumentAnalyticSeed {
                occurrence_id: voice.id,
                note,
                age_frames: voice.age,
                gate_frame: voice.gate,
            };
            len += 1;
        }
        Some((notes, len))
    }
    pub(crate) fn can_preserve_from(&self, previous: &Self) -> bool {
        let resources_match = match (&self.resources, &previous.resources) {
            (None, None) => true,
            (Some(current), Some(previous)) => current.compatible(previous),
            _ => false,
        };
        if !resources_match || self.source_input.is_some() != previous.source_input.is_some() {
            return false;
        }

        // The requests_preservation_from cut decides whether the input is live.
        // Structural preflight and commit must not re-read asynchronous cancel.
        if !self.preserves_input_identity(previous)
            || previous.lease_detached
            || previous.faulted
            || self.track != previous.track
            || self.instrument_id != previous.instrument_id
            || (self.release_frames != previous.release_frames && self.source_input.is_none())
            || self.continued_voices(previous).is_err()
        {
            return false;
        }
        match (&self.mutable, &previous.mutable) {
            (Some(next), Some(old)) => {
                next.can_inherit_from(old)
                    || (self.tuning_preservation_matches(previous)
                        && self
                            .retarget
                            .as_ref()
                            .is_some_and(|proof| next.can_retarget_from(old, proof.as_ref())))
            }
            (None, None) => {
                self.source_input.is_some() || self.samplers.len() == previous.samplers.len()
            }
            (Some(next), None) if self.tuning_preservation_matches(previous) => {
                let Some(context) = previous.context.as_deref() else {
                    return false;
                };
                let Some((notes, len)) = Self::analytic_seeds(previous) else {
                    return false;
                };
                let Ok(source_id) = hex_lattice::analytic::AnalyticContinuationId::new(1) else {
                    return false;
                };
                next.can_import_analytic_history(&hex_lattice::AnalyticInstrumentHistory {
                    source: context,
                    source_id,
                    transition: None,
                    performance_frame: previous.age,
                    voices: &notes[..len],
                })
            }
            _ => false,
        }
    }
    /// Every provider and both twins are checked before the input lease changes.
    pub(crate) fn preserve_from(&mut self, previous: &mut Self) -> Result<(), Invalid> {
        // Playback already preflighted before moving any Session state. A
        // control-side cancel can arrive after that cut: carry its terminal
        // input state, rather than reject a partially transferred graph. All
        // history/identity fields remain audio-owned and are rechecked here.
        if !self.can_preserve_from(previous) {
            return Err(Invalid("computer keyboard continuation was refused"));
        }
        let voices = self.continued_voices(previous)?;
        match (&mut self.mutable, &previous.mutable) {
            (Some(next), Some(old)) => {
                if next.can_inherit_from(old) {
                    next.inherit_from(old)
                } else {
                    let proof = self
                        .retarget
                        .as_deref()
                        .ok_or(Invalid("computer keyboard retarget proof is missing"))?;
                    next.retarget_from(old, proof)
                }
                .map_err(|_| Invalid("computer keyboard mutable history was refused"))?;
            }
            (Some(next), None) => {
                let context = previous
                    .context
                    .as_deref()
                    .ok_or(Invalid("computer keyboard source context is missing"))?;
                let (notes, len) = Self::analytic_seeds(previous)
                    .ok_or(Invalid("computer keyboard source notes are unsupported"))?;
                let source_id = hex_lattice::analytic::AnalyticContinuationId::new(1)
                    .map_err(|_| Invalid("computer keyboard source identity is invalid"))?;
                next.import_analytic_history(&hex_lattice::AnalyticInstrumentHistory {
                    source: context,
                    source_id,
                    transition: None,
                    performance_frame: previous.age,
                    voices: &notes[..len],
                })
                .map_err(|_| Invalid("computer keyboard analytic history was refused"))?;
            }
            _ => {}
        }
        if let Some((next, old)) = self
            .source_input
            .as_mut()
            .zip(previous.source_input.as_ref())
        {
            next.id = old.id;
            next.release = old.release;
            next.scratch_release = old.release;
            next.pad = old.pad;
            next.scratch_pad = old.pad;
        }
        self.primary = voices;
        self.scratch = voices;
        self.desired = previous.desired;
        self.rejected_desired = previous.rejected_desired;
        self.scratch_rejected_desired = previous.rejected_desired;
        self.live_activation = previous.live_activation;
        self.scratch_live_activation = previous.live_activation;
        self.hardware_sustain = previous.hardware_sustain;
        self.scratch_hardware_sustain = previous.hardware_sustain;
        self.activation_epoch = previous.activation_epoch;
        // A running take has already moved here with its own key order.
        if let Some((next, old)) = self
            .capture
            .as_mut()
            .filter(|capture| !capture.is_active())
            .zip(previous.capture.as_ref())
        {
            next.next_keys = old.next_keys;
            next.scratch_next_keys = old.next_keys;
        }
        self.next_id = previous.next_id;
        self.scratch_next_id = previous.next_id;
        self.age = previous.age;
        self.scratch_age = previous.age;
        self.audition_gate = previous.audition_gate;
        self.scratch_audition_gate = previous.audition_gate;
        self.monitor_anchor = previous.monitor_anchor;
        self.scratch_monitor_anchor = previous.monitor_anchor;
        self.boundary = previous.boundary;
        self.expression = previous.expression;
        self.preserve_on_handoff = false;
        previous.lease_detached = true;
        previous.cancel();
        Ok(())
    }
}
