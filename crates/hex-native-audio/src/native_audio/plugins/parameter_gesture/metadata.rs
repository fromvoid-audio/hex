//! One newly touched target joins Root only after actual SDK validation and a
//! fully disposed isolated constructor-base query. No live processor restore.
use super::*;
use hex_audio::plugin_worker::{
    NativeWorkerAuthoredParameterProgress as Progress, ParameterPageQuery,
};

pub(in crate::native_audio::plugins) struct ExtendContext<'a> {
    pub host: &'a Hosting,
    pub observed: &'a [parameters::ObservedInventory],
    pub constructor_cache: &'a mut Vec<preparation::CachedCanonicalBases>,
    pub cancellation: Option<&'a RequestCancellation>,
}

struct ExtendTargetSpec {
    binding: Binding,
    class: [u8; 16],
    id: u32,
    page_hint: Option<u16>,
}

pub(super) fn extend(
    ctx: ExtendContext<'_>,
    control: &mut PublicationControl,
    binding: Binding,
    class: [u8; 16],
    origin: PluginParameterOrigin,
    steps: u32,
    recording: bool,
) -> Result<AuthoredSelection, Error> {
    extend_target(
        ctx,
        control,
        ExtendTargetSpec {
            binding,
            class,
            id: origin.parameter,
            page_hint: Some(origin.page_first),
        },
        |control| {
            // The original editor can perform its first change before the
            // hold is installed. Recheck automation capability just as at
            // gesture admission, even when the SDK value has moved.
            let (_, revision) =
                validate_current_parameter(control, binding, origin, steps, recording)?;
            Ok((
                steps,
                ParameterPageQuery {
                    first: origin.page_first,
                    revision,
                    conversion: None,
                },
            ))
        },
    )
}

pub(in crate::native_audio::plugins) fn extend_authored(
    ctx: ExtendContext<'_>,
    control: &mut PublicationControl,
    binding: Binding,
    class: [u8; 16],
    id: u32,
    hint: Option<u16>,
) -> Result<AuthoredSelection, String> {
    let cancellation = ctx.cancellation;
    extend_target(
        ctx,
        control,
        ExtendTargetSpec {
            binding,
            class,
            id,
            page_hint: hint,
        },
        |control| find_target(control, binding, id, hint, cancellation),
    )
    .map_err(|error| match error {
        Error::Refused(reason) | Error::SourceLost(reason) => reason,
    })
}

fn extend_target(
    ctx: ExtendContext<'_>,
    control: &mut PublicationControl,
    target: ExtendTargetSpec,
    query: impl FnOnce(&mut PublicationControl) -> Result<(u32, ParameterPageQuery), Error>,
) -> Result<AuthoredSelection, Error> {
    let ExtendContext {
        host,
        observed,
        constructor_cache,
        cancellation,
    } = ctx;
    let ExtendTargetSpec {
        binding,
        class,
        id,
        page_hint,
    } = target;
    let metadata = edits::source_metadata(control, binding, cancellation).map_err(refused)?;
    if metadata.selection().cid != class {
        return Err(lost());
    }
    let required_ids: Vec<u32> = metadata
        .authored_base_values()
        .map(|(old, _)| old)
        .chain(std::iter::once(id))
        .collect();
    let dense = metadata.dense_parameter();
    let selection = AuthoredSelection::from_targets_and_dense(
        required_ids.iter().copied().map(|id| (id, Some(class))),
        dense.map(|id| (id, class)),
    )
    .map_err(refused)?
    .ok_or_else(lost)?;
    let original = edits::original_state(control, binding, cancellation).map_err(refused)?;
    let playing = control
        .status
        .playing
        .load(std::sync::atomic::Ordering::Acquire);
    let cached = constructor_cache.iter().find_map(|entry| {
        (entry.binding() == binding
            && entry.selection().covers(Some(&selection))
            && entry.facts().canonical_state().processing_eq(&original))
        .then(|| {
            control
                .rebind_constructor_bases_on_control(entry.facts(), &selection, playing)
                .ok()
        })
        .flatten()
    });
    let constructor = if let Some(constructor) = cached {
        constructor
    } else {
        let expanded = preparation::expand_selection_with_observed(
            class,
            &required_ids,
            dense,
            observed,
            binding,
            page_hint,
        )
        .unwrap_or_else(|| selection.clone());
        let (captured_selection, captured_facts) = if expanded != selection {
            match edits::canonical_bases(
                host,
                control,
                edits::CanonicalBasesRequest {
                    binding,
                    state: &original,
                    selection: &expanded,
                    cancellation,
                    stopped: None,
                    diagnostics: None,
                },
            ) {
                Ok(facts) => (expanded, facts),
                Err(_) if !cancellation.is_some_and(RequestCancellation::is_cancelled) => {
                    let facts = edits::canonical_bases(
                        host,
                        control,
                        edits::CanonicalBasesRequest {
                            binding,
                            state: &original,
                            selection: &selection,
                            cancellation,
                            stopped: None,
                            diagnostics: None,
                        },
                    )
                    .map_err(refused)?;
                    (selection.clone(), facts)
                }
                Err(error) => return Err(refused(error)),
            }
        } else {
            let facts = edits::canonical_bases(
                host,
                control,
                edits::CanonicalBasesRequest {
                    binding,
                    state: &original,
                    selection: &selection,
                    cancellation,
                    stopped: None,
                    diagnostics: None,
                },
            )
            .map_err(refused)?;
            (selection.clone(), facts)
        };
        let projected = captured_facts
            .project_selection(&selection)
            .map_err(refused)?;
        preparation::store_cached_canonical_bases(
            constructor_cache,
            captured_selection,
            captured_facts,
        );
        projected
    };
    edits::check_cancel(cancellation).map_err(refused)?;
    let (steps, query) = query(control)?;
    let class = Hosting::saved_identity_on_control(&original)
        .map_err(refused)?
        .class;
    let token = admit(control, |control| {
        control.begin_native_source_parameter_extension_on_control(binding, class, id, steps, query)
    })?;
    let mut failure = None;
    loop {
        if cancellation.is_some_and(RequestCancellation::is_cancelled) {
            failure.get_or_insert_with(|| "vst3 metadata extension cancelled".to_owned());
        }
        let result = if failure.is_some() {
            control.drain_native_source_parameter_extension_on_control(binding, &token)
        } else {
            control.complete_native_source_parameter_extension_on_control(
                binding,
                &token,
                &constructor,
            )
        };
        match result {
            Ok(Progress::Pending)
            | Err(NativeControlError::PreparationBusy | NativeControlError::SourceBusy) => {}
            Ok(Progress::Armed {
                id: actual,
                steps: actual_steps,
                ..
            }) if failure.is_none() && actual == id && actual_steps == steps => {
                return Ok(selection);
            }
            Ok(Progress::Refused(reason)) if failure.is_none() => return Err(refused(reason)),
            Ok(Progress::Failed) if failure.is_none() => return Err(lost()),
            Ok(_) => {
                return Err(refused(failure.unwrap_or_else(|| {
                    "vst3 metadata changed · refresh the list".into()
                })));
            }
            Err(reason) if failure.is_none() => {
                // A source fence may refuse before consuming the SDK terminal.
                // Drain without publication; closure leaves late custody in Root.
                failure = Some(reason.to_string());
            }
            Err(_) => {
                return Err(refused(
                    failure.unwrap_or_else(|| "vst3 metadata extension failed".into()),
                ));
            }
        }
        edits::poll_control(control);
    }
}

/// Page decoding bounds the inventory; an increasing offset and fixed total
/// bound a cold lookup. PCM value revisions need not agree across pages: only
/// the fresh target row is used, and extension rechecks it on the same SDK lease.
fn find_target(
    control: &mut PublicationControl,
    binding: Binding,
    id: u32,
    hint: Option<u16>,
    cancellation: Option<&RequestCancellation>,
) -> Result<(u32, ParameterPageQuery), Error> {
    use hex_audio::plugin_worker::{ControllerRequest, NativeWorkerControllerProgress};
    let mut first = hint.unwrap_or(0);
    let mut hinted = first != 0;
    let mut total = None;
    loop {
        edits::check_cancel(cancellation).map_err(refused)?;
        let token = admit(control, |control| {
            control.begin_native_source_controller_query_on_control(
                binding,
                ControllerRequest::SelectedParameters { first },
            )
        })?;
        let mut cancelled = false;
        let page = loop {
            cancelled |= cancellation.is_some_and(RequestCancellation::is_cancelled);
            match control.poll_native_source_controller_query_on_control(binding, &token) {
                Ok(NativeWorkerControllerProgress::Pending)
                | Err(NativeControlError::PreparationBusy) => edits::poll_control(control),
                Ok(NativeWorkerControllerProgress::Page(page)) => break page,
                _ => return Err(refused("vst3 target metadata changed · refresh the list")),
            }
        };
        if cancelled {
            return Err(refused("vst3 target lookup cancelled"));
        }
        if page.first != first {
            return Err(lost());
        }
        if let Some(parameter) = page.as_slice().iter().find(|parameter| parameter.id == id) {
            if !parameter.is_editable() || !parameter.supports_authored_automation() {
                return Err(refused("vst3 target does not support automation"));
            }
            return Ok((
                parameter.step_count,
                ParameterPageQuery {
                    first,
                    revision: page.revision,
                    conversion: None,
                },
            ));
        }
        if hinted {
            first = 0;
            hinted = false;
            continue;
        }
        if *total.get_or_insert(page.total) != page.total {
            return Err(lost());
        }
        let next = first
            .checked_add(u16::try_from(page.as_slice().len()).map_err(|_| lost())?)
            .ok_or_else(lost)?;
        if next <= first || next >= page.total {
            return Err(refused("vst3 automation target is missing"));
        }
        first = next;
    }
}

#[cfg(all(test, feature = "allocation-probe"))]
impl Plugins {
    pub(crate) fn lookup_authored_target_for_test(
        control: &mut PublicationControl,
        binding: Binding,
        id: u32,
        hint: Option<u16>,
    ) -> Result<(u32, u16), String> {
        find_target(control, binding, id, hint, None)
            .map(|(steps, query)| (steps, query.first))
            .map_err(|error| match error {
                Error::Refused(reason) | Error::SourceLost(reason) => reason,
            })
    }
}

#[cfg(all(test, feature = "allocation-probe"))]
#[test]
fn lookup_authored_target_test_hook_symbol_is_retained() {
    let _ = Plugins::lookup_authored_target_for_test;
}
