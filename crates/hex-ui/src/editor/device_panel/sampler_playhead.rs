//! Passive original-frame indicator. Only the marker repaints as the voice advances.
use super::*;
use std::time::{Duration, Instant};

fn reading(view: &EditorView, source: SourceTarget) -> Option<(u64, u16)> {
    let (id, pad) = match source.destination {
        Destination::Direct(_, id) => (id, None),
        Destination::Pad(pad) => (pad.device, Some(pad.receive_note)),
    };
    let status = view.audio_status()?;
    if status.render_fault.load(Acquire)
        || status.device_fault.load(Acquire)
        || status.shutdown_complete.load(Acquire)
        || view.project_generation != source.generation
    {
        return None;
    }
    let current = view.state.as_ref()?.project.device(id)?;
    let audible = view
        .audio_pub
        .audible_playback
        .as_ref()?
        .state
        .project
        .device(id)?;
    if audible.bypassed()
        || current.state().asset_references() != audible.state().asset_references()
    {
        return None;
    }
    device_meter::audible_meter(view, id, current.state().type_id())?
        .sample_playhead(pad)
        .filter(|(frame, _)| *frame < source.frames)
}

pub(super) struct Playhead {
    frames: u64,
    frame: Option<u64>,
    latest: Option<(u64, u16)>,
    refreshed: Instant,
    _tick: Subscription,
}

impl Render for Playhead {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .when_some(self.frame, |layer, frame| {
                layer.child(source_marker(
                    &*cx,
                    "sampler-playhead",
                    frame as f64 / self.frames as f64,
                    theme::PaletteRole::WarmAccent,
                ))
            })
    }
}

pub(super) fn overlay(
    view: &mut EditorView,
    source: SourceTarget,
    cx: &mut Context<EditorView>,
) -> Div {
    let entity = if let Some((existing_target, existing_entity)) =
        view.device_panel.sampler_cursor.playhead.as_ref()
        && *existing_target == source
    {
        existing_entity.clone()
    } else {
        let editor = cx.entity();
        let latest = reading(view, source);
        let created = cx.new(|cx: &mut Context<Playhead>| Playhead {
            frames: source.frames,
            frame: latest.map(|p| p.0),
            latest,
            refreshed: Instant::now(),
            _tick: cx.subscribe(
                &editor,
                move |this, editor, _: &modulators::live::Tick, cx| {
                    let view = editor.read(cx);
                    let next = reading(view, source);
                    if this.latest != next {
                        this.latest = next;
                        this.refreshed = Instant::now();
                    }
                    // A stopped graph may go idle without committing another silent block.
                    let frame = next
                        .filter(|_| this.refreshed.elapsed() < Duration::from_millis(250))
                        .map(|p| p.0);
                    if this.frame != frame {
                        this.frame = frame;
                        view.audio_pub.playback_subviews.mark_tick_activity();
                        cx.notify();
                    }
                },
            ),
        });
        view.device_panel.sampler_cursor.playhead = Some((source, created.clone()));
        created
    };
    div()
        .absolute()
        .inset_0()
        .child(view.device_overlay_slot_or_inline(entity))
}
