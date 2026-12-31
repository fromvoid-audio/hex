//! Adaptive cadence for the editor's control poll (`EditorView::tick`).
//!
//! The poll runs every 16 ms while anything is active: playback (actual or
//! requested), a pending edit or worker request, queued or unacknowledged
//! transport commands, recording, a held pointer, or a tick that changed
//! visible state (meters, playhead, worker ACKs, autoscroll). After
//! [`QUIET_TICKS_BEFORE_IDLE`] consecutive quiet ticks it backs off to
//! [`IDLE_INTERVAL`].
//!
//! Every producer of poll work calls [`EditorView::wake_poll`]: keyboard input
//! (window keystroke interceptor), pointer presses (root capture listener),
//! request admission (`enqueue_request`), every worker submission
//! (`worker_submitted`) and every transport entry point (play/stop/seek,
//! metronome, session launch, prepared seek). A wake interrupts the sleeping
//! idle timer: the next tick runs at once, without the idle delay, and the 16 ms
//! cadence resumes. As a last line of defence, rendering wakes the poll when it
//! finds busy work while idle, so a producer that only notifies is still caught.
//!
//! `hex-session::service` registers a wake callback targeting [`PollSignal::wake`]
//! whenever the worker enqueues an `Event` or status observation, and the poll
//! loop awaits [`WakeOrTimer`] across both [`ACTIVE_INTERVAL`] and [`IDLE_INTERVAL`].
//! Solicited edit ACKs and worker status updates therefore wake the editor
//! immediately without waiting for the 16 ms active timer floor. Other
//! non-service background notices (audio device loss/recovery, update checks,
//! controller-port changes, hardware held-note display) remain bounded by
//! [`IDLE_INTERVAL`] (100 ms) while idle. Read-only parameter queries use
//! their panel's pending read instead of the mutation counter, so they cannot
//! block editor gestures or add a pending-edit status badge. Live notes, monitoring and audio
//! rendering do not depend on this poll.
use super::EditorView;
use gpui::{Context, Task, Window};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

/// Poll interval while anything is active.
pub(super) const ACTIVE_INTERVAL: Duration = Duration::from_millis(16);
/// Poll interval once the editor is stopped and quiet.
pub(super) const IDLE_INTERVAL: Duration = Duration::from_millis(100);
/// Quiet active ticks (about half a second) before backing off.
pub(super) const QUIET_TICKS_BEFORE_IDLE: u32 = 30;
/// Shortest time between live display updates. Three quarters of a 60 Hz frame:
/// a 60 Hz screen updates on every refresh and a 120 Hz screen on every second
/// one, with room for refresh callbacks that arrive early or late.
const LIVE_UPDATE_INTERVAL: Duration = Duration::from_micros(12_500);
/// A playhead that would move this many pixels updates without that wait.
const FAST_PLAYHEAD_STEP: f32 = 2.0;
/// Without a refresh callback for this long, for example while the window is
/// hidden, the control poll updates the live displays itself.
const REFRESH_CALLBACK_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct PollCadence {
    quiet_ticks: u32,
    /// Total poll wakeups, for idle-cost regression tests and diagnostics.
    wakeups: u64,
    signal: PollSignal,
    /// The running poll loop; dropping it cancels the pending timer.
    _task: Option<Task<()>>,
    /// Whether a display-vsync visual pump (`window.on_next_frame`) is currently
    /// armed to synchronize live playback meters, playhead, waveform, and spectra
    /// with the native display refresh rate (60 / 120 Hz ProMotion).
    vsync_pump_armed: bool,
    vsync_quiet_frames: u32,
    last_refresh: Option<Instant>,
    live_updates: LiveUpdatePacer,
    /// The poll advanced the edit cursor's pulse for the next live update.
    pub(super) edit_cursor_pulse_pending: bool,
}

/// Window positions of the Arrangement, Piano Roll and audio clip playheads.
pub(super) type PlayheadPositions = [Option<f32>; 3];

/// Decides which display refreshes update the live playback displays.
#[derive(Default)]
struct LiveUpdatePacer {
    last: Option<(Instant, PlayheadPositions)>,
    /// Speed of the fastest visible playhead, in pixels per second.
    playhead_speed: f32,
}

impl LiveUpdatePacer {
    fn due(&self, now: Instant) -> bool {
        let Some((last, _)) = self.last else {
            return true;
        };
        let elapsed = now.saturating_duration_since(last);
        elapsed >= LIVE_UPDATE_INTERVAL
            || self.playhead_speed * elapsed.as_secs_f32() >= FAST_PLAYHEAD_STEP
    }

    fn updated(&mut self, now: Instant, playheads: PlayheadPositions) {
        if let Some((last, previous)) = self.last.replace((now, playheads)) {
            let elapsed = now.saturating_duration_since(last).as_secs_f32();
            let step = previous
                .into_iter()
                .zip(playheads)
                .filter_map(|(from, to)| Some((to? - from?).abs()))
                .fold(0.0, f32::max);
            self.playhead_speed = if elapsed > 0.0 { step / elapsed } else { 0.0 };
        }
    }
}

/// One-bit wake latch shared by the editor and its poll loop.
///
/// UI-thread only in practice; the atomic flag and short waker mutex never
/// touch the audio callback.
#[derive(Clone, Default)]
struct PollSignal(Arc<SignalState>);

#[derive(Default)]
struct SignalState {
    woken: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl PollSignal {
    fn wake(&self) {
        self.0.woken.store(true, Ordering::Release);
        let waker = self
            .0
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn take(&self) -> bool {
        self.0.woken.swap(false, Ordering::AcqRel)
    }
}

/// Resolves when the timer fires or the signal is woken, whichever is first.
struct WakeOrTimer<'a> {
    signal: &'a PollSignal,
    timer: Task<()>,
}

impl Future for WakeOrTimer<'_> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<()> {
        if self.signal.take() {
            return Poll::Ready(());
        }
        *self
            .signal
            .0
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
        // A wake between the first check and registering the waker.
        if self.signal.take() {
            return Poll::Ready(());
        }
        Pin::new(&mut self.timer).poll(cx)
    }
}

impl PollCadence {
    /// Record one completed tick and choose the delay before the next one.
    fn after_tick(&mut self, changed: bool, busy: bool) -> Duration {
        self.wakeups = self.wakeups.saturating_add(1);
        if changed || busy {
            self.quiet_ticks = 0;
        } else {
            self.quiet_ticks = self.quiet_ticks.saturating_add(1);
        }
        if self.idle() {
            IDLE_INTERVAL
        } else {
            ACTIVE_INTERVAL
        }
    }

    fn idle(&self) -> bool {
        self.quiet_ticks >= QUIET_TICKS_BEFORE_IDLE
    }

    /// Control-side wake hook for `hex-session::service::Service::set_wake_callback`.
    pub(super) fn wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let signal = self.signal.clone();
        Arc::new(move || signal.wake())
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn wakeups(&self) -> u64 {
        self.wakeups
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn is_idle(&self) -> bool {
        self.idle()
    }
}

impl EditorView {
    /// Spawn the poll loop at the active cadence; the owner stores the cadence.
    pub(super) fn spawn_poll(window: &Window, cx: &mut Context<Self>) -> PollCadence {
        let signal = PollSignal::default();
        let loop_signal = signal.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut interval = ACTIVE_INTERVAL;
            loop {
                let timer = cx.background_executor().timer(interval);
                WakeOrTimer {
                    signal: &loop_signal,
                    timer,
                }
                .await;
                match this.update_in(cx, |view, window, cx| view.poll_tick(window, cx)) {
                    Ok(next) => interval = next,
                    // The editor or its window is gone.
                    Err(_) => break,
                }
            }
        });
        PollCadence {
            signal,
            _task: Some(task),
            ..PollCadence::default()
        }
    }

    /// Poll work was produced: leave idle at once, or reset the quiet count.
    pub(super) fn wake_poll(&mut self) {
        let idle = self.diagnostics.poll_cadence.idle();
        self.diagnostics.poll_cadence.quiet_ticks = 0;
        if idle {
            self.diagnostics.poll_cadence.signal.wake();
        }
    }

    /// Rendering found busy work while idle (a producer that only notified).
    pub(super) fn wake_poll_if_busy(&mut self) {
        if self.diagnostics.poll_cadence.idle() && self.poll_busy() {
            self.wake_poll();
        }
    }

    /// One request was submitted to the project worker.
    pub(super) fn worker_submitted(&mut self) {
        self.worker_requests_pending = self.worker_requests_pending.saturating_add(1);
        self.wake_poll();
    }

    pub(super) fn poll_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Duration {
        // Clear any pending wake latch before draining service events so an event
        // enqueued during or after this tick still wakes the next WakeOrTimer wait.
        self.diagnostics.poll_cadence.signal.take();
        crate::diagnostics::record_redraws(cx, window.draw_stats(), Instant::now());
        let overrange_changed = self
            .timeline_caches
            .waveform_geometry_cache
            .try_borrow_mut()
            .is_ok_and(|mut cache| cache.poll_overrange());
        if overrange_changed {
            self.timeline_caches.waveform_overrange_epoch = self
                .timeline_caches
                .waveform_overrange_epoch
                .wrapping_add(1);
        }
        let changed = self.drain_console_pads(window) | self.tick(cx) | overrange_changed;
        // Run VST3 parameter reconciliation after draining session events so a
        // completed gesture commit or deferred result dispatches immediately on
        // the same tick instead of waiting for the next poll interval.
        super::device_panel::vst3_parameters::tick(self, cx);
        if changed {
            cx.notify();
        }
        let spectrum_active = self.device_panel.project_spectrum.take_tick_activity();
        let playback_active = self.audio_pub.playback_subviews.take_tick_activity();
        let busy = self.poll_busy() || window.is_pointer_dragging();
        if self.audio_pub.playback_subviews.hosted
            && (self.audio_is_playing() || spectrum_active || playback_active)
        {
            self.diagnostics.poll_cadence.vsync_quiet_frames = 0;
            self.arm_vsync_visual_pump(window, cx);
        }
        self.diagnostics
            .poll_cadence
            .after_tick(changed || spectrum_active || playback_active, busy)
    }

    fn audio_is_playing(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| {
            audio
                .control
                .status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
        })
    }

    /// Whether display refreshes currently update the live playback displays, so
    /// the control poll must leave them alone. Updates from both would draw
    /// extra frames between the paced ones.
    pub(super) fn live_displays_follow_refresh(&self, now: Instant) -> bool {
        let cadence = &self.diagnostics.poll_cadence;
        cadence.vsync_pump_armed
            && self.uses_sibling_playback_overlay()
            && cadence
                .last_refresh
                .is_some_and(|last| now.saturating_duration_since(last) < REFRESH_CALLBACK_TIMEOUT)
    }

    /// Schedule one `CVDisplayLink`-synchronized visual tick before the next
    /// frame draw. Self-disarms when stopped and quiet so idle CPU stays zero.
    fn arm_vsync_visual_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diagnostics.poll_cadence.vsync_pump_armed
            || !self.audio_pub.playback_subviews.hosted
        {
            return;
        }
        self.diagnostics.poll_cadence.vsync_pump_armed = true;
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |view, cx| {
                view.vsync_visual_tick(window, cx);
            });
        });
    }

    /// Lightweight display-vsync visual update for isolated playback surfaces
    /// (multiband waveform, project spectrum, stereo meter, EQ spectra, playhead,
    /// and live level meters). Runs immediately before GPUI draws each vsync frame
    /// so updates stay aligned with the display, without 16 ms timer aliasing or
    /// root `EditorView` re-renders. Every update redraws and composites the
    /// window, so displays faster than 60 Hz skip refreshes unless a playhead
    /// moves fast enough for the difference to show.
    pub(super) fn vsync_visual_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vsync_visual_tick_at(Instant::now(), window, cx);
    }

    pub(super) fn vsync_visual_tick_at(
        &mut self,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cadence = &mut self.diagnostics.poll_cadence;
        cadence.vsync_pump_armed = false;
        cadence.last_refresh = Some(now);
        if !cadence.live_updates.due(now) {
            self.arm_vsync_visual_pump(window, cx);
            return;
        }
        if std::mem::take(&mut cadence.edit_cursor_pulse_pending) {
            self.sync_edit_cursor_subview(cx, true);
        }
        let mut root_changed = false;
        root_changed |= self.tick_project_spectrum(cx);
        root_changed |= self.poll_spectra_for_tick(cx);

        let mut frame_active = false;
        if self.uses_sibling_playback_overlay() && self.audio.is_some() {
            let track_meters_changed = self.tick_track_meters(now);
            root_changed |= crate::editor::device_panel::tick_hovered_meter_isolated(self, cx);
            let frame = self.audio.as_ref().and_then(|audio| {
                audio.control.status().map(|status| {
                    let mut frame = crate::editor::refresh::capture_audio_frame(status);
                    frame.source = audio.control.output_identity().unwrap_or_default();
                    frame
                })
            });
            frame_active =
                track_meters_changed || frame.as_ref().is_some_and(|frame| frame.playing);
            root_changed |=
                self.observe_audio_frame_for_tick(frame, false, track_meters_changed, now, cx);
        }
        let playheads = self.audio_pub.playback_subviews.playhead_positions(cx);
        self.diagnostics
            .poll_cadence
            .live_updates
            .updated(now, playheads);
        if root_changed {
            cx.notify();
        }
        let spectrum_active = self.device_panel.project_spectrum.take_tick_activity();
        let playback_active = self.audio_pub.playback_subviews.take_tick_activity();
        let active = self.audio_is_playing() || frame_active || spectrum_active || playback_active;
        if active {
            self.diagnostics.poll_cadence.vsync_quiet_frames = 0;
            self.arm_vsync_visual_pump(window, cx);
        } else if self.diagnostics.poll_cadence.vsync_quiet_frames < QUIET_TICKS_BEFORE_IDLE {
            self.diagnostics.poll_cadence.vsync_quiet_frames = self
                .diagnostics
                .poll_cadence
                .vsync_quiet_frames
                .saturating_add(1);
            self.arm_vsync_visual_pump(window, cx);
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn vsync_pump_armed(&self) -> bool {
        self.diagnostics.poll_cadence.vsync_pump_armed
    }

    /// Activity that needs the 16 ms cadence even without a visible change.
    fn poll_busy(&self) -> bool {
        let actual_playing = self.audio.as_ref().is_some_and(|audio| {
            audio
                .control
                .status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
        });
        actual_playing
            || self.audio_pub.scene_metronome.pending()
            || self.transition.is_some()
            || self.matched.as_ref().is_some_and(|c| c.busy())
            || self
                .timeline_caches
                .waveform_geometry_cache
                .try_borrow()
                .is_ok_and(|cache| cache.overrange_busy())
            || self.audio_pub.play_intent.desired_playing(actual_playing)
            || self.recording.audio.needs_poll()
            || self.midi_editor.recorder.needs_poll()
            || self.session_grid.cell_recording.is_some()
            || !self.session_grid.cell_joins.is_empty()
            || self.recording.mode.pending_play_for_record()
            || self.recording.native_automation.has_deferred_or_busy()
            || self.recording.gain.has_deferred_takes()
            || self.recording.capture_midi.needs_poll()
            || self.recording.capture_automation.needs_poll()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.latency_rebuild.is_some()
            || (self.audio_pub.vst3_dsp_dirty
                && !self.audio_pub.vst3_pause_reset_attempted
                && self.has_live_vst3_for_restore())
            || self.edit_pending()
            || !self.browser.pending_insertions.is_empty()
            || self.persistence.automation_close_preflight.waiting()
            || self.persistence.project_open.waiting()
            || self.recording.take_recovery.polling()
            || matches!(
                self.audio_pub.paused_republish,
                Some(
                    super::audio_admission::PausedRepublish::Unresolved { .. }
                        | super::audio_admission::PausedRepublish::WaitingForPause { .. }
                        | super::audio_admission::PausedRepublish::Submitted { .. }
                        | super::audio_admission::PausedRepublish::NeedsStoppedRestore { .. }
                )
            )
            || super::device_panel::vst3_parameters::query_pending(self)
            || self.transport_pending()
    }

    /// Queued or unacknowledged transport commands, so their ACKs keep 16 ms.
    fn transport_pending(&self) -> bool {
        !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.pending_seek_ticket.is_some()
            || self.audio_pub.pending_metronome_ticket.is_some()
            || self.session_grid.pending_session_ticket.is_some()
            || self.audio_pub.deferred_record_pause.is_some()
            || self.audio_pub.deferred_play.is_some()
            || self.audio_pub.deferred_toggle_play.is_some()
            || self.audio_pub.deferred_metadata_seek.is_some()
            || self.seek_pending()
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn backs_off_only_after_sustained_quiet_and_returns_on_activity() {
        let mut cadence = PollCadence::default();
        for _ in 1..QUIET_TICKS_BEFORE_IDLE {
            assert_eq!(cadence.after_tick(false, false), ACTIVE_INTERVAL);
        }
        assert_eq!(cadence.after_tick(false, false), IDLE_INTERVAL);
        assert_eq!(cadence.after_tick(false, false), IDLE_INTERVAL);
        assert_eq!(
            cadence.after_tick(true, false),
            ACTIVE_INTERVAL,
            "visible change"
        );
        for _ in 0..QUIET_TICKS_BEFORE_IDLE {
            cadence.after_tick(false, false);
        }
        assert_eq!(cadence.after_tick(false, true), ACTIVE_INTERVAL, "busy");
        assert_eq!(cadence.wakeups, u64::from(QUIET_TICKS_BEFORE_IDLE) * 2 + 3);
    }

    #[test]
    fn busy_never_idles() {
        let mut cadence = PollCadence::default();
        for _ in 0..10 * QUIET_TICKS_BEFORE_IDLE {
            assert_eq!(cadence.after_tick(false, true), ACTIVE_INTERVAL);
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "poll_cadence_ui_tests.rs"]
mod ui_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod live_update_tests {
    use super::*;

    /// Live updates in one second of refreshes, with a playhead at a steady speed.
    fn updates_per_second(refresh_rate: u32, playhead_speed: f32) -> usize {
        let start = Instant::now();
        let mut pacer = LiveUpdatePacer::default();
        (0..refresh_rate)
            .filter(|refresh| {
                // Refresh callbacks arrive up to a millisecond early or late.
                let jitter = Duration::from_micros(u64::from(refresh * 617 % 2_000));
                let now = start + Duration::from_secs(1) * *refresh / refresh_rate + jitter;
                let due = pacer.due(now);
                if due {
                    let x = now.duration_since(start).as_secs_f32() * playhead_speed;
                    pacer.updated(now, [Some(x), None, None]);
                }
                due
            })
            .count()
    }

    #[test]
    fn fast_displays_skip_refreshes_only_while_the_playhead_is_slow() {
        assert_eq!(updates_per_second(60, 20.0), 60);
        assert_eq!(updates_per_second(120, 20.0), 60);
        assert_eq!(updates_per_second(100, 20.0), 50);
        // Zoomed in, 60 updates per second would move the playhead 10 pixels at a time.
        assert!(updates_per_second(120, 600.0) >= 118);
    }

    #[test]
    fn a_playhead_that_leaves_or_enters_the_view_has_no_speed() {
        let start = Instant::now();
        let mut pacer = LiveUpdatePacer::default();
        pacer.updated(start, [Some(900.0), None, None]);
        pacer.updated(start + LIVE_UPDATE_INTERVAL, [None, Some(10.0), None]);
        assert!(!pacer.due(start + LIVE_UPDATE_INTERVAL + Duration::from_millis(8)));
    }
}
