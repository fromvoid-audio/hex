//! Strictly isolated POSIX `dlopen`/`dlsym`/`dlclose` + Hex C ABI v1 vtable
//! wrapper (`#2992`). All `unsafe` FFI lives exclusively in this private module.
#![allow(unsafe_code)]

use crate::{BorrowedAbiPcm, BorrowedAbiResource};
use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiNoteEvent, AbiParamEvent, AbiParameterDescriptor, AbiProcessContext,
    AbiResourceDescriptor, AbiStatus, CAP_BORROWED_RESOURCES, PACKAGE_ABI_MAX_RESOURCES,
    PACKAGE_ABI_VERSION_V1, RESOURCE_LAYOUT_MONO, RESOURCE_LAYOUT_STEREO_INTERLEAVED,
    validate_pcm_output,
};
use std::ffi::{CString, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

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

struct LibraryLease {
    raw: *mut c_void,
    vtable: AbiVtableV1,
    resource_vtable: Option<AbiResourceVtableV1>,
    descriptor: AbiDescriptor,
}

// SAFETY: `LibraryLease` holds an immutable `dlopen` handle and negotiated C
// function pointers; `dlclose` runs only after every `RawInstance` holding an
// `Arc<LibraryLease>` has been destroyed on control.
unsafe impl Send for LibraryLease {}
unsafe impl Sync for LibraryLease {}

impl Drop for LibraryLease {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            if crate::is_in_realtime_callback() {
                crate::record_realtime_drop_violation();
                self.raw = std::ptr::null_mut();
                return;
            }
            // SAFETY: `self.raw` was opened by `dlopen` and all instances have dropped on control.
            unsafe {
                libc::dlclose(self.raw);
            }
            self.raw = std::ptr::null_mut();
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

/// RAII guard for a freshly `dlopen`-ed handle during module negotiation so
/// every error branch closes the library cleanly without manual `dlclose` calls.
struct DlopenGuard(*mut c_void);

impl DlopenGuard {
    fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    fn into_raw(mut self) -> *mut c_void {
        let raw = self.0;
        self.0 = std::ptr::null_mut();
        raw
    }
}

impl Drop for DlopenGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was opened by `dlopen` and ownership was not transferred.
            unsafe {
                libc::dlclose(self.0);
            }
        }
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
        let c_path =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| AbiStatus::InvalidArg)?;
        // SAFETY: Valid NUL-terminated path; eager local binding keeps symbols isolated.
        let raw = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_NOW) };
        if raw.is_null() {
            return Err(AbiStatus::InternalFault);
        }
        let handle = DlopenGuard(raw);
        let symbol = CString::new("hex_device_abi_v1_entry").map_err(|_| AbiStatus::InvalidArg)?;
        // SAFETY: `handle` is a valid dlopen handle and `symbol` is NUL-terminated.
        let sym = unsafe { libc::dlsym(handle.as_ptr(), symbol.as_ptr()) };
        if sym.is_null() {
            return Err(AbiStatus::UnsupportedAbi);
        }
        // SAFETY: Contractually matches `HexDeviceAbiEntryFn` in `hex_device_abi_v1.h`.
        let entry: EntryFn = unsafe { std::mem::transmute(sym) };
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
        let resource_vtable = if (descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0 {
            let res_symbol = CString::new("hex_device_abi_v1_resources_entry")
                .map_err(|_| AbiStatus::InvalidArg)?;
            // SAFETY: `handle` is a valid dlopen handle and `res_symbol` is NUL-terminated.
            let res_sym = unsafe { libc::dlsym(handle.as_ptr(), res_symbol.as_ptr()) };
            if res_sym.is_null() {
                return Err(AbiStatus::UnsupportedAbi);
            }
            // SAFETY: Contractually matches `HexDeviceAbiResourcesEntryFn`.
            let res_entry: ResourcesEntryFn = unsafe { std::mem::transmute(res_sym) };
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
                raw: handle.into_raw(),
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
        if index >= self.lease.descriptor.parameter_count {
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
            sample_rate,
        })
    }

    pub(crate) fn active_lease_count(&self) -> usize {
        Arc::strong_count(&self.lease)
    }
}

impl RawPackageInstance {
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
        if let Err(err) = ctx.validate() {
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
        let status = AbiStatus::from_i32(unsafe {
            f(
                self.ptr,
                &ctx,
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
    ) -> Result<(), AbiStatus> {
        if input.len() != output.len() {
            output.fill([0.0; 2]);
            return Err(AbiStatus::InvalidFrames);
        }
        if resources.len() > PACKAGE_ABI_MAX_RESOURCES as usize {
            output.fill([0.0; 2]);
            return Err(AbiStatus::InvalidArg);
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
        if let Err(err) = ctx.validate() {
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
        // SAFETY: Contiguous stereo audio slices and read-only borrowed resource views
        // are valid strictly for the duration of this call; module cannot retain pointers.
        let status = AbiStatus::from_i32(unsafe {
            f(
                self.ptr,
                &ctx,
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
            raw: std::ptr::null_mut(),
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
                raw: std::ptr::null_mut(),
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

        let lease = Arc::new(LibraryLease {
            raw: std::ptr::null_mut(),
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
            assert_eq!(instance.set_state(&[]).err(), Some(AbiStatus::InvalidState));
            assert_eq!(
                instance.get_state(&mut []).err(),
                Some(AbiStatus::InvalidState)
            );
        }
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
