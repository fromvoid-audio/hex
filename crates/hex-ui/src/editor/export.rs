//! Native export admission and completion display; never applies canonical state.
use super::EditorView;
use crate::theme::{self, PaletteRole};
use gpui::{
    AnyWindowHandle, AppContext, Context, Div, PromptButton, PromptLevel, Stateful, Window, div,
    prelude::*, px, relative, rgb,
};
use hex_session::service::{
    ExportControl, ExportFormat, ExportPublication, ExportSignal, Request, Stem,
};
use std::{path::Path, sync::mpsc::TryRecvError};

fn has_unbounded_export_tail(project: &hex_project::Project) -> bool {
    project.devices().any(|device| {
        !device.bypassed()
            && (device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                || matches!(
                    device.state().type_id().as_str(),
                    Ok("hex.utility" | "hex.eq" | "hex.eq8" | "hex.delay" | "hex.reverb")
                ))
    })
}

fn arrangement_export_end_frame(project: &hex_project::Project) -> u64 {
    let audio_end = project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .filter_map(|clip| clip.start().checked_add(clip.duration()))
        .max()
        .unwrap_or(0);
    let frozen_end = project
        .tracks()
        .iter()
        .filter_map(|track| track.frozen())
        .filter_map(|frozen| frozen.start.checked_add(frozen.duration))
        .max()
        .unwrap_or(0);
    let tempo = project.tempo_map();
    let midi_beats = project
        .tracks()
        .iter()
        .flat_map(|track| track.midi_clips())
        .filter_map(|clip| clip.start().raw().checked_add(clip.length().raw()))
        .map(hex_project::BeatTime::from_raw);
    let midi_end = midi_beats
        .clone()
        .max()
        .and_then(|last| {
            tempo.beat_to_frame(last).ok().or_else(|| {
                midi_beats
                    .filter_map(|beat| tempo.beat_to_frame(beat).ok())
                    .max()
            })
        })
        .unwrap_or(0);
    let content_end = audio_end.max(frozen_end).max(midi_end);
    if content_end > 0 {
        content_end
    } else {
        project.loop_region().map_or(0, |region| region.end())
    }
}

/// Resolve the export `(start, frames)` range from the active time selection or project.
/// Explicit time selections always win. When no time selection is active and an active
/// device has an unbounded tail (EQ, Utility, Delay, Reverb, VST3), use the explicit
/// full-arrangement content range so whole-project export succeeds cleanly.
fn resolve_export_range(
    project: Option<&hex_project::Project>,
    selection: Option<&hex_project::TimeRange>,
) -> (u64, Option<u64>) {
    if let Some(range) = selection {
        return (range.start(), Some(range.end() - range.start()));
    }
    if let Some(project) = project
        && has_unbounded_export_tail(project)
    {
        let end = arrangement_export_end_frame(project);
        if end > 0 {
            return (0, Some(end));
        }
    }
    (0, None)
}

impl EditorView {
    pub(super) fn selected_export_tracks(&self) -> Vec<Stem> {
        self.state().map_or_else(Vec::new, |state| {
            self.selected_track_ids()
                .into_iter()
                .filter_map(|id| {
                    state.project.track(id).map(|track| Stem {
                        id: hex_engine::OutputCaptureId::Track(id),
                        name: track.name().to_owned(),
                    })
                })
                .collect()
        })
    }

    fn export_project_is_current(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if self.project_generation == generation {
            return true;
        }
        self.persistence.export_dialog_open = false;
        self.error = Some("project changed while choosing export options".into());
        cx.notify();
        false
    }

    pub(super) fn export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.persistence.export_pending {
            self.cancel_export(cx);
            return;
        }
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.persistence.export_dialog_open {
            self.error = Some("an export is already pending".into());
            return;
        }
        if self.persistence.close_prompt_open || self.persistence.opening_project {
            self.error = Some("finish the current dialog before exporting".into());
            return;
        }
        self.persistence.export_dialog_open = true;
        // The selection is canonical frame timing, captured when requesting
        // the dialog. A time highlight never silently changes output scope.
        let range = self.normalized_time_selection();
        let (start, frames) = resolve_export_range(
            self.state().map(|state| state.project.as_ref()),
            range.as_ref(),
        );
        let detail = if range.is_some() {
            "exporting time selection · choose output scope explicitly."
        } else if frames.is_some() {
            "exporting full arrangement · drag a time selection for a custom range."
        } else {
            "time selection sets the range. choose output scope explicitly."
        };
        let selected = self.selected_track_ids();
        let returns: Vec<_> = self
            .state()
            .map(|state| {
                state
                    .project
                    .return_tracks()
                    .iter()
                    .map(|bus| hex_engine::OutputCaptureId::Return(bus.id()))
                    .collect()
            })
            .unwrap_or_default();
        let stems: Vec<_> = self
            .selected_export_tracks()
            .into_iter()
            .chain(self.state().into_iter().flat_map(|state| {
                state.project.return_tracks().iter().map(|bus| Stem {
                    id: hex_engine::OutputCaptureId::Return(bus.id()),
                    name: bus.name().to_owned(),
                })
            }))
            .collect();
        let handle = window.window_handle();
        let scope = window.prompt(
            PromptLevel::Info,
            "export output",
            Some(detail),
            &[
                PromptButton::cancel("cancel"),
                PromptButton::new("main mix"),
                PromptButton::new("selected tracks"),
                PromptButton::new("shared returns"),
                PromptButton::new("selected stems and shared returns"),
            ],
            cx,
        );
        let generation = self.project_generation;
        cx.spawn(async move |this, cx| {
            let choice = scope.await;
            let _ = this.update(cx, |view, cx| {
                if !view.export_project_is_current(generation, cx) {
                    return;
                }
                match choice {
                    Ok(1) => {
                        view.export_format_dialog(handle, start, frames, ExportSignal::Main, cx)
                    }
                    Ok(2) if !selected.is_empty() => view.export_format_dialog(
                        handle,
                        start,
                        frames,
                        ExportSignal::CapturedMix(
                            selected
                                .iter()
                                .copied()
                                .map(hex_engine::OutputCaptureId::Track)
                                .collect(),
                        ),
                        cx,
                    ),
                    Ok(3) if !returns.is_empty() => view.export_format_dialog(
                        handle,
                        start,
                        frames,
                        ExportSignal::CapturedMix(returns),
                        cx,
                    ),
                    Ok(4) if !selected.is_empty() => view.export_format_dialog(
                        handle,
                        start,
                        frames,
                        ExportSignal::Stems(stems),
                        cx,
                    ),
                    Ok(2..=4) => {
                        view.persistence.export_dialog_open = false;
                        view.error = Some("export output selection is empty".into());
                    }
                    _ => view.persistence.export_dialog_open = false,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Second native prompt: the sample format of the file or of every stem
    /// file. The choice is per export and is not saved in the project.
    fn export_format_dialog(
        &mut self,
        handle: AnyWindowHandle,
        start: u64,
        frames: Option<u64>,
        signal: ExportSignal,
        cx: &mut Context<Self>,
    ) {
        let mut buttons = vec![PromptButton::cancel("cancel")];
        buttons.extend(
            ExportFormat::ALL
                .iter()
                .map(|format| PromptButton::new(format_label(*format))),
        );
        let prompt = cx.update_window(handle, |_, window, cx| {
            window.prompt(
                PromptLevel::Info,
                "export format",
                Some(
                    "16-bit is dithered. 24-bit and float keep more resolution; float keeps overs.",
                ),
                &buttons,
                cx,
            )
        });
        let Ok(prompt) = prompt else {
            self.persistence.export_dialog_open = false;
            self.error = Some("export window closed before choosing a format".into());
            return;
        };
        let generation = self.project_generation;
        cx.spawn(async move |this, cx| {
            let choice = prompt.await;
            let _ = this.update(cx, |view, cx| {
                if !view.export_project_is_current(generation, cx) {
                    return;
                }
                match choice.ok().and_then(format_choice) {
                    Some(format) => {
                        view.export_path_dialog(handle, start, frames, signal, format, cx)
                    }
                    None => view.persistence.export_dialog_open = false,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_path_dialog(
        &mut self,
        handle: AnyWindowHandle,
        start: u64,
        frames: Option<u64>,
        signal: ExportSignal,
        format: ExportFormat,
        cx: &mut Context<Self>,
    ) {
        let generation = self.project_generation;
        let batch = matches!(&signal, ExportSignal::Stems(_));
        let Some(directory) = super::user_home_directory() else {
            self.persistence.export_dialog_open = false;
            self.error = Some("could not locate your user folder for export".into());
            cx.notify();
            return;
        };
        let document_path = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.as_deref());
        let suggested_name = suggested_export_name(document_path, format, batch);
        let response = cx.prompt_for_new_path(&directory, Some(&suggested_name));
        cx.spawn(async move |this, cx| {
            let path = match response.await {
                // Keep the exact native-confirmed path. Appending an extension
                // afterward could target a different existing, unconfirmed file.
                Ok(Ok(Some(path))) => path,
                picked => {
                    let _ = this.update(cx, |view, cx| {
                        view.persistence.export_dialog_open = false;
                        if let Ok(Err(error)) = picked {
                            view.error = Some(
                                hex_session::service::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )
                                .into(),
                            );
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            let problem = if path.as_os_str().len() > 4096 {
                Some("export path exceeds the 4096-byte limit".to_owned())
            } else if !batch && !extension_compatible(&path, format) {
                Some(format!(
                    "choose a filename ending in .{} for this format",
                    format.extension()
                ))
            } else {
                None
            };
            if let Some(problem) = problem {
                let _ = this.update(cx, |view, cx| {
                    view.persistence.export_dialog_open = false;
                    view.error = Some(problem.into());
                    cx.notify();
                });
                return;
            }
            let publication = if batch {
                Ok(ExportPublication::CreateNew)
            } else {
                let inspect = ExportPublication::defer_confirmed_save(path.clone());
                cx.background_executor()
                    .spawn(async move { inspect() })
                    .await
            };
            let _ = this.update(cx, |view, cx| {
                view.persistence.export_dialog_open = false;
                if !view.export_project_is_current(generation, cx) {
                    return;
                }
                let publication = match publication {
                    Ok(publication) => publication,
                    Err(error) => {
                        view.error = Some(
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string(),
                            )
                            .into(),
                        );
                        cx.notify();
                        return;
                    }
                };
                if super::device_panel::finalize_controls(view, cx) {
                    let control = ExportControl::default();
                    if view.enqueue_device_barrier(Request::ExportRange {
                        path,
                        start,
                        frames,
                        signal,
                        control: control.clone(),
                        format,
                        publication,
                        options: hex_session::service::ExportOptions::default(),
                    }) {
                        view.persistence.export_pending = true;
                        view.persistence.export_control = Some(control);
                        view.persistence.export_progress = None;
                        view.persistence.export_window = Some(handle);
                        view.status = "export requested".into();
                        view.error = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if self.persistence.export_pending
            && let Some(control) = &self.persistence.export_control
        {
            self.status = if control.cancel() {
                "cancelling export"
            } else {
                "export publication already started"
            }
            .into();
            cx.notify();
        }
    }

    pub(super) fn export_progress_indicator(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let control = self
            .persistence
            .export_control
            .as_ref()
            .filter(|_| self.persistence.export_pending)?;
        let cancelled = control.is_cancelled();
        let progress = self
            .persistence
            .export_progress
            .filter(|progress| progress.total_frames != 0);
        let label = match (cancelled, progress) {
            (true, _) => "cancelling export",
            (false, None) => "preparing export",
            (false, Some(progress)) if progress.processed_frames >= progress.total_frames => {
                "finishing export"
            }
            (false, Some(_)) => "exporting",
        };
        let fraction = progress.map(|progress| {
            (progress.processed_frames.min(progress.total_frames) as f64
                / progress.total_frames as f64) as f32
        });
        let active_theme = theme::ActiveTheme::get(cx);
        Some(
            div()
                .id("export-status-progress")
                .debug_selector(|| "export-status-progress".into())
                .flex_1()
                .min_w(px(88.0))
                .flex()
                .items_center()
                .gap_2()
                .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                .child(
                    div()
                        .debug_selector(|| "export-progress-track".into())
                        .w(px(96.0))
                        .min_w(px(24.0))
                        .h(px(4.0))
                        .overflow_hidden()
                        .bg(rgb(active_theme.color(PaletteRole::Border)))
                        .children(fraction.map(|fraction| {
                            div()
                                .debug_selector(|| "export-progress-fill".into())
                                .w(relative(fraction))
                                .h_full()
                                .bg(rgb(active_theme.color(PaletteRole::Primary)))
                        })),
                )
                .child(div().min_w(px(0.0)).truncate().child(theme::text(label)))
                .when(!cancelled, |indicator| {
                    indicator.child(
                        div()
                            .id("cancel-export")
                            .debug_selector(|| "cancel-export".into())
                            .flex_shrink_0()
                            .px_1()
                            .cursor_pointer()
                            .text_color(rgb(active_theme.color(PaletteRole::Primary)))
                            .child(theme::text("cancel"))
                            .on_click(cx.listener(|view, _, _, cx| view.cancel_export(cx))),
                    )
                }),
        )
    }

    pub(super) fn poll_export(&mut self, cx: &mut Context<Self>) -> bool {
        let progress = self
            .persistence
            .export_control
            .as_ref()
            .filter(|_| self.persistence.export_pending)
            .map(ExportControl::progress);
        let changed = self.persistence.export_progress != progress;
        self.persistence.export_progress = progress;
        match self.service.try_export_event() {
            Ok(event) => {
                self.persistence.export_pending = false;
                self.persistence.export_control = None;
                self.persistence.export_progress = None;
                // Native message bodies preserve case-sensitive recovery paths;
                // status chrome and the prompt normalize app text through theme::text.
                let recovery_message = match &event.result {
                    Ok(report) => {
                        let mut parts = Vec::new();
                        if let Some(path) = report.recovery_path.as_ref() {
                            parts.push(format!(
                                "previous file is preserved at {}",
                                hex_session::service::text::verbatim(path.display())
                            ));
                        }
                        if let Some(stage) = report.retained_stage.as_ref() {
                            parts.push(format!(
                                "staging path {} was not removed · inspect it before removing anything",
                                hex_session::service::text::verbatim(stage.display())
                            ));
                        }
                        (!parts.is_empty()).then(|| parts.join(" · "))
                    }
                    Err(error) => Some(error.to_string()),
                };
                if let (Some(handle), Some(message)) =
                    (self.persistence.export_window.take(), recovery_message)
                    && let Ok(response) = cx.update_window(handle, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Info,
                            "export result",
                            Some(&crate::theme::text(&message)),
                            &[PromptButton::new("ok")],
                            cx,
                        )
                    })
                {
                    cx.spawn(async move |_, _| {
                        let _ = response.await;
                    })
                    .detach();
                }
                match event.result {
                    Ok(report) => {
                        self.status = export_status(
                            event.revision,
                            report.frames,
                            report.clipped_samples,
                            report
                                .recovery_path
                                .map(|path| hex_session::service::text::verbatim(path.display())),
                            report
                                .retained_stage
                                .map(|path| hex_session::service::text::verbatim(path.display())),
                        );
                        self.error = None;
                    }
                    Err(error) => self.error = Some(error.to_string().into()),
                }
                true
            }
            Err(TryRecvError::Disconnected) if self.persistence.export_pending => {
                self.persistence.export_pending = false;
                self.persistence.export_control = None;
                self.persistence.export_progress = None;
                self.persistence.export_window = None;
                self.error = Some("export worker stopped".into());
                true
            }
            Err(_) => changed,
        }
    }
}

fn suggested_export_name(
    document_path: Option<&Path>,
    format: ExportFormat,
    batch: bool,
) -> String {
    let name = document_path
        .and_then(Path::file_stem)
        .and_then(|stem| stem.to_str())
        .unwrap_or("untitled");
    if batch {
        format!("{name}-stems")
    } else {
        format!("{name}.{}", format.extension())
    }
}

#[test]
fn export_suggests_the_saved_project_name_and_requested_format() {
    let project = Some(Path::new("/Projects/Original Folder/My Mix.v2.hex"));
    assert_eq!(
        suggested_export_name(project, ExportFormat::Pcm24, false),
        "My Mix.v2.wav"
    );
    assert_eq!(
        suggested_export_name(project, ExportFormat::Flac24, false),
        "My Mix.v2.flac"
    );
    assert_eq!(
        suggested_export_name(project, ExportFormat::Flac24, true),
        "My Mix.v2-stems"
    );
    assert_eq!(
        suggested_export_name(None, ExportFormat::Pcm16, false),
        "untitled.wav"
    );
}

fn extension_compatible(path: &std::path::Path, format: ExportFormat) -> bool {
    path.extension().is_none_or(|ext| {
        ext.to_str()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension()))
    })
}

#[test]
fn export_extension_tracks_encoding() {
    for format in ExportFormat::ALL {
        assert_eq!(
            extension_compatible(std::path::Path::new("x.FLAC"), format),
            format.is_flac()
        );
        assert_eq!(
            extension_compatible(std::path::Path::new("x.wav"), format),
            !format.is_flac()
        );
        assert!(extension_compatible(std::path::Path::new("x"), format));
    }
}

/// Lowercase format prompt button label.
fn format_label(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Pcm16 => "16-bit pcm",
        ExportFormat::Pcm24 => "24-bit pcm",
        ExportFormat::Float32 => "32-bit float",
        ExportFormat::Flac16 => "16-bit flac",
        ExportFormat::Flac24 => "24-bit flac",
    }
}

/// Format for a format prompt answer: index 0 is cancel, then
/// [`ExportFormat::ALL`] in button order.
fn format_choice(answer: usize) -> Option<ExportFormat> {
    answer
        .checked_sub(1)
        .and_then(|index| ExportFormat::ALL.get(index).copied())
}

/// Completed-export status line. Integer exports that clamped overs report the
/// clipped channel-sample count so a hot master is never silently flattened.
fn export_status(
    revision: u64,
    frames: u64,
    clipped_samples: u64,
    previous_file: Option<String>,
    retained_stage: Option<String>,
) -> String {
    let mut status = format!("exported rev {revision} · {frames} frames");
    match clipped_samples {
        0 => {}
        1 => status.push_str(" · 1 sample clipped"),
        count => status.push_str(&format!(" · {count} samples clipped")),
    }
    if let Some(path) = previous_file {
        status.push_str(&format!(" · previous file at {path}"));
    }
    if let Some(path) = retained_stage {
        status.push_str(&format!(" · inspect staging path at {path}"));
    }
    status
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod status_tests {
    use super::{ExportFormat, export_status, format_choice, format_label, resolve_export_range};

    #[test]
    fn resolve_export_range_uses_explicit_arrangement_end_for_unbounded_tail_devices() {
        let mut model =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Track(track) = model
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiTrack { name: "pad".into() },
            ))
            .unwrap()
        else {
            panic!("expected midi track");
        };
        model
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: hex_project::BeatTime::ZERO,
                    length: hex_project::BeatTime::from_quarters(4).unwrap(),
                },
            ))
            .unwrap();
        // Without unbounded-tail devices, no time selection keeps automatic range `(0, None)`.
        assert_eq!(resolve_export_range(Some(model.project()), None), (0, None));

        // Explicit time selection always wins.
        let sel = hex_project::TimeRange::new(vec![track], 12_000, 36_000).unwrap();
        assert_eq!(
            resolve_export_range(Some(model.project()), Some(&sel)),
            (12_000, Some(24_000))
        );

        // Adding an active unbounded-tail device (e.g. Reverb) switches whole-project
        // export to the explicit arrangement content range (4 beats @ 120 BPM = 96_000 frames).
        let reverb =
            hex_engine::default_native_device_state(hex_devices::reverb::REVERB_TYPE_ID).unwrap();
        let hex_project::Created::Device(device) = model
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: reverb,
                },
            ))
            .unwrap()
        else {
            panic!("expected device");
        };
        assert_eq!(
            resolve_export_range(Some(model.project()), None),
            (0, Some(96_000))
        );

        // Bypassing the unbounded-tail device restores automatic finite-tail sizing.
        model
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass { device },
            ))
            .unwrap();
        assert_eq!(resolve_export_range(Some(model.project()), None), (0, None));
    }

    #[test]
    fn format_prompt_answers_map_to_lowercase_labelled_formats_and_cancel() {
        assert_eq!(format_choice(0), None, "cancel");
        assert_eq!(format_choice(1), Some(ExportFormat::Pcm16));
        assert_eq!(format_choice(2), Some(ExportFormat::Pcm24));
        assert_eq!(format_choice(3), Some(ExportFormat::Float32));
        assert_eq!(format_choice(4), Some(ExportFormat::Flac16));
        assert_eq!(format_choice(5), Some(ExportFormat::Flac24));
        assert_eq!(format_choice(6), None);
        let labels: Vec<_> = ExportFormat::ALL.iter().map(|f| format_label(*f)).collect();
        assert_eq!(
            labels,
            [
                "16-bit pcm",
                "24-bit pcm",
                "32-bit float",
                "16-bit flac",
                "24-bit flac"
            ]
        );
        assert!(labels.iter().all(|label| *label == label.to_lowercase()));
    }

    #[test]
    fn export_status_reports_clipped_samples_only_when_present() {
        assert_eq!(
            export_status(3, 480, 0, None, None),
            "exported rev 3 · 480 frames"
        );
        assert_eq!(
            export_status(3, 480, 1, None, None),
            "exported rev 3 · 480 frames · 1 sample clipped"
        );
        assert_eq!(
            export_status(4, 2, 2, Some("/Old/Take.wav".into()), None),
            "exported rev 4 · 2 frames · 2 samples clipped · previous file at /Old/Take.wav"
        );
        assert_eq!(
            export_status(5, 2, 0, None, Some("/Tmp/.hex-export-1-0.tmp".into())),
            "exported rev 5 · 2 frames · inspect staging path at /Tmp/.hex-export-1-0.tmp"
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::clip_drag_ui_test;
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use hex_session::service::ExportProgress;

    #[gpui::test]
    fn export_scope_and_format_cannot_outlive_the_selected_project(cx: &mut TestAppContext) {
        let (project, _, _, _) = clip_drag_ui_test::midi_project();
        let (handle, editor) =
            clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
        for format in [false, true] {
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |view, cx| view.export_dialog(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            if format {
                cx.simulate_prompt_answer("main mix");
                cx.run_until_parked();
            }
            editor.update(cx, |view, _| view.project_generation += 1);
            cx.simulate_prompt_answer(if format { "16-bit pcm" } else { "main mix" });
            cx.run_until_parked();
            assert!(!cx.has_pending_prompt());
            assert!(!cx.did_prompt_for_new_path());
            editor.read_with(cx, |view, _| {
                assert!(!view.persistence.export_dialog_open && !view.persistence.export_pending);
                assert!(view.error.as_ref().unwrap().contains("project changed"));
            });
        }
    }

    #[gpui::test]
    fn export_dialog_cancel_reopen_starts_in_user_folder_and_native_save_needs_no_second_consent(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = clip_drag_ui_test::midi_project();
        let (handle, editor) =
            clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
        let begin = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |view, cx| view.export_dialog(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        };
        begin(cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("cancel");
        cx.run_until_parked();
        assert!(!editor.read_with(cx, |view, _| view.persistence.export_dialog_open));
        begin(cx);
        cx.simulate_prompt_answer("main mix");
        cx.run_until_parked();
        // Cancelling the format prompt ends the dialog without a path prompt.
        cx.simulate_prompt_answer("cancel");
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path());
        assert!(!editor.read_with(cx, |view, _| view.persistence.export_dialog_open));
        begin(cx);
        cx.simulate_prompt_answer("main mix");
        cx.run_until_parked();
        cx.simulate_prompt_answer("16-bit pcm");
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|directory| {
            assert_eq!(directory, crate::editor::user_home_directory().unwrap());
            None
        });
        cx.run_until_parked();
        assert!(!editor.read_with(cx, |view, _| view.persistence.export_dialog_open));
        begin(cx);
        cx.simulate_prompt_answer("main mix");
        cx.run_until_parked();
        cx.simulate_prompt_answer("24-bit pcm");
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| {
            Some(std::path::PathBuf::from(
                "/tmp/hex-nonexistent-export-parent/no-extension",
            ))
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        editor.read_with(cx, |view, _| {
            assert!(view.persistence.export_pending);
            assert!(!view.persistence.export_dialog_open);
            assert!(view.persistence.export_control.is_some());
        });
    }

    #[gpui::test]
    fn export_button_cancels_pending_control_without_opening_another_dialog(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = clip_drag_ui_test::midi_project();
        let (handle, editor) =
            clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
        let control = ExportControl::default();
        editor.update(cx, |view, _| {
            view.persistence.export_pending = true;
            view.persistence.export_control = Some(control.clone());
        });
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| view.export_dialog(window, cx))
        })
        .unwrap();
        assert!(control.is_cancelled());
        assert!(!cx.has_pending_prompt());
        assert!(!editor.read_with(cx, |view, _| view.persistence.export_dialog_open));
    }

    #[gpui::test]
    fn export_status_bar_draws_progress_and_its_cancel_button_targets_the_active_job(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = clip_drag_ui_test::midi_project();
        let (handle, editor) =
            clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(960.0), px(600.0)));
        let control = ExportControl::default();
        editor.update(cx, |view, cx| {
            view.persistence.export_pending = true;
            view.persistence.export_control = Some(control.clone());
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("export-progress-track").is_some());
        assert!(visual.debug_bounds("export-progress-fill").is_none());

        for (processed_frames, fraction) in [(25, 0.25), (75, 0.75), (125, 1.0)] {
            editor.update(cx, |view, cx| {
                view.persistence.export_progress = Some(ExportProgress {
                    processed_frames,
                    total_frames: 100,
                });
                cx.notify();
            });
            visual.run_until_parked();
            let track = visual.debug_bounds("export-progress-track").unwrap();
            let fill = visual.debug_bounds("export-progress-fill").unwrap();
            assert_eq!(fill.left(), track.left());
            assert!(
                (f32::from(fill.size.width) - f32::from(track.size.width) * fraction).abs() < 1.0
            );
        }
        assert!(visual.debug_bounds("editor-status-message").is_none());
        let cancel = visual.debug_bounds("cancel-export").unwrap();
        let bar = visual.debug_bounds("editor-status-bar").unwrap();
        assert!(cancel.right() <= bar.right());
        visual.simulate_click(cancel.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(control.is_cancelled());
        assert!(!cx.has_pending_prompt());
        assert!(visual.debug_bounds("cancel-export").is_none());

        editor.update(cx, |view, cx| {
            view.persistence.export_pending = false;
            assert!(view.poll_export(cx));
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("export-status-progress").is_none());
        assert!(visual.debug_bounds("editor-status-message").is_some());
    }
}
