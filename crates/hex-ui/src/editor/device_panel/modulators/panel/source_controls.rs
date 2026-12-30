//! Per-source modulator row controls and shared button/mapping helpers.
use super::super::*;
use super::field::Domain;

use super::source_controls_extra::{
    append_lfo_and_follower_controls, append_macro_and_composition_controls, append_random_controls,
};
#[derive(Clone, Copy)]
pub(super) struct MultipleSourceFlags {
    pub(super) macros: bool,
    pub(super) lfos: bool,
    pub(super) math: bool,
    pub(super) mix: bool,
}

impl MultipleSourceFlags {
    pub(super) fn from_bank(bank: &DeviceModulation) -> Self {
        let has_multiple = |type_id| {
            bank.sources()
                .iter()
                .filter(|source| source.state.type_id() == type_id)
                .take(2)
                .count()
                > 1
        };
        Self {
            macros: has_multiple(manual::TYPE_ID),
            lfos: has_multiple(lfo::TYPE_ID),
            math: has_multiple(math::TYPE_ID),
            mix: has_multiple(mix::TYPE_ID),
        }
    }
}

pub(super) struct PanelRowCtx<'a> {
    pub(super) device_id: DeviceId,
    pub(super) maximum_hz: f64,
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) bank: &'a DeviceModulation,
    pub(super) has_notes: bool,
    pub(super) multiple: MultipleSourceFlags,
}

impl PanelRowCtx<'_> {
    pub(super) fn button(
        &self,
        cx: &mut Context<EditorView>,
        key: String,
        label: SharedString,
        edit: Edit,
    ) -> gpui::Stateful<gpui::Div> {
        let generation = self.generation;
        let revision = self.revision;
        let id = self.device_id;
        action(&*cx, key, label).on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            // Return shortcuts such as Escape to the editor after a numeric edit.
            view.focus.focus(window);
            submit(view, generation, revision, id, edit);
            cx.notify();
        }))
    }

    pub(super) fn map_control(
        &self,
        view: &EditorView,
        cx: &mut Context<EditorView>,
        key: String,
        source: MappingOutput,
    ) -> super::map_button::MapButton {
        let color = source_accent_color(&*cx, self.bank, source.source);
        super::map_button::MapButton::new(view, cx, self.device_id, source, key, color)
    }

    pub(super) fn envelope_time(
        &self,
        cx: &mut Context<EditorView>,
        source_key: &impl Fn(&str) -> String,
        name: &str,
        micros: u32,
        min_micros: u32,
        edit: impl Fn(u32) -> Edit + 'static,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(theme::text(name))
            .child(self.field(
                cx,
                source_key(name),
                Domain::Milliseconds {
                    min: f64::from(min_micros) / 1000.0,
                    max: f64::from(ramp::MAX_MICROS) / 1000.0,
                },
                f64::from(micros) / 1000.0,
                move |ms| {
                    let micros = (ms * 1000.0).round() as u32;
                    edit(if micros == 0 {
                        0
                    } else {
                        micros.max(ramp::MIN_MICROS)
                    })
                },
            ))
    }
}

/// A per-note clock must start on a note. Keep the chosen note trigger
/// when returning to shared playback.
fn voice_switch(source: &Modulator) -> Option<(bool, Edit)> {
    match source.state.type_id() {
        lfo::TYPE_ID => {
            let mut settings = lfo::Settings::decode(&source.state).ok()?;
            let active = settings.per_voice;
            settings.per_voice = !active;
            if settings.per_voice && !settings.trigger.needs_notes() {
                settings.trigger = lfo::Trigger::Note;
            }
            Some((active, Edit::LfoSettings(source.id, settings)))
        }
        random::TYPE_ID => {
            let mut settings = random::Settings::decode(&source.state).ok()?;
            let active = settings.per_voice;
            settings.per_voice = !active;
            if settings.per_voice {
                settings.trigger = random::Trigger::Note;
            }
            Some((active, Edit::RandomSettings(source.id, settings)))
        }
        _ => None,
    }
}

pub(super) fn source_row(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    slot: usize,
    source: &hex_project::Modulator,
    kind: SourceKind,
    mapping: bool,
) -> gpui::Div {
    let source_id = source.id;
    let label = kind.label();
    let title = if (ctx.multiple.macros && matches!(kind, SourceKind::Macro))
        || (ctx.multiple.lfos && matches!(kind, SourceKind::Lfo))
        || (ctx.multiple.math && matches!(kind, SourceKind::Math))
        || (ctx.multiple.mix && matches!(kind, SourceKind::Mix))
    {
        format!("{label} {}", slot + 1)
    } else {
        label.to_owned()
    };
    let source_key = |suffix: &str| format!("{label}-{}-{suffix}", source_id.value());
    let color = source_accent_color(&*cx, ctx.bank, source_id);
    let style = control_style(&*cx);
    let name = div()
        .flex()
        .flex_wrap()
        .justify_between()
        .items_center()
        .w_full()
        .text_color(rgb(if source.enabled { color } else { style.muted }))
        .child(theme::text(title))
        .children(
            (!matches!(
                kind,
                SourceKind::MacroFour | SourceKind::Buttons | SourceKind::NoteSnapshots
            ))
            .then(|| ctx.map_control(view, cx, source_key("map"), MappingOutput::main(source_id))),
        );
    let actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(3.))
        .child(ctx.button(
            cx,
            source_key("power"),
            theme::text(if source.enabled { "on" } else { "off" }),
            Edit::ToggleSource(source_id),
        ))
        .children(
            (ctx.bank.sources().len() < hex_project::MAX_MODULATORS_PER_DEVICE).then(|| {
                ctx.button(
                    cx,
                    source_key("duplicate"),
                    theme::text("duplicate"),
                    Edit::DuplicateSource(source_id),
                )
            }),
        )
        .child(ctx.button(
            cx,
            source_key("remove"),
            theme::text("×"),
            Edit::RemoveSource(source_id),
        ));
    let strength = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .child(theme::text("scale"))
        .child(ctx.field(
            cx,
            source_key("scale"),
            Domain::Scale,
            f64::from(source.scale.get()),
            move |v| Edit::Scale(source_id, v as f32),
        ));
    let chart = div()
        .debug_selector(|| "modulation-source-detail".into())
        .w(px(if mapping { 104. } else { 126. }))
        .h(px(if mapping { 50. } else { 68. }))
        .flex_shrink_0()
        .p(px(6.))
        .rounded(px(3.))
        .bg(rgb(style.background))
        .children(live::graphic(
            view,
            cx,
            ctx.device_id,
            source,
            kind,
            color,
            live::ViewSize::Detail,
        ));
    let common = div()
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(3.))
        .when(mapping, |e| e.w_full())
        .when(!mapping, |e| e.h(px(66.)).flex_1())
        .child(name)
        .child(actions)
        .child(strength);
    let header = div()
        .flex()
        .w_full()
        .flex_shrink_0()
        .items_center()
        .when(mapping, |e| e.flex_col().gap(px(3.)))
        .when(!mapping, |e| e.gap(px(7.)))
        .child(chart)
        .child(common);
    let mut row = div()
        .flex()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap(px(4.));
    let target = ModulatorTarget {
        generation: ctx.generation,
        revision: ctx.revision,
        device: ctx.device_id,
        owner: view.device_panel.owner,
    };

    if ctx.has_notes
        && let Some((active, edit)) = voice_switch(source)
        && view
            .state
            .as_ref()
            .and_then(|state| state.project.device(ctx.device_id))
            .is_some_and(|device| hex_engine::voice_modulation_supported(device, source_id, None))
    {
        row = row.child(ctx.button(
            cx,
            source_key("voices"),
            theme::text(if active { "per note" } else { "shared" }),
            edit,
        ));
    }
    if let SourceKind::AudioRate = kind {
        row = row.child(theme::text("input")).child(audio_input::button(
            view,
            cx,
            target,
            source,
            source_key("input"),
        ));
    }
    if let SourceKind::Curve = kind
        && let Ok(settings) = curve::Settings::decode(&source.state)
    {
        row = super::curve_controls::controls(ctx, cx, row, source_id, settings, &source_key);
        row = row.child(
            action(&*cx, source_key("edit"), theme::text("edit curve")).on_click(cx.listener(
                move |view, _, window, cx| {
                    cx.stop_propagation();
                    curve_editor::open(view, target, source_id, settings, window, cx);
                },
            )),
        );
    }
    row = append_button_and_counter_controls(ctx, view, cx, row, source, kind, &source_key);
    row = append_note_snapshots_controls(ctx, view, cx, row, source, kind, &source_key);
    row = append_envelope_and_step_controls(ctx, cx, row, source, kind, &source_key);
    row = append_lfo_and_follower_controls(ctx, cx, row, source, kind, &source_key);
    row = append_macro_and_composition_controls(ctx, view, cx, row, source, kind, &source_key);
    let controls = append_random_controls(ctx, cx, row, source, kind, &source_key);
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(5.))
        .child(header)
        .child(controls)
}

fn append_button_and_counter_controls(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    if matches!(kind, SourceKind::Button)
        && let Ok(settings) = manual_button::Settings::decode(&source.state)
    {
        row = row
            .child(ctx.button(
                cx,
                source_key("value"),
                theme::text(if settings.on {
                    "output on"
                } else {
                    "output off"
                }),
                Edit::ToggleButton(source_id),
            ))
            .child(ctx.envelope_time(
                cx,
                source_key,
                "smooth",
                settings.smoothing_micros,
                0,
                move |us| Edit::ButtonSmoothing(source_id, us),
            ));
    }
    if let SourceKind::Buttons = kind
        && let Ok(settings) = buttons::Settings::decode(&source.state)
    {
        for (index, on) in settings.on.into_iter().enumerate() {
            let number = index as u32 + 1;
            let Ok(output) = ModulationOutputId::new(number) else {
                continue;
            };
            let mapped = MappingOutput {
                source: source_id,
                output,
            };
            let label = if on { "on" } else { "off" };
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("{number}-toggle")),
                        theme::text(format!("{number} {label}")),
                        Edit::ToggleButtons(mapped),
                    ))
                    .children([ctx.map_control(
                        view,
                        cx,
                        source_key(&format!("{number}-map")),
                        mapped,
                    )]),
            );
        }
        row = row.child(ctx.envelope_time(
            cx,
            source_key,
            "smooth",
            settings.smoothing_micros,
            0,
            move |us| Edit::ButtonSmoothing(source_id, us),
        ));
    }
    if let SourceKind::NoteCounter = kind
        && let Ok(settings) = note_counter::Settings::decode(&source.state)
    {
        for (label, value, edit) in [
            (
                "steps",
                settings.steps,
                CounterEdit::Steps as fn(u16) -> CounterEdit,
            ),
            ("increment", settings.increment, CounterEdit::Increment),
        ] {
            let min = if label == "steps" { 2 } else { 1 };
            row = row.child(theme::text(label)).child(ctx.field(
                cx,
                source_key(label),
                Domain::Count(min, 128),
                f64::from(value),
                move |v| Edit::NoteCounter(source_id, edit(v as u16)),
            ));
        }
        row = row.child(ctx.button(
            cx,
            source_key("polarity"),
            theme::text(if settings.bipolar {
                "bipolar"
            } else {
                "unipolar"
            }),
            Edit::NoteCounter(source_id, CounterEdit::TogglePolarity),
        ));
    }
    row
}

fn append_note_snapshots_controls(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let SourceKind::NoteSnapshots = kind else {
        return row;
    };
    let Ok(settings) = note_snapshots::Settings::decode(&source.state) else {
        return row;
    };
    let source_id = source.id;
    let device_id = ctx.device_id;
    let generation = ctx.generation;
    let mapping_active = view.device_panel.note_snapshot_mapping == Some((device_id, source_id));
    row = row.child(
        action(
            &*cx,
            source_key("map-notes"),
            theme::text(if mapping_active {
                "done mapping"
            } else {
                "map notes"
            }),
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            if view.project_generation != generation {
                return;
            }
            if mapping_active {
                view.device_panel.note_snapshot_mapping = None;
            } else {
                view.device_panel.mapping_source = None;
                let owner = (device_id, source_id);
                let board = &mut view.device_panel.note_keyboard;
                board.select(owner, board.base(owner), None);
                view.device_panel.note_snapshot_mapping = Some(owner);
            }
            cx.notify();
        })),
    );
    row = row.child(super::keyboard::controls(
        ctx, view, cx, source, &settings, source_key,
    ));
    if mapping_active {
        row = row.child(theme::text(
            if note_snapshot_capture::mapping_pitch(view).is_some() {
                "move a control"
            } else {
                "hold or pick a key"
            },
        ));
    }
    row = row.child(theme::text("glide")).child(ctx.field(
        cx,
        source_key("glide"),
        Domain::Milliseconds {
            min: 0.0,
            max: f64::from(note_snapshots::MAX_GLIDE_MICROS) / 1000.0,
        },
        f64::from(settings.glide_micros) / 1000.0,
        move |ms| {
            Edit::NoteSnapshots(
                source_id,
                NoteSnapshotsEdit::Glide((ms * 1000.0).round() as u32),
            )
        },
    ));
    let base = view.device_panel.note_keyboard.base((device_id, source_id));
    let octave = base..base + 12;
    for snapshot in settings
        .snapshots
        .iter()
        .filter(|s| octave.contains(&s.pitch))
    {
        let name = note_snapshot_capture::note_name(snapshot.pitch);
        row = row.child(ctx.button(
            cx,
            source_key(&format!("note-{}-remove", snapshot.pitch)),
            theme::text(format!("{name} ×")),
            Edit::NoteSnapshots(source_id, NoteSnapshotsEdit::RemoveNote(snapshot.pitch)),
        ));
    }
    let mut outputs = div()
        .flex()
        .flex_wrap()
        .w_full()
        .gap(px(2.))
        .flex_shrink_0();
    for index in 0..note_snapshots::OUTPUT_COUNT {
        if let Some(output) = note_snapshots::output_for_index(index) {
            outputs = outputs.child(
                div()
                    .w(px(46.))
                    .gap(px(3.))
                    .flex()
                    .items_center()
                    .child(theme::text(output.value().to_string()))
                    .child(ctx.map_control(
                        view,
                        cx,
                        source_key(&format!("{}-map", output.value())),
                        MappingOutput {
                            source: source_id,
                            output,
                        },
                    )),
            );
        }
    }
    row.child(outputs)
}

fn append_envelope_and_step_controls(
    ctx: &PanelRowCtx<'_>,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    if let SourceKind::Ramp = kind
        && let Ok(settings) = ramp::Settings::decode(&source.state)
    {
        let (curve, next) = curve_control(settings.curve);
        row = row
            .child(ctx.envelope_time(
                cx,
                source_key,
                "duration",
                settings.duration_micros,
                ramp::MIN_MICROS,
                move |us| Edit::Ramp(source_id, RampEdit::Duration(us)),
            ))
            .child(ctx.button(
                cx,
                source_key("curve"),
                theme::text(curve),
                Edit::Ramp(source_id, RampEdit::Curve(next)),
            ))
            .child(ctx.button(
                cx,
                source_key("direction"),
                theme::text(if settings.falling {
                    "falling"
                } else {
                    "rising"
                }),
                Edit::Ramp(source_id, RampEdit::ToggleDirection),
            ))
            .child(ctx.button(
                cx,
                source_key("loop"),
                theme::text(if settings.looping { "loop" } else { "one shot" }),
                Edit::Ramp(source_id, RampEdit::ToggleLoop),
            ));
    }
    if let SourceKind::AhdRelease = kind
        && let Ok(settings) = ahd_release::Settings::decode(&source.state)
    {
        for (index, (name, curve_index)) in
            [("attack", Some(0)), ("hold", None), ("decay", Some(1))]
                .into_iter()
                .enumerate()
        {
            let mut controls = ctx.envelope_time(
                cx,
                source_key,
                name,
                settings.durations_micros[index],
                0,
                move |micros| {
                    Edit::AhdRelease(
                        source_id,
                        AhdEdit::Duration {
                            segment: index,
                            micros,
                        },
                    )
                },
            );
            if let Some(curve_index) = curve_index {
                let (curve, next) = curve_control(settings.curves[curve_index]);
                controls = controls.child(ctx.button(
                    cx,
                    source_key(&format!("{name}-curve")),
                    theme::text(curve),
                    Edit::AhdRelease(
                        source_id,
                        AhdEdit::Curve {
                            index: curve_index,
                            curve: next,
                        },
                    ),
                ));
            }
            row = row.child(controls);
        }
        row = row.child(ctx.button(
            cx,
            source_key("single-trigger"),
            theme::text(if settings.single_trigger {
                "single trigger"
            } else {
                "retrigger"
            }),
            Edit::AhdRelease(source_id, AhdEdit::ToggleSingleTrigger),
        ));
    }
    if let SourceKind::Adsr = kind
        && let Ok(settings) = adsr::Settings::decode(&source.state)
    {
        let delay = match settings.pre_delay {
            adsr::PreDelay::Micros(micros) => {
                ctx.envelope_time(cx, source_key, "pre-delay", micros, 0, move |us| {
                    Edit::Adsr(source_id, AdsrEdit::PreDelay(adsr::PreDelay::Micros(us)))
                })
            }
            adsr::PreDelay::Microbeats(beats) => div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(theme::text("pre-delay"))
                .child(ctx.field(
                    cx,
                    source_key("delay-beats"),
                    Domain::Rate { beats: true },
                    f64::from(beats) / 1_000_000.,
                    move |v| {
                        Edit::Adsr(
                            source_id,
                            AdsrEdit::PreDelay(adsr::PreDelay::Microbeats(
                                (v * 1_000_000.).round() as u32,
                            )),
                        )
                    },
                )),
        };
        row = row.child(delay).child(ctx.button(
            cx,
            source_key("delay-unit"),
            theme::text(match settings.pre_delay {
                adsr::PreDelay::Micros(_) => "ms",
                adsr::PreDelay::Microbeats(_) => "beats",
            }),
            Edit::Adsr(source_id, AdsrEdit::ToggleDelayUnit),
        ));
        for (segment, name) in ["attack", "decay", "release"].into_iter().enumerate() {
            let controls = ctx.envelope_time(
                cx,
                source_key,
                name,
                settings.durations_micros[segment],
                0,
                move |micros| Edit::Adsr(source_id, AdsrEdit::Duration { segment, micros }),
            );
            row = row.child(controls);
        }
        row = row
            .child(theme::text("sustain"))
            .child(ctx.field(
                cx,
                source_key("sustain"),
                Domain::Percent { signed: false },
                f64::from(settings.sustain) * 100.0,
                move |v| Edit::Adsr(source_id, AdsrEdit::Sustain((v / 100.0) as f32)),
            ))
            .child(ctx.button(
                cx,
                source_key("single-trigger"),
                theme::text(if settings.single_trigger {
                    "single trigger"
                } else {
                    "retrigger"
                }),
                Edit::Adsr(source_id, AdsrEdit::ToggleSingleTrigger),
            ));
    }
    if let SourceKind::Steps = kind
        && let Ok(settings) = steps::Settings::decode(&source.state)
    {
        let direction = match settings.direction {
            steps::Direction::Forward => "forward",
            steps::Direction::Backward => "backward",
            steps::Direction::PingPong => "ping pong",
        };
        let options = settings.options;
        let mode = match settings.timing {
            steps::Timing::FreeMicros(_) => "free",
            steps::Timing::Arrangement { .. } => "arrangement",
        };
        row = row.child(ctx.button(
            cx,
            source_key("timing-mode"),
            theme::text(mode),
            Edit::Steps(source_id, StepsEdit::ToggleTiming),
        ));
        if let steps::Timing::Arrangement { .. } = settings.timing {
            row = row.child(theme::text("swing")).child(ctx.field(
                cx,
                source_key("swing"),
                Domain::Percent { signed: false },
                f64::from(options.swing_percent),
                move |v| Edit::Steps(source_id, StepsEdit::Swing(v.round() as u8)),
            ));
        } else if ctx.has_notes && !has_external_route(ctx.bank, source_id) {
            use steps::Trigger;
            let (label, next) = match options.trigger {
                Trigger::Free => ("run", Trigger::Restart),
                Trigger::Restart => ("note restart", Trigger::Random),
                Trigger::Random => ("note random", Trigger::Advance),
                Trigger::Advance => ("note advance", Trigger::Free),
            };
            row = row.child(ctx.button(
                cx,
                source_key("trigger"),
                theme::text(label),
                Edit::Steps(source_id, StepsEdit::Trigger(next)),
            ));
        }
        row = row
            .child(ctx.button(
                cx,
                source_key("polarity"),
                theme::text(if options.positive {
                    "+ positive"
                } else {
                    "± bipolar"
                }),
                Edit::Steps(source_id, StepsEdit::TogglePolarity),
            ))
            .child(theme::text("phase"))
            .child(ctx.field(
                cx,
                source_key("phase"),
                Domain::Phase,
                f64::from(options.phase_tenths) / 10.,
                move |v| Edit::Steps(source_id, StepsEdit::Phase((v * 10.).round() as u16 % 3600)),
            ));
        if options.trigger != steps::Trigger::Advance {
            let timing = match settings.timing {
                steps::Timing::FreeMicros(micros) => ctx
                    .envelope_time(
                        cx,
                        source_key,
                        "step time",
                        micros,
                        ramp::MIN_MICROS,
                        move |us| {
                            Edit::Steps(source_id, StepsEdit::Time(steps::Timing::FreeMicros(us)))
                        },
                    )
                    .into_any_element(),
                steps::Timing::Arrangement { steps_per_beat } => ctx.field(
                    cx,
                    source_key("arrangement-time"),
                    Domain::Division,
                    f64::from(steps_per_beat),
                    move |v| {
                        Edit::Steps(
                            source_id,
                            StepsEdit::Time(steps::Timing::Arrangement {
                                steps_per_beat: v as u32,
                            }),
                        )
                    },
                ),
            };
            row = row.child(timing);
        }
        row = row
            .child(ctx.button(
                cx,
                source_key("direction"),
                theme::text(direction),
                Edit::Steps(source_id, StepsEdit::CycleDirection),
            ))
            .child(theme::text("steps"))
            .child(ctx.field(
                cx,
                source_key("length"),
                Domain::Count(1, steps::MAX_MODULATION_STEPS as u32),
                settings.pattern.len() as f64,
                move |v| Edit::Steps(source_id, StepsEdit::Length(v as usize)),
            ));
        let mut pattern = div().w_full().flex().flex_wrap().gap(px(3.0));
        for (index, value) in settings.pattern.into_iter().enumerate() {
            let number = index + 1;
            let amount = f64::from(options.level(value)) * 100.0;
            pattern = pattern
                .child(theme::text(format!("step {number}")))
                .child(ctx.field(
                    cx,
                    source_key(&format!("step-{number}")),
                    Domain::Percent {
                        signed: !options.positive,
                    },
                    amount,
                    move |v| {
                        let v = if options.positive { v * 2. - 100. } else { v };
                        Edit::Steps(
                            source_id,
                            StepsEdit::Value {
                                index,
                                value: (v * f64::from(i16::MAX) / 100.0).round() as i16,
                            },
                        )
                    },
                ));
        }
        row = row.children([pattern]);
    }
    row
}
