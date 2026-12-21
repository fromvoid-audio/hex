//! VST3 parameter panel value observation, format caches, display text, and filtering.
use super::*;

impl Panel {
    /// Discard page coordinates and edit authority together. Keep the touched
    /// parameter ID so the fresh inventory can resolve it on the new page.
    pub(super) fn reload_inventory(&mut self) {
        self.cache_error = None;
        self.result = None;
        self.complete_inventory = None;
        self.source = None;
        self.descriptor_signature = None;
        self.total = None;
        self.knobs.clear();
        self.follow_knob = None;
        self.priority_page = None;
        self.pending_touch_request = None;
        self.unchanged_page_polls = 0;
        self.next_query_at = Instant::now();
        self.clear_format_caches();
        self.live_values.clear();
        self.matched = Arc::default();
        self.visible_pages.clear();
        self.next_page = 0;
        self.row_placeholders.clear();
    }

    pub(super) fn rows(&self) -> Option<&[PluginParameterRow]> {
        self.result.as_ref().map(|rows| rows.as_slice())
    }

    pub(super) fn observe_value(
        &mut self,
        touch: TouchObservation,
        sequence: u64,
        value: Option<PluginParameterValue>,
    ) -> Option<(u32, f64)> {
        // Bound this map by the admitted row inventory. Unknown targets still
        // follow the ordinary controller lookup before displaying a value.
        if let Some(value) = value
            && self.source == Some(touch.binding)
            && self.query.context == touch.source.context
            && self.query.output_identity == touch.source.output_identity
            && let Some((steps, initial_display)) = self.result.as_ref().and_then(|rows| {
                rows.iter()
                    .find(|row| row.id == touch.parameter && row.metadata_revision != 0)
                    .filter(|row| sequence > row.editor_sequence)
                    .map(|row| (row.steps, row.value.clone()))
            })
        {
            let normalized = value.normalized();
            let cached = self
                .cached_step_label(touch.parameter, steps, normalized)
                .map(str::to_owned);
            let updated = match self.live_values.entry(touch.parameter) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let live = entry.get_mut();
                    if sequence > live.sequence {
                        live.touch = touch;
                        live.sequence = sequence;
                        live.value = value;
                        if let Some(label) = cached.as_ref() {
                            live.formatted = label.clone();
                        }
                        true
                    } else {
                        false
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(LiveTouchValue {
                        touch,
                        value,
                        sequence,
                        formatted: cached.clone().unwrap_or(initial_display),
                    });
                    true
                }
            };
            if updated && cached.is_none() && !self.format_unsupported.contains(&touch.parameter) {
                return Some((steps, normalized));
            }
        }
        None
    }

    pub(super) fn live_value(&self, row: &PluginParameterRow) -> Option<&LiveTouchValue> {
        self.live_values.get(&row.id).filter(|live| {
            self.source == Some(live.touch.binding)
                && self.query.context == live.touch.source.context
                && self.query.output_identity == live.touch.source.output_identity
                && row.metadata_revision != 0
        })
    }

    pub(super) fn display_value(&self, row: &PluginParameterRow) -> f64 {
        self.live_value(row)
            .map_or(row.normalized, |live| live.value.normalized())
    }

    pub(super) fn clear_format_caches(&mut self) {
        self.formatted_steps.clear();
        self.format_unsupported.clear();
        self.drag_preview = None;
    }

    pub(super) fn cache_step_label(
        &mut self,
        parameter: u32,
        steps: u32,
        normalized: f64,
        display: &str,
    ) {
        if steps == 0 || steps > MAX_CACHED_STEPS || display.is_empty() {
            return;
        }
        let key = (parameter, step_index_from_normalized(steps, normalized));
        if self.formatted_steps.len() >= MAX_FORMATTED_STEP_ENTRIES
            && !self.formatted_steps.contains_key(&key)
        {
            self.formatted_steps.clear();
        }
        self.formatted_steps.insert(key, display.to_owned());
    }

    pub(super) fn record_row_displays(&mut self, rows: &[PluginParameterRow]) {
        for row in rows {
            if row.metadata_revision != 0 {
                self.cache_step_label(row.id, row.steps, row.normalized, &row.value);
            }
        }
    }

    pub(super) fn cached_step_label(
        &self,
        parameter: u32,
        steps: u32,
        normalized: f64,
    ) -> Option<&str> {
        if steps == 0 || steps > MAX_CACHED_STEPS {
            return None;
        }
        let key = (parameter, step_index_from_normalized(steps, normalized));
        self.formatted_steps.get(&key).map(String::as_str)
    }

    pub(super) fn active_drag_preview(&self, parameter: u32) -> Option<&DragPreview> {
        self.drag_preview
            .as_ref()
            .filter(|preview| preview.parameter == parameter && self.source == Some(preview.source))
    }

    pub(super) fn current_drag_or_row_display(&self, parameter: u32) -> Option<&str> {
        if let Some(preview) = self
            .active_drag_preview(parameter)
            .filter(|preview| !preview.display.is_empty())
        {
            return Some(preview.display.as_str());
        }
        self.rows()?
            .iter()
            .find(|row| row.id == parameter)
            .map(|row| self.display_text(row))
            .filter(|text| !text.is_empty())
    }

    pub(super) fn display_for_value<'a>(
        &'a self,
        row: &'a PluginParameterRow,
        normalized: f64,
    ) -> Option<&'a str> {
        if let Some(preview) = self
            .active_drag_preview(row.id)
            .filter(|preview| !preview.display.is_empty())
        {
            return Some(preview.display.as_str());
        }
        if let Some(cached) = self.cached_step_label(row.id, row.steps, normalized) {
            return Some(cached);
        }
        if let Some(live) = self
            .live_value(row)
            .filter(|live| live.value.normalized() == normalized && !live.formatted.is_empty())
        {
            return Some(live.formatted.as_str());
        }
        if normalized == row.normalized {
            let text = self.display_text(row);
            if !text.is_empty() {
                return Some(text);
            }
        }
        if is_toggle_parameter(row.steps) {
            return Some(toggle_label(toggle_checked(normalized), None));
        }
        None
    }

    pub(super) fn painted_value(
        &self,
        view: &EditorView,
        device: DeviceId,
        row: &PluginParameterRow,
    ) -> f64 {
        if let Some(value) = self.source.and_then(|source| {
            view.recording
                .native_automation
                .plugin_latch_value(device, row.id, source)
        }) {
            return value;
        }
        if let Some(preview) = self.active_drag_preview(row.id) {
            return preview.normalized;
        }
        if let Some(live) = self.live_value(row) {
            return live.value.normalized();
        }
        if self.source.is_some()
            && row.metadata_revision != 0
            && let Some(class) = row.automation_class
            && let Some(value) = view
                .device_panel
                .playback_values
                .vst3(device, row.id, class, row.steps)
        {
            return value;
        }
        row.normalized
    }

    pub(super) fn display_text<'a>(&'a self, row: &'a PluginParameterRow) -> &'a str {
        // Only the SDK page or read-only Format conversion formats values.
        if let Some(preview) = self
            .active_drag_preview(row.id)
            .filter(|preview| !preview.display.is_empty())
        {
            return preview.display.as_str();
        }
        self.live_value(row)
            .map_or(row.value.as_str(), |live| live.formatted.as_str())
    }

    pub(super) fn reconcile_live_values(
        &mut self,
        source: hex_lattice_contract::ForeignProcessorBinding,
        rows: &[PluginParameterRow],
    ) {
        self.live_values.retain(|&id, live| {
            live.touch.binding == source
                && !rows
                    .iter()
                    .any(|row| row.id == id && row.editor_sequence >= live.sequence)
        });
    }

    pub(super) fn refilter(&mut self, reset_scroll: bool) {
        let Some(matched) = self.rows().map(|rows| matching_rows(rows, &self.filter)) else {
            return;
        };
        let changed = *self.matched != matched;
        if reset_scroll || changed {
            self.scrollbar.invalidate();
        }
        if changed {
            self.matched = Arc::new(matched);
        }
        if reset_scroll {
            self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        }
    }

    pub(super) fn mark_values_stale(&mut self) {
        self.mark_values_stale_with_commit(None);
    }

    pub(super) fn mark_values_stale_with_commit(&mut self, committed: Option<(u32, f64)>) {
        let total = self.rows().and_then(|rows| u16::try_from(rows.len()).ok());
        let committed_display = committed.and_then(|(id, value)| {
            self.active_drag_preview(id)
                .filter(|preview| !preview.display.is_empty())
                .map(|preview| preview.display.clone())
                .or_else(|| {
                    let row = self.rows()?.iter().find(|row| row.id == id)?;
                    self.cached_step_label(row.id, row.steps, value)
                        .map(str::to_owned)
                        .or_else(|| {
                            is_toggle_parameter(row.steps)
                                .then(|| toggle_label(toggle_checked(value), None).to_owned())
                        })
                })
        });
        if let Some(rows) = &self.result {
            self.result = Some(Arc::new(
                rows.iter()
                    .map(|row| {
                        let mut pending = display_only(row);
                        // Keep the last observed presentation while the source renews.
                        // Capabilities stay revoked; this value never authorizes input
                        // and the disk cache still stores descriptors only.
                        pending.normalized = self.display_value(row);
                        pending.value = self.display_text(row).to_owned();
                        if let Some((id, value)) = committed
                            && row.id == id
                        {
                            pending.normalized = value;
                            if let Some(display) = committed_display.as_ref() {
                                pending.value = display.clone();
                            }
                        }
                        pending
                    })
                    .collect(),
            ));
        }
        self.source = None;
        self.total = total;
        // Retain presentation identity. Source and metadata revocation above
        // prevent these controls from admitting input until a fresh page arrives.
        self.priority_page = None;
        self.queued_touch = None;
        self.live_values.clear();
        self.drag_preview = None;
        self.pending_touch = None;
        self.pending_touch_request = None;
        // The selected parameter is view intent, not edit authority. Keep its
        // id across a canonical refresh; display-only rows cannot enable edits.
        self.touch_unavailable = false;
        self.unchanged_page_polls = 0;
        self.next_query_at = Instant::now();
    }
}
