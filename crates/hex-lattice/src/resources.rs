//! Borrowed native-device resources; ownership and admission stay with the host.
//!
//! Each inventory belongs to one exact prepared configuration, including its original sample rate,
//! channel layout, content and derivation identity. Reusing an authored slot in a later
//! configuration does not rebind an outgoing voice. The host must retain that voice's actual
//! original inventory until retirement; an equal digest, asset key or borrowed view cannot
//! establish source custody. Control validates PCM and numeric bounds; callback queries must be
//! bounded and free of allocation, blocking, I/O and owning-handle mutation.
use crate::TuningTable;
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetSlot, DeviceContractError, MAX_DEVICE_ASSET_REFERENCES,
    NativeDeviceState,
};

/// Host-verified content and derivation identity. Values alone confer no lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceResourceIdentity {
    pub asset: DeviceAssetKey,
    pub content: [u8; 32],
    pub derivation_version: u32,
    pub derivation: [u8; 32],
}
/// Supported layouts are explicit; mono expansion never creates an owning buffer.
#[derive(Clone, Copy, Debug)]
pub enum DeviceResourcePcm<'a> {
    Mono(&'a [f32]),
    Stereo(&'a [[f32; 2]]),
}
impl DeviceResourcePcm<'_> {
    pub fn frames(self) -> usize {
        match self {
            Self::Mono(pcm) => pcm.len(),
            Self::Stereo(pcm) => pcm.len(),
        }
    }
    pub fn frame(self, index: usize) -> Option<[f32; 2]> {
        match self {
            Self::Mono(pcm) => pcm.get(index).map(|&sample| [sample; 2]),
            Self::Stereo(pcm) => pcm.get(index).copied(),
        }
    }
    /// Returns `true` iff every sample is finite (not `NaN` or `±Inf`).
    ///
    /// Uses a chunked bitwise IEEE-754 exponent scan (exact for all `f32` bit
    /// patterns including subnormals, and immune to FTZ/DAZ).
    #[inline]
    pub fn finite(self) -> bool {
        match self {
            Self::Mono(pcm) => all_finite_f32(pcm),
            Self::Stereo(pcm) => all_finite_f32(pcm.as_flattened()),
        }
    }
}

#[inline]
fn all_finite_f32(samples: &[f32]) -> bool {
    const EXP_MASK: u32 = 0x7F80_0000;
    const EXP_LSB: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;
    // For any IEEE-754 f32 bit pattern `b`, `(b & EXP_MASK).wrapping_add(EXP_LSB)`
    // sets bit 31 (`SIGN_BIT`) iff all 8 exponent bits are 1 (NaN or ±Inf).
    // Accumulating across 16 independent lanes (4×128-bit SIMD vectors) keeps
    // the inner loop branchless, comparison-free, and immune to FTZ/DAZ.
    let mut chunks = samples.chunks_exact(512);
    for chunk in &mut chunks {
        let mut acc = [0_u32; 16];
        for stripe in chunk.chunks_exact(16) {
            for (dst, &sample) in acc.iter_mut().zip(stripe) {
                *dst |= (sample.to_bits() & EXP_MASK).wrapping_add(EXP_LSB);
            }
        }
        let mut combined = 0_u32;
        for lane in acc {
            combined |= lane;
        }
        if (combined & SIGN_BIT) != 0 {
            return false;
        }
    }
    let mut rem_chunks = chunks.remainder().chunks_exact(16);
    let mut rem_acc = [0_u32; 16];
    for stripe in &mut rem_chunks {
        for (dst, &sample) in rem_acc.iter_mut().zip(stripe) {
            *dst |= (sample.to_bits() & EXP_MASK).wrapping_add(EXP_LSB);
        }
    }
    let mut combined = 0_u32;
    for lane in rem_acc {
        combined |= lane;
    }
    for &sample in rem_chunks.remainder() {
        combined |= (sample.to_bits() & EXP_MASK).wrapping_add(EXP_LSB);
    }
    (combined & SIGN_BIT) == 0
}
/// Immutable original-rate samples borrowed only while the corresponding host root lives.
#[derive(Clone, Copy, Debug)]
pub struct DeviceResourceView<'a> {
    pub slot: DeviceAssetSlot,
    pub identity: DeviceResourceIdentity,
    pub sample_rate: u32,
    pub pcm: DeviceResourcePcm<'a>,
}
/// Inventory for one prepared device configuration, not the entire graph's slot namespace.
/// Implementations return a stable ordered inventory for the lifetime of its retained root.
/// Carried voices must borrow their actual source configuration's inventory, even
/// when a target device reuses the same authored slot numbers.
/// Queries must be bounded, allocation-free and free of I/O, waits and control locks.
/// The host retains/charges exact immutable owners before exposing this interface;
/// it must never use an identity or a borrowed view as a substitute for that proof.
pub trait DeviceResources: Sync {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>>;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Returns `true` only when the host has already verified that every PCM
    /// sample in the immutable resident buffer at `index` is finite. Defaults
    /// to `false` so unverified or test inventories always run a full scan.
    fn is_verified_finite(&self, _index: usize) -> bool {
        false
    }
    fn slot(&self, slot: DeviceAssetSlot) -> Option<DeviceResourceView<'_>> {
        // The fixed contract cap also bounds queries from direct provider callers.
        (0..self.len().min(MAX_DEVICE_ASSET_REFERENCES))
            .filter_map(|index| self.get(index))
            .find(|view| view.slot == slot)
    }
}
/// Direct borrowed inventory for control fixtures and already retained host scopes.
/// It neither owns PCM nor grants engine resource admission.
pub struct BorrowedDeviceResources<'a>(pub &'a [DeviceResourceView<'a>]);
impl DeviceResources for BorrowedDeviceResources<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
        self.0.get(index).copied()
    }
}
pub static EMPTY_DEVICE_RESOURCES: BorrowedDeviceResources<'static> = BorrowedDeviceResources(&[]);

/// One current preparation boundary. Never construct or validate this on callback.
/// Tuning is already validated; resource PCM verification occurs on control under
/// the host's existing work/cancellation/memory limits before root publication.
pub struct DevicePreparationContext<'a> {
    pub sample_rate: u32,
    pub tuning: &'a TuningTable,
    pub resources: &'a dyn DeviceResources,
}
impl DevicePreparationContext<'_> {
    /// Control-only complete slot/type/bounds/finite-PCM check. This is not a
    /// cryptographic identity verification, reservation or runtime admission.
    pub fn validate_for(&self, state: &NativeDeviceState) -> Result<(), DeviceContractError> {
        if self.sample_rate == 0 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if self.resources.len() > MAX_DEVICE_ASSET_REFERENCES
            || self.resources.len() != state.asset_references().len()
        {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        for (index, reference) in state.asset_references().iter().enumerate() {
            let view = self
                .resources
                .get(index)
                .ok_or(DeviceContractError::AssetResourcesUnavailable)?;
            if view.slot != reference.slot
                || view.identity.asset != reference.asset
                || view.sample_rate == 0
                || view.identity.derivation_version == 0
                || view.pcm.frames() == 0
                || !view.pcm.finite()
            {
                return Err(DeviceContractError::AssetResourcesUnavailable);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_resource_pcm_finite_matches_ieee754_across_chunks_and_remainders() {
        let finite_extremes = [
            0.0_f32,
            -0.0_f32,
            f32::from_bits(0x0000_0001), // smallest positive subnormal
            f32::from_bits(0x8000_0001), // smallest negative subnormal
            f32::from_bits(0x007F_FFFF), // largest subnormal
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            f32::MAX,
            f32::MIN,
            1.0,
            -1.0,
        ];
        let mut mono = vec![0.25_f32; 73];
        for (i, &val) in finite_extremes.iter().enumerate() {
            mono[i] = val;
            mono[32 + i] = val;
        }
        assert!(DeviceResourcePcm::Mono(&mono).finite());

        let non_finite_values = [
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::from_bits(0x7F80_0001), // signaling NaN
            f32::from_bits(0xFFFF_FFFF), // negative payload NaN
        ];
        for bad in non_finite_values {
            for pos in [0, 1, 3, 4, 15, 31, 32, 33, 63, 64, 72] {
                let mut mutated = mono.clone();
                mutated[pos] = bad;
                assert!(
                    !DeviceResourcePcm::Mono(&mutated).finite(),
                    "mono failed to reject {bad:?} at index {pos}"
                );
            }
        }

        let stereo = vec![[0.5_f32, -0.5_f32]; 37];
        assert!(DeviceResourcePcm::Stereo(&stereo).finite());
        for bad in non_finite_values {
            for frame in [0, 1, 15, 16, 31, 32, 36] {
                for ch in [0, 1] {
                    let mut mutated = stereo.clone();
                    mutated[frame][ch] = bad;
                    assert!(
                        !DeviceResourcePcm::Stereo(&mutated).finite(),
                        "stereo failed to reject {bad:?} at frame {frame} ch {ch}"
                    );
                }
            }
        }
        assert!(DeviceResourcePcm::Mono(&[]).finite());
        assert!(DeviceResourcePcm::Stereo(&[]).finite());
    }

    #[test]
    fn all_finite_f32_matches_is_finite_for_all_256_exponents_and_wide_chunk_boundaries() {
        let mantissas = [0_u32, 1, 0x0040_0000, 0x007F_FFFF];
        for sign in [0_u32, 0x8000_0000] {
            for exp in 0_u32..=255 {
                for mantissa in mantissas {
                    let bits = sign | (exp << 23) | mantissa;
                    let value = f32::from_bits(bits);
                    assert_eq!(
                        all_finite_f32(&[value]),
                        value.is_finite(),
                        "mismatch for bits 0x{bits:08x}"
                    );
                }
            }
        }
        let mut wide = vec![0.125_f32; 1057];
        assert!(all_finite_f32(&wide));
        for pos in [0, 15, 16, 511, 512, 513, 1023, 1024, 1039, 1040, 1056] {
            wide[pos] = f32::NAN;
            assert!(!all_finite_f32(&wide), "failed to reject NaN at {pos}");
            wide[pos] = f32::NEG_INFINITY;
            assert!(!all_finite_f32(&wide), "failed to reject -Inf at {pos}");
            wide[pos] = 0.125_f32;
        }
    }
}
