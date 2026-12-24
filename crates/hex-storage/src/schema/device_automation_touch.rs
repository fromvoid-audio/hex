//! Schema 78 adds exact half-open native touch spans. Older schemas migrate
//! with an empty overlay and preserve the original authored curve and read
//! selection. Schema79 extends only this inventory with class-bound raw VST3
//! targets, including zero. Historical78 explicitly refuses those targets.
//! The schema77 codec still owns all other project data for those versions.
//! The native-instrument-touch schema adds only those lanes as a wrapper over
//! the exact previous codec. Historical readers never admitted native source
//! touches; the frozen 78/79 decoder continues to refuse them.
//! The extended touch schema wraps the prior format only when a lane's
//! base plus recorded steps exceeds the historical combined bound. It
//! preserves all steps and keeps the historical bound on every older layer.
//! Schema100 extracts native source effect touch rows before encoding the complete
//! prior project. The exact stored source owner may be dormant; the codec grants
//! no authority to arm or play a source without a receiver. Schema102 uses
//! that envelope over a required schema101 Ramp bank. Schema104 requires a
//! schema103 AHD release bank. Schema106 requires a schema105 ADSR bank.
//! Schema108 requires a schema107 free-running Steps bank.
//! Schema110 requires a schema109 Arrangement Steps bank.
//! Schema112 requires a schema111 Operator modulation bank.
use super::{automation_read::Selection, device_automation};
use crate::{
    ADSR_MODULATOR_SCHEMA_VERSION, AHD_RELEASE_MODULATOR_SCHEMA_VERSION,
    ARRANGEMENT_STEPS_SCHEMA_VERSION, DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION,
    EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION, NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION,
    NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION, OPERATOR_MODULATION_SCHEMA_VERSION, Project,
    RAMP_MODULATOR_SCHEMA_VERSION, SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION,
    SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION,
    SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION,
    SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION,
    SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION, SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION,
    STEPS_MODULATOR_SCHEMA_VERSION, StorageError, VST3_AUTOMATION_TOUCH_SCHEMA_VERSION,
};
use device_automation::{
    LEGACY_LANE_POINTS as MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    LEGACY_TOUCH_STEPS as MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE,
};
use hex_lattice_contract::ParameterId;
use hex_project::{
    AutomationValue, BeatTime, DeviceAutomation, DeviceAutomationTarget, DeviceAutomationTouchSpan,
    DeviceAutomationTouchStep,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

mod codec;
mod envelope;
#[cfg(test)]
mod source_effect_tests;
#[cfg(test)]
mod tests;

use codec::{Lane, Rows, native_source_effects, restore_lane};
pub(crate) use codec::{
    contains, contains_native_instrument, contains_native_source_effect, contains_vst3, decode,
    encode, mislabeled_bound_serial_leaf,
};
pub(crate) use envelope::{
    contains_extended, decode_extended, decode_native_instrument, decode_native_source_effect,
    encode_extended, encode_native_instrument, encode_native_source_effect,
    source_effect_schema_version,
};
