//! Resident device-resource union admission and frame/byte allowance calculations for sampler exports.
use super::*;

#[derive(Clone, Copy, Default)]
pub(crate) struct Admission<'a> {
    pub(crate) registered: &'a [resources::DeviceResourceAdmission<'a>],
    pub(crate) seeks: Option<&'a super::super::resident_seek::Lane>,
    pub(crate) preview: Option<&'a super::super::resident_preview::Preview>,
    pub(crate) current: Option<ControlSamplerSelection<'a>>,
    pub(crate) native: NativeSamplerReservationHold,
    pub(crate) export: Option<ControlSamplerSelection<'a>>,
    pub(crate) export_resources: Option<resources::DeviceResourceAdmission<'a>>,
    pub(crate) runtime_bytes: usize,
    pub(crate) outbound: Option<resources::ControlSamplerOutbound<'a>>,
}

fn legacy(session: &Session) -> Vec<&hex_engine::Audio> {
    session
        .media
        .values()
        .flat_map(|m| [&m.source_audio, &m.audio])
        .collect()
}

/// Borrowed actual replacement sources, plus a checked upcoming PCM allowance.
/// Recovery retains the old Session until the complete candidate is admitted.
pub(crate) struct RecoverySourceStage<'a> {
    pub(crate) originals: Option<&'a resources::ResidentDeviceAssets>,
    pub(crate) staged: Option<&'a StagedNativeAssetView<'a>>,
    pub(crate) prepared: &'a [(hex_project::AssetId, PreparedImport)],
    pub(crate) decoded: Option<&'a hex_engine::Audio>,
    pub(crate) additional_frames: u64,
}

impl Admission<'_> {
    pub(crate) fn registered_views(&self) -> Vec<resources::DeviceResourceAdmission<'_>> {
        self.registered
            .iter()
            .copied()
            .chain(self.export_resources)
            .chain(
                self.preview
                    .map(super::super::resident_preview::Preview::admission),
            )
            .chain(
                self.seeks
                    .into_iter()
                    .flat_map(super::super::resident_seek::Lane::views),
            )
            .collect()
    }

    pub(crate) fn check_recovery_sources(
        &self,
        current: &Session,
        source: RecoverySourceStage<'_>,
    ) -> Result<(), SessionError> {
        let limits = current.native_reservation.ok_or(SessionError::Invalid(
            "device-original reopening requires resident native limits",
        ))?;
        let stores = std::iter::once(&current.native_assets)
            .chain(source.originals)
            .collect::<Vec<_>>();
        let selections = self
            .current
            .into_iter()
            .chain(self.export)
            .collect::<Vec<_>>();
        let outbound = self.outbound.into_iter().collect::<Vec<_>>();
        let legacy = current
            .media
            .values()
            .flat_map(|m| [&m.source_audio, &m.audio])
            .chain(
                source
                    .prepared
                    .iter()
                    .flat_map(|(_, m)| [&m.source_audio, &m.audio]),
            )
            .chain(source.decoded)
            .collect::<Vec<_>>();
        let extra_bytes = usize::try_from(source.additional_frames)
            .ok()
            .and_then(|n| n.checked_mul(std::mem::size_of::<hex_engine::Frame>()))
            .ok_or(SessionError::Invalid("recovery source allowance overflow"))?;
        let phase = DeviceResourcePhase {
            registered: &self.registered_views(),
            stores: &stores,
            selections: &selections,
            outbound: &outbound,
            legacy: &legacy,
            checked_runtime_bytes: self
                .runtime_bytes
                .checked_add(self.native.construction_bytes)
                .ok_or(SessionError::Invalid("native reservation overflow"))?,
            construction_bytes: extra_bytes,
        };
        let inventory = match source.staged {
            Some(stage) => stage.inspect(&phase, &phase, limits.storage),
            None => resources::inspect_device_resource_union(&phase, &phase, limits.storage),
        }?;
        for frames in [inventory.retained_frames, inventory.construction_frames] {
            if frames
                .checked_add(self.native.frames)
                .and_then(|n| n.checked_add(source.additional_frames))
                .is_none_or(|n| n > current.max_resident_frames)
            {
                return Err(SessionError::Invalid(
                    "resident recovery source frame limit reached",
                ));
            }
        }
        Ok(())
    }

    /// The real decoded original and derivative exist, but no canonical/media
    /// transaction has begun. Ordinary import adds only legacy PCM to this
    /// source domain; native store/sidecar/factory ownership stays unchanged.
    pub(crate) fn check_legacy_stage(
        &self,
        session: &Session,
        staged: &[PreparedImport],
    ) -> Result<(), SessionError> {
        self.legacy_stage_inventory(session, staged).map(|_| ())
    }

    pub(super) fn legacy_stage_inventory(
        &self,
        session: &Session,
        staged: &[PreparedImport],
    ) -> Result<Option<DeviceResourceInventory>, SessionError> {
        let legacy = session
            .media
            .values()
            .flat_map(|m| [&m.source_audio, &m.audio])
            .chain(staged.iter().flat_map(|m| [&m.source_audio, &m.audio]))
            .collect::<Vec<_>>();
        self.check_native_parts(
            &session.native_assets,
            &legacy,
            session.native_reservation,
            session.max_resident_frames,
            None,
        )
    }

    pub(in crate::service) fn check_native_parts(
        &self,
        native: &resources::ResidentDeviceAssets,
        legacy: &[&hex_engine::Audio],
        limits: Option<crate::ResidentNativeReservation>,
        max_frames: u64,
        candidate: Option<ControlSamplerSelection<'_>>,
    ) -> Result<Option<DeviceResourceInventory>, SessionError> {
        self.check_native_originals(
            NativeSamplerSources::Committed(native),
            legacy,
            limits,
            max_frames,
            candidate,
        )
    }

    pub(in crate::service) fn check_native_originals(
        &self,
        originals: NativeSamplerSources<'_>,
        legacy: &[&hex_engine::Audio],
        limits: Option<crate::ResidentNativeReservation>,
        max_frames: u64,
        candidate: Option<ControlSamplerSelection<'_>>,
    ) -> Result<Option<DeviceResourceInventory>, SessionError> {
        self.check_native_originals_registered(
            originals,
            legacy,
            limits,
            max_frames,
            candidate,
            &[],
        )
    }

    pub(in crate::service) fn check_native_originals_registered(
        &self,
        originals: NativeSamplerSources<'_>,
        legacy: &[&hex_engine::Audio],
        limits: Option<crate::ResidentNativeReservation>,
        max_frames: u64,
        candidate: Option<ControlSamplerSelection<'_>>,
        registered: &[resources::DeviceResourceAdmission<'_>],
    ) -> Result<Option<DeviceResourceInventory>, SessionError> {
        let Some(limits) = limits else {
            return Ok(None);
        };
        let selections = self
            .current
            .into_iter()
            .chain(self.export)
            .chain(candidate)
            .collect::<Vec<_>>();
        let outbound = self.outbound.into_iter().collect::<Vec<_>>();
        let selected = self
            .registered_views()
            .into_iter()
            .chain(registered.iter().copied())
            .collect::<Vec<_>>();
        let phase = DeviceResourcePhase {
            registered: &selected,
            stores: &[],
            selections: &selections,
            outbound: &outbound,
            legacy,
            checked_runtime_bytes: self
                .runtime_bytes
                .checked_add(self.native.construction_bytes)
                .ok_or(SessionError::Invalid("native reservation overflow"))?,
            construction_bytes: 0,
        };
        let inventory = originals.inspect(&phase, limits.storage)?;
        for frames in [inventory.retained_frames, inventory.construction_frames] {
            if frames
                .checked_add(self.native.frames)
                .is_none_or(|n| n > max_frames)
            {
                return Err(SessionError::Invalid("resident audio frame limit reached"));
            }
        }
        Ok(Some(inventory))
    }

    pub(crate) fn check(
        &self,
        old: &Session,
        future: &Session,
        candidate: ControlSamplerSelection<'_>,
        compiler_bytes: usize,
        stage: Option<&StagedNativeAssetView<'_>>,
    ) -> Result<DeviceResourceInventory, SessionError> {
        let reservation =
            future
                .native_reservation
                .or(old.native_reservation)
                .ok_or(SessionError::Invalid(
                    "native source import requires an explicit resident reservation",
                ))?;
        let kept_selections = std::iter::once(candidate)
            .chain(self.export)
            .collect::<Vec<_>>();
        let peak_selections = kept_selections
            .iter()
            .copied()
            .chain(self.current)
            .collect::<Vec<_>>();
        let kept_stores = [&future.native_assets];
        let peak_stores = if std::ptr::eq(old, future) {
            vec![&future.native_assets]
        } else {
            vec![&future.native_assets, &old.native_assets]
        };
        let kept_legacy = legacy(future);
        let peak_legacy = kept_legacy
            .iter()
            .copied()
            .chain(legacy(old))
            .collect::<Vec<_>>();
        let outbound = self.outbound.into_iter().collect::<Vec<_>>();
        let kept = DeviceResourcePhase {
            registered: &self.registered_views(),
            stores: &kept_stores,
            selections: &kept_selections,
            outbound: &outbound,
            legacy: &kept_legacy,
            checked_runtime_bytes: self
                .runtime_bytes
                .checked_add(self.native.retained_bytes)
                .ok_or(SessionError::Invalid("native reservation overflow"))?,
            construction_bytes: 0,
        };
        let peak = DeviceResourcePhase {
            registered: &self.registered_views(),
            stores: &peak_stores,
            selections: &peak_selections,
            outbound: &outbound,
            legacy: &peak_legacy,
            checked_runtime_bytes: self
                .runtime_bytes
                .checked_add(self.native.construction_bytes)
                .ok_or(SessionError::Invalid("native reservation overflow"))?,
            construction_bytes: compiler_bytes,
        };
        let inventory = match stage {
            Some(stage) => stage.inspect(&kept, &peak, reservation.storage),
            None => resources::inspect_device_resource_union(&kept, &peak, reservation.storage),
        }
        .map_err(SessionError::from)?;
        if inventory
            .retained_frames
            .checked_add(self.native.frames)
            .is_none_or(|n| n > future.max_resident_frames)
        {
            return Err(SessionError::Invalid("resident audio frame limit reached"));
        }
        Ok(inventory)
    }

    /// Same-Session append: every existing original, current/export capture,
    /// outbound job, legacy owner and native hold remains alive while decoding.
    pub(crate) fn append_original_frame_allowance(
        &self,
        session: &Session,
    ) -> Result<u64, SessionError> {
        let limits = session.native_reservation.ok_or(SessionError::Invalid(
            "native source import requires a resident reservation",
        ))?;
        let inventory = self.inspect_appended_original(session, None)?;
        let retained = limits
            .storage
            .max_retained_bytes
            .checked_sub(inventory.retained.retained_bytes)
            .ok_or(SessionError::Invalid(
                "resident retained reservation is full",
            ))?;
        let peak = limits
            .storage
            .max_construction_peak_bytes
            .checked_sub(inventory.construction.construction_peak_bytes)
            .ok_or(SessionError::Invalid(
                "resident construction reservation is full",
            ))?;
        let bytes = u64::try_from(retained.min(peak) / std::mem::size_of::<hex_engine::Frame>())
            .map_err(|_| SessionError::Invalid("resident byte allowance exceeds frame range"))?;
        session
            .max_resident_frames
            .checked_sub(
                inventory
                    .retained_frames
                    .max(inventory.construction_frames)
                    .checked_add(self.native.frames)
                    .ok_or(SessionError::Invalid("native frame reservation overflow"))?,
            )
            .map(|frames| frames.min(bytes))
            .ok_or(SessionError::Invalid(
                "resident original append reservation is full",
            ))
    }

    /// Borrow the actual decoded allocation before original ingress can consume
    /// it; no derivative or owning native projection has been created yet.
    pub(crate) fn inspect_appended_original(
        &self,
        session: &Session,
        decoded: Option<&hex_engine::Audio>,
    ) -> Result<DeviceResourceInventory, SessionError> {
        let legacy = session
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .chain(decoded)
            .collect::<Vec<_>>();
        self.check_native_parts(
            &session.native_assets,
            &legacy,
            session.native_reservation,
            session.max_resident_frames,
            None,
        )?
        .ok_or(SessionError::Invalid(
            "native source import requires a resident reservation",
        ))
    }

    /// Before ordinary New/Open allocates admitted resident media, reserve room
    /// for the exact captured export plus the still-live predecessor document.
    pub(crate) fn replacement_frame_allowance(
        &self,
        current: &Session,
    ) -> Result<u64, SessionError> {
        let Some(limits) = current.native_reservation else {
            return Ok(current.max_resident_frames);
        };
        let candidate = Session::new_with_overview_budget(
            current.project().sample_rate(),
            1,
            current.max_resident_frames,
            current.overview_budget.clone(),
        )?
        .with_native_reservation(limits)?;
        let empty = ControlSamplerSelection {
            sources: None,
            prepared: None,
        };
        let base = self.check(current, &candidate, empty, 0, None)?;
        let retained = limits
            .storage
            .max_retained_bytes
            .checked_sub(base.retained.retained_bytes)
            .ok_or(SessionError::Invalid(
                "resident retained reservation is full",
            ))?;
        let peak = limits
            .storage
            .max_construction_peak_bytes
            .checked_sub(base.construction.construction_peak_bytes)
            .ok_or(SessionError::Invalid(
                "resident construction reservation is full",
            ))?;
        let by_bytes = u64::try_from(retained.min(peak) / std::mem::size_of::<hex_engine::Frame>())
            .map_err(|_| SessionError::Invalid("resident byte allowance exceeds frame range"))?;
        Ok(current
            .max_resident_frames
            .checked_sub(
                base.retained_frames
                    .max(base.construction_frames)
                    .checked_add(self.native.frames)
                    .ok_or(SessionError::Invalid("native frame reservation overflow"))?,
            )
            .ok_or(SessionError::Invalid(
                "captured export exceeds resident frame reservation",
            ))?
            .min(by_bytes))
    }
}
