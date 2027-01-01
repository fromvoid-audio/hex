//! Selection-driven, in-place clip label editing. Drafts never mutate the project.
use super::{CancelClipName, CommitClipName, EditorMode, EditorView, RenameClip, browser_input};
use crate::theme;
use gpui::{
    App, AppContext, Context, Entity, KeyBinding, Subscription, Window, div, prelude::*, px, rgb,
    rgba,
};
use hex_project::{ClipId, Command, SessionCellContent};
use hex_session::service::Request;
use hex_widgets::TextInput;

/// Shared title geometry; time-selection handles keep their own independent zones.
pub(super) const CLIP_NAME_HEIGHT: f32 = 14.0;

/// A notched header reserves a quarter rem on the left and six points on
/// the right. The -1px header insets add two points, and two device pixels
/// conservatively cover layout rounding. Use the real lane width from this
/// prepaint so an earlier narrow window cannot suppress a visible label.
pub(super) fn notched_label_is_clipped(width: f32, rem: f32, scale: f32) -> bool {
    width > 0.0 && scale > 0.0 && width + 2.0 + 2.0 / scale <= rem * 0.25 + 6.0
}

pub(super) fn instance_tooltip(_: &mut Window, cx: &mut App) -> gpui::AnyView {
    cx.new(|_| super::transport::MiniTooltip {
        kind: crate::tooltips::Kind::Identification,
        description: "clip instance · content edits affect all instances · shift+i to make unique"
            .into(),
    })
    .into()
}

pub(super) struct NameEdit {
    pub(super) clip: ClipId,
    generation: u64,
    revision: u64,
    original: String,
    input: Entity<TextInput>,
    _blur: Subscription,
}

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "secondary-r",
            RenameClip,
            Some("hex_editor && !hex_text_editing"),
        ),
        KeyBinding::new("enter", CommitClipName, Some("hex_clip_name")),
        KeyBinding::new("escape", CancelClipName, Some("hex_clip_name")),
    ]);
}
pub(super) struct ClipNameHeader<'a> {
    pub track: hex_project::TrackId,
    pub clip: ClipId,
    pub name: &'a str,
    pub fill: u32,
    pub active: bool,
    pub notched: bool,
}

struct ClipNameStrip {
    track: hex_project::TrackId,
    clip: ClipId,
    label: Option<gpui::AnyElement>,
    fill: u32,
    active: bool,
    interactive: bool,
    on_backdrop: bool,
    notched: bool,
}

impl EditorView {
    pub(super) fn reconcile_clip_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = &self.interaction.clip_name_edit {
            super::browser_input::restyle(&edit.input, cx);
        }
        if let Some(edit) = &self.interaction.clip_name_edit
            && (edit.generation != self.project_generation
                || self.clip_name_target() != Some(edit.clip)
                || !self.state.as_ref().is_some_and(|s| {
                    s.revision == edit.revision
                        && s.project.clip_name(edit.clip) == Some(edit.original.as_str())
                }))
        {
            let focused = edit.input.read(cx).focus_handle().is_focused(window);
            self.interaction.clip_name_edit = None;
            if focused {
                self.focus.focus(window);
            }
        }
    }

    fn clip_name_target(&self) -> Option<ClipId> {
        if self.mode == EditorMode::Session {
            let (track, scene) = self.session_grid.selected_cell?;
            match self.state.as_ref()?.project.session_cell(track, scene)? {
                SessionCellContent::Audio(c) => Some(c.id()),
                SessionCellContent::Midi(c) => Some(c.id()),
                SessionCellContent::Stop => None,
            }
        } else {
            self.selected_clip
        }
    }
    pub(super) fn begin_clip_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(clip) = self.clip_name_target()
            && self.is_clip_locked_by_bounce(clip)
        {
            self.error = Some(super::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR.into());
            cx.notify();
            return;
        }
        if self.edit_pending()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || self.interaction.clip_name_edit.is_some()
            || self.tracks.name.is_editing()
        {
            return;
        }
        let Some(clip) = self.clip_name_target() else {
            self.begin_lane_name(window, cx);
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(name) = state.project.clip_name(clip) else {
            return;
        };
        let original = name.to_owned();
        let revision = state.revision;
        let input = cx.new(|cx| browser_input::name(original.clone(), cx));
        let focus = input.read(cx).focus_handle().clone();
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            // Preserve the newly clicked control's focus.
            view.commit_clip_name(cx);
        });
        self.interaction.clip_name_edit = Some(NameEdit {
            clip,
            generation: self.project_generation,
            revision,
            original,
            input,
            _blur: blur,
        });
        focus.focus(window);
        cx.notify();
    }
    fn commit_clip_name(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.interaction.clip_name_edit.take() else {
            return;
        };
        let name = edit.input.read(cx).text().to_owned();
        if edit.generation == self.project_generation
            && self.state.as_ref().is_some_and(|s| {
                s.revision == edit.revision
                    && s.project.clip_name(edit.clip) == Some(edit.original.as_str())
            })
            && !self.edit_pending()
            && name != edit.original
        {
            if name.trim().is_empty() {
                self.error = Some("clip name must not be empty".into());
            } else {
                self.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::RenameClip {
                        clip: edit.clip,
                        name,
                    },
                )));
            }
        }
        cx.notify();
    }
    /// Match the existing Enter/blur commit law, but keep a refused draft
    /// visible when a project replacement is requested.
    pub(super) fn finalize_clip_name_for_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edit) = &self.interaction.clip_name_edit else {
            return true;
        };
        let name = edit.input.read(cx).text();
        if self.edit_pending()
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
            || edit.generation != self.project_generation
            || !self.state.as_ref().is_some_and(|state| {
                state.revision == edit.revision
                    && state.project.clip_name(edit.clip) == Some(edit.original.as_str())
            })
            || name.trim().is_empty()
            || name.len() > hex_project::MAX_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            self.error =
                Some("finish or cancel the current name edit before opening a project".into());
            return false;
        }
        self.finish_clip_name(true, window, cx);
        true
    }
    pub(super) fn finish_clip_name(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if commit {
            self.commit_clip_name(cx);
        } else {
            self.interaction.clip_name_edit = None;
        }
        self.focus.focus(window);
        cx.notify();
    }
    pub(super) fn clip_has_alias(&self, clip: ClipId) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.project.clip_alias(clip).is_some())
    }

    pub(super) fn clip_alias_indicator(
        &self,
        clip: ClipId,
        fill: u32,
        active: bool,
        theme: impl theme::ThemeSource,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if !self.clip_has_alias(clip) {
            return None;
        }
        let ink = rgb(theme::clip_activity_text(theme, fill, active));
        Some(
            div()
                .id(("clip-alias", clip.value()))
                .debug_selector(move || format!("clip-alias-{}", clip.value()))
                .absolute()
                .right(px(2.0))
                .top(px(2.0))
                .w(px(10.0))
                .h(px(10.0))
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(3.0))
                        .w(px(7.0))
                        .h(px(6.0))
                        .border_1()
                        .border_color(ink)
                        .rounded(px(1.0)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(3.0))
                        .top(px(0.0))
                        .w(px(7.0))
                        .h(px(6.0))
                        .border_1()
                        .border_color(ink)
                        .rounded(px(1.0)),
                )
                .tooltip(instance_tooltip),
        )
    }

    pub(super) fn clip_name_label(&self, clip: ClipId, name: &str) -> gpui::AnyElement {
        if let Some(edit) = &self.interaction.clip_name_edit
            && edit.clip == clip
            && edit.generation == self.project_generation
        {
            return div()
                .id(("clip-name-editor", clip.value()))
                .flex_1()
                .min_w_0()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(edit.input.clone())
                .into_any_element();
        }
        clip_name_text(name)
            .debug_selector(move || format!("clip-name-label-{}", clip.value()))
            .into_any_element()
    }
    pub(super) fn clip_name_header(
        &self,
        track: hex_project::TrackId,
        clip: ClipId,
        name: &str,
        fill: u32,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.clip_name_strip(
            ClipNameStrip {
                track,
                clip,
                label: Some(self.clip_name_label(clip, name)),
                fill,
                active,
                interactive: true,
                on_backdrop: false,
                notched: false,
            },
            cx,
        )
    }

    pub(super) fn clip_name_is_editing(&self, clip: ClipId) -> bool {
        self.interaction
            .clip_name_edit
            .as_ref()
            .is_some_and(|edit| edit.clip == clip && edit.generation == self.project_generation)
    }

    pub(super) fn narrow_clip_header(
        &self,
        track: hex_project::TrackId,
        clip: ClipId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let header = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(CLIP_NAME_HEIGHT))
            .id(("clip-name", clip.value()))
            .debug_selector(move || format!("clip-name-{}", clip.value()));
        self.bind_clip_name_click(header, track, clip, cx)
    }

    /// The canonical frame paints the same header fill under this content.
    pub(super) fn clip_name_header_on_backdrop(
        &self,
        header: ClipNameHeader<'_>,
        label_clipped: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let omit_label = header.notched && label_clipped && !self.clip_name_is_editing(header.clip);
        let label = (!omit_label).then(|| self.clip_name_label(header.clip, header.name));
        self.clip_name_strip(
            ClipNameStrip {
                track: header.track,
                clip: header.clip,
                label,
                fill: header.fill,
                active: header.active,
                interactive: true,
                on_backdrop: true,
                notched: header.notched,
            },
            cx,
        )
    }

    pub(super) fn clip_name_preview_header(
        &self,
        header: ClipNameHeader<'_>,
        on_backdrop: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.clip_name_strip(
            ClipNameStrip {
                track: header.track,
                clip: header.clip,
                label: Some(self.clip_name_label(header.clip, header.name)),
                fill: header.fill,
                active: header.active,
                interactive: false,
                on_backdrop,
                notched: header.notched,
            },
            cx,
        )
    }
    pub(super) fn clip_name_drag_header(
        &self,
        clip: ClipId,
        name: &str,
        fill: u32,
        active: bool,
        on_backdrop: bool,
        theme: impl theme::ThemeSource,
    ) -> gpui::Stateful<gpui::Div> {
        passive_name_header(theme, name, fill, active, on_backdrop)
            .id(("clip-drag-name", clip.value()))
            .debug_selector(move || format!("clip-drag-name-{}", clip.value()))
    }

    fn clip_name_strip(
        &self,
        strip: ClipNameStrip,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ClipNameStrip {
            track,
            clip,
            label,
            fill,
            active,
            interactive,
            on_backdrop,
            notched,
        } = strip;
        clip_name_surface(&*cx, fill, active)
            .when(on_backdrop, |header| header.bg(gpui::transparent_black()))
            .id(("clip-name", clip.value()))
            .debug_selector(move || format!("clip-name-{}", clip.value()))
            .when(interactive, |header| {
                self.bind_clip_name_click(header, track, clip, cx)
            })
            .when(notched, |header| header.pr(px(6.0)))
            .when(self.clip_has_alias(clip), |header| {
                header.pr(px(if notched { 20.0 } else { 15.0 }))
            })
            .children(label)
            .children(
                self.clip_alias_indicator(clip, fill, active, &*cx)
                    .map(|indicator| indicator.when(notched, |indicator| indicator.right(px(7.0)))),
            )
    }

    fn bind_clip_name_click(
        &self,
        header: gpui::Stateful<gpui::Div>,
        track: hex_project::TrackId,
        clip: ClipId,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        header.cursor_pointer().on_click(cx.listener(
            move |view, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                if view.clip_name_is_editing(clip) {
                    return;
                }
                if view.interaction.clip_name_edit.is_some() {
                    view.finish_clip_name(true, window, cx);
                }
                view.select_clip_header(track, clip, event.modifiers(), window, cx);
                view.focus.focus(window);
                cx.notify();
            },
        ))
    }
}

/// A passive caption without an authored identity; clip and sample callers add
/// only their own diagnostic IDs. It never mounts a live rename input.
pub(super) fn passive_name_header(
    theme: impl theme::ThemeSource,
    name: &str,
    fill: u32,
    active: bool,
    on_backdrop: bool,
) -> gpui::Div {
    clip_name_surface(theme, fill, active)
        .when(on_backdrop, |header| {
            header.bg(gpui::transparent_black()).pr(px(6.0))
        })
        .child(clip_name_text(name))
}

fn clip_name_surface(theme: impl theme::ThemeSource, fill: u32, active: bool) -> gpui::Div {
    let text = theme::clip_activity_text(theme, fill, active);
    div()
        .absolute()
        .top(px(-1.0))
        .left(px(-1.0))
        .right(px(-1.0))
        .h(px(CLIP_NAME_HEIGHT))
        .flex()
        .items_center()
        .px_1()
        .overflow_hidden()
        .text_xs()
        .line_height(px(14.0))
        .bg(rgb(fill))
        .border_b_1()
        .border_color(rgba((text << 8) | 0x70))
        .text_color(rgb(text))
}

// A passive drag clone must never mount the live rename input a second time.
fn clip_name_text(name: &str) -> gpui::Div {
    clip_name_text_surface().child(theme::text(name))
}

fn clip_name_text_surface() -> gpui::Div {
    div().min_w_0().flex_1().truncate()
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use std::sync::Arc;

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn clipped_arrangement_title_restores_visible_text_and_keeps_rename_across_zoom(
        cx: &mut TestAppContext,
    ) {
        use crate::editor::{
            rendered_test_fixture::editor_window_with_timeline, viewport::Viewport,
        };

        cx.use_native_text_system().expect("native text shaping");
        cx.update(|app| {
            theme::load_fonts(app).expect("bundled ioskeley mono");
            crate::editor::bind_editor_keys(app);
        });
        let (project, track, _, clip) = audio_project();
        let mut model = hex_project::Editor::new(project, 8).unwrap();
        model
            .execute(Command::from(hex_project::ClipCommand::RenameClip {
                clip,
                name: "vox".into(),
            }))
            .unwrap();
        let project = model.project().clone();
        let duration = project.clip(clip).expect("audio fixture clip").duration();
        let (handle, editor) = editor_window_with_timeline(cx, project, Arc::default(), 96_000_000);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        let wide = Viewport::fit(384_000);
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.viewport = Some(wide);
                view.audio_detail.clip_view_open = true;
                view.device_panel.active = false;
                view.select_arrangement_clip(track, clip);
                view.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();

        let name: &'static str =
            Box::leak(format!("clip-name-label-{}", clip.value()).into_boxed_str());
        let body: &'static str =
            Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
        // The inspector must paint the three-letter custom label, not missing.wav.
        assert_eq!(
            visual.rendered_monochrome_colors("audio-clip-name").len(),
            3
        );
        let wide_bounds = visual.debug_bounds(name).expect("expanded title label");
        let wide_glyphs = visual.rendered_monochrome_colors(name);
        assert!(wide_bounds.size.width > px(0.0) && !wide_glyphs.is_empty());
        let compact = editor.read_with(&visual, |view, _| {
            let lane = view
                .timeline_caches
                .drag_lanes
                .get(&track)
                .expect("resolved audio lane");
            Viewport::fit((duration as f64 * f64::from(lane.width) / 4.5).round() as u64)
        });
        let zoom = |visual: &mut VisualTestContext, viewport| {
            editor.update(visual, |view, cx| {
                view.viewport = Some(viewport);
                cx.notify();
            });
            visual.run_until_parked();
        };

        zoom(&mut visual, compact);
        let compact_body = visual.debug_bounds(body).expect("detailed compact clip");
        assert!(compact_body.size.width > px(2.0) && compact_body.size.width <= px(6.0));
        assert!(visual.debug_bounds(name).is_none());
        let header = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
        assert!(
            visual
                .debug_bounds(header)
                .unwrap()
                .intersects(&compact_body)
        );
        assert!(visual.rendered_monochrome_colors(header).is_empty());

        zoom(&mut visual, wide);
        assert_eq!(visual.debug_bounds(name), Some(wide_bounds));
        assert_eq!(visual.rendered_monochrome_colors(name), wide_glyphs);

        zoom(&mut visual, compact);
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.interaction
                    .clip_name_edit
                    .as_ref()
                    .map(|edit| edit.clip),
                Some(clip)
            );
        });
        zoom(&mut visual, wide);
        let input = visual
            .debug_bounds("clip-name-input")
            .expect("expanded rename input");
        assert!(input.size.width > px(0.0));
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.interaction.clip_name_edit.is_none());
            assert_eq!(view.selected_clip, Some(clip));
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });
        assert_eq!(visual.rendered_monochrome_colors(name), wide_glyphs);
    }

    #[gpui::test]
    fn click_selects_header_cmd_r_edits_in_place_and_escape_cancels(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, _, clip) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            editor.read_with(cx, |v, cx| v.browser.search.read(cx).focus(window))
        });
        visual.run_until_parked();
        let selector = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
        let header = visual.debug_bounds(selector).expect("visible name strip");
        visual.simulate_mouse_down(header.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(header.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |v, _| assert_eq!(v.selected_clip, Some(clip)));
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        let input = visual
            .debug_bounds("clip-name-input")
            .expect("in-place input");
        assert!(header.intersects(&input));
        visual.simulate_input("Verse S 🎹");
        visual.simulate_keystrokes("space l backspace");
        editor.read_with(cx, |v, cx| {
            assert_eq!(
                v.interaction
                    .clip_name_edit
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .text(),
                "Verse S 🎹 "
            );
            assert!(
                !v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed()
            );
            assert!(v.test_probes.last_enqueued_edit.is_none());
            assert!(v.test_probes.last_transport_command.is_none());
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        editor.read_with(cx, |v, _| {
            assert!(v.interaction.clip_name_edit.is_none());
            assert_eq!(
                v.state.as_ref().unwrap().project.clip_name(clip),
                Some("missing")
            );
            assert!(v.test_probes.last_enqueued_edit.is_none());
        });
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        visual.simulate_input("Chorus");
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |v, _| assert!(matches!(v.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_clip()), Some(hex_project::ClipCommand::RenameClip {clip: id, name}) if *id==clip && name=="Chorus")));
    }

    #[gpui::test]
    fn midi_and_session_sources_show_inline_drafts_without_launching(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, _, clip) = crate::editor::clip_drag_ui_test::midi_project();
        let (_, preview) =
            hex_engine::compile::project_with_midi_preview(&project, &Default::default()).unwrap();
        let (handle, editor) = editor_window(cx, project.clone(), Arc::new(preview));
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.set_selected_clip(track, clip, window, cx);
                v.focus.focus(window);
                cx.notify();
            })
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        assert!(visual.debug_bounds("clip-name-input").is_some());
        visual.simulate_keystrokes("escape");
        // Both source types use their existing Session label slot.
        let mut canonical = hex_project::Editor::new(project, 8).unwrap();
        let hex_project::Created::Scene(midi_scene) = canonical
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        canonical
            .execute(Command::from(
                hex_project::ClipCommand::CopyArrangementMidiToSession {
                    source: clip,
                    scene: midi_scene,
                },
            ))
            .unwrap();
        let hex_project::Created::Imported {
            clip: audio,
            track: audio_track,
            ..
        } = canonical
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: "missing.wav".into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("audio")
        };
        let hex_project::Created::Scene(audio_scene) = canonical
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        canonical
            .execute(Command::from(
                hex_project::ClipCommand::CopyArrangementAudioClipToSession {
                    source: audio,
                    scene: audio_scene,
                },
            ))
            .unwrap();
        // Each installed snapshot gets a new revision, as real project updates do,
        // so the Session projection rebuilds and includes the imported track.
        for (revision, (track, scene)) in
            (2..).zip([(track, midi_scene), (audio_track, audio_scene)])
        {
            visual.update(|window, cx| {
                editor.update(cx, |v, cx| {
                    v.state = Some(Arc::new(hex_session::service::ViewState {
                        canonical_audio_source: None,
                        comparison_audio: None,
                        project: Arc::new(canonical.project().clone()),
                        waveforms: Default::default(),
                        source_overviews: Default::default(),
                        audio_clip_waveforms: Default::default(),
                        midi_preview: Arc::default(),
                        gain_preview: Ok(Arc::default()),
                        timeline_frames: 384_000,
                        can_undo: false,
                        can_redo: false,
                        revision,
                        unsaved: false,
                        document_path: None,
                    }));
                    v.mode = EditorMode::Session;
                    v.session_grid.selected_cell = Some((track, scene));
                    v.focus.focus(window);
                    cx.notify();
                })
            });
            visual.run_until_parked();
            visual.simulate_keystrokes("secondary-r");
            visual.run_until_parked();
            let input = visual
                .debug_bounds("clip-name-input")
                .expect("session inline editor");
            visual.simulate_mouse_down(input.center(), MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(input.center(), MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            editor.read_with(cx, |v, _| {
                assert!(v.interaction.clip_name_edit.is_some());
                assert!(v.test_probes.last_transport_command.is_none());
            });
            visual.simulate_keystrokes("escape");
        }
    }

    #[gpui::test]
    fn stale_rename_never_changes_a_new_generation(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, _, clip) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.set_selected_clip(track, clip, window, cx);
                v.focus.focus(window);
            })
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        visual.simulate_input("stale");
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.project_generation += 1;
                v.finish_clip_name(true, window, cx);
                assert!(v.test_probes.last_enqueued_edit.is_none());
            })
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "clip_header_color_tests.rs"]
mod color_tests;
