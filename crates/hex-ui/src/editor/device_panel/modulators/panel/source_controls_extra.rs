//! LFO, follower, macro, composition, and random modulator source controls.
use super::super::*;
use super::source_controls::{InputMappingSpec, PanelRowCtx};

pub(super) fn append_lfo_and_follower_controls(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    let id = ctx.device_id;
    if let SourceKind::Lfo = kind
        && let Ok(settings) = lfo::Settings::decode(&source.state)
    {
        let (rate, units) = match settings.rate {
            lfo::Rate::Hertz(rate) => (rate, "hz"),
            lfo::Rate::BeatsPerCycle(rate) => (rate, "beats"),
        };
        let (shape, next) = match settings.waveform {
            lfo::Waveform::Sine => ("sine", lfo::Waveform::Triangle),
            lfo::Waveform::Triangle => ("triangle", lfo::Waveform::RisingRamp),
            lfo::Waveform::RisingRamp => ("ramp", lfo::Waveform::Square),
            lfo::Waveform::Square => ("square", lfo::Waveform::Sine),
        };
        let destination = lfo_rate_destination(source_id);
        let rate_text = format!("{rate:.2} {units}");
        let rate_control = if let Some(control) = ctx.input_mapping_control(
            view,
            cx,
            InputMappingSpec {
                key: format!("map-lfo-rate-{}-{}", id.value(), source_id.value()),
                label: &rate_text,
                target_id: source_id,
                mapping: MappingTarget::LfoRate(source_id),
                destination,
            },
        ) {
            control.into_any_element()
        } else if ctx.selected.is_some() {
            div()
                .px(px(4.0))
                .h(px(15.0))
                .child(theme::text(rate_text))
                .into_any_element()
        } else {
            ctx.button(
                cx,
                source_key("sync"),
                theme::text(rate_text),
                Edit::Sync(source_id),
            )
            .into_any_element()
        };
        row = row
            .child(ctx.button(
                cx,
                source_key("slower"),
                theme::text("−"),
                Edit::Rate(source_id, 0.5),
            ))
            .child(div().children([rate_control]))
            .child(ctx.button(
                cx,
                source_key("faster"),
                theme::text("+"),
                Edit::Rate(source_id, 2.0),
            ))
            .child(
                ctx.button(
                    cx,
                    source_key("waveform"),
                    theme::text(shape),
                    Edit::LfoShape(source_id, next),
                )
                .w(px(55.0)),
            );
    }
    if let SourceKind::Follower = kind
        && let Ok(settings) = follower::Settings::decode(&source.state)
    {
        for (attack, name, seconds) in [
            (true, "attack", settings.attack_seconds),
            (false, "release", settings.release_seconds),
        ] {
            row = row.child(
                div()
                    .flex()
                    .gap(px(2.0))
                    .items_center()
                    .child(ctx.button(
                        cx,
                        source_key(&format!("{name}-less")),
                        theme::text("−"),
                        Edit::FollowerTime {
                            source: source_id,
                            attack,
                            factor: 0.5,
                        },
                    ))
                    .child(theme::text(format!("{name} {:.1} ms", seconds * 1000.0)))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("{name}-more")),
                        theme::text("+"),
                        Edit::FollowerTime {
                            source: source_id,
                            attack,
                            factor: 2.0,
                        },
                    )),
            );
        }
    }
    row
}

pub(super) fn append_macro_and_composition_controls(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    let id = ctx.device_id;
    let label = kind.label();
    if let SourceKind::Macro = kind
        && let Ok(settings) = manual::Settings::decode(&source.state)
    {
        let value = format!("{:.0}%", settings.value * 100.0);
        if let Some(control) = ctx.input_mapping_control(
            view,
            cx,
            InputMappingSpec {
                key: format!("map-macro-{}-{}", id.value(), source_id.value()),
                label: &value,
                target_id: source_id,
                mapping: MappingTarget::Macro(source_id),
                destination: macro_destination(source_id),
            },
        ) {
            row = row.children([control]);
        } else {
            row = row
                .child(ctx.button(
                    cx,
                    source_key("less"),
                    theme::text("−"),
                    Edit::MacroValue(source_id, -0.05),
                ))
                .child(theme::text(value))
                .child(ctx.button(
                    cx,
                    source_key("more"),
                    theme::text("+"),
                    Edit::MacroValue(source_id, 0.05),
                ));
        }
    }
    if let SourceKind::MacroFour = kind
        && let Ok(settings) = macro_four::Settings::decode(&source.state)
    {
        let mut controls = div().w_full().flex().flex_wrap().gap(px(3.0));
        for (parameter, value) in macro_four::VALUE_PARAMETERS
            .into_iter()
            .zip(settings.values)
        {
            let Some(output) = macro_four::output_for_parameter(parameter) else {
                continue;
            };
            let number = output.value();
            let key = |suffix| source_key(&format!("{number}-{suffix}"));
            let value = format!("{number} · {:.0}%", value * 100.0);
            let destination = macro_four_destination(source_id, parameter);
            let value_control = if let Some(control) = ctx.input_mapping_control(
                view,
                cx,
                InputMappingSpec {
                    key: format!("map-macro-4-{}-{}-{number}", id.value(), source_id.value()),
                    label: &value,
                    target_id: source_id,
                    mapping: MappingTarget::MacroFour(source_id, parameter),
                    destination,
                },
            ) {
                control.into_any_element()
            } else {
                theme::text(value).into_any_element()
            };
            controls = controls.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .children([value_control])
                    .child(ctx.button(
                        cx,
                        key("less"),
                        theme::text("−"),
                        Edit::MacroFourValue(source_id, parameter, -0.05),
                    ))
                    .child(ctx.button(
                        cx,
                        key("more"),
                        theme::text("+"),
                        Edit::MacroFourValue(source_id, parameter, 0.05),
                    ))
                    .children([ctx.map_control(
                        cx,
                        key("map"),
                        MappingOutput {
                            source: source_id,
                            output,
                        },
                    )]),
            );
        }
        row = row.child(controls);
    }
    let composition = if let SourceKind::Math = kind
        && let Ok(settings) = math::Settings::decode(&source.state)
    {
        use math::Operation;
        let (op_label, next) = match settings.operation {
            Operation::Multiply => ("multiply", Operation::Add),
            Operation::Add => ("add", Operation::Subtract),
            Operation::Subtract => ("subtract", Operation::Minimum),
            Operation::Minimum => ("min", Operation::Maximum),
            Operation::Maximum => ("max", Operation::Multiply),
        };
        row = row.child(ctx.button(
            cx,
            source_key("operation"),
            theme::text(op_label),
            Edit::MathOperation(source_id, next),
        ));
        [
            Some((math::INPUT_A, settings.inputs[0])),
            Some((math::INPUT_B, settings.inputs[1])),
            None,
        ]
    } else if let SourceKind::Mix = kind
        && let Ok(settings) = mix::Settings::decode(&source.state)
    {
        [
            Some((mix::INPUT_A, settings.inputs[0])),
            Some((mix::INPUT_B, settings.inputs[1])),
            Some((mix::BLEND, settings.blend)),
        ]
    } else {
        [None; 3]
    };
    let module_type = source.state.type_id();
    for (parameter, value) in composition.into_iter().flatten() {
        let Some(name) = composition_input_name(module_type, parameter) else {
            continue;
        };
        let value = if name == "blend" {
            format!("{name} {:.0}%", value * 100.0)
        } else {
            format!("{name} {:+.0}%", value * 100.0)
        };
        let destination = composition_destination(source_id, module_type, parameter);
        let value_control = if let Some(control) = ctx.input_mapping_control(
            view,
            cx,
            InputMappingSpec {
                key: format!("map-{label}-{name}-{}-{}", id.value(), source_id.value()),
                label: &value,
                target_id: source_id,
                mapping: MappingTarget::CompositionInput(source_id, parameter),
                destination,
            },
        ) {
            control.into_any_element()
        } else {
            theme::text(value).into_any_element()
        };
        row = row.child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .children([value_control])
                .child(ctx.button(
                    cx,
                    source_key(&format!("{name}-less")),
                    theme::text("−"),
                    Edit::CompositionValue(source_id, parameter, -0.05),
                ))
                .child(ctx.button(
                    cx,
                    source_key(&format!("{name}-more")),
                    theme::text("+"),
                    Edit::CompositionValue(source_id, parameter, 0.05),
                )),
        );
    }
    row
}

pub(super) fn append_random_controls(
    ctx: &PanelRowCtx<'_>,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    if let SourceKind::Random = kind
        && let Ok(settings) = random::Settings::decode(&source.state)
    {
        row = row.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(ctx.button(
                    cx,
                    source_key("slower"),
                    theme::text("−"),
                    Edit::RandomRate(source_id, 0.5),
                ))
                .child(theme::text(format!("{:.2} hz", settings.rate_hz)))
                .child(ctx.button(
                    cx,
                    source_key("faster"),
                    theme::text("+"),
                    Edit::RandomRate(source_id, 2.0),
                ))
                .child(ctx.button(
                    cx,
                    source_key("reseed"),
                    theme::text("new seed"),
                    Edit::Reseed(source_id),
                )),
        );
    }
    row
}
