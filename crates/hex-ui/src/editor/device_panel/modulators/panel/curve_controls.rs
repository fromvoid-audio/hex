//! Curve timing and output edits share one revision-bound source update
//! with the freehand editor, including presets and the current shape.
use super::super::*;
use super::field::Domain;
use super::source_controls::PanelRowCtx;
use curve::{Trigger, Unit};

fn timebase(
    settings: curve::Settings,
    notes: bool,
    max_hz: f64,
) -> (&'static str, curve::Settings) {
    let mut next = settings;
    let (label, unit) = match settings.options.unit {
        Unit::Beats => ("beats", Unit::Hertz),
        Unit::Hertz => ("hz", Unit::Kilohertz),
        Unit::Kilohertz => ("khz", if notes { Unit::Pitch } else { Unit::Hold }),
        Unit::Pitch => ("pitch", Unit::Hold),
        Unit::Hold => ("hold", Unit::Beats),
    };
    next.options.unit = unit;
    next.options.swing_percent = 0;
    match unit {
        Unit::Beats => next.options.trigger = Trigger::Song,
        Unit::Kilohertz => next.options.rate_milli = next.options.rate_milli.min(max_hz as u32),
        Unit::Pitch if next.options.trigger == Trigger::Song => {
            next.options.trigger = Trigger::Note
        }
        Unit::Hold => next.options.trigger = Trigger::Free,
        _ => {}
    }
    (label, next)
}

pub(super) fn controls(
    ctx: &PanelRowCtx<'_>,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    id: ModulationSourceId,
    settings: curve::Settings,
    key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let notes = ctx.has_notes && !has_external_route(ctx.bank, id);
    let options = settings.options;
    let edit = move |options| {
        let mut next = settings;
        next.options = options;
        Edit::Curve(id, next)
    };
    let (label, next) = timebase(settings, notes, ctx.maximum_hz);
    row = row.child(ctx.button(cx, key("unit"), theme::text(label), Edit::Curve(id, next)));
    if options.unit != Unit::Hold {
        let (unit, max) = match options.unit {
            Unit::Hertz => ("hz", 50.),
            Unit::Kilohertz => ("khz", (ctx.maximum_hz / 1000.).min(50.)),
            _ => ("×", 50.),
        };
        row = row.child(ctx.field(
            cx,
            key("rate"),
            Domain::CurveRate { unit, max },
            f64::from(options.rate_milli) / 1000.,
            move |v| {
                edit(curve::Options {
                    rate_milli: (v * 1000.).round() as u32,
                    ..options
                })
            },
        ));
        if options.unit == Unit::Beats {
            let length = settings.sixteenths;
            let next_length = if length == 64 { 1 } else { length * 2 };
            row = row.child(ctx.button(
                cx,
                key("length"),
                theme::text(curve_editor::length_label(length)),
                Edit::Curve(
                    id,
                    curve::Settings {
                        sixteenths: next_length,
                        ..settings
                    },
                ),
            ));
        }
        let (label, trigger) = match options.trigger {
            Trigger::Free => (
                "free",
                if options.unit == Unit::Pitch {
                    Trigger::Note
                } else {
                    Trigger::Song
                },
            ),
            Trigger::Song => ("song", if notes { Trigger::Note } else { Trigger::Free }),
            Trigger::Note => ("note", Trigger::RandomNote),
            Trigger::RandomNote => ("note random", Trigger::Free),
        };
        row = row.child(ctx.button(
            cx,
            key("trigger"),
            theme::text(label),
            edit(curve::Options {
                trigger,
                swing_percent: 0,
                ..options
            }),
        ));
        if options.unit == Unit::Beats && options.trigger == Trigger::Song {
            row = row.child(theme::text("swing")).child(ctx.field(
                cx,
                key("swing"),
                Domain::Percent { signed: false },
                f64::from(options.swing_percent),
                move |v| {
                    edit(curve::Options {
                        swing_percent: v.round() as u8,
                        ..options
                    })
                },
            ));
        }
    }
    row.child(theme::text("phase"))
        .child(ctx.field(
            cx,
            key("phase"),
            Domain::Phase,
            f64::from(options.phase_tenths) / 10.,
            move |v| {
                edit(curve::Options {
                    phase_tenths: (v * 10.).round() as u16 % 3600,
                    ..options
                })
            },
        ))
        .child(ctx.button(
            cx,
            key("polarity"),
            theme::text(if options.positive {
                "+ positive"
            } else {
                "± bipolar"
            }),
            edit(curve::Options {
                positive: !options.positive,
                ..options
            }),
        ))
        .child(ctx.button(
            cx,
            key("smooth"),
            theme::text(if options.smoothing_micros == 0 {
                "smooth off"
            } else {
                "smooth"
            }),
            edit(curve::Options {
                smoothing_micros: if options.smoothing_micros == 0 {
                    20_000
                } else {
                    0
                },
                ..options
            }),
        ))
        .child(ctx.field(
            cx,
            key("slew"),
            Domain::Milliseconds {
                min: 0.,
                max: 10000.,
            },
            f64::from(options.smoothing_micros) / 1000.,
            move |v| {
                edit(curve::Options {
                    smoothing_micros: (v * 1000.).round() as u32,
                    ..options
                })
            },
        ))
}
