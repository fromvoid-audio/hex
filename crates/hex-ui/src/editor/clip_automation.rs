//! Clip detail edits source gain without entering track automation.
mod curve;
mod plot;
use super::{DeleteClip, EditorMode, EditorView, clip_chrome};
use crate::theme;
use curve::{Clock, Domain, Knot};
use gpui::{Context, Div, FocusHandle, Stateful, div, prelude::*, px};
use hex_session::service::Request;
pub(super) use plot::Span;

pub(super) fn gain_frames(project: &hex_project::Project, clip: &hex_project::Clip) -> Option<u64> {
    clip.audio_edit()
        .and_then(|edit| edit.domain.grouped_gain_frames())
        .or_else(|| {
            project
                .asset(clip.asset())
                .map(|asset| asset.playback_frames())
        })
}

pub(super) struct Lane {
    generation: u64,
    domain: Domain,
    focus: FocusHandle,
    snap: bool,
    selected: Option<Knot>,
    drag: Option<plot::Drag>,
}

#[derive(Clone, Copy)]
enum Tool {
    Back,
    Snap,
    FadeIn,
    FadeOut,
    Delete,
    Reset,
}

impl EditorView {
    fn curve_domain(&self) -> Option<Domain> {
        if self.mode != EditorMode::Arrangement
            || self.device_panel.active
            || !self.audio_detail.clip_view_open
        {
            return None;
        }
        Domain::resolve(&self.state.as_ref()?.project, self.detail_clip_id()?)
    }

    pub(super) fn clip_automation_button(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let domain = self.curve_domain()?;
        let generation = self.project_generation;
        Some(
            hex_widgets::toggle_action(
                theme::text("automation"),
                clip_chrome::mode_style(
                    theme::ActiveTheme::get(cx),
                    self.audio_detail.automation.is_some(),
                ),
            )
            .id("clip-automation-open")
            .debug_selector(|| "clip-automation-open".into())
            .h(px(20.))
            .px(px(6.))
            .text_xs()
            .on_click(cx.listener(move |view, _, window, cx| {
                if generation != view.project_generation || view.curve_domain() != Some(domain) {
                    return;
                }
                if view.audio_detail.automation.is_some() {
                    view.curve_tool(Tool::Back, window, cx);
                    return;
                }
                view.cancel_midi_note_gesture();
                let focus = cx.focus_handle();
                focus.focus(window);
                view.audio_detail.automation = Some(Lane {
                    generation,
                    domain,
                    focus,
                    snap: false,
                    selected: None,
                    drag: None,
                });
                cx.notify();
            })),
        )
    }

    pub(super) fn reconcile_clip_automation(&mut self) {
        let Some(lane) = &self.audio_detail.automation else {
            return;
        };
        if lane.generation != self.project_generation || self.curve_domain() != Some(lane.domain) {
            self.audio_detail.automation = None;
        } else if self.edit_pending()
            || lane
                .drag
                .as_ref()
                .is_some_and(|d| self.state.as_ref().is_none_or(|s| s.revision != d.revision))
        {
            self.cancel_clip_curve_drag();
        }
    }

    pub(super) fn cancel_clip_curve_drag(&mut self) -> bool {
        self.audio_detail
            .automation
            .as_mut()
            .and_then(|l| l.drag.take())
            .is_some()
    }

    fn apply_curve(
        &mut self,
        domain: Domain,
        revision: u64,
        knots: Vec<Knot>,
        selected: Option<Knot>,
    ) {
        if self.edit_pending() || self.curve_domain() != Some(domain) {
            return;
        }
        let Some(state) = self.state.as_ref().filter(|s| s.revision == revision) else {
            return;
        };
        let Some(lane) = self
            .audio_detail
            .automation
            .as_mut()
            .filter(|l| l.generation == self.project_generation && l.domain == domain)
        else {
            return;
        };
        lane.selected = selected;
        if knots == domain.knots(&state.project) {
            return;
        }
        match domain.command(&knots) {
            Ok(command) => {
                self.enqueue(Request::Edit(command));
            }
            Err(error) => self.error = Some(error.to_string().into()),
        }
    }

    // Keep arrow keys local while the lane has focus. Horizontal movement
    // selects adjacent knots, vertical movement steps one decibel.
    fn curve_arrow(&mut self, horizontal: bool, positive: bool, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.edit_pending() {
            return;
        }
        let Some(lane) = self
            .audio_detail
            .automation
            .as_mut()
            .filter(|l| l.drag.is_none())
        else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let domain = lane.domain;
        let mut points = domain.knots(&state.project);
        if points.is_empty() {
            return;
        }
        let current = points.iter().position(|k| Some(*k) == lane.selected);
        if horizontal {
            let last = points.len() - 1;
            let index = if positive {
                current.map_or(0, |i| (i + 1).min(last))
            } else {
                current.map_or(last, |i| i.saturating_sub(1))
            };
            lane.selected = Some(points[index]);
        } else if let Some(i) = current {
            let k = points[i];
            let unit = f64::from(hex_project::SOURCE_GAIN_UNITY);
            let mut gain = if positive {
                (k.gain * 10_f64.powf(0.05)).clamp(0.001, 4.)
            } else {
                k.gain * 10_f64.powf(-0.05)
            };
            if !positive && gain < 0.001 {
                gain = 0.;
            }
            if matches!(domain.clock, Clock::Audio(_)) {
                gain = (gain * unit).round() / unit;
            }
            curve::move_knot(&mut points, i, Knot::linear(k.time, gain));
            let selected = points[i];
            self.apply_curve(domain, state.revision, points, Some(selected));
        }
        cx.notify();
    }

    fn curve_tool(&mut self, tool: Tool, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(lane) = self.audio_detail.automation.as_mut() else {
            return;
        };
        let domain = lane.domain;
        lane.focus.focus(window);
        cx.notify();
        match tool {
            Tool::Back => {
                self.audio_detail.automation = None;
                match domain.clock {
                    Clock::Midi => self.midi_editor.focus.focus(window),
                    Clock::Audio(_) => self.audio_detail.focus.focus(window),
                }
                return;
            }
            Tool::Snap => {
                lane.snap = !lane.snap;
                return;
            }
            _ => {}
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let knots = match tool {
            Tool::FadeIn => vec![Knot::linear(0, 0.), Knot::linear(domain.length, 1.)],
            Tool::FadeOut => vec![Knot::linear(0, 1.), Knot::linear(domain.length, 0.)],
            Tool::Reset => vec![],
            Tool::Delete => {
                let mut knots = domain.knots(&state.project);
                let Some(i) = knots.iter().position(|k| Some(*k) == lane.selected) else {
                    return;
                };
                knots.remove(i);
                knots
            }
            _ => return,
        };
        self.apply_curve(domain, state.revision, knots, None);
    }

    pub(super) fn automation_tools(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let lane = self.audio_detail.automation.as_ref()?;
        let state = self.state.as_ref()?;
        let domain = lane.domain;
        let theme = theme::ActiveTheme::get(cx);
        let (points, selected) = lane.display_points(&state.project);
        let button = |id: &'static str, label: &'static str, tool: Tool, active: bool| {
            let revision = state.revision;
            let generation = lane.generation;
            hex_widgets::toggle_action(theme::text(label), clip_chrome::mode_style(theme, active))
                .id(id)
                .debug_selector(move || id.into())
                .h(px(20.))
                .px(px(6.))
                .text_xs()
                .on_click(cx.listener(move |view, _, window, cx| {
                    if view.project_generation == generation
                        && view.curve_domain() == Some(domain)
                        && view.state.as_ref().is_some_and(|s| s.revision == revision)
                    {
                        view.curve_tool(tool, window, cx);
                    }
                }))
        };
        let readout = selected.map_or_else(
            || format!("{} points", points.len()),
            |i| {
                let p = points[i];
                let db = if p.gain == 0. {
                    "−∞".to_owned()
                } else {
                    format!("{:+.2}", 20. * p.gain.log10())
                };
                format!("{} · {db} db", domain.label(p.time))
            },
        );
        let height = if domain.clock == Clock::Midi {
            28.
        } else {
            22.
        };
        let tools = clip_chrome::toolbar("clip-automation-tools", height)
            .px(px(6.))
            .when(domain.clock == Clock::Midi, |row| {
                row.child(button("clip-automation-back", "notes", Tool::Back, false))
                    .child(clip_chrome::label(theme, "clip volume · source beats"))
            })
            .child(clip_chrome::divider(theme))
            .child(button(
                "clip-automation-snap",
                if domain.clock == Clock::Midi {
                    "snap 1/16"
                } else {
                    "snap 10 ms"
                },
                Tool::Snap,
                lane.snap,
            ))
            .child(button("clip-automation-in", "fade in", Tool::FadeIn, false))
            .child(button(
                "clip-automation-out",
                "fade out",
                Tool::FadeOut,
                false,
            ))
            .child(button("clip-automation-reset", "reset", Tool::Reset, false))
            .when(selected.is_some(), |row| {
                row.child(button(
                    "clip-automation-delete",
                    "delete point",
                    Tool::Delete,
                    false,
                ))
            })
            .child(clip_chrome::divider(theme))
            .child(div().text_xs().child(theme::text(readout)));
        Some(tools)
    }

    pub(super) fn automation_graph(
        &self,
        spans: Vec<Span>,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let lane = self.audio_detail.automation.as_ref()?;
        let domain = lane.domain;
        let revision = self.state.as_ref()?.revision;
        let graph = plot::graph(self, lane, revision, spans, cx);
        Some(
            div()
                .id("clip-automation")
                .debug_selector(|| "clip-automation".into())
                .when(domain.clock == Clock::Midi, |d| d.flex_1().min_h_0())
                .when(domain.clock != Clock::Midi, |d| {
                    d.absolute().inset_0().overflow_hidden()
                })
                .flex()
                .flex_col()
                .track_focus(&lane.focus)
                .on_action(
                    cx.listener(|view, _: &super::MoveLeft, _, cx| {
                        view.curve_arrow(true, false, cx)
                    }),
                )
                .on_action(
                    cx.listener(|view, _: &super::MoveRight, _, cx| {
                        view.curve_arrow(true, true, cx)
                    }),
                )
                .on_action(cx.listener(|view, _: &super::PreviousTrack, _, cx| {
                    view.curve_arrow(false, true, cx)
                }))
                .on_action(cx.listener(|view, _: &super::NextTrack, _, cx| {
                    view.curve_arrow(false, false, cx)
                }))
                .on_action(cx.listener(|view, _: &DeleteClip, window, cx| {
                    cx.stop_propagation();
                    view.curve_tool(Tool::Delete, window, cx);
                }))
                .child(graph),
        )
    }

    pub(super) fn midi_automation_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let domain = self.audio_detail.automation.as_ref()?.domain;
        if domain.clock != Clock::Midi {
            return None;
        }
        let ruler = div()
            .flex()
            .justify_between()
            .px(px(8.))
            .text_size(px(10.))
            .line_height(px(16.))
            .children(
                (0..=4)
                    .map(|i| theme::text(domain.label((u128::from(domain.length) * i / 4) as u64))),
            );
        Some(
            div()
                .w_full()
                .h(px(self.audio_detail.detail_body_height))
                .flex()
                .flex_col()
                .child(self.automation_tools(cx)?)
                .child(self.automation_graph(vec![Span::full(domain.length)], cx)?)
                .child(ruler),
        )
    }
}

impl Lane {
    fn display_points(&self, project: &hex_project::Project) -> (Vec<Knot>, Option<usize>) {
        if let Some(drag) = &self.drag {
            return (drag.points.clone(), Some(drag.index));
        }
        let points = self.domain.knots(project);
        let selected = points.iter().position(|p| Some(*p) == self.selected);
        (points, selected)
    }
}

/// Resolve a new rhythm through the same source clock and validation as manual edits.
pub(super) fn rhythm_command(
    project: &hex_project::Project,
    clip: hex_project::ClipId,
    points: &[(u64, f64)],
) -> Result<hex_project::Command, hex_project::Invalid> {
    let domain =
        Domain::resolve(project, clip).ok_or(hex_project::Invalid("missing clip volume domain"))?;
    if !domain.knots(project).is_empty() {
        return Err(hex_project::Invalid(
            "clear the existing volume curve before applying rhythm",
        ));
    }
    domain.command(
        &points
            .iter()
            .map(|&(time, gain)| Knot::linear(time, gain))
            .collect::<Vec<_>>(),
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
