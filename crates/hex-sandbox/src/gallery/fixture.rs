//! Retained view-local controls and graph fixtures for each gallery entry.
use super::registry::{CompositionKind, EQ_KEY, GalleryEntry};
use super::{Gallery, eq};
use gpui::{Context, Div, Entity, div, prelude::*, px};
use hex_ui_kit::theme;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlPresentation, NumericScale, NumericSpec,
    ResponseGraph, ResponseGraphModel, Selector, SelectorAppearance, SelectorConfig, Toggle,
    ToggleAppearance, ToggleConfig,
};

pub(in crate::gallery) struct Number {
    pub(in crate::gallery) entity: Entity<NumericControl>,
    pub(in crate::gallery) role: theme::DeviceStyleRole,
    pub(in crate::gallery) width: f32,
    pub(in crate::gallery) height: f32,
}

pub(in crate::gallery) struct Fixture {
    pub(in crate::gallery) key: String,
    pub(in crate::gallery) _subscriptions: Vec<gpui::Subscription>,
    pub(in crate::gallery) numbers: Vec<Number>,
    pub(in crate::gallery) toggles: Vec<Entity<Toggle>>,
    pub(in crate::gallery) selectors: Vec<Entity<Selector>>,
    pub(in crate::gallery) graph: Entity<ResponseGraph>,
    pub(in crate::gallery) eq_local: Option<eq::Local>,
    pub(in crate::gallery) discrete_height: f32,
}

impl Fixture {
    pub(in crate::gallery) fn new(
        entry: &GalleryEntry,
        cx: &mut Context<Gallery>,
    ) -> Result<Self, String> {
        if entry.composition == CompositionKind::Eq {
            return eq::fixture(cx);
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let (numbers, toggles, selectors) = entry.counts();
        let generic = entry.composition == CompositionKind::GenericWrapped;
        let mut numeric = Vec::new();
        for index in 0..numbers {
            let oscillator_level =
                entry.composition == CompositionKind::Vector && index < 12 && index % 3 == 2;
            let (appearance, width, height) = match entry.composition {
                CompositionKind::Vector if index < 12 => {
                    (NumericControlPresentation::FilledSlider, 60.0, 18.0)
                }
                CompositionKind::Vector if index >= 24 => {
                    (NumericControlPresentation::InlineValue, 46.0, 14.0)
                }
                CompositionKind::Vector => (
                    NumericControlPresentation::MicroDial,
                    hex_widgets::MICRO_DIAL_WIDTH,
                    hex_widgets::MICRO_DIAL_HEIGHT,
                ),
                CompositionKind::Compressor if index >= 3 => {
                    (NumericControlPresentation::InlineValue, 46.0, 14.0)
                }
                CompositionKind::Utility if index == 3 => {
                    (NumericControlPresentation::InlineValue, 46.0, 14.0)
                }
                CompositionKind::Utility => (NumericControlPresentation::GroupedDial, 44.0, 87.0),
                CompositionKind::GenericWrapped => {
                    (NumericControlPresentation::HorizontalSlider, 136.0, 26.0)
                }
                _ => (NumericControlPresentation::CompactDial, 64.0, 52.0),
            };
            let role = if appearance == NumericControlPresentation::InlineValue {
                theme::DeviceStyleRole::Readout
            } else {
                theme::DeviceStyleRole::Control
            };
            let (spec, value) = if oscillator_level {
                (
                    NumericSpec::new(
                        0.0,
                        1.0,
                        0.5,
                        NumericScale::LinearAmplitudeDecibels,
                        1,
                        None::<&str>,
                    ),
                    0.5,
                )
            } else if entry.composition == CompositionKind::Vector && index < 12 {
                if index % 3 == 0 {
                    (
                        NumericSpec::new(
                            1.0 / 128.0,
                            128.0,
                            1.0,
                            NumericScale::Logarithmic,
                            2,
                            None::<&str>,
                        ),
                        [1.0, 2.0, 8.0, 10.0][index / 3],
                    )
                } else {
                    (
                        NumericSpec::new(-1000.0, 1000.0, 0.0, NumericScale::Linear, 2, Some("hz")),
                        if index == 4 { 0.75 } else { 0.0 },
                    )
                }
            } else {
                (
                    NumericSpec::new(0.0, 100.0, 50.0, NumericScale::Linear, 2, Some("%")),
                    50.0,
                )
            };
            let spec = spec.map_err(|error| error.to_string())?;
            let label = if entry.composition == CompositionKind::Utility {
                ["width", "balance", "gain", "cutoff"][index]
            } else if entry.composition == CompositionKind::Rattle {
                "drive"
            } else {
                ["amount", "fine", "level"][index % 3]
            };
            let config = NumericControlConfig::new(
                format!("fixture-{}-numeric-{index}", entry.key),
                theme::text(label),
                appearance,
                spec,
                value,
                theme::device_style(active_theme, role),
            )
            .map_err(|error| error.to_string())?;
            let config = if entry.composition == CompositionKind::Utility {
                config.with_dial_layout(match index {
                    0 => hex_widgets::DialLayout::StereoWidth,
                    1 => hex_widgets::DialLayout::Pan,
                    _ => hex_widgets::DialLayout::BottomGap,
                })
            } else {
                config
            };
            let entity = cx.new(|cx| {
                let mut control = NumericControl::from_config(cx, config);
                control.set_tab_navigation(true, cx);
                control
            });
            numeric.push(Number {
                entity,
                role,
                width,
                height,
            });
        }
        let mut switches = Vec::new();
        for index in 0..toggles {
            let config = ToggleConfig::new(
                format!("fixture-{}-toggle-{index}", entry.key),
                theme::text("on"),
                true,
                theme::device_style(active_theme, theme::DeviceStyleRole::Control),
            )
            .map_err(str::to_owned)?
            .with_appearance(if generic {
                ToggleAppearance::Standard
            } else {
                ToggleAppearance::CompactButton
            });
            switches.push(cx.new(|cx| {
                let mut control = Toggle::from_config(cx, config);
                control.set_tab_navigation(true, cx);
                control
            }));
        }
        let mut choices = Vec::new();
        for index in 0..selectors {
            // Exercise a compact menu beyond the taller clipped Saturator card.
            let extra_choices = if entry.key == "saturator" { 20 } else { 8 };
            let config = SelectorConfig::new(
                format!("fixture-{}-selector-{index}", entry.key),
                ["sine", "saw", "square", "triangle", "long fixture option"]
                    .map(theme::text)
                    .into_iter()
                    .chain(
                        (0..extra_choices)
                            .map(|index| theme::text(format!("extra choice {index}"))),
                    ),
                0,
                theme::device_style(active_theme, theme::DeviceStyleRole::Control),
            )
            .map_err(str::to_owned)?
            .with_appearance(if generic {
                SelectorAppearance::Standard
            } else {
                SelectorAppearance::CompactSelector
            });
            choices.push(cx.new(|cx| {
                let mut control = Selector::from_config(cx, config);
                control.set_tab_navigation(true, cx);
                control
            }));
        }
        let graph = cx.new(|cx| {
            ResponseGraph::new(
                cx,
                format!("fixture-{}-graph", entry.key),
                theme::device_style(active_theme, theme::DeviceStyleRole::Display),
            )
        });
        Ok(Self {
            key: entry.key.clone(),
            _subscriptions: Vec::new(),
            numbers: numeric,
            toggles: switches,
            selectors: choices,
            graph,
            eq_local: None,
            discrete_height: if generic { 22.0 } else { 14.0 },
        })
    }

    pub(in crate::gallery) fn sync(&self, disabled: bool, cx: &mut Context<Gallery>) {
        let active_theme = theme::ActiveTheme::get(cx);
        let is_eq = self.key == EQ_KEY;
        let has_node = !is_eq || eq::has_selected(self);
        for (index, number) in self.numbers.iter().enumerate() {
            number.entity.update(cx, |control, cx| {
                let _ =
                    control.set_external_style(theme::device_style(active_theme, number.role), cx);
                control.set_enabled(!disabled && (has_node || index == 0), cx);
            });
        }
        for (index, entity) in self.toggles.iter().enumerate() {
            entity.update(cx, |control, cx| {
                let _ = control.set_external_style(
                    theme::device_style(active_theme, theme::DeviceStyleRole::Control),
                    cx,
                );
                control.set_enabled(
                    !disabled
                        && (has_node || index != 0)
                        && (!is_eq || index != eq::AUDITION_TOGGLE),
                    cx,
                );
            });
        }
        for (index, entity) in self.selectors.iter().enumerate() {
            entity.update(cx, |control, cx| {
                let _ = control.set_external_style(
                    theme::device_style(active_theme, theme::DeviceStyleRole::Control),
                    cx,
                );
                control.set_enabled(!disabled && (has_node || index == 0), cx);
            });
        }
        if is_eq {
            eq::sync(self, disabled, cx);
            return;
        }
        self.graph.update(cx, |graph, cx| {
            let _ = graph.set_model(
                ResponseGraphModel {
                    primary: vec![
                        [0.0, 0.1],
                        [0.25, 0.4],
                        [0.5, 0.75],
                        [0.75, 0.9],
                        [1.0, 0.95],
                    ],
                    secondary: vec![
                        [0.0, 0.0],
                        [0.25, 0.25],
                        [0.5, 0.5],
                        [0.75, 0.75],
                        [1.0, 1.0],
                    ],
                    analyzer: None,
                    input_analyzer: None,
                    analyzer_peak: None,
                    nodes: Vec::new(),
                },
                theme::device_style(active_theme, theme::DeviceStyleRole::Display),
                cx,
            );
        });
    }

    pub(in crate::gallery) fn number(&self, index: usize) -> Div {
        self.numbers.get(index).map_or_else(div, |number| {
            div()
                .w(px(number.width))
                .h(px(number.height))
                .flex_shrink_0()
                .child(number.entity.clone())
        })
    }

    pub(in crate::gallery) fn toggle(&self, index: usize, width: f32) -> Div {
        div()
            .w(px(width))
            .h(px(self.discrete_height))
            .flex_shrink_0()
            .children(self.toggles.get(index).cloned())
    }

    pub(in crate::gallery) fn selector(&self, index: usize, width: f32) -> Div {
        div()
            .w(px(width))
            .h(px(self.discrete_height))
            .flex_shrink_0()
            .children(self.selectors.get(index).cloned())
    }
}
