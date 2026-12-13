//! Sampler controls use original-file frames and the same value laws as a track sampler.
//! A pad edit replaces its enclosing rack, never the track instrument.
use super::*;
use crate::editor::sampler_parameter::{SAMPLER_INLINE_VALUE_WIDTH, sampler_config};
use hex_devices::sampler::state::{AuthoredMode, SamplerState};
use hex_engine::SamplerParameter::{self, *};
use std::collections::BTreeMap;

pub(in crate::editor::device_panel) struct Controls {
    pub(super) target: Target,
    pub(super) voice: std::rc::Rc<rack::PadEditor>,
    fields: BTreeMap<SamplerParameter, (Entity<NumericControl>, Subscription)>,
}

impl Controls {
    fn field(
        &mut self,
        cx: &mut Context<EditorView>,
        preview: Option<(SamplerParameter, f64)>,
        p: SamplerParameter,
        frames: u64,
        busy: bool,
    ) -> gpui::AnyElement {
        let target = self.target;
        let child = &self.voice.child;
        let Ok(value) = hex_engine::sampler_parameter_value_on_control(p, child) else {
            return div().child(theme::text("unavailable")).into_any_element();
        };
        let value = preview
            .filter(|(parameter, _)| *parameter == p)
            .map_or(value, |(_, v)| v);
        let active = hex_engine::sampler_parameter_active_on_control(p, child).unwrap_or(false);
        let id = format!(
            "drum-sampler-{}-{}-{}",
            target.device.value(),
            target.pad,
            p.key()
        );
        let rotary = matches!(p, Gain | Transpose);
        let mut cell = div()
            .flex()
            .flex_col()
            .items_center()
            .w(px(SAMPLER_INLINE_VALUE_WIDTH))
            .flex_shrink_0()
            .debug_selector(move || id.clone());
        if !rotary {
            cell = cell.child(div().text_size(px(10.)).child(theme::text(p.label())));
        }
        let (min, mut max) = p.bounds();
        if p.is_source_frame() {
            max = match p {
                StartFrame | LoopStartFrame => frames.saturating_sub(1),
                _ => frames,
            } as f64;
            if max <= min {
                return cell
                    .child(theme::text(format!("{value:.0}")))
                    .into_any_element();
            }
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = self.fields.entry(p) {
            let key = format!("pad-{}-{}-{}", target.device.value(), target.pad, p.key());
            let Ok(config) = sampler_config(p, min, max, value, key, theme::control_style(&*cx))
            else {
                return cell.child(theme::text("unavailable")).into_any_element();
            };
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let subscription =
                cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                    if matches!(event.phase, NumericEventPhase::Commit) {
                        target.submit(view, p, event.value, cx);
                    }
                });
            entry.insert((entity, subscription));
        }
        if let Some((entity, _)) = self.fields.get(&p) {
            entity.update(cx, |widget, cx| {
                let _ = widget.set_external_value(value, cx);
                let _ = widget.set_inline_value_width(SAMPLER_INLINE_VALUE_WIDTH, cx);
                widget
                    .set_availability(hex_widgets::ControlAvailability::for_edit(active, busy), cx);
            });
            cell = cell.child(entity.clone());
        }
        cell.into_any_element()
    }
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    voice: &std::rc::Rc<rack::PadEditor>,
) -> Div {
    let child = &voice.child;
    let active = theme::ActiveTheme::get(cx);
    let body = crate::device_composition::body(active);
    if hex_engine::is_empty_sampler_state_on_control(child) {
        return body.child(chain_render::sampler::compose(
            chain_render::sampler::controls(chain_render::sampler::empty_field, true, None),
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(active.color(Role::WaveBackground))),
            String::new(),
            "",
        ));
    }
    let Ok(authored) = SamplerState::from_native(child) else {
        return body.child(theme::text("sampler state unavailable"));
    };
    let Some(state) = view.state.as_ref() else {
        return body;
    };
    let Some(asset) = child.asset_references().first().and_then(|r| {
        state
            .project
            .assets()
            .find(|a| a.id().value() == r.asset.value())
    }) else {
        return body.child(theme::text("sample unavailable"));
    };
    let frames = asset.source_frames();
    let name = asset
        .path()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let classic = matches!(authored.mode, AuthoredMode::Classic { .. });
    let mode = match authored.mode {
        AuthoredMode::Classic { .. } => "classic",
        AuthoredMode::OneShot { .. } => "one-shot",
        AuthoredMode::Slice { .. } => "slice",
    };
    let busy = view.edit_pending();
    let overview = sampler_overview::render_pad(view, target, child, &name, authored.reverse, cx);
    let preview = sampler_overview::pad_preview(view, target);
    let controls = view
        .device_panel
        .drum_sample
        .get_or_insert_with(|| Controls {
            target,
            voice: std::rc::Rc::clone(voice),
            fields: BTreeMap::new(),
        });
    if controls.target != target {
        controls.target = target;
        controls.voice = std::rc::Rc::clone(voice);
        controls.fields.clear();
    }
    let fields = chain_render::sampler::controls(
        |p| controls.field(cx, preview, p, frames, busy),
        classic,
        None,
    );
    body.child(chain_render::sampler::compose(fields, overview, name, mode))
}
