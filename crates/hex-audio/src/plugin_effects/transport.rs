//! The exact copied endpoint retained by an original native effect. Only an
//! explicitly armed effect owns the additional dense queue and staging memory.
use super::*;
use crate::plugin_worker::NativeWorkerStorage;
use hex_plugin_host::{
    native::{PreparedStorage, Quiescent},
    transport::{
        AcceptedEditorQuantum, ConstructorStorage, DenseEffectCallback, DenseParameterLane,
        EffectSegment, ParameterPoint,
    },
};

pub(super) struct EffectPcmSegment<'a, F> {
    pub(super) offset: usize,
    pub(super) input: &'a [[f32; 2]],
    pub(super) sidechain: Option<&'a [[f32; 2]]>,
    pub(super) events: &'a [MidiEvent],
    pub(super) parameters: &'a [ParameterPoint],
    pub(super) frames: &'a mut [[f32; 2]],
    pub(super) timing: SegmentTiming<F>,
    pub(super) origins: EffectSegmentOrigins<'a>,
    pub(super) lane: Option<DenseParameterLane<'a>>,
    pub(super) output_events: &'a mut hex_plugin_host::transport::Events,
}

pub(super) enum EffectTransport {
    Ordinary(Callback),
    Dense(DenseEffectCallback),
}

impl EffectTransport {
    pub(super) fn reserve_observed_parameter_input(
        &self,
        source: &hex_plugin_host::transport::ParameterInputSource,
    ) -> Option<hex_plugin_host::transport::ParameterInputFence<'_>> {
        match self {
            Self::Ordinary(callback) => {
                callback.reserve_observed_parameter_input_on_callback(source)
            }
            Self::Dense(callback) => callback.reserve_observed_parameter_input_on_callback(source),
        }
    }

    pub(super) fn matches_worker(&self, worker: &NativeWorker) -> bool {
        match self {
            Self::Ordinary(callback) => worker.owns_callback(callback),
            Self::Dense(callback) => worker.owns_dense_effect_callback(callback),
        }
    }

    pub(super) fn storage_on_control(&self, worker: &NativeWorker) -> Option<ConstructorStorage> {
        match self {
            Self::Ordinary(callback) => worker.transport_storage_on_control(callback),
            Self::Dense(callback) => worker.dense_effect_transport_storage_on_control(callback),
        }
    }

    pub(super) fn source_storage_on_control(
        &self,
        worker: &NativeWorker,
    ) -> Option<PreparedStorage> {
        match self {
            Self::Ordinary(callback) => worker.retained_source_storage_on_control(callback),
            Self::Dense(callback) => {
                worker.retained_dense_effect_source_storage_on_control(callback)
            }
        }
    }

    pub(super) fn worker_storage_on_control(
        &self,
        worker: &NativeWorker,
    ) -> Option<NativeWorkerStorage> {
        match self {
            Self::Ordinary(callback) => worker.constructor_storage_on_control(callback),
            Self::Dense(callback) => worker.constructor_dense_effect_storage_on_control(callback),
        }
    }

    pub(super) fn into_quiescent_on_control(
        self,
        worker: NativeWorker,
    ) -> Result<Quiescent, NativeWorkerStartFailure> {
        match self {
            Self::Ordinary(callback) => worker.into_quiescent_on_control(callback),
            Self::Dense(callback) => worker.into_quiescent_dense_effect_on_control(callback),
        }
    }

    pub(super) fn begin_physical_callback(&mut self, frames: usize) -> Result<(), Fault> {
        match self {
            Self::Ordinary(callback) => callback.begin_physical_callback(frames),
            Self::Dense(callback) => callback.begin_physical_callback(frames),
        }
    }

    pub(super) fn stage_effect_pcm_segment<F: FnMut(usize) -> Option<ProcessTiming>>(
        &mut self,
        segment: EffectPcmSegment<'_, F>,
    ) -> Result<Option<(usize, usize)>, Fault> {
        let EffectPcmSegment {
            offset,
            input,
            sidechain,
            events,
            parameters,
            frames,
            timing,
            origins,
            lane,
            output_events,
        } = segment;
        match self {
            Self::Ordinary(callback) if lane.is_none() => callback
                .stage_effect_pcm_and_events_segment(
                    EffectSegment {
                        frame_offset: offset,
                        input,
                        sidechain,
                        events,
                        parameters,
                        output: frames,
                        timing,
                        origins,
                    },
                    output_events,
                ),
            Self::Ordinary(callback) => {
                callback.reject(Fault::InvalidParameters);
                frames.fill([0.0; 2]);
                Err(Fault::InvalidParameters)
            }
            Self::Dense(callback) => callback.stage_effect_pcm_and_events_segment(
                EffectSegment {
                    frame_offset: offset,
                    input,
                    sidechain,
                    events,
                    parameters,
                    output: frames,
                    timing,
                    origins,
                },
                lane,
                output_events,
            ),
        }
    }

    pub(super) fn finish_with_publish_timestamp(
        &mut self,
        accepted: bool,
        published_at_ns: Option<u64>,
    ) -> Result<(), Fault> {
        match self {
            Self::Ordinary(callback) => {
                callback.finish_with_publish_timestamp(accepted, published_at_ns)
            }
            Self::Dense(callback) => {
                callback.finish_with_publish_timestamp(accepted, published_at_ns)
            }
        }
    }

    pub(super) fn end_staging_at_rendered_prefix(&mut self, frame: usize) {
        match self {
            Self::Ordinary(callback) => callback.end_staging_at_rendered_prefix(frame),
            Self::Dense(callback) => callback.end_staging_at_rendered_prefix(frame),
        }
    }

    pub(super) fn take_accepted_editor_quantum(&mut self) -> Option<AcceptedEditorQuantum> {
        match self {
            Self::Ordinary(callback) => callback.take_accepted_editor_quantum(),
            Self::Dense(callback) => callback.take_accepted_editor_quantum(),
        }
    }

    pub(super) fn take_accepted_manual_parameter(&mut self) -> Option<AcceptedManualParameter> {
        match self {
            Self::Ordinary(callback) => callback.take_accepted_manual_parameter(),
            Self::Dense(callback) => callback.take_accepted_manual_parameter(),
        }
    }

    pub(super) fn reject(&mut self, fault: Fault) {
        match self {
            Self::Ordinary(callback) => callback.reject(fault),
            Self::Dense(callback) => callback.reject(fault),
        }
    }

    pub(super) fn revoke_for_stop(&mut self) {
        match self {
            Self::Ordinary(callback) => callback.revoke_for_stop(),
            Self::Dense(callback) => callback.revoke_for_stop(),
        }
    }

    #[cfg(any(test, feature = "allocation-probe"))]
    pub(super) fn fault(&self) -> Option<Fault> {
        match self {
            Self::Ordinary(callback) => callback.fault(),
            Self::Dense(callback) => callback.fault(),
        }
    }

    pub(super) fn is_revoked(&self) -> bool {
        match self {
            Self::Ordinary(callback) => callback.is_revoked(),
            Self::Dense(callback) => callback.is_revoked(),
        }
    }

    pub(super) fn has_complete_staged_callback(&self) -> bool {
        match self {
            Self::Ordinary(callback) => callback.has_complete_staged_callback(),
            Self::Dense(callback) => callback.has_complete_staged_callback(),
        }
    }

    pub(super) fn dispatched_blocks_on_control(&self) -> u64 {
        match self {
            Self::Ordinary(callback) => callback.dispatched_blocks_on_control(),
            Self::Dense(callback) => callback.dispatched_blocks_on_control(),
        }
    }

    #[cfg(feature = "allocation-probe")]
    pub(super) fn committed_position_for_test(&self) -> u64 {
        match self {
            Self::Ordinary(callback) => callback.committed_position_for_test(),
            Self::Dense(callback) => callback.committed_position_for_test(),
        }
    }

    crate::include_vst3_sdk_tests! {
        pub(super) fn pending_requests_for_test(&self) -> usize {
            match self {
                Self::Ordinary(callback) => callback.pending_requests_for_test(),
                Self::Dense(callback) => callback.pending_requests_for_test(),
            }
        }
    }
}
