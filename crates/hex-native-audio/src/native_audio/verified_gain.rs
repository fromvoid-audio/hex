//! One coalesced worker metadata overlay and scalar freshness tags. Native
//! source domains, constructor cells, tickets and reclamation keep their owners.
use super::*;
use hex_session::{
    device_gesture::GestureKey,
    service::{
        ClipMovePreviewIdentity, DevicePreviewIdentity, VerifiedArrangementGainSource,
        VerifiedArrangementGainUpdate, VerifiedArrangementPlayStartSource,
        VerifiedArrangementPlayStartUpdate, VerifiedClipMoveSource, VerifiedDeviceParameterSource,
        VerifiedTrackGainSource,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedKey {
    context: AudioSourceContext,
    preview: Option<VerifiedPreviewKey>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerifiedPreviewKey {
    Device(DevicePreviewIdentity),
    ArrangementGain(u64),
    ArrangementPlayStart(u64),
    ClipMove(ClipMovePreviewIdentity),
}
impl VerifiedKey {
    pub(super) fn canonical(context: AudioSourceContext) -> Self {
        Self {
            context,
            preview: None,
        }
    }
}
#[derive(Clone)]
pub(crate) enum VerifiedSource {
    Canonical(Arc<CanonicalAudioSourceSnapshot>),
    Gain(Arc<VerifiedTrackGainSource>),
    Device(Arc<VerifiedDeviceParameterSource>),
    ArrangementGain(Arc<VerifiedArrangementGainSource>),
    ArrangementPlayStart(Arc<VerifiedArrangementPlayStartSource>),
    ClipMove(Arc<VerifiedClipMoveSource>),
}
impl VerifiedSource {
    pub(super) fn canonical(&self) -> &CanonicalAudioSourceSnapshot {
        self.canonical_arc().as_ref()
    }
    /// Pitch can change the derived stream keys without changing the source identity.
    pub(super) fn catalog(&self) -> &CanonicalAudioSourceSnapshot {
        match self {
            Self::ArrangementGain(source) => source.stream_requirements(),
            _ => self.canonical(),
        }
    }
    pub(crate) fn canonical_arc(&self) -> &Arc<CanonicalAudioSourceSnapshot> {
        match self {
            Self::Canonical(source) => source,
            Self::Gain(source) => source.canonical(),
            Self::Device(source) => source.canonical(),
            Self::ArrangementGain(source) => source.canonical(),
            Self::ArrangementPlayStart(source) => source.canonical(),
            Self::ClipMove(source) => source.canonical(),
        }
    }
    pub(super) fn context(&self) -> AudioSourceContext {
        self.canonical().context()
    }
    pub(super) fn preview_identity(&self) -> Option<DevicePreviewIdentity> {
        match self {
            Self::Canonical(_)
            | Self::ArrangementGain(_)
            | Self::ArrangementPlayStart(_)
            | Self::ClipMove(_) => None,
            Self::Gain(source) => source.preview_identity(),
            Self::Device(source) => source.preview_identity(),
        }
    }
    fn terminal_key(&self) -> Option<GestureKey> {
        match self {
            Self::Canonical(_)
            | Self::ArrangementGain(_)
            | Self::ArrangementPlayStart(_)
            | Self::ClipMove(_) => None,
            Self::Gain(source) => source.terminal_key(),
            Self::Device(source) => source.terminal_key(),
        }
    }
    fn terminal_sequence(&self) -> Option<u64> {
        match self {
            Self::Canonical(_)
            | Self::ArrangementGain(_)
            | Self::ArrangementPlayStart(_)
            | Self::ClipMove(_) => None,
            Self::Gain(source) => source.terminal_sequence(),
            Self::Device(source) => source.terminal_sequence(),
        }
    }
    pub(crate) fn key(&self) -> VerifiedKey {
        VerifiedKey {
            context: self.context(),
            preview: match self {
                Self::ArrangementGain(source) => {
                    Some(VerifiedPreviewKey::ArrangementGain(source.sequence()))
                }
                Self::ArrangementPlayStart(source) => {
                    Some(VerifiedPreviewKey::ArrangementPlayStart(source.sequence()))
                }
                Self::ClipMove(source) => Some(VerifiedPreviewKey::ClipMove(source.identity())),
                _ => self.preview_identity().map(VerifiedPreviewKey::Device),
            },
        }
    }
    pub(super) fn candidate_reservation_quote(
        &self,
    ) -> Result<(hex_engine::AudioCandidateReservationQuote, bool), hex_engine::AudioStorageError>
    {
        let plain = match self {
            Self::Canonical(source) => source.candidate_reservation_quote(),
            Self::Gain(source) => source.candidate_reservation_quote(),
            Self::Device(source) => source.candidate_reservation_quote(),
            Self::ArrangementGain(source) => source.reservation_quote(None),
            Self::ArrangementPlayStart(source) => source.reservation_quote(None),
            Self::ClipMove(source) => source.candidate_reservation_quote(),
        };
        match plain {
            Ok(quote) => Ok((quote, false)),
            Err(hex_engine::AudioStorageError::UnsupportedGraph) => {
                hex_engine::AudioCandidateEffects::with_host_definitions(&[], |effects| {
                    Ok(self.quote_with_effects(effects))
                })
                .map_err(|_| hex_engine::AudioStorageError::UnsupportedGraph)?
                .map(|quote| (quote, true))
            }
            Err(error) => Err(error),
        }
    }
    pub(super) fn prepare_candidate_on_control(
        &self,
        catalog: u64,
        destination: &mut hex_engine::AudioCandidatePreparation,
        builtin_effects: bool,
    ) -> Result<(), hex_engine::AudioStorageError> {
        if builtin_effects {
            return hex_engine::AudioCandidateEffects::with_host_definitions(&[], |effects| {
                Ok(self.prepare_with_effects(catalog, destination, effects))
            })
            .map_err(|_| hex_engine::AudioStorageError::UnsupportedGraph)?;
        }
        match self {
            Self::Canonical(source) => source.prepare_candidate_on_control(catalog, destination),
            Self::Gain(source) => source.prepare_candidate_on_control(catalog, destination),
            Self::Device(source) => source.prepare_candidate_on_control(catalog, destination),
            Self::ArrangementGain(source) => source.prepare_on_control(catalog, destination, None),
            Self::ArrangementPlayStart(source) => {
                source.prepare_on_control(catalog, destination, None)
            }
            Self::ClipMove(source) => source.prepare_candidate_on_control(catalog, destination),
        }
    }
    pub(super) fn quote_with_effects(
        &self,
        effects: &hex_engine::AudioCandidateEffects<'_, '_>,
    ) -> Result<hex_engine::AudioCandidateReservationQuote, hex_engine::AudioStorageError> {
        match self {
            Self::Canonical(source) => source.reservation_quote_with_effects(effects),
            Self::Gain(source) => source.reservation_quote_with_effects(effects),
            Self::Device(source) => source.reservation_quote_with_effects(effects),
            Self::ArrangementGain(source) => source.reservation_quote(Some(effects)),
            Self::ArrangementPlayStart(source) => source.reservation_quote(Some(effects)),
            Self::ClipMove(source) => source.reservation_quote_with_effects(effects),
        }
    }

    pub(super) fn prepare_with_effects(
        &self,
        catalog: u64,
        destination: &mut hex_engine::AudioCandidatePreparation,
        effects: &hex_engine::AudioCandidateEffects<'_, '_>,
    ) -> Result<(), hex_engine::AudioStorageError> {
        match self {
            Self::Canonical(source) => {
                source.prepare_candidate_with_effects_on_control(catalog, destination, effects)
            }
            Self::Gain(source) => {
                source.prepare_candidate_with_effects_on_control(catalog, destination, effects)
            }
            Self::Device(source) => {
                source.prepare_candidate_with_effects_on_control(catalog, destination, effects)
            }
            Self::ArrangementGain(source) => {
                source.prepare_on_control(catalog, destination, Some(effects))
            }
            Self::ArrangementPlayStart(source) => {
                source.prepare_on_control(catalog, destination, Some(effects))
            }
            Self::ClipMove(source) => {
                source.prepare_candidate_with_effects_on_control(catalog, destination, effects)
            }
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct PreviewWatermark {
    key: GestureKey,
    sequence: u64,
    authoring_revision: u64,
    closed: bool,
}
impl NativeAudioSink {
    pub(super) fn receive_verified_arrangement_gain(
        &mut self,
        update: VerifiedArrangementGainUpdate,
    ) -> bool {
        let source = match update {
            VerifiedArrangementGainUpdate::Cancel(source) => {
                if matches!(self.verified.preview.as_ref(), Some(VerifiedSource::ArrangementGain(active))
                    if Arc::ptr_eq(active, &source))
                {
                    self.verified.preview = None;
                    return true;
                }
                return false;
            }
            VerifiedArrangementGainUpdate::Preview(source) => source,
        };
        if self
            .desired
            .as_ref()
            .is_none_or(|canonical| !Arc::ptr_eq(canonical, source.canonical()))
        {
            return false;
        }
        if let Some(preview) = &self.verified.preview {
            if !matches!(preview, VerifiedSource::ArrangementGain(current)
                if current.sequence() < source.sequence())
            {
                return false;
            }
            // Let the previous value reach publication before replacing it;
            // Session keeps just the newest undelivered value while busy.
            let key = preview.key();
            if self.verified.last != Some(key) && self.verified.blocked != Some(key) {
                return false;
            }
        }
        let ready = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .is_some_and(|control| {
                control.status.playing.load(Acquire)
                    && !control.status.publication_in_flight()
                    && control
                        .status
                        .applied_audio_source()
                        .is_some_and(|applied| applied.context == source.canonical().context())
            });
        if !ready || self.verified.preparation.is_some() {
            return false;
        }
        self.verified.preview = Some(VerifiedSource::ArrangementGain(source));
        true
    }

    pub(super) fn receive_verified_arrangement_play_start(
        &mut self,
        update: VerifiedArrangementPlayStartUpdate,
    ) -> bool {
        let source = match update {
            VerifiedArrangementPlayStartUpdate::Cancel(source) => {
                if matches!(
                    self.verified.preview.as_ref(),
                    Some(VerifiedSource::ArrangementPlayStart(active)) if Arc::ptr_eq(active, &source)
                ) {
                    self.verified.preview = None;
                    return true;
                }
                return false;
            }
            VerifiedArrangementPlayStartUpdate::Preview(source) => source,
        };
        if self
            .desired
            .as_ref()
            .is_none_or(|canonical| !Arc::ptr_eq(canonical, source.canonical()))
        {
            return false;
        }
        if let Some(preview) = &self.verified.preview {
            if !matches!(
                preview,
                VerifiedSource::ArrangementPlayStart(current) if current.sequence() < source.sequence()
            ) {
                return false;
            }
            let key = preview.key();
            if self.verified.last != Some(key) && self.verified.blocked != Some(key) {
                return false;
            }
        }
        let ready = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .is_some_and(|control| {
                control.status.playing.load(Acquire)
                    && !control.status.publication_in_flight()
                    && control
                        .status
                        .applied_audio_source()
                        .is_some_and(|applied| applied.context == source.canonical().context())
            });
        if !ready || self.verified.preparation.is_some() {
            return false;
        }
        self.verified.preview = Some(VerifiedSource::ArrangementPlayStart(source));
        true
    }

    pub(super) fn receive_verified_gain(&mut self, source: Arc<VerifiedTrackGainSource>) {
        self.receive_verified_preview(VerifiedSource::Gain(source));
    }
    pub(super) fn receive_verified_device(&mut self, source: Arc<VerifiedDeviceParameterSource>) {
        self.receive_verified_preview(VerifiedSource::Device(source));
    }
    fn receive_verified_preview(&mut self, source: VerifiedSource) {
        let Some(canonical) = self.desired.as_ref() else {
            return;
        };
        // This is the actual source installed by canonical_changed immediately
        // before the worker projection. Equal frontend numbers grant no authority.
        if !Arc::ptr_eq(canonical, source.canonical_arc())
            || canonical.audio_mode() != DocumentAudioMode::VerifiedStreaming
        {
            return;
        }
        if let Some(identity) = source.preview_identity() {
            if self.verified.preview_watermark.is_some_and(|old| {
                identity.key.generation != old.key.generation
                    || identity.key.token < old.key.token
                    || (identity.key == old.key
                        && (old.closed
                            || identity.sequence < old.sequence
                            || identity.canonical_revision < old.authoring_revision))
            }) {
                return;
            }
            if self
                .verified
                .preview
                .as_ref()
                .and_then(|s| s.preview_identity())
                == Some(identity)
            {
                return;
            }
            self.verified.preview_watermark = Some(PreviewWatermark {
                key: identity.key,
                sequence: identity.sequence,
                authoring_revision: identity.canonical_revision,
                closed: false,
            });
            self.verified.preview = Some(source);
        } else if let Some(key) = source.terminal_key() {
            if self.verified.preview_watermark.is_some_and(|old| {
                key.generation != old.key.generation || key.token < old.key.token
            }) {
                return;
            }
            let previous = self.verified.preview_watermark.filter(|old| old.key == key);
            self.verified.preview_watermark = Some(PreviewWatermark {
                key,
                sequence: previous
                    .map_or(0, |old| old.sequence)
                    .max(source.terminal_sequence().unwrap_or(0)),
                authoring_revision: previous.map_or(canonical.context().editor_revision, |old| {
                    old.authoring_revision
                }),
                closed: true,
            });
            self.verified.preview = None;
        }
    }
}

#[cfg(all(test, feature = "allocation-probe"))]
mod tests;
