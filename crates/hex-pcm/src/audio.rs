//! Immutable stereo PCM frame buffers, finiteness checks, and opaque custody metadata.
use std::{
    any::Any,
    fmt,
    ops::Deref,
    sync::{Arc, Weak, atomic::AtomicUsize},
};

/// Stereo interleaved 32-bit floating-point audio frame (`[left, right]`).
pub type Frame = [f32; 2];

/// Validation error returned when constructing PCM buffers or frame maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmError(pub &'static str);

impl fmt::Display for PcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PcmError {}

/// Sealed constructor-paired allocation declaration for an immutable [`Audio`]
/// handle whose `Arc<AudioData>` wraps a retained `Vec<Frame>` with no derived
/// custody token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioReceipt {
    pub len: usize,
    pub capacity: usize,
    pub arc_payload_bytes: usize,
    pub arc_overhead_bytes: usize,
    pub buffer_bytes: usize,
}

/// Shared inner payload of [`Audio`], retaining immutable stereo PCM frames
/// alongside an optional type-erased custody guard (such as a derived-transform
/// memory reservation owned by `hex-engine`).
#[derive(Debug)]
pub struct AudioData {
    values: Vec<Frame>,
    custody: Option<Box<dyn Any + Send + Sync>>,
}

impl AudioData {
    /// Validate and wrap a non-empty, finite `Vec<Frame>` with no external
    /// custody token.
    pub fn from_retained_vec(values: Vec<Frame>) -> Result<Self, PcmError> {
        if values.is_empty() {
            return Err(PcmError("audio data must contain frames"));
        }
        if !all_finite_frames(&values) {
            return Err(PcmError("audio data must contain finite samples"));
        }
        Ok(Self {
            values,
            custody: None,
        })
    }

    /// Borrow the underlying frame vector.
    pub fn values(&self) -> &[Frame] {
        &self.values
    }

    /// Underlying vector capacity in stereo frames.
    pub fn capacity(&self) -> usize {
        self.values.capacity()
    }

    /// Whether an external custody guard is attached to this buffer.
    pub fn has_custody(&self) -> bool {
        self.custody.is_some()
    }

    /// Consume this unique payload and return its retained `Vec<Frame>`.
    pub fn into_values(self) -> Vec<Frame> {
        self.values
    }
}

impl Deref for AudioData {
    type Target = [Frame];

    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

/// Immutable, reference-counted stereo PCM buffer paired with its sample rate.
#[derive(Debug, Clone)]
pub struct Audio {
    sample_rate: u32,
    frames: Arc<AudioData>,
    receipt: Option<AudioReceipt>,
}

impl Audio {
    /// Validate and wrap non-empty, finite stereo PCM frames at `sample_rate`.
    pub fn new(sample_rate: u32, frames: Vec<Frame>) -> Result<Self, PcmError> {
        if sample_rate == 0 || frames.is_empty() {
            return Err(PcmError("audio needs a sample rate and frames"));
        }
        if !all_finite_frames(&frames) {
            return Err(PcmError("audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            frames: Arc::new(AudioData {
                values: frames,
                custody: None,
            }),
            receipt: None,
        })
    }

    /// Validate and wrap derived stereo PCM frames paired with an opaque custody
    /// token that stays alive until the final `Arc<AudioData>` drops.
    pub fn from_custody(
        sample_rate: u32,
        frames: Vec<Frame>,
        custody: Box<dyn Any + Send + Sync>,
    ) -> Result<Self, PcmError> {
        if sample_rate == 0 || frames.is_empty() || !all_finite_frames(&frames) {
            return Err(PcmError("prepared audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            frames: Arc::new(AudioData {
                values: frames,
                custody: Some(custody),
            }),
            receipt: None,
        })
    }

    /// Validate and construct an [`Audio`] handle from a shared [`AudioData`]
    /// payload and an optional constructor-paired allocation receipt.
    pub fn from_arc_with_receipt(
        sample_rate: u32,
        frames: Arc<AudioData>,
        receipt: Option<AudioReceipt>,
    ) -> Result<Self, PcmError> {
        validate_audio_parts(sample_rate, &frames, receipt)?;
        Ok(Self {
            sample_rate,
            frames,
            receipt,
        })
    }

    /// Rebuild a uniquely owned, non-custodial [`Audio`] handle in a fresh
    /// `Arc<AudioData>` paired with `receipt`, without copying its `Vec<Frame>`.
    ///
    /// Validates sample rate, frame invariants, receipt agreement, and unique
    /// non-custodial ownership before unwrapping the existing `Arc`, returning
    /// `Err((error, self))` intact on any refusal.
    pub fn try_repack_with_receipt(self, receipt: AudioReceipt) -> Result<Self, (PcmError, Self)> {
        if let Err(error) = validate_audio_parts(self.sample_rate, &self.frames, Some(receipt)) {
            return Err((error, self));
        }
        if Arc::strong_count(&self.frames) != 1 || Arc::weak_count(&self.frames) != 0 {
            return Err((PcmError("audio buffer is shared"), self));
        }
        let Self {
            sample_rate,
            frames,
            receipt: old_receipt,
        } = self;
        match Arc::try_unwrap(frames) {
            Ok(data) => Ok(Self {
                sample_rate,
                frames: Arc::new(AudioData {
                    values: data.values,
                    custody: None,
                }),
                receipt: Some(receipt),
            }),
            Err(frames) => Err((
                PcmError("audio buffer is shared"),
                Self {
                    sample_rate,
                    frames,
                    receipt: old_receipt,
                },
            )),
        }
    }

    /// Source sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Shared immutable stereo PCM frames.
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// Control-side capacity of the retained PCM buffer, in stereo frames.
    pub fn pcm_capacity_frames(&self) -> usize {
        self.frames.values.capacity()
    }

    /// True when two audio handles retain the same immutable PCM allocation.
    pub fn shares_pcm_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frames, &other.frames)
    }

    /// True when this audio buffer retains an external custody guard.
    pub fn has_custody(&self) -> bool {
        self.frames.has_custody()
    }

    /// Optional constructor-paired allocation receipt.
    pub fn receipt(&self) -> Option<AudioReceipt> {
        self.receipt
    }

    /// Attach or clear the constructor-paired allocation receipt, validating
    /// non-`None` receipts against the buffer's custody and layout invariants.
    pub fn set_receipt(&mut self, receipt: Option<AudioReceipt>) -> Result<(), PcmError> {
        validate_audio_parts(self.sample_rate, &self.frames, receipt)?;
        self.receipt = receipt;
        Ok(())
    }

    /// Borrow the underlying shared payload `Arc` for storage accounting.
    pub fn shared_data(&self) -> &Arc<AudioData> {
        &self.frames
    }

    /// Downgrade the underlying shared payload for lifecycle observation.
    pub fn downgrade_data(&self) -> Weak<AudioData> {
        Arc::downgrade(&self.frames)
    }

    /// Unwrap the unique retained `Vec<Frame>` without copying; returns `Err(self)`
    /// unchanged if another `Arc` handle still shares the allocation.
    pub fn try_unwrap_frames(self) -> Result<(u32, Vec<Frame>), Self> {
        let Self {
            sample_rate,
            frames,
            receipt,
        } = self;
        match Arc::try_unwrap(frames) {
            Ok(data) => Ok((sample_rate, data.values)),
            Err(frames) => Err(Self {
                sample_rate,
                frames,
                receipt,
            }),
        }
    }
}

fn validate_audio_parts(
    sample_rate: u32,
    frames: &AudioData,
    receipt: Option<AudioReceipt>,
) -> Result<(), PcmError> {
    if sample_rate == 0 || frames.values().is_empty() {
        return Err(PcmError("audio needs a sample rate and frames"));
    }
    if !all_finite_frames(frames.values()) {
        return Err(PcmError("audio must contain finite samples"));
    }
    if let Some(receipt) = receipt {
        if frames.has_custody() {
            return Err(PcmError(
                "audio receipt cannot be attached to custodial audio",
            ));
        }
        if receipt.len != frames.values().len() || receipt.capacity != frames.capacity() {
            return Err(PcmError(
                "audio receipt length or capacity does not match buffer",
            ));
        }
        let expected_buffer_bytes = receipt
            .capacity
            .checked_mul(std::mem::size_of::<Frame>())
            .ok_or(PcmError("audio receipt buffer size overflow"))?;
        let min_arc_overhead = 2 * std::mem::size_of::<AtomicUsize>();
        if receipt.arc_payload_bytes != std::mem::size_of::<AudioData>()
            || receipt.arc_overhead_bytes < min_arc_overhead
            || receipt.buffer_bytes != expected_buffer_bytes
        {
            return Err(PcmError("audio receipt layout does not match buffer"));
        }
        receipt
            .arc_payload_bytes
            .checked_add(receipt.arc_overhead_bytes)
            .and_then(|total| total.checked_add(receipt.buffer_bytes))
            .ok_or(PcmError("audio receipt total bytes overflow"))?;
    }
    Ok(())
}

/// Exact branchless finiteness check across stereo `f32` frames.
///
/// For any IEEE-754 `f32`, `(bits & 0x7f80_0000).wrapping_add(0x0080_0000)` sets
/// bit 31 if and only if the biased exponent is `0xff` (`+/-inf` or any `NaN`),
/// independent of FTZ/DAZ state.
#[inline]
pub fn all_finite_frames(frames: &[Frame]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    const EXP_STEP: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;

    let samples = frames.as_flattened();
    let chunks = samples.chunks_exact(16);
    let remainder = chunks.remainder();
    let mut acc = [0_u32; 16];
    for chunk in chunks {
        for i in 0..16 {
            acc[i] |= (chunk[i].to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
        }
    }
    let mut non_finite = 0_u32;
    for lane in acc {
        non_finite |= lane;
    }
    for &s in remainder {
        non_finite |= (s.to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
    }
    (non_finite & SIGN_BIT) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_rejects_empty_zero_rate_and_non_finite_frames() {
        assert!(Audio::new(0, vec![[0.0; 2]]).is_err());
        assert!(Audio::new(48_000, vec![]).is_err());
        assert!(Audio::new(48_000, vec![[f32::NAN, 0.0]]).is_err());
        assert!(Audio::new(48_000, vec![[0.0, f32::INFINITY]]).is_err());
        assert!(Audio::new(48_000, vec![[f32::NEG_INFINITY, 0.0]]).is_err());

        let audio = Audio::new(48_000, vec![[0.25, -0.5]; 17]).unwrap();
        let alias = audio.clone();
        assert!(audio.shares_pcm_with(&alias));
        let ptr = audio.frames().as_ptr();
        let audio = audio.try_unwrap_frames().unwrap_err();
        drop(alias);
        let (rate, vec) = audio.try_unwrap_frames().unwrap();
        assert_eq!(rate, 48_000);
        assert_eq!(vec.as_ptr(), ptr);
    }

    #[test]
    fn all_finite_frames_detects_non_finite_in_bulk_and_tail() {
        let mut frames = vec![[0.5, -0.5]; 20];
        assert!(all_finite_frames(&frames));
        frames[3][1] = f32::NAN;
        assert!(!all_finite_frames(&frames));
        frames[3][1] = 0.0;
        frames[19][0] = f32::INFINITY;
        assert!(!all_finite_frames(&frames));
    }

    fn valid_receipt(len: usize, capacity: usize) -> AudioReceipt {
        AudioReceipt {
            len,
            capacity,
            arc_payload_bytes: std::mem::size_of::<AudioData>(),
            arc_overhead_bytes: 2 * std::mem::size_of::<AtomicUsize>(),
            buffer_bytes: capacity * std::mem::size_of::<Frame>(),
        }
    }

    #[test]
    fn audio_data_from_retained_vec_rejects_empty_and_non_finite() {
        assert!(AudioData::from_retained_vec(vec![]).is_err());
        assert!(AudioData::from_retained_vec(vec![[f32::NAN, 0.0]]).is_err());
        assert!(AudioData::from_retained_vec(vec![[0.0, f32::INFINITY]]).is_err());
        assert!(AudioData::from_retained_vec(vec![[f32::NEG_INFINITY, 0.0]]).is_err());

        let mut frames = Vec::with_capacity(11);
        frames.extend([[0.25, -0.75]; 4]);
        let ptr = frames.as_ptr();
        let data = AudioData::from_retained_vec(frames).unwrap();
        assert_eq!(data.values().len(), 4);
        assert_eq!(data.capacity(), 11);
        assert!(!data.has_custody());
        assert_eq!(data.values().as_ptr(), ptr);
        let recovered = data.into_values();
        assert_eq!(recovered.as_ptr(), ptr);
        assert_eq!(recovered.capacity(), 11);
    }

    #[test]
    fn from_custody_validates_rate_non_empty_and_finiteness() {
        assert!(Audio::from_custody(0, vec![[0.0; 2]], Box::new(1_u8)).is_err());
        assert!(Audio::from_custody(48_000, vec![], Box::new(1_u8)).is_err());
        assert!(Audio::from_custody(48_000, vec![[f32::NAN, 0.0]], Box::new(1_u8)).is_err());
        assert!(Audio::from_custody(48_000, vec![[0.0, f32::INFINITY]], Box::new(1_u8)).is_err());

        let audio = Audio::from_custody(48_000, vec![[0.5, -0.5]; 2], Box::new(42_u32)).unwrap();
        assert!(audio.has_custody());
        assert!(audio.receipt().is_none());
        assert_eq!(audio.sample_rate(), 48_000);
        assert_eq!(audio.frames(), &[[0.5, -0.5]; 2]);
    }

    #[test]
    fn from_arc_with_receipt_validates_rate_custody_and_receipt_agreement() {
        let mut frames = Vec::with_capacity(13);
        frames.extend([[0.125, -0.25]; 5]);
        let data = Arc::new(AudioData::from_retained_vec(frames).unwrap());
        let receipt = valid_receipt(5, 13);

        // Zero sample rate rejected with and without receipt.
        assert!(Audio::from_arc_with_receipt(0, Arc::clone(&data), None).is_err());
        assert!(Audio::from_arc_with_receipt(0, Arc::clone(&data), Some(receipt)).is_err());

        // Valid without receipt and with matching receipt.
        let bare = Audio::from_arc_with_receipt(48_000, Arc::clone(&data), None).unwrap();
        assert!(bare.receipt().is_none());
        let with_receipt =
            Audio::from_arc_with_receipt(48_000, Arc::clone(&data), Some(receipt)).unwrap();
        assert_eq!(with_receipt.receipt(), Some(receipt));

        // Receipt mismatches and overflow.
        let invalid_receipts = [
            AudioReceipt { len: 4, ..receipt },
            AudioReceipt { len: 0, ..receipt },
            AudioReceipt {
                capacity: 5,
                buffer_bytes: 5 * std::mem::size_of::<Frame>(),
                ..receipt
            },
            AudioReceipt {
                capacity: usize::MAX,
                ..receipt
            },
            AudioReceipt {
                arc_payload_bytes: 0,
                ..receipt
            },
            AudioReceipt {
                arc_overhead_bytes: 0,
                ..receipt
            },
            AudioReceipt {
                arc_overhead_bytes: std::mem::size_of::<AtomicUsize>(),
                ..receipt
            },
            AudioReceipt {
                buffer_bytes: receipt.buffer_bytes + 1,
                ..receipt
            },
            AudioReceipt {
                arc_overhead_bytes: usize::MAX,
                ..receipt
            },
        ];
        for bad in invalid_receipts {
            assert!(
                Audio::from_arc_with_receipt(48_000, Arc::clone(&data), Some(bad)).is_err(),
                "expected invalid receipt to fail: {bad:?}"
            );
        }

        // Custodial data cannot carry a non-custodial receipt.
        let custodial = Audio::from_custody(48_000, vec![[0.5; 2]; 5], Box::new(7_u8)).unwrap();
        let custodial_arc = Arc::clone(custodial.shared_data());
        let custodial_receipt = valid_receipt(5, custodial.pcm_capacity_frames());
        assert!(Audio::from_arc_with_receipt(48_000, Arc::clone(&custodial_arc), None).is_ok());
        assert!(
            Audio::from_arc_with_receipt(48_000, custodial_arc, Some(custodial_receipt)).is_err()
        );
    }

    #[test]
    fn try_repack_with_receipt_preserves_buffer_and_returns_intact_on_refusal() {
        let mut frames = Vec::with_capacity(17);
        frames.extend([[0.25, -0.5]; 4]);
        let buf_ptr = frames.as_ptr();
        let audio = Audio::new(44_100, frames).unwrap();
        let receipt = valid_receipt(4, 17);

        // Refuses mismatched receipt without touching the original Arc.
        let old_arc_ptr = Arc::as_ptr(audio.shared_data());
        let (_, audio) = audio
            .try_repack_with_receipt(AudioReceipt { len: 3, ..receipt })
            .unwrap_err();
        assert_eq!(Arc::as_ptr(audio.shared_data()), old_arc_ptr);
        assert!(audio.receipt().is_none());

        // Refuses strong alias and weak observer intact.
        let alias = audio.clone();
        let (_, audio) = audio.try_repack_with_receipt(receipt).unwrap_err();
        assert!(audio.shares_pcm_with(&alias));
        drop(alias);

        let weak = audio.downgrade_data();
        let (_, audio) = audio.try_repack_with_receipt(receipt).unwrap_err();
        assert!(Arc::ptr_eq(audio.shared_data(), &weak.upgrade().unwrap()));
        drop(weak);

        // Refuses custodial buffer intact.
        let custodial = Audio::from_custody(44_100, vec![[0.25; 2]; 4], Box::new(9_u8)).unwrap();
        let custodial_receipt = valid_receipt(4, custodial.pcm_capacity_frames());
        let (_, custodial) = custodial
            .try_repack_with_receipt(custodial_receipt)
            .unwrap_err();
        assert!(custodial.has_custody());

        // Succeeds on unique non-custodial Audio without copying the Vec<Frame>.
        let repacked = audio.try_repack_with_receipt(receipt).unwrap();
        assert_eq!(repacked.frames().as_ptr(), buf_ptr);
        assert_eq!(repacked.pcm_capacity_frames(), 17);
        assert_eq!(repacked.sample_rate(), 44_100);
        assert_eq!(repacked.receipt(), Some(receipt));
    }

    #[test]
    fn set_receipt_validates_invariants_and_preserves_prior_state_on_refusal() {
        let mut frames = Vec::with_capacity(12);
        frames.extend([[0.25, -0.25]; 6]);
        let mut audio = Audio::new(48_000, frames).unwrap();
        let receipt = valid_receipt(6, 12);

        audio.set_receipt(Some(receipt)).unwrap();
        assert_eq!(audio.receipt(), Some(receipt));

        // Invalid receipt must fail without clearing the previously valid receipt.
        let bad_len = AudioReceipt { len: 5, ..receipt };
        assert!(audio.set_receipt(Some(bad_len)).is_err());
        assert_eq!(audio.receipt(), Some(receipt));

        let bad_cap = AudioReceipt {
            capacity: 11,
            ..receipt
        };
        assert!(audio.set_receipt(Some(bad_cap)).is_err());
        assert_eq!(audio.receipt(), Some(receipt));

        // Clearing with None always succeeds on valid audio.
        audio.set_receipt(None).unwrap();
        assert_eq!(audio.receipt(), None);

        // Custodial audio refuses any non-None receipt while allowing None.
        let mut custodial = Audio::from_custody(48_000, vec![[0.5; 2]; 4], Box::new(3_u8)).unwrap();
        let custodial_receipt = valid_receipt(4, custodial.pcm_capacity_frames());
        assert!(custodial.set_receipt(Some(custodial_receipt)).is_err());
        assert_eq!(custodial.receipt(), None);
        custodial.set_receipt(None).unwrap();
    }
}
