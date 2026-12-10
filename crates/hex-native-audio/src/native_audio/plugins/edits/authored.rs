//! Lane preparation extends the original hosted worker before source matching.
//! SDK queries and isolated constructor facts retain their existing owners;
//! cached UI pages supply only optional lookup hints, never eligibility.
use super::*;

impl Plugins {
    pub(super) fn extend_edit_targets(
        &mut self,
        control: &mut PublicationControl,
        target: EditDeviceTarget<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
        options: PrepareEditSourceOptions,
    ) -> Result<(), String> {
        let EditDeviceTarget {
            input,
            destination,
            device,
            state,
        } = target;
        if !input.preparing_edit() || options.fresh_source || options.powering_on {
            return Ok(());
        }
        let Some(desired_sparse) =
            AuthoredSelection::from_targets(input.authored_plugin_targets(device))?
        else {
            return Ok(());
        };
        let desired_dense = input
            .modulated_plugin_target(device)?
            .map(|(parameter, _)| parameter);
        let Some(index) = self.sources.iter().rposition(|source| {
            source.accepted
                && !source.retiring
                && source.project_generation == input.context().project_generation
                && source.owner == destination.owner()
                && source.device == device
        }) else {
            return Ok(());
        };
        let same_dense_parameter = self.sources[index]
            .authored
            .as_ref()
            .and_then(AuthoredSelection::dense_parameter)
            == desired_dense;
        let mut upstream_topology_changed = false;
        let mut preserves_timing = true;
        if let Some(desired) = desired.filter(|source| {
            source.context().project_generation == input.context().project_generation
        }) {
            let previous = desired.effect_preparation();
            upstream_topology_changed = input.hosted_track_effect_reorder().is_none()
                && input.upstream_chain_topology_changed(&previous, destination, device);
            preserves_timing = input.preserves_authored_plugin_timing(
                &previous,
                device,
                control.plugin_callback_quantum_on_control(),
            );
        }
        if !should_extend_edit_targets(ExtendEditTargetsCheck {
            is_instrument: destination.is_instrument(),
            preparing_edit: input.preparing_edit(),
            fresh_source: options.fresh_source,
            powering_on: options.powering_on,
            same_dense_parameter,
            upstream_topology_changed,
            preserves_timing,
        }) {
            return Ok(());
        }
        if self.sources[index]
            .authored
            .as_ref()
            .is_some_and(|armed| armed.covers(Some(&desired_sparse)))
        {
            return Ok(());
        }
        let binding = self.sources[index].binding;
        if self.is_binding_degraded_on_control(control, binding) {
            return Ok(());
        }
        if !original_state(control, binding, cancellation)?.processing_eq(state)
            && !captured_state_approved(control, binding, state, cancellation)?
        {
            // An actual processor-state replacement keeps its existing fresh
            // preparation path; equal class alone cannot retain this worker.
            return Ok(());
        }
        for (id, class) in input.authored_plugin_targets(device) {
            check_cancel(cancellation)?;
            let armed = armed_selection(control, binding, cancellation)?;
            let class = class.ok_or("authored vst3 class is missing")?;
            if armed
                .as_ref()
                .is_some_and(|armed| armed.contains(class, id))
            {
                continue;
            }
            // The metadata extension uses the same serialized controller as
            // display polling and editor visibility queries. Finish any
            // admitted read on its original owner before starting the edit,
            // while retaining its explicit terminal.
            self.yield_parameters_to_control(control, input.context(), cancellation)?;
            self.drain_editor_queries_for_control(control, binding, input.context(), cancellation)?;
            let hint = self
                .observed_parameters
                .iter()
                .find(|inventory| {
                    inventory.binding == binding
                        && inventory.query.context.project_generation
                            == input.context().project_generation
                        && inventory.query.device.value() == device
                        && inventory.query.output_identity == binding.root
                })
                .and_then(|inventory| inventory.rows.iter().find(|row| row.id == id))
                .map(|row| row.page_first);
            let host = self
                .host
                .as_ref()
                .ok_or("qualified vst3 helper unavailable")?;
            let observed = &self.observed_parameters;
            let constructor_cache = &mut self.cached_constructor_bases;
            let current = |control: &PublicationControl| {
                let playing = control.status.playing.load(Acquire);
                control
                    .status
                    .native_parameter_source(playing)
                    .map(|(source, epoch)| (source, (epoch, playing)))
            };
            let before = current(control);
            let mut extend = |control: &mut PublicationControl| {
                parameter_gesture::metadata::extend_authored(
                    parameter_gesture::metadata::ExtendContext {
                        host,
                        observed,
                        constructor_cache,
                        cancellation,
                    },
                    control,
                    binding,
                    class,
                    id,
                    hint,
                )
            };
            let selection = match extend(control) {
                // The metadata operation has drained its old token. Revalidate
                // once when transport advanced on the same installed graph.
                Err(_)
                    if before.zip(current(control)).is_some_and(
                        |((old, old_transport), (new, new_transport))| {
                            old == new && old_transport != new_transport
                        },
                    ) =>
                {
                    extend(control)?
                }
                result => result?,
            };
            self.sources[index].authored = Some(selection);
        }
        Ok(())
    }
}
