//! Pending and failed plugin/device proposal surfaces in arrangement, session,
//! and device chain views.

use super::super::track_proposals::{Anchor, TrackProposal};
use super::*;
use gpui::{Div, div, prelude::*, rgb};

#[derive(Clone, Copy)]
enum ProposalSurface {
    ArrangementTrack,
    SessionTrack,
    Slot,
}

enum SlotPosition {
    First,
    Before(hex_project::DeviceId),
    End,
}

impl PluginProposal {
    fn slot(
        &self,
        owner: device_panel::DevicePanelOwner,
        section: hex_project::DeviceChainSection,
    ) -> Option<SlotPosition> {
        use PluginEffectDestination as Destination;
        use device_panel::DevicePanelOwner as Owner;
        use hex_project::DeviceChainSection as Section;
        let effect_position = || Some(self.before.map_or(SlotPosition::End, SlotPosition::Before));
        match (self.destination, owner, section) {
            (Destination::Track(track), Owner::Track(id), Section::Main) if track == id => {
                effect_position()
            }
            (Destination::TrackOut(track), Owner::Track(id), Section::Out) if track == id => {
                effect_position()
            }
            (Destination::Instrument(track), Owner::Track(id), Section::Main) if track == id => {
                Some(SlotPosition::First)
            }
            (
                Destination::ReplaceInstrument {
                    track,
                    instrument: replacing,
                }
                | Destination::ReplaceTrackEffect { track, replacing },
                Owner::Track(id),
                _,
            ) if track == id => Some(SlotPosition::Before(replacing)),
            (Destination::Return(target), Owner::Return(id), Section::Main) if target == id => {
                effect_position()
            }
            (Destination::ReturnOut(target), Owner::Return(id), Section::Out) if target == id => {
                effect_position()
            }
            (Destination::Main, Owner::Main, Section::Main) => effect_position(),
            (Destination::MainOut, Owner::Main, Section::Out) => effect_position(),
            (Destination::ReplaceMainEffect { replacing }, Owner::Main, _) => {
                Some(SlotPosition::Before(replacing))
            }
            (
                Destination::ReplaceReturnEffect {
                    return_track,
                    replacing,
                },
                Owner::Return(id),
                _,
            ) if return_track == id => Some(SlotPosition::Before(replacing)),
            _ => None,
        }
    }
}

impl EditorView {
    fn plugin_proposal(
        &self,
    ) -> Option<(&PluginProposal, &Arc<PluginEffectControl>, Option<&str>)> {
        if let Some(pending) = self
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .filter(|pending| !pending.control.is_cancelled())
        {
            return Some((&pending.proposal, &pending.control, None));
        }
        self.device_panel
            .failed_plugin_proposal
            .as_ref()
            .map(|failed| {
                (
                    &failed.proposal,
                    &failed.control,
                    Some(failed.error.as_str()),
                )
            })
    }

    pub(in super::super) fn proposed_plugin_pad(&self) -> Option<(hex_project::TrackId, u8)> {
        match self.plugin_proposal()?.0.destination {
            PluginEffectDestination::NewDrumPad {
                rack, receive_note, ..
            } => Some((rack, receive_note)),
            _ => None,
        }
    }

    pub(in super::super) fn proposed_plugin_track(&self) -> Option<Anchor> {
        let proposal = self.plugin_proposal()?.0;
        match proposal.destination {
            PluginEffectDestination::NewTrack { before_track, .. } => Some((
                before_track,
                TrackProposal::Device {
                    before_empty: proposal.before_empty,
                },
            )),
            _ => None,
        }
    }

    pub(in super::super) fn proposed_plugin_slot_index(
        &self,
        owner: device_panel::DevicePanelOwner,
        chain: impl ExactSizeIterator<Item = hex_project::DeviceId>,
    ) -> Option<usize> {
        self.proposed_plugin_slot_index_in_section(
            owner,
            hex_project::DeviceChainSection::Main,
            chain,
        )
    }

    pub(in super::super) fn proposed_plugin_slot_index_in_section(
        &self,
        owner: device_panel::DevicePanelOwner,
        section: hex_project::DeviceChainSection,
        mut chain: impl ExactSizeIterator<Item = hex_project::DeviceId>,
    ) -> Option<usize> {
        let (proposal, _, _) = self.plugin_proposal()?;
        let len = chain.len();
        match proposal.slot(owner, section)? {
            SlotPosition::First => Some(0),
            SlotPosition::Before(id) => {
                let is_replace = matches!(
                    proposal.destination,
                    PluginEffectDestination::ReplaceTrackEffect { .. }
                        | PluginEffectDestination::ReplaceInstrument { .. }
                        | PluginEffectDestination::ReplaceMainEffect { .. }
                        | PluginEffectDestination::ReplaceReturnEffect { .. }
                );
                match chain.position(|device| device == id) {
                    Some(index) => Some(index),
                    None if is_replace => None,
                    None => Some(len),
                }
            }
            SlotPosition::End => Some(len),
        }
    }

    pub(in super::super) fn restore_proposed_plugin_focus(&self, window: &mut Window) {
        if self
            .device_panel
            .proposed_plugin_action_focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window))
            && !self.plugin_proposal_is_visible()
        {
            self.focus.focus(window);
        }
    }

    fn plugin_proposal_is_visible(&self) -> bool {
        let Some((proposal, _, _)) = self.plugin_proposal() else {
            return false;
        };
        match proposal.destination {
            PluginEffectDestination::NewDrumPad { .. } => {
                self.audio_detail.clip_view_open
                    && self.device_panel.active
                    && self.open_pad_proposal().is_some()
            }
            PluginEffectDestination::NewTrack { .. } => match self.mode {
                EditorMode::Arrangement => true,
                EditorMode::Session => self.state.as_ref().is_some_and(|state| {
                    self.session_track_page(&state.project, self.session_grid.visible_columns)
                        .proposal_index(TrackProposal::Device {
                            before_empty: proposal.before_empty,
                        })
                        .is_some()
                }),
            },
            _ => {
                self.audio_detail.clip_view_open
                    && self.device_panel.active
                    && self
                        .state
                        .as_ref()
                        .and_then(|state| device_panel::selected_owner(self, state))
                        .is_some_and(|owner| {
                            proposal
                                .slot(owner, hex_project::DeviceChainSection::Main)
                                .is_some()
                                || (self.device_panel.out_section.open
                                    && proposal
                                        .slot(owner, hex_project::DeviceChainSection::Out)
                                        .is_some())
                        })
            }
        }
    }

    pub(in super::super) fn proposed_plugin_track_row(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .debug_selector(|| "arrangement-pending-device-track".into())
            .w_full()
            .h(px(super::super::tracks::TRACK_ROW_HEIGHT))
            .flex()
            .justify_end()
            .border_b_1()
            .border_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Border)))
            .children(
                self.proposed_plugin_surface(ProposalSurface::ArrangementTrack, cx)
                    .map(|header| header.w(px(self.track_header_width()))),
            )
    }

    pub(in super::super) fn proposed_session_track(
        &mut self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id("session-pending-device-track")
            .debug_selector(|| "session-pending-device-track".into())
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .children(self.proposed_plugin_surface(ProposalSurface::SessionTrack, cx))
    }

    pub(in super::super) fn proposed_plugin_slot_card(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(card) = self.proposed_plugin_surface(ProposalSurface::Slot, cx) else {
            return div();
        };
        card.debug_selector(|| "device-chain-loading-slot".into())
            .w(px(device_panel::PROPOSED_SLOT_WIDTH))
            .h(px(device_panel::DEVICE_FRAME_HEIGHT))
            .mr(px(device_panel::DEVICE_CHAIN_PADDING))
            .flex_shrink_0()
    }

    fn proposed_plugin_surface(
        &mut self,
        surface: ProposalSurface,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (proposal, control, error) = self.plugin_proposal()?;
        let title = hex_session::service::text::verbatim(&proposal.name);
        let failed = error.is_some();
        let detail = error.unwrap_or(proposal.loading).to_owned();
        let caption = if matches!(surface, ProposalSurface::SessionTrack) {
            if failed { "load failed" } else { "loading" }.to_owned()
        } else {
            detail.clone()
        };
        let tooltip = super::super::display_error::DisplayError::from(detail);
        let control = Arc::clone(control);
        let focus = self
            .device_panel
            .proposed_plugin_action_focus
            .get_or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone();
        let action = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if failed {
                if view
                    .device_panel
                    .failed_plugin_proposal
                    .as_ref()
                    .is_some_and(|track| Arc::ptr_eq(&track.control, &control))
                {
                    view.device_panel.failed_plugin_proposal = None;
                }
            } else if let Some(pending) = &view.device_panel.pending_plugin_effect
                && Arc::ptr_eq(&pending.control, &control)
            {
                pending.control.cancel();
            }
            view.restore_proposed_plugin_focus(window);
            cx.stop_propagation();
            cx.notify();
        };
        let key_action = action.clone();
        let (action_id, status_id) = match (surface, failed) {
            (ProposalSurface::ArrangementTrack, true) => (
                "arrangement-pending-device-dismiss",
                "arrangement-pending-device-status",
            ),
            (ProposalSurface::ArrangementTrack, false) => (
                "arrangement-pending-device-cancel",
                "arrangement-pending-device-status",
            ),
            (ProposalSurface::SessionTrack, true) => (
                "session-pending-device-dismiss",
                "session-pending-device-status",
            ),
            (ProposalSurface::SessionTrack, false) => (
                "session-pending-device-cancel",
                "session-pending-device-status",
            ),
            (ProposalSurface::Slot, true) => (
                "device-chain-loading-dismiss",
                "device-chain-loading-status",
            ),
            (ProposalSurface::Slot, false) => {
                ("device-chain-loading-cancel", "device-chain-loading-status")
            }
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let button = hex_widgets::action(
            theme::text(if failed { "dismiss" } else { "cancel" }),
            theme::action_style(active_theme),
        )
        .id(action_id)
        .debug_selector(move || action_id.into())
        .h(px(22.0))
        .px_2()
        .text_xs()
        .track_focus(&focus)
        .key_context("hex_plugin_proposal")
        .focus(move |style| {
            style
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Text)))
        })
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| action(view, window, cx)))
        .on_action(
            cx.listener(move |view, _: &ActivatePluginProposal, window, cx| {
                key_action(view, window, cx);
            }),
        );
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .when(matches!(surface, ProposalSurface::SessionTrack), |header| {
                    header.h_full().line_height(px(11.0))
                })
                .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_xs()
                        .child(div().truncate().child(theme::text(title)))
                        .child(
                            div()
                                .text_color(rgb(active_theme.color(if failed {
                                    theme::PaletteRole::Error
                                } else {
                                    theme::PaletteRole::Muted
                                })))
                                .truncate()
                                .id(status_id)
                                .debug_selector(move || status_id.into())
                                .tooltip(move |_, cx| {
                                    cx.new(|_| {
                                        super::super::display_error::ErrorTooltip(tooltip.clone())
                                    })
                                    .into()
                                })
                                .child(theme::text(caption)),
                        ),
                )
                .children([button]),
        )
    }
}
