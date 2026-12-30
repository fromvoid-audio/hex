//! Keep a validated graph edit private until the callback installs its exact graph.
use super::*;

mod attempt;
mod classify;
mod detached_history;
mod group_history;
mod hosted_batch_history;
mod hosted_effect_history;
mod hosted_effect_reorder;
mod hosted_instrument_move;
mod hosted_replacement_history;
mod main_history;
mod move_history;
mod native_effect_history;
mod pending;
mod resident_session;
mod stopped_power;
mod verified_session;

#[cfg(test)]
mod tests;

pub use attempt::{DeviceInsertConfirmation, GraphEditOperation, VerifiedGraphEditAttempt};
use attempt::{
    HostedSources, Prepared, Receipt, Resident, ResidentEditFence, StagedChange,
    StagedResidentChange, VerifiedState, device_edit_preparation_deadline,
};
pub(in crate::service) use attempt::{Operation, Pending, Progress};
pub use classify::recording_effect_operation;
pub(in crate::service) use classify::{
    BrowserEdit, BrowserEditRequest, graph_edit_operation, is_tempo_edit,
    resident_graph_edit_operation, running_main_power_on, running_return_power_on,
    running_return_power_target, should_stage_resident_graph_edit, stages_main_power_off,
    stopped_hosted_power, submit_browser_edit_with_originals,
};
use classify::{
    catalog_graph_edit_operation, hosted_membership_operation, staged_resident_operation,
};
use pending::insert_receipt;
pub(in crate::service) use resident_session::ResidentDeviceInsertRequest;
pub(in crate::service) use verified_session::VerifiedGraphEditRequest;
