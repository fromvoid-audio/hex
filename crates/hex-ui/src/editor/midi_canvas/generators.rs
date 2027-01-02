//! One native editor for a clip-local generator. Only the project owns sound.
//! The window coalesces drags while the preceding project edit is in flight.
use super::*;
use gpui::{AnyWindowHandle, Subscription, WindowBounds, WindowOptions};
use hex_project::{
    ClipId, MidiCommand, MidiNoteInsert, MidiSource,
    generator::{Control, Generator, Kind},
};
use std::sync::{Arc, atomic::Ordering::Acquire};

mod moves;
mod panel;

#[derive(Default)]
pub(in crate::editor) struct Ghosts {
    key: Option<((u64, ClipId), u64)>,
    notes: Arc<[MidiNoteInsert]>,
}

impl Ghosts {
    pub(super) fn get(
        &mut self,
        owner: (u64, ClipId),
        revision: u64,
        source: &MidiSource,
    ) -> Result<Arc<[MidiNoteInsert]>, hex_project::Invalid> {
        if self.key != Some((owner, revision)) {
            self.notes = source.generated_notes()?.into();
            self.key = Some((owner, revision));
        }
        Ok(self.notes.clone())
    }
}

struct Panel {
    editor: gpui::WeakEntity<EditorView>,
    generation: u64,
    clip: ClipId,
    record: bool,
    sliders: Vec<panel::Slider>,
    submitted: Option<Generator>,
    draft: Option<Generator>,
    message: Option<String>,
    focus: gpui::FocusHandle,
    _owner_closed: Subscription,
}

impl EditorView {
    pub(super) fn open_generators(&mut self, clip: ClipId, owner: &Window, cx: &mut Context<Self>) {
        let generation = self.project_generation;
        if let Some((previous, id, handle)) = self.midi_editor.generator_window.take() {
            if (previous, id) == (generation, clip)
                && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
            {
                self.midi_editor.generator_window = Some((generation, clip, handle));
                return;
            }
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        let editor = cx.entity();
        let owner = owner.window_handle();
        let options = WindowOptions {
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("midi generators".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(660.), px(382.)),
                cx,
            ))),
            window_min_size: Some(size(px(560.), px(362.))),
            ..Default::default()
        };
        // The native window draws synchronously and reads the editor. Release
        // the initiating editor update before opening it.
        cx.defer(move |cx| {
            let target = editor.clone();
            let result = cx.open_window(options, move |window, cx| {
                let handle = window.window_handle();
                let closed = cx.on_window_closed(move |cx| {
                    if !cx.windows().contains(&owner) {
                        close(handle, cx);
                    }
                });
                cx.new(|cx: &mut Context<Panel>| {
                    cx.observe(&editor, move |panel, editor, cx| {
                        let view = editor.read(cx);
                        if panel.source(view).is_none() {
                            close(handle, cx);
                            return;
                        }
                        if panel.submitted.is_some() && !view.edit_pending() {
                            panel.flush(cx);
                        }
                        cx.notify();
                    })
                    .detach();
                    cx.on_release(|panel, cx| {
                        if let Some(last) = panel.draft.take() {
                            let _ = panel.editor.update(cx, |view, cx| {
                                if panel.source(view).is_some() {
                                    view.enqueue_focused_source_edit(
                                        MidiCommand::SetMidiGenerator {
                                            clip: panel.clip,
                                            generator: Some(last),
                                        }
                                        .into(),
                                    );
                                    cx.notify();
                                }
                            });
                        }
                    })
                    .detach();
                    let focus = cx.focus_handle();
                    focus.focus(window);
                    Panel {
                        editor: editor.downgrade(),
                        generation,
                        clip,
                        record: false,
                        sliders: vec![],
                        submitted: None,
                        draft: None,
                        message: None,
                        focus,
                        _owner_closed: closed,
                    }
                })
            });
            target.update(cx, |view, cx| {
                match result {
                    Ok(handle) => {
                        view.midi_editor.generator_window = Some((generation, clip, handle.into()))
                    }
                    Err(error) => view.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
    }
}

fn close(handle: AnyWindowHandle, cx: &mut gpui::App) {
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, w, _| w.remove_window());
    });
}

impl Panel {
    fn source<'a>(&self, view: &'a EditorView) -> Option<&'a MidiSource> {
        (self.generation == view.project_generation && view.detail_clip_id() == Some(self.clip))
            .then(|| view.midi_clip())
            .flatten()
    }

    fn clock(&self, view: &EditorView) -> Option<BeatTime> {
        if view.audio_status()?.playing.load(Acquire) {
            view.midi_playhead_source_beat().map(BeatTime::from_raw)
        } else {
            None
        }
    }

    fn current<'a>(&'a self, source: &'a MidiSource) -> Option<&'a Generator> {
        self.draft
            .as_ref()
            .or(self.submitted.as_ref())
            .or_else(|| source.generator())
    }

    fn send(&mut self, command: MidiCommand, cx: &mut Context<Self>) -> bool {
        let accepted = self
            .editor
            .update(cx, |view, cx| {
                if self.source(view).is_none() || view.edit_pending() {
                    return false;
                }
                let ok = view.enqueue_focused_source_edit(command.into());
                cx.notify();
                ok
            })
            .unwrap_or(false);
        self.message = (!accepted).then(|| "wait for the current edit to finish".to_owned());
        cx.notify();
        accepted
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(source) = self.source(editor.read(cx)) else {
            return;
        };
        if let Some(sent) = self.submitted.take()
            && Some(&sent) != source.generator()
        {
            self.draft = None;
            self.message = Some("generator change was not applied · check the clip".into());
            return;
        }
        let Some(next) = self.draft.take() else {
            return;
        };
        if source.generator() != Some(&next)
            && self.send(
                MidiCommand::SetMidiGenerator {
                    clip: self.clip,
                    generator: Some(next.clone()),
                },
                cx,
            )
        {
            self.submitted = Some(next);
        }
    }

    fn change(&mut self, next: Generator, cx: &mut Context<Self>) {
        self.draft = Some(next);
        if self.submitted.is_none() {
            self.flush(cx);
        }
        cx.notify();
    }

    fn adjust(&mut self, control: Control, value: u8, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let view = editor.read(cx);
        let Some(source) = self.source(view) else {
            return;
        };
        let Some(mut g) = self.current(source).cloned() else {
            return;
        };
        let at = if self.record {
            let Some(beat) = self.clock(view) else {
                self.message = Some("play this clip to record moves".into());
                cx.notify();
                return;
            };
            Some(beat)
        } else {
            None
        };
        let cycle = source
            .looping()
            .then(|| (source.loop_start(), source.loop_end()));
        if let Err(e) = moves::adjust(&mut g, control, value, at, source.source_length(), cycle) {
            self.message = Some(e.0.to_owned());
            cx.notify();
        } else if self.current(source) != Some(&g) {
            self.message = None;
            self.change(g, cx);
        }
    }
}
