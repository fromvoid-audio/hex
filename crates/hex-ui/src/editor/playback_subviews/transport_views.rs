//! Isolated transport readout, metronome beat icon, CPU meter, and status-bar output meter subviews.
use super::*;

const METRONOME_RECT_WIDTH: f32 = 5.0;
const METRONOME_RECT_HEIGHT: f32 = 8.0;
const METRONOME_RECT_GAP: f32 = 2.0;

/// Which of the two metronome indicator rectangles is currently filled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum MetronomeBeatPhase {
    /// Left rectangle filled, right rectangle outlined (resting and even pulses: beat 1, 3, ...).
    #[default]
    Left,
    /// Left rectangle outlined, right rectangle filled (odd pulses: beat 2, 4, ...).
    Right,
}

/// Visual snapshot for [`MetronomeView`]; identical consecutive states skip repainting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct MetronomeVisualState {
    pub(super) pending: bool,
    pub(super) phase: MetronomeBeatPhase,
    pub(super) action_style: hex_widgets::ActionStyle,
    pub(super) icon_color: u32,
}

/// Compute which of the two metronome indicator rectangles is filled at `frame`.
///
/// Matches `hex_engine::playback::metronome`'s click clock: denominator beats
/// start at each meter marker (`ordinal = 0`, left filled) and alternate on
/// every subsequent beat, ignoring offbeat hats, while playback is
/// running. Resets to [`MetronomeBeatPhase::Left`] when disabled or stopped.
pub(in crate::editor) fn metronome_beat_phase(
    enabled: bool,
    playing: bool,
    frame: u64,
    tempo_map: &hex_project::TempoMap,
    meter_map: &hex_project::MeterMap,
) -> MetronomeBeatPhase {
    if !enabled || !playing {
        return MetronomeBeatPhase::Left;
    }
    let Ok(beat) = tempo_map.frame_to_beat(frame) else {
        return MetronomeBeatPhase::Left;
    };
    let points = meter_map.points();
    let index = points
        .partition_point(|point| point.beat().raw() <= beat.raw())
        .saturating_sub(1);
    let Some(point) = points.get(index) else {
        return MetronomeBeatPhase::Left;
    };
    let denominator = u64::from(point.meter().denominator());
    if denominator == 0 {
        return MetronomeBeatPhase::Left;
    }
    let step = (4_u64 * hex_project::BeatTime::ONE.raw()) / denominator;
    if step == 0 {
        return MetronomeBeatPhase::Left;
    }
    let delta = beat.raw().saturating_sub(point.beat().raw());
    let mut ordinal = delta / step;
    // Align with `hex_engine::playback::metronome` on rounded boundary frames
    // where `beat_to_frame(next_pulse) == frame` while `frame_to_beat(frame)`
    // rounds slightly below `next_pulse`.
    let next_raw =
        u128::from(point.beat().raw()) + u128::from(ordinal).saturating_add(1) * u128::from(step);
    if let Some(next_marker) = points.get(index + 1)
        && u128::from(next_marker.beat().raw()) <= next_raw
    {
        if tempo_map
            .beat_to_frame(next_marker.beat())
            .is_ok_and(|marker_frame| marker_frame <= frame)
        {
            return MetronomeBeatPhase::Left;
        }
    } else if let Ok(next_raw) = u64::try_from(next_raw)
        && tempo_map
            .beat_to_frame(hex_project::BeatTime::from_raw(next_raw))
            .is_ok_and(|pulse_frame| pulse_frame <= frame)
    {
        ordinal = ordinal.saturating_add(1);
    }
    if ordinal.is_multiple_of(2) {
        MetronomeBeatPhase::Left
    } else {
        MetronomeBeatPhase::Right
    }
}

fn metronome_rect(filled: bool, color: u32, selector: &'static str) -> Div {
    let rect = div()
        .debug_selector(move || selector.into())
        .w(px(METRONOME_RECT_WIDTH))
        .h(px(METRONOME_RECT_HEIGHT))
        .rounded(px(1.0))
        .border_1()
        .border_color(rgb(color));
    if filled { rect.bg(rgb(color)) } else { rect }
}

/// Isolated toolbar metronome toggle (`toggle metronome`) with two blinking beat rects.
pub(in crate::editor) struct MetronomeView {
    editor: WeakEntity<EditorView>,
    state: MetronomeVisualState,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    use_sibling_overlay: Rc<Cell<bool>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl MetronomeView {
    pub(super) fn new(
        editor: WeakEntity<EditorView>,
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        use_sibling_overlay: Rc<Cell<bool>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        let active_theme = theme.active_theme();
        Self {
            editor,
            state: MetronomeVisualState {
                pending: false,
                phase: MetronomeBeatPhase::Left,
                action_style: theme::action_style(active_theme),
                icon_color: active_theme.color(theme::PaletteRole::Muted),
            },
            slots,
            use_sibling_overlay,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, next: MetronomeVisualState) -> bool {
        if self.state == next {
            return false;
        }
        self.state = next;
        true
    }
}

impl Render for MetronomeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let left_filled = self.state.phase == MetronomeBeatPhase::Left;
        let right_filled = !left_filled;
        let icon_color = self.state.icon_color;
        let editor = self.editor.clone();
        let menu_editor = self.editor.clone();
        let button = hex_widgets::action_surface(self.state.action_style)
            .id("toggle metronome")
            .debug_selector(|| "toggle metronome".into())
            .when(cfg!(target_os = "windows"), |el| el.occlude())
            .w(px(crate::editor::header::CONTROL_SIZE))
            .h(px(crate::editor::header::CONTROL_SIZE))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .opacity(if self.state.pending { 0.45 } else { 1.0 })
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: shortcut!(
                        "toggle metronome · ",
                        cmd,
                        "+k / § · right-click for volume and sound"
                    )
                    .into(),
                })
                .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let _ = menu_editor.update(cx, |view, cx| {
                    view.open_metronome_menu(event.position, window, cx);
                });
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = editor.update(cx, |view, cx| {
                    view.toggle_metronome();
                    cx.notify();
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(METRONOME_RECT_GAP))
                    .child(metronome_rect(
                        left_filled,
                        icon_color,
                        if left_filled {
                            "metronome-beat-left-filled"
                        } else {
                            "metronome-beat-left-outline"
                        },
                    ))
                    .child(metronome_rect(
                        right_filled,
                        icon_color,
                        if right_filled {
                            "metronome-beat-right-filled"
                        } else {
                            "metronome-beat-right-outline"
                        },
                    )),
            );
        if !self.use_sibling_overlay.get() {
            return button.into_any_element();
        }
        let Some(bounds) = self
            .slots
            .try_borrow()
            .ok()
            .and_then(|slots| slots.metronome)
        else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .children([button])
            .into_any_element()
    }
}

/// Isolated transport position readout (`project position`).
pub(in crate::editor) struct TransportReadoutView {
    last_millis: Option<u64>,
    label: SharedString,
    text_color: u32,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    use_sibling_overlay: Rc<Cell<bool>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl TransportReadoutView {
    pub(super) fn new(
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        use_sibling_overlay: Rc<Cell<bool>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        Self {
            last_millis: None,
            label: theme::text("1.1.1"),
            text_color: theme::color_in(theme, theme::PaletteRole::Text),
            slots,
            use_sibling_overlay,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync_millis(
        &mut self,
        millis: u64,
        text_color: u32,
        format_label: impl FnOnce() -> String,
    ) -> bool {
        if self.last_millis == Some(millis) && self.text_color == text_color {
            return false;
        }
        let next_label = if self.last_millis == Some(millis) {
            None
        } else {
            Some(theme::text(format_label()))
        };
        let changed = self.text_color != text_color
            || next_label
                .as_ref()
                .is_some_and(|label| self.label != *label);
        self.last_millis = Some(millis);
        if let Some(label) = next_label {
            self.label = label;
        }
        self.text_color = text_color;
        changed
    }
}

impl Render for TransportReadoutView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let content = div()
            .debug_selector(|| "project position".into())
            .px(px(4.0))
            .max_w(px(82.0))
            .flex_shrink_0()
            .line_clamp(1)
            .text_ellipsis()
            .text_xs()
            .text_color(rgb(self.text_color))
            .child(self.label.clone());
        if !self.use_sibling_overlay.get() {
            return content.into_any_element();
        }
        let Some(bounds) = self
            .slots
            .try_borrow()
            .ok()
            .and_then(|slots| slots.position_readout)
        else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .flex()
            .items_center()
            .child(content)
            .into_any_element()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CpuMeterKey {
    average_bits: Option<u64>,
    peak_bits: u64,
    frames: u32,
    sample_rate: u32,
    over_budget_count: u64,
}

impl CpuMeterKey {
    fn from_meter(meter: &crate::editor::cpu_meter::CpuMeter) -> Self {
        Self {
            average_bits: meter.average_percent().map(f64::to_bits),
            peak_bits: meter.peak_percent().to_bits(),
            frames: meter.frames(),
            sample_rate: meter.sample_rate(),
            over_budget_count: meter.over_budget_count(),
        }
    }
}

/// Isolated CPU meter readout and overload reset control (`editor-cpu-meter`).
pub(in crate::editor) struct CpuMeterView {
    editor: WeakEntity<EditorView>,
    last_key: Option<CpuMeterKey>,
    label: SharedString,
    description: SharedString,
    fraction: f32,
    warning: bool,
    warning_color: u32,
    secondary_color: u32,
    muted_color: u32,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    use_sibling_overlay: Rc<Cell<bool>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl CpuMeterView {
    pub(super) fn new(
        editor: WeakEntity<EditorView>,
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        use_sibling_overlay: Rc<Cell<bool>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        let active_theme = theme.active_theme();
        Self {
            editor,
            last_key: None,
            label: theme::text("cpu --"),
            description: theme::text("audio cpu meter"),
            fraction: 0.0,
            warning: false,
            warning_color: active_theme.color(theme::PaletteRole::Warning),
            secondary_color: active_theme.color(theme::PaletteRole::Secondary),
            muted_color: active_theme.color(theme::PaletteRole::Muted),
            slots,
            use_sibling_overlay,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync_from(
        &mut self,
        meter: &crate::editor::cpu_meter::CpuMeter,
        colors: (u32, u32, u32),
    ) -> bool {
        let key = CpuMeterKey::from_meter(meter);
        let fraction = meter.fraction();
        let warning = meter.warning();
        let same_key = self.last_key == Some(key);
        let same_visual = self.fraction.to_bits() == fraction.to_bits()
            && self.warning == warning
            && (self.warning_color, self.secondary_color, self.muted_color) == colors;
        if same_key && same_visual {
            return false;
        }
        let mut changed = !same_visual;
        if !same_key {
            let next_label = theme::text(meter.label());
            let next_description = theme::text(meter.description());
            self.last_key = Some(key);
            if self.label != next_label || self.description != next_description {
                self.label = next_label;
                self.description = next_description;
                changed = true;
            }
        }
        self.fraction = fraction;
        self.warning = warning;
        (self.warning_color, self.secondary_color, self.muted_color) = colors;
        changed
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn sync(
        &mut self,
        label: String,
        description: String,
        fraction: f32,
        warning: bool,
        colors: (u32, u32, u32),
    ) -> bool {
        let label = theme::text(label);
        let description = theme::text(description);
        if self.label == label
            && self.description == description
            && self.fraction.to_bits() == fraction.to_bits()
            && self.warning == warning
            && (self.warning_color, self.secondary_color, self.muted_color) == colors
        {
            return false;
        }
        self.last_key = None;
        self.label = label;
        self.description = description;
        self.fraction = fraction;
        self.warning = warning;
        (self.warning_color, self.secondary_color, self.muted_color) = colors;
        true
    }
}

impl Render for CpuMeterView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::action_style(active_theme);
        let border_color = if self.warning {
            self.warning_color
        } else {
            active_theme.color(theme::PaletteRole::Border)
        };
        let fill_color = if self.warning {
            self.warning_color
        } else {
            self.secondary_color
        };
        let fill_alpha = if self.warning { 0.28 } else { 0.20 };
        let inner_width = CPU_METER_WIDTH - 2.0; // one-pixel border on each side
        let fill_width = if self.fraction.is_finite() {
            inner_width * self.fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hover_text = if self.warning {
            self.warning_color
        } else {
            style.hover_text.unwrap_or(style.text)
        };
        let description = self.description.clone();
        let editor = self.editor.clone();
        let cpu_meter = div()
            .id("editor-cpu-meter")
            .debug_selector(|| "editor-cpu-meter".into())
            .w(px(CPU_METER_WIDTH))
            .h(px(CPU_METER_HEIGHT))
            .relative()
            .overflow_hidden()
            .rounded_full()
            .border_1()
            .border_color(rgb(border_color))
            .bg(rgb(style.background))
            .px(px(7.0))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_xs()
            .cursor_pointer()
            .text_color(rgb(if self.warning {
                self.warning_color
            } else {
                self.muted_color
            }))
            .hover(move |hover| {
                hover
                    .bg(rgb(style.hover_background))
                    .text_color(rgb(hover_text))
            })
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let _ = editor.update(cx, |view, cx| {
                    view.toggle_cpu_profiler(window, cx);
                });
            })
            .when(fill_width > 0.0, |pill| {
                pill.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(fill_width))
                        .overflow_hidden()
                        // GPUI masks are rectangular. Reveal a slice of the full
                        // inner pill so small readings follow the curved edge.
                        .child(
                            div()
                                .debug_selector(|| "cpu-load-fill".into())
                                .w(px(inner_width))
                                .h_full()
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(gpui::Hsla::from(rgb(fill_color)).alpha(fill_alpha)),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .whitespace_nowrap()
                    .child(self.label.clone()),
            );
        if !self.use_sibling_overlay.get() {
            return cpu_meter.into_any_element();
        }
        let Some(bounds) = self
            .slots
            .try_borrow()
            .ok()
            .and_then(|slots| slots.cpu_meter)
        else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .children([cpu_meter])
            .into_any_element()
    }
}

/// Isolated status-bar stereo output meter (`output-meter`).
pub(in crate::editor) struct OutputMeterView {
    editor: WeakEntity<EditorView>,
    meter_input: MeterInput,
    reading: MeterReading,
    target_db: Option<f32>,
    palette: ThemePreferences,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    use_sibling_overlay: Rc<Cell<bool>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl OutputMeterView {
    pub(super) fn new(
        editor: WeakEntity<EditorView>,
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        use_sibling_overlay: Rc<Cell<bool>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        Self {
            editor,
            meter_input: MeterInput::Offline,
            reading: MeterReading::default(),
            target_db: None,
            palette: theme::preferences_in(theme),
            slots,
            use_sibling_overlay,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(
        &mut self,
        meter_input: MeterInput,
        reading: MeterReading,
        target_db: Option<f32>,
        palette: ThemePreferences,
    ) -> bool {
        if meter_input_bits_eq(self.meter_input, meter_input)
            && reading_bits_eq(self.reading, reading)
            && self.target_db.map(f32::to_bits) == target_db.map(f32::to_bits)
            && self.palette == palette
        {
            return false;
        }
        self.meter_input = meter_input;
        self.reading = reading;
        self.target_db = target_db;
        self.palette = palette;
        true
    }
}

fn meter_input_bits_eq(a: MeterInput, b: MeterInput) -> bool {
    match (a, b) {
        (MeterInput::Offline, MeterInput::Offline)
        | (MeterInput::Stopped, MeterInput::Stopped)
        | (MeterInput::Fault, MeterInput::Fault) => true,
        (
            MeterInput::Last {
                left: al,
                right: ar,
            },
            MeterInput::Last {
                left: bl,
                right: br,
            },
        ) => al.to_bits() == bl.to_bits() && ar.to_bits() == br.to_bits(),
        _ => false,
    }
}

impl Render for OutputMeterView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let meter_input = self.meter_input;
        let editor = self.editor.clone();
        let meter = crate::output_meter::render_unified_with_target(
            &*cx,
            meter_input,
            self.reading,
            self.target_db,
        )
        .on_mouse_down(
            MouseButton::Right,
            move |event: &gpui::MouseDownEvent, window, cx| {
                let _ = editor.update(cx, |view, cx| {
                    view.open_target_gain_menu(event.position, window, cx);
                });
                cx.stop_propagation();
            },
        )
        .tooltip(move |_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: crate::output_meter::description(meter_input).into(),
            })
            .into()
        });
        if !self.use_sibling_overlay.get() {
            return meter.into_any_element();
        }
        let Some(bounds) = self
            .slots
            .try_borrow()
            .ok()
            .and_then(|slots| slots.output_meter)
        else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .children([meter])
            .into_any_element()
    }
}

#[cfg(test)]
mod lazy_sync_tests {
    use super::*;

    #[test]
    fn transport_readout_sync_millis_skips_formatting_when_unchanged() {
        let slots = Rc::new(RefCell::new(PlaybackOverlaySlots::default()));
        let use_overlay = Rc::new(Cell::new(false));
        let active_theme = theme::ActiveTheme::from_preferences(ThemePreferences::default());
        let color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let mut readout = TransportReadoutView::new(slots, use_overlay, active_theme);
        let mut calls = 0usize;

        assert!(readout.sync_millis(1_250, color, || {
            calls += 1;
            "0:01.250".into()
        }));
        assert_eq!(calls, 1);

        assert!(!readout.sync_millis(1_250, color, || {
            calls += 1;
            "0:01.250".into()
        }));
        assert_eq!(calls, 1, "unchanged millis + color must skip formatting");

        assert!(readout.sync_millis(1_250, color ^ 1, || {
            calls += 1;
            "0:01.250".into()
        }));
        assert_eq!(
            calls, 1,
            "color-only change must still skip label formatting"
        );
    }

    #[test]
    fn focal_headers_sync_entries_skips_redundant_updates() {
        let slots = Rc::new(RefCell::new(PlaybackOverlaySlots::default()));
        let mut headers = FocalHeadersView::new(slots);
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
        let hex_project::Created::Track(t1) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "a".into() },
            ))
            .unwrap()
        else {
            unreachable!();
        };
        let hex_project::Created::Track(t2) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "b".into() },
            ))
            .unwrap()
        else {
            unreachable!();
        };

        assert!(
            !headers.clear(),
            "clearing already-empty headers is a no-op"
        );
        assert!(headers.sync_entries([(t1, 0x112233), (t2, 0x445566)]));
        assert!(
            !headers.sync_entries([(t1, 0x112233), (t2, 0x445566)]),
            "identical active focal tracks must report unchanged"
        );
        assert!(headers.sync_entries([(t1, 0x112233)]));
        assert!(headers.clear());
        assert!(!headers.clear());
    }

    #[test]
    fn meter_input_bits_eq_treats_identical_nan_payloads_as_equal() {
        let nan = MeterInput::Last {
            left: f32::NAN,
            right: 0.5,
        };
        assert!(meter_input_bits_eq(nan, nan));
        assert!(!meter_input_bits_eq(
            nan,
            MeterInput::Last {
                left: 0.0,
                right: 0.5
            }
        ));
    }

    #[test]
    fn metronome_beat_phase_alternates_on_beats_and_resets_when_off_or_stopped() {
        use hex_project::{BeatTime, Meter, MeterMap, MeterPoint, Tempo, TempoMap};

        let tempo_120 = TempoMap::constant(48_000, Tempo::new(120_000_000).unwrap()).unwrap();
        let common = MeterMap::common_time();

        // Off or stopped always rests on Left, even when positioned on an odd beat.
        for frame in [0_u64, 24_000, 48_000, 72_000] {
            assert_eq!(
                metronome_beat_phase(false, true, frame, &tempo_120, &common),
                MetronomeBeatPhase::Left
            );
            assert_eq!(
                metronome_beat_phase(true, false, frame, &tempo_120, &common),
                MetronomeBeatPhase::Left
            );
        }

        // Enabled and playing in 4/4 at 120 BPM (24,000 frames per quarter-note beat).
        assert_eq!(
            metronome_beat_phase(true, true, 0, &tempo_120, &common),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 23_999, &tempo_120, &common),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 24_000, &tempo_120, &common),
            MetronomeBeatPhase::Right
        );
        assert_eq!(
            metronome_beat_phase(true, true, 47_999, &tempo_120, &common),
            MetronomeBeatPhase::Right
        );
        assert_eq!(
            metronome_beat_phase(true, true, 48_000, &tempo_120, &common),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 72_000, &tempo_120, &common),
            MetronomeBeatPhase::Right
        );

        // Odd meter (3/4) keeps swapping across barlines rather than repeating Left twice.
        let three_four = MeterMap::new(vec![MeterPoint::new(
            BeatTime::ZERO,
            Meter::new(3, 4).unwrap(),
        )])
        .unwrap();
        let expected_three_four = [
            MetronomeBeatPhase::Left,
            MetronomeBeatPhase::Right,
            MetronomeBeatPhase::Left,
            MetronomeBeatPhase::Right,
            MetronomeBeatPhase::Left,
            MetronomeBeatPhase::Right,
        ];
        for (beat, expected) in expected_three_four.into_iter().enumerate() {
            assert_eq!(
                metronome_beat_phase(true, true, beat as u64 * 24_000, &tempo_120, &three_four),
                expected,
                "3/4 beat {beat}"
            );
        }

        // Compound denominator (6/8) swaps on eighth-note beats (12,000 frames at 120 BPM).
        let six_eight = MeterMap::new(vec![MeterPoint::new(
            BeatTime::ZERO,
            Meter::new(6, 8).unwrap(),
        )])
        .unwrap();
        assert_eq!(
            metronome_beat_phase(true, true, 0, &tempo_120, &six_eight),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 12_000, &tempo_120, &six_eight),
            MetronomeBeatPhase::Right
        );
        assert_eq!(
            metronome_beat_phase(true, true, 24_000, &tempo_120, &six_eight),
            MetronomeBeatPhase::Left
        );

        // Mid-song meter marker resets the phase cleanly to Left on the marker downbeat.
        let meter_change = MeterMap::new(vec![
            MeterPoint::new(BeatTime::ZERO, Meter::new(3, 4).unwrap()),
            MeterPoint::new(
                BeatTime::from_quarters(3).unwrap(),
                Meter::new(4, 4).unwrap(),
            ),
        ])
        .unwrap();
        assert_eq!(
            metronome_beat_phase(true, true, 48_000, &tempo_120, &meter_change),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 72_000, &tempo_120, &meter_change),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, 96_000, &tempo_120, &meter_change),
            MetronomeBeatPhase::Right
        );

        // Non-integer-frame tempo aligns with the exact `beat_to_frame` boundary.
        let tempo_127 = TempoMap::constant(48_000, Tempo::new(127_000_000).unwrap()).unwrap();
        let beat_one_frame = tempo_127.beat_to_frame(BeatTime::ONE).unwrap();
        assert_eq!(
            metronome_beat_phase(true, true, beat_one_frame - 1, &tempo_127, &common),
            MetronomeBeatPhase::Left
        );
        assert_eq!(
            metronome_beat_phase(true, true, beat_one_frame, &tempo_127, &common),
            MetronomeBeatPhase::Right
        );
    }

    #[test]
    fn metronome_view_sync_skips_unchanged_state() {
        let slots = Rc::new(RefCell::new(PlaybackOverlaySlots::default()));
        let use_overlay = Rc::new(Cell::new(false));
        let active_theme = theme::ActiveTheme::from_preferences(ThemePreferences::default());
        let mut view =
            MetronomeView::new(WeakEntity::new_invalid(), slots, use_overlay, active_theme);
        let initial = view.state;
        assert!(!view.sync(initial));

        let enabled_left = MetronomeVisualState {
            icon_color: active_theme.color(theme::PaletteRole::Primary),
            ..initial
        };
        assert!(view.sync(enabled_left));
        assert!(!view.sync(enabled_left));

        let enabled_right = MetronomeVisualState {
            phase: MetronomeBeatPhase::Right,
            ..enabled_left
        };
        assert!(view.sync(enabled_right));
        assert!(!view.sync(enabled_right));
    }
}
