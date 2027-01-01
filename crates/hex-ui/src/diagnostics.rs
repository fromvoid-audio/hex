//! Control-side event forwarding; filesystem ownership stays in hex-diagnostics.
//!
//! Coverage: existing action handlers (no new dispatch listeners), pre-dispatch
//! editor keys including consumed shortcuts, root pointer down/up, and changes
//! observed at the existing 16 ms poll in track/clip/scene selection, mode,
//! viewport and browser query length. Loop refusals record bounded gate names
//! and section pointer captures record release/cancellation outcomes. A summary
//! of window redraws is written every few seconds while the window draws. Semantic
//! widget edits use exhaustive session request/command projections; transport
//! attempts retain actual tickets.
//! This is a causal aid, not lossless input replay: intermediate view states,
//! pointer moves/scroll deltas, OS file dialogs, text contents, and deferred-work
//! UI parents are not captured. Unknown parents remain None. Callback application
//! is a separate audio trace joined by output, context, revision and ticket.
//! Existing general status/error logs may include source-provided text/paths;
//! the new action projections exclude them. Loss counters and bounded retention
//! apply to every category; handlers never wait for file I/O.
use gpui::{App, BorrowAppContext, Global, PromptLevel, Window};
mod audio;
mod performance;
pub(crate) use audio::{
    TransportTrace, log_path, logger_overflow_count, open_session_log, record_audio,
    record_audio_backend_event, record_console, record_plugin_editor_route, record_state,
};
use hex_audio::audio_diagnostics::{AudioDiagnosticsFlags, MAX_DRAIN_PER_POLL};
use hex_diagnostics::{Category, DiagnosticsHandle, Level};
use hex_session::service::diagnostics::DiagnosticObserver;
pub(crate) use performance::{miss_timing, performance_summary, record_redraws};
use std::sync::{
    Arc,
    atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed},
    },
};
static NEXT_ACTION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioSnapshot {
    output: u64,
    applied: u64,
    command: u64,
    stream_applied_command: u64,
    rejected_action: Option<(u64, hex_engine::PlaybackActionRejection)>,
    playing: bool,
    rejected: Option<(u64, hex_engine::PlaybackHandoffRejection)>,
    buffering: bool,
    readiness_refused: bool,
}

struct SessionDiagnostics {
    performance: performance::History,
    redraws: performance::RedrawSummary,
    audio_flags: AudioDiagnosticsFlags,
    action_observer: Option<Arc<DiagnosticObserver>>,
    audio_snapshot: Option<AudioSnapshot>,
    audio_overruns: Option<(u64, u64, u64)>,
    audio_losses: Option<(u64, u64, u64)>,
    last_native_latency_restart: Option<hex_audio::prepared::AppliedAudioSource>,
    handle: Result<DiagnosticsHandle, String>,
    last_view: String,
    /// Retained buffer for the next view snapshot; reused on every tick.
    view_scratch: String,
    last_status: String,
    last_error: Option<String>,
    reported_failure: bool,
}
impl Global for SessionDiagnostics {}

/// Inject the desktop-owned session logger without making views own its worker.
pub fn install_session_log(cx: &mut App, handle: Result<DiagnosticsHandle, String>) {
    cx.set_global(SessionDiagnostics {
        performance: performance::History::default(),
        redraws: performance::RedrawSummary::default(),
        audio_flags: AudioDiagnosticsFlags::OFF,
        action_observer: None,
        audio_snapshot: None,
        audio_overruns: None,
        audio_losses: None,
        last_native_latency_restart: None,
        handle,
        last_view: String::new(),
        view_scratch: String::new(),
        last_status: String::new(),
        last_error: None,
        reported_failure: false,
    });
}

/// Select detailed audio tracing after installing the desktop-owned log.
/// Startup-only application configuration; it grants no audio/source authority.
/// `--audio-diagnostics` supplies these flags in the supported desktop entrypoint.
pub fn install_audio_diagnostics(cx: &mut App, flags: AudioDiagnosticsFlags) {
    if cx.try_global::<SessionDiagnostics>().is_none() {
        return;
    }
    let diagnostics = cx.global_mut::<SessionDiagnostics>();
    diagnostics.audio_flags = flags;
    if flags.enabled()
        && let Ok(handle) = &diagnostics.handle
    {
        let _ = handle.record_typed(Level::Info, Category::Audio, &format!("audio_diag v=1 stage=configuration build={:?} flags={flags:?} capacity={} drain_budget={} receipt_time=control", crate::build_info::label_text(),
            hex_audio::audio_diagnostics::TRACE_CAPACITY, MAX_DRAIN_PER_POLL));
    }
}

/// Opt-in action intent and canonical service outcomes. No user text, paths or
/// clipboard content is captured. Direct widgets still produce canonical requests;
/// this wrapper observes existing handlers without changing action availability.
pub fn install_action_diagnostics(cx: &mut App, enabled: bool) {
    let Some(config) = cx.try_global::<SessionDiagnostics>() else {
        return;
    };
    let observer = enabled.then(|| config.handle.as_ref().ok().cloned()).flatten().map(|handle| {
        Arc::new(DiagnosticObserver::new(move |event| {
            let _ = handle.record_typed(Level::Debug, Category::Session, &format!("action_diag v=1 stage=session service={} request={:?} observation={:?} details_truncated={}{}",
                event.service_id, event.request, event.stage, event.details_truncated, event.details));
        }))
    });
    cx.global_mut::<SessionDiagnostics>().action_observer = observer;
}

pub(crate) fn record_sample_take_result(
    cx: &App,
    output: u64,
    result: &Result<hex_audio::sample_recording::Takes, String>,
) {
    let Some(Ok(handle)) = cx.try_global::<SessionDiagnostics>().map(|d| &d.handle) else {
        return;
    };
    // Report the recoverable length once. Track names and file paths stay local to the panel.
    let detail = match result {
        Ok(batch)
            if batch.end == hex_audio::sample_recording::End::Stopped
                && batch.write_error.is_none() =>
        {
            return;
        }
        Ok(batch) => format!(
            "reason={:?} sources={} frames={} write_error={:?}",
            batch.end,
            batch.takes.len(),
            batch.takes.first().map_or(0, |take| take.frames),
            batch.write_error.as_ref().map(std::io::Error::kind)
        ),
        Err(_) => "reason=writer_failed".into(),
    };
    let _ = handle.record_typed(
        Level::Error,
        Category::Audio,
        &format!("audio_diag v=1 stage=sample_take_interrupted output={output} {detail}"),
    );
}

pub(crate) fn record_plugin_scan(cx: &App, status: &str) {
    if let Some(Ok(handle)) = cx.try_global::<SessionDiagnostics>().map(|d| &d.handle) {
        let _ = handle.record_typed(
            Level::Info,
            Category::Plugin,
            &format!("vst3 scan · {status}"),
        );
    }
}

pub(crate) fn attach_service(cx: &App, service: &hex_session::service::Service) {
    if let Some(observer) = cx
        .try_global::<SessionDiagnostics>()
        .and_then(|d| d.action_observer.clone())
    {
        let _ = service.set_diagnostic_observer(observer);
    }
}

pub(crate) trait ActionTraceContext<T> {
    fn trace<A: gpui::Action>(
        &self,
        handler: impl Fn(&mut T, &A, &mut Window, &mut gpui::Context<T>) + 'static,
    ) -> impl Fn(&A, &mut Window, &mut App) + 'static;
}
impl<T: 'static> ActionTraceContext<T> for gpui::Context<'_, T> {
    fn trace<A: gpui::Action>(
        &self,
        handler: impl Fn(&mut T, &A, &mut Window, &mut gpui::Context<T>) + 'static,
    ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        self.listener(move |view, action: &A, window, cx| {
            let _scope = action_scope(cx, action.name());
            handler(view, action, window, cx);
        })
    }
}

pub(crate) fn action_scope(
    cx: &App,
    name: &'static str,
) -> Option<hex_session::service::diagnostics::DiagnosticActionScope> {
    let config = cx.try_global::<SessionDiagnostics>()?;
    let observer = config.action_observer.as_ref()?;
    let id = NEXT_ACTION
        .fetch_update(Relaxed, Relaxed, |n| n.checked_add(1))
        .ok()?
        .checked_add(1)?;
    if let Ok(handle) = &config.handle {
        let _ = handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!("action_diag v=1 stage=handler action_id={id} action={name:?}"),
        );
    }
    Some(observer.enter_ui_action(id))
}

/// Called by the pre-dispatch interceptor, including keys consumed by custom
/// editors. Ordinary text is counted, never recorded; action names are static.
pub(crate) fn record_key(cx: &App, event: &gpui::KeystrokeEvent) {
    let Some(config) = cx
        .try_global::<SessionDiagnostics>()
        .filter(|d| d.action_observer.is_some())
    else {
        return;
    };
    if let Ok(handle) = &config.handle {
        let key = match event.keystroke.key.as_str() {
            "space" | "enter" | "escape" | "tab" | "backspace" | "delete" | "left" | "right"
            | "up" | "down" => event.keystroke.key.as_str(),
            _ => "redacted",
        };
        let _ = handle.record_typed(Level::Debug, Category::Ui, &format!("action_diag v=1 stage=key key={key:?} key_bytes={} modifiers={:?} resolved_action={:?} context_depth={}",
            event.keystroke.key.len(), event.keystroke.modifiers, event.action.as_ref().map(|a| a.name()), event.context_stack.len()));
    }
}

/// Control-thread time to install one received session outcome into the view
/// (`Editor::receive`), logged after that event's `ClientReceived` line. Paint
/// and present are not included.
pub(crate) fn record_ui_install(cx: &App, revision: u64, install: std::time::Duration) {
    if let Some(Ok(handle)) = cx
        .try_global::<SessionDiagnostics>()
        .filter(|d| d.action_observer.is_some())
        .map(|d| &d.handle)
    {
        let _ = handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!(
                "action_diag v=1 stage=ui_installed revision={revision} install_us={}",
                install.as_micros()
            ),
        );
    }
}

/// Observe a visible Arrangement button during GPUI paint. Its element state
/// remembers only the previous visible value, for this window and generation.
/// The first paint establishes a baseline. Physical presentation is separate.
pub(crate) fn track_switch_paint(
    generation: u64,
    revision: u64,
    track: hex_project::TrackId,
    switch: &'static str,
    value: bool,
) -> gpui::Canvas<()> {
    use gpui::Styled;
    gpui::canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if !bounds.intersects(&window.content_mask().bounds) {
                return;
            }
            let changed = window.with_global_id((switch, track.value()).into(), |id, window| {
                window.with_element_state(id, |before: Option<(u64, bool)>, _| {
                    (before == Some((generation, !value)), (generation, value))
                })
            });
            if changed
                && let Some(config) = cx.try_global::<SessionDiagnostics>()
                && config.action_observer.is_some()
                && let Ok(handle) = &config.handle
            {
                let _ = handle.record_typed(Level::Debug, Category::Ui, &format!(
                    "action_diag v=1 stage=track_switch_painted generation={generation} revision={revision} track={} switch={switch} value={value}", track.value()
                ));
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Selection counts and focus flags that route `g`; no names or project content.
pub(crate) fn record_group_selection(cx: &App, route: &str) {
    if let Some(Ok(handle)) = cx
        .try_global::<SessionDiagnostics>()
        .filter(|d| d.action_observer.is_some())
        .map(|d| &d.handle)
    {
        let _ = handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!("action_diag v=1 stage=group_selection {route}"),
        );
    }
}

/// Correlates the catalog class with its insertion terminal using the original
/// request context. Includes bounded plug-in metadata, never its path or state.
pub(crate) struct PluginLoad {
    handle: DiagnosticsHandle,
    details: String,
    feedback_painted: std::cell::Cell<bool>,
}

impl PluginLoad {
    pub(crate) fn new(
        cx: &App,
        name: &str,
        context: hex_engine::AudioSourceContext,
        destination: hex_session::service::PluginEffectDestination,
        rate: u32,
    ) -> Option<Self> {
        let config = cx.try_global::<SessionDiagnostics>()?;
        config.action_observer.as_ref()?;
        let handle = config.handle.as_ref().ok()?.clone();
        let name: String = name.chars().take(128).collect();
        let details = format!(
            "class={name:?} generation={} revision={} rate_hz={rate} destination={destination:?}",
            context.project_generation, context.editor_revision,
        );
        Some(Self {
            handle,
            details,
            feedback_painted: std::cell::Cell::new(false),
        })
    }

    pub(crate) fn feedback_painted(&self) -> bool {
        self.feedback_painted.get()
    }

    /// GPUI reached paint with the loading status inside the window mask.
    /// Physical presentation and the native editor window are observed separately.
    pub(crate) fn record_feedback_paint(&self) {
        if !self.feedback_painted.replace(true) {
            self.record("loading_feedback_painted");
        }
    }

    pub(crate) fn submitted(&self) {
        self.record("submitted");
    }

    pub(crate) fn complete(&self, accepted: bool) {
        self.record(if accepted { "accepted" } else { "refused" });
    }

    fn record(&self, stage: &'static str) {
        let _ = self.handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!("vst3_load v=1 stage={stage} {}", self.details),
        );
    }
}

struct BrowserAuditionTraceInner {
    handle: DiagnosticsHandle,
    generation: u64,
    output: u64,
    output_generation: u64,
    clicked_at: std::time::Instant,
    last_stage: std::sync::Mutex<std::time::Instant>,
    pcm_ready_recorded: std::sync::atomic::AtomicBool,
    published_recorded: std::sync::atomic::AtomicBool,
    callback_ack_recorded: std::sync::atomic::AtomicBool,
    terminal_recorded: std::sync::atomic::AtomicBool,
}

/// Opt-in, path-free stage timing trace for one browser sample audition request.
///
/// Separates click queueing, background worker start, container header read,
/// first-window/resident PCM readiness, audio-owner publication, and callback
/// acknowledgement (`Phase::Playing`). Active only when action diagnostics are
/// enabled; never touches the audio callback or records file paths/user text.
#[derive(Clone)]
pub(crate) struct BrowserAuditionTrace(Arc<BrowserAuditionTraceInner>);

#[derive(Clone, Copy)]
pub(crate) struct BrowserAuditionClick {
    pub(crate) generation: u64,
    pub(crate) output: u64,
    pub(crate) output_generation: u64,
    pub(crate) source_kind: &'static str,
    pub(crate) output_rate: u32,
    pub(crate) start_fraction: f64,
    pub(crate) queued: bool,
}

impl BrowserAuditionTrace {
    pub(crate) fn start(cx: &App, click: BrowserAuditionClick) -> Option<Self> {
        let config = cx.try_global::<SessionDiagnostics>()?;
        config.action_observer.as_ref()?;
        let handle = config.handle.as_ref().ok()?.clone();
        let now = std::time::Instant::now();
        let trace = Self(Arc::new(BrowserAuditionTraceInner {
            handle,
            generation: click.generation,
            output: click.output,
            output_generation: click.output_generation,
            clicked_at: now,
            last_stage: std::sync::Mutex::new(now),
            pcm_ready_recorded: std::sync::atomic::AtomicBool::new(false),
            published_recorded: std::sync::atomic::AtomicBool::new(false),
            callback_ack_recorded: std::sync::atomic::AtomicBool::new(false),
            terminal_recorded: std::sync::atomic::AtomicBool::new(false),
        }));
        let start_fraction_bps = (click.start_fraction.clamp(0.0, 1.0) * 10_000.0).round() as u32;
        trace.record(
            "click",
            &format!(
                "source_kind={} output_rate={} start_fraction_bps={start_fraction_bps} queued={}",
                click.source_kind, click.output_rate, click.queued
            ),
        );
        Some(trace)
    }

    pub(crate) fn matches_output(&self, output: u64, output_generation: u64) -> bool {
        self.0.output == output && self.0.output_generation == output_generation
    }

    pub(crate) fn record_worker_start(&self, mode: &'static str) {
        self.record("worker_start", &format!("mode={mode}"));
    }

    pub(crate) fn record_header_read(
        &self,
        source_rate: u32,
        output_rate: u32,
        total_frames: usize,
        start_frame: usize,
    ) {
        let rate_matched = source_rate == output_rate;
        self.record(
            "header_read",
            &format!(
                "mode=windowed source_rate={source_rate} output_rate={output_rate} rate_matched={rate_matched} total_frames={total_frames} start_frame={start_frame}"
            ),
        );
    }

    pub(crate) fn record_header_fallback(&self) {
        self.record("header_read", "mode=windowed outcome=fallback_resident");
    }

    pub(crate) fn record_pcm_ready(&self, mode: &'static str, frames: usize) {
        if !self.0.pcm_ready_recorded.swap(true, Relaxed) {
            self.record("pcm_ready", &format!("mode={mode} frames={frames}"));
        }
    }

    pub(crate) fn record_published(&self, mode: &'static str, start_frame: usize, frames: usize) {
        if !self.0.published_recorded.swap(true, Relaxed) {
            self.record(
                "published",
                &format!("mode={mode} start_frame={start_frame} frames={frames}"),
            );
        }
    }

    pub(crate) fn record_callback_ack(&self) {
        if !self.0.callback_ack_recorded.swap(true, Relaxed) {
            self.record("callback_ack", "phase=playing");
        }
    }

    pub(crate) fn record_terminal(&self, outcome: &'static str) {
        if !self.0.terminal_recorded.swap(true, Relaxed) {
            self.record("terminal", &format!("outcome={outcome}"));
        }
    }

    fn record(&self, stage: &'static str, fields: &str) {
        let now = std::time::Instant::now();
        let since_click_us = now.saturating_duration_since(self.0.clicked_at).as_micros();
        let stage_us = {
            let mut last = self
                .0
                .last_stage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let elapsed = now.saturating_duration_since(*last).as_micros();
            *last = now;
            elapsed
        };
        let _ = self.0.handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!(
                "browser_audition v=1 stage={stage} generation={} output={} output_generation={} since_click_us={since_click_us} stage_us={stage_us} {fields}",
                self.0.generation, self.0.output, self.0.output_generation
            ),
        );
    }
}

/// One bounded control-side record per refused loop action; labels are static
/// and contain no project names, paths, or user-entered text.
pub(crate) fn record_loop_refusal(
    cx: &App,
    gates: &[(&'static str, bool)],
    section_view_blocked: bool,
    worker_pending: usize,
    queued_pending: usize,
    section_pending: bool,
    stopped_edit_pending: bool,
) {
    if let Some(diagnostics) = cx.try_global::<SessionDiagnostics>()
        && let (Ok(handle), Some(observer)) = (&diagnostics.handle, &diagnostics.action_observer)
    {
        let active = gates
            .iter()
            .filter_map(|(name, active)| active.then_some(*name))
            .collect::<Vec<_>>()
            .join(",");
        let _ = handle.record_typed(Level::Debug, Category::Ui, &format!(
            "action_diag v=1 stage=loop_refused gates={active} section_view_blocked={section_view_blocked} worker_pending={worker_pending} queued_pending={queued_pending} section_pending={section_pending} stopped_edit_pending={stopped_edit_pending} ui_action_id={:?}",
            observer.current_ui_action()
        ));
    }
}

/// Capture terminal events omit pointer coordinates and source data.
pub(crate) fn record_section_capture(cx: &App, outcome: &'static str) {
    if let Some(Ok(handle)) = cx
        .try_global::<SessionDiagnostics>()
        .filter(|d| d.action_observer.is_some())
        .map(|d| &d.handle)
    {
        let _ = handle.record_typed(
            Level::Debug,
            Category::Ui,
            &format!("action_diag v=1 stage=section_capture outcome={outcome}"),
        );
    }
}

pub(crate) fn actions_enabled(cx: &App) -> bool {
    cx.try_global::<SessionDiagnostics>()
        .is_some_and(|d| d.action_observer.is_some())
}

/// Record the editor view snapshot when it changes. `write` fills a retained
/// buffer, so an unchanged steady-state tick allocates nothing here.
pub(crate) fn record_view(cx: &mut App, write: impl FnOnce(&mut String)) {
    if !actions_enabled(cx) {
        return;
    }
    let config = cx.global_mut::<SessionDiagnostics>();
    let mut snapshot = std::mem::take(&mut config.view_scratch);
    snapshot.clear();
    write(&mut snapshot);
    if config.last_view != snapshot
        && let Ok(handle) = &config.handle
        && handle
            .record_typed(
                Level::Debug,
                Category::Ui,
                &format!("action_diag v=1 stage=view_observed{snapshot}"),
            )
            .is_ok()
    {
        std::mem::swap(&mut config.last_view, &mut snapshot);
    }
    config.view_scratch = snapshot;
}

pub(crate) fn record_pointer(
    cx: &App,
    stage: &str,
    button: gpui::MouseButton,
    position: gpui::Point<gpui::Pixels>,
    modifiers: gpui::Modifiers,
) {
    if !actions_enabled(cx) {
        return;
    }
    if let Some(config) = cx.try_global::<SessionDiagnostics>()
        && let Ok(handle) = &config.handle
    {
        let _ = handle.record_typed(Level::Debug, Category::Ui, &format!("action_diag v=1 stage={stage} button={button:?} position={position:?} modifiers={modifiers:?}"));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;

    #[gpui::test]
    fn loop_and_capture_diagnostics_respect_configuration_and_report_active_gates(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-loop-gate-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_action_diagnostics(cx, false);
            record_loop_refusal(cx, &[("disabled", true)], false, 0, 0, false, false);
            record_section_capture(cx, "disabled");
            install_action_diagnostics(cx, true);
            record_loop_refusal(
                cx,
                &[
                    ("section_held", true),
                    ("scrub", false),
                    ("edit_pending", true),
                ],
                true,
                2,
                3,
                true,
                false,
            );
            record_section_capture(cx, "cancel");
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert!(!contents.contains("disabled"));
        assert!(contents.contains("stage=loop_refused gates=section_held,edit_pending"));
        assert!(contents.contains("section_view_blocked=true worker_pending=2 queued_pending=3 section_pending=true stopped_edit_pending=false"));
        assert!(contents.contains("stage=section_capture outcome=cancel"));
    }

    #[gpui::test]
    fn redraw_summaries_need_action_diagnostics_and_drawn_frames(cx: &mut gpui::TestAppContext) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-redraw-diagnostic-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        let start = std::time::Instant::now();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        let frames = |frames| gpui::DrawStats {
            frames,
            ..gpui::DrawStats::default()
        };
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            record_redraws(cx, frames(0), at(0));
            record_redraws(cx, frames(7), at(10));
            install_action_diagnostics(cx, true);
            record_redraws(cx, frames(7), at(20));
            record_redraws(cx, frames(7), at(30));
            record_redraws(cx, frames(16), at(36));
            record_redraws(cx, frames(16), at(50));
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(contents.matches("stage=redraw_summary").count(), 1);
        assert!(contents.contains("stage=redraw_summary period_ms=6000 frames=9 "));
    }

    #[gpui::test]
    fn view_snapshot_reuses_its_buffer_and_records_only_changes(cx: &mut gpui::TestAppContext) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-view-diagnostic-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_action_diagnostics(cx, true);
            let write = |text: &'static str| move |buffer: &mut String| buffer.push_str(text);
            record_view(cx, write(" view=a"));
            record_view(cx, write(" view=a"));
            let warmed = cx.global::<SessionDiagnostics>().view_scratch.as_ptr();
            for _ in 0..3 {
                record_view(cx, write(" view=a"));
            }
            assert_eq!(
                cx.global::<SessionDiagnostics>().view_scratch.as_ptr(),
                warmed,
                "unchanged snapshots fill the same retained buffer"
            );
            record_view(cx, write(" view=b"));
            record_view(cx, write(" view=b"));
            assert_eq!(cx.global::<SessionDiagnostics>().last_view, " view=b");
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(contents.matches("stage=view_observed view=a").count(), 1);
        assert_eq!(contents.matches("stage=view_observed view=b").count(), 1);
    }

    #[gpui::test]
    fn real_refused_gain_is_recorded_with_request_terminal_and_error(
        cx: &mut gpui::TestAppContext,
    ) {
        fn next(service: &hex_session::service::Service) -> hex_session::service::Event {
            let deadline = crate::test_wait::hang_deadline();
            loop {
                if let Ok(event) = service.try_event() {
                    return event;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "session event timed out"
                );
                std::thread::yield_now();
            }
        }
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-gain-diagnostic-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        let service = hex_session::service::Service::new(48_000, 8, 0).unwrap();
        next(&service);
        service
            .submit(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::AddTrack {
                    name: "fixture".into(),
                }),
            ))
            .unwrap();
        let initial = next(&service);
        let track = initial.state.project.tracks()[0].id();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_action_diagnostics(cx, false);
            assert!(action_scope(cx, "gain_fixture").is_none());
            install_action_diagnostics(cx, true);
            attach_service(cx, &service);
            let _action = action_scope(cx, "gain_fixture").unwrap();
            service
                .submit(hex_session::service::Request::Edit(
                    hex_project::Command::from(hex_project::TrackCommand::Gain {
                        track,
                        gain: f32::NAN,
                    }),
                ))
                .unwrap();
        });
        let refused = next(&service);
        assert!(refused.request_complete);
        assert_eq!(refused.state.revision, initial.state.revision);
        let error = refused.error.as_deref().expect("gain refusal");
        let status = format!(
            "gain edit refused · {}",
            hex_session::service::text::verbatim("/Music/Lead A.wav")
        );
        let detail = format!(
            "{error} · {}",
            hex_session::service::text::verbatim("/Sessions/Draft A.Take")
        );
        cx.update(|cx| {
            for (status, error) in [
                (status.as_str(), Some(detail.as_str())),
                ("cursor ready", Some(detail.as_str())),
                ("cursor ready", Some(detail.as_str())),
                ("cursor ready", Some("different refusal")),
                ("cursor ready", None),
                ("retry refused", Some(detail.as_str())),
            ] {
                assert!(record_state(cx, status, error).is_none());
            }
        });
        let stats = log.handle().statistics();
        assert_eq!((stats.queue_full, stats.closed), (0, 0));
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        let sticky = contents
            .lines()
            .filter(|line| {
                line.contains("status=cursor ready; error=")
                    && line.contains("/Sessions/Draft A.Take")
            })
            .collect::<Vec<_>>();
        assert_eq!(sticky.len(), 1);
        assert!(
            sticky[0].contains("level=info category=ui"),
            "{}",
            sticky[0]
        );
        for message in [
            "status=cursor ready; error=different refusal",
            "status=retry refused; error=",
        ] {
            assert!(
                contents
                    .lines()
                    .any(|line| line.contains("level=error category=ui") && line.contains(message))
            );
        }
        let action = contents
            .split("stage=handler action_id=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        assert!(contents.contains(&format!("ui_action_id: Some({action})")));
        assert!(contents.contains("operation: Some(\\\"gain\\\")"));
        assert!(contents.contains("SubmitAttempt"));
        assert!(contents.contains("WorkerBegin"));
        assert!(contents.contains("ClientReceived"));
        assert!(contents.contains("error: true"));
        assert!(contents.contains(error));
        assert!(contents.contains(&format!(
            "status=gain edit refused · /Music/Lead A.wav; error={error} · /Sessions/Draft A.Take"
        )));
        assert!(
            contents
                .lines()
                .any(|line| line.contains("level=debug category=session")
                    && line.contains("stage=session"))
        );
        assert!(
            contents
                .lines()
                .any(|line| line.contains("level=debug category=ui")
                    && line.contains("stage=handler"))
        );
        assert!(
            contents
                .lines()
                .any(|line| line.contains("level=error category=ui")
                    && line.contains("gain edit refused"))
        );
    }

    #[gpui::test]
    fn key_diagnostics_redact_typed_unicode_and_keep_control_keys(cx: &mut gpui::TestAppContext) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-key-redaction-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_action_diagnostics(cx, true);
            for (key, text) in [("q", Some("秘密🎵")), ("enter", None)] {
                record_key(
                    cx,
                    &gpui::KeystrokeEvent {
                        keystroke: gpui::Keystroke {
                            key: key.into(),
                            key_char: text.map(str::to_owned),
                            modifiers: gpui::Modifiers::default(),
                        },
                        action: None,
                        context_stack: Vec::new(),
                    },
                );
            }
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert!(contents.contains("key=\\\"redacted\\\""));
        assert!(contents.contains("key=\\\"enter\\\""));
        assert!(!contents.contains("秘密"));
        assert!(!contents.contains("🎵"));
    }

    #[gpui::test]
    fn detailed_audio_logs_are_opt_in_correlated_and_category_filtered(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-audio-diag-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        let event = crate::EditorAudioEvent::Publication {
            context: hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 42,
            },
            output_identity: 99,
            state: crate::EditorPublicationState::Submitted {
                audio_revision: 315,
            },
        };
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            record_audio_backend_event(cx, &event);
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::TIMING);
            record_audio_backend_event(cx, &event);
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::PUBLICATION);
            record_audio_backend_event(cx, &event);
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::Publication {
                    context: hex_engine::AudioSourceContext {
                        project_generation: 7,
                        editor_revision: 43,
                    },
                    output_identity: 99,
                    state: crate::EditorPublicationState::Refused("private fixture path".into()),
                },
            );
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::OFF);
            record_audio_backend_event(cx, &event);
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(contents.matches("stage=worker_submitted").count(), 1);
        assert!(contents.contains("output=99"));
        assert!(contents.contains("project_generation: 7, editor_revision: 42"));
        assert!(contents.contains("audio_revision=Some(315)"));
        assert!(contents.contains("stage=worker_refused"));
        assert!(
            contents
                .lines()
                .any(|line| line.contains("level=info category=audio")
                    && line.contains("stage=worker_submitted"))
        );
        assert!(
            contents
                .lines()
                .any(|line| line.contains("level=warn category=audio")
                    && line.contains("stage=worker_refused"))
        );
        assert!(!contents.contains("private fixture path"));
    }

    #[gpui::test]
    fn degraded_plugins_diagnostic_warns_only_when_devices_are_degraded(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-degraded-diag-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::PUBLICATION);
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::DegradedPlugins {
                    project_generation: 0,
                    output_identity: 1,
                    devices: Vec::new(),
                    reasons: Vec::new(),
                },
            );
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::DegradedPlugins {
                    project_generation: 0,
                    output_identity: 1,
                    devices: vec![42],
                    reasons: vec![(42, "vst3 helper exited".into())],
                },
            );
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert!(
            contents.lines().any(|line| {
                line.contains("level=info category=audio")
                    && line.contains("stage=degraded_plugins generation=0 output=1 devices=[]")
            }),
            "empty degraded set should log at info:\n{contents}"
        );
        assert!(
            !contents.lines().any(|line| {
                line.contains("level=warn")
                    && line.contains("stage=degraded_plugins generation=0 output=1 devices=[]")
            }),
            "empty degraded set must not warn:\n{contents}"
        );
        assert!(
            contents.lines().any(|line| {
                line.contains("level=warn category=audio")
                    && line.contains(
                        r#"stage=degraded_plugins generation=0 output=1 devices=[42] reasons=[(42, \"vst3 helper exited\")]"#,
                    )
            }),
            "non-empty degraded set should warn with reasons:\n{contents}"
        );
    }

    #[gpui::test]
    fn fault_context_reaches_session_log_once_and_failure_is_reported_once(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-session-log-test");
        let mut log =
            hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).expect("test log");
        let fault =
            Some("audio stopped · invalid event batch · frame 128 · audio rev 3".to_owned());
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            assert!(record_state(cx, "audio render fault · stopped", fault.as_deref()).is_none());
            assert!(record_state(cx, "audio render fault · stopped", fault.as_deref()).is_none());
        });
        log.shutdown().expect("flush log");
        let contents = std::fs::read_to_string(log.path()).expect("read log");
        assert_eq!(contents.matches("invalid event batch").count(), 1);
        assert!(contents.contains("frame 128 · audio rev 3"));
        cx.update(|cx| {
            install_session_log(cx, Err("disk unavailable".to_owned()));
            assert_eq!(
                record_state(cx, "stopped", fault.as_deref()).as_deref(),
                Some("session logging unavailable: disk unavailable")
            );
            assert!(record_state(cx, "stopped", fault.as_deref()).is_none());
        });
    }

    #[gpui::test]
    fn browser_audition_trace_is_opt_in_ordered_and_latched_once(cx: &mut gpui::TestAppContext) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-audition-diag-test");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_action_diagnostics(cx, false);
            assert!(
                BrowserAuditionTrace::start(
                    cx,
                    BrowserAuditionClick {
                        generation: 1,
                        output: 7,
                        output_generation: 1,
                        source_kind: "file",
                        output_rate: 48_000,
                        start_fraction: 0.25,
                        queued: false,
                    },
                )
                .is_none()
            );
            install_action_diagnostics(cx, true);
            let trace = BrowserAuditionTrace::start(
                cx,
                BrowserAuditionClick {
                    generation: 2,
                    output: 7,
                    output_generation: 3,
                    source_kind: "file",
                    output_rate: 44_100,
                    start_fraction: 0.25,
                    queued: true,
                },
            )
            .unwrap();
            assert!(trace.matches_output(7, 3));
            assert!(!trace.matches_output(7, 4));
            trace.record_worker_start("windowed");
            trace.record_header_read(48_000, 44_100, 12_000, 3_000);
            trace.record_pcm_ready("windowed", 4_096);
            trace.record_pcm_ready("windowed", 4_096);
            trace.record_published("windowed", 3_000, 4_096);
            trace.record_published("windowed", 7_096, 4_096);
            trace.record_callback_ack();
            trace.record_callback_ack();
            trace.record_terminal("finished");
            trace.record_terminal("cancelled");
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(
            contents.matches("browser_audition v=1 stage=click").count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=worker_start")
                .count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=header_read")
                .count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=pcm_ready")
                .count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=published")
                .count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=callback_ack")
                .count(),
            1
        );
        assert_eq!(
            contents
                .matches("browser_audition v=1 stage=terminal")
                .count(),
            1
        );
        assert!(
            contents
                .contains("source_kind=file output_rate=44100 start_fraction_bps=2500 queued=true")
        );
        assert!(contents.contains(
            "source_rate=48000 output_rate=44100 rate_matched=false total_frames=12000 start_frame=3000"
        ));
        assert!(contents.contains("outcome=finished"));
        assert!(!contents.contains("outcome=cancelled"));
    }

    #[gpui::test]
    fn duplicate_native_latency_restart_logs_once_per_source_until_output_rebinds(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-ui-native-latency-dedup");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        let source_a = hex_audio::prepared::AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 2,
                editor_revision: 290,
            },
            audio_revision: 6422,
            output_identity: 2,
        };
        let source_b = hex_audio::prepared::AppliedAudioSource {
            audio_revision: 6423,
            ..source_a
        };
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::PUBLICATION);
            let event_a = crate::EditorAudioEvent::NativeLatencyRestart { source: source_a };
            record_audio_backend_event(cx, &event_a);
            record_audio_backend_event(cx, &event_a);
            record_audio_backend_event(cx, &event_a);
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::NativeLatencyRestart { source: source_b },
            );
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::OutputRebound {
                    project_generation: 2,
                    output_identity: 2,
                },
            );
            record_audio_backend_event(
                cx,
                &crate::EditorAudioEvent::NativeLatencyRestart { source: source_b },
            );
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(
            contents.matches("stage=native_latency_restart").count(),
            3,
            "expected 1 log for source_a, 1 for source_b, and 1 after OutputRebound; got:\n{contents}"
        );
    }

    #[gpui::test]
    fn audio_poll_reports_new_misses_and_starvation_once_per_output(cx: &mut gpui::TestAppContext) {
        let dir = crate::test_temp::TestTempDir::uncreated("hex-audio-overrun-log");
        let mut log = hex_diagnostics::SessionLog::start(dir.path().to_path_buf()).unwrap();
        let _serial = hex_audio::worker_fixture::serial_output();
        let (mut output, _backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, true).unwrap();
        let mut audio = crate::EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "private device".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        };
        cx.update(|cx| {
            install_session_log(cx, Ok(log.handle()));
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::PUBLICATION);
            record_audio(cx, Some(&mut audio));
            let status = audio.status().unwrap();
            status.deadline_misses.store(9, Relaxed);
            status.stream_starved_callbacks.store(1, Relaxed);
            record_audio(cx, Some(&mut audio));
            record_audio(cx, Some(&mut audio));
            audio
                .status()
                .unwrap()
                .stream_starved_callbacks
                .store(2, Relaxed);
            record_audio(cx, Some(&mut audio));
            install_audio_diagnostics(cx, AudioDiagnosticsFlags::OFF);
            audio.status().unwrap().deadline_misses.store(10, Relaxed);
            record_audio(cx, Some(&mut audio));
        });
        log.shutdown().unwrap();
        let text = std::fs::read_to_string(log.path()).unwrap();
        let incidents = text
            .lines()
            .filter(|line| line.contains("stage=audio_overrun"))
            .collect::<Vec<_>>();
        assert_eq!(incidents.len(), 2);
        assert!(incidents[0].contains("level=warn category=audio"));
        assert!(incidents[0].contains("deadline_misses=9 starved_callbacks=1"));
        assert!(incidents[0].contains("missing_details=9"));
        assert!(incidents[1].contains("deadline_misses=9 starved_callbacks=2"));
        assert!(incidents[1].contains("missing_details=0"));
        assert!(!text.contains("private device"));
    }
}
