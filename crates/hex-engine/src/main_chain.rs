//! Borrowed zero-latency final-bus processor. Both host stages share the input
//! origin here; compensated Main processing supplies per-device stage origins.
//! Track/Return taps run before this one chain.
use crate::{Frame, NodeSignalObserver, PostNodeIdentity};
use hex_lattice::{NativeInstrumentClock, NativeRuntimeChain};

pub(crate) fn process_with_native_input_and_external(
    chain: &mut NativeRuntimeChain,
    frames: &mut [Frame],
    offset: usize,
    clock: Option<&dyn NativeInstrumentClock>,
    input: Option<crate::native_parameter_input::ProcessingRef<'_>>,
    external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    observer: &mut Option<&mut NodeSignalObserver<'_>>,
) -> Result<(), crate::Invalid> {
    let range = 0..chain.len();
    crate::native_parameter_input::process_range_with_external(
        chain,
        range,
        frames,
        crate::native_parameter_input::StageTiming::zero_latency(offset, clock),
        crate::native_parameter_input::StageIo {
            input,
            external,
            foreign: &mut hex_lattice::foreign::RefuseForeign,
            key: None,
            observer,
        },
    )
}

pub(crate) fn process(
    chain: &mut NativeRuntimeChain,
    frames: &mut [Frame],
    offset: usize,
    clock: Option<&dyn NativeInstrumentClock>,
    observer: &mut Option<&mut NodeSignalObserver<'_>>,
) -> Result<(), hex_lattice_contract::DeviceContractError> {
    process_with_foreign(
        chain,
        frames,
        offset,
        clock,
        &mut hex_lattice::foreign::RefuseForeign,
        observer,
    )
}

pub(crate) fn process_with_foreign(
    chain: &mut NativeRuntimeChain,
    frames: &mut [Frame],
    offset: usize,
    clock: Option<&dyn NativeInstrumentClock>,
    foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    observer: &mut Option<&mut NodeSignalObserver<'_>>,
) -> Result<(), hex_lattice_contract::DeviceContractError> {
    if let Some(observer) = observer.as_mut() {
        chain.process_range_tapped_with_context(
            0..chain.len(),
            frames,
            hex_lattice::StageProcessContext::new(offset, clock, clock).with_foreign(foreign),
            &mut |owner, device, kind, phase, offset, frames| {
                observer.observe_signal(
                    PostNodeIdentity::new(owner, device, kind),
                    phase,
                    offset,
                    frames,
                );
            },
        )
    } else {
        chain.process_range_with_foreign(0..chain.len(), frames, offset, clock, clock, foreign)
    }
}
