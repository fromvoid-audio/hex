//! LFO, follower, macro, composition, and random modulator source controls.
use super::super::*;
use super::field::Domain;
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
        } else {
            ctx.field(
                cx,
                source_key("rate"),
                Domain::Rate {
                    beats: matches!(settings.rate, lfo::Rate::BeatsPerCycle(_)),
                },
                rate,
                move |v| Edit::Rate(source_id, v),
            )
        };
        row = row
            .child(rate_control)
            .child(ctx.button(
                cx,
                source_key("sync"),
                theme::text(if units == "hz" { "free" } else { "sync" }),
                Edit::Sync(source_id),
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
            row = row.child(theme::text(name)).child(ctx.field(
                cx,
                source_key(name),
                Domain::Milliseconds {
                    min: 0.0,
                    max: 10_000.0,
                },
                seconds * 1000.0,
                move |v| Edit::FollowerTime {
                    source: source_id,
                    attack,
                    seconds: v / 1000.0,
                },
            ));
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
            row = row.child(ctx.field(
                cx,
                source_key("value"),
                Domain::Percent { signed: false },
                f64::from(settings.value) * 100.0,
                move |v| Edit::SetMacroValue(source_id, (v / 100.0) as f32),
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
            let text = format!("{number} · {:.0}%", value * 100.0);
            let destination = macro_four_destination(source_id, parameter);
            let value_control = if let Some(control) = ctx.input_mapping_control(
                view,
                cx,
                InputMappingSpec {
                    key: format!("map-macro-4-{}-{}-{number}", id.value(), source_id.value()),
                    label: &text,
                    target_id: source_id,
                    mapping: MappingTarget::MacroFour(source_id, parameter),
                    destination,
                },
            ) {
                control.into_any_element()
            } else {
                ctx.field(
                    cx,
                    key("value"),
                    Domain::Percent { signed: false },
                    f64::from(value) * 100.0,
                    move |v| Edit::MacroFourValue(source_id, parameter, (v / 100.0) as f32),
                )
            };
            controls = controls.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(number.to_string()))
                    .child(value_control)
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
        let text = if name == "blend" {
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
                label: &text,
                target_id: source_id,
                mapping: MappingTarget::CompositionInput(source_id, parameter),
                destination,
            },
        ) {
            control.into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .child(theme::text(name))
                .child(ctx.field(
                    cx,
                    source_key(name),
                    Domain::Percent {
                        signed: name != "blend",
                    },
                    f64::from(value) * 100.0,
                    move |v| Edit::CompositionValue(source_id, parameter, (v / 100.0) as f32),
                ))
                .into_any_element()
        };
        row = row.child(value_control);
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
        row = row
            .child(ctx.field(
                cx,
                source_key("rate"),
                Domain::Rate { beats: false },
                settings.rate_hz,
                move |v| Edit::RandomRate(source_id, v),
            ))
            .child(ctx.button(
                cx,
                source_key("reseed"),
                theme::text("new seed"),
                Edit::Reseed(source_id),
            ));
    }
    row
}
