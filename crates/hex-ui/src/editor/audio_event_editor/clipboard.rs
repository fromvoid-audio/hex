//! Audio-event clipboard (copy/cut/paste/insert) and duplication actions,
//! plus pure paste domain and viewport-bounds checks.

use super::*;

impl EditorView {
    pub(super) fn event_copy(&mut self, cut: bool) {
        if self.edit_pending()
            || self.audio_detail.event.pending.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        let Some((start, end)) = self.event_range() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.clip(clip) else {
            return;
        };
        let clipboard = Clipboard {
            owner: (clip, self.project_generation),
            waveform: waveform_preview::Source::capture(clip, &root, state, start, end),
            root,
            length: end - start,
            events: match source.editable_audio_events_view() {
                Ok(events) => events.copy_range(start, end),
                Err(error) => {
                    self.error = Some(error.0.into());
                    return;
                }
            },
        };
        if cut {
            self.event_commit(AudioEventEdit::Delete { start, end });
            if let Some(pending) = self.audio_detail.event.pending.as_mut() {
                pending.clipboard = Some(clipboard);
            }
        } else {
            self.audio_detail.event.clipboard = Some(clipboard);
            self.audio_detail.event.cursor = start;
        }
    }

    pub(super) fn event_paste(&mut self, insert: bool) {
        if self.edit_pending()
            || self.audio_detail.event.pending.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        let Some(clipboard) = self.audio_detail.event.clipboard.as_ref() else {
            return;
        };
        let last_event_end = root
            .domain
            .events
            .as_ref()
            .map_or(root.domain.clock.length(), |events| {
                events.events.last().map_or(0, |event| event.end)
            });
        let current_sources = root.domain.events.as_deref();
        let copied_sources = clipboard.root.domain.events.as_deref();
        let source_changed = |id| {
            current_sources.and_then(|events| events.warp_source(id))
                != copied_sources.and_then(|events| events.warp_source(id))
                || current_sources.and_then(|events| events.retained_source(id))
                    != copied_sources.and_then(|events| events.retained_source(id))
        };
        if clipboard.owner != (clip, self.project_generation)
            || !paste_domains_match(&root.domain, &clipboard.root.domain)
            || (!std::sync::Arc::ptr_eq(&root.domain, &clipboard.root.domain)
                && clipboard
                    .events
                    .iter()
                    .map(|event| event.source)
                    .filter(|id| *id != 0)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .any(source_changed))
        {
            self.error = Some(
                "audio event clipboard belongs to a different or changed clip; copy the events again".into(),
            );
            return;
        }
        if !event_paste_fits_view(&root, self.audio_detail.event.cursor, clipboard.length) {
            self.error = Some("audio event paste exceeds the visible clip".into());
            return;
        }
        if insert
            && last_event_end
                .checked_add(clipboard.length)
                .is_none_or(|end| end > editor_bounds(&root).1)
        {
            self.error = Some("audio event insert needs free time inside the visible clip".into());
            return;
        }
        let operation = if insert {
            AudioEventEdit::Insert {
                at: self.audio_detail.event.cursor,
                length: clipboard.length,
                events: clipboard.events.clone(),
            }
        } else {
            AudioEventEdit::Paste {
                at: self.audio_detail.event.cursor,
                length: clipboard.length,
                events: clipboard.events.clone(),
            }
        };
        let waveform = self.state.as_ref().and_then(|state| {
            clipboard.waveform.as_ref().and_then(|source| {
                source.preview(
                    &root,
                    state.project.tempo_map(),
                    self.audio_detail.event.cursor,
                    clipboard.length,
                )
            })
        });
        self.event_commit(operation);
        if let Some(pending) = &mut self.audio_detail.event.pending {
            pending.waveform = waveform;
        }
    }

    pub(super) fn duplicate_selected_event(&mut self) {
        if let Some(selected) = self.audio_detail.event.selected {
            let Some((clip, _, _)) = self.event_context() else {
                return;
            };
            let Some(source) = self
                .state
                .as_ref()
                .and_then(|state| state.project.clip(clip))
            else {
                return;
            };
            let Some(event) = source.editable_audio_events_view().ok().and_then(|events| {
                events
                    .events
                    .iter()
                    .find(|event| event.id == selected)
                    .copied()
            }) else {
                return;
            };
            let Ok(start) = i64::try_from(event.end) else {
                self.error = Some("audio event duplicate exceeds its timeline".into());
                return;
            };
            self.event_commit(AudioEventEdit::Duplicate {
                event: event.id,
                start,
            });
            return;
        }
        let Some((start, end)) = self.audio_detail.event.range.filter(|(a, b)| a < b) else {
            return;
        };
        let Ok(destination) = i64::try_from(end) else {
            self.error = Some("audio event duplicate exceeds its timeline".into());
            return;
        };
        self.event_commit(AudioEventEdit::DuplicateRange {
            start,
            end,
            destination,
        });
    }

    pub(super) fn event_duplicate(&mut self) {
        let Some((start, end)) = self.event_range() else {
            return;
        };
        let Some((clip, root, _)) = self.event_context() else {
            return;
        };
        if !event_paste_fits_view(&root, end, end - start) {
            self.error = Some("audio event duplicate exceeds the visible clip".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.clip(clip) else {
            return;
        };
        let events = match clip.editable_audio_events_view() {
            Ok(events) => events.copy_range(start, end),
            Err(error) => {
                self.error = Some(error.0.into());
                return;
            }
        };
        if events.is_empty() {
            self.error = Some("selected range contains no audio events".into());
            return;
        }
        self.event_commit(AudioEventEdit::Paste {
            at: end,
            length: end - start,
            events,
        });
    }
}

/// Event edits may change the event list between copy and paste. Compare the
/// remaining processing without stripping retained group sources from the live view.
fn paste_domains_match(
    current: &hex_project::AudioClipDomain,
    copied: &hex_project::AudioClipDomain,
) -> bool {
    if std::ptr::eq(current, copied) {
        return true;
    }
    if current.events.is_none() && copied.events.is_none() {
        return current == copied;
    }
    let without_events = |domain: &hex_project::AudioClipDomain| {
        let mut copy = domain.clone();
        copy.events = None;
        copy
    };
    without_events(current) == without_events(copied)
}

fn event_paste_fits_view(root: &AudioClipEdit, at: u64, length: u64) -> bool {
    length > 0
        && at >= editor_bounds(root).0
        && at
            .checked_add(length)
            .is_some_and(|end| end <= editor_bounds(root).1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{AudioClipEdit, ClipCommand, Command, Created, Editor, Project};

    fn sample_audio_root(frames: u64) -> AudioClipEdit {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "a".into(),
                path: "missing.wav".into(),
                sample_rate: 48_000,
                frames,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        editor.project().clip(clip).unwrap().audio_event_root()
    }

    #[test]
    fn paste_bounds_check_enforces_non_zero_length_view_limits_and_overflow() {
        let mut root = sample_audio_root(96_000);
        root.view_start = 10_000;
        root.view_end = 50_000;
        assert!(event_paste_fits_view(&root, 10_000, 40_000));
        assert!(event_paste_fits_view(&root, 20_000, 1));
        assert!(!event_paste_fits_view(&root, 10_000, 0));
        assert!(!event_paste_fits_view(&root, 9_999, 10));
        assert!(!event_paste_fits_view(&root, 40_001, 10_000));
        assert!(!event_paste_fits_view(&root, u64::MAX - 5, 10));
    }

    #[test]
    fn paste_domains_match_ignores_event_list_changes_but_rejects_processing_changes() {
        let root = sample_audio_root(48_000);
        assert!(paste_domains_match(&root.domain, &root.domain));

        let mut pitched = (*root.domain).clone();
        pitched.pitch_cents = 100;
        assert!(!paste_domains_match(&pitched, &root.domain));
    }
}
