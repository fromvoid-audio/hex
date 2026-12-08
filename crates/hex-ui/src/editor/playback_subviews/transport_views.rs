//! Isolated transport readout, CPU meter, and status-bar output meter subviews.
use super::*;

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
    primary_color: u32,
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
            primary_color: active_theme.color(theme::PaletteRole::Primary),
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
            && (self.primary_color, self.secondary_color, self.muted_color) == colors;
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
        (self.primary_color, self.secondary_color, self.muted_color) = colors;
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
            && (self.primary_color, self.secondary_color, self.muted_color) == colors
        {
            return false;
        }
        self.last_key = None;
        self.label = label;
        self.description = description;
        self.fraction = fraction;
        self.warning = warning;
        (self.primary_color, self.secondary_color, self.muted_color) = colors;
        true
    }
}

impl Render for CpuMeterView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let description = self.description.clone();
        let editor = self.editor.clone();
        let cpu_meter = div()
            .id("editor-cpu-meter")
            .debug_selector(|| "editor-cpu-meter".into())
            .w(px(CPU_METER_WIDTH))
            .h_full()
            .relative()
            .flex()
            .items_center()
            .justify_end()
            .flex_shrink_0()
            .text_xs()
            .text_right()
            .cursor_pointer()
            .text_color(rgb(if self.warning {
                self.primary_color
            } else {
                self.muted_color
            }))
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
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .h(px(2.0))
                    .w(px(CPU_METER_WIDTH * self.fraction))
                    .bg(rgb(if self.warning {
                        self.primary_color
                    } else {
                        self.secondary_color
                    })),
            )
            .child(self.label.clone());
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
}
