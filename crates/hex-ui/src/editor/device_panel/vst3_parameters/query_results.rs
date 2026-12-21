//! VST3 parameter page and live-format result application.
use super::*;

pub(super) fn apply_live_format_result(
    view: &mut EditorView,
    pending: PendingFormat,
    result: PluginParameterConversionResult,
    revision: u64,
    cx: &mut Context<EditorView>,
) {
    let query = &pending.query;
    if revision != query.context.editor_revision
        || current_context(view) != Some(query.context)
        || refresh_source(view) != Some(pending.source)
    {
        return;
    }
    match result.value {
        Ok(converted) => {
            let Some(display) = converted.display.filter(|text| !text.is_empty()) else {
                return;
            };
            install_live_format_display(
                view,
                query,
                pending.steps,
                converted.normalized,
                display,
                cx,
            );
        }
        Err(reason) if reason == "vst3 parameter formatting unsupported" => {
            if let Some(panel) = view
                .device_panel
                .vst3_parameters
                .panels
                .get_mut(&query.device)
                .filter(|panel| panel.source == Some(query.source))
            {
                if panel.format_unsupported.len() >= MAX_UNSUPPORTED_FORMAT_ENTRIES {
                    panel.format_unsupported.clear();
                }
                panel.format_unsupported.insert(query.parameter);
            }
        }
        Err(_) => {}
    }
}

pub(super) fn install_live_format_display(
    view: &mut EditorView,
    query: &PluginParameterConversionQuery,
    steps: u32,
    normalized: f64,
    display: String,
    cx: &mut Context<EditorView>,
) {
    // A repeat Perform may queue the value already being formatted. Consume
    // it only on a successful reply for the same source and exact value.
    let parameters = &mut view.device_panel.vst3_parameters;
    let (row_control, follow_control) = {
        let Some(panel) = parameters.panels.get_mut(&query.device).filter(|panel| {
            panel.source == Some(query.source)
                && panel.query.context == query.context
                && panel.query.output_identity == query.output_identity
        }) else {
            return;
        };
        if parameters.queued_format.as_ref().is_some_and(|queued| {
            queued.context == query.context
                && queued.output_identity == query.output_identity
                && queued.device == query.device
                && queued.source == query.source
                && queued.parameter == query.parameter
                && queued.steps == steps
                && queued.normalized == normalized
                && query.operation == PluginParameterConversion::Format(normalized)
        }) {
            parameters.queued_format = None;
        }
        panel.cache_step_label(query.parameter, steps, normalized, &display);
        let preview_normalized = panel
            .active_drag_preview(query.parameter)
            .map_or(normalized, |preview| preview.normalized);
        if panel.active_drag_preview(query.parameter).is_some() {
            panel.drag_preview = Some(DragPreview {
                source: query.source,
                parameter: query.parameter,
                normalized: preview_normalized,
                display: display.clone(),
            });
        }
        if let Some(live) = panel
            .live_values
            .get_mut(&query.parameter)
            .filter(|live| live.touch.binding == query.source)
        {
            live.formatted = display.clone();
        }
        let row_control = panel
            .knobs
            .get(&query.parameter)
            .map(|knob| knob.control.clone());
        let follow_control = panel
            .follow_knob
            .as_ref()
            .filter(|(id, _)| *id == query.parameter)
            .map(|(_, knob)| knob.control.clone());
        (row_control, follow_control)
    };
    if let Some(control) = row_control {
        control.set_external_display_for_current(&display, cx);
    }
    if let Some(control) = follow_control {
        control.set_external_display_for_current(&display, cx);
    }
    cx.notify();
}

pub(in crate::editor) fn apply_result(
    view: &mut EditorView,
    result: PluginParameterResult,
    revision: u64,
    current_source: Option<AppliedAudioSource>,
    cx: &mut Context<EditorView>,
) -> bool {
    let Some((pending, source)) = view.device_panel.vst3_parameters.in_flight else {
        return false;
    };
    if pending != result.query {
        return false;
    }
    if interactions_active(view, cx) {
        view.device_panel.vst3_parameters.deferred_result = Some((result, revision));
        return false;
    }
    view.device_panel.vst3_parameters.in_flight = None;
    let device = pending.device;
    if current_source != Some(source)
        || view.device_panel.degraded_plugins.contains(device.value())
        || result.query.context.editor_revision != revision
        || Some(result.query.context) != current_context(view)
    {
        return false;
    }
    let Some(panel) = view
        .device_panel
        .vst3_parameters
        .panels
        .get_mut(&device)
        .filter(|panel| panel.query.device == result.query.device)
    else {
        return false;
    };
    let touch_query = panel.pending_touch_request == Some(result.query.request_id);
    panel.next_query_at = Instant::now() + PAGE_REFRESH_INTERVAL;
    let rows = match result.rows {
        Ok(rows) => rows,
        Err(error) => {
            panel.unchanged_page_polls = 0;
            record_refresh_failure(panel, error);
            return true;
        }
    };
    let Some(source) = result.source else {
        panel.unchanged_page_polls = 0;
        record_error(panel, "vst3 parameter source changed".into());
        panel.mark_values_stale();
        return true;
    };
    panel.reconcile_live_values(source, &rows);
    if panel.descriptor_signature != result.descriptor_signature {
        panel.live_values.clear();
        panel.clear_format_caches();
    }
    let Some(descriptor_signature) = result.descriptor_signature else {
        panel.result = None;
        panel.source = None;
        panel.descriptor_signature = None;
        panel.total = None;
        panel.knobs.clear();
        panel.clear_format_caches();
        panel.unchanged_page_polls = 0;
        record_error(
            panel,
            "vst3 parameter descriptor signature unavailable".into(),
        );
        return true;
    };
    if panel.source.is_some_and(|current| current != source) {
        let pending_touch = panel
            .pending_touch
            .or(panel.queued_touch)
            .filter(|touch| touch.binding == source);
        let priority_page = pending_touch.and_then(|touch| {
            panel
                .rows()
                .and_then(|rows| rows.iter().find(|row| row.id == touch.parameter))
                .map(|row| row.page_first)
        });
        panel.cache_error = None;
        panel.clear_format_caches();
        panel.mark_values_stale();
        panel.pending_touch = pending_touch;
        panel.priority_page = priority_page;
        panel.unchanged_page_polls = 0;
        panel.next_query_at = Instant::now();
        return true;
    }
    if result.query.page_first.is_none() {
        if usize::from(result.total) != rows.len() {
            panel.result = None;
            panel.source = None;
            panel.descriptor_signature = None;
            panel.total = None;
            panel.knobs.clear();
            panel.unchanged_page_polls = 0;
            record_error(panel, "vst3 parameter inventory differs".into());
            return true;
        }
        panel.scrollbar.invalidate();
        panel.complete_inventory = current_source;
        panel.source = Some(source);
        panel.descriptor_signature = Some(descriptor_signature);
        panel.total = Some(result.total);
        panel.cache_error = None;
        panel.retry_count = 0;
        panel.unchanged_page_polls = 0;
        panel
            .knobs
            .retain(|id, _| rows.iter().any(|row| row.id == *id));
        panel
            .row_placeholders
            .retain(|id, _| rows.iter().any(|row| row.id == *id));
        if panel
            .follow_knob
            .as_ref()
            .is_some_and(|(id, _)| !rows.iter().any(|row| row.id == *id))
        {
            panel.follow_knob = None;
        }
        if panel.pending_touch.is_none() || touch_query {
            panel.priority_page = None;
        }
        if panel
            .pending_touch
            .is_some_and(|touch| touch.binding != source)
        {
            panel.pending_touch = None;
            panel.last_touched = None;
            panel.touch_unavailable = false;
        }
        if panel
            .queued_touch
            .is_some_and(|touch| touch.binding != source)
        {
            panel.queued_touch = None;
        }
        let preview = panel.last_touched.and_then(|id| {
            rows.iter()
                .find(|row| row.id == id && row.automation_class.is_some())
                .cloned()
                .map(|row| (panel.owner, row))
        });
        panel.record_row_displays(&rows);
        let touched_preview = resolve_pending_touch(panel, source, &rows, None, touch_query);
        panel.result = Some(Arc::new(rows));
        panel.refilter(false);
        panel.cache_needs_save = true;
        if let Some((owner, row)) = touched_preview.or(preview) {
            view.refresh_vst3_automation(owner, device, &row, source, cx);
        }
        return true;
    }
    let Some(cached) = panel.rows() else {
        panel.unchanged_page_polls = 0;
        record_error(panel, "vst3 parameter cache is unavailable".into());
        panel.mark_values_stale();
        return true;
    };
    let Some(first) = result.query.page_first else {
        return false;
    };
    let Some(previous_page) = matching_page(
        cached,
        panel.descriptor_signature,
        panel.total,
        result.total,
        first,
        descriptor_signature,
        &rows,
    ) else {
        panel.reload_inventory();
        return true;
    };
    let had_error = panel.cache_error.is_some();
    let source_changed = panel.source != Some(source);
    let sig_changed = panel.descriptor_signature != Some(descriptor_signature);
    let had_pending_touch = panel.pending_touch.is_some();
    let page_changed = previous_page != rows.as_slice();
    let filter_changed = !panel.filter.is_empty()
        && previous_page
            .iter()
            .zip(&rows)
            .any(|(old, new)| old.name != new.name);
    let mut control_updates = Vec::new();
    for (previous, row) in previous_page.iter().zip(&rows) {
        if previous != row
            && let Some(origin) = parameter_origin(result.query, row)
        {
            let value = panel.display_value(row);
            let display = panel.display_for_value(row, value).map(str::to_owned);
            if let Some(knob) = panel.knobs.get(&row.id) {
                knob.origin.set(origin);
                control_updates.push((knob.control.clone(), row.steps, value, display.clone()));
            }
            if let Some((id, knob)) = panel.follow_knob.as_ref()
                && *id == row.id
            {
                knob.origin.set(origin);
                control_updates.push((knob.control.clone(), row.steps, value, display));
            }
        }
    }
    panel.record_row_displays(&rows);
    if panel.priority_page == Some(first) && (panel.pending_touch.is_none() || touch_query) {
        panel.priority_page = None;
    }
    if panel
        .pending_touch
        .is_some_and(|touch| touch.binding != source)
    {
        panel.pending_touch = None;
        panel.last_touched = None;
        panel.touch_unavailable = false;
    }
    if panel
        .queued_touch
        .is_some_and(|touch| touch.binding != source)
    {
        panel.queued_touch = None;
    }
    panel.source = Some(source);
    panel.descriptor_signature = Some(descriptor_signature);
    panel.cache_error = None;
    panel.retry_count = 0;
    if page_changed && let Some(cached) = panel.result.as_mut() {
        let first = usize::from(first);
        Arc::make_mut(cached)[first..first + rows.len()].clone_from_slice(&rows);
    }
    if filter_changed {
        panel.refilter(false);
    }
    let preview = panel.last_touched.and_then(|id| {
        panel
            .rows()?
            .iter()
            .find(|row| row.id == id && row.automation_class.is_some())
            .cloned()
            .map(|row| (panel.owner, row))
    });
    let touched_preview = resolve_pending_touch(panel, source, &rows, Some(first), touch_query);
    let touched_changed =
        touched_preview.is_some() || (had_pending_touch && panel.pending_touch.is_none());
    let has_control_updates = !control_updates.is_empty();
    let changed = page_changed
        || filter_changed
        || has_control_updates
        || source_changed
        || sig_changed
        || had_error
        || touched_changed;
    if changed || touch_query {
        panel.unchanged_page_polls = 0;
        panel.next_query_at = Instant::now() + PAGE_REFRESH_INTERVAL;
    } else {
        panel.unchanged_page_polls = panel.unchanged_page_polls.saturating_add(1).min(4);
        panel.next_query_at =
            Instant::now() + idle_page_refresh_interval(panel.unchanged_page_polls);
    }
    for (control, steps, value, display) in control_updates {
        control.set_external_state(steps, value, display.as_deref(), cx);
    }
    if let Some((owner, row)) = touched_preview.or(preview) {
        view.refresh_vst3_automation(owner, device, &row, source, cx);
    }
    changed
}
