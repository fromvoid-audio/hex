//! Audio-thread diagnostics polling, transport traces, and session log actions.
use super::*;

#[derive(Clone)]
pub(crate) struct TransportTrace(DiagnosticsHandle, Arc<DiagnosticObserver>);
impl TransportTrace {
    pub(crate) fn from_app(cx: &App) -> Option<Self> {
        let config = cx.try_global::<SessionDiagnostics>()?;
        let observer = config.action_observer.as_ref()?;
        config
            .handle
            .as_ref()
            .ok()
            .cloned()
            .map(|handle| Self(handle, Arc::clone(observer)))
    }
    pub(crate) fn attempt(
        &self,
        audio: &mut crate::EditorAudio,
        action: hex_engine::PlaybackAction,
    ) -> Result<u64, hex_engine::PlaybackAction> {
        let result = audio.control.action_with_ticket(action);
        let _ = self.0.record_typed(if result.is_ok() { Level::Debug } else { Level::Warn }, Category::Transport, &format!("action_diag v=1 stage=transport_attempt ui_action_id={:?} output={:?} action={action:?} ticket={:?} accepted={}", self.1.current_ui_action(), audio.control.output_identity(), result.as_ref().ok(), result.is_ok()));
        result
    }
    pub(crate) fn stop(&self, audio: &crate::EditorAudio) {
        let _ = self.0.record_typed(
            Level::Debug,
            Category::Transport,
            &format!(
                "action_diag v=1 stage=priority_stop_requested ui_action_id={:?} output={:?}",
                self.1.current_ui_action(),
                audio.control.output_identity()
            ),
        );
    }
}

/// Only numeric capture telemetry and fixed enum names may enter this record.
pub(crate) fn record_console(cx: &App, line: &str) {
    if let Some(config) = cx.try_global::<SessionDiagnostics>()
        && let Ok(handle) = &config.handle
    {
        let _ = handle.record_typed(Level::Debug, Category::Audio, line.trim_end());
    }
}

/// Consume actual callback observations on the existing UI/control poll. No
/// native/project owner escapes and a slow log can only lose diagnostics.
pub(crate) fn record_audio(cx: &mut App, audio: Option<&mut crate::EditorAudio>) {
    if !cx.has_global::<SessionDiagnostics>() {
        return;
    }
    let diagnostics = cx.global_mut::<SessionDiagnostics>();
    diagnostics.performance.poll(std::time::Instant::now());
    let flags = diagnostics.audio_flags;
    if !flags.enabled() {
        return;
    }
    let Some(audio) = audio else {
        return;
    };
    audio.control.set_audio_diagnostics(flags);
    let Some(status) = audio.status() else {
        return;
    };
    let output = audio.control.output_identity().unwrap_or(0);
    let snapshot = AudioSnapshot {
        output,
        applied: status.applied_revision.load(Acquire),
        command: status.consumed_command.load(Acquire),
        stream_applied_command: status.stream_applied_command_prefix.load(Acquire),
        rejected_action: status.rejected_action(),
        playing: status.playing.load(Acquire),
        rejected: status.rejected_revision(),
        buffering: status.stream_buffering.load(Acquire),
        readiness_refused: status.stream_readiness_refused.load(Acquire),
    };
    let losses = status.audio_diagnostics_dropped();
    let Ok(handle) = &diagnostics.handle else {
        for _ in 0..MAX_DRAIN_PER_POLL {
            let Some(event) = audio.control.take_audio_diagnostic() else {
                break;
            };
            diagnostics.performance.observe(event);
        }
        return;
    };
    // Read the callback's existing eight-slot history only on a counter
    // change. Poll time is receipt time. Never attribute a miss to the latest edit.
    let misses = status.deadline_misses.load(Acquire);
    let starved = status.stream_starved_callbacks.load(Relaxed);
    let (_, previous_misses, previous_starved) = diagnostics
        .audio_overruns
        .filter(|&(id, _, _)| id == output)
        .unwrap_or_default();
    if misses > previous_misses || starved > previous_starved {
        let added = misses.saturating_sub(previous_misses);
        let recent = status.cpu_meter.recent_misses(misses, added);
        let missing_details = added.saturating_sub(recent.len() as u64);
        let _ = handle.record_typed(Level::Warn, Category::Audio, &format!(
            "audio_diag v=1 stage=audio_overrun output={output} deadline_misses={misses} starved_callbacks={starved} missing_details={missing_details} observed_revision={} observed_command={} recent={recent:?}",
            snapshot.applied, snapshot.command
        ));
    }
    diagnostics.audio_overruns = Some((output, misses, starved));
    for _ in 0..MAX_DRAIN_PER_POLL {
        let Some(event) = audio.control.take_audio_diagnostic() else {
            break;
        };
        diagnostics.performance.observe(event);
        let entry = event
            .host_callback_entry
            .and_then(|start| handle.elapsed_nanos_at(start));
        let _ = handle.record_typed(
            Level::Debug,
            Category::Audio,
            &format!("audio_diag v=1 stage=callback event={event:?} host_callback_entry_elapsed_nanos={entry:?}"),
        );
    }
    if diagnostics.audio_snapshot != Some(snapshot)
        && handle
            .record_typed(
                Level::Debug,
                Category::Audio,
                &format!("audio_diag v=1 stage=observed_status snapshot={snapshot:?}"),
            )
            .is_ok()
    {
        diagnostics.audio_snapshot = Some(snapshot);
    }
    let lost = (output, losses, handle.overflow_count());
    if diagnostics.audio_losses != Some(lost)
        && handle
            .record_typed(if lost.1 > 0 || lost.2 > 0 { Level::Warn } else { Level::Debug }, Category::Audio, &format!(
                "audio_diag v=1 stage=loss output={output} callback_dropped={} logger_dropped={}",
                lost.1, lost.2
            ))
            .is_ok()
    {
        diagnostics.audio_losses = Some(lost);
    }
}

/// Worker event receipt is distinct from actual callback application. Retain
/// exact resource-free correlation and avoid formatting private paths/errors.
pub(crate) fn record_audio_backend_event(cx: &mut App, event: &crate::EditorAudioEvent) {
    use crate::EditorAudioEvent as E;
    if cx.try_global::<SessionDiagnostics>().is_none() {
        return;
    }
    cx.update_global::<SessionDiagnostics, _>(|diagnostics, _| {
        if !diagnostics
            .audio_flags
            .contains(AudioDiagnosticsFlags::PUBLICATION)
        {
            return;
        }
        match event {
            E::NativeLatencyRestart { source } => {
                if diagnostics.last_native_latency_restart == Some(*source) {
                    return;
                }
                diagnostics.last_native_latency_restart = Some(*source);
            }
            E::Opened { .. }
            | E::OutputRebound { .. }
            | E::OutputReleased { .. }
            | E::RelinquishClient { .. } => {
                diagnostics.last_native_latency_restart = None;
            }
            _ => {}
        }
        if let Ok(handle) = &diagnostics.handle {
            record_audio_backend_event_with_handle(handle, event);
        }
    });
}

/// Correlate delivered SDK input with the recording decision on the UI
/// thread. Parameter values, display names and paths stay out of this trace.
pub(crate) fn record_plugin_editor_route(
    cx: &App,
    input: &hex_editor_backend::PluginEditorInput,
    outcome: &'static str,
) {
    let Some(diagnostics) = cx.try_global::<SessionDiagnostics>() else {
        return;
    };
    if diagnostics
        .audio_flags
        .contains(AudioDiagnosticsFlags::PUBLICATION)
        && let Ok(handle) = &diagnostics.handle
    {
        let _ = handle.record_typed(Level::Debug,Category::Audio,
            &format!("audio_diag v=1 stage=plugin_editor_route device={} parameter={} sequence={} revision={} frame={} release={} outcome={outcome}",
                input.query.device.value(),input.row.id,input.sequence,input.source.context.editor_revision,
                input.clock.performance_frame,input.released));
    }
}

fn record_audio_backend_event_with_handle(
    handle: &DiagnosticsHandle,
    event: &crate::EditorAudioEvent,
) {
    use crate::{EditorAudioEvent as E, EditorPublicationState as P};
    let level = match event {
        E::Unavailable { .. }
        | E::PluginEditorRetirementIssue {
            issue:
                crate::PluginEditorRetirementIssue::NeedsDisposition
                | crate::PluginEditorRetirementIssue::Failure(_),
            ..
        }
        | E::Publication {
            state: P::Fault(_), ..
        } => Level::Error,
        E::PluginEditorInput(_) | E::PluginParameterTouched { .. } => Level::Debug,
        E::DegradedPlugins { devices, .. } => {
            if devices.is_empty() {
                Level::Info
            } else {
                Level::Warn
            }
        }
        E::PluginEditorRetirementIssue {
            issue: crate::PluginEditorRetirementIssue::TailLatencyPending,
            ..
        }
        | E::Publication {
            state: P::Refused(_) | P::Busy,
            ..
        } => Level::Warn,
        _ => Level::Info,
    };
    let details = match event {
        E::Opened {
            project_generation,
            restart_request,
            audio,
        } => format!(
            "stage=output_opened generation={project_generation} restart={restart_request:?} output={:?} rate={} mode={:?}",
            audio.control.output_identity(),
            audio.sample_rate,
            audio.mode
        ),
        E::Unavailable {
            project_generation,
            restart_request,
            ..
        } => format!(
            "stage=output_unavailable generation={project_generation} restart={restart_request:?}"
        ),
        E::RelinquishClient {
            old_output_identity,
            target,
        } => format!("stage=output_relinquish output={old_output_identity} target={target:?}"),
        E::OutputRebound {
            project_generation,
            output_identity,
        } => {
            format!("stage=output_rebound generation={project_generation} output={output_identity}")
        }
        E::OutputReleased {
            project_generation,
            old_output_identity,
        } => format!(
            "stage=output_released generation={project_generation} output={old_output_identity}"
        ),
        E::OutputRouteChanged { output_identity } | E::OutputLost { output_identity } => {
            format!("stage=output_route_changed output={output_identity}")
        }
        E::NativeLatencyRestart { source } => {
            format!("stage=native_latency_restart source={source:?}")
        }
        E::PluginEditorRetirementIssue {
            project_generation,
            device,
            issue,
        } => format!(
            "stage=plugin_editor_retirement_issue generation={project_generation} device={device} issue={issue:?}"
        ),
        E::PluginEditorInput(input) => {
            format!("stage=plugin_editor_input overflow={}", input.is_none())
        }
        E::PluginParameterTouched {
            source,
            binding,
            device,
            parameter,
            sequence,
            ..
        } => {
            format!(
                "stage=plugin_parameter_touched source={source:?} binding={binding:?} device={device} parameter={parameter} sequence={sequence}"
            )
        }
        E::PluginEditorShortcut {
            project_generation,
            shortcut,
        } => {
            format!(
                "stage=plugin_editor_shortcut generation={project_generation} shortcut={shortcut:?}"
            )
        }
        E::PluginEditorWindows {
            project_generation,
            output_identity,
            devices,
        } => {
            format!(
                "stage=plugin_editor_windows generation={project_generation} output={output_identity} devices={devices:?}"
            )
        }
        E::DegradedPlugins {
            project_generation,
            output_identity,
            devices,
            reasons,
        } => {
            if reasons.is_empty() {
                format!(
                    "stage=degraded_plugins generation={project_generation} output={output_identity} devices={devices:?}"
                )
            } else {
                format!(
                    "stage=degraded_plugins generation={project_generation} output={output_identity} devices={devices:?} reasons={reasons:?}"
                )
            }
        }
        E::Publication {
            context,
            output_identity,
            state,
        } => {
            let stage = match state {
                P::Preparing => "preparing",
                P::Busy => "backpressure",
                P::Submitted { .. }
                | P::VerifiedPreviewSubmitted { .. }
                | P::VerifiedArrangementGainSubmitted { .. }
                | P::VerifiedArrangementPlayStartSubmitted { .. }
                | P::VerifiedClipMoveSubmitted { .. }
                | P::ResidentSubmitted { .. } => "submitted",
                P::Refused(_)
                | P::VerifiedArrangementGainRefused(_)
                | P::VerifiedArrangementPlayStartRefused(_)
                | P::VerifiedClipMoveRefused(_) => "refused",
                P::Fault(_) => "fault",
            };
            let (revision, preview, seek) = match state {
                P::Submitted { audio_revision }
                | P::VerifiedArrangementGainSubmitted { audio_revision }
                | P::VerifiedArrangementPlayStartSubmitted { audio_revision }
                | P::VerifiedClipMoveSubmitted { audio_revision, .. } => {
                    (Some(*audio_revision), None, None)
                }
                P::VerifiedPreviewSubmitted {
                    audio_revision,
                    identity,
                } => (Some(*audio_revision), Some(*identity), None),
                P::ResidentSubmitted {
                    audio_revision,
                    metadata,
                    ..
                } => (
                    Some(*audio_revision),
                    metadata.device_preview,
                    metadata.seek_request,
                ),
                _ => (None, None, None),
            };
            format!(
                "stage=worker_{stage} output={output_identity} context={context:?} audio_revision={revision:?} preview={preview:?} seek={seek:?}"
            )
        }
    };
    let _ = handle.record_typed(level, Category::Audio, &format!("audio_diag v=1 {details}"));
}

/// Open the active session in the native, control-side log viewer.
pub(crate) fn open_session_log(window: &mut Window, cx: &mut App) {
    let Some(diagnostics) = cx.try_global::<SessionDiagnostics>() else {
        show_open_error(window, cx, "session logging is unavailable");
        return;
    };
    let path = match &diagnostics.handle {
        Ok(handle) => handle.path(),
        Err(error) => {
            let error = error.clone();
            show_open_error(window, cx, &error);
            return;
        }
    };
    if let Err(error) = crate::log_viewer::open(path, cx) {
        show_open_error(window, cx, &error);
    }
}

fn show_open_error(window: &mut Window, cx: &mut App, error: &str) {
    let answer = crate::theme::text("ok");
    let answers: [&str; 1] = [answer.as_ref()];
    drop(window.prompt(
        PromptLevel::Warning,
        &crate::theme::text("could not open session log"),
        Some(&crate::theme::text(error)),
        &answers,
        cx,
    ));
}

/// The installed session log file, when logging started.
pub(crate) fn log_path(cx: &App) -> Option<std::path::PathBuf> {
    cx.try_global::<SessionDiagnostics>()?
        .handle
        .as_ref()
        .ok()
        .map(DiagnosticsHandle::path)
}

/// Cumulative logger overflow count (lock-free atomic read).
pub(crate) fn logger_overflow_count(cx: &App) -> u64 {
    cx.try_global::<SessionDiagnostics>()
        .and_then(|d| d.handle.as_ref().ok())
        .map_or(0, DiagnosticsHandle::overflow_count)
}

pub(crate) fn record_state(cx: &mut App, status: &str, error: Option<&str>) -> Option<String> {
    cx.try_global::<SessionDiagnostics>()?;
    cx.update_global::<SessionDiagnostics, _>(|diagnostics, _| {
        let failure = match &diagnostics.handle {
            Ok(handle) => {
                let error_changed = error != diagnostics.last_error.as_deref();
                if status != diagnostics.last_status || error_changed {
                    let status_text = hex_session::service::text::plain(status);
                    let error_text = error.map(hex_session::service::text::plain);
                    let event = format!(
                        "status={status_text}; error={}",
                        error_text.as_deref().unwrap_or("none")
                    );
                    if handle
                        .record_typed(
                            if error_changed && error.is_some() {
                                Level::Error
                            } else {
                                Level::Info
                            },
                            Category::Ui,
                            &event,
                        )
                        .is_ok()
                    {
                        diagnostics.last_status = status.to_owned();
                        if error_changed {
                            diagnostics.last_error = error.map(str::to_owned);
                        }
                    }
                }
                handle.failure()
            }
            Err(error) => Some(error.clone()),
        };
        if diagnostics.reported_failure {
            None
        } else {
            diagnostics.reported_failure = failure.is_some();
            failure.map(|error| format!("session logging unavailable: {error}"))
        }
    })
}
