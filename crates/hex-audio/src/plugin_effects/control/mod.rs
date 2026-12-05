//! Original worker custody while its unique callback is loaned through Root's
//! existing carrier. There is no public constructor, clone or worker extraction.
use super::*;
use crate::plugin_worker::{
    NativeParameterHold, NativeWorkerCapture, NativeWorkerCaptureProgress,
    NativeWorkerControllerProgress, NativeWorkerControllerQuery,
    NativeWorkerGuardedCaptureProgress, NativeWorkerGuardedEditorWriteProgress,
    NativeWorkerParameterChange, NativeWorkerStateAfterGuardedWrite,
};

use crate::prepared::NativeControlError;

fn arm_editor(
    worker: &mut NativeWorker,
    configuration: &Configuration,
    scope: std::num::NonZeroU64,
    touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
) -> Result<(hex_plugin_host::transport::EditorScope, u16), NativeControlError> {
    use crate::foreign_parameter_delivery::editor::TouchAdmission;
    use hex_plugin_host::protocol::{EditorTouchPlan, EditorTouchPlanSet};

    if touch.is_some() && configuration.dense_raw_id.is_some() {
        return Err(NativeControlError::failed(
            "vst3 editor touch needs a source without dense modulation",
        ));
    }
    let armed = match touch {
        None => worker.arm_editor_pcm_on_control(scope),
        Some(TouchAdmission::Single(touch)) => {
            worker.arm_editor_touch_on_control(EditorTouchPlan {
                scope,
                parameter: touch.parameter,
                reading: touch.reading,
                base: touch.base,
            })
        }
        Some(TouchAdmission::Group(targets)) => {
            // A reading target uses either its authored curve or the exact
            // prepared constant Base point. Neither adds a restore event.
            if targets.iter().any(|target| {
                !target.reading
                    || !configuration
                        .authored
                        .parameters()
                        .iter()
                        .any(|capability| {
                            capability.id == target.parameter
                                && capability.normalized_base_bits == target.base.to_bits()
                        })
            }) {
                return Err(NativeControlError::failed(
                    "vst3 editor group has no prepared restoration for every target",
                ));
            }
            let plan = EditorTouchPlanSet::new(scope, targets).map_err(|_| {
                NativeControlError::failed("vst3 editor group targets differ or exceed their bound")
            })?;
            worker.arm_editor_group_touch_on_control(plan)
        }
    };
    armed
        .map(|armed| (armed, worker.quantum_frames()))
        .map_err(|error| NativeControlError::failed(error.message()))
}

impl Configuration {
    fn admit_parameter_input(&self, id: u32) -> Result<(), NativeControlError> {
        if self.dense_raw_id == Some(id) {
            return Err(NativeControlError::failed(
                "vst3 parameter is owned by its dense modulation lane",
            ));
        }
        Ok(())
    }

    fn admit_parameter_hold(
        &self,
        command: &NativeParameterHold<'_>,
    ) -> Result<(), NativeControlError> {
        if let NativeParameterHold::Begin { id, .. } = command {
            self.admit_parameter_input(*id)?;
        }
        Ok(())
    }
}

pub(in super::super) struct NativeEffectControlInner {
    worker: NativeWorker,
    pub(super) configuration: Configuration,
    storage: NativeEffectStorage,
    source_metadata: EffectSourceMetadata,
    pub(super) state_authority: hex_lattice_contract::Vst3StateAuthority,
}

pub(crate) struct NativeEffectControl {
    pub(super) inner: Box<NativeEffectControlInner>,
}
mod controller;
mod effect;
mod reference;

pub(crate) use reference::NativeEffectReference;
