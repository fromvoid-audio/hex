//! Both the slot and its map button are read-only playback overlays. In
//! particular, no view ever advances an oscillator on the UI clock.
use super::*;
use gpui::{PathBuilder, canvas, point, relative};
use hex_engine::ModulationPosition;
use std::rc::Rc;
mod history;
pub(in crate::editor::device_panel) use history::Histories;
mod plot;
use plot::Plot;

const MAX_OUTPUTS: usize = note_snapshots::OUTPUT_COUNT;

#[derive(Clone, Copy, PartialEq, Default)]
struct Frame {
    values: [f32; MAX_OUTPUTS],
    position: Option<ModulationPosition>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor::device_panel::modulators) enum ViewSize {
    Slot,
    Detail,
}
enum Display {
    Plot {
        kind: SourceKind,
        source: ModulationSourceId,
        plot: Rc<Plot>,
        size: ViewSize,
    },
    Map(MappingOutput),
}

impl Display {
    fn sample(&self, view: &EditorView, device: DeviceId) -> Option<Frame> {
        let mut frame = Frame::default();
        match self {
            Self::Plot { kind, source, .. } => {
                let read = source_reader(view, device, *source)?;
                for (i, value) in frame.values[..kind.required_outputs()]
                    .iter_mut()
                    .enumerate()
                {
                    let output = ModulationOutputId::new(i as u32 + 1).ok()?;
                    let reading = read(output)?;
                    *value = reading.sample;
                    frame.position = reading.position;
                }
            }
            Self::Map(output) => {
                let position = Signal::Source(*output).sample(view, device)?;
                frame.values[0] = 2. * position - 1.;
            }
        }
        Some(frame)
    }
}

struct Readout {
    display: Display,
    color: u32,
    frame: Option<Frame>,
    history: Option<history::Shared>,
    history_revision: u64,
    _tick: Subscription,
}

impl Readout {
    fn observe(&mut self, view: &EditorView, frame: Option<Frame>) -> bool {
        let changed = self.frame != frame;
        self.frame = frame;
        let advanced = self.history.as_mut().is_some_and(|history| {
            let time = view
                .audio_status()
                .map(|status| status.performance_frame.load(Acquire));
            let mut history = history.borrow_mut();
            history.observe(time, frame.map(|frame| frame.values[0]));
            let advanced = self.history_revision != history.revision;
            self.history_revision = history.revision;
            advanced
        });
        changed || advanced
    }
}

impl Render for Readout {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.display {
            Display::Plot { plot, size, .. } => chart(
                plot,
                *size,
                self.frame,
                self.history.as_ref().map(|h| h.borrow()).as_deref(),
                self.color,
                theme::color_in(&*cx, theme::PaletteRole::Text),
            ),
            Display::Map(_) => arrow(self.frame.map_or(0., |f| f.values[0]), self.color),
        }
    }
}

fn readout(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    display: Display,
    color: u32,
) -> AnyElement {
    let owner = cx.entity();
    let generation = view.project_generation;
    let frame = display.sample(view, device);
    let history = match &display {
        Display::Plot {
            kind: SourceKind::Random | SourceKind::Follower | SourceKind::AudioRate,
            source,
            ..
        } => history::shared(view, device, *source),
        _ => None,
    };
    let entity = cx.new(|cx: &mut Context<Readout>| {
        let mut readout = Readout {
            frame: None,
            history,
            history_revision: 0,
            display,
            color,
            _tick: cx.subscribe(&owner, move |this, editor, _: &Tick, cx| {
                let view = editor.read(cx);
                let frame = if generation == view.project_generation {
                    this.display.sample(view, device)
                } else {
                    None
                };
                if this.observe(view, frame) {
                    cx.notify();
                }
            }),
        };
        readout.observe(view, frame);
        readout
    });
    view.device_overlay_slot_or_inline(entity)
}

pub(in crate::editor::device_panel::modulators) fn graphic(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    source: &Modulator,
    kind: SourceKind,
    color: u32,
    size: ViewSize,
) -> Option<AnyElement> {
    let plot = Rc::new(Plot::for_source(kind, &source.state)?);
    if !source.enabled {
        let muted = theme::device_style(&*cx, theme::DeviceStyleRole::Control).muted;
        return Some(chart(&plot, size, None, None, muted, muted).into_any_element());
    }
    let display = Display::Plot {
        source: source.id,
        kind,
        plot,
        size,
    };
    Some(readout(view, cx, device, display, color))
}

pub(in crate::editor::device_panel::modulators) fn map_icon(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    output: MappingOutput,
    color: u32,
) -> AnyElement {
    readout(view, cx, device, Display::Map(output), color)
}

fn arrow(value: f32, color: u32) -> Div {
    let magnitude = value.abs().min(1.);
    let direction = if value < 0. { -1. } else { 1. };
    let ink = gpui::Hsla::from(rgb(color)).opacity(0.6 + 0.4 * magnitude);
    div()
        .size_full()
        .relative()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let center = bounds.center();
                    let x = f32::from(bounds.size.width).min(23.) * 0.40 * direction;
                    let y = f32::from(bounds.size.height).min(11.) * 0.32;
                    let mut path = PathBuilder::stroke(px(1.3));
                    let tip = center + point(px(x), px(0.));
                    path.move_to(center - point(px(x * 0.68), px(0.)));
                    path.line_to(tip);
                    path.move_to(tip - point(px(y * direction), px(y)));
                    path.line_to(tip);
                    path.line_to(tip - point(px(y * direction), px(-y)));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, ink);
                    }
                },
            )
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .left(relative(0.5))
                .top(relative(0.5))
                .ml(px(-5.0 * direction - 1.5 - 4. * magnitude))
                .mt(px(-1.5 - 1.5 * magnitude))
                .debug_selector(|| "modulation-slot-pulse".into())
                .w(px(3. + 8. * magnitude))
                .h(px(3. + 3. * magnitude))
                .rounded_full()
                .bg(ink),
        )
}

fn chart(
    plot: &Rc<Plot>,
    size: ViewSize,
    frame: Option<Frame>,
    history: Option<&history::History>,
    color: u32,
    marker: u32,
) -> Div {
    let detail = size == ViewSize::Detail;
    let history = history.filter(|_| frame.is_some());
    let tracing = history.is_some();
    let stroke = plot.clone();
    let mut root = div().relative().size_full().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let at = |x: f32, y: f32| {
                    bounds.origin
                        + point(
                            bounds.size.width * x,
                            bounds.size.height * (1. - stroke.height(y)),
                        )
                };
                let mut line = |points: &[(f32, f32)], width: f32, opacity: f32| {
                    if let Some((&(x, y), tail)) = points.split_first() {
                        let mut path = PathBuilder::stroke(px(width));
                        path.move_to(at(x, y));
                        for &(x, y) in tail {
                            path.line_to(at(x, y));
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(path, gpui::Hsla::from(rgb(color)).opacity(opacity));
                        }
                    }
                };
                if detail {
                    let bottom = if stroke.bipolar { -1. } else { 0. };
                    for x in [0.25, 0.5, 0.75] {
                        line(&[(x, bottom), (x, 1.)], 1., 0.15);
                    }
                    if let Some(x) = stroke.start {
                        line(&[(x, bottom), (x, 1.)], 1.5, 0.6);
                    }
                }
                line(&[(0., 0.), (1., 0.)], 1., 0.35);
                if !tracing {
                    line(&stroke.line, if detail { 1.8 } else { 1.3 }, 1.);
                }
            },
        )
        .size_full(),
    );
    if let Some(history) = history {
        root = root.children(history.stroke(plot, detail, color));
        // Keep the hold clock visible below the measured levels.
        if let Some(ModulationPosition::Phase(phase)) = frame.and_then(|f| f.position) {
            root = root.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .h(px(1.5))
                    .w(relative(phase))
                    .bg(rgb(color)),
            );
        }
    } else if !plot.idle.is_empty() {
        let count = plot.idle.len() as f32;
        let zero = plot.height(0.);
        for (i, idle) in plot.idle.iter().enumerate() {
            let raw = frame.map_or(*idle, |f| f.values[i]);
            let level = plot.height(raw);
            let x = (i as f32 + 0.12) / count;
            root = root.child(
                div()
                    .absolute()
                    .left(relative(x))
                    .w(relative(0.76 / count))
                    .top(relative(1. - zero.max(level)))
                    .h(relative((level - zero).abs()))
                    .min_h(px(1.))
                    .bg(rgb(color))
                    .debug_selector(move || format!("modulation-slot-output-{}", i + 1)),
            );
        }
        if let Some(ModulationPosition::Note(pitch)) = frame.and_then(|f| f.position) {
            root = root.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(relative(f32::from(pitch) / 127.))
                    .w(px(2.))
                    .h(px(3.))
                    .bg(rgb(color)),
            );
        }
    }
    if let Some(f) = frame
        && let Some(x) = if tracing {
            Some(history::TIP)
        } else {
            plot.x(f.position)
        }
    {
        let y = plot.height(f.values[0]);
        let radius = if detail { 3.5 } else { 2.5 };
        if detail {
            root = root.child(
                div()
                    .absolute()
                    .left(relative(x))
                    .top_0()
                    .h_full()
                    .w(px(1.))
                    .bg(gpui::Hsla::from(rgb(marker)).opacity(0.42)),
            );
        }
        root = root.child(
            div()
                .absolute()
                .left(relative(x))
                .top(relative(1. - y))
                .debug_selector(move || {
                    if detail {
                        "modulation-detail-playhead"
                    } else {
                        "modulation-slot-playhead"
                    }
                    .into()
                })
                .ml(px(-radius))
                .mt(px(-radius))
                .size(px(radius * 2.))
                .rounded_full()
                .bg(rgb(marker))
                .border_1()
                .border_color(rgb(color)),
        );
    }
    root
}
