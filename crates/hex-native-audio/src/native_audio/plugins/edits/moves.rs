//! Hosted VST3 effect reorder, instrument move, and track-effect move preparation.
use super::*;
use hex_engine::playback::{
    HostedInstrumentMove, HostedMoveRequest, HostedTrackEffectMove, HostedTrackEffectReorder,
};

impl Plugins {
    pub(in crate::native_audio::plugins) fn prepare_hosted_effect_reorder(
        &mut self,
        output: &mut WorkerPreparedOutput,
        input: &ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<Option<(hosted_move::MoveRoute, Binding)>, String> {
        let Some(route) = input.hosted_track_effect_reorder() else {
            return Ok(None);
        };
        let control = output.publication.control().ok_or("native output closed")?;
        if !control
            .status
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(None);
        }
        let predecessor = retained_move_predecessor(control, route.predecessor, input, desired)?;
        if control.status.native_effect_source() != Some(predecessor) {
            return Ok(None);
        }
        let device = route.device.value();
        let owner = ProcessorChainOwner::Track(route.track.value());
        let mut originals = self.sources.iter().filter(|source| {
            source.owner == owner
                && source.device == device
                && source.accepted
                && !source.retiring
                && source.project_generation == predecessor.context.project_generation
                && source.binding.root == predecessor.output_identity
        });
        let Some(original) = originals.next() else {
            return Ok(None);
        };
        if originals.next().is_some() {
            return Err("original vst3 reorder worker is ambiguous".into());
        }
        if original.editor_open
            || original.open_editor_group.is_some()
            || original.edit_backlog
            || original.pending_touch.is_some()
            || original
                .edit_recovery
                .is_some_and(|read| read.recovery && read.source != predecessor)
            || self
                .latency_notice
                .is_some_and(|(installed, _)| installed == predecessor)
        {
            return Ok(None);
        }
        let previous_binding = original.binding;
        let destination = PluginEffectDestination::Track(route.track);
        let mut state = None;
        input.visit_plugin_devices(|target, id, authored| {
            if target == destination && id == device {
                state = Some(authored);
            }
            Ok(())
        })?;
        let state = state.ok_or("staged vst3 reorder device changed")?;
        let identity =
            NativeProcessorIdentity::new(owner, device).map_err(|error| error.to_string())?;
        if !matches_direct_effect_profile(
            control,
            identity,
            previous_binding,
            state,
            input.sample_rate(),
            cancellation,
        )? {
            return Ok(None);
        }
        self.prepare_edit_source(
            output,
            EditDeviceTarget {
                input,
                destination,
                device,
                state,
            },
            desired,
            cancellation,
            PrepareEditSourceOptions {
                fresh_source: true,
                powering_on: false,
            },
        )?;
        let mut prepared = self.sources.iter().filter(|source| {
            source.owner == owner
                && source.device == device
                && !source.accepted
                && !source.retiring
                && source.project_generation == input.context().project_generation
                && source.operation.edit_context() == Some(input.context())
                && source.binding.root == predecessor.output_identity
                && source.binding != previous_binding
        });
        let fresh = prepared
            .next()
            .ok_or("fresh vst3 reorder worker is unavailable")?
            .binding;
        if prepared.next().is_some() {
            return Err("fresh vst3 reorder worker is ambiguous".into());
        }
        let control = output.publication.control().ok_or("native output closed")?;
        if control.status.native_effect_source() != Some(predecessor)
            || !matches_direct_effect_profile(
                control,
                identity,
                fresh,
                state,
                input.sample_rate(),
                cancellation,
            )?
        {
            return Err("fresh vst3 reorder worker or playback source changed".into());
        }
        Ok(Some((
            hosted_move::MoveRoute::prepare(
                input.context(),
                route.predecessor,
                HostedMoveRequest::Reorder(HostedTrackEffectReorder {
                    track: route.track,
                    device: route.device,
                    previous_binding,
                    binding: fresh,
                }),
                predecessor,
            ),
            fresh,
        )))
    }

    pub(in crate::native_audio::plugins) fn fresh_instrument_move(
        &self,
        control: &PublicationControl,
        input: &ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        bindings: &[Binding],
    ) -> Result<Option<hosted_move::MoveRoute>, String> {
        let Some(route) = input.hosted_instrument_move() else {
            return Ok(None);
        };
        if !control
            .status
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(None);
        }
        let predecessor = retained_move_predecessor(control, route.predecessor, input, desired)?;
        let device = route.device.value();
        let donor = ProcessorChainOwner::Track(route.donor.value());
        let receiver = ProcessorChainOwner::Track(route.receiver.value());
        let mut sources = self.sources.iter().filter(|source| {
            source.owner == donor
                && source.device == device
                && source.project_generation == predecessor.context.project_generation
                && source.accepted
                && !source.retiring
                && source.binding.root == predecessor.output_identity
        });
        let source = sources
            .next()
            .ok_or("original vst3 move worker is unavailable")?;
        if sources.next().is_some() {
            return Err("original vst3 move worker is ambiguous".into());
        }
        // The read mode also covers ordinary Resident polling. A read at
        // the exact predecessor stays with the same physical worker. An
        // observed latency restart or a recovery read from another source
        // still needs to settle before the move.
        if source.editor_open
            || source.open_editor_group.is_some()
            || source.edit_backlog
            || source
                .edit_recovery
                .is_some_and(|read| read.recovery && read.source != predecessor)
            || self
                .latency_notice
                .is_some_and(|(source, _)| source == predecessor)
            || source.pending_touch.is_some()
        {
            return Err("running vst3 move requires one settled instrument route".into());
        }
        let mut prepared = self.sources.iter().filter(|candidate| {
            candidate.owner == receiver
                && candidate.device == device
                && candidate.project_generation == predecessor.context.project_generation
                && !candidate.accepted
                && !candidate.retiring
                && candidate.operation.edit_context() == Some(input.context())
                && candidate.binding.root == predecessor.output_identity
                && candidate.binding != source.binding
                && bindings.contains(&candidate.binding)
        });
        let fresh = prepared
            .next()
            .ok_or("fresh vst3 move worker is unavailable")?;
        if prepared.next().is_some() {
            return Err("fresh vst3 move worker is ambiguous".into());
        }
        Ok(Some(hosted_move::MoveRoute::prepare(
            input.context(),
            route.predecessor,
            HostedMoveRequest::Instrument(HostedInstrumentMove {
                donor: route.donor,
                receiver: route.receiver,
                device: route.device,
                donor_binding: source.binding,
                receiver_binding: fresh.binding,
            }),
            predecessor,
        )))
    }

    /// Correlate a fresh source selected by the ordinary compiler with the
    /// exact staged move. The donor remains owned by the applied graph.
    pub(in crate::native_audio::plugins) fn fresh_track_effect_move(
        &self,
        control: &mut PublicationControl,
        input: &ResidentEffectPreparation<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        bindings: &[Binding],
        cancellation: Option<&RequestCancellation>,
    ) -> Result<Option<hosted_move::MoveRoute>, String> {
        let Some(route) = input.hosted_track_effect_move() else {
            return Ok(None);
        };
        if !control
            .status
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(None);
        }
        let predecessor = retained_move_predecessor(control, route.predecessor, input, desired)?;
        if control.status.native_effect_source() != Some(predecessor) {
            return Ok(None);
        }
        let device = route.device.value();
        let donor = ProcessorChainOwner::Track(route.donor.value());
        let receiver = ProcessorChainOwner::Track(route.receiver.value());
        let mut donors = self.sources.iter().filter(|source| {
            source.owner == donor
                && source.device == device
                && source.accepted
                && !source.retiring
                && source.project_generation == predecessor.context.project_generation
                && source.binding.root == predecessor.output_identity
        });
        let Some(original) = donors.next() else {
            return Ok(None);
        };
        if donors.next().is_some() {
            return Err("original vst3 move worker is ambiguous".into());
        }
        if original.editor_open
            || original.open_editor_group.is_some()
            || original.edit_backlog
            || original
                .edit_recovery
                .is_some_and(|read| read.recovery && read.source != predecessor)
            || self
                .latency_notice
                .is_some_and(|(installed, _)| installed == predecessor)
            || original.pending_touch.is_some()
        {
            return Ok(None);
        }
        let mut prepared = self.sources.iter().filter(|source| {
            source.owner == receiver
                && source.device == device
                && !source.accepted
                && !source.retiring
                && source.project_generation == input.context().project_generation
                && source.operation.edit_context() == Some(input.context())
                && source.binding.root == predecessor.output_identity
                && source.binding != original.binding
                && bindings.contains(&source.binding)
        });
        let Some(fresh) = prepared.next() else {
            return Ok(None);
        };
        if prepared.next().is_some() {
            return Err("fresh vst3 move worker is ambiguous".into());
        }
        let identity =
            NativeProcessorIdentity::new(receiver, device).map_err(|error| error.to_string())?;
        let binding = fresh.binding;
        let mut state = None;
        input.visit_plugin_devices(|destination, id, authored| {
            if !destination.is_instrument() && destination.owner() == receiver && id == device {
                state = Some(authored);
            }
            Ok(())
        })?;
        let state = state.ok_or("fresh vst3 effect receiver changed")?;
        let supported = matches_direct_effect_profile(
            control,
            identity,
            binding,
            state,
            input.sample_rate(),
            cancellation,
        )?;
        Ok(supported.then(|| {
            hosted_move::MoveRoute::prepare(
                input.context(),
                route.predecessor,
                HostedMoveRequest::Effect(HostedTrackEffectMove {
                    donor: route.donor,
                    receiver: route.receiver,
                    device: route.device,
                    binding,
                }),
                predecessor,
            )
        }))
    }
}

fn matches_direct_effect_profile(
    control: &mut PublicationControl,
    identity: NativeProcessorIdentity,
    binding: Binding,
    state: &NativeDeviceState,
    sample_rate: u32,
    cancellation: Option<&RequestCancellation>,
) -> Result<bool, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
    loop {
        check_cancel(cancellation)?;
        match control.with_native_effect_definition(&[binding], |definition| {
            Ok(definition.matches_track_effect_move_on_control(
                identity,
                binding,
                state,
                sample_rate,
            ))
        }) {
            Err(
                hex_audio::prepared::NativeControlError::PreparationBusy
                | hex_audio::prepared::NativeControlError::SelectionBusy,
            ) if std::time::Instant::now() < deadline => {
                poll_control(control);
            }
            result => return result.map_err(|error| error.to_string()),
        }
    }
}

fn retained_move_predecessor(
    control: &PublicationControl,
    predecessor: hex_session::service::ResidentRuntimeLoop,
    input: &ResidentEffectPreparation<'_>,
    desired: Option<&CanonicalAudioSourceSnapshot>,
) -> Result<AppliedAudioSource, String> {
    control
        .status
        .recording_source()
        .filter(|installed| {
            installed.output_identity == predecessor.output_identity
                && installed.audio_revision == predecessor.audio_revision
                && Some(installed.context) == predecessor.source_context
                && desired.is_some_and(|desired| desired.context() == installed.context)
                && installed.context.project_generation == input.context().project_generation
                && installed.context.editor_revision.checked_add(1)
                    == Some(input.context().editor_revision)
        })
        .ok_or_else(|| "original vst3 move publication changed".into())
}
