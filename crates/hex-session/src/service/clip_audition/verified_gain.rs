//! Source-bound gain metadata. The native streaming driver keeps construction,
//! page custody and callback application; the Session worker owns held intent.
use super::*;

/// Temporary project metadata derived by executing one validated gain edit
/// against the active authoring state. The underlying source catalog is sealed.
pub struct VerifiedArrangementGainSource {
    canonical: Arc<CanonicalAudioSourceSnapshot>,
    pitch_requirements: Option<CanonicalAudioSourceSnapshot>,
    project: Arc<Project>,
    sequence: u64,
}

impl VerifiedArrangementGainSource {
    #[cfg(test)]
    fn capture(
        canonical: &Arc<CanonicalAudioSourceSnapshot>,
        project: &Project,
        target: &ArrangementGainAudition,
        sequence: u64,
    ) -> Result<Self, SessionError> {
        let editor = hex_project::Editor::new(project.clone(), 1)?;
        let candidate = editor.stage_preview(target.edit.command())?;
        Self::from_preview(canonical, candidate, target, sequence)
    }

    fn capture_from_session(
        canonical: &Arc<CanonicalAudioSourceSnapshot>,
        session: &Session,
        target: &ArrangementGainAudition,
        sequence: u64,
    ) -> Result<Self, SessionError> {
        let candidate = session.stage_preview(target.edit.command())?;
        Self::from_preview(canonical, candidate, target, sequence)
    }

    fn from_preview(
        canonical: &Arc<CanonicalAudioSourceSnapshot>,
        project: Arc<Project>,
        target: &ArrangementGainAudition,
        sequence: u64,
    ) -> Result<Self, SessionError> {
        if let GainEdit::Events { clip, .. }
        | GainEdit::Event { clip, .. }
        | GainEdit::EventFade { clip, .. }
        | GainEdit::EventFadeTrim { clip, .. } = target.edit
        {
            let clip = project
                .clip(clip)
                .ok_or(SessionError::Invalid("gain audition clip unavailable"))?;
            // The current candidate constructor materializes non-uniform event
            // PCM only from resident bindings. Uniform single-event gain or
            // silence compiles directly onto the streamed clip without PCM.
            if hex_engine::audio_transform::AudioTransformPreparation::clip_requires_resident_source(
                clip,
            ) && clip.referenced_assets().any(|asset| {
                !matches!(
                    canonical.sources().get(&asset),
                    Some(crate::AudioSourceBinding::Resident(_))
                )
            }) {
                return Err(SessionError::Invalid(
                    "gain audition event source is unavailable for streaming",
                ));
            }
        }
        Ok(Self {
            pitch_requirements: matches!(
                target.edit,
                GainEdit::Pitch { .. } | GainEdit::SelectionPitch { .. }
            )
            .then(|| canonical.pitch_requirements(&project)),
            canonical: Arc::clone(canonical),
            project,
            sequence,
        })
    }

    pub fn canonical(&self) -> &Arc<CanonicalAudioSourceSnapshot> {
        &self.canonical
    }

    /// Source requirements for native domain selection and construction only.
    pub fn stream_requirements(&self) -> &CanonicalAudioSourceSnapshot {
        self.pitch_requirements.as_ref().unwrap_or(&self.canonical)
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Reserve the overlay against the canonical catalog. The native
    /// constructor still checks the exact raw and derived source identities.
    pub fn reservation_quote(
        &self,
        effects: Option<&hex_engine::AudioCandidateEffects<'_, '_>>,
    ) -> Result<hex_engine::AudioCandidateReservationQuote, hex_engine::AudioStorageError> {
        self.canonical
            .candidate_reservation_quote_for_effects(&self.project, effects)
    }

    pub fn prepare_on_control(
        &self,
        catalog: u64,
        destination: &mut hex_engine::AudioCandidatePreparation,
        effects: Option<&hex_engine::AudioCandidateEffects<'_, '_>>,
    ) -> Result<(), hex_engine::AudioStorageError> {
        if let Some(effects) = effects {
            effects.prepare(
                destination,
                &self.project,
                catalog,
                self.canonical.context(),
                None,
            )
        } else {
            destination.prepare_on_control(&self.project, catalog, self.canonical.context())
        }
    }
}

/// Exact worker-owned intent. Release keeps the last accepted value until the
/// canonical source changes or the ordinary edit receipt retires the gesture.
pub enum VerifiedArrangementGainUpdate {
    Preview(Arc<VerifiedArrangementGainSource>),
    Cancel(Arc<VerifiedArrangementGainSource>),
}

#[derive(Default)]
pub(in crate::service) struct VerifiedGainLane {
    attempted: Option<ArrangementGainAudition>,
    active: Option<(GainEdit, Arc<VerifiedArrangementGainSource>)>,
    next_attempt: Option<Instant>,
    sequence: u64,
}

impl VerifiedGainLane {
    pub(in crate::service) fn drive_for_session(
        &mut self,
        mailbox: &Mailbox,
        state: &ViewState,
        session: &Session,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        available: bool,
    ) -> bool {
        let project = session.project_arc();
        let matches_project =
            Arc::ptr_eq(&state.project, &project) || state.project.as_ref() == project.as_ref();
        let intent = mailbox.lock().intent.clone();
        if self.active.is_none() && !matches!(intent, Intent::Held(Target::Gain(_))) {
            self.attempted = None;
            return false;
        }
        let canonical = state.canonical_audio_source.as_ref().filter(|source| {
            available
                && source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && context.editor_revision == state.revision
                && state.audio_authoring_revision(context) == Some(state.revision)
                && matches_project
        });
        if self.active.as_ref().is_some_and(|(edit, preview)| {
            canonical.is_none_or(|source| !Arc::ptr_eq(source, preview.canonical()))
                || !matches!(&intent, Intent::Held(Target::Gain(target)) | Intent::Released(Target::Gain(target))
                    if target.context == context && target.edit.same_gesture(edit))
        }) && let Some((_, preview)) = self.active.take()
        {
            sink.verified_arrangement_gain_update(VerifiedArrangementGainUpdate::Cancel(preview));
            self.attempted = None;
        }
        let (Intent::Held(Target::Gain(target)), Some(canonical)) = (intent, canonical) else {
            self.attempted = None;
            return false;
        };
        if target.context != context || self.attempted.as_ref() == Some(&target) {
            return false;
        }
        let started = Instant::now();
        if self.next_attempt.is_some_and(|next| next > started) {
            return true;
        }
        let Some(cancel) = mailbox.claim(Target::Gain(target.clone())) else {
            return true;
        };
        let Some(sequence) = self.sequence.checked_add(1) else {
            return false;
        };
        self.sequence = sequence;
        self.next_attempt = Some(started + RETRY_INTERVAL);
        self.attempted = Some(target.clone());
        let Ok(preview) = VerifiedArrangementGainSource::capture_from_session(
            canonical, session, &target, sequence,
        ) else {
            return false;
        };
        let preview = Arc::new(preview);
        if cancel.load(Ordering::Acquire)
            || !sink.verified_arrangement_gain_update(VerifiedArrangementGainUpdate::Preview(
                Arc::clone(&preview),
            ))
        {
            self.attempted = None;
            return true;
        }
        self.active = Some((target.edit, preview));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::verified_source_tests::{Files, next, reservation, run};

    #[test]
    fn transformed_event_preview_requires_the_active_resident_binding() {
        let files = Files::new();
        let wav = files.wav("event.wav", 48_000, 512, 8192);
        let service = Service::new(48_000, 16, 4096).unwrap();
        next(&service);
        for mode in [
            DocumentAudioMode::Resident,
            DocumentAudioMode::VerifiedStreaming,
        ] {
            run(
                &service,
                Request::NewWithAudioMode {
                    mode,
                    reservation: Some(reservation(2)),
                },
            );
            let imported = run(&service, Request::Import(wav.clone()));
            let source = imported.state.canonical_audio_source.as_ref().unwrap();
            let project = imported.state.project.as_ref();
            let clip = &project.tracks()[0].clips()[0];
            let event = clip.audio_events().events[0].id;
            let gain = hex_project::ClipGain::new(-6000).unwrap();
            let target = ArrangementGainAudition {
                context: source.context(),
                edit: GainEdit::Event {
                    clip: clip.id(),
                    sources: Arc::from([]),
                    event,
                    gain,
                },
            };
            match mode {
                DocumentAudioMode::Resident | DocumentAudioMode::VerifiedStreaming => {
                    let preview =
                        VerifiedArrangementGainSource::capture(source, project, &target, 1)
                            .unwrap();
                    assert!(Arc::ptr_eq(preview.canonical(), source));
                    assert_eq!(
                        preview
                            .project
                            .clip(clip.id())
                            .unwrap()
                            .audio_events()
                            .events[0]
                            .gain,
                        gain
                    );
                    assert_eq!(
                        clip.audio_events().events[0].gain,
                        hex_project::ClipGain::UNITY
                    );
                }
            }
            if mode == DocumentAudioMode::VerifiedStreaming {
                // Non-uniform (split) event edits still require resident bindings.
                let mut split_editor = hex_project::Editor::new(project.clone(), 1).unwrap();
                split_editor
                    .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                        clip: clip.id(),
                        operation: hex_project::AudioEventEdit::Split { at: 256 },
                    }))
                    .unwrap();
                let split_project = split_editor.project();
                let split_event =
                    split_project.clip(clip.id()).unwrap().audio_events().events[0].id;
                let split_target = ArrangementGainAudition {
                    context: source.context(),
                    edit: GainEdit::Event {
                        clip: clip.id(),
                        sources: Arc::from([]),
                        event: split_event,
                        gain,
                    },
                };
                assert!(matches!(
                    VerifiedArrangementGainSource::capture(source, split_project, &split_target, 2),
                    Err(SessionError::Invalid(
                        "gain audition event source is unavailable for streaming"
                    ))
                ));
            }
        }
    }
}
