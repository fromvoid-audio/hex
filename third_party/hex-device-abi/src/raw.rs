//! Strictly isolated platform loader + Hex C ABI v1 vtable
//! wrapper (`#2992`). All `unsafe` FFI lives exclusively in this private module.
#![allow(unsafe_code)]

use crate::{BorrowedAbiPcm, BorrowedAbiResource};
use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiMidiReply, AbiMidiRequest, AbiNoteEvent, AbiParamEvent,
    AbiParameterDescriptor, AbiProcessContext, AbiResourceDescriptor, AbiStatus,
    CAP_BORROWED_RESOURCES, PACKAGE_ABI_MAX_RESOURCES, PACKAGE_ABI_VERSION_V1,
    RESOURCE_LAYOUT_MONO, RESOURCE_LAYOUT_STEREO_INTERLEAVED, validate_pcm_output,
};
use libloading::Library;
use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;

type MidiQueryFn = unsafe extern "C" fn(*const c_void, u32, u32) -> u64;
type MidiFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_void,
    &AbiMidiRequest,
    &mut AbiMidiReply,
    Option<&crate::MidiEvents>,
    Option<&mut crate::MidiEvents>,
    *const c_void,
    MidiQueryFn,
) -> i32;

struct QueryContext<'a> {
    frames: u32,
    query: Option<&'a dyn crate::MidiQuery>,
}
unsafe extern "C" fn midi_query(context: *const c_void, id: u32, offset: u32) -> u64 {
    // SAFETY: v1 modules must use the exact context provided by midi(),
    // synchronously and on this thread. The borrow ends before midi returns.
    let ctx = unsafe { &*context.cast::<QueryContext<'_>>() };
    if id == 0 {
        ctx.query
            .filter(|_| offset <= ctx.frames)
            .and_then(|q| q.beat(offset))
            .unwrap_or(u64::MAX)
    } else {
        ctx.query
            .filter(|_| offset < ctx.frames)
            .and_then(|q| q.parameter(id, offset))
            .filter(|v| v.is_finite())
            .map_or(0, |v| u64::from(v.to_bits()) + 1)
    }
}

impl RawPackageInstance {
    pub(crate) fn midi(
        &self,
        r: &AbiMidiRequest,
        call: crate::MidiCall<'_>,
    ) -> Result<AbiMidiReply, AbiStatus> {
        let dispatch = self.lease.midi.ok_or(AbiStatus::UnsupportedAbi)?;
        use hex_lattice_contract::package_abi::{MIDI_NARROW, MIDI_PREPARE};
        if (matches!(r.op, MIDI_PREPARE | MIDI_NARROW) && crate::is_in_realtime_callback())
            || (r.op == MIDI_PREPARE && r.parameter_count != self.lease.descriptor.parameter_count)
        {
            return Err(AbiStatus::InvalidArg);
        }
        let source = if let Some(source) = call.source {
            if !Arc::ptr_eq(&self.lease, &source.0.lease)
                || self.sample_rate != source.0.sample_rate
                || self.ptr == source.0.ptr
            {
                return Err(AbiStatus::InvalidArg);
            }
            source.0.ptr.cast_const()
        } else {
            std::ptr::null()
        };
        let mut reply = AbiMidiReply::default();
        let context = QueryContext {
            frames: r.frames,
            query: call.query,
        };
        // SAFETY: The negotiated symbol and both instances are leased through
        // this call. MidiCall validated direction and array extents. Only
        // midi_write permits mutation of the instance. No pointers escape.
        let status = AbiStatus::from_i32(unsafe {
            dispatch(
                self.ptr,
                source,
                r,
                &mut reply,
                call.input,
                call.output,
                std::ptr::from_ref(&context).cast(),
                midi_query,
            )
        });
        if status != AbiStatus::Ok {
            return Err(status);
        }
        if reply.count > r.output_capacity
            || reply.quiet > 1
            || reply.pending > 1
            || reply.compatible > 1
        {
            return Err(AbiStatus::InvalidOutput);
        }
        Ok(reply)
    }
}

type DescribeFn = unsafe extern "C" fn(*mut AbiDescriptor) -> i32;
type ParamDescFn = unsafe extern "C" fn(u32, *mut AbiParameterDescriptor) -> i32;
type CreateFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type DestroyFn = unsafe extern "C" fn(*mut c_void);
type SetStateFn = unsafe extern "C" fn(*mut c_void, *const u8, u32) -> i32;
type GetStateFn = unsafe extern "C" fn(*const c_void, *mut u8, u32, *mut u32) -> i32;
type ProcessFn = unsafe extern "C" fn(
    *mut c_void,
    *const AbiProcessContext,
    *const f32,
    *mut f32,
    *const AbiParamEvent,
    *const AbiNoteEvent,
) -> i32;
type EntryFn = unsafe extern "C" fn(u32, *mut AbiVtableV1) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct AbiResourceViewRaw {
    meta: AbiResourceDescriptor,
    samples: *const f32,
}

type ProcessWithResourcesFn = unsafe extern "C" fn(
    *mut c_void,
    *const AbiProcessContext,
    *const f32,
    *mut f32,
    *const AbiParamEvent,
    *const AbiNoteEvent,
    *const AbiResourceViewRaw,
    u32,
) -> i32;
type ResourcesEntryFn = unsafe extern "C" fn(u32, *mut AbiResourceVtableV1) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct AbiResourceVtableV1 {
    struct_size: u32,
    abi_version: u32,
    process_with_resources: Option<ProcessWithResourcesFn>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AbiVtableV1 {
    struct_size: u32,
    abi_version: u32,
    describe: Option<DescribeFn>,
    parameter_descriptor: Option<ParamDescFn>,
    create: Option<CreateFn>,
    destroy: Option<DestroyFn>,
    set_state: Option<SetStateFn>,
    get_state: Option<GetStateFn>,
    process: Option<ProcessFn>,
}

type PrepareFn = unsafe extern "C" fn(*mut c_void, *const f32, u32, *mut u32) -> i32;
use hex_lattice_contract::package_abi::AbiInstrumentClock;
type CheckClockFn = unsafe extern "C" fn(*const c_void, *const AbiInstrumentClock) -> i32;
type InstrumentModulationFn = unsafe extern "C" fn(
    *mut c_void,
    *const hex_lattice_contract::package_abi::AbiInstrumentModulation,
);
type InstrumentClockFn = unsafe extern "C" fn(*mut c_void, *const AbiInstrumentClock);
type EventLimitFn = unsafe extern "C" fn(*const c_void) -> u32;
type DenseFn =
    unsafe extern "C" fn(*mut c_void, *const hex_lattice_contract::package_abi::AbiDenseNotes);
type GainsFn =
    unsafe extern "C" fn(*mut c_void, *const hex_lattice_contract::package_abi::AbiGainBatch, u64);
type IdsFn =
    unsafe extern "C" fn(*mut c_void, *const hex_lattice_contract::package_abi::AbiNoteIdentities);
type VoiceStatusFn = unsafe extern "C" fn(
    *const c_void,
    *mut hex_lattice_contract::package_abi::AbiVoiceStatus,
) -> i32;
type PressureFn = unsafe extern "C" fn(
    *mut c_void,
    *const hex_lattice_contract::package_abi::AbiPressureRoute,
) -> i32;
type TuningFn = unsafe extern "C" fn(*mut c_void, *const f64) -> i32;
type AuditionFn = unsafe extern "C" fn(*mut c_void, u32, u32, u8) -> u64;
type MeterFn = unsafe extern "C" fn(
    *mut c_void,
    *mut hex_lattice_contract::package_abi::AbiDynamicsMeter,
) -> u32;
type ClockFn =
    unsafe extern "C" fn(*mut c_void, *const hex_lattice_contract::package_abi::AbiClockFrame, u32);
type FinishFn = unsafe extern "C" fn(*mut c_void, u32);
type CanCopyHistoryFn = unsafe extern "C" fn(*const c_void, *const c_void) -> u32;
type CopyHistoryFn = unsafe extern "C" fn(*mut c_void, *const c_void);
type QuietFn = unsafe extern "C" fn(*const c_void) -> u32;
struct LibraryLease {
    midi: Option<MidiFn>,
    history: Option<(CopyHistoryFn, QuietFn)>,
    instrument_modulation: Option<InstrumentModulationFn>,
    instrument_history: Option<(CanCopyHistoryFn, CopyHistoryFn)>,
    prepare: Option<PrepareFn>,
    clock: Option<ClockFn>,
    instrument_clock: Option<(CheckClockFn, InstrumentClockFn)>,
    dense: Option<(EventLimitFn, DenseFn)>,
    gains: Option<GainsFn>,
    identities: Option<(IdsFn, VoiceStatusFn)>,
    pressure: Option<PressureFn>,
    tuning: Option<TuningFn>,
    audition: Option<AuditionFn>,
    meter: Option<MeterFn>,
    finish: Option<FinishFn>,
    library: Option<Library>,
    vtable: AbiVtableV1,
    resource_vtable: Option<AbiResourceVtableV1>,
    descriptor: AbiDescriptor,
}

impl Drop for LibraryLease {
    fn drop(&mut self) {
        if crate::is_in_realtime_callback()
            && let Some(library) = self.library.take()
        {
            // A lifecycle violation must never invoke library finalizers on audio.
            crate::record_realtime_drop_violation();
            std::mem::forget(library);
        }
    }
}

#[derive(Clone)]
pub(crate) struct RawPackageModule {
    lease: Arc<LibraryLease>,
}

pub(crate) struct RawPackageInstance {
    lease: Arc<LibraryLease>,
    ptr: *mut c_void,
    pending_flags: u32,
    sample_rate: u32,
}

// SAFETY: Instance access is serialized via `&mut self`.
unsafe impl Send for RawPackageInstance {}

impl Drop for RawPackageInstance {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if crate::is_in_realtime_callback() {
                crate::record_realtime_drop_violation();
                self.ptr = std::ptr::null_mut();
                return;
            }
            if let Some(destroy) = self.lease.vtable.destroy {
                // SAFETY: `self.ptr` was created by `vtable.create` while `self.lease` keeps the module mapped.
                unsafe {
                    destroy(self.ptr);
                }
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// Only the admitted snapshot is opened. Do not search the working directory
/// or PATH for dependencies of a Windows package. Unix retains eager local binding.
fn open_library(path: &Path) -> Result<Library, AbiStatus> {
    #[cfg(unix)]
    {
        use libloading::os::unix::{Library as Native, RTLD_LOCAL, RTLD_NOW};
        // SAFETY: The caller has admitted this native module for in-process execution.
        unsafe { Native::open(Some(path), RTLD_LOCAL | RTLD_NOW) }
            .map(Into::into)
            .map_err(|_| AbiStatus::InternalFault)
    }
    #[cfg(windows)]
    {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library as Native,
        };
        let path = std::fs::canonicalize(path).map_err(|_| AbiStatus::InvalidArg)?;
        // SAFETY: Same admission as Unix. Use an absolute path and constrain dependency lookup.
        unsafe {
            Native::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map(Into::into)
        .map_err(|_| AbiStatus::InternalFault)
    }
}

/// C-compatible extension. Pass a pointer derived from the entire struct
/// so opted-in modules can access the key after checking the advertised size.
#[repr(C)]
struct SidechainContext {
    base: AbiProcessContext,
    key_stereo: *const f32,
}

impl SidechainContext {
    fn new(
        mut base: AbiProcessContext,
        capabilities: u64,
        key: Option<&[[f32; 2]]>,
    ) -> Result<Self, AbiStatus> {
        if capabilities & hex_lattice_contract::package_abi::CAP_STEREO_SIDECHAIN != 0 {
            base.struct_size = std::mem::size_of::<Self>() as u32;
        } else if key.is_some() {
            return Err(AbiStatus::UnsupportedAbi);
        }
        let mut key_stereo = std::ptr::null();
        if let Some(samples) = key {
            if samples.len() != base.frames as usize {
                return Err(AbiStatus::InvalidFrames);
            }
            if samples.iter().flatten().any(|sample| !sample.is_finite()) {
                return Err(AbiStatus::InvalidArg);
            }
            key_stereo = samples.as_ptr().cast();
        }
        Ok(Self { base, key_stereo })
    }
}

/// Validate input PCM finiteness and event offsets/ordering/finiteness before
/// crossing the C ABI boundary.
fn validate_process_inputs(
    frames: u32,
    input: &[[f32; 2]],
    param_events: &[AbiParamEvent],
    note_events: &[AbiNoteEvent],
) -> Result<(), AbiStatus> {
    for &[l, r] in input {
        if !l.is_finite() || !r.is_finite() {
            return Err(AbiStatus::InvalidArg);
        }
    }
    let mut prev_param_offset = 0u32;
    for (idx, event) in param_events.iter().enumerate() {
        if event.sample_offset >= frames
            || (idx > 0 && event.sample_offset < prev_param_offset)
            || event.parameter_id == 0
            || !event.value.is_finite()
            || event.reserved != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        prev_param_offset = event.sample_offset;
    }
    let mut prev_note_offset = 0u32;
    for (idx, event) in note_events.iter().enumerate() {
        event.validate(frames)?;
        if idx > 0 && event.sample_offset < prev_note_offset {
            return Err(AbiStatus::InvalidArg);
        }
        prev_note_offset = event.sample_offset;
    }
    Ok(())
}

impl RawPackageModule {
    pub(crate) fn load(path: &Path) -> Result<Self, AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let handle = open_library(path)?;
        // SAFETY: The named v1 symbol has the C header's EntryFn signature.
        // The negotiated table is retained alongside this library in the lease.
        let entry = unsafe { handle.get::<EntryFn>(b"hex_device_abi_v1_entry\0") }
            .map_err(|_| AbiStatus::UnsupportedAbi)?;
        let expected_vtable_size = std::mem::size_of::<AbiVtableV1>() as u32;
        let mut vtable = AbiVtableV1 {
            struct_size: expected_vtable_size,
            abi_version: 0,
            describe: None,
            parameter_descriptor: None,
            create: None,
            destroy: None,
            set_state: None,
            get_state: None,
            process: None,
        };
        // SAFETY: `vtable` carries its exact `struct_size`.
        let status = AbiStatus::from_i32(unsafe { entry(PACKAGE_ABI_VERSION_V1, &mut vtable) });
        if status != AbiStatus::Ok {
            return Err(status);
        }
        if vtable.struct_size != expected_vtable_size {
            return Err(AbiStatus::SizeMismatch);
        }
        if vtable.abi_version != PACKAGE_ABI_VERSION_V1
            || vtable.describe.is_none()
            || vtable.parameter_descriptor.is_none()
            || vtable.create.is_none()
            || vtable.destroy.is_none()
            || vtable.set_state.is_none()
            || vtable.get_state.is_none()
            || vtable.process.is_none()
        {
            return Err(AbiStatus::UnsupportedAbi);
        }
        let mut descriptor = AbiDescriptor {
            struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
            magic: 0,
            abi_version: 0,
            device_kind: 0,
            state_version: 0,
            ui_version: 0,
            package_major: 0,
            package_minor: 0,
            package_patch: 0,
            reserved0: 0,
            capabilities: 0,
            reported_latency_frames: 0,
            tail_frames: 0,
            parameter_count: 0,
            max_state_bytes: 0,
            type_id_len: 0,
            reserved1: 0,
            type_id: [0u8; 128],
        };
        let describe_fn = vtable.describe.ok_or(AbiStatus::UnsupportedAbi)?;
        // SAFETY: `describe_fn` is non-null and `descriptor` is initialized.
        let desc_status = AbiStatus::from_i32(unsafe { describe_fn(&mut descriptor) });
        if desc_status != AbiStatus::Ok {
            return Err(desc_status);
        }
        descriptor.validate()?;
        let midi = if descriptor.device_kind
            == hex_lattice_contract::package_abi::DEVICE_KIND_MIDI_PROCESSOR
        {
            // SAFETY: The MIDI kind requires this exact v1 entry signature.
            // Retain the symbol with its library for all created instances.
            Some(unsafe {
                *handle
                    .get::<MidiFn>(b"hex_device_abi_v1_midi\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let instrument_modulation = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_MODULATION
            != 0
        {
            // SAFETY: Negotiation requires this signature. The module lease
            // keeps the function loaded for the instance lifetime.
            Some(unsafe {
                *handle
                    .get::<InstrumentModulationFn>(b"hex_device_abi_v1_instrument_modulation\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let instrument_history = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_HISTORY
            != 0
        {
            // SAFETY: Both signatures are required by the negotiated v1 bit.
            // The module lease outlives every instance and function pointer.
            Some(unsafe {
                (
                    *handle
                        .get::<CanCopyHistoryFn>(b"hex_device_abi_v1_can_copy_history\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                    *handle
                        .get::<CopyHistoryFn>(b"hex_device_abi_v1_copy_history\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                )
            })
        } else {
            None
        };
        let history = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_PROCESS_HISTORY
            != 0
        {
            // SAFETY: Negotiation requires both exact v1 signatures. The lease
            // keeps the library loaded until all instances have retired.
            Some(unsafe {
                (
                    *handle
                        .get::<CopyHistoryFn>(b"hex_device_abi_v1_copy_history\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                    *handle
                        .get::<QuietFn>(b"hex_device_abi_v1_is_quiet\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                )
            })
        } else {
            None
        };
        let finish =
            if descriptor.capabilities & hex_lattice_contract::package_abi::CAP_FINISH_BLOCK != 0 {
                // SAFETY: Required v1 signature. The lease retains the library.
                Some(unsafe {
                    *handle
                        .get::<FinishFn>(b"hex_device_abi_v1_finish_block\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?
                })
            } else {
                None
            };
        let instrument_clock = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_CLOCK
            != 0
        {
            // SAFETY: v1 instrument clocks require both signatures. The lease retains the library.
            Some(unsafe {
                (
                    *handle
                        .get::<CheckClockFn>(b"hex_device_abi_v1_check_clock\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                    *handle
                        .get::<InstrumentClockFn>(b"hex_device_abi_v1_instrument_clock\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                )
            })
        } else {
            None
        };
        let dense =
            if descriptor.capabilities & hex_lattice_contract::package_abi::CAP_DENSE_NOTES != 0 {
                // SAFETY: Negotiation requires both signatures. The lease retains the module.
                Some(unsafe {
                    (
                        *handle
                            .get::<EventLimitFn>(b"hex_device_abi_v1_event_limit\0")
                            .map_err(|_| AbiStatus::UnsupportedAbi)?,
                        *handle
                            .get::<DenseFn>(b"hex_device_abi_v1_dense_notes\0")
                            .map_err(|_| AbiStatus::UnsupportedAbi)?,
                    )
                })
            } else {
                None
            };
        let gains = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_OCCURRENCE_GAINS
            != 0
        {
            // SAFETY: Negotiation requires this signature. The lease retains the module.
            Some(unsafe {
                *handle
                    .get::<GainsFn>(b"hex_device_abi_v1_occurrence_gains\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let identities = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_VOICE_IDENTITIES
            != 0
        {
            // SAFETY: Negotiation requires both signatures. The module lease
            // keeps the exports loaded for the instance lifetime.
            Some(unsafe {
                (
                    *handle
                        .get::<IdsFn>(b"hex_device_abi_v1_note_identities\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                    *handle
                        .get::<VoiceStatusFn>(b"hex_device_abi_v1_voice_status\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?,
                )
            })
        } else {
            None
        };
        let pressure = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_PRESSURE
            != 0
        {
            // SAFETY: Negotiation requires this signature. The module lease
            // keeps the function loaded for the instance lifetime.
            Some(unsafe {
                *handle
                    .get::<PressureFn>(b"hex_device_abi_v1_prepare_pressure\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let tuning = if descriptor.capabilities
            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_TUNING
            != 0
        {
            // SAFETY: v1 tuning requires this signature. The lease retains the library.
            Some(unsafe {
                *handle
                    .get::<TuningFn>(b"hex_device_abi_v1_tuning\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let audition =
            if descriptor.capabilities & hex_lattice_contract::package_abi::CAP_AUDITION != 0 {
                // SAFETY: v1 audition requires this exact symbol and C signature.
                Some(unsafe {
                    *handle
                        .get::<AuditionFn>(b"hex_device_abi_v1_audition\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?
                })
            } else {
                None
            };
        let meter =
            if descriptor.capabilities & hex_lattice_contract::package_abi::CAP_DYNAMICS_METER != 0
            {
                // SAFETY: v1 metering requires this exact symbol and C signature.
                Some(unsafe {
                    *handle
                        .get::<MeterFn>(b"hex_device_abi_v1_take_dynamics_meter\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?
                })
            } else {
                None
            };
        let clock =
            if descriptor.capabilities & hex_lattice_contract::package_abi::CAP_EFFECT_CLOCK != 0 {
                // SAFETY: Negotiation requires this exact symbol and signature.
                Some(unsafe {
                    *handle
                        .get::<ClockFn>(b"hex_device_abi_v1_clock\0")
                        .map_err(|_| AbiStatus::UnsupportedAbi)?
                })
            } else {
                None
            };
        let prepare = if descriptor.capabilities
            & (hex_lattice_contract::package_abi::CAP_EFFECT_PREPARE
                | hex_lattice_contract::package_abi::CAP_INSTRUMENT_PREPARE)
            != 0
        {
            // SAFETY: Negotiation requires this exact v1 symbol and signature.
            Some(unsafe {
                *handle
                    .get::<PrepareFn>(b"hex_device_abi_v1_prepare\0")
                    .map_err(|_| AbiStatus::UnsupportedAbi)?
            })
        } else {
            None
        };
        let resource_vtable = if (descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0 {
            // SAFETY: The optional symbol has the v1 resource entry signature.
            let res_entry =
                unsafe { handle.get::<ResourcesEntryFn>(b"hex_device_abi_v1_resources_entry\0") }
                    .map_err(|_| AbiStatus::UnsupportedAbi)?;
            let expected_rv_size = std::mem::size_of::<AbiResourceVtableV1>() as u32;
            let mut rv = AbiResourceVtableV1 {
                struct_size: expected_rv_size,
                abi_version: 0,
                process_with_resources: None,
            };
            // SAFETY: `rv` carries its exact `struct_size`.
            let rstatus =
                AbiStatus::from_i32(unsafe { res_entry(PACKAGE_ABI_VERSION_V1, &mut rv) });
            if rstatus != AbiStatus::Ok {
                return Err(rstatus);
            }
            if rv.struct_size != expected_rv_size {
                return Err(AbiStatus::SizeMismatch);
            }
            if rv.abi_version != PACKAGE_ABI_VERSION_V1 || rv.process_with_resources.is_none() {
                return Err(AbiStatus::UnsupportedAbi);
            }
            Some(rv)
        } else {
            None
        };
        Ok(Self {
            lease: Arc::new(LibraryLease {
                library: Some(handle),
                midi,
                history,
                instrument_modulation,
                instrument_history,
                finish,
                clock,
                instrument_clock,
                dense,
                gains,
                identities,
                pressure,
                tuning,
                audition,
                meter,
                prepare,
                vtable,
                resource_vtable,
                descriptor,
            }),
        })
    }

    pub(crate) fn descriptor(&self) -> AbiDescriptor {
        self.lease.descriptor
    }

    pub(crate) fn parameter_descriptor(
        &self,
        index: u32,
    ) -> Result<AbiParameterDescriptor, AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        use hex_lattice_contract::package_abi::{CAP_TYPED_PARAMETERS, CHOICE_QUERY};
        let parameter = if index & CHOICE_QUERY != 0
            && self.lease.descriptor.capabilities & CAP_TYPED_PARAMETERS != 0
            && index & 255 < 64
        {
            (index & !CHOICE_QUERY) >> 8
        } else {
            index
        };
        if parameter >= self.lease.descriptor.parameter_count {
            return Err(AbiStatus::InvalidArg);
        }
        let mut out = AbiParameterDescriptor {
            struct_size: std::mem::size_of::<AbiParameterDescriptor>() as u32,
            id: 0,
            min: 0.0,
            max: 0.0,
            default_value: 0.0,
            flags: 0,
            name_len: 0,
            reserved: 0,
            name: [0u8; 64],
        };
        let f = self
            .lease
            .vtable
            .parameter_descriptor
            .ok_or(AbiStatus::UnsupportedAbi)?;
        // SAFETY: `out` is valid mutable descriptor storage.
        let status = AbiStatus::from_i32(unsafe { f(index, &mut out) });
        if status != AbiStatus::Ok {
            return Err(status);
        }
        out.validate()?;
        Ok(out)
    }

    pub(crate) fn create_instance(
        &self,
        sample_rate: u32,
    ) -> Result<RawPackageInstance, AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        if !hex_lattice_contract::is_supported_package_abi_sample_rate(sample_rate) {
            return Err(AbiStatus::InvalidRate);
        }
        let create = self.lease.vtable.create.ok_or(AbiStatus::UnsupportedAbi)?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `ptr` is valid out-parameter storage.
        let status = AbiStatus::from_i32(unsafe { create(sample_rate, &mut ptr) });
        if status != AbiStatus::Ok || ptr.is_null() {
            return Err(if status == AbiStatus::Ok {
                AbiStatus::AllocationFailed
            } else {
                status
            });
        }
        Ok(RawPackageInstance {
            lease: Arc::clone(&self.lease),
            ptr,
            pending_flags: 0,
            sample_rate,
        })
    }

    pub(crate) fn active_lease_count(&self) -> usize {
        Arc::strong_count(&self.lease)
    }
}

impl RawPackageInstance {
    pub(crate) fn check_clock(&self, clock: &AbiInstrumentClock) -> bool {
        let Some((check, _)) = self.lease.instrument_clock else {
            return false;
        };
        if clock.frames as usize >= clock.beats.len() || clock.transport > 2 {
            return false;
        }
        // SAFETY: the module borrows the live instance and initialized timing
        // read-only for a synchronous preflight. Neither pointer escapes.
        AbiStatus::from_i32(unsafe { check(self.ptr, clock) }) == AbiStatus::Ok
    }

    pub(crate) fn instrument_modulation(
        &mut self,
        mask: &hex_lattice_contract::package_abi::AbiInstrumentModulation,
    ) {
        if let Some(send) = self.lease.instrument_modulation {
            // SAFETY: Unique live instance and initialized fixed-size mask.
            // The negotiated export borrows the mask only for this call.
            unsafe { send(self.ptr, mask) };
        }
    }

    pub(crate) fn instrument_clock(&mut self, clock: &AbiInstrumentClock) {
        if let Some((_, send)) = self.lease.instrument_clock
            && (clock.frames as usize) < clock.beats.len()
            && clock.transport <= 2
        {
            // SAFETY: unique live instance and bounded initialized timing
            // borrowed for this call only. The module must copy it.
            unsafe { send(self.ptr, clock) };
        }
    }

    pub(crate) fn event_limit(&self) -> usize {
        let Some((limit, _)) = self.lease.dense else {
            return hex_lattice_contract::package_abi::PACKAGE_ABI_MAX_NOTE_EVENTS as usize;
        };
        // SAFETY: Negotiated read-only query on the live prepared instance.
        unsafe { limit(self.ptr) as usize }
    }
    pub(crate) fn dense_notes(&mut self, notes: &hex_lattice_contract::package_abi::AbiDenseNotes) {
        if let Some((_, send)) = self.lease.dense {
            // SAFETY: Exclusive live instance. The fixed initialized extension
            // is borrowed synchronously, with no transfer of host ownership.
            unsafe { send(self.ptr, notes) };
        }
    }
    pub(crate) fn occurrence_gains(
        &mut self,
        batch: &hex_lattice_contract::package_abi::AbiGainBatch,
        offset: u64,
    ) {
        if let Some(send) = self.lease.gains {
            // SAFETY: The negotiated export borrows the initialized batch only
            // during this synchronous call on the uniquely owned live instance.
            unsafe { send(self.ptr, batch, offset) };
        }
    }
    pub(crate) fn note_identities(
        &mut self,
        ids: &hex_lattice_contract::package_abi::AbiNoteIdentities,
    ) {
        if let Some((send, _)) = self.lease.identities {
            // SAFETY: Unique live instance, initialized array borrowed only
            // during this synchronous call. The module must copy the IDs.
            unsafe { send(self.ptr, ids) };
        }
    }

    pub(crate) fn voice_status(
        &self,
    ) -> Result<hex_lattice_contract::package_abi::AbiVoiceStatus, AbiStatus> {
        let (_, read) = self.lease.identities.ok_or(AbiStatus::UnsupportedAbi)?;
        let mut status = hex_lattice_contract::package_abi::AbiVoiceStatus::empty();
        // SAFETY: The negotiated read-only call borrows this live instance
        // and a fixed initialized output for the call only.
        let result = AbiStatus::from_i32(unsafe { read(self.ptr, &mut status) });
        if result != AbiStatus::Ok {
            return Err(result);
        }
        status.active()?;
        Ok(status)
    }

    pub(crate) fn prepare_pressure(
        &mut self,
        route: &hex_lattice_contract::package_abi::AbiPressureRoute,
    ) -> Result<(), AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let call = self.lease.pressure.ok_or(AbiStatus::UnsupportedAbi)?;
        if route.source == 0
            || !(-1.0..=1.0).contains(&route.amount)
            || route.range.iter().any(|v| !(-1.0..=1.0).contains(v))
        {
            return Err(AbiStatus::InvalidArg);
        }
        // SAFETY: Exclusive live instance and initialized fixed-size route.
        // Control lends the route just for this synchronous call.
        match AbiStatus::from_i32(unsafe { call(self.ptr, route) }) {
            AbiStatus::Ok => Ok(()),
            error => Err(error),
        }
    }

    pub(crate) fn prepare_tuning(&mut self, hz: &[f64; 128]) -> Result<(), AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let call = self.lease.tuning.ok_or(AbiStatus::UnsupportedAbi)?;
        if hz.iter().any(|f| !f.is_finite() || *f <= 0.) {
            return Err(AbiStatus::InvalidArg);
        }
        // SAFETY: Control owns the live instance and lends exactly 128
        // initialized doubles for this synchronous call.
        match AbiStatus::from_i32(unsafe { call(self.ptr, hz.as_ptr()) }) {
            AbiStatus::Ok => Ok(()),
            error => Err(error),
        }
    }

    pub(crate) fn prepare_parameters(&mut self, values: &[f32]) -> Result<[u32; 2], AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let prepare = self.lease.prepare.ok_or(AbiStatus::UnsupportedAbi)?;
        let query = values.is_empty()
            && self.lease.descriptor.capabilities
                & hex_lattice_contract::package_abi::CAP_RESOURCE_TAIL
                != 0;
        if (!query && values.len() != self.lease.descriptor.parameter_count as usize)
            || values.iter().any(|v| !v.is_finite())
        {
            return Err(AbiStatus::InvalidArg);
        }
        let descriptor = &self.lease.descriptor;
        let reports_tail =
            descriptor.capabilities & hex_lattice_contract::package_abi::CAP_PREPARED_TAIL != 0;
        let mut timing = [0, u32::MAX];
        // SAFETY: Control owns the live instance and lends the declared values
        // and two writable u32s for this call. Legacy modules write only the first.
        let status = AbiStatus::from_i32(unsafe {
            prepare(
                self.ptr,
                values.as_ptr(),
                values.len() as u32,
                timing.as_mut_ptr(),
            )
        });
        if status != AbiStatus::Ok {
            return Err(status);
        }
        if !reports_tail {
            timing[1] = descriptor.tail_frames;
        } else if timing[1] == u32::MAX || timing[1] > descriptor.tail_frames {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(timing)
    }

    pub(crate) fn audition(
        &self,
        op: hex_lattice_contract::package_abi::AuditionOp,
        index: u32,
        lane: u8,
    ) -> Option<u64> {
        let call = self.lease.audition?;
        // SAFETY: the live lease owns this synchronous symbol and instance.
        // Shared borrows only dispatch read-only queries. Mutating operations
        // are private to the exclusive public wrapper below.
        Some(unsafe { call(self.ptr, op as u32, index, lane) })
    }

    pub(crate) fn take_dynamics_meter(
        &mut self,
    ) -> Option<hex_lattice_contract::package_abi::AbiDynamicsMeter> {
        let take = self.lease.meter?;
        let mut reading = hex_lattice_contract::package_abi::AbiDynamicsMeter::default();
        // SAFETY: the live lease owns the symbol and instance. The exclusive
        // output borrow lasts only for this synchronous, non-retaining call.
        let present = unsafe { take(self.ptr, &mut reading) };
        (present == 1 && reading.is_valid()).then_some(reading)
    }

    pub(crate) fn send_clock(
        &mut self,
        frames: &[hex_lattice_contract::package_abi::AbiClockFrame],
    ) {
        if let Some(clock) = self.lease.clock
            && frames.len() <= hex_lattice_contract::package_abi::PACKAGE_ABI_MAX_FRAMES as usize
        {
            // SAFETY: Unique live instance and bounded initialized frames loaned
            // only for this call. The module must copy, never retain the pointer.
            unsafe { clock(self.ptr, frames.as_ptr(), frames.len() as u32) };
        }
    }

    pub(crate) fn finish_block(&mut self, commit: bool) -> bool {
        if let Some(finish) = self.lease.finish {
            // SAFETY: Unique live instance. This synchronous callback retains no borrow.
            unsafe { finish(self.ptr, u32::from(commit)) };
            return true;
        }
        false
    }

    pub(crate) fn can_copy_history(&self, source: &Self) -> bool {
        if self.sample_rate != source.sample_rate || !Arc::ptr_eq(&self.lease, &source.lease) {
            return false;
        }
        if let Some((check, _)) = self.lease.instrument_history {
            // SAFETY: Both live instances belong to this module. The check is
            // read-only and neither pointer escapes the synchronous call.
            return unsafe { check(self.ptr, source.ptr) == 1 };
        }
        self.lease.history.is_some()
    }

    pub(crate) fn copy_history(&mut self, source: &Self) {
        if self.can_copy_history(source)
            && let Some(copy) = self
                .lease
                .history
                .map(|pair| pair.0)
                .or_else(|| self.lease.instrument_history.map(|pair| pair.1))
        {
            // SAFETY: Same loaded module and rate, exclusive destination and
            // live, distinct source. No pointers escape the synchronous call.
            unsafe { copy(self.ptr, source.ptr) };
            self.pending_flags = source.pending_flags;
        }
    }

    pub(crate) fn is_quiet(&self) -> Option<bool> {
        self.lease.history.map(|(_, quiet)| {
            // SAFETY: A live instance borrowed for one read-only callback.
            unsafe { quiet(self.ptr) != 0 }
        })
    }

    pub(crate) fn prepare_resources(
        &mut self,
        resources: &[BorrowedAbiResource<'_>],
    ) -> Result<(), AbiStatus> {
        use hex_lattice_contract::package_abi::{CAP_RESOURCE_PREPARE, PROCESS_PREPARE_RESOURCES};
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        if self.lease.descriptor.capabilities & CAP_RESOURCE_PREPARE == 0 || self.pending_flags != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        self.pending_flags = PROCESS_PREPARE_RESOURCES;
        let result =
            self.process_with_resources(&[[0.; 2]], &mut [[0.; 2]], &[], &[], resources, None);
        // Input validation may have returned before consuming the flag.
        self.pending_flags = 0;
        result
    }

    pub(crate) fn queue_history(&mut self, flag: u32) {
        use hex_lattice_contract::package_abi::{
            CAP_INSTRUMENT_RESET, CAP_PROCESS_HISTORY, PROCESS_RESET,
        };
        let caps = self.lease.descriptor.capabilities;
        if caps & CAP_PROCESS_HISTORY != 0
            || (flag == PROCESS_RESET && caps & CAP_INSTRUMENT_RESET != 0)
        {
            if flag == PROCESS_RESET {
                self.pending_flags = 0;
            }
            self.pending_flags |= flag;
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) fn set_state(&mut self, bytes: &[u8]) -> Result<(), AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let f = self
            .lease
            .vtable
            .set_state
            .ok_or(AbiStatus::UnsupportedAbi)?;
        let len = u32::try_from(bytes.len()).map_err(|_| AbiStatus::InvalidState)?;
        if len > self.lease.descriptor.max_state_bytes {
            return Err(AbiStatus::InvalidState);
        }
        let ptr = if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        // SAFETY: `self.ptr` is live and `bytes` is borrowed for the duration of the call
        // (or null when empty).
        let status = AbiStatus::from_i32(unsafe { f(self.ptr, ptr, len) });
        if status == AbiStatus::Ok {
            Ok(())
        } else {
            Err(status)
        }
    }

    pub(crate) fn get_state(&self, out: &mut [u8]) -> Result<usize, AbiStatus> {
        if crate::is_in_realtime_callback() {
            return Err(AbiStatus::InvalidState);
        }
        let f = self
            .lease
            .vtable
            .get_state
            .ok_or(AbiStatus::UnsupportedAbi)?;
        let bounded_cap = out
            .len()
            .min(self.lease.descriptor.max_state_bytes as usize);
        let cap = u32::try_from(bounded_cap).map_err(|_| AbiStatus::InvalidArg)?;
        let mut written = 0u32;
        let ptr = if out.is_empty() {
            std::ptr::null_mut()
        } else {
            out.as_mut_ptr()
        };
        // SAFETY: `self.ptr` is live and `out[..bounded_cap]` is mutably borrowed for the call
        // (or null when empty).
        let status = AbiStatus::from_i32(unsafe { f(self.ptr, ptr, cap, &mut written) });
        if status != AbiStatus::Ok {
            return Err(status);
        }
        if written > self.lease.descriptor.max_state_bytes || (written as usize) > out.len() {
            return Err(AbiStatus::InvalidState);
        }
        Ok(written as usize)
    }

    pub(crate) fn process(
        &mut self,
        input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        param_events: &[AbiParamEvent],
        note_events: &[AbiNoteEvent],
        key: Option<&[[f32; 2]]>,
    ) -> Result<(), AbiStatus> {
        if input.len() != output.len() {
            output.fill([0.0; 2]);
            return Err(AbiStatus::InvalidFrames);
        }
        let ctx = AbiProcessContext::new(
            self.sample_rate,
            match u32::try_from(output.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidFrames);
                }
            },
            match u32::try_from(param_events.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidArg);
                }
            },
            match u32::try_from(note_events.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidArg);
                }
            },
        );
        if let Err(err) = ctx.validate_for_capabilities(self.lease.descriptor.capabilities) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        if let Err(err) = validate_process_inputs(ctx.frames, input, param_events, note_events) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        let Some(f) = self.lease.vtable.process else {
            output.fill([0.0; 2]);
            return Err(AbiStatus::UnsupportedAbi);
        };
        let p_ptr = if param_events.is_empty() {
            std::ptr::null()
        } else {
            param_events.as_ptr()
        };
        let n_ptr = if note_events.is_empty() {
            std::ptr::null()
        } else {
            note_events.as_ptr()
        };
        // SAFETY: Contiguous stereo slices of length `ctx.frames`, borrowed for the call only.
        let mut ctx = ctx;
        ctx.flags = std::mem::take(&mut self.pending_flags);
        let ctx = SidechainContext::new(ctx, self.lease.descriptor.capabilities, key)
            .inspect_err(|_| output.fill([0.; 2]))?;
        // SAFETY: ctx has a C-compatible prefix and its borrowed key, if any,
        // stays alive alongside the validated stereo buffers for this call.
        let status = AbiStatus::from_i32(unsafe {
            f(
                self.ptr,
                std::ptr::from_ref(&ctx).cast(),
                input.as_ptr().cast::<f32>(),
                output.as_mut_ptr().cast::<f32>(),
                p_ptr,
                n_ptr,
            )
        });
        if status != AbiStatus::Ok {
            output.fill([0.0; 2]);
            return Err(status);
        }
        if let Err(err) = validate_pcm_output(output) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn process_with_resources(
        &mut self,
        input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        param_events: &[AbiParamEvent],
        note_events: &[AbiNoteEvent],
        resources: &[BorrowedAbiResource<'_>],
        key: Option<&[[f32; 2]]>,
    ) -> Result<(), AbiStatus> {
        if input.len() != output.len() {
            output.fill([0.0; 2]);
            return Err(AbiStatus::InvalidFrames);
        }
        if resources.len() > PACKAGE_ABI_MAX_RESOURCES as usize {
            output.fill([0.0; 2]);
            return Err(AbiStatus::InvalidArg);
        }
        let mut ctx = AbiProcessContext::new(
            self.sample_rate,
            match u32::try_from(output.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidFrames);
                }
            },
            match u32::try_from(param_events.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidArg);
                }
            },
            match u32::try_from(note_events.len()) {
                Ok(n) => n,
                Err(_) => {
                    output.fill([0.0; 2]);
                    return Err(AbiStatus::InvalidArg);
                }
            },
        );
        ctx.flags = self.pending_flags;
        if let Err(err) = ctx.validate_for_capabilities(self.lease.descriptor.capabilities) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        if let Err(err) = validate_process_inputs(ctx.frames, input, param_events, note_events) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        let Some(f) = self
            .lease
            .resource_vtable
            .and_then(|rv| rv.process_with_resources)
        else {
            output.fill([0.0; 2]);
            return Err(AbiStatus::UnsupportedAbi);
        };
        let mut raw_views = [AbiResourceViewRaw {
            meta: AbiResourceDescriptor::empty(),
            samples: std::ptr::null(),
        }; PACKAGE_ABI_MAX_RESOURCES as usize];
        for (dst, src) in raw_views.iter_mut().zip(resources.iter()) {
            if let Err(err) = src.meta.validate() {
                output.fill([0.0; 2]);
                return Err(err);
            }
            let (ptr, expected_layout, actual_frames) = match src.pcm {
                BorrowedAbiPcm::Mono(slice) => (
                    if slice.is_empty() {
                        std::ptr::null()
                    } else {
                        slice.as_ptr()
                    },
                    RESOURCE_LAYOUT_MONO,
                    slice.len(),
                ),
                BorrowedAbiPcm::Stereo(slice) => (
                    if slice.is_empty() {
                        std::ptr::null()
                    } else {
                        slice.as_ptr().cast::<f32>()
                    },
                    RESOURCE_LAYOUT_STEREO_INTERLEAVED,
                    slice.len(),
                ),
            };
            if src.meta.channel_layout != expected_layout
                || u64::try_from(actual_frames).ok() != Some(src.meta.frame_count)
            {
                output.fill([0.0; 2]);
                return Err(AbiStatus::InvalidArg);
            }
            *dst = AbiResourceViewRaw {
                meta: src.meta,
                samples: ptr,
            };
        }
        let p_ptr = if param_events.is_empty() {
            std::ptr::null()
        } else {
            param_events.as_ptr()
        };
        let n_ptr = if note_events.is_empty() {
            std::ptr::null()
        } else {
            note_events.as_ptr()
        };
        let r_ptr = if resources.is_empty() {
            std::ptr::null()
        } else {
            raw_views.as_ptr()
        };
        self.pending_flags = 0;
        let ctx = SidechainContext::new(ctx, self.lease.descriptor.capabilities, key)
            .inspect_err(|_| output.fill([0.; 2]))?;
        // SAFETY: ctx has a C-compatible prefix and its borrowed key, if any,
        // stays alive alongside the validated stereo buffers for this call.
        let status = AbiStatus::from_i32(unsafe {
            f(
                self.ptr,
                std::ptr::from_ref(&ctx).cast(),
                input.as_ptr().cast::<f32>(),
                output.as_mut_ptr().cast::<f32>(),
                p_ptr,
                n_ptr,
                r_ptr,
                resources.len() as u32,
            )
        });
        if status != AbiStatus::Ok {
            output.fill([0.0; 2]);
            return Err(status);
        }
        if let Err(err) = validate_pcm_output(output) {
            output.fill([0.0; 2]);
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::package_abi::{
        NOTE_EVENT_ALL_NOTES_OFF, NOTE_EVENT_CC, NOTE_EVENT_CC_TIMBRE, NOTE_EVENT_CHANNEL_WIDE,
        NOTE_EVENT_ON, NOTE_EVENT_PITCH_BEND, NOTE_EVENT_PRESSURE,
    };

    #[test]
    fn validate_process_inputs_rejects_nonfinite_pcm_and_malformed_events() {
        let valid_pcm = [[0.25_f32, -0.25_f32]; 8];
        let valid_param = AbiParamEvent {
            sample_offset: 3,
            parameter_id: 1,
            value: 0.5,
            reserved: 0,
        };
        let valid_note = AbiNoteEvent {
            sample_offset: 2,
            kind: NOTE_EVENT_ON,
            note: 60,
            channel: 0,
            reserved0: 0,
            velocity: 0.8,
            detune_cents: 0.0,
            reserved1: 0,
        };
        let expressive_events = [
            valid_note,
            AbiNoteEvent {
                sample_offset: 3,
                kind: NOTE_EVENT_PITCH_BEND,
                note: NOTE_EVENT_CHANNEL_WIDE,
                channel: 0,
                reserved0: 0,
                velocity: 0.0,
                detune_cents: 100.0,
                reserved1: 0,
            },
            AbiNoteEvent {
                sample_offset: 4,
                kind: NOTE_EVENT_PRESSURE,
                note: NOTE_EVENT_CHANNEL_WIDE,
                channel: 0,
                reserved0: 0,
                velocity: 0.6,
                detune_cents: 0.0,
                reserved1: 0,
            },
            AbiNoteEvent {
                sample_offset: 5,
                kind: NOTE_EVENT_CC,
                note: NOTE_EVENT_CC_TIMBRE,
                channel: 60,
                reserved0: 0,
                velocity: 0.5,
                detune_cents: 0.0,
                reserved1: 0,
            },
            AbiNoteEvent {
                sample_offset: 6,
                kind: NOTE_EVENT_ALL_NOTES_OFF,
                note: NOTE_EVENT_CHANNEL_WIDE,
                channel: 0,
                reserved0: 0,
                velocity: 0.0,
                detune_cents: 0.0,
                reserved1: 0,
            },
        ];
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &[valid_param], &expressive_events),
            Ok(())
        );

        let mut nan_pcm = valid_pcm;
        nan_pcm[4][1] = f32::NAN;
        assert_eq!(
            validate_process_inputs(8, &nan_pcm, &[], &[]),
            Err(AbiStatus::InvalidArg)
        );

        let mut oob_param = valid_param;
        oob_param.sample_offset = 8;
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &[oob_param], &[]),
            Err(AbiStatus::InvalidArg)
        );

        let mut nonfinite_param = valid_param;
        nonfinite_param.value = f32::INFINITY;
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &[nonfinite_param], &[]),
            Err(AbiStatus::InvalidArg)
        );

        let unordered_params = [
            AbiParamEvent {
                sample_offset: 5,
                ..valid_param
            },
            AbiParamEvent {
                sample_offset: 2,
                ..valid_param
            },
        ];
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &unordered_params, &[]),
            Err(AbiStatus::InvalidArg)
        );

        let mut bad_note = valid_note;
        bad_note.note = 128;
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &[], &[bad_note]),
            Err(AbiStatus::InvalidArg)
        );

        let mut nan_vel_note = valid_note;
        nan_vel_note.velocity = f32::NAN;
        assert_eq!(
            validate_process_inputs(8, &valid_pcm, &[], &[nan_vel_note]),
            Err(AbiStatus::InvalidArg)
        );
    }

    #[test]
    fn realtime_drop_guard_blocks_destroy_on_audio_thread_and_allows_control_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DESTROY_CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn test_destroy(_ptr: *mut c_void) {
            DESTROY_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        let dummy_lease = Arc::new(LibraryLease {
            library: None,
            vtable: AbiVtableV1 {
                struct_size: std::mem::size_of::<AbiVtableV1>() as u32,
                abi_version: PACKAGE_ABI_VERSION_V1,
                describe: None,
                parameter_descriptor: None,
                create: None,
                destroy: Some(test_destroy),
                set_state: None,
                get_state: None,
                process: None,
            },
            resource_vtable: None,
            midi: None,
            history: None,
            instrument_modulation: None,
            instrument_history: None,
            finish: None,
            clock: None,
            instrument_clock: None,
            dense: None,
            gains: None,
            identities: None,
            pressure: None,
            tuning: None,
            audition: None,
            meter: None,
            prepare: None,
            descriptor: AbiDescriptor {
                struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
                magic: 0,
                abi_version: PACKAGE_ABI_VERSION_V1,
                device_kind: 0,
                state_version: 0,
                ui_version: 0,
                package_major: 0,
                package_minor: 0,
                package_patch: 0,
                reserved0: 0,
                capabilities: 0,
                reported_latency_frames: 0,
                tail_frames: 0,
                parameter_count: 0,
                max_state_bytes: 0,
                type_id_len: 0,
                reserved1: 0,
                type_id: [0; 128],
            },
        });

        let mut sentinel = 1u8;
        let sentinel_ptr = std::ptr::addr_of_mut!(sentinel).cast::<c_void>();

        let before_violations = crate::realtime_drop_violations();
        let before_destroys = DESTROY_CALLS.load(Ordering::SeqCst);
        {
            let _rt = hex_lattice_contract::enter_realtime_callback();
            assert!(crate::is_in_realtime_callback());
            let rt_instance = RawPackageInstance {
                lease: Arc::clone(&dummy_lease),
                ptr: sentinel_ptr,
                pending_flags: 0,
                sample_rate: 48_000,
            };
            drop(rt_instance);
        }
        assert!(!crate::is_in_realtime_callback());
        assert_eq!(crate::realtime_drop_violations(), before_violations + 1);
        assert_eq!(
            DESTROY_CALLS.load(Ordering::SeqCst),
            before_destroys,
            "RT drop must not invoke C destroy on the audio thread"
        );

        let control_instance = RawPackageInstance {
            lease: dummy_lease,
            ptr: sentinel_ptr,
            pending_flags: 0,
            sample_rate: 48_000,
        };
        drop(control_instance);
        assert_eq!(crate::realtime_drop_violations(), before_violations + 1);
        assert_eq!(
            DESTROY_CALLS.load(Ordering::SeqCst),
            before_destroys + 1,
            "control-thread drop must invoke C destroy normally"
        );
    }

    #[test]
    fn realtime_callback_refuses_module_load_and_instance_creation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CREATE_CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn test_create(_sample_rate: u32, _out_ptr: *mut *mut c_void) -> i32 {
            CREATE_CALLS.fetch_add(1, Ordering::SeqCst);
            AbiStatus::Ok as i32
        }

        let module = RawPackageModule {
            lease: Arc::new(LibraryLease {
                library: None,
                vtable: AbiVtableV1 {
                    struct_size: std::mem::size_of::<AbiVtableV1>() as u32,
                    abi_version: PACKAGE_ABI_VERSION_V1,
                    describe: None,
                    parameter_descriptor: None,
                    create: Some(test_create),
                    destroy: None,
                    set_state: None,
                    get_state: None,
                    process: None,
                },
                resource_vtable: None,
                midi: None,
                history: None,
                instrument_modulation: None,
                instrument_history: None,
                finish: None,
                clock: None,
                instrument_clock: None,
                dense: None,
                gains: None,
                identities: None,
                pressure: None,
                tuning: None,
                audition: None,
                meter: None,
                prepare: None,
                descriptor: AbiDescriptor {
                    struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
                    magic: 0,
                    abi_version: PACKAGE_ABI_VERSION_V1,
                    device_kind: 0,
                    state_version: 0,
                    ui_version: 0,
                    package_major: 0,
                    package_minor: 0,
                    package_patch: 0,
                    reserved0: 0,
                    capabilities: 0,
                    reported_latency_frames: 0,
                    tail_frames: 0,
                    parameter_count: 0,
                    max_state_bytes: 0,
                    type_id_len: 0,
                    reserved1: 0,
                    type_id: [0; 128],
                },
            }),
        };

        let before_creates = CREATE_CALLS.load(Ordering::SeqCst);
        {
            let _rt = hex_lattice_contract::enter_realtime_callback();
            assert_eq!(
                RawPackageModule::load(Path::new("/nonexistent/should_not_dlopen.dylib")).err(),
                Some(AbiStatus::InvalidState),
                "load() must fail closed inside an RT callback without calling dlopen"
            );
            assert_eq!(
                module.create_instance(48_000).err(),
                Some(AbiStatus::InvalidState),
                "create_instance() must fail closed inside an RT callback without calling FFI create"
            );
        }
        assert_eq!(CREATE_CALLS.load(Ordering::SeqCst), before_creates);
    }

    #[test]
    fn realtime_callback_refuses_descriptor_and_state_and_empty_slices_pass_null() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static PARAM_DESC_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SET_STATE_CALLS: AtomicUsize = AtomicUsize::new(0);
        static GET_STATE_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SET_STATE_GOT_NULL: AtomicBool = AtomicBool::new(false);
        static GET_STATE_GOT_NULL: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn test_param_desc(
            _index: u32,
            _out: *mut AbiParameterDescriptor,
        ) -> i32 {
            PARAM_DESC_CALLS.fetch_add(1, Ordering::SeqCst);
            AbiStatus::Ok as i32
        }
        unsafe extern "C" fn test_set_state(_inst: *mut c_void, bytes: *const u8, len: u32) -> i32 {
            SET_STATE_CALLS.fetch_add(1, Ordering::SeqCst);
            if len == 0 && bytes.is_null() {
                SET_STATE_GOT_NULL.store(true, Ordering::SeqCst);
            }
            AbiStatus::Ok as i32
        }
        unsafe extern "C" fn test_get_state(
            _inst: *const c_void,
            out: *mut u8,
            cap: u32,
            written: *mut u32,
        ) -> i32 {
            GET_STATE_CALLS.fetch_add(1, Ordering::SeqCst);
            if cap == 0 && out.is_null() {
                GET_STATE_GOT_NULL.store(true, Ordering::SeqCst);
            }
            // SAFETY: `written` is valid non-null out-parameter from `get_state`.
            unsafe { *written = 0 };
            AbiStatus::Ok as i32
        }
        unsafe extern "C" fn test_destroy(_inst: *mut c_void) {}

        extern "C" fn test_tuning(_instance: *mut c_void, _hz: *const f64) -> i32 {
            AbiStatus::Ok as i32
        }
        let lease = Arc::new(LibraryLease {
            library: None,
            vtable: AbiVtableV1 {
                struct_size: std::mem::size_of::<AbiVtableV1>() as u32,
                abi_version: PACKAGE_ABI_VERSION_V1,
                describe: None,
                parameter_descriptor: Some(test_param_desc),
                create: None,
                destroy: Some(test_destroy),
                set_state: Some(test_set_state),
                get_state: Some(test_get_state),
                process: None,
            },
            resource_vtable: None,
            midi: None,
            history: None,
            instrument_modulation: None,
            instrument_history: None,
            finish: None,
            clock: None,
            instrument_clock: None,
            dense: None,
            gains: None,
            identities: None,
            pressure: None,
            tuning: Some(test_tuning),
            audition: None,
            meter: None,
            prepare: None,
            descriptor: AbiDescriptor {
                struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
                magic: 0,
                abi_version: PACKAGE_ABI_VERSION_V1,
                device_kind: 0,
                state_version: 0,
                ui_version: 0,
                package_major: 0,
                package_minor: 0,
                package_patch: 0,
                reserved0: 0,
                capabilities: 0,
                reported_latency_frames: 0,
                tail_frames: 0,
                parameter_count: 1,
                max_state_bytes: 64,
                type_id_len: 0,
                reserved1: 0,
                type_id: [0; 128],
            },
        });
        let module = RawPackageModule {
            lease: Arc::clone(&lease),
        };
        let mut instance = RawPackageInstance {
            lease,
            ptr: std::ptr::dangling_mut::<c_void>(),
            pending_flags: 0,
            sample_rate: 48_000,
        };

        let before_desc = PARAM_DESC_CALLS.load(Ordering::SeqCst);
        let before_set = SET_STATE_CALLS.load(Ordering::SeqCst);
        let before_get = GET_STATE_CALLS.load(Ordering::SeqCst);
        {
            let _rt = hex_lattice_contract::enter_realtime_callback();
            assert_eq!(
                module.parameter_descriptor(0).err(),
                Some(AbiStatus::InvalidState)
            );
            assert_eq!(
                instance.prepare_resources(&[]),
                Err(AbiStatus::InvalidState)
            );
            assert_eq!(
                instance.prepare_tuning(&[440.; 128]),
                Err(AbiStatus::InvalidState)
            );
            assert_eq!(instance.set_state(&[]).err(), Some(AbiStatus::InvalidState));
            assert_eq!(
                instance.get_state(&mut []).err(),
                Some(AbiStatus::InvalidState)
            );
        }
        for invalid in [0., -1., f64::NAN, f64::INFINITY] {
            let mut hz = [440.; 128];
            hz[127] = invalid;
            assert_eq!(instance.prepare_tuning(&hz), Err(AbiStatus::InvalidArg));
        }
        assert_eq!(instance.prepare_tuning(&[440.; 128]), Ok(()));
        assert_eq!(PARAM_DESC_CALLS.load(Ordering::SeqCst), before_desc);
        assert_eq!(SET_STATE_CALLS.load(Ordering::SeqCst), before_set);
        assert_eq!(GET_STATE_CALLS.load(Ordering::SeqCst), before_get);

        SET_STATE_GOT_NULL.store(false, Ordering::SeqCst);
        GET_STATE_GOT_NULL.store(false, Ordering::SeqCst);
        assert_eq!(instance.set_state(&[]), Ok(()));
        assert_eq!(instance.get_state(&mut []), Ok(0));
        assert!(
            SET_STATE_GOT_NULL.load(Ordering::SeqCst),
            "empty set_state slice must pass null pointer"
        );
        assert!(
            GET_STATE_GOT_NULL.load(Ordering::SeqCst),
            "empty get_state slice must pass null pointer"
        );
    }
}
