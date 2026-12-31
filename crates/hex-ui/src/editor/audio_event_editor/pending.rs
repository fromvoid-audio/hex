//! Frozen clip-local event geometry crosses release through the ordinary FIFO
//! receipt. Inspector changes may hide it, but never relinquish admitted custody.
use super::*;
use crate::editor::pending_edit::{Disposition, Receipt};
use hex_project::{AudioEvents, Command};
use hex_session::service::{Event, Request};

pub(super) struct Pending {
    pub(super) owner: (ClipId, u64),
    pub(super) operation: AudioEventEdit,
    pub(super) preview: AudioEvents,
    pub(super) placement: Option<std::sync::Arc<placement::Preview>>,
    receipt: Receipt,
    gain_audition: bool,
    intent: Option<(u64, u64)>,
    before: Selection,
    pub(super) clipboard: Option<Clipboard>,
    pub(super) waveform: Option<waveform_preview::Preview>,
    /// Paint identity transfers with this exact receipt, never with input capture.
    pub(super) fade_handle: Option<(u64, super::super::fade_handles::Handle)>,
}
pub(in crate::editor) enum PlacementSelection {
    Range((u64, u64)),
    Event { id: u64, start: u64 },
    Events { ids: Vec<u64>, start: u64 },
}

impl Pending {
    fn replacement_selection(&self) -> Option<PlacementSelection> {
        let mut starts = std::collections::BTreeSet::new();
        match &self.operation {
            AudioEventEdit::PlaceSelection {
                events,
                delta,
                duplicate: true,
            } => {
                let ids = events
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>();
                for source in self.preview.events.iter().filter(|e| ids.contains(&e.id)) {
                    starts.insert(source.start.checked_add_signed(*delta)?);
                }
            }
            AudioEventEdit::ReplaceWindows { windows, events } => {
                if let Some(range) = self.before.range
                    && windows.as_slice() == [range]
                {
                    return Some(PlacementSelection::Range(range));
                }
                starts.extend(events.iter().map(|e| e.start));
            }
            _ => return None,
        }
        let start = *starts.first()?;
        let ids = self
            .preview
            .events
            .iter()
            .filter(|e| starts.contains(&e.start))
            .map(|e| e.id)
            .collect();
        Some(PlacementSelection::Events { ids, start })
    }
}
struct Selection {
    objects: selection::Selection,
    cursor: u64,
    selected: Option<u64>,
    range: Option<(u64, u64)>,
}
impl EditorView {
    pub(in crate::editor) fn event_commit(&mut self, operation: AudioEventEdit) {
        if self.edit_pending()
            || self.audio_detail.event.pending.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.editable_audio_clip(clip) else {
            return;
        };
        let placement = match self.placement_preview_result(&operation) {
            Ok(placement) => placement,
            Err(error) => {
                if let AudioEventEdit::GroupRange { start, end } = operation
                    && super::super::group_selection::grouping_requires_render(error.0)
                    && let Some(range) = self.placed_event_range(clip, start, end)
                {
                    self.consolidate_audio(vec![clip], Some(range));
                    return;
                }
                self.error = Some(error.0.into());
                return;
            }
        };
        if matches!(operation, AudioEventEdit::GroupRange { .. })
            && let Some(preview) = &placement
            && preview.clip() == source
        {
            if let Some(target_start) = preview.grouped_start()
                && let Some(item) = preview
                    .clip()
                    .audio_events()
                    .events
                    .iter()
                    .find(|item| item.start == target_start)
            {
                self.install_audio_placement_selection(PlacementSelection::Event {
                    id: item.id,
                    start: item.start,
                });
            }
            return;
        }
        let preview = if let Some(placement) = &placement {
            placement.clip().audio_events()
        } else {
            match source.preview_audio_event_edit(operation.clone(), state.project.tempo_map()) {
                Ok(events) => events,
                Err(error) => {
                    self.error = Some(error.0.into());
                    return;
                }
            }
        };
        if placement.is_some() && self.audio_detail.event.viewport.is_none() {
            self.store_event_camera(self.event_frame_window(&root));
        }
        self.advance_audio_event_selection_intent();
        let before = Selection {
            objects: self.audio_detail.event.objects.clone(),
            cursor: self.audio_detail.event.cursor,
            selected: self.audio_detail.event.selected,
            range: self.audio_detail.event.range,
        };
        let destination = match &operation {
            AudioEventEdit::Paste { at, length, .. }
            | AudioEventEdit::Insert { at, length, .. } => {
                at.checked_add(*length).map(|end| (*at, end))
            }
            AudioEventEdit::MoveRange {
                start,
                end,
                destination,
                ..
            } => end
                .checked_sub(*start)
                .and_then(|length| destination.checked_add(length))
                .map(|end| (*destination, end)),
            _ => None,
        };
        if let Some((start, end)) = destination {
            self.audio_detail.event.range = Some((start, end));
            self.audio_detail.event.cursor = start;
            self.audio_detail.event.select_only(None);
        } else if let AudioEventEdit::ReplaceWindows { windows, events } = &operation
            && events.is_empty()
            && let Some(&(start, _)) = windows.first()
        {
            self.audio_detail.event.range = None;
            self.audio_detail.event.select_only(None);
            self.audio_detail.event.cursor = start;
        } else if let AudioEventEdit::Delete { start, .. } = &operation {
            self.audio_detail.event.range = None;
            self.audio_detail.event.select_only(None);
            self.audio_detail.event.cursor = *start;
        }
        let fade_handle = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .and_then(|gesture| {
                let Kind::Fade(capture) = gesture.kind else {
                    return None;
                };
                let identity = capture.identity();
                matches!(&operation, AudioEventEdit::SetFade { event, .. } if *event == identity.0)
                    .then_some(identity)
            });
        let gain_audition = matches!(
            operation,
            AudioEventEdit::SetGain { .. }
                | AudioEventEdit::SetGains { .. }
                | AudioEventEdit::SetRetainedGain { .. }
        ) || self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|gesture| matches!(gesture.kind, Kind::Fade(_)));
        self.audio_detail.event.gesture = None;
        self.audio_detail.event.pending = Some(Pending {
            gain_audition,
            owner: (clip, self.project_generation),
            operation: operation.clone(),
            preview,
            placement,
            receipt: Receipt::new(self.project_generation),
            intent: self.audio_event_selection_intent(),
            before,
            clipboard: None,
            waveform: None,
            fade_handle,
        });
        if !self.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::EditAudioEvents { clip, operation },
        ))) {
            self.retire_pending_audio_events();
        }
    }
    pub(in crate::editor) fn pending_audio_events_matches(&self, request: &Request) -> bool {
        let Some(p) = self
            .audio_detail
            .event
            .pending
            .as_ref()
            .filter(|p| p.receipt.is_queued())
        else {
            return false;
        };
        matches!(request, Request::Edit(cmd)
            if matches!(cmd.as_clip(), Some(hex_project::ClipCommand::EditAudioEvents { clip, operation })
                if *clip == p.owner.0 && *operation == p.operation))
    }
    pub(in crate::editor) fn audio_events_submitted(&mut self) {
        if let Some(p) = &mut self.audio_detail.event.pending {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(in crate::editor) fn retire_pending_audio_events(&mut self) -> bool {
        let Some(p) = self.audio_detail.event.pending.take() else {
            return false;
        };
        if p.gain_audition {
            self.service.retire_arrangement_gain_audition();
        }
        if self.audio_detail.event.owner == Some(p.owner)
            && p.intent.is_some()
            && p.intent == self.audio_event_selection_intent()
        {
            self.audio_detail.event.cursor = p.before.cursor;
            self.audio_detail.event.selected = p.before.selected;
            self.audio_detail.event.objects = p.before.objects;
            self.audio_detail.event.range = p.before.range;
        }
        true
    }
    pub(in crate::editor) fn audio_events_request_complete(
        &mut self,
        event: &Event,
    ) -> Option<PlacementSelection> {
        let p = self.audio_detail.event.pending.as_mut()?;
        match p.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
        ) {
            Disposition::Waiting => {}
            Disposition::Terminal if event.error.is_some() => {
                self.retire_pending_audio_events();
            }
            Disposition::Terminal => {
                let p = self.audio_detail.event.pending.take()?;
                if p.gain_audition {
                    self.service.retire_arrangement_gain_audition();
                }
                let replacement = p.replacement_selection();
                if let Some(clipboard) = p.clipboard {
                    self.audio_detail.event.clipboard = Some(clipboard);
                }
                if self.audio_detail.event.owner == Some(p.owner)
                    && self.detail_clip_id() == Some(p.owner.0)
                    && p.intent.is_some()
                    && p.intent == self.audio_event_selection_intent()
                {
                    if replacement.is_some() {
                        return replacement;
                    }
                    if let AudioEventEdit::Duplicate { event, start } = p.operation {
                        // A negative destination becomes the new retained origin.
                        let start = start.max(0) as u64;
                        return p
                            .preview
                            .events
                            .iter()
                            .find(|item| item.start == start && item.id != event)
                            .map(|item| PlacementSelection::Event { id: item.id, start });
                    }
                    if let AudioEventEdit::DuplicateRange {
                        start,
                        end,
                        destination,
                    } = p.operation
                    {
                        return p
                            .placement
                            .as_ref()
                            .and_then(|placement| placement.range(&p.operation))
                            .or_else(|| {
                                let dest = destination.max(0) as u64;
                                dest.checked_add(end.checked_sub(start)?)
                                    .map(|dest_end| (dest, dest_end))
                            })
                            .map(PlacementSelection::Range);
                    }
                    if let AudioEventEdit::GroupRange { start, .. }
                    | AudioEventEdit::Transform(AudioEventTransform::LoopRange {
                        start, ..
                    }) = p.operation
                    {
                        let target_start = p
                            .placement
                            .as_ref()
                            .and_then(|placement| placement.grouped_start())
                            .unwrap_or(start);
                        return p
                            .preview
                            .events
                            .iter()
                            .find(|item| item.start == target_start)
                            .map(|item| PlacementSelection::Event {
                                id: item.id,
                                start: item.start,
                            });
                    }
                    return p
                        .placement?
                        .range(&p.operation)
                        .map(PlacementSelection::Range);
                }
            }
            Disposition::Invalidated => {
                if p.gain_audition {
                    self.service.retire_arrangement_gain_audition();
                }
                self.audio_detail.event.pending = None;
            }
        }
        None
    }

    pub(in crate::editor) fn install_audio_placement_selection(
        &mut self,
        selection: PlacementSelection,
    ) {
        self.sync_audio_navigation();
        let editor = &mut self.audio_detail.event;
        match selection {
            PlacementSelection::Range(range) => {
                editor.range = Some(range);
                editor.cursor = range.0;
                editor.select_only(None);
            }
            PlacementSelection::Events { ids, start } => {
                editor.cursor = start;
                editor.select_events(ids);
            }
            PlacementSelection::Event { id, start } => {
                editor.range = None;
                editor.cursor = start;
                editor.select_only(Some(id));
            }
        }
        editor.retained_selection = None;
    }
}
