use crate::app::{Daw, HEADER_HEIGHT, TRACK_COLORS};
use crate::theme;
use gpui::{Context, Div, Window, div, prelude::*, px, rgb};
use hex_engine::live::{Command, Mode, NAMES, TRACKS};

impl Daw {
    pub(crate) fn button(
        active_theme: theme::ActiveTheme,
        label: &'static str,
        active: bool,
    ) -> Div {
        hex_widgets::action(theme::text(label), theme::action_style(active_theme))
            .min_w(px(28.0))
            .h(px(26.0))
            .px_2()
            .text_sm()
            .bg(rgb(if active {
                active_theme.color(theme::PaletteRole::PrimaryDark)
            } else {
                active_theme.color(theme::PaletteRole::Raised)
            }))
            .text_color(rgb(if active {
                active_theme.color(theme::PaletteRole::Text)
            } else {
                active_theme.color(theme::PaletteRole::Muted)
            }))
    }

    pub(crate) fn toggle_button(
        active_theme: theme::ActiveTheme,
        label: &'static str,
        active: bool,
    ) -> Div {
        Self::button(active_theme, label, active).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
    }

    pub(crate) fn with_tooltip(
        button: gpui::Stateful<Div>,
        description: &'static str,
    ) -> gpui::Stateful<Div> {
        button.tooltip(move |_, cx| cx.new(|_| SmallTooltip { description }).into())
    }

    pub(crate) fn transport(&self, window: &Window, cx: &mut Context<Self>, beat: f64) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let playing = self.playing();
        div()
            .relative()
            .h(px(HEADER_HEIGHT))
            .flex()
            .items_center()
            .gap_1()
            .pl(px(theme::TITLEBAR_LEADING_INSET))
            .pr(px(theme::TITLEBAR_TRAILING_INSET))
            .border_b_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .children(crate::window_chrome::windows_drag_region(
                window,
                HEADER_HEIGHT,
                None,
            ))
            .child(
                div()
                    .px_2()
                    .text_sm()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
                    .child(theme::text("hex")),
            )
            .child(
                Self::with_tooltip(
                    Self::toggle_button(active_theme, "◀", false).id("browser-toggle"),
                    "toggle browser",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.browser_open = !this.browser_open;
                    cx.notify();
                })),
            )
            .child(
                Self::with_tooltip(
                    Self::toggle_button(active_theme, if playing { "Ⅱ" } else { "▶" }, playing)
                        .id("play"),
                    if playing {
                        "pause playback"
                    } else {
                        "start playback · space"
                    },
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle();
                    cx.notify();
                })),
            )
            .child(
                Self::with_tooltip(
                    Self::toggle_button(active_theme, "■", false).id("stop"),
                    "stop and return to start · escape",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.stop();
                    cx.notify();
                })),
            )
            .child(div().w(px(8.0)))
            .child(
                Self::with_tooltip(
                    Self::button(active_theme, "−", false).id("tempo-down"),
                    "decrease tempo",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    let bpm = (this.bpm - 1.0).max(20.0);
                    if this.send(Command::Tempo(bpm)) {
                        this.bpm = bpm;
                    }
                    cx.notify();
                })),
            )
            .child(
                div()
                    .w(px(64.0))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .child(theme::text(format!("{:.0} bpm", self.bpm))),
            )
            .child(
                Self::with_tooltip(
                    Self::button(active_theme, "+", false).id("tempo-up"),
                    "increase tempo",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    let bpm = (this.bpm + 1.0).min(300.0);
                    if this.send(Command::Tempo(bpm)) {
                        this.bpm = bpm;
                    }
                    cx.notify();
                })),
            )
            .child(div().w(px(8.0)))
            .child(
                div()
                    .w(px(72.0))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .child(theme::text(format!(
                        "{}.{}.{:02}",
                        (beat / 4.0) as usize + 1,
                        beat as usize % 4 + 1,
                        (beat.fract() * 100.0) as usize
                    ))),
            )
            .child(div().flex_1())
            .child(
                Self::with_tooltip(
                    Self::toggle_button(
                        active_theme,
                        "arrangement",
                        self.mode == Mode::Arrangement,
                    )
                    .id("arrangement"),
                    "show arrangement",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.send(Command::Mode(Mode::Arrangement)) {
                        this.mode = Mode::Arrangement;
                    }
                    cx.notify();
                })),
            )
            .child(
                Self::with_tooltip(
                    Self::toggle_button(active_theme, "session", self.mode == Mode::Session)
                        .id("session"),
                    "show session",
                )
                .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.send(Command::Mode(Mode::Session)) {
                        this.mode = Mode::Session;
                    }
                    cx.notify();
                })),
            )
            .child(div().w(px(8.0)))
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text("first light · demo")),
            )
            .child(crate::build_info::label(active_theme))
            .children(crate::window_chrome::windows_caption_controls(
                active_theme,
                window,
                HEADER_HEIGHT,
                None,
                None,
            ))
    }

    pub(crate) fn browser(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let mut browser = div()
            .id("browser")
            .w(px(188.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)));
        if !self.browser_open {
            return browser.w(px(30.0)).child(
                Self::with_tooltip(
                    Self::toggle_button(active_theme, ">", false).id("browser-expand"),
                    "show browser",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.browser_open = true;
                    cx.notify();
                })),
            );
        }

        browser = browser
            .child(
                div()
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .child(theme::text("demo sources"))
                    .child(
                        div()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .child(theme::text("⌕")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text("all"))
                    .child(theme::text("·"))
                    .child(theme::text("audio"))
                    .child(theme::text("·"))
                    .child(theme::text("tracks")),
            );
        for track in 0..TRACKS {
            let selected = self.selected == track;
            browser = browser.child(
                div()
                    .id(("source", track))
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .cursor_pointer()
                    .bg(rgb(if selected {
                        active_theme.color(theme::PaletteRole::Raised)
                    } else {
                        active_theme.color(theme::PaletteRole::Surface)
                    }))
                    .hover(move |style| {
                        style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    })
                    .text_xs()
                    .text_color(rgb(if selected {
                        active_theme.color(theme::PaletteRole::Text)
                    } else {
                        active_theme.color(theme::PaletteRole::Muted)
                    }))
                    .child(div().w(px(3.0)).h(px(14.0)).bg(rgb(TRACK_COLORS[track])))
                    .child(theme::text(NAMES[track]))
                    .child(div().flex_1())
                    .child(theme::text("×2"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = track;
                        cx.notify();
                    })),
            );
        }
        browser.child(div().flex_1()).child(
            div()
                .h(px(24.0))
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .child(theme::text("generated · 4 stereo sources")),
        )
    }
}

struct SmallTooltip {
    description: &'static str,
}

impl Render for SmallTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::tooltips::view(
            &crate::tooltips::Kind::Identification,
            self.description,
            _cx,
        )
    }
}
