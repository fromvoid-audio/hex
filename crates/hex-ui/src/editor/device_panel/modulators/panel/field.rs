//! Shared gain-style scrubbing and text entry. The widget owns the draft;
//! one completed gesture submits one revision-bound modulation edit.
use super::super::*;
use super::source_controls::PanelRowCtx;
use hex_widgets::NumericError;

const LOG_OFFSET: f64 = 0.1;

pub(super) enum Domain {
    Scale,
    Phase,
    Cutoff,
    Excursion { span: f64, unit: &'static str },
    Percent { signed: bool },
    Count(u32, u32),
    Division,
    CurveRate { unit: &'static str, max: f64 },
    Rate { beats: bool },
    Milliseconds { min: f64, max: f64 },
}

impl Domain {
    fn spec(&self, value: f64, maximum_hz: f64) -> Result<(NumericSpec, f64), NumericError> {
        let linear = NumericScale::Linear;
        let (spec, value) = match *self {
            Self::Phase => (NumericSpec::new(0., 360., 0., linear, 1, Some("°"))?, value),
            Self::Scale => (
                NumericSpec::new(0., 1., 1., linear, 3, None::<&str>)?,
                value,
            ),
            Self::Excursion { span, unit } => (
                NumericSpec::new(-span, span, 0., NumericScale::Bipolar, 3, Some(unit))?,
                value,
            ),
            Self::Percent { signed } => {
                let min = if signed { -100.0 } else { 0.0 };
                (
                    NumericSpec::new(
                        min,
                        100.0,
                        0.0,
                        if signed {
                            NumericScale::Bipolar
                        } else {
                            linear
                        },
                        1,
                        Some("%"),
                    )?,
                    value,
                )
            }
            Self::Count(min, max) => (
                NumericSpec::new(min.into(), max.into(), value, linear, 0, None::<&str>)?
                    .with_integer_values()?,
                value,
            ),
            Self::Division => {
                let spec = NumericSpec::new(
                    0.0,
                    f64::from(steps::MAX_STEPS_PER_BEAT.ilog2()),
                    2.0,
                    linear,
                    0,
                    None::<&str>,
                )?
                .with_integer_values()?
                .with_codec(
                    |index| format!("1/{}", 4 << index as u32),
                    |text| {
                        let text = text.trim();
                        let denominator = text
                            .strip_prefix("1/")
                            .unwrap_or(text)
                            .parse::<u32>()
                            .ok()?;
                        denominator
                            .is_power_of_two()
                            .then(|| f64::from(denominator.ilog2()) - 2.0)
                    },
                );
                (spec, value.log2())
            }
            Self::CurveRate { unit, max } => return logarithmic(value, 0.001, max, unit),
            Self::Rate { beats: true } => (
                NumericSpec::new(
                    0.0625,
                    64.0,
                    1.0,
                    NumericScale::Logarithmic,
                    4,
                    Some("beats"),
                )?,
                value,
            ),
            Self::Cutoff => {
                return logarithmic(
                    value,
                    f64::from(audio_rate::MIN_HZ),
                    f64::from(audio_rate::MAX_HZ),
                    "hz",
                );
            }
            Self::Rate { beats: false } => return logarithmic(value, 0.0, maximum_hz, "hz"),
            Self::Milliseconds { min, max } => return logarithmic(value, min, max, "ms"),
        };
        Ok((spec, value))
    }
}

// Offset a zero-inclusive time or frequency range so a logarithmic drag
// still reaches zero. The offset never appears in the readout or authored value.
fn logarithmic(
    value: f64,
    min: f64,
    max: f64,
    unit: &'static str,
) -> Result<(NumericSpec, f64), NumericError> {
    let offset = if min == 0.0 { LOG_OFFSET } else { 0.0 };
    let spec = NumericSpec::new(
        min + offset,
        max + offset,
        value + offset,
        NumericScale::Logarithmic,
        3,
        Some(unit),
    )?
    .with_codec(
        move |v| {
            let text = format!("{:.3}", v - offset);
            format!(
                "{} {unit}",
                text.trim_end_matches('0').trim_end_matches('.')
            )
        },
        move |text| {
            let text = text.trim();
            let raw = text
                .strip_suffix(unit)
                .unwrap_or(text)
                .trim()
                .parse::<f64>()
                .ok()?;
            Some(raw + offset)
        },
    );
    Ok((spec, value + offset))
}

#[derive(IntoElement)]
struct Field<F: Fn(f64) -> Edit + 'static> {
    key: String,
    editor: gpui::WeakEntity<EditorView>,
    generation: u64,
    revision: u64,
    device: DeviceId,
    domain: Domain,
    value: f64,
    maximum_hz: f64,
    edit: F,
}

impl<F: Fn(f64) -> Edit + 'static> RenderOnce for Field<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            key,
            editor,
            generation,
            revision,
            device,
            domain,
            value,
            maximum_hz,
            edit,
        } = self;
        let style = control_style(&*cx);
        let config = domain.spec(value, maximum_hz).and_then(|(spec, initial)| {
            let config = NumericControlConfig::new(
                key.clone(),
                theme::text(key.clone()),
                NumericControlPresentation::FilledSlider,
                spec,
                initial,
                style,
            )?;
            let config = if matches!(domain, Domain::Scale) {
                config.with_value_drag_steps(0.01, 0.001)?
            } else if matches!(domain, Domain::Phase) {
                config
                    .with_value_drag_steps(1., 0.1)?
                    .with_double_click_reset()
            } else if let Domain::Excursion { span, .. } = domain {
                config.with_value_drag_steps(span / 100., span / 1000.)?
            } else if matches!(domain, Domain::Percent { .. }) {
                config.with_value_drag_steps(1.0, 0.1)?
            } else {
                config
            };
            Ok((config, initial))
        });
        let Ok((config, initial)) = config else {
            return div().child(theme::text("unavailable"));
        };
        let identity = format!("mod-field-{generation}-{revision}-{}-{key}", device.value());
        let pending = editor
            .upgrade()
            .is_some_and(|editor| editor.read(cx).edit_pending());
        let control = window.use_keyed_state(
            ElementId::Name(identity.into()),
            cx,
            |_, cx: &mut Context<NumericControl>| {
                cx.subscribe_self(move |_, event: &NumericControlEvent, cx| {
                    if event.phase == NumericEventPhase::Begin {
                        return;
                    }
                    let next = match domain {
                        Domain::Division => event.value.exp2(),
                        Domain::Rate { beats: false } | Domain::Milliseconds { min: 0.0, .. } => {
                            event.value - LOG_OFFSET
                        }
                        _ => event.value,
                    };
                    let change = edit(next);
                    let changed = event.value != initial;
                    if !matches!(change, Edit::SetDepth(..))
                        && (event.phase != NumericEventPhase::Commit || !changed)
                    {
                        return;
                    }
                    let _ = editor.update(cx, |view, cx| {
                        if let Edit::SetDepth(id, amount) = change {
                            target_drag::field_event(
                                view,
                                target_drag::Depth {
                                    generation,
                                    revision,
                                    device,
                                    route: Some(id),
                                    amount,
                                },
                                event.phase,
                                changed,
                            );
                        } else {
                            submit(view, generation, revision, device, change);
                        }
                        cx.notify();
                    });
                })
                .detach();
                NumericControl::from_config(cx, config)
            },
        );
        control.update(cx, |control, cx| {
            let _ = control.set_external_style(style, cx);
            if !pending {
                let _ = control.set_external_value(initial, cx);
            }
        });
        div()
            .debug_selector(move || key.clone())
            .w(px(90.0))
            .h(px(18.0))
            .flex_shrink_0()
            .child(control)
    }
}

impl PanelRowCtx<'_> {
    pub(super) fn field(
        &self,
        cx: &Context<EditorView>,
        key: String,
        domain: Domain,
        value: f64,
        edit: impl Fn(f64) -> Edit + 'static,
    ) -> AnyElement {
        Field {
            key,
            editor: cx.weak_entity(),
            generation: self.generation,
            revision: self.revision,
            device: self.device_id,
            domain,
            value,
            maximum_hz: self.maximum_hz,
            edit,
        }
        .into_any_element()
    }
}
