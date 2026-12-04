//! Snapshot gesture change/commit transitions.
use super::*;

pub(super) struct SnapshotUpdate {
    pub(super) key: GestureKey,
    pub(super) sequence: u64,
    pub(super) snapshot: DeviceParameterSnapshot,
    pub(super) requested_touched: TouchedParameters,
    pub(super) terminal: bool,
}

impl GestureMachine {
    pub(super) fn apply_snapshot_update(
        &mut self,
        session: &mut Session,
        update: SnapshotUpdate,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let SnapshotUpdate {
            key,
            sequence,
            snapshot,
            requested_touched,
            terminal,
        } = update;
        let active = self.checked_active(session, key)?;
        if sequence == 0 || sequence < active.sequence || (!terminal && sequence == active.sequence)
        {
            return Err(SessionError::Invalid("snapshot gesture update is stale"));
        }
        if !active
            .parameters
            .is_some_and(|value| value.same_parameters(&snapshot))
        {
            return Err(SessionError::Invalid("snapshot gesture parameters changed"));
        }
        let GestureTarget::DeviceParameterSnapshot { .. } = active.target else {
            return Err(SessionError::Invalid("snapshot gesture target changed"));
        };
        let origin = self
            .active
            .as_ref()
            .and_then(|active| active.origin_parameters)
            .ok_or(SessionError::Invalid("snapshot origin is missing"))?;
        if !origin.same_parameters(&snapshot) {
            return Err(SessionError::Invalid("snapshot gesture parameters changed"));
        }
        let mut touched = active.touched_parameters;
        touched
            .merge(requested_touched, origin)
            .map_err(SessionError::Invalid)?;
        touched
            .include_changed(origin, snapshot)
            .map_err(SessionError::Invalid)?;
        if terminal {
            let before = session.project().clone();
            let (_, prepared) = prepare(
                session,
                GesturePreparation::Commit(GestureSnapshot {
                    manual_edit: !touched.is_empty(),
                    touched_parameters: touched,
                    sequence,
                    parameters: Some(snapshot),
                    ..active
                }),
            )?
            .ok_or(SessionError::Invalid("gesture commit produced no revision"))?;
            outcome.playback = Some(prepared);
            outcome.canonical_changed = session.project() != &before;
            self.active = None;
        } else {
            let (project, prepared) = prepare(
                session,
                GesturePreparation::Preview(GestureSnapshot {
                    manual_edit: !touched.is_empty(),
                    touched_parameters: touched,
                    sequence,
                    parameters: Some(snapshot),
                    ..active
                }),
            )?
            .ok_or(SessionError::Invalid(
                "gesture preview produced no revision",
            ))?;
            let current = self
                .active
                .as_mut()
                .ok_or(SessionError::Invalid("gesture ended during preview"))?;
            current.snapshot.manual_edit = !touched.is_empty();
            current.snapshot.touched_parameters = touched;
            current.snapshot.sequence = sequence;
            current.snapshot.parameters = Some(snapshot);
            outcome.preview_project = Some(project);
            outcome.playback = Some(prepared);
        }
        Ok(())
    }
}
