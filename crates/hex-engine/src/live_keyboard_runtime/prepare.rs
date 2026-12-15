//! Control-side bank, tuning, storage-bound, and musical-clock preparation.
use super::*;

impl ComputerKeyboardRuntime {
    pub(crate) fn prepare(
        project: &hex_project::Project,
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
    ) -> Result<Self, Invalid> {
        let track_data = project
            .tracks()
            .iter()
            .find(|candidate| candidate.id() == track)
            .ok_or(Invalid("computer keyboard track is unavailable"))?;
        let device = track_data
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or(Invalid("select a track with an enabled instrument"))?;
        let registry = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("instrument registry is unavailable"))?;
        let instrument = crate::native_device_resources::prepare_instrument(
            project,
            &registry,
            device.id(),
            device.state(),
            &hex_lattice::DevicePreparationContext {
                sample_rate: project.sample_rate(),
                tuning: &project.tuning().table().map_err(|e| Invalid(e.0))?,
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
            None,
        )
        .map_err(|_| Invalid("computer keyboard instrument preparation failed"))?;
        let mut runtime =
            Self::prepare_instrument(track, input, project.sample_rate(), instrument.as_ref())?;
        runtime.tuning = project.tuning().table().map_err(|e| Invalid(e.0))?;
        runtime.instrument_id = Some(device.id());
        Ok(runtime)
    }

    pub(super) fn prepare_instrument(
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        sample_rate: u32,
        instrument: &dyn hex_lattice::PreparedNativeInstrument,
    ) -> Result<Self, Invalid> {
        Self::prepare_instrument_with_continuation(track, input, sample_rate, instrument, false)
    }
    pub(super) fn prepare_instrument_with_continuation(
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        sample_rate: u32,
        instrument: &dyn hex_lattice::PreparedNativeInstrument,
        promoted: bool,
    ) -> Result<Self, Invalid> {
        let continuation = if promoted {
            instrument
                .prepare_mutable_continuation_runtime()
                .map_err(|_| Invalid("computer keyboard continuation preparation failed"))?
        } else {
            None
        };
        let factory = match continuation {
            Some(factory) => Some(factory),
            None => instrument
                .prepare_mutable_runtime()
                .map_err(|_| Invalid("computer keyboard runtime preparation failed"))?,
        };
        Self::prepare_from_capabilities(
            track,
            input,
            sample_rate,
            Some(instrument),
            factory.as_deref(),
            None,
            None,
        )
    }
    pub(crate) fn prepare_resource_mutable(
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        sample_rate: u32,
        factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
        resources: crate::native_device_resources::PreparedDeviceResourceLease,
    ) -> Result<Self, Invalid> {
        Self::prepare_from_capabilities(
            track,
            input,
            sample_rate,
            None,
            Some(factory),
            Some(resources),
            None,
        )
    }
    pub(super) fn prepare_from_capabilities(
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        sample_rate: u32,
        instrument: Option<&dyn hex_lattice::PreparedNativeInstrument>,
        factory: Option<&dyn hex_lattice::PreparedMutableInstrumentRuntime>,
        resources: Option<crate::native_device_resources::PreparedDeviceResourceLease>,
        source: Option<&source_input::SourceInputPreparation<'_>>,
    ) -> Result<Self, Invalid> {
        let resource_view = resources.as_ref().map_or(
            &hex_lattice::EMPTY_DEVICE_RESOURCES as &dyn hex_lattice::DeviceResources,
            |lease| lease.resources(),
        );
        let retarget = factory
            .map(|factory| factory.prepare_history_retarget_target())
            .transpose()
            .map_err(|_| Invalid("computer keyboard retarget preparation failed"))?
            .and_then(|preparation| match preparation {
                hex_lattice::InstrumentHistoryRetargetPreparation::Prepared(proof) => Some(proof),
                _ => None,
            });
        let mutable = factory
            .map(|factory| {
                NativeInstrumentRuntimePair::new_with_resources(
                    factory,
                    NativeInstrumentRuntimeLimits {
                        max_pair_bytes: 2 * 1024 * 1024,
                        max_events_per_block: 259,
                        max_active_occurrences: VOICES,
                        max_tail_frames: crate::mutable_instrument::max_mutable_tail_frames(
                            sample_rate,
                        )
                        .ok_or(hex_lattice::NativeInstrumentRuntimeError::RuntimeBudgetExceeded)?,
                    },
                    resource_view,
                )
            })
            .transpose()
            .map_err(|_| Invalid("computer keyboard runtime exceeds its storage budget"))?;
        let context = if mutable.is_none() && source.is_none() {
            instrument
                .ok_or(Invalid(
                    "computer keyboard analytic capability is unavailable",
                ))?
                .prepare_shared_analytic_context()
                .map_err(|_| Invalid("computer keyboard context preparation failed"))?
        } else {
            None
        };
        if context.as_ref().is_some_and(|context| {
            context.declared_context_bytes() > hex_lattice::MAX_SHARED_ANALYTIC_CONTEXT_BYTES
        }) {
            return Err(Invalid(
                "computer keyboard context exceeds its storage budget",
            ));
        }
        let mut samplers = Vec::new();
        if mutable.is_none() && source.and_then(|source| source.runtime).is_none() {
            samplers
                .try_reserve_exact(input.template_count())
                .map_err(|_| Invalid("computer keyboard storage is unavailable"))?;
        }
        let mut supported = if input.has_full_note_table() {
            SupportedNotes::Live(Box::new([false; NOTES]))
        } else {
            SupportedNotes::Computer([false; COMPUTER_NOTES])
        };
        let mut release_frames = source.and_then(|source| source.runtime).map_or_else(
            || {
                mutable
                    .as_ref()
                    .map_or(0, NativeInstrumentRuntimePair::max_release_tail_frames)
            },
            MutableInstrumentTrackRuntime::max_release_tail_frames,
        );
        for (index, supported_note) in supported
            .iter_mut()
            .enumerate()
            .take(input.template_count())
        {
            let (pitch, velocity) = input
                .template_note(index)
                .ok_or(Invalid("keyboard template index is invalid"))?;
            if let Some(runtime) = source.and_then(|source| source.runtime) {
                *supported_note = runtime.validates_live_note(pitch, velocity);
                continue;
            }
            if let Some(runtime) = mutable.as_ref() {
                // Validate against the actual native runtime too. A provider's
                // optional source validator may not cover every pitch domain.
                *supported_note = instrument.is_none_or(|instrument| {
                    instrument.validate_event_note(pitch, velocity).is_ok()
                }) && runtime
                    .preflight_event_batch(
                        &[NativeInstrumentEvent::NoteOn {
                            frame_offset: 0,
                            occurrence_id: 1,
                            pitch,
                            velocity,
                        }],
                        1,
                        resource_view,
                    )
                    .is_ok();
                continue;
            }
            let sampler = if let Some(owner) = source.and_then(|source| source.context.as_ref()) {
                owner
                    .context()
                    .prepare_note(pitch, velocity)
                    .ok()
                    .map(Sampler::Shared)
            } else if let Some(context) = &context {
                context
                    .prepare_note(pitch, velocity)
                    .ok()
                    .map(Sampler::Shared)
            } else {
                instrument
                    .ok_or(Invalid(
                        "computer keyboard analytic capability is unavailable",
                    ))?
                    .prepare_note(pitch, velocity)
                    .ok()
                    .map(Sampler::Inline)
            };
            if let Some(sampler) = sampler {
                release_frames = release_frames.max(match sampler {
                    Sampler::Inline(note) => note.release_frames(),
                    Sampler::Shared(note) => note.release_frames(),
                });
                *supported_note = true;
            }
            samplers.push(sampler);
        }
        if input.is_note_audition() {
            if supported[..input.template_count()]
                .iter()
                .any(|valid| !valid)
            {
                return Err(Invalid(
                    "instrument cannot audition the complete selected chord",
                ));
            }
            if let Some(runtime) = &mutable {
                if input.template_count() > runtime.max_active_occurrences() {
                    return Err(Invalid("selected chord exceeds instrument voice capacity"));
                }
                let mut events = [NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 0,
                }; COMPUTER_KEY_COUNT];
                for (index, event) in events.iter_mut().enumerate().take(input.template_count()) {
                    let (pitch, velocity) = input
                        .template_note(index)
                        .ok_or(Invalid("keyboard template index is invalid"))?;
                    *event = NativeInstrumentEvent::NoteOn {
                        frame_offset: 0,
                        occurrence_id: index as u64 + 1,
                        pitch,
                        velocity,
                    };
                }
                runtime
                    .preflight_event_batch(&events[..input.template_count()], 1, resource_view)
                    .map_err(|_| Invalid("instrument refused the complete selected chord"))?;
            }
        }
        if !supported.iter().any(|supported| *supported) {
            return Err(Invalid(
                "computer keyboard instrument supports no playable pitches",
            ));
        }
        let storage_limit = input.runtime_storage_limit_on_control();
        let capture = input
            .ordered_keys
            .as_ref()
            .map(|_| Box::new(crate::midi_capture::CaptureStorage::default()));
        let result = Self {
            resources,
            track,
            instrument_id: None,
            expression: None,
            input: KeyboardInput::Lease(input),
            samplers,
            supported,
            context,
            mutable,
            source_input: source
                .map(|source| source_input::SourceInputState::prepare(track, source))
                .transpose()?,
            retarget,
            tuning_family: None,
            tuning_preservation: false,
            tuning: Default::default(),
            release_frames,
            primary: [None; VOICES],
            scratch: [None; VOICES],
            desired: [0; COMPUTER_KEY_COUNT],
            rejected_desired: [0; COMPUTER_KEY_COUNT],
            scratch_rejected_desired: [0; COMPUTER_KEY_COUNT],
            activation_epoch: None,
            next_id: 0,
            scratch_next_id: 0,
            age: 0,
            scratch_age: 0,
            audition_gate: AuditionGate::default(),
            scratch_audition_gate: AuditionGate::default(),
            monitor_anchor: None,
            scratch_monitor_anchor: None,
            boundary: false,
            faulted: false,
            preserve_on_handoff: false,
            lease_detached: false,
            live_batch: None,
            live_consumed: 0,
            live_activation: None,
            scratch_live_activation: None,
            hardware_sustain: 0,
            scratch_hardware_sustain: 0,
            capture,
        };
        if result
            .storage_bytes()
            .is_none_or(|bytes| bytes > storage_limit)
        {
            return Err(Invalid("computer keyboard storage exceeds its budget"));
        }
        Ok(result)
    }
    pub(crate) fn set_resource_identity(
        &mut self,
        device: hex_project::DeviceId,
        tuning: hex_lattice::TuningTable,
    ) {
        self.instrument_id = Some(device);
        self.tuning = tuning;
    }
    pub(crate) fn set_tuning_family(
        &mut self,
        family: crate::prepared_revision::TuningContinuationFamily,
    ) {
        self.tuning_family = Some(family);
    }
    pub(crate) fn tuning_hint(&self) -> Option<ComputerKeyboardTuningHint> {
        Some(ComputerKeyboardTuningHint {
            family: self.tuning_family?,
            track: self.track,
            input: Arc::clone(self.input.lease()?),
            promoted: self.mutable.is_some()
                || self
                    .source_input
                    .as_ref()
                    .is_some_and(|source| source.mutable),
        })
    }
    pub(crate) fn prepare_for_tuning(
        project: &hex_project::Project,
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        family: crate::prepared_revision::TuningContinuationFamily,
        hint: &ComputerKeyboardTuningHint,
    ) -> Result<Self, Invalid> {
        if hint.family != family
            || hint.track != track
            || !Arc::ptr_eq(&hint.input, &input)
            || input.is_cancelled()
        {
            return Err(Invalid("computer keyboard tuning lease is stale"));
        }
        let device = project
            .track(track)
            .and_then(|track| track.instrument())
            .filter(|device| !device.bypassed())
            .ok_or(Invalid("computer keyboard instrument is unavailable"))?;
        let tuning = project.tuning().table().map_err(|e| Invalid(e.0))?;
        let registry = hex_devices::native_instrument_registry()
            .map_err(|_| Invalid("instrument registry is unavailable"))?;
        let instrument = crate::native_device_resources::prepare_instrument(
            project,
            &registry,
            device.id(),
            device.state(),
            &hex_lattice::DevicePreparationContext {
                sample_rate: project.sample_rate(),
                tuning: &tuning,
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
            None,
        )
        .map_err(|_| Invalid("computer keyboard tuning preparation failed"))?;
        let mut result = Self::prepare_instrument_with_continuation(
            track,
            input,
            project.sample_rate(),
            instrument.as_ref(),
            hint.promoted,
        )?;
        result.instrument_id = Some(device.id());
        result.tuning = tuning;
        result.tuning_family = Some(family);
        result.tuning_preservation = true;
        result.preserve_on_handoff = true;
        Ok(result)
    }
    pub(crate) fn tuning_preservation_matches(&self, previous: &Self) -> bool {
        self.tuning_preservation
            && self.tuning_family.is_some()
            && self.tuning_family == previous.tuning_family
            && self.track == previous.track
            && self.instrument_id == previous.instrument_id
            && self.input.same_lease(&previous.input)
    }

    pub(crate) fn storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(
                self.source_input
                    .as_ref()
                    .map_or(0, |_| std::mem::size_of::<source_input::SourceInputState>()),
            )?
            .checked_add(self.supported.extra_storage_bytes())?
            .checked_add(self.capture.as_ref().map_or(0, |_| {
                std::mem::size_of::<crate::midi_capture::CaptureStorage>()
            }))?
            .checked_add(
                self.retarget
                    .as_ref()
                    .map_or(0, |proof| proof.declared_fixed_storage_bytes()),
            )?
            .checked_add(
                self.input
                    .lease()
                    .map_or(0, |input| input.control_storage_bytes()),
            )?
            .checked_add(
                self.samplers
                    .capacity()
                    .checked_mul(std::mem::size_of::<Option<Sampler>>())?,
            )?
            .checked_add(
                self.context
                    .as_ref()
                    .map_or(0, |context| context.declared_context_bytes()),
            )?
            .checked_add(self.mutable.as_ref().map_or(
                Some(0),
                NativeInstrumentRuntimePair::fixed_storage_pair_bytes,
            )?)
    }
    pub(crate) fn musical_clock<'a>(
        &mut self,
        timing: &'a crate::prepared_tempo::SessionTimingView<'_>,
        performance_frame: u64,
        playing: bool,
    ) -> Result<KeyboardClock<'a>, Invalid> {
        if playing {
            self.scratch_monitor_anchor = None;
            return Ok(KeyboardClock::Playing {
                timing,
                start: performance_frame,
            });
        }
        let (start_age, beat, micro_bpm) = match self.scratch_monitor_anchor {
            Some(anchor) => anchor,
            None => {
                use crate::MidiTiming;
                let anchor = (
                    self.scratch_age,
                    timing
                        .frame_to_beat(performance_frame)
                        .map_err(|_| Invalid("computer keyboard monitor clock unavailable"))?
                        .raw(),
                    timing
                        .micro_bpm_at_frame(performance_frame)
                        .map_err(|_| Invalid("computer keyboard monitor tempo unavailable"))?,
                );
                self.scratch_monitor_anchor = Some(anchor);
                anchor
            }
        };
        use crate::MidiTiming;
        Ok(KeyboardClock::Monitor {
            beat,
            elapsed: self
                .scratch_age
                .checked_sub(start_age)
                .ok_or(Invalid("computer keyboard monitor clock reversed"))?,
            micro_bpm,
            sample_rate: timing.sample_rate(),
        })
    }
}
