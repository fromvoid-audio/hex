//! Isolated transport readout, CPU meter, and status-bar output meter subviews.
use super::*;

/// Isolated transport position readout (`project position`).
pub(in crate::editor) struct TransportReadoutView {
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
            label: theme::text("1.1.1"),
            text_color: theme::color_in(theme, theme::PaletteRole::Text),
            slots,
            use_sibling_overlay,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, label: String, text_color: u32) -> bool {
        let label = theme::text(label);
        if self.label == label && self.text_color == text_color {
            return false;
        }
        self.label = label;
        self.text_color = text_color;
        true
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
            .child(theme::text(&self.label));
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

/// Isolated CPU meter readout and overload reset control (`editor-cpu-meter`).
pub(in crate::editor) struct CpuMeterView {
    editor: WeakEntity<EditorView>,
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

    pub(super) fn sync(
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
            .child(theme::text(&self.label));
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
        if self.meter_input == meter_input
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
