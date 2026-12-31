//! Optional whole-source analysis. Only the approved grid crosses the edit boundary.
use super::*;
use hex_project::{ClipCommand, Tempo};
use hex_session::beat_detection::{BeatCheck, BeatDetection, detect};
use hex_ui_model::tempo_input_value::{MAX_BPM, MIN_BPM, tempo_value};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    clip: ClipId,
    generation: u64,
    revision: u64,
}

impl Target {
    fn current(self, view: &EditorView) -> bool {
        view.project_generation == self.generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
            && view.detail_clip_id() == Some(self.clip)
            && view.selected_clip_count() <= 1
            && view.audio_inspector_scope(self.clip)
                == super::super::audio_event_editor::InspectorScope::Clip
    }
}

pub(in crate::editor) struct Analysis {
    target: Target,
    cancelled: Arc<AtomicBool>,
    review: Option<Review>,
}

impl Drop for Analysis {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct Review {
    detected: BeatDetection,
    bpm: f64,
    anchor: f64,
    align: bool,
    placement: std::cell::OnceCell<String>,
}

impl Review {
    fn new(detected: BeatDetection) -> Self {
        let phase = detected.first_beat_seconds;
        // A tiny positive phase at song zero could otherwise move an almost
        // aligned start forward by a whole beat to preserve its introduction.
        Self {
            bpm: detected.bpm,
            anchor: phase,
            align: detected.steady && phase > 0.015,
            placement: Default::default(),
            detected,
        }
    }

    fn adjust(&mut self, action: Action, shift: bool) {
        match action {
            Action::Scale(factor) => self.bpm *= factor,
            Action::Tempo(step) => self.bpm += step * if shift { 0.01 } else { 1.0 },
            Action::Phase(step) => {
                self.anchor += step * if shift { 0.010 } else { 0.001 };
                self.align = true;
            }
            Action::Align => self.align = !self.align,
            _ => return,
        }
        self.bpm = self.bpm.clamp(MIN_BPM, MAX_BPM);
        self.placement.take();
    }

    fn phase(&self) -> f64 {
        // Keep the reviewed anchor intact while trying different pulse rates.
        self.anchor.rem_euclid(60.0 / self.bpm)
    }

    fn timing(&self, rate: u32) -> Option<(Tempo, Option<u64>)> {
        let frame = self
            .align
            .then(|| (self.phase() * f64::from(rate)).round() as u64);
        Some((tempo_value(self.bpm)?, frame))
    }

    fn checkpoint(&self, check: BeatCheck) -> String {
        let Some(offset) = check.offset_ms else {
            return format!("{:.2}s · weak pulse", check.beat_seconds);
        };
        let attack = check.beat_seconds + offset / 1000.;
        let period = 60. / self.bpm;
        let phase = self.phase();
        let beat = phase + ((attack - phase) / period).round().max(0.) * period;
        format!("{beat:.3}s · {:+.1} ms", (attack - beat) * 1000.)
    }
}

#[derive(Clone, Copy)]
enum Action {
    Detect,
    Cancel,
    Scale(f64),
    Tempo(f64),
    Phase(f64),
    Align,
    Apply,
}

fn begin(view: &mut EditorView, target: Target, cx: &mut Context<EditorView>) {
    let Some(source) = view.state.as_ref().and_then(|state| {
        let asset = state.project.editable_audio_clip(target.clip)?.asset();
        state
            .canonical_audio_source
            .as_ref()?
            .sources()
            .get(&asset)
            .cloned()
    }) else {
        view.error = Some("original recording unavailable".into());
        return;
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    view.audio_detail.beat_detection = Some(Analysis {
        target,
        cancelled: cancelled.clone(),
        review: None,
    });
    let worker = cancelled.clone();
    let task = cx
        .background_executor()
        .spawn(async move { detect(&source, || worker.load(Ordering::Acquire)) });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |view, cx| {
            let current = target.current(view);
            let Some(analysis) = view
                .audio_detail
                .beat_detection
                .as_mut()
                .filter(|a| Arc::ptr_eq(&a.cancelled, &cancelled))
            else {
                return;
            };
            if !current {
                view.audio_detail.beat_detection = None;
                cx.notify();
                return;
            }
            match result {
                Ok(found) => analysis.review = Some(Review::new(found)),
                Err(error) => {
                    view.audio_detail.beat_detection = None;
                    view.error = Some(error.to_string().into());
                }
            }
            cx.notify();
        });
    })
    .detach();
}

fn act(
    view: &mut EditorView,
    target: Target,
    action: Action,
    shift: bool,
    cx: &mut Context<EditorView>,
) {
    if !target.current(view) {
        return;
    }
    match action {
        Action::Cancel => view.audio_detail.beat_detection = None,
        _ if view.edit_pending() || view.is_clip_locked_by_bounce(target.clip) => return,
        Action::Detect => begin(view, target, cx),
        _ => {
            let Some(review) = view
                .audio_detail
                .beat_detection
                .as_mut()
                .filter(|a| a.target == target)
                .and_then(|a| a.review.as_mut())
            else {
                return;
            };
            if matches!(action, Action::Apply) {
                let Some(state) = &view.state else { return };
                let Some((tempo, first_beat_frame)) = review.timing(state.project.sample_rate())
                else {
                    return;
                };
                let clip = target.clip;
                if let Err(error) =
                    state
                        .project
                        .preview_audio_beat_grid(clip, tempo, first_beat_frame)
                {
                    view.error = Some(error.0.into());
                } else if view.enqueue_focused_source_edit(
                    ClipCommand::ApplyAudioBeatGrid {
                        clip,
                        tempo,
                        first_beat_frame,
                    }
                    .into(),
                ) {
                    view.audio_detail.beat_detection = None;
                }
            } else {
                review.adjust(action, shift);
            }
        }
    }
    cx.notify();
}

pub(in crate::editor) fn panel(
    view: &mut EditorView,
    clip: ClipId,
    cx: &mut Context<EditorView>,
) -> Option<Div> {
    let state = view.state.as_ref()?;
    let item = state.project.editable_audio_clip(clip)?;
    let rate = state.project.sample_rate();
    let target = Target {
        clip,
        revision: state.revision,
        generation: view.project_generation,
    };
    if view
        .audio_detail
        .beat_detection
        .as_ref()
        .is_some_and(|a| a.target != target)
    {
        view.audio_detail.beat_detection = None;
    }
    if view.selected_clip_count() > 1
        || item.looping()
        || item.source_offset() != 0
        || item.source_length() != state.project.asset(item.asset())?.playback_frames()
        || item.source_length() < u64::from(rate) * 6
        || !state
            .canonical_audio_source
            .as_ref()?
            .sources()
            .contains_key(&item.asset())
    {
        return None;
    }
    let button = |id: &'static str, text: &str, action: Action| {
        hex_widgets::action(theme::text(text), theme::action_style(&*cx))
            .id(id)
            .debug_selector(move || id.into())
            .h(px(20.))
            .flex_1()
            .text_xs()
            .tooltip(move |_, cx| {
                let hint = match action {
                    Action::Detect => "check the original recording for a steady tempo",
                    Action::Cancel => "discard the proposed grid",
                    Action::Scale(_) => "try half or double tempo",
                    Action::Tempo(_) => "change by 1 bpm · shift for 0.01 bpm",
                    Action::Phase(_) => "move the first beat by 1 ms · shift for 10 ms",
                    Action::Align => {
                        "switch between aligning the first beat and keeping the clip start"
                    }
                    Action::Apply => "warp the full recording with tones at the reviewed tempo",
                };
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Help,
                    description: theme::text(hint),
                })
                .into()
            })
            .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                act(view, target, action, event.modifiers().shift, cx);
            }))
    };
    let row = || {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(3.))
            .text_xs()
    };
    let Some(analysis) = &view.audio_detail.beat_detection else {
        return Some(row().child(button("detect-bpm", "detect bpm", Action::Detect)));
    };
    let cancel = button("beat-cancel", "cancel", Action::Cancel);
    let Some(review) = &analysis.review else {
        return Some(row().child(theme::text("detecting bpm…")).child(cancel));
    };
    let mut column = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.))
        .text_xs();
    let evidence = if !review.detected.steady {
        "check pulse"
    } else if review.bpm != review.detected.bpm
        || review.anchor != review.detected.first_beat_seconds
    {
        "adjusted"
    } else {
        "steady"
    };
    column = column
        .child(
            row()
                .justify_between()
                .child(theme::text(format!("{:.3} bpm", review.bpm)))
                .child(theme::text(evidence)),
        )
        .child(
            row()
                .child(button("beat-half", "½", Action::Scale(0.5)))
                .child(button("beat-slower", "−1", Action::Tempo(-1.)))
                .child(button("beat-faster", "+1", Action::Tempo(1.)))
                .child(button("beat-double", "×2", Action::Scale(2.))),
        )
        .child(
            row()
                .child(theme::text(format!(
                    "beat {:.1} ms",
                    review.phase() * 1000.
                )))
                .child(button("beat-earlier", "−", Action::Phase(-1.)))
                .child(button("beat-later", "+", Action::Phase(1.))),
        );
    for ((id, name), check) in [
        ("beat-check-start", "start"),
        ("beat-check-middle", "mid"),
        ("beat-check-end", "end"),
    ]
    .into_iter()
    .zip(review.detected.checks)
    {
        column = column.child(
            row()
                .id(id)
                .debug_selector(move || id.into())
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Help,
                        description: theme::text(format!(
                            "source beat · attack offset (+ late) · {:.0}% of detected beats supported in this third",
                            check.support * 100.
                        )),
                    }).into()
                })
                .justify_between()
                .child(theme::text(name))
                .child(theme::text(review.checkpoint(check))),
        );
    }
    let (tempo, frame) = review.timing(rate)?;
    // The target fixes the project revision. Reproject only after a correction.
    let placement = review.placement.get_or_init(|| {
        if !review.align {
            return "keep start".to_string();
        }
        match state.project.preview_audio_beat_grid(clip, tempo, frame) {
            Ok(preview) => format!(
                "align beat · {:+.1} ms",
                (preview.start() as f64 - item.start() as f64) * 1000. / f64::from(rate)
            ),
            Err(_) => "align beat · unavailable".into(),
        }
    });
    Some(
        column
            .child(row().child(button("beat-align", placement, Action::Align)))
            .child(
                row()
                    .child(cancel)
                    .child(button("beat-apply", "apply warp", Action::Apply)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checking_another_octave_and_back_keeps_the_reviewed_beat() {
        let checkpoint = BeatCheck {
            beat_seconds: 30.4,
            offset_ms: Some(3.),
            support: 0.8,
        };
        let mut draft = Review::new(BeatDetection {
            bpm: 120.,
            first_beat_seconds: 0.4,
            steady: false,
            checks: [checkpoint; 3],
        });
        assert_eq!(draft.timing(48_000).unwrap().1, None);
        draft.adjust(Action::Align, false);
        draft.adjust(Action::Scale(2.), false);
        assert_eq!(draft.timing(48_000).unwrap().1, Some(7200));
        draft.adjust(Action::Scale(0.5), false);
        assert_eq!(draft.timing(48_000).unwrap().1, Some(19_200));
        draft.adjust(Action::Phase(1.), true);
        assert_eq!(draft.checkpoint(checkpoint), "30.410s · -7.0 ms");
        draft.adjust(Action::Tempo(-1.), true);
        assert_eq!(draft.timing(48_000).unwrap().0.micro_bpm(), 119_990_000);
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn abandoning_the_clip_during_analysis_drops_the_job(cx: &mut gpui::TestAppContext) {
    use hex_session::service::Service;
    let (_files, handle, editor) = super::super::clip_drag_ui_test::upper_rail_fixture_with_samples(
        cx,
        Service::new(48_000, 32, 8_000_000).unwrap(),
        48_000 * 8,
        |frame| if frame % 24_000 == 100 { 16_000 } else { 0 },
    );
    let mut visual = gpui::VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let clip = state.project.tracks()[0].clips()[0].id();
        view.selected_clip = Some(clip);
        let target = Target {
            clip,
            revision: state.revision,
            generation: view.project_generation,
        };
        begin(view, target, cx);
        assert!(view.audio_detail.beat_detection.is_some());
        view.selected_clip = None;
        view.audio_detail.detail_context = None;
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.beat_detection.is_none());
        assert!(v.test_probes.last_enqueued_edit.is_none());
    });
}
