//! Passive original-frame indicators and active-voice count badge. Only the
//! overlay repaints as voices advance.
use super::*;
use std::time::{Duration, Instant};

const MAX_PLAYHEADS: usize = 8;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Telemetry {
    count: usize,
    heads: [(u64, u16); MAX_PLAYHEADS],
    active_voices: u32,
}

fn reading(view: &EditorView, source: SourceTarget) -> Telemetry {
    let (id, pad) = match source.destination {
        Destination::Direct(_, id) => (id, None),
        Destination::Pad(pad) => (pad.device, Some(pad.receive_note)),
    };
    let Some(status) = view.audio_status() else {
        return Telemetry::default();
    };
    if status.render_fault.load(Acquire)
        || status.device_fault.load(Acquire)
        || status.shutdown_complete.load(Acquire)
        || view.project_generation != source.generation
    {
        return Telemetry::default();
    }
    let Some(current) = view.state.as_ref().and_then(|s| s.project.device(id)) else {
        return Telemetry::default();
    };
    let Some(audible) = view
        .audio_pub
        .audible_playback
        .as_ref()
        .and_then(|a| a.state.project.device(id))
    else {
        return Telemetry::default();
    };
    if audible.bypassed()
        || current.state().asset_references() != audible.state().asset_references()
    {
        return Telemetry::default();
    }
    let Some(meter) = device_meter::audible_meter(view, id, current.state().type_id()) else {
        return Telemetry::default();
    };
    let mut raw = [(0u64, 0u16); MAX_PLAYHEADS];
    let n = meter.sample_playheads(pad, &mut raw);
    let mut telemetry = Telemetry::default();
    for &entry in &raw[..n] {
        if entry.0 < source.frames && telemetry.count < MAX_PLAYHEADS {
            telemetry.heads[telemetry.count] = entry;
            telemetry.count += 1;
        }
    }
    telemetry.active_voices = if pad.is_some() {
        telemetry.count as u32
    } else {
        meter.active_voice_count()
    };
    telemetry
}

pub(super) struct Playhead {
    frames: u64,
    view_range: ViewRange,
    displayed: Telemetry,
    latest: Telemetry,
    refreshed: Instant,
    _tick: Subscription,
}

#[cfg(all(test, feature = "ui-test-support"))]
impl Playhead {
    pub(super) fn set_test_telemetry(
        &mut self,
        heads: &[(u64, u16)],
        active_voices: u32,
        cx: &mut Context<Self>,
    ) {
        let mut t = Telemetry {
            count: heads.len().min(MAX_PLAYHEADS),
            heads: [(0, 0); MAX_PLAYHEADS],
            active_voices,
        };
        t.heads[..t.count].copy_from_slice(&heads[..t.count]);
        self.displayed = t;
        self.latest = t;
        self.refreshed = Instant::now();
        cx.notify();
    }
}

impl Render for Playhead {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut layer = div().relative().size_full();
        for i in 0..self.displayed.count {
            let frame = self.displayed.heads[i].0;
            let raw = frame as f64 / self.frames as f64;
            if raw < self.view_range.start || raw > self.view_range.end() {
                continue;
            }
            let fraction = self.view_range.source_to_view(raw);
            let marker = if i == 0 {
                source_marker(
                    &*cx,
                    "sampler-playhead",
                    fraction,
                    theme::PaletteRole::WarmAccent,
                )
            } else {
                let selector = format!("sampler-playhead-{i}");
                hex_widgets::region_marker(
                    "sampler-playhead-poly",
                    fraction,
                    RULER_HEIGHT,
                    theme::color_in(&*cx, theme::PaletteRole::WarmAccent),
                )
                .debug_selector(move || selector.clone())
                .opacity(0.55)
            };
            layer = layer.child(marker);
        }
        if self.displayed.active_voices > 0 {
            let n = self.displayed.active_voices;
            let label = if n == 1 {
                "1 voice".to_owned()
            } else {
                format!("{n} voices")
            };
            layer = layer.child(
                div()
                    .debug_selector(|| "sampler-voice-count".into())
                    .absolute()
                    .top(px(3.))
                    .right(px(6.))
                    .px(px(4.))
                    .text_size(px(9.))
                    .line_height(px(13.))
                    .bg(rgb(theme::color_in(
                        &*cx,
                        theme::PaletteRole::WaveBackground,
                    )))
                    .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::WarmAccent)))
                    .child(theme::text(label)),
            );
        }
        layer
    }
}

pub(super) fn overlay(
    view: &mut EditorView,
    source: SourceTarget,
    view_range: ViewRange,
    cx: &mut Context<EditorView>,
) -> Div {
    let entity = if let Some((existing_target, existing_entity)) =
        view.device_panel.sampler_cursor.playhead.as_ref()
        && *existing_target == source
    {
        let existing = existing_entity.clone();
        if existing.read(cx).view_range != view_range {
            existing.update(cx, |this, cx| {
                this.view_range = view_range;
                cx.notify();
            });
        }
        existing
    } else {
        let editor = cx.entity();
        let latest = reading(view, source);
        let created = cx.new(|cx: &mut Context<Playhead>| Playhead {
            frames: source.frames,
            view_range,
            displayed: latest,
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
                    let displayed = if this.refreshed.elapsed() < Duration::from_millis(250) {
                        next
                    } else {
                        Telemetry::default()
                    };
                    if this.displayed != displayed {
                        this.displayed = displayed;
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
