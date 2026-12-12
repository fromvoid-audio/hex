//! Read-only device slots share the unused space between peak and mixer controls.
use super::*;
use hex_engine::NativeDeviceClass;
use hex_project::TrackDeviceRef;

impl EditorView {
    pub(in crate::editor) fn console_device_slots<'a>(
        &mut self,
        id: impl Into<gpui::ElementId>,
        devices: impl Iterator<Item = TrackDeviceRef<'a>>,
        active_theme: theme::ActiveTheme,
    ) -> Div {
        let mut devices = devices.peekable();
        if devices.peek().is_none() {
            return div().flex_1();
        }
        let mut slots = div()
            .id(id)
            .w_full()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .overflow_y_scroll();
        for entry in devices {
            let (device, class) = match entry {
                TrackDeviceRef::MidiProcessor(d) => (d, NativeDeviceClass::MidiProcessor),
                TrackDeviceRef::Instrument(d) => (d, NativeDeviceClass::Instrument),
                TrackDeviceRef::Effect(d) => (d, NativeDeviceClass::Effect),
            };
            let kind = device.state().type_id();
            let title = if kind == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
                self.vst3_device_title(device)
            } else {
                let name = self
                    .device_panel
                    .device_catalog(class)
                    .ok()
                    .and_then(|catalog| catalog.iter().find(|entry| entry.type_id == kind))
                    .map(|entry| entry.name.as_str())
                    .unwrap_or_else(|| kind.as_str().unwrap_or("device"));
                theme::text(name)
            };
            let device_id = device.id();
            let text = if device.bypassed() {
                theme::PaletteRole::Muted
            } else {
                theme::PaletteRole::Text
            };
            slots = slots.child(
                div()
                    .id(("console-device-slot", device_id.value()))
                    .debug_selector(move || format!("console-device-slot-{}", device_id.value()))
                    .w_full()
                    .h(px(15.0))
                    .flex_shrink_0()
                    .rounded(px(2.0))
                    .px(px(3.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                    .text_color(rgb(active_theme.color(text)))
                    .text_size(px(9.0))
                    .line_height(px(15.0))
                    .truncate()
                    .child(title.clone())
                    .tooltip(move |_, cx| {
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: title.clone(),
                        })
                        .into()
                    }),
            );
        }
        div()
            .w_full()
            .min_h_0()
            .flex_1()
            .my(px(2.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(slots)
            .on_scroll_wheel(|event, _, cx| {
                let delta = event.delta.pixel_delta(px(15.0));
                if !event.modifiers.shift && delta.y.abs() >= delta.x.abs() {
                    cx.stop_propagation();
                }
            })
    }
}
