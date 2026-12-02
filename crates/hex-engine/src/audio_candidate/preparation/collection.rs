//! Control-side source collection, reservation accounting, and derived stream admission
//! for `AudioCandidatePreparation`.

use super::super::*;
use super::AudioCandidatePreparation;
use hex_project::AssetId;

impl AudioCandidatePreparation {
    /// The host reserves the actual runtime slot and this full construction
    /// allowance before calling. No source or graph owner is consumed here.
    pub fn try_new_on_control(
        source_capacity: usize,
        reservation: crate::AudioStorageReservation,
    ) -> Result<Self, AudioStorageError> {
        let requested = source_capacity
            .checked_mul(std::mem::size_of::<(AssetId, crate::OwnedAudioSource)>())
            .and_then(|n| n.checked_add(std::mem::size_of::<Self>()))
            .and_then(|n| {
                n.checked_add(
                    reservation
                        .handle_obligations
                        .checked_mul(std::mem::size_of::<crate::audio_only_inputs::AliasRow>())?,
                )
            })
            .and_then(|n| n.checked_add(reservation.caller_retained_bytes))
            .ok_or(AudioStorageError::Overflow)?;
        if source_capacity > reservation.handle_obligations
            || requested > reservation.max_prepared_data_bytes
            || requested
                .checked_add(reservation.caller_construction_bytes)
                .is_none_or(|n| n > reservation.max_construction_data_bytes)
        {
            return Err(AudioStorageError::ReservationExceeded);
        }
        let mut result = Self {
            sources: Vec::new(),
            resident_draft: Vec::new(),
            reservation,
            bank: None,
            custody: Some(AudioPreparationCustody::try_new_on_control()?),
            token: None,
            draft: Some(AudioCandidateDraft::new_on_control()),
            owner: None,
            owner_runtime_done: false,
            cleaning: false,
            complete: false,
            failed: false,
            first_panic: None,
        };
        result
            .sources
            .try_reserve_exact(source_capacity)
            .map_err(|_| AudioStorageError::Allocation)?;
        result.validate_collection_bytes(0)?;
        Ok(result)
    }

    fn collecting(&self, asset: AssetId) -> Result<(), AudioStorageError> {
        self.collecting_slot()?;
        if self.sources.iter().any(|(id, _)| *id == asset) {
            return Err(AudioStorageError::DuplicateAsset);
        }
        Ok(())
    }

    fn collecting_slot(&self) -> Result<(), AudioStorageError> {
        if self.failed
            || self.cleaning
            || self.complete
            || self.bank.is_some()
            || self.owner.is_some()
            || self.sources.len() == self.sources.capacity()
            || self.resident_draft.capacity() != 0
        {
            return Err(AudioStorageError::Capacity);
        }
        Ok(())
    }

    fn validate_collection_bytes(&self, additional: usize) -> Result<(), AudioStorageError> {
        let data = self.sources.iter().try_fold(0usize, |n, (_, source)| {
            let (payload, overhead) = crate::audio_input_storage::parts(source)?;
            n.checked_add(payload)
                .and_then(|n| n.checked_add(overhead))
                .ok_or(AudioStorageError::Overflow)
        })?;
        let total = self
            .sources
            .capacity()
            .checked_mul(std::mem::size_of::<(AssetId, crate::OwnedAudioSource)>())
            .and_then(|n| n.checked_add(std::mem::size_of::<Self>()))
            .and_then(|n| {
                n.checked_add(
                    self.reservation
                        .handle_obligations
                        .checked_mul(std::mem::size_of::<crate::audio_only_inputs::AliasRow>())?,
                )
            })
            .and_then(|n| {
                n.checked_add(
                    self.resident_draft
                        .capacity()
                        .checked_mul(std::mem::size_of::<crate::Frame>())?,
                )
            })
            .and_then(|n| n.checked_add(data))
            .and_then(|n| n.checked_add(additional))
            .and_then(|n| n.checked_add(self.reservation.caller_retained_bytes))
            .ok_or(AudioStorageError::Overflow)?;
        let peak = total
            .checked_add(self.reservation.caller_construction_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        if total > self.reservation.max_prepared_data_bytes
            || peak > self.reservation.max_construction_data_bytes
        {
            return Err(AudioStorageError::ReservationExceeded);
        }
        Ok(())
    }

    /// Copies a control-side resident value into a fresh constructor allocation;
    /// the caller's legacy Audio Arc is never adopted as native custody.
    pub fn copy_resident_source_on_control(
        &mut self,
        asset: AssetId,
        audio: &crate::Audio,
    ) -> Result<(), AudioStorageError> {
        self.copy_resident_frames_on_control(asset, audio.sample_rate(), audio.frames())
    }

    /// Copy only the borrowed original-rate leaf into this actual persistent
    /// candidate cell. No source owner, file path or project-rate derivative is
    /// adopted, and no borrow survives the synchronous control operation.
    pub fn copy_original_source_on_control(
        &mut self,
        asset: AssetId,
        source: crate::OwnedAudioSourceView<'_>,
    ) -> Result<(), AudioStorageError> {
        let frames = source
            .resident_frames()
            .ok_or(AudioStorageError::UnsupportedGraph)?;
        self.copy_resident_frames_on_control(asset, source.sample_rate(), frames)
    }

    fn copy_resident_frames_on_control(
        &mut self,
        asset: AssetId,
        sample_rate: u32,
        frames: &[crate::Frame],
    ) -> Result<(), AudioStorageError> {
        self.collecting(asset)?;
        if !self.resident_draft.is_empty() || self.resident_draft.capacity() != 0 {
            return Err(AudioStorageError::SourceMismatch);
        }
        let requested = frames
            .len()
            .checked_mul(std::mem::size_of::<crate::Frame>())
            .and_then(|n| n.checked_add(std::mem::size_of::<crate::AudioData>()))
            .ok_or(AudioStorageError::Overflow)?;
        self.validate_collection_bytes(requested)?;
        self.resident_draft
            .try_reserve_exact(frames.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        self.validate_collection_bytes(std::mem::size_of::<crate::AudioData>())?;
        self.resident_draft.extend_from_slice(frames);
        // This fixed constructor has no user code or recoverable unwind after
        // taking the Vec; all Result refusals return that exact Vec. Fatal OOM
        // follows the existing constructor convention.
        match crate::OwnedAudioSource::try_resident(
            sample_rate,
            std::mem::take(&mut self.resident_draft),
        ) {
            Ok(source) => {
                self.sources.push((asset, source));
                Ok(())
            }
            Err(refused) => {
                self.resident_draft = refused.frames;
                Err(refused.reason)
            }
        }
    }

    pub fn add_streamed_source_on_control(
        &mut self,
        metadata: crate::StreamedSourceMetadata,
    ) -> Result<(), AudioStorageError> {
        let asset = metadata.key().asset();
        self.collecting(asset)?;
        self.validate_collection_bytes(std::mem::size_of::<crate::StreamedSourceMetadata>())?;
        let source =
            crate::OwnedAudioSource::try_streamed(metadata).map_err(|refused| refused.reason)?;
        self.sources.push((asset, source));
        Ok(())
    }

    /// Add a derived stream only for an already collected matching raw source.
    pub fn add_pitched_streamed_source_on_control(
        &mut self,
        metadata: crate::StreamedSourceMetadata,
    ) -> Result<(), AudioStorageError> {
        use crate::audio_only_inputs::SourceKind;

        self.collecting_slot()?;
        let key = metadata.key();
        let (cents, law) = key.pitch().ok_or(AudioStorageError::SourceMismatch)?;
        let raw = self
            .sources
            .iter()
            .find_map(|(asset, source)| {
                if *asset != key.asset() {
                    return None;
                }
                match &source.kind {
                    SourceKind::Streamed(raw) if raw.key().is_raw() => Some(raw),
                    _ => None,
                }
            })
            .ok_or(AudioStorageError::SourceMismatch)?;
        if cents == 0
            || !raw
                .with_plain_pitch(cents, law)
                .is_ok_and(|expected| expected == metadata)
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.sources.iter().any(
            |(_, source)| matches!(&source.kind, SourceKind::Streamed(old) if old.key() == key),
        ) {
            return Err(AudioStorageError::DuplicateAsset);
        }
        self.validate_collection_bytes(std::mem::size_of::<crate::StreamedSourceMetadata>())?;
        let source = crate::OwnedAudioSource::try_pitched_streamed(metadata)
            .map_err(|refused| refused.reason)?;
        self.sources.push((key.asset(), source));
        Ok(())
    }

    /// Retain a Re-Pitch stream only alongside its exact original source facts.
    pub fn add_repitch_streamed_source_on_control(
        &mut self,
        metadata: crate::StreamedSourceMetadata,
    ) -> Result<(), AudioStorageError> {
        use crate::audio_only_inputs::SourceKind;
        self.collecting_slot()?;
        let key = metadata.key();
        let raw = self
            .sources
            .iter()
            .find_map(|(asset, source)| {
                if *asset != key.asset() {
                    return None;
                }
                match &source.kind {
                    SourceKind::Streamed(raw) if raw.key().is_raw() => Some(raw),
                    _ => None,
                }
            })
            .ok_or(AudioStorageError::SourceMismatch)?;
        if !metadata.is_repitch_of(raw) {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.sources.iter().any(
            |(_, source)| matches!(&source.kind, SourceKind::Streamed(old) if old.key() == key),
        ) {
            return Err(AudioStorageError::DuplicateAsset);
        }
        self.validate_collection_bytes(std::mem::size_of::<crate::StreamedSourceMetadata>())?;
        let source = crate::OwnedAudioSource::try_repitch_streamed(metadata)
            .map_err(|refused| refused.reason)?;
        self.sources.push((key.asset(), source));
        Ok(())
    }

    /// Retain a granular stream only alongside its exact original source facts.
    pub fn add_granular_streamed_source_on_control(
        &mut self,
        metadata: crate::StreamedSourceMetadata,
    ) -> Result<(), AudioStorageError> {
        use crate::audio_only_inputs::SourceKind;
        self.collecting_slot()?;
        let key = metadata.key();
        let raw = self
            .sources
            .iter()
            .find_map(|(asset, source)| {
                if *asset != key.asset() {
                    return None;
                }
                match &source.kind {
                    SourceKind::Streamed(raw) if raw.key().is_raw() => Some(raw),
                    _ => None,
                }
            })
            .ok_or(AudioStorageError::SourceMismatch)?;
        if !metadata.is_granular_of(raw) {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.sources.iter().any(
            |(_, source)| matches!(&source.kind, SourceKind::Streamed(old) if old.key() == key),
        ) {
            return Err(AudioStorageError::DuplicateAsset);
        }
        self.validate_collection_bytes(std::mem::size_of::<crate::StreamedSourceMetadata>())?;
        let source = crate::OwnedAudioSource::try_granular_streamed(metadata)
            .map_err(|refused| refused.reason)?;
        self.sources.push((key.asset(), source));
        Ok(())
    }
}
