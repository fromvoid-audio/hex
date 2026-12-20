//! Paused track/source live monitoring and drain paths on [`Playback`].
use super::*;

impl Playback {
    /// Render a separately prepared paused monitor without mutating the
    /// installed Arrangement or terminating an in-flight transport fade.
    pub fn render_with_paused_track_monitor(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        self.render_with_paused_track_monitor_and_tap(monitor, input, output, None)
    }

    /// Render a separately prepared paused monitor with an optional project output tap.
    pub fn render_with_paused_track_monitor_and_tap(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), Invalid> {
        monitor
            .render_with_foreign(
                self.paused_monitor_runtime(output)?,
                input,
                output,
                project,
                &mut hex_lattice::foreign::RefuseForeign,
            )
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Render an independent keyboard audition over a settled paused graph.
    pub fn render_paused_keyboard_monitor(
        &self,
        monitor: &mut crate::PausedKeyboardMonitor,
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        monitor
            .render(self.paused_monitor_runtime(output)?, output)
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Advance only the paused monitor's retained audio after input removal.
    /// `false` means this was the final block, which can still contain output.
    pub fn drain_paused_track_monitor(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        output: &mut [Frame],
    ) -> Result<bool, Invalid> {
        self.drain_paused_track_monitor_and_tap(monitor, output, None)
    }

    /// Advance only the paused monitor's retained audio with an optional project output tap.
    pub fn drain_paused_track_monitor_and_tap(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        output: &mut [Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<bool, Invalid> {
        monitor
            .drain_with_foreign(
                self.paused_monitor_runtime(output)?,
                output,
                project,
                &mut hex_lattice::foreign::RefuseForeign,
            )
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Whether installing this candidate must wait for the audible private
    /// PCM predecessor's bounded device transition to finish.
    pub fn paused_track_monitor_blocks_replacement(
        &self,
        monitor: &crate::PausedTrackMonitor,
    ) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| monitor.blocks_graph_replacement(runtime))
    }

    /// Render the paused graph through its separately admitted foreign effect
    /// endpoints. The supplied callback view must belong to the monitor and
    /// preserve the host's ordinary final-format acceptance frontier.
    pub fn render_paused_track_monitor_with_foreign(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        self.render_paused_track_monitor_with_foreign_and_tap(monitor, input, output, None, foreign)
    }

    /// Render the paused graph through foreign effect endpoints with an optional project tap.
    pub fn render_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        monitor
            .render_with_foreign(
                self.paused_monitor_runtime(output)?,
                input,
                output,
                project,
                foreign,
            )
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Render loaned resident notes through the private downstream graph.
    /// The host must route instrument calls to the original worker, effect
    /// calls to the monitor's exact workers, and accept staging only after
    /// final output conversion. On error it retires the monitor on control.
    /// Resume, Stop, seek (even to the same frame), and source replacement
    /// end this activation and require fresh ownership before rendering again.
    pub fn render_paused_source_monitor_with_foreign(
        &mut self,
        monitor: &mut crate::PausedSourceMonitor,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        self.render_paused_source_monitor_with_foreign_and_tap(
            monitor, output, observer, None, foreign,
        )
    }

    /// Render loaned resident notes through the private downstream graph with an optional project tap.
    pub fn render_paused_source_monitor_with_foreign_and_tap(
        &mut self,
        monitor: &mut crate::PausedSourceMonitor,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), Invalid> {
        let settled = self.pending_transport_fade().is_none();
        let result = match self.runtime.session_mut() {
            Some(runtime) if settled => monitor
                .render(runtime, output, observer, project, foreign)
                .map_err(|error| Invalid(error.diagnostic_message())),
            _ => Err(Invalid(
                "paused source monitoring requires a settled session runtime",
            )),
        };
        if result.is_err() {
            foreign.reject_callback();
            output.fill([0.0; 2]);
        } else {
            self.reset_metronome();
            self.mix_tuning_audition(output);
        }
        result
    }

    /// Keep a hosted resident graph on its original endpoints while a user
    /// pause drains effects. Private note monitors have independent history.
    pub fn monitoring_ringing_effects(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(crate::SessionPlayback::monitoring_ringing_effects)
    }

    /// Opt this resident graph into the output-owned paused source route.
    /// Ordinary pause blocks (including the suffix of a transport fade) hold
    /// the Arrangement until a private monitor can render the loaned notes.
    /// Call before publishing the graph on control.
    pub fn defer_hosted_paused_source_monitor_on_control(&mut self) -> bool {
        if self
            .prepared_revision
            .as_deref()
            .is_some_and(crate::PausedSourceMonitor::supports_revision_on_control)
            && let Some(runtime) = self.runtime.session_mut()
        {
            runtime.live_input.defer_paused_source_monitor = true;
            return true;
        }
        false
    }

    /// Continue the same monitor callback with zero input. The final block
    /// can contain audio even when the engine reports no remaining tail.
    pub fn drain_paused_track_monitor_with_foreign(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        output: &mut [Frame],
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<bool, Invalid> {
        self.drain_paused_track_monitor_with_foreign_and_tap(monitor, output, None, foreign)
    }

    /// Continue the same monitor callback with zero input and an optional project tap.
    pub fn drain_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        output: &mut [Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<bool, Invalid> {
        monitor
            .drain_with_foreign(
                self.paused_monitor_runtime(output)?,
                output,
                project,
                foreign,
            )
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    pub(super) fn paused_monitor_runtime(
        &self,
        output: &mut [Frame],
    ) -> Result<&SessionPlayback, Invalid> {
        if let Some(runtime) = self.runtime.session()
            && self.pending_transport_fade().is_none()
        {
            return Ok(runtime);
        }
        output.fill([0.0; 2]);
        Err(Invalid(
            "paused track monitoring requires a settled session runtime",
        ))
    }
}
