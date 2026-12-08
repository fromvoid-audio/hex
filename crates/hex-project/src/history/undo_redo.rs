//! Bounded Undo/Redo execution and private history-edge staging.
use super::*;

impl Editor {
    pub fn undo(&mut self) -> bool {
        let Some(mut previous) = self.undo.pop_back() else {
            return false;
        };
        if needs_history_normalization(&previous.project, &self.project) {
            let project = Arc::make_mut(&mut previous.project);
            project.next_id = project.next_id.max(self.project.next_id);
            project.retain_gain_touch_epochs_from(&self.project);
        }
        self.redo.push(HistoryEntry {
            track_import: previous.track_import,
            project: std::mem::replace(&mut self.project, previous.project),
            midi_effect: previous.midi_effect,
            section_publication: previous.section_publication,
            stopped_bounce: previous.stopped_bounce,
        });
        self.advance_history_revision();
        true
    }

    /// Undo without an external preparation step. Returns false only when
    /// history is empty; reservation failures leave history unchanged.
    /// Callers that must prepare playback before committing use `undo_prepared`.
    pub fn try_undo(&mut self) -> Result<bool, Invalid> {
        self.undo_prepared(|_| Ok::<(), Invalid>(()))
            .map(|result| result.is_some())
    }

    /// Prepare the previous snapshot before moving it across history. Failure
    /// leaves the project, allocator high-water mark, and both history stacks
    /// unchanged.
    pub fn undo_prepared<T, E: From<Invalid>>(
        &mut self,
        prepare: impl FnOnce(&Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        self.undo_prepared_transition(|_, candidate| prepare(candidate))
    }
    /// Borrow source and target before changing either history stack.
    pub fn undo_prepared_transition<T, E: From<Invalid>>(
        &mut self,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        self.prepare_history_transition(false, prepare)
    }

    pub fn redo(&mut self) -> bool {
        let Some(mut next) = self.redo.pop() else {
            return false;
        };
        if needs_history_normalization(&next.project, &self.project) {
            let project = Arc::make_mut(&mut next.project);
            project.next_id = project.next_id.max(self.project.next_id);
            project.retain_gain_touch_epochs_from(&self.project);
        }
        while self.undo.len() >= self.capacity {
            self.undo.pop_front();
        }
        self.undo.push_back(HistoryEntry {
            track_import: next.track_import,
            project: std::mem::replace(&mut self.project, next.project),
            midi_effect: next.midi_effect,
            section_publication: next.section_publication,
            stopped_bounce: next.stopped_bounce,
        });
        self.advance_history_revision();
        true
    }

    /// Redo without an external preparation step. Returns false only when
    /// history is empty; reservation failures leave history unchanged.
    /// Callers that must prepare playback before committing use `redo_prepared`.
    pub fn try_redo(&mut self) -> Result<bool, Invalid> {
        self.redo_prepared(|_| Ok::<(), Invalid>(()))
            .map(|result| result.is_some())
    }

    /// Prepare the next snapshot before moving it across history. Failure
    /// leaves the project, allocator high-water mark, and both history stacks
    /// unchanged.
    pub fn redo_prepared<T, E: From<Invalid>>(
        &mut self,
        prepare: impl FnOnce(&Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        self.redo_prepared_transition(|_, candidate| prepare(candidate))
    }
    /// Borrow source and target before changing either history stack.
    pub fn redo_prepared_transition<T, E: From<Invalid>>(
        &mut self,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        self.prepare_history_transition(true, prepare)
    }

    fn prepare_history_transition<T, E: From<Invalid>>(
        &mut self,
        redo: bool,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        let Some(history) = self.stage_history(redo)? else {
            return Ok(None);
        };
        let prepared = prepare(&self.project, history.project())?;
        self.commit_staged_history(history)?;
        Ok(Some(prepared))
    }

    /// Normalize the exact adjacent history target and reserve its inverse
    /// before an external owner prepares or installs that target.
    pub fn stage_history(&mut self, redo: bool) -> Result<Option<StagedProjectHistory>, Invalid> {
        let target = if redo {
            self.redo.last()
        } else {
            self.undo.back()
        };
        let Some(target) = target else {
            return Ok(None);
        };
        let mut project = Arc::clone(&target.project);
        if needs_history_normalization(&project, &self.project) {
            let normalized = Arc::make_mut(&mut project);
            normalized.next_id = normalized.next_id.max(self.project.next_id);
            normalized.retain_gain_touch_epochs_from(&self.project);
        }
        if redo {
            self.undo
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve undo history"))?;
        } else {
            self.redo
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve redo history"))?;
        }
        self.renew_history_identity_if_exhausted();
        Ok(Some(StagedProjectHistory {
            editor_identity: Arc::clone(&self.identity),
            history_revision: self.history_revision,
            project,
            redo,
        }))
    }

    /// Stage a normalized history edge that changes only one Track's device
    /// order. Use the stored target because a multi-device reorder may have
    /// no inverse expressible by one selection and insertion point.
    pub fn stage_track_device_reorder_history(
        &mut self,
        redo: bool,
    ) -> Result<Option<(crate::TrackId, StagedProjectHistory)>, Invalid> {
        let Some(track) = self
            .inspect_history(redo, |current, target| {
                if current.tracks().len() != target.tracks().len() {
                    return None;
                }
                let mut changed = None;
                for (old, new) in current.tracks().iter().zip(target.tracks()) {
                    if old.id() != new.id() {
                        return None;
                    }
                    let (old_devices, new_devices) = (old.devices(), new.devices());
                    if old_devices == new_devices {
                        continue;
                    }
                    if changed.replace(old.id()).is_some()
                        || old_devices.len() != new_devices.len()
                        || old_devices
                            .iter()
                            .any(|device| !new_devices.contains(device))
                    {
                        return None;
                    }
                }
                changed
            })
            .flatten()
        else {
            return Ok(None);
        };
        let Some(mut edge) = self.stage_history(redo)? else {
            return Ok(None);
        };
        let current = self
            .project
            .track(track)
            .ok_or(Invalid("reordered track changed"))?;
        // Temporarily mask only the order on the private target, then put
        // back the exact history payload before giving it to the caller.
        let project = Arc::make_mut(&mut edge.project);
        let reordered = std::mem::replace(
            &mut project.track_mut(track)?.devices,
            current.devices().to_vec(),
        );
        let exact = *project == *self.project;
        project.track_mut(track)?.devices = reordered;
        Ok(exact.then_some((track, edge)))
    }

    /// Commit the same staged history target after external approval. Prevent
    /// intervening edits once its external publication may install.
    pub fn commit_staged_history(&mut self, history: StagedProjectHistory) -> Result<(), Invalid> {
        if history.history_revision != self.history_revision
            || !Arc::ptr_eq(&history.editor_identity, &self.identity)
        {
            return Err(Invalid("staged history no longer matches editor history"));
        }
        let edge = if history.redo {
            self.redo.pop()
        } else {
            self.undo.pop_back()
        }
        .ok_or(Invalid("staged history target is unavailable"))?;
        let inverse = HistoryEntry {
            project: std::mem::replace(&mut self.project, history.project),
            ..edge
        };
        if history.redo {
            while self.undo.len() >= self.capacity {
                self.undo.pop_front();
            }
            self.undo.push_back(inverse);
        } else {
            self.redo.push(inverse);
        }
        self.advance_history_revision();
        Ok(())
    }
}
