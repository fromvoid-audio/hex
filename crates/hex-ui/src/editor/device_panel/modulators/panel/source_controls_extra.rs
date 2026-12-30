//! LFO, follower, macro, composition, and random modulator source controls.
use super::super::*;
use super::field::Domain;
use super::source_controls::PanelRowCtx;

pub(super) fn append_lfo_and_follower_controls(
    ctx: &PanelRowCtx<'_>,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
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
        let note_trigger = ctx.has_notes && !has_external_route(ctx.bank, source_id);
        let (mode, next_mode) = match settings.trigger {
            lfo::Trigger::Free => ("free", lfo::Trigger::Song),
            lfo::Trigger::Song => (
                "song",
                if note_trigger {
                    lfo::Trigger::Note
                } else {
                    lfo::Trigger::Free
                },
            ),
            lfo::Trigger::Note => ("note", lfo::Trigger::RandomNote),
            lfo::Trigger::RandomNote => (
                "random note",
                if settings.per_voice {
                    lfo::Trigger::Note
                } else {
                    lfo::Trigger::Free
                },
            ),
        };
        let rate_control = ctx.field(
            cx,
            source_key("rate"),
            Domain::Rate {
                beats: matches!(settings.rate, lfo::Rate::BeatsPerCycle(_)),
            },
            rate,
            move |v| Edit::Rate(source_id, v),
        );
        row = row
            .child(rate_control)
            .child(ctx.button(
                cx,
                source_key("sync"),
                theme::text(units),
                Edit::Sync(source_id),
            ))
            .child(ctx.button(
                cx,
                source_key("trigger"),
                theme::text(mode),
                Edit::LfoSettings(
                    source_id,
                    lfo::Settings {
                        trigger: next_mode,
                        ..settings
                    },
                ),
            ))
            .child(
                ctx.button(
                    cx,
                    source_key("waveform"),
                    theme::text(shape),
                    Edit::LfoShape(source_id, next),
                )
                .w(px(55.0)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .child(theme::text("phase"))
                    .child(ctx.field(
                        cx,
                        source_key("phase"),
                        Domain::Phase,
                        settings.phase * 360.,
                        move |degrees| Edit::LfoPhase(source_id, degrees),
                    )),
            )
            .child(ctx.button(
                cx,
                source_key("polarity"),
                theme::text(if settings.bipolar {
                    "± bipolar"
                } else {
                    "+ positive"
                }),
                Edit::LfoSettings(
                    source_id,
                    lfo::Settings {
                        bipolar: !settings.bipolar,
                        ..settings
                    },
                ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(theme::text("skew"))
                    .child(ctx.field(
                        cx,
                        source_key("skew"),
                        Domain::Percent { signed: true },
                        f64::from(settings.skew) * 100.,
                        move |percent| {
                            Edit::LfoSettings(
                                source_id,
                                lfo::Settings {
                                    skew: (percent / 100.) as f32,
                                    ..settings
                                },
                            )
                        },
                    )),
            )
            .child(ctx.envelope_time(
                cx,
                source_key,
                "fade",
                settings.fade_micros,
                0,
                move |fade_micros| {
                    Edit::LfoSettings(
                        source_id,
                        lfo::Settings {
                            fade_micros,
                            ..settings
                        },
                    )
                },
            ));
    }
    let gain = Domain::Excursion {
        span: f64::from(audio_rate::MAX_GAIN_MILLIDB) / 1000.,
        unit: "dB",
    };
    if let SourceKind::AudioRate = kind
        && let Ok(settings) = audio_rate::Settings::decode(&source.state)
    {
        row = row.child(theme::text("gain")).child(ctx.field(
            cx,
            source_key("gain"),
            gain,
            f64::from(settings.gain_millidb) / 1000.,
            move |db| {
                Edit::AudioInput(
                    source_id,
                    audio_rate::Settings {
                        gain_millidb: (db * 1000.).round() as i32,
                        ..settings
                    },
                )
            },
        ));
        row = row.child(ctx.button(
            cx,
            source_key("low-pass"),
            theme::text(if settings.low_pass {
                "low-pass on"
            } else {
                "low-pass off"
            }),
            Edit::AudioInput(
                source_id,
                audio_rate::Settings {
                    low_pass: !settings.low_pass,
                    ..settings
                },
            ),
        ));
        if settings.low_pass {
            row = row.child(ctx.field(
                cx,
                source_key("cutoff"),
                Domain::Cutoff,
                f64::from(settings.cutoff_hz),
                move |hz| {
                    Edit::AudioInput(
                        source_id,
                        audio_rate::Settings {
                            cutoff_hz: hz.round() as u16,
                            ..settings
                        },
                    )
                },
            ));
        }
        row = row.child(ctx.button(
            cx,
            source_key("rectify"),
            theme::text(if settings.rectify {
                "rectify on"
            } else {
                "rectify off"
            }),
            Edit::AudioInput(
                source_id,
                audio_rate::Settings {
                    rectify: !settings.rectify,
                    ..settings
                },
            ),
        ));
    } else if let SourceKind::Follower = kind
        && let Ok(settings) = follower::Settings::decode(&source.state)
    {
        use follower::Averaging::{Mean, Peak, Rms};
        row = row.child(theme::text("gain")).child(ctx.field(
            cx,
            source_key("gain"),
            gain,
            f64::from(settings.gain_millidb) / 1000.,
            move |db| {
                Edit::FollowerInput(
                    source_id,
                    follower::Settings {
                        gain_millidb: (db * 1000.).round() as i32,
                        ..settings
                    },
                )
            },
        ));
        let (current, next) = match settings.averaging {
            Peak => ("peak", Mean),
            Mean => ("mean", Rms),
            Rms => ("rms", Peak),
        };
        row = row.child(ctx.button(
            cx,
            source_key("averaging"),
            theme::text(current),
            Edit::FollowerInput(
                source_id,
                follower::Settings {
                    averaging: next,
                    ..settings
                },
            ),
        ));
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
                move |v| {
                    let mut next = settings;
                    if attack {
                        next.attack_seconds = v / 1000.0;
                    } else {
                        next.release_seconds = v / 1000.0;
                    }
                    Edit::FollowerInput(source_id, next)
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
    if let SourceKind::Macro = kind
        && let Ok(settings) = manual::Settings::decode(&source.state)
    {
        row = row.child(ctx.field(
            cx,
            source_key("value"),
            Domain::Percent { signed: false },
            f64::from(settings.value) * 100.0,
            move |v| Edit::SetMacroValue(source_id, (v / 100.0) as f32),
        ));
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
            let value_control = ctx.field(
                cx,
                key("value"),
                Domain::Percent { signed: false },
                f64::from(value) * 100.0,
                move |v| Edit::MacroFourValue(source_id, parameter, (v / 100.0) as f32),
            );
            controls = controls.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(number.to_string()))
                    .child(value_control)
                    .children([ctx.map_control(
                        view,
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
        let value_control = div()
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
            ));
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
        let note_trigger = ctx.has_notes && !has_external_route(ctx.bank, source_id);
        let (mode, next) = match settings.trigger {
            random::Trigger::Free => ("free", random::Trigger::Song),
            random::Trigger::Song => (
                "song",
                if note_trigger {
                    random::Trigger::Note
                } else {
                    random::Trigger::Free
                },
            ),
            random::Trigger::Note => ("note", random::Trigger::Free),
        };
        let (value, units) = match settings.rate {
            random::Rate::Hertz(hz) => (hz, "hz"),
            random::Rate::BeatsPerCycle(beats) => (beats, "beats"),
        };
        row = row
            .child(ctx.field(
                cx,
                source_key("rate"),
                Domain::Rate {
                    beats: matches!(settings.rate, random::Rate::BeatsPerCycle(_)),
                },
                value,
                move |v| Edit::Rate(source_id, v),
            ))
            .child(ctx.button(
                cx,
                source_key("sync"),
                theme::text(units),
                Edit::Sync(source_id),
            ))
            .when(!settings.per_voice, |row| {
                row.child(ctx.button(
                    cx,
                    source_key("trigger"),
                    theme::text(mode),
                    Edit::RandomSettings(
                        source_id,
                        random::Settings {
                            trigger: next,
                            ..settings
                        },
                    ),
                ))
            })
            .child(ctx.button(
                cx,
                source_key("polarity"),
                theme::text(if settings.bipolar {
                    "± bipolar"
                } else {
                    "+ positive"
                }),
                Edit::RandomSettings(
                    source_id,
                    random::Settings {
                        bipolar: !settings.bipolar,
                        ..settings
                    },
                ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(theme::text("slew"))
                    .child(ctx.field(
                        cx,
                        source_key("slew"),
                        Domain::Percent { signed: false },
                        f64::from(settings.slew) * 100.,
                        move |percent| {
                            Edit::RandomSettings(
                                source_id,
                                random::Settings {
                                    slew: (percent / 100.) as f32,
                                    ..settings
                                },
                            )
                        },
                    )),
            )
            .child(ctx.button(
                cx,
                source_key("reseed"),
                theme::text("new seed"),
                Edit::Reseed(source_id),
            ));
    }
    row
}
