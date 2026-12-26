//! Shared controls and two equally scaled, independently cached native surfaces.
use super::*;
use gpui::{App, Div, RenderImage, Stateful, relative};
use raster::Raster;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    revision: u64,
    size: (usize, usize),
    camera: Camera,
    count: usize,
}

struct Picture {
    key: Key,
    raster: Raster,
    image: Arc<RenderImage>,
    surface: Surface,
    start: f64,
    hop: f64,
}

pub(super) struct Pane {
    pub surface: Surface,
    revision: u64,
    cleared: u64,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    picture: Option<Picture>,
}

impl Pane {
    pub fn new() -> Self {
        Self {
            surface: Surface::new(16_000.),
            revision: 0,
            cleared: 0,
            bounds: Rc::default(),
            picture: None,
        }
    }
    pub fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn discard(&mut self, cx: &mut App) {
        if let Some(old) = self.picture.take() {
            cx.defer(move |cx| cx.drop_image(old.image, None));
        }
    }
    pub fn clear(&mut self, cx: &mut App) {
        self.surface.columns.clear();
        self.changed();
        self.cleared = self.revision;
        self.discard(cx);
    }
}

impl Terrain {
    /// Share a single draw job across both panes so a fast drag cannot queue
    /// unbounded work or display two different camera positions.
    fn draw(&mut self, scale: f32, cx: &mut Context<Self>) {
        if self.drawing {
            return;
        }
        let camera = self.camera();
        let count = self.prefs.history;
        let rate = self.identity.map_or(48_000., |id| f64::from(id.2));
        let hop = (rate / 50.).round() / rate;
        let jobs: Vec<_> = self
            .panes
            .iter()
            .enumerate()
            .filter_map(|(i, pane)| {
                let bounds = pane.bounds.get()?;
                if pane.surface.columns.len() < 2 {
                    return None;
                }
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let density = scale.min(1440. / w).min(720. / h);
                let size = (
                    (w * density).round() as usize,
                    (h * density).round() as usize,
                );
                let key = Key {
                    revision: pane.revision,
                    size,
                    camera,
                    count,
                };
                if size.0 < 2 || size.1 < 2 || pane.picture.as_ref().is_some_and(|p| p.key == key) {
                    return None;
                }
                let start = if i == 0 {
                    let range = self.excerpt?;
                    range.start as f64 / rate + (range.count as f64 - count as f64) * hop
                } else {
                    -((count - 1) as f64) * hop
                };
                Some((i, key, pane.surface.clone(), start))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        self.drawing = true;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let images = cx
                .background_executor()
                .spawn(async move {
                    jobs.into_iter()
                        .filter_map(|(i, key, surface, start)| {
                            let (w, h) = key.size;
                            let mut raster = Raster::draw(key.camera, w, h, &surface, key.count);
                            let buffer = image::RgbaImage::from_raw(
                                w as u32,
                                h as u32,
                                std::mem::take(&mut raster.pixels),
                            )?;
                            let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
                            Some((
                                i,
                                Picture {
                                    key,
                                    raster,
                                    image,
                                    surface,
                                    start,
                                    hop,
                                },
                            ))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.drawing = false;
                if epoch == view.epoch {
                    for (i, picture) in images {
                        let pane = &mut view.panes[i];
                        if picture.key.revision < pane.cleared || pane.surface.columns.len() < 2 {
                            continue;
                        }
                        pane.discard(cx);
                        pane.picture = Some(picture);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pane(&self, i: usize, style: ControlStyle, cx: &mut Context<Self>) -> Stateful<Div> {
        let pane = &self.panes[i];
        let id = if i == 0 {
            "terrain-reference"
        } else {
            "terrain-mix"
        };
        let cell = Rc::clone(&pane.bounds);
        let view = cx.weak_entity();
        let image = pane.picture.as_ref().map(|p| p.image.clone());
        // Translate between observations along the projected time axis. The
        // cursor must undo exactly the same translation before depth picking.
        let (dx, dy) = if i == 1
            && let Some(pic) = pane.picture.as_ref()
        {
            let (x0, y0) = pic.raster.axis(0., 0.);
            let (x1, y1) = pic.raster.axis(1., 0.);
            let t = self.phase / (pic.key.count - 1) as f32;
            ((x0 - x1) * t, (y0 - y1) * t)
        } else {
            (0., 0.)
        };
        let background = canvas(
            move |bounds, window, _| {
                if cell.replace(Some(bounds)) != Some(bounds) {
                    window.on_next_frame(move |_, cx| {
                        let _ = view.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            move |mut bounds, _, window, _| {
                if let Some(image) = image {
                    bounds.origin.x += bounds.size.width * dx;
                    bounds.origin.y += bounds.size.height * dy;
                    let _ = window.paint_image(bounds, Default::default(), image, 0, false);
                }
            },
        )
        .absolute()
        .inset_0();
        let mut area = div()
            .id(id)
            .debug_selector(move || id.into())
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(style.background))
            .cursor(CursorStyle::Crosshair)
            .child(background);
        let name = if i == 0 {
            if self.follow {
                "a  reference · follow"
            } else {
                "a  reference · held"
            }
        } else if self.frozen {
            "b  mix · frozen"
        } else if self.transport.is_some() {
            "b  mix · live"
        } else {
            "b  mix · stopped"
        };
        let mut label = format!("{name}    {:+.1} db", pane.surface.mapping.gain);
        if i == 1 && self.transport.is_some() {
            label.push_str(&format!("    {} ms lookahead", self.delay_ms));
        }
        if let (Some(pic), Some(bounds)) = (&pane.picture, pane.bounds.get()) {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if let Some((_, pos)) = self.hover.filter(|(index, _)| *index == i) {
                let x = f32::from(pos.x - bounds.left()) / w - dx;
                let y = f32::from(pos.y - bounds.top()) / h - dy;
                if let Some((t, f)) = pic.raster.pick(
                    (x * pic.raster.width as f32) as usize,
                    (y * pic.raster.height as f32) as usize,
                ) && let Some((frame, hz, db)) = pic.surface.read(t, f, pic.key.count)
                {
                    let seconds = pic.start + frame as f64 * pic.hop;
                    label = format!("{name}    {seconds:.3} s   {hz:.2} hz   {db:.2} dbfs raw");
                }
            }
            if h >= 108. {
                let mut occupied: Vec<(f32, f32)> = Vec::new();
                let mut tick = |x: f32, y: f32, dx: f32, dy: f32, text: String| {
                    let (a, b) = pic.raster.axis(x, y);
                    let (left, top) = (a * w + dx, b * h + dy);
                    if left < 0.
                        || top < 18.
                        || top > h - 11.
                        || left > w - 38.
                        || occupied
                            .iter()
                            .any(|(l, t)| (l - left).abs() < 39. && (t - top).abs() < 11.)
                    {
                        return None;
                    }
                    occupied.push((left, top));
                    Some(
                        div()
                            .absolute()
                            .left(px(left))
                            .top(px(top))
                            .text_color(rgb(style.muted))
                            .child(theme::text(text)),
                    )
                };
                for (hz, caption) in [
                    (25., "25 hz"),
                    (80., "80"),
                    (300., "300"),
                    (1000., "1k"),
                    (3000., "3k"),
                    (16000., "16k"),
                    (8000., "8k"),
                ] {
                    if hz <= pic.surface.mapping.upper {
                        let y = geometry::depth(hz) / geometry::depth(pic.surface.mapping.upper);
                        area = area.children(tick(1., y, 12., -6., caption.into()));
                    }
                }
                for k in 0..=4 {
                    let x = k as f32 * 0.25;
                    let time = pic.start + f64::from(x) * (pic.key.count - 1) as f64 * pic.hop;
                    area = area.children(tick(x, 1., -15., 5., format!("{time:.1}s")));
                }
            }
        } else {
            let (selector, message) = if i == 0 && self.reference.is_none() {
                (
                    "terrain-empty",
                    "no reference · open reference to load audio",
                )
            } else if i == 0 && self.follow && !self.playing_reference {
                ("terrain-paused", "play the reference to follow its history")
            } else if i == 0 {
                ("terrain-loading", "measuring reference…")
            } else {
                ("terrain-waiting", "waiting for mix playback")
            };
            area = area.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(style.muted))
                    .debug_selector(move || selector.into())
                    .child(theme::text(message)),
            );
        }
        area.child(
            div()
                .absolute()
                .left(px(8.))
                .top(px(3.))
                .text_color(rgb(style.text))
                .child(theme::text(label)),
        )
        .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
            if let Some((origin, camera)) = view.drag
                && event.pressed_button == Some(MouseButton::Left)
            {
                view.prefs.yaw = camera.yaw + f32::from(event.position.x - origin.x) * 0.009;
                view.prefs.pitch = (camera.pitch + f32::from(event.position.y - origin.y) * 0.006)
                    .clamp(0.16, 1.4);
                view.hover = None;
            } else {
                view.hover = Some((i, event.position));
            }
            cx.notify();
        }))
        .on_hover(cx.listener(move |view, over: &bool, _, cx| {
            if !over && view.hover.is_some_and(|p| p.0 == i) {
                view.hover = None;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, event: &MouseDownEvent, _, cx| {
                view.drag = Some((event.position, view.camera()));
                cx.stop_propagation();
            }),
        )
    }

    fn controls(&self, style: ControlStyle, cx: &mut Context<Self>) -> Stateful<Div> {
        let button = |id: &'static str, label: String, tip: &'static str, on: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_shrink_0()
                .h(px(17.))
                .px(px(5.))
                .line_height(px(17.))
                .rounded(px(2.))
                .cursor_pointer()
                .whitespace_nowrap()
                .bg(rgb(if on { style.accent } else { style.raised }))
                .text_color(rgb(if on { style.accent_text } else { style.text }))
                .hover(move |s| s.bg(rgb(style.hover)).text_color(rgb(style.text)))
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: tip.into(),
                    })
                    .into()
                })
                .child(theme::text(label))
        };
        let editor = self.editor.clone();
        let reference = self.editor.clone();
        let play = self.editor.clone();
        let mut bar = div()
            .id("terrain-controls")
            .h(px(23.))
            .flex_shrink_0()
            .px_1()
            .bg(rgb(style.background))
            .gap(px(3.))
            .flex()
            .items_center()
            .overflow_x_scroll()
            .child(
                button(
                    "show-spectrum",
                    "spectrum".into(),
                    "return to the spectrum display",
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = editor.update(cx, |v, cx| v.show_terrain(false, cx));
                }),
            )
            .child(
                div()
                    .px_1()
                    .text_color(rgb(style.accent))
                    .child(theme::text("terrain")),
            )
            .child(
                button(
                    "terrain-editor",
                    "reference…".into(),
                    "load audio, seek or select a loop, then return to terrain",
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = reference.update(cx, |v, cx| v.select_terrain_excerpt(cx));
                }),
            )
            .when(self.reference.is_some(), |bar| {
                bar.child(
                    button(
                        "terrain-play-reference",
                        if self.playing_reference {
                            "pause a"
                        } else {
                            "play a"
                        }
                        .into(),
                        "start or pause the reference player",
                        self.playing_reference,
                    )
                    .on_click(move |_, _, cx| {
                        let _ = play.update(cx, |v, cx| v.reference_toggle_play(cx));
                    }),
                )
            });
        let prefs = self.prefs;
        let controls = [
            (
                "terrain-follow",
                "follow".into(),
                "follow the reference playhead · turn off to hold this excerpt",
                self.follow,
            ),
            (
                "terrain-freeze",
                "freeze".into(),
                "hold both surfaces without affecting playback",
                self.frozen,
            ),
            (
                "terrain-mono",
                if prefs.mono {
                    "mono sum".into()
                } else {
                    "stereo energy".into()
                },
                "toggle stereo power and mono sum for both surfaces",
                prefs.mono,
            ),
            (
                "terrain-history",
                format!("{:.1} s ▾", prefs.history as f32 * 0.02),
                "cycle the time span on both sides",
                false,
            ),
            (
                "terrain-reset",
                "reset".into(),
                "reset orbit and zoom · drag either surface to orbit",
                false,
            ),
            (
                "terrain-zoom",
                format!("zoom {:.0}%", prefs.zoom * 100.),
                "increase zoom · shift-click to decrease",
                false,
            ),
            (
                "terrain-detail",
                format!("detail {:.1}×", prefs.detail),
                "change height above 3 khz · shift-click to decrease",
                false,
            ),
            (
                "terrain-match",
                "match rms".into(),
                "hold display gains at −15 dbfs broadband rms · click again to clear",
                self.matched.is_some(),
            ),
            (
                "terrain-trim",
                format!("trim a {:+.1} db", self.trim),
                "reference display trim · click +0.5 db, shift-click −0.5 db, double-click resets",
                self.trim != 0.,
            ),
        ];
        for (id, label, tip, on) in controls {
            bar = bar.child(button(id, label, tip, on).on_click(cx.listener(
                move |v, e: &gpui::ClickEvent, _, cx| {
                    let step = if e.modifiers().shift { -1. } else { 1. };
                    v.message = None;
                    match id {
                        "terrain-follow" => {
                            v.follow = !v.follow;
                            v.held = v.excerpt.filter(|range| !v.follow && range.count >= 2);
                        }
                        "terrain-freeze" => {
                            v.frozen = !v.frozen;
                            v.suspend();
                        }
                        "terrain-mono" => {
                            v.prefs.mono = !v.prefs.mono;
                            v.matched = None;
                        }
                        "terrain-history" => {
                            let options = TerrainPreferences::HISTORIES;
                            let current = options
                                .iter()
                                .position(|&n| n == v.prefs.history)
                                .unwrap_or(1);
                            v.prefs.history = options[(current + 1) % options.len()];
                            if let Some(range) = &mut v.held
                                && let Some(audio) = v.reference.as_ref().and_then(Weak::upgrade)
                            {
                                let hop = (audio.sample_rate() as usize + 25) / 50;
                                *range = Excerpt::new(
                                    range.start,
                                    audio.frames().len(),
                                    v.prefs.history,
                                    hop,
                                    false,
                                );
                            }
                        }
                        "terrain-reset" => {
                            let c = Camera::default();
                            v.prefs.yaw = c.yaw;
                            v.prefs.pitch = c.pitch;
                            v.prefs.zoom = c.zoom;
                        }
                        "terrain-zoom" => {
                            v.prefs.zoom = (v.prefs.zoom + step * 0.1).clamp(0.6, 1.6)
                        }
                        "terrain-detail" => {
                            v.prefs.detail = (v.prefs.detail + step * 0.1).clamp(0., 2.)
                        }
                        "terrain-trim" => {
                            v.trim = if e.click_count() > 1 {
                                0.
                            } else {
                                (v.trim + step * 0.5).clamp(-24., 24.)
                            }
                        }
                        "terrain-match" if v.matched.take().is_none() => {
                            if let [Some(a), Some(b)] = v
                                .panes
                                .each_ref()
                                .map(|pane| pane.surface.match_gain(v.prefs.history))
                            {
                                v.matched = Some([a, b]);
                                v.trim = 0.;
                            } else {
                                v.message = Some("match needs ≥1 s of signal on each side".into());
                            }
                        }
                        "terrain-match" => {}
                        _ => return,
                    }
                    v.map();
                    if v.prefs != prefs {
                        v.save(cx);
                    }
                    cx.notify();
                },
            )));
        }
        bar
    }
}

impl Render for Terrain {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style =
            theme::device_style(theme::ActiveTheme::get(cx), theme::DeviceStyleRole::Display);
        self.draw(window.scale_factor(), cx);
        let end_drag =
            |view: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                if view.drag.take().is_some() {
                    view.save(cx);
                }
            };
        div()
            .id("terrain")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(px(10.))
            .line_height(px(12.))
            .child(self.controls(style, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .gap(px(1.))
                    .child(self.pane(0, style, cx))
                    .child(self.pane(1, style, cx))
                    .when_some(self.message.as_ref(), |row, message| {
                        row.child(
                            div()
                                .absolute()
                                .top_0()
                                .left(relative(0.25))
                                .bg(rgb(style.raised))
                                .text_color(rgb(style.text))
                                .child(theme::text(message)),
                        )
                    }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(end_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(end_drag))
    }
}
