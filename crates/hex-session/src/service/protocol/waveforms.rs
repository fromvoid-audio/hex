//! Audio waveform views and canonical `ViewState` snapshot DTOs.
use super::*;

#[derive(Clone)]
pub struct AudioClipWaveform {
    pub waveform: Arc<Waveform>,
    pub offset: u64,
    pub length: u64,
    /// Original processing-root peaks for metadata-only placement gestures.
    /// Outer waveform above continues to match actual committed playback.
    pub preview_root: Option<AudioPreviewWaveform>,
    /// Neutral destination peaks and their accepted musical placement clock.
    pub neutral_musical: Option<AudioMusicalWaveform>,
    /// Peak-only transformed source before event composition and fades.
    pub event_source: Option<AudioEventSourceWaveform>,
    /// Independent sources before composition, keyed by their accepted event source IDs.
    pub event_sources: Option<Arc<AudioEventSourceWaveforms>>,
}

pub struct AudioEventSourceWaveforms {
    pub(crate) prepared: Arc<hex_engine::audio_transform::PreparedEventSources>,
    pub(crate) waveforms: Vec<Arc<Waveform>>,
}

impl AudioEventSourceWaveforms {
    /// Peak-only waveform in the source's compiled playback coordinates.
    pub fn waveform(&self, source_id: u64) -> Option<&Arc<Waveform>> {
        self.waveforms.get(self.prepared.index_of(source_id)?)
    }

    pub fn musical_clock(
        &self,
        source_id: u64,
    ) -> Option<&hex_engine::audio_transform::PreparedMusicalEventSourceClock> {
        self.prepared
            .sources()
            .get(self.prepared.index_of(source_id)?)?
            .1
            .musical_clock()
    }
}

#[derive(Clone)]
pub struct AudioEventSourceWaveform {
    pub waveform: Arc<Waveform>,
    /// Source clock for beat-domain peaks, including a retained source origin.
    pub musical_clock: Option<hex_engine::audio_transform::PreparedMusicalEventSourceClock>,
    /// Verified shared-root loop read before any outer clip fade.
    pub repeat: Option<hex_engine::PreparedAudioRepeat>,
    /// Accepted occurrence reads when playback materializes distinct or directed roots.
    pub occurrences: Option<Arc<AudioEventOccurrenceWaveforms>>,
}

/// Source peaks bound to the placement table from the same prepared revision.
pub struct AudioEventOccurrenceWaveforms {
    pub(crate) prepared: Arc<hex_engine::audio_transform::PreparedEventOccurrences>,
    pub(crate) waveforms: Vec<Arc<Waveform>>,
}

impl AudioEventOccurrenceWaveforms {
    pub fn reads(&self) -> &[hex_engine::audio_transform::PreparedEventOccurrence] {
        self.prepared.reads()
    }

    pub fn waveform(&self, index: usize) -> Option<&Arc<Waveform>> {
        self.waveforms.get(index)
    }

    pub fn directed(&self) -> Option<&hex_engine::audio_transform::PreparedDirectedEventRead> {
        self.prepared.directed()
    }
}

impl AudioEventSourceWaveform {
    pub fn frame_waveform(&self) -> Option<&Arc<Waveform>> {
        self.musical_clock.is_none().then_some(&self.waveform)
    }
}

#[derive(Clone)]
pub struct AudioMusicalWaveform {
    pub waveform: Arc<Waveform>,
    pub tempo: Arc<hex_project::TempoMap>,
}

#[derive(Clone)]
pub struct AudioPreviewWaveform {
    pub waveform: Arc<Waveform>,
    pub origin: i128,
}

/// Read-only model and cached summaries for a single committed project revision.
pub struct ViewState {
    /// Exact audio preparation source. Comparison-only authoring can advance
    /// while this retained source/context remains unchanged. Preview views cannot
    /// mint source freshness for streamed constructor publication.
    pub canonical_audio_source: Option<Arc<CanonicalAudioSourceSnapshot>>,
    /// Sealed worker proof of comparison-only authoring, never a callback ACK.
    pub comparison_audio: Option<ComparisonAudioBinding>,
    pub project: Arc<Project>,
    pub waveforms: Arc<BTreeMap<hex_project::AssetId, Arc<Waveform>>>,
    /// Peak-only original-source table; cloned handles allocate no rows or PCM.
    pub source_overviews: crate::OriginalSourceOverviews,
    /// Worker-built transformed root peaks and exact audible crop coordinates.
    pub audio_clip_waveforms: Arc<BTreeMap<hex_project::ClipId, AudioClipWaveform>>,
    /// Control-prepared MIDI clip summaries matching this project revision.
    pub midi_preview: Arc<hex_engine::MidiArrangementPreview>,
    /// Canonical curve preview; an allocation refusal is visible, never a fake empty lane.
    pub gain_preview: Result<Arc<hex_engine::GainAutomationPreview>, hex_engine::Invalid>,
    pub timeline_frames: u64,
    pub can_undo: bool,
    pub can_redo: bool,
    pub revision: u64,
    /// True after any successful model change until save or project replacement.
    /// Undo stays dirty conservatively even when it restores an earlier snapshot.
    pub unsaved: bool,
    /// Lexical absolute path associated with the current document, if saved.
    pub document_path: Option<PathBuf>,
}

impl ViewState {
    /// Whether this project's playback routes include a hosted plugin. Retained
    /// instruments without a receiving track do not own a playback endpoint.
    pub fn playback_requires_plugin_profile(&self) -> bool {
        crate::service::audio_sink::requires_plugin_profile(&self.project)
    }
}
