//! A copied groove stores sixteenth-note deviations and exact rhythmic gates.
//! Each destination note is edited once, even when its source repeats.
mod capture;
mod gate;
mod pool;
use super::quantize::preserve_gates;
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
    pub(in crate::editor) panel: Option<pool::Panel>,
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
    cycle: u64,
    gates: BTreeMap<u64, (u64, u8)>,
    steps: u64,
    hits: BTreeMap<u64, (i128, u8)>,
}

fn nearest(raw: u64) -> u64 {
    raw / STEP + u64::from(raw % STEP >= STEP / 2)
}

impl Template {
    fn new(length: u64) -> Self {
        Self {
            cycle: length.max(1),
            gates: BTreeMap::new(),
            steps: nearest(length).max(1),
            hits: BTreeMap::new(),
        }
    }
    fn add(&mut self, raw: u64, velocity: u8, duration: u64) {
        let gate = self.gates.entry(raw % self.cycle).or_default();
        gate.0 = gate.0.max(duration);
        gate.1 = gate.1.max(velocity);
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
            if let Some(hit) = playback.first_onset(note.start(), note.duration())? {
                template.add(
                    hit.timeline_start().raw(),
                    note.velocity(),
                    hit.gate_duration().raw(),
                );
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
        // An attack already present at frame zero has no preceding quiet
        // analysis window. Keep it once even if the scanner reports it late.
        let leading = samples
            .iter()
            .take((rate / 400) as usize)
            .flatten()
            .any(|s| s.abs() > 0.001);
        let offsets = leading.then_some(0).into_iter().chain(
            onsets
                .into_iter()
                .filter(|&frame| !leading || frame > u64::from(rate / 200)),
        );
        for offset in offsets {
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
                // Keep the attack open until the first quiet 10 ms block,
                // bounded to half a second and cut at the next attack.
                let block = (rate / 100).max(1) as usize;
                let blocks = tail
                    .chunks(block)
                    .take(50)
                    .skip(1)
                    .take_while(|window| window.iter().flatten().any(|s| s.abs() > peak * 0.1))
                    .count()
                    + 1;
                let end = (offset + (blocks.max(3) * block) as u64).min(samples.len() as u64);
                let onset = beat(offset)?;
                template.add(
                    onset,
                    (peak.sqrt() * 127.0).round().clamp(1.0, 127.0) as u8,
                    beat(end)?.saturating_sub(onset),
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
            let Some(hit) = playback.first_onset(note.start(), note.duration())? else {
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
            let start = playback
                .shifted_note_start(note, hit, delta)?
                .unwrap_or(note.start());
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
enum Operation {
    Copy,
    Extract,
    Pool,
    Blend(u8),
    Gate,
}
#[derive(Clone, Copy)]
pub(in crate::editor) struct Action {
    generation: u64,
    revision: u64,
    clip: ClipId,
    operation: Operation,
}
impl Action {
    pub(in crate::editor) fn opens_pool(self) -> bool {
        matches!(self.operation, Operation::Pool)
    }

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
    let mut add = |label, operation| {
        items.push(MenuItem {
            label,
            swatch: None,
            checked: false,
            action: EditorContextAction::Groove(Action {
                generation,
                revision: state.revision,
                clip,
                operation,
            }),
        })
    };
    add("copy groove", Operation::Copy);
    add("add to groove pool", Operation::Extract);
    add("groove pool…", Operation::Pool);
    if clipboard.template.is_some() {
        add("apply rhythm gate", Operation::Gate);
    }
    if midi && clipboard.template.is_some() {
        for (label, strength) in [
            ("apply groove · 25%", 25),
            ("apply groove · 50%", 50),
            ("apply groove · 75%", 75),
            ("apply groove · 100%", 100),
        ] {
            add(label, Operation::Blend(strength));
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
        if let Operation::Gate = action.operation {
            if let Some(template) = &self.midi_editor.groove.template {
                match template.gate(&state.project, clip) {
                    Ok(command) => {
                        self.enqueue(Request::Edit(command));
                    }
                    Err(error) => self.error = Some(error.0.into()),
                }
            }
        } else if let Operation::Blend(strength) = action.operation {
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
            let extract = matches!(action.operation, Operation::Extract);
            if let Some(flag) = self.midi_editor.groove.pending.take() {
                flag.store(true, Ordering::Release);
            }
            if !extract {
                self.midi_editor.groove.template = None;
            }
            if let Some(source) = state.project.midi_clip(clip) {
                let result = Template::from_midi(source);
                if extract {
                    self.store_groove(clip, result);
                } else {
                    self.receive_groove(result);
                }
            } else if let Some(source) = state.project.clip(clip) {
                if extract
                    && source
                        .audio_edit()
                        .is_some_and(|e| e.domain.events.is_some())
                {
                    let result = Template::from_events(source, state.project.tempo_map());
                    self.store_groove(clip, result);
                    cx.notify();
                    return;
                }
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
                        "groove capture needs audio events or plain resident audio · bounce the clip first".into(),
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
                                if extract {
                                    v.store_groove(clip, result)
                                } else {
                                    v.receive_groove(result)
                                }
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

    #[gpui::test]
    fn rhythm_gates_a_chord_and_audio_without_changing_sources(cx: &mut TestAppContext) {
        use hex_project::Editor;
        let (mut visual, editor, _env, clip) = fixture(cx);
        let track = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::AddMidiNotes {
                        clip,
                        notes: [60, 64, 67]
                            .map(|p| MidiNoteInsert {
                                duration: BeatTime::from_quarters(4).unwrap(),
                                ..note(0, p, 110)
                            })
                            .to_vec()
                    }
                    .into()
                ))
            );
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::PlaceMidiClipWithNotes {
                        track,
                        start: BeatTime::from_quarters(4).unwrap(),
                        length: BeatTime::ONE,
                        notes: vec![note(0, 40, 120), note(STEP, 42, 60)]
                    }
                    .into()
                ))
            );
        });
        pump(&editor, &mut visual);
        let baseline = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
        let source = &baseline.track(track).unwrap().midi_clips()[1];
        editor.update(&mut visual, |v, cx| {
            let state = v.state.as_ref().unwrap();
            let action = Action {
                generation: v.project_generation,
                revision: state.revision,
                clip: source.id(),
                operation: Operation::Copy,
            };
            v.groove_action(action, cx);
            let mut menu = Vec::new();
            append(
                &mut menu,
                v.state.as_ref().unwrap(),
                &v.midi_editor.groove,
                v.project_generation,
                clip,
            );
            let EditorContextAction::Groove(gate) = menu
                .iter()
                .find(|i| i.label == "apply rhythm gate")
                .unwrap()
                .action
            else {
                panic!("missing rhythm gate")
            };
            v.groove_action(gate, cx);
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let target = project.midi_clip(clip).unwrap();
            assert_eq!(target.notes(), baseline.midi_clip(clip).unwrap().notes());
            assert_eq!(project.midi_clip(source.id()), Some(source));
            let gain = |t| target.volume().gain_at(BeatTime::from_raw(t)).linear();
            assert_eq!(gain(STEP / 16), 1.);
            assert_eq!(gain(STEP / 2), 0.);
            assert_eq!(gain(5 * STEP + STEP / 16), 0.5);
            assert_eq!(
                hex_storage::decode(&hex_storage::encode(project).unwrap()).unwrap(),
                **project
            );
            let template = v.midi_editor.groove.template.as_ref().unwrap();
            assert!(template.gate(project, clip).is_err());
            let (audio, _, _, id) = crate::editor::rendered_test_fixture::audio_project();
            let mut e = Editor::new(audio.clone(), 4).unwrap();
            e.execute(template.gate(&audio, id).unwrap()).unwrap();
            let edited = e.project().clip(id).unwrap();
            assert_eq!(edited.asset(), audio.clip(id).unwrap().asset());
            let points = &edited.audio_edit().unwrap().domain.source_gain;
            assert_eq!(points[0].gain_q16, 0);
            assert_eq!(points[1].gain_q16, hex_project::SOURCE_GAIN_UNITY);
            assert_eq!(points[5].gain_q16, hex_project::SOURCE_GAIN_UNITY / 2);
            assert_eq!(
                hex_storage::decode(&hex_storage::encode(e.project()).unwrap()).unwrap(),
                *e.project()
            );
            assert!(e.undo());
            assert_eq!(e.project(), &audio);
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, baseline)
        });
    }

    #[gpui::test]
    fn leading_audio_attack_and_decay_repeat_without_filling_rests(_cx: &mut TestAppContext) {
        let (project, _, _, id) = crate::editor::rendered_test_fixture::audio_project();
        let mut frames = vec![[0.; 2]; 48000];
        frames[..48].fill([1.; 2]);
        frames[24000..28800].fill([0.25; 2]);
        let template = Template::from_audio(
            &frames,
            48000,
            0,
            project.tempo_map(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut editor = hex_project::Editor::new(project.clone(), 2).unwrap();
        editor
            .execute(template.gate(&project, id).unwrap())
            .unwrap();
        let points = &editor
            .project()
            .clip(id)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .source_gain;
        for start in [0, 48000] {
            assert!(points.iter().any(|p| p.frame == start && p.gain_q16 == 0));
            assert!(points.iter().any(|p| p.frame > start
                && p.frame < start + 500
                && p.gain_q16 == hex_project::SOURCE_GAIN_UNITY));
            assert!(
                points
                    .iter()
                    .any(|p| p.frame == start + 1440 && p.gain_q16 == 0)
            );
            assert!(
                points
                    .iter()
                    .any(|p| p.frame > start + 27000 && p.frame < start + 29500 && p.gain_q16 > 0)
            );
        }
        let mut tiny = Template::new(1);
        tiny.add(0, 100, 1);
        assert!(tiny.gate(&project, id).is_err());
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "groove/pool_tests.rs"]
mod pool_tests;
