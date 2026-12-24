//! Coalescing audition mailbox, verified preview lane, and worker-side lane state.

use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Intent {
    Idle,
    Held(Target),
    Released(Target),
}

pub(super) struct State {
    pub(super) intent: Intent,
    pub(super) preparing: Option<Arc<AtomicBool>>,
}

pub(in crate::service) struct Mailbox(Mutex<State>);

impl Default for Mailbox {
    fn default() -> Self {
        Self(Mutex::new(State {
            intent: Intent::Idle,
            preparing: None,
        }))
    }
}

impl Mailbox {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(in crate::service) fn holds_variation(
        &self,
        proposal: &ArrangementVariationAudition,
    ) -> bool {
        matches!(&self.lock().intent,Intent::Held(Target::Variation(current)) if current==proposal)
    }

    pub(in crate::service) fn set(&self, target: Target) {
        Self::replace(&mut self.lock(), Intent::Held(target));
    }

    pub(in crate::service) fn clear(&self, kind: Option<Kind>, held_only: bool) {
        let mut state = self.lock();
        let target = match &state.intent {
            Intent::Held(target) => target,
            Intent::Released(target) if !held_only => target,
            _ => return,
        };
        if kind.is_none_or(|kind| target.kind() == kind) {
            Self::replace(&mut state, Intent::Idle);
        }
    }

    pub(in crate::service) fn release(&self, kind: Kind) {
        let mut state = self.lock();
        if let Intent::Held(target) = &state.intent
            && target.kind() == kind
        {
            let target = target.clone();
            Self::replace(&mut state, Intent::Released(target));
        }
    }

    #[cfg(feature = "source-overview-test-support")]
    pub(in crate::service) fn held(&self) -> Option<Target> {
        match self.lock().intent.clone() {
            Intent::Held(target) => Some(target),
            _ => None,
        }
    }

    fn replace(state: &mut State, intent: Intent) {
        if state.intent != intent {
            // Keep one preparation and the latest requested value. Cancelling
            // every in-progress value would starve a continuous drag.
            let continues_coalesced = matches!(
                (&state.intent, &intent),
                (
                    Intent::Held(a @ Target::SamplerEdit(_)),
                    Intent::Held(b @ Target::SamplerEdit(_)),
                ) | (
                    Intent::Held(a @ Target::Automation(_)),
                    Intent::Held(b @ Target::Automation(_)),
                ) | (
                    Intent::Held(a @ Target::Gain(_)),
                    Intent::Held(b @ Target::Gain(_)),
                ) | (
                    Intent::Held(a @ Target::PlayStart(_)),
                    Intent::Held(b @ Target::PlayStart(_)),
                ) if a.same_gesture(b)
            );
            if !continues_coalesced && let Some(job) = state.preparing.take() {
                job.store(true, Ordering::Release);
            }
            state.intent = intent;
        }
    }

    pub(super) fn claim(&self, target: Target) -> Option<Arc<AtomicBool>> {
        let mut state = self.lock();
        if state.intent != Intent::Held(target) {
            return None;
        }
        let job = Arc::new(AtomicBool::new(false));
        state.preparing = Some(Arc::clone(&job));
        Some(job)
    }
}

// Move, automation, sampler and play-start preparations are capped at one attempt per
// 16 ms (at most 63 starts per second). Refusal, restoration and heavier clip
// auditions retain the original slower interval to avoid repeated failures.
pub(super) const MOVE_PREVIEW_INTERVAL: Duration = Duration::from_millis(16);
pub(super) const RETRY_INTERVAL: Duration = Duration::from_millis(32);

pub(super) fn attempt_interval(kind: Kind, failed: bool, cancelled: bool) -> Duration {
    if matches!(
        kind,
        Kind::Move | Kind::PlayStart | Kind::Automation | Kind::SamplerEdit
    ) && (!failed || cancelled)
    {
        MOVE_PREVIEW_INTERVAL
    } else {
        RETRY_INTERVAL
    }
}

/// One worker-owned delivery state. The host owns graph construction and may
/// refuse any update; this state never treats delivery as audible playback.
#[derive(Default)]
pub(in crate::service) struct VerifiedLane {
    attempted: Option<ArrangementMoveAudition>,
    active: Option<(Arc<CanonicalAudioSourceSnapshot>, ClipMovePreviewIdentity)>,
    released: bool,
    pub(super) next_attempt: Option<Instant>,
}

struct VerifiedDriveContext<'a> {
    mailbox: &'a Mailbox,
    state: &'a ViewState,
    same_project: bool,
    context: hex_engine::AudioSourceContext,
    sink: &'a mut dyn WorkerAudioSink,
    available: bool,
}

impl VerifiedLane {
    pub(in crate::service) fn drive_for_session(
        &mut self,
        mailbox: &Mailbox,
        state: &ViewState,
        session: &Session,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        available: bool,
    ) -> bool {
        let same_project = Arc::ptr_eq(&state.project, &session.project_arc())
            || state.project.as_ref() == session.project();
        self.drive_with(
            VerifiedDriveContext {
                mailbox,
                state,
                same_project,
                context,
                sink,
                available,
            },
            |source, target| {
                VerifiedClipMoveSource::capture_current_for_session(source, target, session, state)
            },
        )
    }

    #[cfg(test)]
    pub(in crate::service) fn drive(
        &mut self,
        mailbox: &Mailbox,
        state: &ViewState,
        project: &Project,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        available: bool,
    ) -> bool {
        self.drive_with(
            VerifiedDriveContext {
                mailbox,
                state,
                same_project: state.project.as_ref() == project,
                context,
                sink,
                available,
            },
            |source, target| {
                VerifiedClipMoveSource::capture_current(source, target, project, state)
            },
        )
    }

    fn drive_with(
        &mut self,
        drive: VerifiedDriveContext<'_>,
        capture: impl FnOnce(
            Arc<CanonicalAudioSourceSnapshot>,
            ArrangementMoveAudition,
        ) -> Result<VerifiedClipMoveSource, SessionError>,
    ) -> bool {
        let VerifiedDriveContext {
            mailbox,
            state,
            same_project,
            context,
            sink,
            available,
        } = drive;
        let intent = mailbox.lock().intent.clone();
        let canonical = state.canonical_audio_source.as_ref().filter(|source| {
            available
                && source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && !source.uses_ordinary_worker_publication()
                && same_project
                && state.audio_authoring_revision(context) == Some(state.revision)
                && context.editor_revision == state.revision
        });
        let held = match (&intent, canonical) {
            (Intent::Held(Target::Move(target)), Some(source)) if target.context == context => {
                Some((target, source))
            }
            _ => None,
        };
        let release = match (&intent, canonical, self.active.as_ref()) {
            (
                Intent::Released(Target::Move(target)),
                Some(source),
                Some((active_source, active)),
            ) if Arc::ptr_eq(source, active_source)
                && target.context == active.context
                && target.gesture == active.gesture =>
            {
                Some((target.identity(), source))
            }
            _ => None,
        };
        if let Some((identity, source)) = release {
            self.attempted = None;
            if !self.released {
                self.released = true;
                sink.verified_clip_move_update(VerifiedClipMoveUpdate::Released {
                    canonical: Arc::clone(source),
                    identity,
                });
            }
            return false;
        }
        let Some((target, source)) = held else {
            self.attempted = None;
            self.released = false;
            if let Some((canonical, identity)) = self.active.take() {
                sink.verified_clip_move_update(VerifiedClipMoveUpdate::Cancelled {
                    canonical,
                    identity,
                });
            }
            return false;
        };
        self.released = false;
        if self.attempted.as_ref() == Some(target) {
            return false;
        }
        if self.next_attempt.is_some_and(|next| next > Instant::now()) {
            return true;
        }
        self.attempted = Some(target.clone());
        let Some(cancel) = mailbox.claim(Target::Move(target.clone())) else {
            self.attempted = None;
            return true;
        };
        let started = Instant::now();
        let candidate = capture(Arc::clone(source), target.clone());
        let mut accepted = false;
        let mut deliverable = false;
        if let Ok(candidate) = candidate
            && candidate.candidate_reservation_quote().is_ok()
            && !cancel.load(Ordering::Acquire)
        {
            deliverable = true;
            let identity = candidate.identity();
            accepted = sink
                .verified_clip_move_update(VerifiedClipMoveUpdate::Preview(Arc::new(candidate)));
            if accepted {
                self.active = Some((Arc::clone(source), identity));
            }
        }
        let cancelled = cancel.load(Ordering::Acquire);
        self.next_attempt = Some(started + attempt_interval(Kind::Move, !accepted, cancelled));
        if !accepted && (deliverable || cancelled) {
            // Retry a refused or cancelled attempt if its target is still held.
            self.attempted = None;
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(in crate::service) struct Lane {
    attempted: Option<Target>,
    live_curve: Option<hex_engine::AudioSourceContext>,
    curve_serial: u64,
    pub(super) next_attempt: Option<Instant>,
}

/// Borrowed worker/resident state needed to drive [`Lane::drive`].
pub(in crate::service) struct AuditionDriveContext<'a> {
    pub(in crate::service) mailbox: &'a Mailbox,
    pub(in crate::service) session: &'a Session,
    pub(in crate::service) canonical_source: Option<&'a Arc<CanonicalAudioSourceSnapshot>>,
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) current: &'a mut Option<resident_audio::Snapshot>,
    pub(in crate::service) preview: &'a mut Option<resident_preview::Preview>,
    pub(in crate::service) sink: &'a mut dyn WorkerAudioSink,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
    pub(in crate::service) diagnostics: Option<&'a super::super::diagnostics::Hooks>,
    pub(in crate::service) available: bool,
}

impl Lane {
    // Separate worker-owned curve drags from UI-issued device gesture tokens.
    // A delayed clear receipt must never retire a later drag on the same source.
    fn curve_key(
        &self,
        context: hex_engine::AudioSourceContext,
    ) -> crate::device_gesture::GestureKey {
        crate::device_gesture::GestureKey {
            generation: context.project_generation,
            token: (1 << 63) | self.curve_serial,
        }
    }

    fn clear_curve(&mut self, sink: &mut dyn WorkerAudioSink) {
        if let Some(context) = self.live_curve.take() {
            sink.clear_live_parameter_preview(context, self.curve_key(context));
            self.curve_serial = self.curve_serial.wrapping_add(1);
        }
    }

    /// Runs only after the canonical FIFO and ready continuations were checked.
    /// Publication never holds the mailbox lock. Rejected preparations leave the
    /// last accepted graph running; restore retries at bounded cadence.
    pub(in crate::service) fn drive(&mut self, drive: AuditionDriveContext<'_>) -> bool {
        let AuditionDriveContext {
            mailbox,
            session,
            canonical_source,
            context,
            current,
            preview,
            sink,
            admission,
            diagnostics,
            available,
        } = drive;
        let desired = mailbox.lock().intent.clone();
        let held = match &desired {
            Intent::Held(target) if target.context() == context && available => {
                Some(target.clone())
            }
            _ => None,
        };
        // Preserve the last audible value through release. A successful edit
        // invalidates it on graph installation. Cancellation and refusal
        // restore the running graph's original points, without publication.
        let keep_curve = matches!(held, Some(Target::Automation(_)))
            || matches!(&desired, Intent::Released(Target::Automation(lane)) if lane.context == context);
        if self
            .live_curve
            .is_some_and(|source| source != context || !keep_curve)
        {
            self.clear_curve(sink);
        }
        if held.is_none() {
            self.attempted = None;
        }
        let audition = preview
            .as_ref()
            .and_then(resident_preview::Preview::clip_target);
        let releasing = matches!(&desired, Intent::Released(target) if target.context() == context
            && audition.as_ref().is_some_and(|active| active.same_gesture(target)));
        let restore = audition.is_some() && held.is_none() && !releasing;
        let prepare = held.filter(|target| Some(target) != self.attempted.as_ref());
        if !restore && prepare.is_none() {
            return false;
        }
        if preview.is_some() && audition.is_none()
            || (!session.uses_ordinary_worker_publication() && current.is_none())
            || !sink.resident_publication_enabled()
        {
            return false;
        }
        if self.next_attempt.is_some_and(|time| time > Instant::now()) {
            return true;
        }
        use ResidentPublicationReadiness::{Applied, Idle, Refused};
        if !matches!(
            sink.resident_publication_readiness(),
            Idle {
                publication_in_flight: false,
                ..
            } | Applied {
                publication_in_flight: false,
                ..
            } | Refused {
                publication_in_flight: false,
                ..
            }
        ) {
            return true;
        }
        if restore {
            self.next_attempt = Some(Instant::now() + RETRY_INTERVAL);
            if let Err(error) = resident_preview::restore(
                session,
                context,
                resident_preview::PreviewTarget {
                    current,
                    preview,
                    sink,
                    admission,
                },
            ) && let Some(diagnostics) = diagnostics
            {
                diagnostics.record_clip_audition_restore_failure(context, &error);
            }
        } else if let Some(target) = prepare
            && let Some(cancel) = mailbox.claim(target.clone())
        {
            let started = Instant::now();
            let kind = target.kind();
            self.attempted = Some(target.clone());
            // After adding a point, the first prepared preview owns the new
            // lane shape. Subsequent motion is relative to that audible graph.
            if let Target::Automation(lane) = &target
                && audition
                    .as_ref()
                    .is_none_or(|active| active.same_gesture(&target))
                && super::super::device_automation_control::accepts_lane_target(
                    session,
                    lane.device,
                    lane.target,
                    lane.vst3_class,
                )
                && let Some(patch) = hex_engine::build_curve_preview(
                    preview
                        .as_ref()
                        .map(|p| &p.snapshot)
                        .or(current.as_ref())
                        .map(|s| s.prepared.as_ref()),
                    preview
                        .as_ref()
                        .map_or_else(|| session.project(), |p| p.project.as_ref()),
                    lane.device,
                    lane.target,
                    &lane.points,
                )
                && !cancel.load(Ordering::Acquire)
                && sink.set_curve_preview(context, self.curve_key(context), patch)
            {
                self.live_curve = Some(context);
                self.next_attempt = Some(started + MOVE_PREVIEW_INTERVAL);
                return true;
            }
            self.clear_curve(sink);
            let result = resident_preview::clip_audition(
                session,
                canonical_source,
                target,
                resident_preview::PreviewTarget {
                    current,
                    preview,
                    sink,
                    admission,
                },
                &cancel,
            );
            // Unlike a continuous drag, an unavailable choice must not leave the
            // previous choice sounding under a new selection.
            if matches!(kind, Kind::Sample | Kind::Variation) && result.is_err() {
                let mut state = mailbox.lock();
                if state
                    .preparing
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(job, &cancel))
                {
                    Mailbox::replace(&mut state, Intent::Idle);
                }
            }
            let cancelled = cancel.load(Ordering::Acquire);
            self.next_attempt = Some(started + attempt_interval(kind, result.is_err(), cancelled));
            if cancelled {
                self.attempted = None;
            }
        }
        true
    }
}
