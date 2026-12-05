use super::*;

impl AudioPreparationCustody {
    pub fn begin_input_on_control(
        &mut self,
        input: AudioArrangementInput<'_>,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementRefusal>> {
        let result = self.begin_stages_on_control(
            input.project,
            input.generation,
            input.inputs,
            input.stages,
            input.effects,
            input.native_input,
        );
        if result.is_ok() {
            self.source_context = input.source_context;
        }
        result
    }
    pub fn try_new_on_control() -> Result<Self, AudioStorageError> {
        Ok(Self {
            root: handle()?,
            source_context: None,
            incarnation: 0,
            phase: AudioPreparationPhase::Vacant,
            bank: None,
            current_sampler: Default::default(),
            slots: Vec::new(),
            next_disposal: 0,
            first_panic: None,
            capacity: AudioArrangementCapacity::default(),
            reason: None,
            session: crate::session_audio_preparation::SessionSourceConstruction::default(),
            structure: crate::session_structure_preparation::SessionStructureConstruction::default(
            ),
            tempo: crate::session_tempo_preparation::SessionTempoConstruction::default(),
            shared: crate::session_shared_preparation::SessionSharedConstruction::default(),
            assembly: crate::session_inventory::audio_assembly::SessionAssembly::default(),
            arrangement_clips: arrangement_clips::ArrangementClips::default(),
            revision: crate::prepared_revision::assembly::RevisionAssembly::default(),
            #[cfg(test)]
            fail_after: None,
            #[cfg(test)]
            panic_after: None,
        })
    }
    /// Before bank consumption, draft and constructor owners stay in persistent
    /// custody. Every identity, geometry and storage refusal returns the EXACT
    /// original bank; incomplete draft cleanup remains retained separately.
    /// Fatal OOM/abort is outside the recoverable API contract.
    pub fn begin_arrangement_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        inputs: OwnedAudioInputs,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementRefusal>> {
        self.begin_stages_on_control(project, generation, inputs, Stages::default(), None, None)
    }
    fn begin_stages_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        inputs: OwnedAudioInputs,
        stages: Stages,
        effects: Option<&hex_lattice::NativeDeviceRegistry<'_>>,
        native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementRefusal>> {
        match self.reserve_stages_with_resources(
            project,
            generation,
            &inputs,
            stages,
            ConstructorResources {
                sampler: None,
                effects,
                native_input,
            },
        ) {
            Ok(reserved) => Ok(self.construct_reserved_on_control(
                project,
                Some(inputs),
                stages,
                reserved,
                None,
            )),
            Err(refusal) => Err(Box::new(AudioArrangementRefusal {
                reason: refusal.reason,
                inputs,
                capacity: refusal.capacity,
            })),
        }
    }
    /// Build only the closed audio/Utility prepared class; registered effects
    /// use the explicit effect-aware constructor companion. The caller reserves a
    /// persistent bank destination before invoking this route; it remains there
    /// throughout fallible reservation. The final move into this custodian is
    /// nonfallible, followed by the existing persistent caught construction.
    /// Context is correlation metadata, not source or publication authority.
    pub fn begin_prepared_revision_in_place_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        self.begin_prepared_revision_with(project, generation, context, inputs, || {})
    }
    pub(super) fn begin_prepared_revision_with(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
        after_reserve: impl FnOnce(),
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        self.begin_prepared_revision_with_resources(
            project,
            generation,
            context,
            inputs,
            ConstructorResources::default(),
            after_reserve,
        )
    }
    pub(crate) fn begin_current_sampler_in_place_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
        work: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        self.begin_prepared_revision_with_resources(
            project,
            generation,
            context,
            inputs,
            ConstructorResources {
                sampler: Some((work, cancel)),
                effects: None,
                native_input: None,
            },
            || {},
        )
    }
    pub(crate) fn begin_effect_revision_in_place_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
        sampler: Option<(u64, &std::sync::atomic::AtomicBool)>,
        effects: &hex_lattice::NativeDeviceRegistry<'_>,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        self.begin_effect_revision_with_input_in_place_on_control(
            project,
            generation,
            context,
            inputs,
            EffectRevisionResources {
                sampler,
                effects,
                native_input: None,
            },
        )
    }
    pub(crate) fn begin_effect_revision_with_input_in_place_on_control(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
        resources: EffectRevisionResources<'_>,
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        self.begin_prepared_revision_with_resources(
            project,
            generation,
            context,
            inputs,
            ConstructorResources {
                sampler: resources.sampler,
                effects: Some(resources.effects),
                native_input: resources.native_input,
            },
            || {},
        )
    }
    fn begin_prepared_revision_with_resources(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        context: AudioSourceContext,
        inputs: &mut Option<OwnedAudioInputs>,
        resources: ConstructorResources<'_>,
        after_reserve: impl FnOnce(),
    ) -> Result<AudioPreparationToken, Box<AudioArrangementStartRefusal>> {
        let stages = Stages {
            include_session: true,
            assemble_session: true,
            assemble_arrangement: true,
            assemble_tracks: true,
            assemble_returns: true,
            assemble_preview: true,
            assemble_project: true,
            assemble_revision: true,
        };
        let Some(bank) = inputs.as_ref() else {
            return Err(Box::new(AudioArrangementStartRefusal {
                reason: AudioStorageError::SourceMismatch,
                capacity: AudioArrangementCapacity::default(),
            }));
        };
        let reserved = match catch_unwind(AssertUnwindSafe(|| {
            let reserved =
                self.reserve_stages_with_resources(project, generation, bank, stages, resources)?;
            after_reserve();
            Ok::<_, Box<AudioArrangementStartRefusal>>(reserved)
        })) {
            Ok(result) => result?,
            Err(payload) => {
                self.first_panic = Some(payload);
                self.phase = AudioPreparationPhase::FailedIncomplete;
                return Err(Box::new(AudioArrangementStartRefusal {
                    reason: AudioStorageError::UnknownStorage,
                    capacity: self.capacity,
                }));
            }
        };
        let token = self.construct_reserved_on_control(
            project,
            inputs.take(),
            stages,
            reserved,
            resources.sampler.map(|(_, cancel)| cancel),
        );
        self.source_context = Some(context);
        Ok(token)
    }
    /// Cancellation is scalar only. The host's lifecycle cleanup tick disposes
    /// owners; token Drop/ordinary handle abandonment cannot perform cleanup.
    pub fn cancel(&mut self, token: &AudioPreparationToken) -> bool {
        if !self.matches(token) || self.phase == AudioPreparationPhase::FailedIncomplete {
            return false;
        }
        self.phase = AudioPreparationPhase::Cleaning;
        true
    }
    pub fn close_on_control(&mut self) {
        if !matches!(
            self.phase,
            AudioPreparationPhase::Vacant
                | AudioPreparationPhase::FailedIncomplete
                | AudioPreparationPhase::Recoverable
        ) {
            self.phase = AudioPreparationPhase::Cleaning;
        }
    }
    /// CONTROL ONLY, outside ordinary locks. Pending is recorded before take;
    /// panic makes an irreversible tombstone, preserving bank and remaining rows.
    pub fn cleanup_on_control(&mut self) {
        if self.phase != AudioPreparationPhase::Cleaning {
            return;
        }
        if !self.dispose_arrangement_clips_on_control() || !self.dispose_assembly_on_control() {
            return;
        }
        while self.next_disposal < self.slots.len() {
            let index = self.next_disposal;
            if !matches!(
                self.slots[index].disposal,
                Disposal::Unstarted | Disposal::Transferred
            ) {
                self.phase = AudioPreparationPhase::FailedIncomplete;
                return;
            }
            self.slots[index].disposal = Disposal::Pending;
            let result = catch_unwind(AssertUnwindSafe(|| {
                drop(self.slots[index].owner.take());
                drop(self.slots[index].prepared_origin.take());
                drop(self.slots[index].sparse.take());
                #[cfg(test)]
                drop(self.slots[index].probe.take());
            }));
            match result {
                Ok(()) => {
                    self.slots[index].disposal = Disposal::Complete;
                    self.next_disposal += 1;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return;
                }
            }
        }
        if !self.dispose_session_on_control() {
            return;
        }
        if !self.dispose_structure_on_control() {
            return;
        }
        if !self.dispose_tempo_on_control() {
            return;
        }
        if !self.dispose_shared_on_control() {
            return;
        }
        self.phase = AudioPreparationPhase::Recoverable;
    }
    pub(super) fn dispose_arrangement_clips_on_control(&mut self) -> bool {
        match catch_unwind(AssertUnwindSafe(|| {
            self.revision
                .restore(&mut self.arrangement_clips, &mut self.assembly)
        })) {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                self.phase = AudioPreparationPhase::FailedIncomplete;
                return false;
            }
            Err(payload) => {
                self.first_panic = Some(payload);
                self.phase = AudioPreparationPhase::FailedIncomplete;
                return false;
            }
        }
        if self
            .arrangement_clips
            .restore_root(&mut self.shared)
            .is_err()
        {
            self.phase = AudioPreparationPhase::FailedIncomplete;
            return false;
        }
        while self.arrangement_clips.has_next() {
            match catch_unwind(AssertUnwindSafe(|| self.arrangement_clips.dispose_next())) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
            }
        }
        true
    }
    pub(super) fn dispose_assembly_on_control(&mut self) -> bool {
        while self.assembly.has_next_disposal() {
            match catch_unwind(AssertUnwindSafe(|| self.assembly.dispose_next())) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
            }
        }
        if self.assembly.return_timing(&mut self.tempo).is_err() {
            self.phase = AudioPreparationPhase::FailedIncomplete;
            return false;
        }
        true
    }
    pub(super) fn dispose_session_on_control(&mut self) -> bool {
        while self.session.has_next_disposal() {
            match catch_unwind(AssertUnwindSafe(|| self.session.dispose_next())) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
            }
        }
        true
    }
    pub(super) fn dispose_structure_on_control(&mut self) -> bool {
        while self.structure.has_next_disposal() {
            match catch_unwind(AssertUnwindSafe(|| self.structure.dispose_next())) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
            }
        }
        true
    }
    pub(super) fn dispose_tempo_on_control(&mut self) -> bool {
        match catch_unwind(AssertUnwindSafe(|| self.tempo.cleanup())) {
            Ok(Ok(())) => true,
            Ok(Err(_)) => {
                self.phase = AudioPreparationPhase::FailedIncomplete;
                false
            }
            Err(payload) => {
                self.first_panic = Some(payload);
                self.phase = AudioPreparationPhase::FailedIncomplete;
                false
            }
        }
    }
    pub(super) fn dispose_shared_on_control(&mut self) -> bool {
        while self.shared.has_next_disposal() {
            match catch_unwind(AssertUnwindSafe(|| self.shared.dispose_next())) {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
                Err(payload) => {
                    self.first_panic = Some(payload);
                    self.phase = AudioPreparationPhase::FailedIncomplete;
                    return false;
                }
            }
        }
        true
    }
    /// Only actual normal partial-owner disposal permits original-bank recovery.
    /// Identity/refusal leaves the input bank, its Vec capacities and tokens intact.
    pub fn recover_on_control(
        &mut self,
        token: &AudioPreparationToken,
    ) -> Option<OwnedAudioInputs> {
        if !self.matches(token) || self.phase != AudioPreparationPhase::Recoverable {
            return None;
        }
        if self.arrangement_clips.clear_disposed().is_err()
            || self.assembly.clear_disposed().is_err()
        {
            return None;
        }
        // Scalar validation precedes original-owner extraction. Clearing disposed
        // rows frees no source/name allocation (only already-empty headers).
        if self.session.clear_disposed_rows().is_err() {
            return None;
        }
        if self.structure.clear_disposed_rows().is_err() {
            return None;
        }
        if self.shared.clear_disposed().is_err() {
            return None;
        }
        if self.current_sampler.restore_bank(&mut self.bank).is_err()
            || self.current_sampler.clear_metadata().is_err()
        {
            return None;
        }
        let bank = self.bank.take()?;
        self.slots.clear(); // normally disposed scalar rows; backing stays charged
        self.next_disposal = 0;
        self.reason = None;
        self.phase = AudioPreparationPhase::Vacant;
        Some(bank)
    }
}
