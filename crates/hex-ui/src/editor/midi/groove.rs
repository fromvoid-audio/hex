//! A copied groove holds only sixteenth-note phase deviations and accents.
//! Each destination note is edited once, even when its source repeats.
use super::quantize::{first_onset, preserve_gates, shifted_note_start};
use crate::{
    context_menu::MenuItem,
    editor::{EditorView, ViewState, context_menu::EditorContextAction},
};
use gpui::Context;
use hex_project::{BeatTime, ClipId, Invalid, MidiClip, MidiCommand, MidiNoteUpdate, TempoMap};
use hex_session::service::Request;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const STEP: u64 = BeatTime::ONE.raw() / 4;

#[derive(Default)]
pub(in crate::editor) struct Clipboard {
    template: Option<Template>,
    pending: Option<Arc<AtomicBool>>,
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        if let Some(flag) = self.pending.take() {
            flag.store(true, Ordering::Release)
        }
    }
}

struct Template {
    steps: u64,
    hits: BTreeMap<u64, (i128, u8)>,
}

fn nearest(raw: u64) -> u64 {
    raw / STEP + u64::from(raw % STEP >= STEP / 2)
}

impl Template {
    fn new(length: u64) -> Self {
        Self {
            steps: nearest(length).max(1),
            hits: BTreeMap::new(),
        }
    }
    fn add(&mut self, raw: u64, velocity: u8) {
        let line = nearest(raw);
        let hit = (
            i128::from(raw) - i128::from(line) * i128::from(STEP),
            velocity,
        );
        self.hits
            .entry(line % self.steps)
            .and_modify(|existing| {
                if velocity > existing.1 {
                    *existing = hit
                }
            })
            .or_insert(hit);
    }

    fn from_midi(clip: &MidiClip) -> Result<Self, Invalid> {
        let playback = clip.source_playback()?;
        let length = if clip.looping() {
            clip.loop_end()
                .raw()
                .saturating_sub(clip.loop_start().raw())
                .min(clip.length().raw())
        } else {
            clip.length().raw()
        };
        let mut template = Self::new(length);
        for note in clip.notes().iter().filter(|n| n.active()) {
            if let Some(hit) = first_onset(playback, note.start(), note.duration())? {
                template.add(hit.timeline_start().raw(), note.velocity());
            }
        }
        Ok(template)
    }

    fn from_audio(
        samples: &[[f32; 2]],
        rate: u32,
        start: u64,
        tempo: &TempoMap,
        cancel: &AtomicBool,
    ) -> Result<Self, Invalid> {
        let origin = tempo.frame_to_beat(start)?.raw();
        let beat = |offset| {
            tempo
                .frame_to_beat(
                    start
                        .checked_add(offset)
                        .ok_or(Invalid("groove position overflow"))?,
                )
                .map(|b| b.raw().saturating_sub(origin))
        };
        let mut template = Self::new(beat(samples.len() as u64)?);
        let onsets =
            hex_engine::detect_transients(samples, rate, &mut || cancel.load(Ordering::Acquire))
                .map_err(|_| Invalid("could not detect groove transients"))?;
        for offset in onsets {
            if cancel.load(Ordering::Acquire) {
                return Err(Invalid("groove capture cancelled"));
            }
            // The spectral detector can report slightly after the attack.
            let first = (offset as usize).saturating_sub((rate / 400) as usize);
            let Some(tail) = samples.get(first..) else {
                continue;
            };
            let peak = tail
                .iter()
                .take((rate / 50) as usize)
                .flatten()
                .fold(0.0_f32, |v, s| v.max(s.abs()));
            if peak > 0.0 {
                template.add(
                    beat(offset)?,
                    (peak.sqrt() * 127.0).round().clamp(1.0, 127.0) as u8,
                );
            }
        }
        Ok(template)
    }

    fn updates(&self, clip: &MidiClip, strength: u8) -> Result<Vec<MidiNoteUpdate>, Invalid> {
        if strength > 100 {
            return Err(Invalid("groove strength must be between 0 and 100 percent"));
        }
        let mut changes = Vec::new();
        let playback = clip.source_playback()?;
        for note in clip.notes().iter().filter(|n| n.active()) {
            let Some(hit) = first_onset(playback, note.start(), note.duration())? else {
                continue;
            };
            let raw = hit.timeline_start().raw();
            let line = nearest(raw);
            let Some(&(offset, accent)) = self.hits.get(&(line % self.steps)) else {
                continue;
            };
            let delta = (i128::from(line) * i128::from(STEP) + offset - i128::from(raw))
                * i128::from(strength)
                / 100;
            let start = shifted_note_start(playback, note, hit, delta)?.unwrap_or(note.start());
            let amount = u32::from(strength);
            let velocity =
                ((u32::from(note.velocity()) * (100 - amount) + u32::from(accent) * amount + 50)
                    / 100) as u8;
            if start != note.start() || velocity != note.velocity() {
                changes.push(MidiNoteUpdate {
                    note: note.id(),
                    start,
                    duration: note.duration(),
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity,
                });
            }
        }
        preserve_gates(
            clip.source(),
            changes,
            "groove would overlap notes on the same pitch",
        )
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct Action {
    generation: u64,
    revision: u64,
    clip: ClipId,
    strength: Option<u8>,
}
impl Action {
    pub(in crate::editor) fn current(self, view: &EditorView) -> bool {
        self.generation == view.project_generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
    }
}

pub(in crate::editor) fn append(
    items: &mut Vec<MenuItem<EditorContextAction>>,
    state: &ViewState,
    clipboard: &Clipboard,
    generation: u64,
    clip: ClipId,
) {
    let midi = state.project.midi_clip(clip).is_some();
    if !midi && state.project.clip(clip).is_none() {
        return;
    }
    let mut add = |label, strength| {
        items.push(MenuItem {
            label,
            swatch: None,
            checked: false,
            action: EditorContextAction::Groove(Action {
                generation,
                revision: state.revision,
                clip,
                strength,
            }),
        })
    };
    add("copy groove", None);
    if midi && clipboard.template.is_some() {
        for (label, strength) in [
            ("apply groove · 25%", 25),
            ("apply groove · 50%", 50),
            ("apply groove · 75%", 75),
            ("apply groove · 100%", 100),
        ] {
            add(label, Some(strength));
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn groove_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if !action.current(self) || self.edit_pending() || self.any_recording_blocks_edits() {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let clip = action.clip;
        if let Some(strength) = action.strength {
            if let Some(template) = &self.midi_editor.groove.template
                && let Some(target) = state.project.midi_clip(clip)
            {
                match template.updates(target, strength) {
                    Ok(notes) if !notes.is_empty() => {
                        self.enqueue(Request::Edit(
                            MidiCommand::UpdateMidiNotes { clip, notes }.into(),
                        ));
                    }
                    Ok(_) => self.status = "no matching groove changes".into(),
                    Err(error) => self.error = Some(error.0.into()),
                }
            }
        } else {
            self.midi_editor.groove = Clipboard::default();
            if let Some(source) = state.project.midi_clip(clip) {
                self.receive_groove(Template::from_midi(source));
            } else if let Some(source) = state.project.clip(clip) {
                let audio = state
                    .waveforms
                    .get(&source.asset())
                    .and_then(|w| w.resident_source_pcm())
                    .filter(|a| {
                        a.sample_rate() == state.project.sample_rate()
                            && source.audio_edit().is_none()
                            && !source.looping()
                            && source.source_phase() == 0
                    })
                    .cloned();
                let Some(audio) = audio else {
                    self.error = Some(
                        "copy groove needs plain resident audio · bounce the clip first".into(),
                    );
                    cx.notify();
                    return;
                };
                let start = source.start();
                let first = source.source_offset() as usize;
                let end = first.saturating_add(source.duration() as usize);
                let tempo = state.project.tempo_map().clone();
                let flag = Arc::new(AtomicBool::new(false));
                self.midi_editor.groove.pending = Some(Arc::clone(&flag));
                self.status = "detecting groove…".into();
                let task = cx.background_executor().spawn(async move {
                    let result = audio
                        .frames()
                        .get(first..end)
                        .ok_or(Invalid("groove selection exceeds the source"))
                        .and_then(|samples| {
                            Template::from_audio(samples, audio.sample_rate(), start, &tempo, &flag)
                        });
                    (flag, result)
                });
                cx.spawn(async move |this, cx| {
                    let (flag, result) = task.await;
                    let _ = this.update(cx, |v, cx| {
                        if !flag.load(Ordering::Acquire)
                            && v.midi_editor
                                .groove
                                .pending
                                .as_ref()
                                .is_some_and(|p| Arc::ptr_eq(&flag, p))
                        {
                            v.midi_editor.groove.pending = None;
                            if action.current(v) {
                                v.receive_groove(result)
                            } else {
                                v.status = "groove cancelled · project changed".into()
                            }
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn receive_groove(&mut self, result: Result<Template, Invalid>) {
        match result {
            Ok(template) if !template.hits.is_empty() => {
                self.status = format!("groove copied · {} steps with accents", template.hits.len());
                self.midi_editor.groove.template = Some(template);
            }
            Ok(_) => self.error = Some("no active notes or transients found".into()),
            Err(error) => self.error = Some(error.0.into()),
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::TestAppContext;
    use hex_project::{MidiNoteInsert, NoteExpression, Project};

    fn note(raw: u64, pitch: u8, velocity: u8) -> MidiNoteInsert {
        MidiNoteInsert {
            active: true,
            start: BeatTime::from_raw(raw),
            duration: BeatTime::from_raw(STEP / 8),
            pitch,
            velocity,
            channel: 2,
        }
    }

    #[gpui::test]
    fn copying_midi_groove_blends_strength_preserves_expression_and_undo(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, clip) = fixture(cx);
        let track = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
        for command in [
            MidiCommand::AddMidiNotes {
                clip,
                notes: vec![note(STEP, 60, 40)],
            },
            MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::ONE,
                notes: vec![
                    note(STEP + STEP / 4, 62, 90),
                    note(STEP + STEP / 4, 64, 100),
                ],
            },
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command.into())))
            });
            pump(&editor, &mut visual);
        }
        let id = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_clip(clip)
                .unwrap()
                .notes()[0]
                .id()
        });
        let expression = NoteExpression {
            pitch_offset_cents: 17,
            timbre: 43,
            pressure: 88,
        };
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::SetMidiNoteExpression {
                        clip,
                        note: id,
                        expression,
                        points: vec![]
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                let source = v
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .midi_clips()[1]
                    .id();
                let mut menu_action =
                    |v: &mut EditorView, id, label: &str, cx: &mut Context<EditorView>| {
                        v.open_clip_context_menu(
                            gpui::point(gpui::px(80.), gpui::px(80.)),
                            track,
                            id,
                            window,
                            cx,
                        );
                        let item = v
                            .interaction
                            .context_menu
                            .as_ref()
                            .unwrap()
                            .items
                            .iter()
                            .find(|item| item.label == label)
                            .unwrap();
                        let EditorContextAction::Groove(action) = item.action else {
                            panic!("expected groove action")
                        };
                        v.dismiss_context_menu(window, cx);
                        v.groove_action(action, cx);
                    };
                menu_action(v, source, "copy groove", cx);
                let target = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
                let groove = v.midi_editor.groove.template.as_ref().unwrap();
                assert!(groove.updates(target, 0).unwrap().is_empty());
                let full = groove.updates(target, 100).unwrap();
                assert_eq!(
                    (full[0].start.raw(), full[0].velocity),
                    (STEP + STEP / 4, 100)
                );
                menu_action(v, clip, "apply groove · 50%", cx);
            })
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let hit = &project.midi_clip(clip).unwrap().notes()[0];
            assert_eq!((hit.start().raw(), hit.velocity()), (STEP + STEP / 8, 70));
            assert_eq!(
                (
                    hit.id(),
                    hit.expression(),
                    hit.duration().raw(),
                    hit.pitch(),
                    hit.channel()
                ),
                (id, expression, STEP / 8, 60, 2)
            );
            assert_eq!(
                Project::from_snapshot(project.snapshot()).unwrap(),
                **project
            );
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let hit = &v
                .state
                .as_ref()
                .unwrap()
                .project
                .midi_clip(clip)
                .unwrap()
                .notes()[0];
            assert_eq!(
                (hit.start().raw(), hit.velocity(), hit.expression()),
                (STEP, 40, expression)
            );
        });
    }

    #[gpui::test]
    fn audio_attack_sets_phase_and_accent_and_collisions_are_refused(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, clip) = fixture(cx);
        let mut frames = vec![[0.0; 2]; 48_000];
        frames[25_500] = [0.25, -0.25];
        let project = Project::new(48_000).unwrap();
        let groove = Template::from_audio(
            &frames,
            48_000,
            0,
            project.tempo_map(),
            &AtomicBool::new(false),
        )
        .unwrap();
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::AddMidiNotes {
                        clip,
                        notes: vec![note(4 * STEP, 60, 40)]
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let target = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
            let change = groove.updates(target, 100).unwrap();
            assert_eq!(change.len(), 1);
            assert_eq!(change[0].velocity, 64);
            assert!(
                project
                    .tempo_map()
                    .beat_to_frame(change[0].start)
                    .unwrap()
                    .abs_diff(25_500)
                    < 128
            );
        });
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::AddMidiNotes {
                        clip,
                        notes: vec![note(4 * STEP + STEP / 4, 60, 40)]
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let target = v.state.as_ref().unwrap().project.midi_clip(clip).unwrap();
            assert!(groove.updates(target, 100).is_err());
        });
    }
}
