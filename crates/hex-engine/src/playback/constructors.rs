//! `Playback` constructors, preroll wrappers, and current-sampler candidate bridges.
use super::*;

impl Playback {
    pub(crate) fn new_audio_candidate(
        revision: Arc<PreparedRevision>,
    ) -> Result<Self, crate::AudioStorageError> {
        let runtime = SessionPlayback::new_audio_candidate(Arc::clone(&revision))?;
        Ok(Self::from_parts(revision, Some(runtime), None))
    }
    pub(crate) fn new_current_sampler_candidate(
        revision: Arc<PreparedRevision>,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
    ) -> Result<Self, crate::AudioStorageError> {
        let runtime =
            SessionPlayback::new_current_sampler_candidate(Arc::clone(&revision), sources)?;
        Ok(Self::from_parts(revision, Some(runtime), None))
    }
    pub(crate) fn current_sampler_console_available(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(|r| r.current_sampler_console_available())
    }
    #[cfg(test)]
    pub(crate) fn test_pending_current_sampler_counts(
        &self,
        index: usize,
    ) -> Option<(usize, usize)> {
        self.runtime
            .session()?
            .test_pending_current_sampler_counts(index)
    }
    #[cfg(test)]
    pub(crate) fn test_current_sampler_route_proofs(
        &self,
        index: usize,
    ) -> Option<(u64, usize, usize)> {
        self.runtime
            .session()?
            .test_current_sampler_route_proofs(index)
    }
    pub(crate) fn current_sampler_keyboard_epoch(&self) -> Option<u64> {
        let epoch = self
            .runtime
            .session()?
            .live_input
            .current_sampler_keyboard_epoch;
        (epoch != 0).then_some(epoch)
    }
    pub(crate) fn current_sampler_keyboard_rejected_epoch(&self) -> Option<u64> {
        let runtime = self.runtime.session()?;
        (runtime.live_input.current_sampler_keyboard_epoch != 0
            && runtime
                .live_input
                .current_sampler_keyboards
                .iter()
                .any(|k| k.current_rejected()))
        .then_some(runtime.live_input.current_sampler_keyboard_epoch)
    }
    pub(crate) fn apply_current_sampler_keyboard(
        &mut self,
        frame: Option<crate::live_keyboard_runtime::CurrentSamplerKeyboardFrame>,
    ) -> Result<(), Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("sampler runtime unavailable"))?
            .apply_current_sampler_keyboard(frame)
    }
    pub(crate) fn render_current_sampler<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
    ) -> Result<(), Invalid> {
        self.render_current_sampler_with_foreign(
            output,
            pages,
            observer,
            project,
            sources,
            &mut hex_lattice::foreign::RefuseForeign,
        )
    }
    pub(crate) fn render_current_sampler_with_foreign<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        let mut pages = pages;
        let mut observer = observer;
        let mut project = project;
        self.render_declicked(output, |playback, output, offset| {
            let runtime = playback
                .runtime
                .session_mut()
                .ok_or(Invalid("current sampler runtime missing"))?;
            let mut foreign = ShiftedForeign {
                inner: &mut *foreign,
                offset,
            };
            with_part_offset(project.as_deref_mut(), offset, |project| {
                with_shifted_observer(observer.as_deref_mut(), offset, |observer| {
                    runtime
                        .render_current_sampler_with_foreign(
                            output,
                            pages.as_deref_mut(),
                            observer,
                            project,
                            sources,
                            &mut foreign,
                        )
                        .map_err(|e| Invalid(e.diagnostic_message()))
                })
            })
        })
    }
    pub(crate) fn validate_candidate_runtime_storage(
        &self,
        metadata: usize,
    ) -> Result<(), crate::AudioStorageError> {
        self.runtime
            .session()
            .ok_or(crate::AudioStorageError::UnsupportedGraph)?
            .validate_candidate_runtime_storage(metadata)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_track_boxes(
        &self,
        track: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        self.runtime.session()?.test_track_boxes(track)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_tail_boxes(
        &self,
        track: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        self.runtime.session()?.test_tail_boxes(track)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_tail_activity(&self, track: hex_project::TrackId) -> Option<(bool, bool)> {
        self.runtime.session()?.test_tail_activity(track)
    }
    #[cfg(test)]
    pub(crate) fn test_populate_unsupported_tail(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.test_populate_unsupported_tail();
        }
    }
    pub(crate) fn visit_candidate_groups(
        &self,
        visit: &mut impl FnMut(u8, usize, bool) -> Result<(), crate::AudioStorageError>,
    ) -> Result<(), crate::AudioStorageError> {
        let Self {
            metronome,
            tuning_audition,
            project: _,
            prepared_revision,
            resident_pcm_publication,
            runtime,
            position: _,
            performance_frame: _,
            performance_clock_exhausted: _,
            transport_fade: _,
            keyboard_selection: _,
            playing: _,
        } = self;
        if tuning_audition.is_some()
            || resident_pcm_publication.is_some()
            || self.has_foreign_continuation_states()
        {
            return Err(crate::AudioStorageError::UnsupportedGraph);
        }
        visit(9, 0, true)?; // actual Project handle
        visit(10, 0, prepared_revision.is_some())?;
        visit(11, 0, metronome.is_some())?;
        visit(12, 0, runtime.session().is_some())?;
        visit(13, 0, false)?;
        runtime
            .session()
            .ok_or(crate::AudioStorageError::UnsupportedGraph)?
            .visit_candidate_groups(visit)
    }
    pub fn new(project: Project) -> Self {
        Self::from_shared(Arc::new(project))
    }

    /// Share a control-side compiled project without recompiling its graph.
    /// Wraps the arrangement in a minimal [`PreparedRevision`] and runs through
    /// [`SessionPlayback`], falling back to [`PlaybackRuntime::Unavailable`]
    /// only if preparation or runtime admission fails.
    pub fn from_shared(project: Arc<Project>) -> Self {
        let (prepared_revision, runtime) =
            match PreparedRevision::from_arrangement(Arc::clone(&project)) {
                Ok(revision) => {
                    let revision = Arc::new(revision);
                    match SessionPlayback::new(Arc::clone(&revision)) {
                        Ok(session) => {
                            (Some(revision), PlaybackRuntime::Session(Box::new(session)))
                        }
                        Err(error) => (Some(revision), PlaybackRuntime::Unavailable(error)),
                    }
                }
                Err(error) => (
                    None,
                    PlaybackRuntime::Unavailable(crate::SessionPlaybackError::Arrangement(error.0)),
                ),
            };
        Self {
            metronome: None,
            tuning_audition: None,
            project,
            prepared_revision,
            resident_pcm_publication: None,
            keyboard_selection: false,
            runtime,
            position: 0,
            performance_frame: 0,
            performance_clock_exhausted: false,
            transport_fade: Box::default(),
            playing: false,
        }
    }

    /// Retain an accepted artifact with the shared prepared route runtime.
    /// If Session runtime admission fails, the error stays explicit in
    /// [`PlaybackRuntime::Unavailable`] with no silent renderer fallback.
    pub fn from_prepared(prepared_revision: Arc<PreparedRevision>) -> Self {
        match SessionPlayback::new(Arc::clone(&prepared_revision)) {
            Ok(runtime) => Self::from_parts(prepared_revision, Some(Box::new(runtime)), None),
            Err(error) => Self::from_parts(prepared_revision, None, Some(error)),
        }
    }

    /// Fallibly prepare the bounded Session runtime on a control worker.
    /// A successful runtime begins with all tracks owned by Arrangement.
    pub fn try_from_prepared_with_session(
        prepared_revision: Arc<PreparedRevision>,
    ) -> Result<Self, crate::SessionPlaybackError> {
        let runtime = SessionPlayback::new(Arc::clone(&prepared_revision))?;
        Ok(Self::from_parts(
            prepared_revision,
            Some(Box::new(runtime)),
            None,
        ))
    }

    /// Build the ordinary Session/Arrangement runtime against its compiler's exact original-source
    /// set. Source custody stays in runtime leases and follows outgoing runtime tails.
    pub fn try_from_prepared_with_device_resources(
        prepared_revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<Self, crate::SessionPlaybackError> {
        let runtime =
            SessionPlayback::new_with_device_resources(Arc::clone(&prepared_revision), resources)?;
        Ok(Self::from_parts(
            prepared_revision,
            Some(Box::new(runtime)),
            None,
        ))
    }

    /// Prepare an unused interactive candidate retaining a launched section loop.
    /// This performs no seek or replay; the ordinary callback handoff owns clock/state transfer.
    pub fn try_from_prepared_section_candidate(
        prepared_revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        region: hex_project::LoopRegion,
    ) -> Result<Self, crate::SessionPlaybackError> {
        let runtime = SessionPlayback::new_section_candidate(
            Arc::clone(&prepared_revision),
            resources,
            region,
        )?;
        Ok(Self::from_parts(
            prepared_revision,
            Some(Box::new(runtime)),
            None,
        ))
    }

    /// Install a completed control-prepared Arrangement preroll without
    /// reconstructing or seeking the runtime. The runtime's exact prepared
    /// revision, clocks and play state are retained as-is. This is still the
    /// linear Arrangement-only policy: Session route actions and live native
    /// promotion are not supported by this constructor.
    pub fn from_arrangement_preroll(
        runtime: SessionPlayback,
    ) -> Result<Self, crate::ArrangementPrerollError> {
        if !runtime.is_linear_arrangement_export() {
            return Err(crate::ArrangementPrerollError::CandidatePositionMismatch);
        }
        Ok(Self::from_prerolled_session_runtime(runtime))
    }

    /// Wrap an interactive Session runtime without reconstructing, seeking, or
    /// changing its route policy. The caller must supply a runtime prepared by
    /// `prepare_interactive_arrangement_preroll_from_revision` and perform its
    /// own current-project/route admission checks; this wrapper does not prove
    /// the runtime's target frame or that it is ready for live publication.
    /// The wrapped runtime remains Session-capable and can accept route
    /// commands or serve as the predecessor for an ordinary graph-handoff
    /// candidate.
    pub fn from_interactive_arrangement_preroll(
        runtime: SessionPlayback,
    ) -> Result<Self, crate::ArrangementPrerollError> {
        if runtime.is_linear_arrangement_export() {
            return Err(crate::ArrangementPrerollError::CandidatePositionMismatch);
        }
        Ok(Self::from_prerolled_session_runtime(runtime))
    }

    fn from_prerolled_session_runtime(runtime: SessionPlayback) -> Self {
        let prepared_revision = Arc::clone(runtime.prepared_revision());
        let project = Arc::clone(prepared_revision.arrangement());
        let metronome = (!runtime.is_linear_arrangement_export())
            .then(|| {
                Metronome::prepare(project.sample_rate(), project.main_latency_frames())
                    .ok()
                    .map(Box::new)
            })
            .flatten();
        let position = runtime.arrangement_frame();
        let performance_frame = runtime.performance_frame();
        let playing = runtime.playing();
        Self {
            metronome,
            tuning_audition: None,
            project,
            prepared_revision: Some(prepared_revision),
            resident_pcm_publication: None,
            keyboard_selection: false,
            runtime: PlaybackRuntime::Session(Box::new(runtime)),
            position,
            performance_frame,
            performance_clock_exhausted: false,
            transport_fade: Box::default(),
            playing,
        }
    }

    /// Retain a prepared revision whose Session runtime could not be admitted.
    /// Rendering, handoff, and Session actions fail explicitly with `error`.
    pub fn from_prepared_with_session_unavailable(
        prepared_revision: Arc<PreparedRevision>,
        error: crate::SessionPlaybackError,
    ) -> Self {
        Self::from_parts(prepared_revision, None, Some(error))
    }

    pub(super) fn from_parts(
        prepared_revision: Arc<PreparedRevision>,
        session_runtime: Option<Box<SessionPlayback>>,
        session_unavailable: Option<crate::SessionPlaybackError>,
    ) -> Self {
        let project = Arc::clone(prepared_revision.arrangement());
        let metronome = Metronome::prepare(project.sample_rate(), project.main_latency_frames())
            .ok()
            .map(Box::new);
        let runtime = match session_runtime {
            Some(session) => PlaybackRuntime::Session(session),
            None => PlaybackRuntime::Unavailable(
                session_unavailable.unwrap_or(crate::SessionPlaybackError::InvalidCommand),
            ),
        };
        Self {
            metronome,
            tuning_audition: None,
            project,
            prepared_revision: Some(prepared_revision),
            resident_pcm_publication: None,
            keyboard_selection: false,
            runtime,
            position: 0,
            performance_frame: 0,
            performance_clock_exhausted: false,
            transport_fade: Box::default(),
            playing: false,
        }
    }
}
