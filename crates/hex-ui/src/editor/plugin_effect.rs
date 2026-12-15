//! Browser intent and cancellation only. Session retains the admitted request;
//! the audio owner retains native resources through its exact terminal.
use super::*;
use hex_session::service::{
    DeviceInsertConfirmation, PluginEffectControl, PluginEffectDestination,
};
#[cfg(all(test, feature = "ui-test-support"))]
use hex_session::service::{GraphEditOperation, ResidentGraphSubmission};
use std::rc::Rc;

mod confirmation;
#[cfg(all(test, feature = "ui-test-support"))]
mod confirmation_tests;
#[cfg(feature = "ui-test-support")]
mod fixtures;
mod insertion;
mod proposal;
#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "ui-test-support"))]
use confirmation::device_confirmation_title;
#[cfg(feature = "ui-test-support")]
pub(crate) use fixtures::{fixture_catalog, fixture_view};

gpui::actions!(
    hex_plugin_proposal,
    [ActivatePluginProposal, CancelDeviceConfirmation]
);

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("enter", ActivatePluginProposal, Some("hex_plugin_proposal")),
        gpui::KeyBinding::new(
            "escape",
            CancelDeviceConfirmation,
            Some("hex_device_confirmation"),
        ),
    ]);
}

/// One unsubmitted request owned by its cancellable loading slot. The worker
/// still validates the original generation, revision, track and placement.
struct WaitingEffect {
    project: audio_admission::ProjectRevision,
    output: u64,
    request: Box<Request>,
}

pub(super) struct PendingPluginEffect {
    waiting: Option<WaitingEffect>,
    pub(super) status: String,
    pub(super) proposal: PluginProposal,
    control: Arc<PluginEffectControl>,
    pub(super) trace: Option<Rc<crate::diagnostics::PluginLoad>>,
}

pub(super) struct DeviceConfirmation {
    offer: DeviceInsertConfirmation,
    modal_focus: Option<gpui::FocusHandle>,
    action_focus: Option<[gpui::FocusHandle; 2]>,
    focused_once: bool,
    previous_focus: Option<gpui::FocusHandle>,
}

pub(super) struct DeviceConfirmationFocusRestore {
    target: gpui::FocusHandle,
    retired: Vec<gpui::FocusHandle>,
}

impl Drop for DeviceConfirmation {
    fn drop(&mut self) {
        // Closing or replacing the editor discards an unanswered choice.
        if self.offer.is_pending() {
            self.offer.cancel();
        }
    }
}

impl Drop for PendingPluginEffect {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

#[derive(Clone)]
pub(super) struct PluginProposal {
    pub(super) destination: PluginEffectDestination,
    pub(super) before: Option<hex_project::DeviceId>,
    name: String,
    loading: &'static str,
    before_empty: u64,
}

pub(super) struct FailedPluginProposal {
    proposal: PluginProposal,
    control: Arc<PluginEffectControl>,
    error: String,
}
