//! Per-source modulator row controls and shared button/mapping helpers.
use super::super::*;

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
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) bank: &'a DeviceModulation,
    pub(super) selected: Option<MappingOutput>,
    pub(super) blocked_targets: &'a [ModulationSourceId],
    pub(super) pressure_selected: bool,
    pub(super) is_effect: bool,
    pub(super) multiple: MultipleSourceFlags,
}

struct InputMappingSpec<'a> {
    key: String,
    label: &'a str,
    target_id: ModulationSourceId,
    mapping: MappingTarget,
    destination: ModulationDestination,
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
        action(&*cx, key, label).on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            submit(view, generation, revision, id, edit);
            cx.notify();
        }))
    }

    fn map_control(
        &self,
        cx: &mut Context<EditorView>,
        key: String,
        source: MappingOutput,
    ) -> gpui::Stateful<gpui::Div> {
        let mapping = self.selected == Some(source);
        let generation = self.generation;
        let id = self.device_id;
        action(&*cx, key, theme::text(if mapping { "done" } else { "map" })).on_click(cx.listener(
            move |view, _, _, cx| {
                cx.stop_propagation();
                if view.project_generation != generation {
                    return;
                }
                view.device_panel.mapping_source = (!mapping).then_some((id, source));
                cx.notify();
            },
        ))
    }

    fn input_mapping_control(
        &self,
        view: &EditorView,
        cx: &mut Context<EditorView>,
        spec: InputMappingSpec<'_>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let InputMappingSpec {
            key,
            label,
            target_id,
            mapping,
            destination,
        } = spec;
        let source = self
            .selected
            .filter(|_| !self.pressure_selected && !self.blocked_targets.is_empty())?;
        let route = self
            .bank
            .routes()
            .iter()
            .find(|route| source.owns(route) && route.destination == destination);
        if target_id == source.source
            || (route.is_none()
                && (self.blocked_targets.contains(&target_id)
                    || self.bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE))
        {
            return None;
        }
        let target = target_drag::Target {
            device: self.device_id,
            source,
            mapping,
        };
        Some(mapping_button(
            view,
            cx,
            key,
            theme::text(label),
            target,
            route,
            self.revision,
        ))
    }

    fn envelope_time(
        &self,
        cx: &mut Context<EditorView>,
        source_key: &impl Fn(&str) -> String,
        name: &str,
        micros: u32,
        edits: [Edit; 2],
    ) -> gpui::Div {
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(2.0))
            .child(theme::text(format!("{name} {}", duration_text(micros))))
            .child(self.button(
                cx,
                source_key(&format!("{name}-shorter")),
                theme::text("−"),
                edits[0],
            ))
            .child(self.button(
                cx,
                source_key(&format!("{name}-longer")),
                theme::text("+"),
                edits[1],
            ))
    }
}

pub(super) fn source_row(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    slot: usize,
    source: &hex_project::Modulator,
    kind: SourceKind,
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
    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(3.0))
        .child(theme::text(title))
        .child(ctx.button(
            cx,
            source_key("power"),
            theme::text(if source.enabled { "on" } else { "off" }),
            Edit::ToggleSource(source_id),
        ))
        .children(
            (!matches!(
                kind,
                SourceKind::MacroFour | SourceKind::Buttons | SourceKind::NoteSnapshots
            ))
            .then(|| ctx.map_control(cx, source_key("map"), MappingOutput::main(source_id))),
        )
        .children(
            (!matches!(kind, SourceKind::NotePressure)
                && ctx.bank.sources().len() < hex_project::MAX_MODULATORS_PER_DEVICE)
                .then(|| {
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

    row = append_button_and_counter_controls(ctx, cx, row, source, kind, &source_key);
    row = append_note_snapshots_controls(ctx, view, cx, row, source, kind, &source_key);
    row = append_envelope_and_step_controls(ctx, cx, row, source, kind, &source_key);
    if matches!(kind, SourceKind::NotePressure) {
        row = row.child(theme::text("one carrier"));
    }
    row = append_lfo_and_follower_controls(ctx, view, cx, row, source, kind, &source_key);
    row = append_macro_and_composition_controls(ctx, view, cx, row, source, kind, &source_key);
    append_random_controls(ctx, cx, row, source, kind, &source_key)
}

fn append_button_and_counter_controls(
    ctx: &PanelRowCtx<'_>,
    cx: &mut Context<EditorView>,
    mut row: gpui::Div,
    source: &hex_project::Modulator,
    kind: SourceKind,
    source_key: &impl Fn(&str) -> String,
) -> gpui::Div {
    let source_id = source.id;
    if matches!(kind, SourceKind::Button)
        && let Ok(on) = manual_button::decode(&source.state)
    {
        row = row.child(ctx.button(
            cx,
            source_key("value"),
            theme::text(if on { "output on" } else { "output off" }),
            Edit::ToggleButton(source_id),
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
                    .children([ctx.map_control(cx, source_key(&format!("{number}-map")), mapped)]),
            );
        }
    }
    if let SourceKind::NoteCounter = kind
        && let Ok(settings) = note_counter::Settings::decode(&source.state)
    {
        for (label, value, edit) in [
            (
                "steps",
                settings.steps,
                CounterEdit::Steps as fn(i16) -> CounterEdit,
            ),
            ("increment", settings.increment, CounterEdit::Increment),
        ] {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(format!("{label} {value}")))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("{label}-less")),
                        theme::text("−"),
                        Edit::NoteCounter(source_id, edit(-1)),
                    ))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("{label}-more")),
                        theme::text("+"),
                        Edit::NoteCounter(source_id, edit(1)),
                    )),
            );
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
                view.device_panel.note_snapshot_mapping = Some((device_id, source_id));
            }
            cx.notify();
        })),
    );
    if mapping_active {
        let status = match note_snapshot_capture::held_note_pitch(view) {
            Some(pitch) => format!("holding {}", note_snapshot_capture::note_name(pitch)),
            None => "hold key + move param".to_owned(),
        };
        row = row.child(theme::text(status));
    }
    let glide_label = if settings.glide_micros == 0 {
        "glide 0 ms".to_owned()
    } else {
        format!("glide {} ms", settings.glide_micros / 1000)
    };
    row = row.child(
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(theme::text(glide_label))
            .child(ctx.button(
                cx,
                source_key("glide-less"),
                theme::text("−"),
                Edit::NoteSnapshots(source_id, NoteSnapshotsEdit::Glide { longer: false }),
            ))
            .child(ctx.button(
                cx,
                source_key("glide-more"),
                theme::text("+"),
                Edit::NoteSnapshots(source_id, NoteSnapshotsEdit::Glide { longer: true }),
            )),
    );
    for snapshot in &settings.snapshots {
        let name = note_snapshot_capture::note_name(snapshot.pitch);
        row = row.child(ctx.button(
            cx,
            source_key(&format!("note-{}-remove", snapshot.pitch)),
            theme::text(format!("{name} ×")),
            Edit::NoteSnapshots(source_id, NoteSnapshotsEdit::RemoveNote(snapshot.pitch)),
        ));
    }
    row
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
        let duration = duration_text(settings.duration_micros);
        let (curve, next) = curve_control(settings.curve);
        row = row
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(ctx.button(
                        cx,
                        source_key("shorter"),
                        theme::text("−"),
                        Edit::Ramp(source_id, RampEdit::Duration { longer: false }),
                    ))
                    .child(theme::text(duration))
                    .child(ctx.button(
                        cx,
                        source_key("longer"),
                        theme::text("+"),
                        Edit::Ramp(source_id, RampEdit::Duration { longer: true }),
                    )),
            )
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
                [false, true].map(|longer| {
                    Edit::AhdRelease(
                        source_id,
                        AhdEdit::Duration {
                            segment: index,
                            longer,
                        },
                    )
                }),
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
        for (segment, name) in ["attack", "decay", "release"].into_iter().enumerate() {
            let controls = ctx.envelope_time(
                cx,
                source_key,
                name,
                settings.durations_micros[segment],
                [false, true]
                    .map(|longer| Edit::Adsr(source_id, AdsrEdit::Duration { segment, longer })),
            );
            row = row.child(controls);
        }
        row = row
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(format!(
                        "sustain {:.0}%",
                        settings.sustain * 100.0
                    )))
                    .child(ctx.button(
                        cx,
                        source_key("sustain-less"),
                        theme::text("−"),
                        Edit::Adsr(source_id, AdsrEdit::Sustain(-0.05)),
                    ))
                    .child(ctx.button(
                        cx,
                        source_key("sustain-more"),
                        theme::text("+"),
                        Edit::Adsr(source_id, AdsrEdit::Sustain(0.05)),
                    )),
            )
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
        if ctx.is_effect {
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
        }
        let time_edit = |longer| Edit::Steps(source_id, StepsEdit::Time { longer });
        let timing = match settings.timing {
            steps::Timing::FreeMicros(micros) => ctx.envelope_time(
                cx,
                source_key,
                "step time",
                micros,
                [false, true].map(time_edit),
            ),
            steps::Timing::Arrangement { steps_per_beat } => {
                let timing = source_key("arrangement-time");
                div()
                    .debug_selector(move || timing.clone())
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(ctx.button(
                        cx,
                        source_key("division-shorter"),
                        theme::text("−"),
                        time_edit(false),
                    ))
                    .child(theme::text(format!("1/{}", 4 * steps_per_beat)))
                    .child(ctx.button(
                        cx,
                        source_key("division-longer"),
                        theme::text("+"),
                        time_edit(true),
                    ))
            }
        };
        row = row
            .children([timing])
            .child(ctx.button(
                cx,
                source_key("direction"),
                theme::text(direction),
                Edit::Steps(source_id, StepsEdit::CycleDirection),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(format!("{} steps", settings.pattern.len())))
                    .child(ctx.button(
                        cx,
                        source_key("length-less"),
                        theme::text("−"),
                        Edit::Steps(source_id, StepsEdit::Length { add: false }),
                    ))
                    .child(ctx.button(
                        cx,
                        source_key("length-more"),
                        theme::text("+"),
                        Edit::Steps(source_id, StepsEdit::Length { add: true }),
                    )),
            );
        let mut pattern = div().w_full().flex().flex_wrap().gap(px(3.0));
        for (index, value) in settings.pattern.into_iter().enumerate() {
            let number = index + 1;
            let amount = f32::from(value) / f32::from(i16::MAX) * 100.0;
            pattern = pattern.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(theme::text(format!("{number} {amount:+.0}%")))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("step-{number}-less")),
                        theme::text("−"),
                        Edit::Steps(
                            source_id,
                            StepsEdit::Value {
                                index,
                                delta: -3277,
                            },
                        ),
                    ))
                    .child(ctx.button(
                        cx,
                        source_key(&format!("step-{number}-more")),
                        theme::text("+"),
                        Edit::Steps(source_id, StepsEdit::Value { index, delta: 3277 }),
                    )),
            );
        }
        row = row.children([pattern]);
    }
    row
}

fn append_lfo_and_follower_controls(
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

fn append_macro_and_composition_controls(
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

fn append_random_controls(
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
