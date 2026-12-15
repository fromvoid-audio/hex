//! Host-owned sample slot for installed track instruments. The worker
//! revalidates the package generation, device and state before any import.
use super::super::EditorView;
use crate::{editor::overview_waveform, theme};
use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};
use hex_lattice_contract::DeviceTypeId;
use hex_project::{Device, TrackId};

pub(in crate::editor::device_panel) const SAMPLE_WIDTH: f32 = 184.;

pub(in crate::editor::device_panel) fn accepts_sample(id: DeviceTypeId) -> bool {
    hex_devices::installed_presentation(id).is_some()
        && hex_devices::native_instrument_registry()
            .ok()
            .and_then(|registry| registry.definition(id))
            .is_some_and(|definition| definition.supports_asset_resources())
}

pub(in crate::editor::device_panel) fn with_sample(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    track: TrackId,
    device: &Device,
    body: Stateful<Div>,
) -> Stateful<Div> {
    let id = device.state().type_id();
    if !accepts_sample(id) {
        return body;
    }
    let theme = theme::ActiveTheme::get(cx);
    let device_id = device.id();
    let mut slot =
        hex_widgets::device_display(theme::device_style(theme, theme::DeviceStyleRole::Display))
            .id(("package-sample", device_id.value()))
            .w(px(SAMPLE_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .justify_center()
            .overflow_hidden()
            .p(px(4.))
            .text_size(px(10.))
            .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Muted)));
    let refs = device.state().asset_references();
    if refs.is_empty() || matches!(refs,[reference] if reference.slot.value()==1) {
        slot = slot
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                view.prompt_sampler_file_picker(
                    hex_session::service::SamplerParameterOwner::Track(track),
                    device_id,
                    cx,
                );
            }));
    }
    slot = match refs {
        [] => slot
            .debug_selector(|| "package-sample-empty".into())
            .child(theme::text("drop sample or click to load")),
        [reference] if reference.slot.value() == 1 => {
            let source = view.state.as_ref().and_then(|state| {
                let asset = state.project.device_asset(reference.asset)?;
                Some((state, asset))
            });
            if let Some((state, asset)) = source {
                let name = asset
                    .path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                slot = slot.child(div().w_full().truncate().child(theme::text(name.as_ref())));
                if state.project.asset_offline(asset.id()) {
                    slot.child(theme::text("sample offline"))
                } else if view.sampler_source_overview(asset).is_some() {
                    slot.child(
                        overview_waveform::render(
                            overview_waveform::Source::Sampler {
                                table: state.source_overviews.clone(),
                                asset: asset.id(),
                            },
                            view.timeline_caches.overview_waveform_cache.clone(),
                            None,
                        )
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .debug_selector(|| "package-sample-waveform".into()),
                    )
                } else {
                    slot.child(theme::text("waveform unavailable"))
                }
            } else {
                slot.child(theme::text("sample unavailable"))
            }
        }
        _ => slot.child(theme::text(format!("{} samples", refs.len()))),
    };
    div()
        .id(("sample-instrument", device_id.value()))
        .flex()
        .h_full()
        .child(slot)
        .child(
            div()
                .w(px(super::frame_width(super::installed_schema(id))))
                .h_full()
                .child(body),
        )
}
