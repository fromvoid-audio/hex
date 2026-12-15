//! Module side of the existing v1 C resource entry. This independently
//! compiled fixture is outside the Hex workspace. Only the current call may
//! turn the host's variable-length PCM into a slice. No pointer enters Synth.
use super::*;
use hex_lattice::{DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView};
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};

#[repr(C)]
pub struct Source {
    meta: AbiResourceDescriptor,
    samples: *const f32,
}

impl Source {
    pub(super) fn view(&self) -> Option<DeviceResourceView<'_>> {
        let meta = &self.meta;
        meta.validate().ok()?;
        let n = usize::try_from(meta.frame_count).ok()?;
        if n > hex_devices::wavetable::MAX_TOTAL_FRAMES
            || self.samples.is_null()
            || !self.samples.is_aligned()
        {
            return None;
        }
        // SAFETY: Only the C resource entry supplies Source. The v1 host
        // validates layout and extent against one immutable allocation and
        // keeps it alive through this call. n is bounded above, stereo uses
        // contiguous pairs with the alignment of f32, and the slice lifetime
        // cannot exceed the borrow of this view.
        let pcm = unsafe {
            match meta.channel_layout {
                RESOURCE_LAYOUT_MONO => {
                    DeviceResourcePcm::Mono(std::slice::from_raw_parts(self.samples, n))
                }
                RESOURCE_LAYOUT_STEREO_INTERLEAVED => {
                    DeviceResourcePcm::Stereo(std::slice::from_raw_parts(self.samples.cast(), n))
                }
                _ => return None,
            }
        };
        Some(DeviceResourceView {
            slot: DeviceAssetSlot::new(meta.slot).ok()?,
            identity: DeviceResourceIdentity {
                asset: DeviceAssetKey::new(meta.asset_id).ok()?,
                content: meta.content_sha256,
                derivation_version: meta.derivation_version,
                derivation: meta.derivation_sha256,
            },
            sample_rate: meta.sample_rate,
            pcm,
        })
    }
}

// The ABI requests a release ceiling before lending PCM. Check the same
// release and steal bound against the loaded factory during admission.
pub(super) fn tail_frames(authored: &WavetableState, rate: u32) -> u32 {
    ((f64::from(authored.release_seconds) * f64::from(rate)).round() as u32)
        .max(((rate + 500) / 1000).max(1))
}

pub(super) fn bind(s: &mut Synth, resources: &dyn DeviceResources) -> bool {
    let Synth::Unbound(authored, rate, live) = s else {
        return false;
    };
    let Some(view) = resources.get(0) else {
        return resources.is_empty();
    };
    let binding = DeviceAssetReference {
        slot: view.slot,
        asset: view.identity.asset,
    };
    let Ok(state) = (WavetableState {
        slot: Some(view.slot),
        ..*authored
    })
    .to_native_with_asset(binding) else {
        return false;
    };
    let d = &hex_devices::wavetable::WAVETABLE_DEFINITION;
    let mut tail = 0;
    let Some(next) = voices(d, &state, *rate, resources, live, &mut tail) else {
        return false;
    };
    if tail != tail_frames(authored, *rate) {
        return false;
    }
    *s = next;
    true
}
