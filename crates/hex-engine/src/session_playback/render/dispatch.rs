//! Render-path predicates, metered/live dispatch wrappers, and active-route orchestration.

use super::*;

/// Borrowed host callbacks and wave executor shared across render dispatch layers.
pub(super) struct RenderHost<'o, 'ob, 'c, 'f, 'w> {
    pub(super) observer: Option<&'o mut crate::NodeSignalObserver<'ob>>,
    pub(super) capture: Option<&'c mut (dyn CaptureSink + 'c)>,
    pub(super) foreign: &'f mut (dyn hex_lattice::foreign::ForeignProcessors + 'f),
    pub(super) wave: Option<&'w mut (dyn crate::wave_executor::WaveExecutor + 'w)>,
}

impl SessionPlayback {
    /// An edit at the stopped origin may have retained an original bus/Main
    /// endpoint. Drain its actual zero-input tail before it can return. A
    /// paused transport away from the origin retains its existing freeze;
    /// explicit Stop has already reset the tail bank in the command owner.
    pub(super) fn stopped_edit_tails(&self) -> bool {
        self.clocks.performance_frame == 0
            && self.clocks.arrangement_frame == 0
            && self
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active)
    }

    /// Whether `render` skips every device chain: the transport is not
    /// playing and no source monitoring, keyboard, sampler console or
    /// stopped-edit tail or private PCM input history feeds them. The output
    /// is then silent and committed chain state stays frozen, so live device
    /// transitions cannot drain by rendering (Pulse #4558).
    pub(in crate::session_playback) fn renders_no_device_chains(&self) -> bool {
        !self.clocks.playing
            && !self.handoff_policy.monitor_source_releases
            && !self.stopped_input_has_history()
            && self.live_input.computer_keyboard.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && !self.stopped_edit_tails()
            && !self.foreign_arrangement.has_started()
            && !self.foreign_arrangement.has_keyboard()
            && !self.has_pending_processor_midi_releases()
    }

    /// Whether a paused predecessor has no live keyboard, input history, or
    /// stopped-edit tails, allowing a fenced device edit to cut a changed
    /// chain immediately while preserving surviving foreign instrument gates
    /// across paused edits.
    pub(in crate::session_playback) fn paused_fenced_cut_eligible(&self) -> bool {
        !self.clocks.playing
            && !self.stopped_input_has_history()
            && self.live_input.computer_keyboard.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && !self.stopped_edit_tails()
            && !self.foreign_arrangement.has_keyboard()
            && !self.has_pending_processor_midi_releases()
    }

    pub(in crate::session_playback) fn stopped_input_has_history(&self) -> bool {
        self.handoff_policy
            .stopped_input
            .is_some_and(|input| input.rendered)
    }

    /// At Pause, an idle owned graph can leave its latency buffers for the
    /// next Play. Fixed buffering can hold upcoming Arrangement PCM even
    /// where the processor declares no residual tail. Keep the existing
    /// monitor path for live input, releases, residual tails and foreign
    /// sources. The stopped origin retains its existing handoff policy.
    pub(in crate::session_playback) fn can_freeze_idle_latency_history(&self) -> bool {
        (self.clocks.performance_frame != 0 || self.clocks.arrangement_frame != 0)
            && !self.stopped_input_has_history()
            && self.revision.arrangement().main_latency_frames() != 0
            && self.live_input.computer_keyboard.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && self.foreign_arrangement.is_empty()
            && !self.has_pending_processor_midi_releases()
            && !self.has_analytic_release_output()
            && !self.source_effects.has_monitor_tail()
            && self
                .mutable_instruments
                .iter()
                .flatten()
                .all(|runtime| runtime.committed_is_quiescent())
            && self.tails.groups.iter().all(Option::is_none)
            && self.tails.mutable_instruments.iter().all(Option::is_none)
            && self
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .all(|tail| !tail.output_active)
            && self
                .device_chains
                .iter()
                .chain(&self.return_chains)
                .chain(std::iter::once(&self.main_chain))
                .all(|chain| {
                    let range = 0..chain.len();
                    chain.foreign_bindings().next().is_none()
                        && (chain.output_tail_for_range(range.clone())
                            == Some(hex_lattice::OutputTail::Finite { max_tail_frames: 0 })
                            || chain.committed_range_is_quiescent(range))
                })
    }

    /// Render a complete block transactionally. A refusal after any chunk
    /// silences the requested block and leaves committed route/clock state as-is.
    pub(super) fn render_internal<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        capture: Option<&mut dyn CaptureSink>,
        sources: Option<crate::native_device_resources::SamplerSourcesRef<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_internal_with_foreign(
            output,
            pages,
            observer,
            capture,
            sources,
            &mut hex_lattice::foreign::RefuseForeign,
        )
    }

    pub(crate) fn render_internal_without_live_audio<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn CaptureSink);
        self.render_internal_with_foreign(output, pages, observer, capture, None, foreign)
    }

    pub(super) fn render_internal_with_foreign<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        capture: Option<&mut dyn CaptureSink>,
        sources: Option<crate::native_device_resources::SamplerSourcesRef<'_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.render_internal_with_live_audio(
            output,
            pages,
            RenderHost {
                observer,
                capture,
                foreign,
                wave: None,
            },
            RenderBlockInputs {
                sources,
                live_audio: None,
                pending_monitor_pcm: false,
            },
        )
    }

    pub(super) fn render_internal_with_foreign_and_wave<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: RenderHost<'_, '_, '_, '_, '_>,
        sources: Option<crate::native_device_resources::SamplerSourcesRef<'_>>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_internal_with_live_audio(
            output,
            pages,
            host,
            RenderBlockInputs {
                sources,
                live_audio: None,
                pending_monitor_pcm: false,
            },
        )
    }

    pub(super) fn render_internal_with_live_audio<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: RenderHost<'_, '_, '_, '_, '_>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        // The runtime keeps this revision throughout rendering. Acquire one
        // handle at block entry and borrow `&PreparedRevision` down the entire
        // render pipeline instead of cloning/dropping `Arc` at every stage.
        let revision = Arc::clone(&self.revision);
        let mut authored;
        let RenderHost {
            observer,
            capture,
            foreign,
            wave,
        } = host;
        let foreign = if !revision.foreign_automation.is_empty() {
            authored = crate::foreign_automation::WithPrograms {
                programs: &revision.foreign_automation,
                inner: foreign,
            };
            &mut authored as &mut dyn hex_lattice::foreign::ForeignProcessors
        } else {
            foreign
        };
        let host = RenderHost {
            observer,
            capture,
            foreign,
            wave,
        };
        match pages {
            Some(pages) => {
                // Lend the per-voice miss-fade table to the page view for this render
                // (`crate::stream_miss_fade`); it is a plain array, so nothing allocates.
                let mut fades = self.aux_routers.stream_miss_fades;
                let mut faded = crate::stream_miss_fade::MissFadedPages {
                    pages,
                    fades: &mut fades,
                };
                let result =
                    self.render_internal_metered(&revision, output, Some(&mut faded), host, inputs);
                self.aux_routers.stream_miss_fades = fades;
                result
            }
            None => self.render_internal_metered::<P>(&revision, output, None, host, inputs),
        }
    }

    pub(super) fn render_internal_metered<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: RenderHost<'_, '_, '_, '_, '_>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let RenderHost {
            observer,
            capture,
            foreign,
            wave,
        } = host;
        self.telemetry.render_work.begin(
            revision,
            self.telemetry.device_metering && self.clocks.playing,
            &mut self.mutable_instruments,
            &mut self.device_chains,
        );
        let result = if self.telemetry.device_metering {
            let mut cells = std::mem::take(&mut self.telemetry.meter_cells);
            let mut meter =
                super::super::meter_capture::MeterCapture::new(revision, &mut cells, capture);
            let result = self.render_on_active_route(
                revision,
                output,
                pages,
                RenderHost {
                    observer,
                    capture: Some(&mut meter),
                    foreign,
                    wave,
                },
                inputs,
            );
            if result.is_err() {
                meter.invalidate();
            }
            self.telemetry.meter_cells = cells;
            result
        } else {
            self.render_on_active_route(
                revision,
                output,
                pages,
                RenderHost {
                    observer,
                    capture,
                    foreign,
                    wave,
                },
                inputs,
            )
        };
        self.telemetry.render_work.publish(
            revision,
            output.len(),
            result.is_ok(),
            &mut self.mutable_instruments,
            &mut self.device_chains,
        );
        if result.is_err() {
            foreign.reject_callback();
            output.fill([0.0; 2]);
        }
        result
    }

    /// Render only the loaned source and its private downstream history. The
    /// normal meter and capture transactions still belong to the caller.
    pub(in crate::session_playback) fn render_resident_source_block(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        capture: Option<&mut dyn CaptureSink>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        self.handoff_policy.monitor_source_releases = true;
        let pending_monitor_pcm = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| !runtime.delays.pcm_history_is_silent());
        let revision = Arc::clone(&self.revision);
        self.render_internal_borrowed_with_revision::<dyn MediaPages>(
            &revision,
            output,
            None,
            RenderHost {
                observer,
                capture,
                foreign,
                wave: None,
            },
            RenderBlockInputs {
                sources: None,
                live_audio: None,
                pending_monitor_pcm,
            },
        )
    }

    pub(in crate::session_playback) fn permits_resident_pause_source_monitor(&self) -> bool {
        !self.clocks.playing
            && !self.handoff_policy.linear_arrangement_export
            && (self.clocks.performance_frame != 0 || self.clocks.arrangement_frame != 0)
            && self.clocks.anchor.is_none()
            && self.handoff_policy.transient_loop.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && self
                .mutable_instruments
                .iter()
                .flatten()
                .all(MutableInstrumentTrackRuntime::is_source_owner)
            && !self.midi_capture_active()
            && self.tails.groups.iter().all(Option::is_none)
            && self.tails.mutable_instruments.iter().all(Option::is_none)
            && self.route_state.releases.iter().all(|release| {
                release.location.tail_group().is_none()
                    && release.location.track_index() < self.route_state.routes.len()
            })
            && !self.stopped_edit_tails()
    }

    pub(super) fn render_on_active_route<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        pages: Option<&mut P>,
        host: RenderHost<'_, '_, '_, '_, '_>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let RenderHost {
            observer,
            capture,
            foreign,
            wave,
        } = host;
        if !self.monitoring_ringing_effects()
            && self.live_input.defer_paused_source_monitor
            && !self.clocks.playing
            && (self.clocks.performance_frame != 0 || self.clocks.arrangement_frame != 0)
            && inputs.live_audio.is_none()
        {
            // Includes the suffix of a callback that just completed a Pause
            // fade. Never spend original graph history while the host waits
            // for private effects or after their activation is refused.
            output.fill([0.0; 2]);
            if let Some(capture) = capture {
                capture.commit(output.len());
            }
            return Ok(());
        }
        if !output.is_empty()
            && !self.monitoring_ringing_effects()
            && let Some(mut monitor) = self.live_input.paused_source_monitor.take()
        {
            if inputs.live_audio.is_none() && self.permits_resident_pause_source_monitor() {
                let result = monitor.render_resident(self, output, observer, capture, foreign);
                self.live_input.paused_source_monitor = Some(monitor);
                return result;
            }
            monitor.end_resident_interval();
            self.live_input.paused_source_monitor = Some(monitor);
        }
        self.render_internal_borrowed_with_revision(
            revision,
            output,
            pages,
            RenderHost {
                observer,
                capture,
                foreign,
                wave,
            },
            inputs,
        )
    }

    /// Recompute the exclusive upper bound on populated detached tail slots.
    /// Called on handoff commit (the only production path that installs detached
    /// tails) so `render_internal_borrowed` can shrink monotonically without
    /// scanning all 256 tail slots (192 KiB) on every render block.
    pub(in crate::session_playback) fn refresh_detached_tail_group_limit(&mut self) {
        self.tails.group_limit = self
            .tails
            .groups
            .iter()
            .zip(&self.tails.mutable_instruments)
            .zip(&self.tails.output_active)
            .rposition(|((chain, instrument), active)| {
                chain.is_some() || instrument.is_some() || *active
            })
            .map_or(0, |index| index + 1);
    }
}
