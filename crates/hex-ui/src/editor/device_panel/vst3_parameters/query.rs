//! Hosted VST3 parameter query and conversion result installation.
use super::*;

pub(in crate::editor) fn ensure_panel(
    view: &mut EditorView,
    device: DeviceId,
    cx: &mut Context<EditorView>,
) {
    if view.device_panel.gesture.snapshot().is_some() {
        return;
    }
    let Some(owner) = view.device_panel.owner else {
        return;
    };
    let Some(context) = current_context(view) else {
        return;
    };
    let output_identity = view
        .audio
        .as_ref()
        .and_then(|audio| audio.control.output_identity())
        .unwrap_or(0);
    let (key, path) = cache_location(view, device).unwrap_or_default();
    let cache_enabled = !key.is_empty();
    if view
        .device_panel
        .vst3_parameters
        .panels
        .contains_key(&device)
    {
        let same = view
            .device_panel
            .vst3_parameters
            .panels
            .get(&device)
            .is_some_and(|panel| panel.owner == owner && panel.key == key);
        if same {
            let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device) else {
                return;
            };
            if panel.query.context.project_generation != context.project_generation
                || panel.query.context.editor_revision != context.editor_revision
                || panel.query.output_identity != output_identity
            {
                panel.query.context = context;
                panel.query.output_identity = output_identity;
                panel.mark_values_stale();
            }
            return;
        }
        retire_panel(view, device);
    }
    let query = PluginParameterQuery {
        context,
        device,
        output_identity,
        request_id: 0,
        page_first: None,
    };
    let search = cx.new(super::super::super::browser_input::plugin_parameter_search);
    let placeholder_knob = placeholder_knob(device, cx);
    let search_id = search.entity_id();
    let observe_search = cx.observe(&search, move |view, _, cx| {
        if let Some(panel) = view
            .device_panel
            .vst3_parameters
            .panels
            .values_mut()
            .find(|panel| panel.search.entity_id() == search_id)
        {
            panel.filter = panel.search.read(cx).text().trim().to_lowercase();
            panel.refilter(true);
        }
        cx.notify();
    });
    view.device_panel.vst3_parameters.panels.insert(
        device,
        Panel {
            owner,
            key: key.clone(),
            cache_path: path.clone(),
            cache_loading: cache_enabled,
            cache_write_pending: false,
            cache_needs_save: false,
            cache_error: None,
            query,
            complete_inventory: None,
            source: None,
            descriptor_signature: None,
            total: None,
            result: None,
            matched: Arc::default(),
            filter: String::new(),
            search,
            _observe_search: observe_search,
            scroll: UniformListScrollHandle::new(),
            scrollbar: scrollbar::State::default(),
            visible_pages: BTreeSet::new(),
            priority_page: None,
            queued_touch: None,
            live_values: HashMap::new(),
            formatted_steps: HashMap::new(),
            format_unsupported: BTreeSet::new(),
            drag_preview: None,
            pending_touch: None,
            pending_touch_request: None,
            last_touched: None,
            touch_unavailable: false,
            follow_knob: None,
            placeholder_knob,
            next_page: 0,
            knobs: HashMap::new(),
            row_placeholders: HashMap::new(),
            next_query_at: Instant::now(),
            unchanged_page_polls: 0,
            retry_count: 0,
        },
    );
    if !cache_enabled {
        return;
    }
    let weak = cx.entity().downgrade();
    let load_key = key.clone();
    let load_path = path.clone();
    let completion_key = key;
    cx.spawn(async move |_, cx| {
        let cache = cx
            .background_executor()
            .spawn(async move { cache::load(&load_path, &load_key) })
            .await;
        let _ = weak.update(cx, |view, cx| {
            let Some(panel) = view
                .device_panel
                .vst3_parameters
                .panels
                .get_mut(&device)
                .filter(|panel| {
                    panel.key == completion_key
                        && panel.query.context.project_generation
                            == query.context.project_generation
                })
            else {
                return;
            };
            panel.cache_loading = false;
            match cache {
                Ok(Some(cached)) => {
                    panel.total = u16::try_from(cached.rows.len()).ok();
                    panel.descriptor_signature = Some(cached.descriptor_signature);
                    panel.result = Some(Arc::new(cached.rows));
                    panel.refilter(false);
                }
                Ok(None) => {}
                Err(error) => panel.cache_error = Some(error),
            }
            panel.unchanged_page_polls = 0;
            panel.next_query_at = Instant::now();
            cx.notify();
        });
    })
    .detach();
}

pub(in crate::editor) fn install_result(
    view: &mut EditorView,
    result: PluginParameterResult,
    revision: u64,
) {
    let Some((pending, _)) = view.device_panel.vst3_parameters.in_flight else {
        return;
    };
    if pending != result.query {
        return;
    }
    view.device_panel.vst3_parameters.deferred_result = Some((result, revision));
}

pub(in crate::editor) fn install_conversion_result(
    view: &mut EditorView,
    result: PluginParameterConversionResult,
    revision: u64,
) {
    let state = &view.device_panel.vst3_parameters;
    let matches_parse = state
        .conversion
        .as_ref()
        .is_some_and(|pending| pending.query == result.query);
    let matches_format = state
        .live_format
        .as_ref()
        .is_some_and(|pending| pending.query == result.query);
    if matches_parse || matches_format {
        view.device_panel.vst3_parameters.conversion_result = Some((result, revision));
    }
}

pub(in crate::editor) fn request_live_format(
    view: &mut EditorView,
    request: QueuedFormat,
    cx: &mut Context<EditorView>,
) {
    view.device_panel.vst3_parameters.queued_format = Some(request);
    pump_live_format(view, cx);
}

pub(in crate::editor) fn pump_live_format(view: &mut EditorView, cx: &mut Context<EditorView>) {
    if view.device_panel.vst3_parameters.conversion.is_some()
        || view.device_panel.vst3_parameters.live_format.is_some()
    {
        return;
    }
    let Some(queued) = view.device_panel.vst3_parameters.queued_format.take() else {
        return;
    };
    let Some(applied_source) = refresh_source(view) else {
        return;
    };
    if current_context(view) != Some(queued.context)
        || applied_source.output_identity != queued.output_identity
        || !refreshable_device(view, queued.device, applied_source)
    {
        return;
    }
    let still_current = view
        .device_panel
        .vst3_parameters
        .panels
        .get(&queued.device)
        .is_some_and(|panel| {
            panel.source == Some(queued.source)
                && panel.query.context == queued.context
                && panel.query.output_identity == queued.output_identity
                && !panel.format_unsupported.contains(&queued.parameter)
        });
    if !still_current {
        return;
    }
    let Some(request_id) = view.device_panel.vst3_parameters.serial.checked_add(1) else {
        return;
    };
    let query = PluginParameterConversionQuery {
        context: queued.context,
        device: queued.device,
        output_identity: queued.output_identity,
        request_id,
        source: queued.source,
        parameter: queued.parameter,
        operation: PluginParameterConversion::Format(queued.normalized),
    };
    if !view.enqueue(Request::QueryPluginParameterConversion(query.clone())) {
        // Keep queued for the next tick if the service mailbox is momentarily full.
        view.device_panel.vst3_parameters.queued_format = Some(queued);
        return;
    }
    view.device_panel.vst3_parameters.serial = request_id;
    view.device_panel.vst3_parameters.live_format = Some(PendingFormat {
        query,
        source: applied_source,
        steps: queued.steps,
    });
    cx.notify();
}

pub(in crate::editor) fn conversion_target_current(
    view: &EditorView,
    pending: &PendingConversion,
) -> bool {
    let query = &pending.query;
    if current_context(view) != Some(query.context)
        || refresh_source(view) != Some(pending.source)
        || !refreshable_device(view, query.device, pending.source)
        || view.device_panel.gesture.snapshot().is_some()
        || view.worker_requests_pending != 0
        || !view.pending_requests.is_empty()
        || !view.device_panel.active
    {
        return false;
    }
    let Some(panel) = view.device_panel.vst3_parameters.panels.get(&query.device) else {
        return false;
    };
    if view.device_panel.owner != Some(panel.owner)
        || panel.source != Some(query.source)
        || panel.query.context != query.context
        || panel.query.output_identity != query.output_identity
    {
        return false;
    }
    let same_control = panel
        .knobs
        .get(&query.parameter)
        .is_some_and(|knob| knob.control.entity_id() == pending.control.entity_id())
        || panel.follow_knob.as_ref().is_some_and(|(id, knob)| {
            *id == query.parameter
                && knob.control.entity_id() == pending.control.entity_id()
                && panel.pending_touch.is_none()
                && panel.queued_touch.is_none()
        });
    same_control
        && panel
            .rows()
            .and_then(|rows| rows.iter().find(|row| row.id == query.parameter))
            .is_some_and(|row| {
                row.editable
                    && row.metadata_revision != 0
                    && row.metadata_revision == pending.origin.metadata_revision
                    && row.normalized == pending.origin.initial.normalized()
            })
}

pub(in crate::editor) fn refuse_conversion(
    view: &mut EditorView,
    control: &Entity<NumericControl>,
    draft: &NumericTextRequestId,
    reason: &str,
    cx: &mut Context<EditorView>,
) {
    if control
        .update(cx, |control, cx| {
            control.resolve_deferred_text(draft, None, None, cx)
        })
        .unwrap_or(false)
    {
        let state = &mut view.device_panel.vst3_parameters;
        if view.error.is_none() || view.error.as_deref() == state.conversion_error.as_deref() {
            state.conversion_error = Some(reason.to_owned());
            view.error = Some(reason.to_owned().into());
        }
        cx.notify();
    }
}

pub(in crate::editor) fn submit_conversion(
    view: &mut EditorView,
    control: Entity<NumericControl>,
    origin: PluginParameterOrigin,
    binding: hex_lattice_contract::ForeignProcessorBinding,
    output_identity: u64,
    request: NumericTextRequest,
    cx: &mut Context<EditorView>,
) {
    let reject = |view: &mut EditorView, reason, cx: &mut Context<EditorView>| {
        refuse_conversion(view, &control, &request.id, reason, cx);
    };
    if view.device_panel.vst3_parameters.conversion.is_some()
        || view.device_panel.vst3_parameters.live_format.is_some()
    {
        reject(view, "vst3 controller is busy · try again", cx);
        return;
    }
    view.device_panel.vst3_parameters.queued_format = None;
    let Ok(text) = PluginParameterText::new(&request.text) else {
        reject(view, "vst3 parameter text is too long or invalid", cx);
        return;
    };
    let Some(source) = refresh_source(view) else {
        reject(view, "vst3 parameter source unavailable", cx);
        return;
    };
    let Some(request_id) = view.device_panel.vst3_parameters.serial.checked_add(1) else {
        reject(view, "vst3 conversion request limit reached", cx);
        return;
    };
    let query = PluginParameterConversionQuery {
        context: origin.context,
        device: origin.device,
        output_identity,
        request_id,
        source: binding,
        parameter: origin.parameter,
        operation: PluginParameterConversion::Parse(text),
    };
    let pending = PendingConversion {
        query: query.clone(),
        source,
        origin,
        control: control.clone(),
        draft: request.id.clone(),
    };
    if !conversion_target_current(view, &pending) {
        reject(view, "vst3 parameter target changed", cx);
        return;
    }
    if !view.enqueue(Request::QueryPluginParameterConversion(query)) {
        reject(view, "vst3 controller is busy · try again", cx);
        return;
    }
    let state = &mut view.device_panel.vst3_parameters;
    if state
        .conversion_error
        .as_deref()
        .is_some_and(|error| view.error.as_deref() == Some(error))
    {
        view.error = None;
    }
    state.conversion_error = None;
    view.device_panel.vst3_parameters.serial = request_id;
    view.device_panel.vst3_parameters.conversion = Some(pending);
    cx.notify();
}

pub(in crate::editor) fn apply_conversion_result(
    view: &mut EditorView,
    result: PluginParameterConversionResult,
    revision: u64,
    cx: &mut Context<EditorView>,
) {
    if view
        .device_panel
        .vst3_parameters
        .live_format
        .as_ref()
        .is_some_and(|pending| pending.query == result.query)
    {
        let Some(pending) = view.device_panel.vst3_parameters.live_format.take() else {
            return;
        };
        apply_live_format_result(view, pending, result, revision, cx);
        pump_live_format(view, cx);
        return;
    }
    let Some(pending) = view.device_panel.vst3_parameters.conversion.take() else {
        return;
    };
    if pending.query != result.query {
        view.device_panel.vst3_parameters.conversion = Some(pending);
        return;
    }
    if revision != pending.query.context.editor_revision
        || !conversion_target_current(view, &pending)
    {
        refuse_conversion(
            view,
            &pending.control,
            &pending.draft,
            "vst3 parameter target changed",
            cx,
        );
        return;
    }
    match result.value {
        Ok(value) => {
            let steps = view
                .device_panel
                .vst3_parameters
                .panels
                .get(&pending.query.device)
                .and_then(|panel| {
                    panel
                        .rows()?
                        .iter()
                        .find(|row| row.id == pending.query.parameter)
                        .map(|row| row.steps)
                })
                .unwrap_or(0);
            let control_value = control_value_from_normalized(steps, value.normalized);
            let resolved = pending.control.update(cx, |control, cx| {
                control.resolve_deferred_text(
                    &pending.draft,
                    Some(control_value),
                    value.display.as_deref(),
                    cx,
                )
            });
            // A cancelled or superseded draft must not seed the next gesture's preview.
            match resolved {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    if view.error.is_none() {
                        let reason = error.to_string().to_lowercase();
                        view.device_panel.vst3_parameters.conversion_error = Some(reason.clone());
                        view.error = Some(reason.into());
                    }
                    return;
                }
            }
            if let Some(display) = value.display.as_deref()
                && !display.is_empty()
                && let Some(panel) = view
                    .device_panel
                    .vst3_parameters
                    .panels
                    .get_mut(&pending.query.device)
            {
                panel.cache_step_label(pending.query.parameter, steps, value.normalized, display);
                panel.drag_preview = Some(DragPreview {
                    source: pending.query.source,
                    parameter: pending.query.parameter,
                    normalized: value.normalized,
                    display: display.to_owned(),
                });
            }
        }
        Err(reason) => refuse_conversion(view, &pending.control, &pending.draft, &reason, cx),
    }
}
