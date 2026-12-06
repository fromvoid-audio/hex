//! SessionPlayback constructors, runtime allowance policies, and control-side storage preallocation.
use super::*;

mod build;

impl SessionPlayback {
    pub fn new(revision: Arc<PreparedRevision>) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, false, None)
    }

    /// Prepare the shared renderer for finite, linear Arrangement export.
    /// Session route actions are refused, Session-only tempo/loop inventory
    /// does not affect this owner, and the authored Arrangement tempo map is
    /// used without transport-loop wrapping. Authored Arrangement MIDI source
    /// loops use the bounded Arrangement scheduler. Seek destinations that
    /// require mutable note chase must be reached through causal preroll.
    /// Graphs without compiled Arrangement instruments omit unused analytic
    /// release/suppression banks; their immutable routing cannot create voices.
    pub fn new_linear_arrangement_export(
        revision: Arc<PreparedRevision>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, true, None)
    }

    /// Construct finite linear Arrangement export with the exact set used by the ordinary
    /// registered compiler. Each mutable runtime owns its scoped lease; no live monitor inputs
    /// are attached. The caller separately admits/pins source/configuration/factory custody.
    /// Runtime construction and actual retained runtime bytes share the existing export ceiling.
    /// This is a thin entry: the owning constructor performs both checks around its single
    /// construction, avoiding additional large debug Result temporaries for synchronous callers.
    pub fn new_linear_arrangement_export_with_device_resources(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy(revision, true, Some(resources))
    }

    /// Prepare linear export with independently owned foreign processors.
    /// The caller must supply those processors for every render, including
    /// preroll and latency drain. The output owner bounds the export window;
    /// the shorter source-bounce frame limit does not apply here.
    pub fn new_linear_arrangement_export_with_foreign(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_render_policy(
            revision,
            RenderConstruction::LinearForeignExport,
            resources,
            None,
        )
    }

    /// Private-control export capability: the graph contains only scalar sampler
    /// coefficients. Every block must borrow this exact sealed source sidecar.
    /// This closed owner accepts only Play, Stop and frame-zero Seek, never
    /// interactive publication or Console routing. It therefore omits analytic
    /// release and occurrence-suppression banks; ordinary playback retains them.
    pub fn new_control_sampler_export(
        revision: Arc<PreparedRevision>,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.resource_scope != Some(sources.id()) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export source scope differs",
            ));
        }
        let allowance = Self::control_sampler_export_runtime_allowance(&revision, sources)?;
        let playback = Self::new_with_policy_scoped(revision, true, None)?;
        if playback
            .accounted_runtime_storage_bytes()
            .is_none_or(|n| n > allowance)
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export runtime exceeds its checked allowance",
            ));
        }
        Ok(playback)
    }
    pub fn control_sampler_export_runtime_allowance(
        revision: &PreparedRevision,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<usize, SessionPlaybackError> {
        if revision.resource_scope != Some(sources.id()) {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler export source scope differs",
            ));
        }
        Self::linear_export_runtime_allowance(revision)
    }
    /// Base runtime/scratch allowance for interactive playback and ordinary
    /// preroll. Includes full release/handoff banks even when linear export of
    /// this revision can omit them. Input owners and CURRENT's keyboard pool
    /// add their separately checked storage to this base.
    pub fn interactive_runtime_allowance(
        revision: &PreparedRevision,
    ) -> Result<usize, SessionPlaybackError> {
        Self::runtime_allowance_for(revision, RenderConstruction::Interactive)
    }
    /// Runtime/scratch allowance only for a fresh linear or finite-bounce owner.
    /// It cannot fund interactive construction, Console routing or inheritance.
    pub fn linear_export_runtime_allowance(
        revision: &PreparedRevision,
    ) -> Result<usize, SessionPlaybackError> {
        Self::runtime_allowance_for(revision, RenderConstruction::LinearExport)
    }
    pub(super) fn runtime_allowance_for(
        revision: &PreparedRevision,
        policy: RenderConstruction,
    ) -> Result<usize, SessionPlaybackError> {
        let bytes = match policy {
            RenderConstruction::Interactive => {
                preroll::arrangement_runtime_storage_preflight_bytes(revision)
            }
            RenderConstruction::BorrowedPauseSources => {
                preroll::paused_source_runtime_storage_preflight_bytes(revision)
            }
            RenderConstruction::LinearExport
            | RenderConstruction::LinearForeignExport
            | RenderConstruction::FiniteBounce
            | RenderConstruction::FiniteForeignBounce => {
                preroll::linear_export_runtime_storage_preflight_bytes(revision)
            }
        };
        bytes
            .filter(|n| *n <= MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
            .ok_or(SessionPlaybackError::MutableInstrumentDiagnostic(
                match policy {
                    RenderConstruction::Interactive => {
                        "interactive runtime exceeds its independent runtime limit"
                    }
                    RenderConstruction::BorrowedPauseSources => {
                        "paused source monitor exceeds its independent runtime limit"
                    }
                    _ => "sampler export runtime exceeds its independent runtime limit",
                },
            ))
    }
    /// Linear owners cannot admit Console commands or predecessor history.
    /// Private CURRENT contains only mutable samplers; an Arrangement without
    /// any compiled generator also cannot create analytic release obligations.
    /// Nonreceivers cannot generate source audio. An unbound authoring bank
    /// is harmless only when its compiled spans are empty.
    /// Keep quote and allocation on the same rule. Interactive and other MIDI
    /// render classes retain their full release and suppression banks.
    pub(super) fn release_capacity_for(revision: &PreparedRevision, linear_export: bool) -> usize {
        if linear_export
            && (revision.requires_control_sampler_sources()
                || revision.arrangement().tracks().iter().all(|track| {
                    !track.receives_source_audio()
                        || (!track.has_mutable_instrument()
                            && track.instrument.as_ref().is_none_or(|bank| {
                                !track.instrument_slot_enabled() && bank.spans.is_empty()
                            }))
                }))
        {
            0
        } else {
            SESSION_RELEASE_CAPACITY
        }
    }
    pub(super) fn new_with_policy(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_policy_scoped(revision, linear_arrangement_export, resources)
    }
    /// Construct ordinary mixed playback with the exact resource set used by its compiler.
    /// Leases are allocated on control and then owned by each actual mutable runtime.
    pub fn new_with_device_resources(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.resource_scope.is_some() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "private sampler scope is not an ordinary resource set",
            ));
        }
        Self::new_with_policy_scoped(revision, false, Some(resources))
    }

    /// Construct an unused interactive candidate with an existing launched loop.
    /// Control owns construction/admission; callback inheritance supplies its actual clock.
    pub(crate) fn new_section_candidate(
        revision: Arc<PreparedRevision>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
        region: hex_project::LoopRegion,
    ) -> Result<Self, SessionPlaybackError> {
        Self::section_runtime_allowance(&revision, region)?;
        Self::new_with_policy_and_loop(revision, false, Some(resources), Some(region))
    }

    pub(super) fn new_with_policy_scoped(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_policy_scoped_and_loop(revision, linear_arrangement_export, resources, None)
    }

    pub(super) fn new_with_policy_and_loop(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_policy_scoped_and_loop(
            revision,
            linear_arrangement_export,
            resources,
            transient_loop,
        )
    }

    /// Construct an offline finite source bounce. Source-loop occurrences use
    /// the same bounded query/render path as Arrangement playback. Transport
    /// wrapping and Session commands remain disabled, as in linear export.
    /// The exporter owns the declared output window and finite publication;
    /// this constructor admits its size before any runtime allocation.
    pub fn new_finite_arrangement_bounce(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_finite_bounce(
            revision,
            resources,
            frames,
            RenderConstruction::FiniteBounce,
        )
    }

    /// Finite bounce whose caller supplies independently prepared foreign
    /// processors for every render, including preroll and latency drain.
    /// The processors receive authored automation on the Arrangement clock.
    pub fn new_finite_arrangement_bounce_with_foreign(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_finite_bounce(
            revision,
            resources,
            frames,
            RenderConstruction::FiniteForeignBounce,
        )
    }

    pub(super) fn new_finite_bounce(
        revision: Arc<PreparedRevision>,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        frames: u64,
        policy: RenderConstruction,
    ) -> Result<Self, SessionPlaybackError> {
        if frames == 0 || frames > MAX_FINITE_BOUNCE_FRAMES {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "source bounce exceeds its finite frame limit",
            ));
        }
        if revision.requires_control_sampler_sources() {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler requires private offline export resources",
            ));
        }
        Self::new_with_render_policy(revision, policy, resources, None)
    }

    pub(super) fn new_with_policy_scoped_and_loop(
        revision: Arc<PreparedRevision>,
        linear_arrangement_export: bool,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy(
            revision,
            if linear_arrangement_export {
                RenderConstruction::LinearExport
            } else {
                RenderConstruction::Interactive
            },
            resources,
            transient_loop,
        )
    }

    pub(super) fn new_with_render_policy(
        revision: Arc<PreparedRevision>,
        policy: RenderConstruction,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
        transient_loop: Option<hex_project::LoopRegion>,
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy_and_source_effects(
            revision,
            policy,
            resources,
            transient_loop,
            None,
            &[],
        )
    }

    #[cfg(test)]
    pub(crate) fn test_with_source_effects(
        revision: Arc<PreparedRevision>,
        recipes: &[crate::source_effect_stage::PreparedSourceEffects],
    ) -> Result<Self, SessionPlaybackError> {
        Self::new_with_render_policy_and_source_effects(
            revision,
            RenderConstruction::Interactive,
            None,
            None,
            Some(recipes),
            &[],
        )
    }
}
