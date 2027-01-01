//! Inline value editing for the current Arrangement node selection. A draft
//! belongs to one exact selection and source, never to the next focused lane.
use super::*;
use crate::editor::{EditorMode, browser_input, gain_lane::format_gain_db};
use crate::theme;
use gpui::{AppContext, Div, Entity, Subscription, div, prelude::*, px, rgb};
use hex_project::TrackId;
use hex_widgets::TextInput;

#[derive(Clone, PartialEq)]
enum Nodes {
    Device(Selection),
    Gain(TrackId, Vec<BeatTime>),
}

#[derive(PartialEq)]
struct Readout {
    generation: u64,
    revision: u64,
    nodes: Nodes,
    label: String,
    value: Option<String>,
}

pub(in crate::editor) struct ValueEdit {
    source: Readout,
    input: Entity<TextInput>,
    invalid: bool,
    _blur: Subscription,
}

fn number(text: &str, unit: &str) -> Option<f32> {
    let v = text
        .strip_suffix(unit)
        .unwrap_or(text)
        .trim()
        .parse::<f32>()
        .ok()?;
    v.is_finite().then_some(v)
}

fn amplitude(text: &str) -> Option<f32> {
    if matches!(text, "-inf" | "-inf db" | "-infdb") {
        return Some(0.);
    }
    let gain = 10_f32.powf(number(text, "db")? / 20.);
    (gain.is_finite() && gain > 0.).then_some(gain)
}

impl Entry {
    fn parse_value(&self, text: &str) -> Option<AutomationValue> {
        let on = || match text {
            "on" | "1" => Some(true),
            "off" | "0" => Some(false),
            _ => None,
        };
        let value = match self.metadata {
            EntryMetadata::HostGain => {
                self.normalized(ParameterValue::Float(number(text, "db")?))?
            }
            EntryMetadata::HostBypass => self.normalized(ParameterValue::Bool(!on()?))?,
            EntryMetadata::Offset => number(text, "%")? / 200. + 0.5,
            EntryMetadata::Vst3 { .. } => number(text, "%")? / 100.,
            EntryMetadata::Provider { descriptor, .. } => {
                let value = match descriptor.kind {
                    ParameterKind::Bool => ParameterValue::Bool(on()?),
                    ParameterKind::Choice { labels } => {
                        let index = labels
                            .iter()
                            .position(|label| label.eq_ignore_ascii_case(text))?;
                        ParameterValue::Choice(index.try_into().ok()?)
                    }
                    ParameterKind::Float { min, max, unit } => {
                        let unit = unit.unwrap_or_default().to_ascii_lowercase();
                        let value = if descriptor.presentation
                            == hex_lattice_contract::ParameterPresentation::LinearAmplitudeDecibels
                        {
                            amplitude(text)?
                        } else if unit == "hz" && text.ends_with("khz") {
                            number(text, "khz")? * 1000.
                        } else {
                            number(text, &unit)?
                        };
                        if !(min..=max).contains(&value) {
                            return None;
                        }
                        ParameterValue::Float(value)
                    }
                };
                self.normalized(value)?
            }
        };
        if !(0.0..=1.0).contains(&value) {
            return None;
        }
        AutomationValue::new(self.quantize(value)?).ok()
    }
}

impl EditorView {
    pub(in crate::editor) fn clear_device_node_selection(&mut self) {
        let lanes = &mut self.tracks.automation_view.devices;
        lanes.selected = None;
        lanes.range = None;
        lanes.group.span = None;
    }

    fn node_readout(&self) -> Option<Readout> {
        if self.mode != EditorMode::Arrangement {
            return None;
        }
        let state = self.state.as_ref()?;
        let generation = self.project_generation;
        let revision = state.revision;
        let lanes = &self.tracks.automation_view.devices;
        if self.tracks.automation_view.enabled
            && let Some(selection) = &lanes.selected
        {
            let target = selection.target;
            let entry = lanes.entry(target)?;
            target.current(&state.project, generation)?;
            if target
                .lane(&state.project)
                .is_some_and(|lane| !lane.touch.is_empty())
            {
                return None;
            }
            let points = lanes.points_ref(&state.project, target);
            let mut values = selection.keys.iter().map(|key| {
                let i = points.partition_point(|p| p.beat < key.beat) + usize::from(key.second);
                points
                    .get(i)
                    .filter(|p| p.beat == key.beat)
                    .map(|p| p.value)
            });
            let first = values.next()??;
            let mut same = true;
            for value in values {
                same &= value? == first;
            }
            return Some(Readout {
                generation,
                revision,
                nodes: Nodes::Device(selection.clone()),
                label: entry.label.to_string(),
                value: same.then(|| entry.format(first.get())),
            });
        }
        let (track, beats, value) = self.selected_gain_value()?;
        Some(Readout {
            generation,
            revision,
            nodes: Nodes::Gain(track, beats),
            label: "gain".into(),
            value: value.map(format_gain_db),
        })
    }

    fn set_node_value(&mut self, source: &Readout, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.arrangement_view_change_available(cx)
            || self.node_readout().as_ref() != Some(source)
        {
            return false;
        }
        if source.value.as_deref() == Some(text) {
            return true;
        }
        let text = text.trim().to_ascii_lowercase();
        match &source.nodes {
            Nodes::Device(selection) => {
                let lanes = &self.tracks.automation_view.devices;
                let target = selection.target;
                let Some(state) = &self.state else {
                    return false;
                };
                let Some(value) = lanes
                    .entry(target)
                    .and_then(|entry| entry.parse_value(&text))
                else {
                    return false;
                };
                let original = lanes.points_ref(&state.project, target);
                let mut points = original.to_vec();
                for (i, p) in points.iter_mut().enumerate() {
                    if selection.contains(target, PointKey::at(original, i)) {
                        p.value = value;
                    }
                }
                if points == original {
                    return true;
                }
                self.submit_device_automation(target, points);
                self.tracks.automation_view.devices.pending.is_some()
            }
            Nodes::Gain(track, beats) => amplitude(&text)
                .is_some_and(|gain| self.set_selected_gain_value(*track, beats, gain, cx)),
        }
    }

    fn begin_node_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.arrangement_view_change_available(cx) {
            return;
        }
        let Some(source) = self.node_readout() else {
            return;
        };
        let input = cx.new(|cx| {
            browser_input::automation_value(source.value.as_deref().unwrap_or_default(), cx)
        });
        let focus = input.read(cx).focus_handle().clone();
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            view.tracks.automation_view.value_edit = None;
            cx.notify();
        });
        self.tracks.automation_view.value_edit = Some(ValueEdit {
            source,
            input,
            invalid: false,
            _blur: blur,
        });
        focus.focus(window);
        cx.notify();
    }

    fn finish_node_value(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(mut draft) = self.tracks.automation_view.value_edit.take() else {
            return;
        };
        let text = draft.input.read(cx).text().to_owned();
        if commit && !self.set_node_value(&draft.source, &text, cx) {
            draft.invalid = true;
            draft
                .input
                .update(cx, |field, cx| field.select_all_text(cx));
            self.tracks.automation_view.value_edit = Some(draft);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(in crate::editor) fn automation_value_control(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let current = self.node_readout();
        let slot = &mut self.tracks.automation_view.value_edit;
        if slot
            .as_ref()
            .is_some_and(|draft| Some(&draft.source) != current.as_ref())
        {
            *slot = None;
        }
        let current = current?;
        let count = match &current.nodes {
            Nodes::Device(selection) => selection.keys.len(),
            Nodes::Gain(_, beats) => beats.len(),
        };
        let mut row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(5.))
            .child(div().min_w_0().truncate().child(theme::text(current.label)))
            .child(theme::text("·"));
        if let Some(edit) = slot {
            browser_input::restyle(&edit.input, cx);
            row = row.child(
                div()
                    .w(px(118.))
                    .h(px(19.))
                    .flex_shrink_0()
                    .on_action(cx.listener(
                        |view, _: &crate::editor::CancelDragOrStop, window, cx| {
                            view.finish_node_value(false, window, cx)
                        },
                    ))
                    .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "enter" => view.finish_node_value(true, window, cx),
                            "escape" => view.finish_node_value(false, window, cx),
                            _ => {}
                        }
                    }))
                    .child(edit.input.clone()),
            );
            if edit.invalid {
                row = row.child(
                    div()
                        .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Error)))
                        .child(theme::text("invalid value")),
                );
            }
        } else {
            row = row.child(
                div()
                    .id("automation-status-value")
                    .debug_selector(|| "automation-status-value".into())
                    .cursor_text()
                    .flex_shrink_0()
                    .px_1()
                    .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Primary)))
                    .child(theme::text(current.value.unwrap_or_else(|| "mixed".into())))
                    .on_click(cx.listener(|view, _, window, cx| view.begin_node_value(window, cx))),
            );
        }
        if count > 1 {
            row = row.child(theme::text(format!("· {count} nodes")));
        }
        Some(row)
    }
}
