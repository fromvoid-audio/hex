//! Scalar, paired-parameter, and cancel transitions for active gestures.
use super::*;

pub(super) struct PairChange {
    pub(super) key: GestureKey,
    pub(super) sequence: u64,
    pub(super) value: ParameterPairValue,
}

pub(super) struct ScalarCommit {
    pub(super) key: GestureKey,
    pub(super) sequence: u64,
    pub(super) value: ParameterValue,
    pub(super) manual_edit: bool,
}

pub(super) struct PairCommit {
    pub(super) key: GestureKey,
    pub(super) sequence: u64,
    pub(super) value: ParameterPairValue,
    pub(super) manual_edit: bool,
}

impl GestureMachine {
    pub(super) fn apply_scalar_change(
        &mut self,
        session: &mut Session,
        key: GestureKey,
        sequence: u64,
        value: ParameterValue,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let active = self.checked_active(session, key)?;
        if active.plugin_value.is_some() {
            return Err(SessionError::Invalid(
                "plugin gesture requires lossless values",
            ));
        }
        if sequence == 0 || sequence <= active.sequence {
            return Err(SessionError::Invalid("device gesture update is stale"));
        }
        let prepared = prepare(
            session,
            GesturePreparation::Preview(GestureSnapshot {
                manual_edit: true,
                sequence,
                value,
                ..active
            }),
        )?;
        if let Some(current) = self.active.as_mut() {
            current.snapshot.manual_edit = true;
            current.snapshot.sequence = sequence;
            current.snapshot.value = value;
        }
        if let Some((project, prepared)) = prepared {
            outcome.preview_project = Some(project);
            outcome.playback = Some(prepared);
        }
        Ok(())
    }

    pub(super) fn apply_pair_change(
        &mut self,
        session: &mut Session,
        change: PairChange,
        previous: Option<&Arc<PreparedRevision>>,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let PairChange {
            key,
            sequence,
            value,
        } = change;
        let active = self.checked_active(session, key)?;
        if active.plugin_value.is_some() {
            return Err(SessionError::Invalid(
                "plugin gesture requires lossless values",
            ));
        }
        if sequence == 0 || sequence <= active.sequence {
            return Err(SessionError::Invalid("device gesture update is stale"));
        }
        let draft = GestureSnapshot {
            manual_edit: true,
            sequence,
            value: value.first,
            secondary_value: Some(value.second),
            ..active
        };
        let unchanged = self.active.as_ref().is_some_and(|current| {
            current.accepted_pair_preview.is_some()
                && current.snapshot.manual_edit
                && current.snapshot.sequence > 0
                && current.snapshot.value == value.first
                && current.snapshot.secondary_value == Some(value.second)
        });
        let operation = if unchanged {
            GesturePreparation::UnchangedPairPreview(draft)
        } else {
            GesturePreparation::Preview(draft)
        };
        match prepare(session, operation)? {
            Some((project, prepared)) => {
                let witness = AcceptedPairPreview::capture(session, previous);
                if let Some(current) = self.active.as_mut() {
                    current.snapshot.manual_edit = true;
                    current.snapshot.sequence = sequence;
                    current.snapshot.value = value.first;
                    current.snapshot.secondary_value = Some(value.second);
                    current.accepted_pair_preview = Some(witness);
                }
                outcome.preview_project = Some(project);
                outcome.playback = Some(prepared);
            }
            None if unchanged => {
                if let Some(current) = self.active.as_mut() {
                    current.snapshot.sequence = sequence;
                }
            }
            None => {
                if let Some(current) = self.active.as_mut() {
                    current.snapshot.manual_edit = true;
                    current.snapshot.sequence = sequence;
                    current.snapshot.value = value.first;
                    current.snapshot.secondary_value = Some(value.second);
                    current.accepted_pair_preview = None;
                }
            }
        }
        Ok(())
    }

    pub(super) fn apply_scalar_commit(
        &mut self,
        session: &mut Session,
        commit: ScalarCommit,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let ScalarCommit {
            key,
            sequence,
            value,
            manual_edit,
        } = commit;
        let active = self.checked_active(session, key)?;
        if active.plugin_value.is_some() {
            return Err(SessionError::Invalid(
                "plugin gesture requires lossless values",
            ));
        }
        if sequence == 0 || sequence < active.sequence {
            return Err(SessionError::Invalid("device gesture commit is stale"));
        }
        let before = session.project_arc();
        let (_, prepared) = prepare(
            session,
            GesturePreparation::Commit(GestureSnapshot {
                manual_edit: active.manual_edit || manual_edit || active.value != value,
                sequence,
                value,
                ..active
            }),
        )?
        .ok_or(SessionError::Invalid("gesture commit produced no revision"))?;
        outcome.canonical_changed = session.project_changed_since(&before);
        outcome.playback = Some(prepared);
        self.active = None;
        Ok(())
    }

    pub(super) fn apply_pair_commit(
        &mut self,
        session: &mut Session,
        commit: PairCommit,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let PairCommit {
            key,
            sequence,
            value,
            manual_edit,
        } = commit;
        let active = self.checked_active(session, key)?;
        if active.plugin_value.is_some() {
            return Err(SessionError::Invalid(
                "plugin gesture requires lossless values",
            ));
        }
        if sequence == 0 || sequence < active.sequence {
            return Err(SessionError::Invalid("device gesture commit is stale"));
        }
        let before = session.project_arc();
        let (_, prepared) = prepare(
            session,
            GesturePreparation::Commit(GestureSnapshot {
                manual_edit: active.manual_edit
                    || manual_edit
                    || active.value != value.first
                    || active.secondary_value != Some(value.second),
                sequence,
                value: value.first,
                secondary_value: Some(value.second),
                ..active
            }),
        )?
        .ok_or(SessionError::Invalid("gesture commit produced no revision"))?;
        outcome.canonical_changed = session.project_changed_since(&before);
        outcome.playback = Some(prepared);
        self.active = None;
        Ok(())
    }

    pub(super) fn apply_cancel(
        &mut self,
        session: &mut Session,
        key: GestureKey,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let snapshot = self.checked_key(key)?;
        let operation = if let Some(initial) = self
            .active
            .as_ref()
            .and_then(|active| active.plugin_initial)
        {
            GesturePreparation::Plugin(PluginGesturePreparation::Restore { snapshot, initial })
        } else {
            GesturePreparation::Restore(Some(key))
        };
        let prepared = prepare(session, operation)?;
        self.active = None;
        outcome.playback = prepared.map(|(_, prepared)| prepared);
        Ok(())
    }
}
