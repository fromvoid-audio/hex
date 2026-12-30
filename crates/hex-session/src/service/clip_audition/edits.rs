//! Arrangement clip audition proposals and their canonical edit commands.

use super::*;

/// One browser result for the captured instrument in the current revision.
/// The worker resolves its state and owns decoding, staging and cancellation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerFileAudition {
    pub context: hex_engine::AudioSourceContext,
    pub owner: hex_project::InstrumentAssetOwner,
    pub device: hex_project::DeviceId,
    pub path: PathBuf,
}

/// One external file held against an exact arrangement revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementFileAudition {
    pub context: hex_engine::AudioSourceContext,
    pub clip: ClipId,
    pub event: Option<u64>,
    pub expected_asset: hex_project::AssetId,
    pub path: PathBuf,
}

impl ArrangementFileAudition {
    pub fn request(self) -> Request {
        Request::ReplaceClipSampleFile {
            project_generation: self.context.project_generation,
            revision: self.context.editor_revision,
            clip: self.clip,
            event: self.event.map(hex_project::AudioEventSampleTarget::Replace),
            expected_asset: self.expected_asset,
            path: self.path,
        }
    }
}

/// A resident sample choice against one arrangement revision. The media bank
/// retains both assets. Audition never changes project ownership or history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrangementSampleAudition {
    pub context: hex_engine::AudioSourceContext,
    pub clip: ClipId,
    pub event: Option<u64>,
    pub expected_asset: hex_project::AssetId,
    pub asset: hex_project::AssetId,
}

impl ArrangementSampleAudition {
    pub fn command(self) -> Command {
        Command::from(hex_project::ClipCommand::ReplaceAudioClipAsset {
            clip: self.clip,
            event: self.event.map(hex_project::AudioEventSampleTarget::Replace),
            expected_asset: self.expected_asset,
            asset: self.asset,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrangementStretchAudition {
    pub context: hex_engine::AudioSourceContext,
    pub clip: hex_project::ClipId,
    pub edge: hex_project::TrimEdge,
    pub frame: u64,
}

/// The exact clip play-start edit being auditioned against an authored revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrangementPlayStartAudition {
    pub context: hex_engine::AudioSourceContext,
    pub edit: PlayStartEdit,
}

/// Latest gain, fade or pitch gesture against one authored revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementGainAudition {
    pub context: hex_engine::AudioSourceContext,
    pub edit: GainEdit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GainEdit {
    /// Pitch shares the scalar audition lane, including selection and release custody.
    Pitch {
        clip: ClipId,
        cents: i16,
    },
    SelectionPitch {
        clips: Arc<[ClipId]>,
        cents: i16,
    },
    Fade {
        clip: ClipId,
        fade: hex_project::ClipFade,
    },
    FadeTrim {
        clip: ClipId,
        edge: hex_project::TrimEdge,
        frame: u64,
    },
    SelectionFade {
        clips: Arc<[ClipId]>,
        edit: hex_project::ClipFadeEdit,
    },
    EventFade {
        clip: ClipId,
        event: u64,
        fade: Option<hex_project::AudioEventFade>,
    },
    EventFadeTrim {
        clip: ClipId,
        event: u64,
        start: u64,
        end: u64,
    },
    Clip {
        clip: ClipId,
        gain: hex_project::ClipGain,
    },
    Selection {
        clips: Arc<[ClipId]>,
        millidb: i32,
    },
    /// Gains in timeline order. The identities stay fixed throughout a drag.
    Events {
        clip: ClipId,
        gains: Arc<[(u64, hex_project::ClipGain)]>,
    },
    Event {
        clip: ClipId,
        sources: Arc<[u64]>,
        event: u64,
        gain: hex_project::ClipGain,
    },
}

impl GainEdit {
    /// The held preview and ordinary release must execute the same validated edit.
    pub fn command(&self) -> Command {
        use hex_project::{AudioEventEdit, ClipCommand};
        match self {
            Self::Pitch { clip, cents } => ClipCommand::SetAudioClipPitch {
                clip: *clip,
                cents: *cents,
            }
            .into(),
            Self::SelectionPitch { clips, cents } => ClipCommand::EditClips {
                clips: clips.to_vec(),
                edit: hex_project::ClipEdit::PitchBy { cents: *cents },
            }
            .into(),
            Self::Fade { clip, fade } => Command::from(ClipCommand::SetClipFadeEnvelope {
                clip: *clip,
                fade: *fade,
            }),
            Self::FadeTrim { clip, edge, frame } => Command::from(ClipCommand::TrimClipFadeEdge {
                clip: *clip,
                edge: *edge,
                frame: *frame,
            }),
            Self::SelectionFade { clips, edit } => Command::from(ClipCommand::EditClips {
                clips: clips.to_vec(),
                edit: hex_project::ClipEdit::Fade(*edit),
            }),
            Self::EventFade { clip, event, fade } => Command::from(ClipCommand::EditAudioEvents {
                clip: *clip,
                operation: AudioEventEdit::SetFade {
                    event: *event,
                    fade: *fade,
                },
            }),
            Self::EventFadeTrim {
                clip,
                event,
                start,
                end,
            } => Command::from(ClipCommand::EditAudioEvents {
                clip: *clip,
                operation: AudioEventEdit::TrimFade {
                    event: *event,
                    start: *start,
                    end: *end,
                },
            }),
            Self::Clip { clip, gain } => {
                Command::from(hex_project::ClipCommand::SetAudioClipGain {
                    clip: *clip,
                    millidb: gain.millidb(),
                })
            }
            Self::Selection { clips, millidb } => {
                Command::from(hex_project::ClipCommand::EditClips {
                    clips: clips.to_vec(),
                    edit: hex_project::ClipEdit::GainBy { millidb: *millidb },
                })
            }
            Self::Events { clip, gains } => Command::from(ClipCommand::EditAudioEvents {
                clip: *clip,
                operation: AudioEventEdit::SetGains {
                    gains: gains.to_vec(),
                },
            }),
            Self::Event {
                clip,
                sources,
                event,
                gain,
            } => Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip: *clip,
                operation: if sources.is_empty() {
                    hex_project::AudioEventEdit::SetGain {
                        event: *event,
                        gain: *gain,
                    }
                } else {
                    hex_project::AudioEventEdit::SetRetainedGain {
                        sources: sources.to_vec(),
                        event: *event,
                        gain: *gain,
                    }
                },
            }),
        }
    }

    pub(in crate::service) fn valid(&self) -> bool {
        match self {
            Self::SelectionPitch { clips, .. }
            | Self::Selection { clips, .. }
            | Self::SelectionFade { clips, .. } => {
                !clips.is_empty() && clips.len() <= hex_project::MAX_CLIPS
            }
            Self::Events { gains, .. } => {
                !gains.is_empty() && gains.len() <= hex_project::MAX_AUDIO_EVENTS
            }
            Self::Event { sources, .. } => sources.len() <= hex_project::MAX_RETAINED_AUDIO_DEPTH,
            Self::Pitch { .. }
            | Self::Clip { .. }
            | Self::Fade { .. }
            | Self::FadeTrim { .. }
            | Self::EventFade { .. }
            | Self::EventFadeTrim { .. } => true,
        }
    }

    pub(super) fn same_gesture(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pitch { clip: a, .. }, Self::Pitch { clip: b, .. })
            | (Self::Fade { clip: a, .. }, Self::Fade { clip: b, .. })
            | (Self::Clip { clip: a, .. }, Self::Clip { clip: b, .. }) => a == b,
            (
                Self::FadeTrim {
                    clip: a, edge: x, ..
                },
                Self::FadeTrim {
                    clip: b, edge: y, ..
                },
            ) => (a, x) == (b, y),
            (
                Self::EventFade {
                    clip: a, event: x, ..
                },
                Self::EventFade {
                    clip: b, event: y, ..
                },
            )
            | (
                Self::EventFadeTrim {
                    clip: a, event: x, ..
                },
                Self::EventFadeTrim {
                    clip: b, event: y, ..
                },
            ) => (a, x) == (b, y),
            (Self::SelectionPitch { clips: a, .. }, Self::SelectionPitch { clips: b, .. })
            | (Self::SelectionFade { clips: a, .. }, Self::SelectionFade { clips: b, .. })
            | (Self::Selection { clips: a, .. }, Self::Selection { clips: b, .. }) => a == b,
            (Self::Events { clip: a, gains: x }, Self::Events { clip: b, gains: y }) => {
                a == b && x.iter().map(|g| g.0).eq(y.iter().map(|g| g.0))
            }
            (
                Self::Event {
                    clip: a,
                    sources: sa,
                    event: ea,
                    ..
                },
                Self::Event {
                    clip: b,
                    sources: sb,
                    event: eb,
                    ..
                },
            ) => (a, sa, ea) == (b, sb, eb),
            _ => false,
        }
    }

    pub(super) fn matches_release(&self, command: &Command) -> bool {
        use hex_project::{AudioEventEdit, ClipCommand};
        let Some(command) = command.as_clip() else {
            return false;
        };
        match (self, command) {
            (
                Self::FadeTrim {
                    clip: a, edge: x, ..
                },
                ClipCommand::TrimClipFadeEdge {
                    clip: b, edge: y, ..
                },
            ) => (a, x) == (b, y),
            (
                Self::EventFade {
                    clip: a, event: x, ..
                },
                ClipCommand::EditAudioEvents {
                    clip: b,
                    operation: AudioEventEdit::SetFade { event: y, .. },
                },
            )
            | (
                Self::EventFadeTrim {
                    clip: a, event: x, ..
                },
                ClipCommand::EditAudioEvents {
                    clip: b,
                    operation: AudioEventEdit::TrimFade { event: y, .. },
                },
            ) => (a, x) == (b, y),
            (
                Self::SelectionFade { clips: a, .. },
                ClipCommand::EditClips {
                    clips: b,
                    edit: hex_project::ClipEdit::Fade(_),
                },
            ) => a.as_ref() == b,
            (
                Self::SelectionPitch { clips: a, .. },
                ClipCommand::EditClips {
                    clips: b,
                    edit: hex_project::ClipEdit::PitchBy { .. },
                },
            ) => a.as_ref() == b,
            (Self::Pitch { clip: a, .. }, ClipCommand::SetAudioClipPitch { clip: b, .. })
            | (Self::Fade { clip: a, .. }, ClipCommand::SetClipFadeEnvelope { clip: b, .. })
            | (Self::Clip { clip: a, .. }, ClipCommand::SetAudioClipGain { clip: b, .. }) => a == b,
            (
                Self::Selection { clips: a, .. },
                ClipCommand::EditClips {
                    clips: b,
                    edit: hex_project::ClipEdit::GainBy { .. },
                },
            ) => a.as_ref() == b,
            (
                Self::Events { clip: a, gains: x },
                ClipCommand::EditAudioEvents {
                    clip: b,
                    operation: AudioEventEdit::SetGains { gains: y },
                },
            ) => a == b && x.iter().map(|g| g.0).eq(y.iter().map(|g| g.0)),
            (
                Self::Event {
                    clip: a,
                    sources,
                    event: ea,
                    ..
                },
                ClipCommand::EditAudioEvents {
                    clip: b,
                    operation: AudioEventEdit::SetGain { event: eb, .. },
                },
            ) => a == b && sources.is_empty() && ea == eb,
            (
                Self::Event {
                    clip: a,
                    sources: sa,
                    event: ea,
                    ..
                },
                ClipCommand::EditAudioEvents {
                    clip: b,
                    operation:
                        AudioEventEdit::SetRetainedGain {
                            sources: sb,
                            event: eb,
                            ..
                        },
                },
            ) => a == b && sa.as_ref() == sb && ea == eb,
            _ => false,
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        let payload = match self {
            Self::Pitch { .. }
            | Self::Clip { .. }
            | Self::Fade { .. }
            | Self::FadeTrim { .. }
            | Self::EventFade { .. }
            | Self::EventFadeTrim { .. } => return 0,
            Self::SelectionPitch { clips, .. }
            | Self::Selection { clips, .. }
            | Self::SelectionFade { clips, .. } => std::mem::size_of_val(clips.as_ref()),
            Self::Events { gains, .. } => std::mem::size_of_val(gains.as_ref()),
            Self::Event { sources, .. } => std::mem::size_of_val(sources.as_ref()),
        };
        payload.saturating_add(2 * std::mem::size_of::<usize>())
    }
}

/// A resident-playback clip move or copy. Callers freeze the full selection
/// and reuse its allocation as the pointer target changes. Project validation
/// owns destination, duplicate-ID and clip compatibility checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementMoveAudition {
    pub context: hex_engine::AudioSourceContext,
    /// Gesture identity and monotonically increasing target sequence, supplied
    /// by the control-side caller; neither is an audio application receipt.
    pub gesture: u64,
    pub sequence: u64,
    pub clips: Arc<[ClipId]>,
    pub anchor: ClipId,
    pub destination: ArrangementMoveDestination,
    pub position: hex_project::ClipGroupPosition,
    pub mode: ArrangementMoveMode,
}

/// Destination data is captured once on the control side, before preparation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArrangementMoveDestination {
    /// Silence the frozen selection without auditioning a prospective drop.
    Lifted,
    Existing(hex_project::TrackId),
    NewTrack(NewTrackMoveDestination),
}

/// Validated bounded inputs for the existing canonical new-track commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTrackMoveDestination {
    pub(super) name: Arc<str>,
    pub(super) before_track: Option<hex_project::TrackId>,
    pub(super) gain_bits: u32,
}

impl NewTrackMoveDestination {
    /// Captures a valid track name, insertion anchor, and finite initial gain.
    /// Returns `None` when the name or gain is outside the project contract.
    pub fn new(
        name: Arc<str>,
        before_track: Option<hex_project::TrackId>,
        gain: f32,
    ) -> Option<Self> {
        if name.trim().is_empty()
            || name.len() > hex_project::MAX_NAME_BYTES
            || name.chars().any(char::is_control)
            || !gain.is_finite()
            || !(0.0..=2.0).contains(&gain)
        {
            return None;
        }
        Some(Self {
            name,
            before_track,
            gain_bits: gain.to_bits(),
        })
    }
}

/// Scalar destination sufficient to correlate callback-applied placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipMovePreviewDestination {
    /// The selection is temporarily absent from playback.
    Lifted,
    Existing(hex_project::TrackId),
    NewTrack {
        before_track: Option<hex_project::TrackId>,
    },
}
impl ClipMovePreviewDestination {
    /// Returns the existing track, if the applied destination is not new.
    pub fn existing_track(self) -> Option<hex_project::TrackId> {
        match self {
            Self::Existing(track) => Some(track),
            Self::Lifted | Self::NewTrack { .. } => None,
        }
    }
}

/// Selects the same authored placement semantics used by the eventual drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrangementMoveMode {
    /// Move the existing identities.
    Move,
    /// Create independent copies.
    Copy,
    /// Create linked aliases.
    AliasCopy,
}

/// Scalar correlation for one submitted clip-move preview. The actual
/// callback audio revision and output identity remain separate witnesses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipMovePreviewIdentity {
    pub context: hex_engine::AudioSourceContext,
    pub gesture: u64,
    pub sequence: u64,
    /// The anchor placement represented by this publication, in project units.
    pub destination: ClipMovePreviewDestination,
    pub position: hex_project::ClipGroupPosition,
    pub mode: ArrangementMoveMode,
}

/// Bounded worker-to-host metadata; acceptance is not callback application.
pub enum VerifiedClipMoveUpdate {
    Preview(Arc<VerifiedClipMoveSource>),
    Released {
        canonical: Arc<CanonicalAudioSourceSnapshot>,
        identity: ClipMovePreviewIdentity,
    },
    Cancelled {
        canonical: Arc<CanonicalAudioSourceSnapshot>,
        identity: ClipMovePreviewIdentity,
    },
}

impl ArrangementMoveAudition {
    pub fn identity(&self) -> ClipMovePreviewIdentity {
        ClipMovePreviewIdentity {
            context: self.context,
            gesture: self.gesture,
            sequence: self.sequence,
            destination: match &self.destination {
                ArrangementMoveDestination::Lifted => ClipMovePreviewDestination::Lifted,
                ArrangementMoveDestination::Existing(track) => {
                    ClipMovePreviewDestination::Existing(*track)
                }
                ArrangementMoveDestination::NewTrack(track) => {
                    ClipMovePreviewDestination::NewTrack {
                        before_track: track.before_track,
                    }
                }
            },
            position: self.position,
            mode: self.mode,
        }
    }
    pub(in crate::service) fn valid(&self) -> bool {
        (!matches!(self.destination, ArrangementMoveDestination::Lifted)
            || self.mode == ArrangementMoveMode::Move)
            && !self.clips.is_empty()
            && self.clips.len() <= hex_project::MAX_CLIPS
            && self.clips.contains(&self.anchor)
            && (!matches!(self.destination, ArrangementMoveDestination::NewTrack(_))
                || self.clips.len() == 1)
    }
}

/// Clip-local marker edits admitted to the Arrangement audition lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayStartEdit {
    MidiSlide {
        clip: ClipId,
        ticks: i64,
    },
    AudioSlide {
        clip: ClipId,
        ticks: i64,
    },
    Audio {
        clip: ClipId,
        position: u64,
    },
    AudioSourcePhase {
        clip: ClipId,
        phase: u64,
    },
    AudioTrimStart {
        clip: ClipId,
        start: u64,
        duration: u64,
        source_offset: u64,
        source_length: u64,
    },
    MidiRegion {
        clip: ClipId,
        source_start: hex_project::BeatTime,
    },
    MidiSource {
        clip: ClipId,
        source_length: hex_project::BeatTime,
        source_start: hex_project::BeatTime,
        loop_start: hex_project::BeatTime,
        loop_end: hex_project::BeatTime,
        looping: bool,
        length: hex_project::BeatTime,
    },
}

impl PlayStartEdit {
    /// Reuse the audio inspector's choice of canonical play-start edit for its preview.
    pub fn from_audio_command(command: &Command) -> Option<Self> {
        use hex_project::ClipCommand;
        match command.as_clip()? {
            ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::Slide { ticks },
            } => Some(Self::AudioSlide {
                clip: *clip,
                ticks: *ticks,
            }),
            ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::PlayStart { position },
            } => Some(Self::Audio {
                clip: *clip,
                position: *position,
            }),
            ClipCommand::SetClipSourcePhase { clip, phase } => Some(Self::AudioSourcePhase {
                clip: *clip,
                phase: *phase,
            }),
            ClipCommand::TrimClip {
                clip,
                start,
                duration,
                source_offset,
                source_length,
            } => Some(Self::AudioTrimStart {
                clip: *clip,
                start: *start,
                duration: *duration,
                source_offset: *source_offset,
                source_length: *source_length,
            }),
            _ => None,
        }
    }

    /// Reuse the MIDI ruler's choice of canonical edit for its preview.
    pub fn from_midi_command(command: &Command) -> Option<Self> {
        use hex_project::MidiCommand;
        match command.as_midi()? {
            MidiCommand::ResizeMidiClipView {
                clip,
                operation: hex_project::MidiViewResizeOperation::Slide { ticks },
            } => Some(Self::MidiSlide {
                clip: *clip,
                ticks: *ticks,
            }),
            MidiCommand::ResizeMidiClipView {
                clip,
                operation: hex_project::MidiViewResizeOperation::PlayStart { source_start },
            } => Some(Self::MidiRegion {
                clip: *clip,
                source_start: *source_start,
            }),
            MidiCommand::SetMidiClipSource {
                clip,
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
                length,
            } => Some(Self::MidiSource {
                clip: *clip,
                source_length: *source_length,
                source_start: *source_start,
                loop_start: *loop_start,
                loop_end: *loop_end,
                looping: *looping,
                length: *length,
            }),
            _ => None,
        }
    }

    pub(super) fn from_command(command: &Command) -> Option<Self> {
        Self::from_audio_command(command).or_else(|| Self::from_midi_command(command))
    }

    pub fn clip(self) -> ClipId {
        match self {
            Self::Audio { clip, .. }
            | Self::AudioSlide { clip, .. }
            | Self::MidiSlide { clip, .. }
            | Self::AudioSourcePhase { clip, .. }
            | Self::AudioTrimStart { clip, .. }
            | Self::MidiRegion { clip, .. }
            | Self::MidiSource { clip, .. } => clip,
        }
    }

    pub(super) fn command(self) -> Command {
        match self {
            Self::AudioSlide { clip, ticks } => {
                Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::Slide { ticks },
                })
            }
            Self::MidiSlide { clip, ticks } => {
                Command::from(hex_project::MidiCommand::ResizeMidiClipView {
                    clip,
                    operation: hex_project::MidiViewResizeOperation::Slide { ticks },
                })
            }
            Self::Audio { clip, position } => {
                Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::PlayStart { position },
                })
            }
            Self::AudioSourcePhase { clip, phase } => {
                Command::from(hex_project::ClipCommand::SetClipSourcePhase { clip, phase })
            }
            Self::AudioTrimStart {
                clip,
                start,
                duration,
                source_offset,
                source_length,
            } => Command::from(hex_project::ClipCommand::TrimClip {
                clip,
                start,
                duration,
                source_offset,
                source_length,
            }),
            Self::MidiRegion { clip, source_start } => {
                Command::from(hex_project::MidiCommand::ResizeMidiClipView {
                    clip,
                    operation: hex_project::MidiViewResizeOperation::PlayStart { source_start },
                })
            }
            Self::MidiSource {
                clip,
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
                length,
            } => Command::from(hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
                length,
            }),
        }
    }
}

/// Only the two variation shapes can cross into resident audition. The
/// preview and commit derive from the same immutable proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementVariationAudition {
    pub context: hex_engine::AudioSourceContext,
    pub clip: ClipId,
    pub edit: ClipVariation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipVariation {
    Audio { cents: i16, millidb: i32 },
    Midi(std::sync::Arc<[hex_project::MidiNoteUpdate]>),
}

impl ArrangementVariationAudition {
    pub fn command(&self) -> Command {
        match &self.edit {
            ClipVariation::Audio { cents, millidb } => hex_project::ClipCommand::EditClips {
                clips: vec![self.clip],
                edit: hex_project::ClipEdit::PitchAndGain {
                    cents: *cents,
                    millidb: *millidb,
                },
            }
            .into(),
            ClipVariation::Midi(notes) => hex_project::MidiCommand::UpdateMidiNotes {
                clip: self.clip,
                notes: notes.to_vec(),
            }
            .into(),
        }
    }

    pub(super) fn matches(&self, command: &Command) -> bool {
        match &self.edit {
            ClipVariation::Audio { cents, millidb } => {
                matches!(command.as_clip(),Some(hex_project::ClipCommand::EditClips{clips,edit:hex_project::ClipEdit::PitchAndGain{cents:c,millidb:g}}) if clips.as_slice()==[self.clip] && c==cents && g==millidb)
            }
            ClipVariation::Midi(expected) => {
                matches!(command.as_midi(),Some(hex_project::MidiCommand::UpdateMidiNotes{clip,notes}) if *clip==self.clip && notes.as_slice()==expected.as_ref())
            }
        }
    }
}

/// A held Arrangement envelope. The worker validates the target against
/// this exact source context before preparing an ephemeral graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementAutomationAudition {
    pub context: hex_engine::AudioSourceContext,
    /// The track inside a group whose own lane this is.
    pub track: Option<hex_project::TrackId>,
    pub device: hex_project::DeviceId,
    pub target: hex_lattice_contract::DeviceAutomationTarget,
    pub vst3_class: Option<[u8; 16]>,
    pub points: Arc<[hex_project::AutomationPoint]>,
}
