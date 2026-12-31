//! The primary event drives the inspector and snapping. Additional event
//! identities belong to the same clip generation, never to the time range.
use super::*;
use hex_widgets::{RectangleSelection, RectangleSelectionPolicy};
use std::collections::BTreeSet;

#[derive(Clone, Default)]
pub(super) struct Selection {
    additional: BTreeSet<u64>,
    anchor: Option<u64>,
}

impl State {
    pub(super) fn contains_event(&self, id: u64) -> bool {
        self.selected == Some(id) || self.objects.additional.contains(&id)
    }

    pub(in crate::editor) fn selected_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.selected
            .into_iter()
            .chain(self.objects.additional.iter().copied())
    }

    pub(super) fn multiple(&self) -> bool {
        !self.objects.additional.is_empty()
    }

    pub(super) fn select_only(&mut self, id: Option<u64>) {
        self.objects.additional.clear();
        self.objects.anchor = id;
        self.selected = id;
        self.retained_selection = None;
    }

    pub(super) fn select_events(&mut self, ids: impl IntoIterator<Item = u64>) {
        let mut ids = ids.into_iter();
        self.select_only(ids.next());
        self.objects.additional.extend(ids);
        self.range = None;
    }

    pub(super) fn focus_event(&mut self, id: u64) {
        if self.objects.additional.remove(&id) {
            self.objects.additional.extend(self.selected);
            self.selected = Some(id);
            self.retained_selection = None;
        } else if self.selected != Some(id) {
            self.select_only(Some(id));
        }
        self.range = None;
    }

    pub(super) fn select_header(&mut self, id: u64, events: &[AudioEvent], mods: gpui::Modifiers) {
        self.range = None;
        self.retained_selection = None;
        let intent = RectangleSelectionPolicy::Range.intent(mods);
        if let RectangleSelection::Range { additive } = intent
            && let Some(anchor) = self.objects.anchor.or(self.selected)
            && let Some(a) = events.iter().position(|event| event.id == anchor)
            && let Some(b) = events.iter().position(|event| event.id == id)
        {
            if additive {
                self.objects.additional.extend(self.selected);
            } else {
                self.objects.additional.clear();
            }
            self.objects
                .additional
                .extend(events[a.min(b)..=a.max(b)].iter().map(|event| event.id));
            self.objects.additional.remove(&id);
            self.objects.anchor = Some(anchor);
            self.selected = Some(id);
        } else if matches!(
            intent,
            RectangleSelection::Toggle | RectangleSelection::Range { additive: true }
        ) {
            self.objects.anchor = Some(id);
            if self.selected == Some(id) {
                self.selected = self.objects.additional.pop_last();
            } else if !self.objects.additional.remove(&id) {
                self.objects.additional.extend(self.selected);
                self.selected = Some(id);
            }
        } else {
            self.select_only(Some(id));
        }
    }

    pub(super) fn reconcile_objects(&mut self, events: &[AudioEvent], (lo, hi): (u64, u64)) {
        if self.selected.is_none() && self.objects.anchor.is_none() {
            return;
        }
        if !self.multiple() && self.objects.anchor == self.selected {
            if !events
                .iter()
                .any(|e| Some(e.id) == self.selected && e.start >= lo && e.end <= hi)
            {
                self.select_only(None);
            }
            return;
        }
        let visible = |e: &&AudioEvent| e.start >= lo && e.end <= hi;
        let ids = events
            .iter()
            .filter(visible)
            .map(|e| e.id)
            .collect::<BTreeSet<_>>();
        self.objects.additional.retain(|id| ids.contains(id));
        if self.selected.is_some_and(|id| !ids.contains(&id)) {
            self.selected = self.objects.additional.pop_last();
            self.retained_selection = None;
        }
        if self.objects.anchor.is_some_and(|id| !ids.contains(&id)) {
            self.objects.anchor = self.selected;
        }
    }

    pub(super) fn group_placement(
        &self,
        event: AudioEvent,
        start: i128,
        duplicate: bool,
    ) -> Option<AudioEventEdit> {
        if !self.multiple() || !self.contains_event(event.id) {
            return None;
        }
        Some(AudioEventEdit::PlaceSelection {
            events: self.selected_ids().collect(),
            delta: i64::try_from(start - i128::from(event.start)).ok()?,
            duplicate,
        })
    }
}

impl EditorView {
    pub(super) fn toggle_event_selection(&mut self) {
        if self.recording.computer_keyboard.enabled
            || !self.event_context_current()
            || self.audio_detail.event.source_view
            || self.audio_detail.event.gesture.is_some()
            || self.edit_pending()
        {
            return;
        }
        let Some((id, root, _)) = self.event_context() else {
            return;
        };
        let Some(clip) = self
            .state
            .as_ref()
            .and_then(|state| state.project.editable_audio_clip(id))
        else {
            return;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return;
        };
        let (lo, hi) = content_bounds(&root);
        let state = &mut self.audio_detail.event;
        let visible = events
            .events
            .iter()
            .filter(|e| e.start >= lo && e.end <= hi);
        if let Some((a, b)) = state.range.filter(|(a, b)| a < b) {
            let mut ids = visible.filter(|e| e.start < b && e.end > a).map(|e| e.id);
            let Some(first) = ids.next() else { return };
            state.select_only(Some(first));
            state.objects.additional.extend(ids);
            state.range = None;
        } else {
            let Some((a, b)) = visible
                .filter(|e| state.contains_event(e.id))
                .map(|e| (e.start, e.end))
                .reduce(|(a, _), (_, b)| (a, b))
            else {
                return;
            };
            state.select_only(None);
            state.cursor = a;
            state.range = Some((a, b));
        }
        self.advance_audio_event_selection_intent();
    }
}
