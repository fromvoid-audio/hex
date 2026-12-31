//! `ControlledExport` helpers and `Request` constructors and classifiers.
use super::*;

/// Fields of the one canonical export request shape: destination, optional
/// explicit frame count and the controlled render parts.
pub(in crate::service) type ExportRangeParts = (PathBuf, Option<u64>, ControlledExport);

/// Controlled render parts an admitted export job carries to the worker.
pub(in crate::service) struct ControlledExport {
    pub(in crate::service) start: u64,
    pub(in crate::service) signal: hex_export::ExportSignal,
    pub(in crate::service) control: hex_export::ExportControl,
    pub(in crate::service) format: hex_export::ExportFormat,
    pub(in crate::service) publication: ExportPublication,
    pub(in crate::service) options: hex_export::ExportOptions,
}

impl ControlledExport {
    /// The automatic whole-project Main export in the default format.
    pub(in crate::service) fn whole_main() -> Self {
        Self {
            start: 0,
            signal: hex_export::ExportSignal::Main,
            control: hex_export::ExportControl::default(),
            format: hex_export::ExportFormat::default(),
            publication: ExportPublication::CreateNew,
            options: hex_export::ExportOptions::default(),
        }
    }
}

impl Request {
    /// Box a control-side device gesture so ordinary requests stay compact.
    pub fn device_gesture(gesture: GestureRequest) -> Self {
        Self::DeviceGesture(Box::new(gesture))
    }

    /// Exact cancellation carried by a browser or catalog insertion through
    /// gesture barriers, preparation, and callback installation.
    pub fn builtin_device_insert_control(&self) -> Option<&Arc<PluginEffectControl>> {
        match self {
            Self::InsertBrowserInstrumentTrack { control, .. }
            | Self::InsertEffectBusDevice { control, .. }
            | Self::InsertNestedCatalogDevice { control, .. }
            | Self::DropBrowserDeviceOnArrangement { control, .. }
            | Self::DropNativeDevice {
                source: NativeDeviceDropSource::Browser { .. },
                control,
                ..
            } => control.as_ref(),
            Self::LoadTrackCatalogDevice { control, .. } => Some(control),
            _ => None,
        }
    }
    /// Read responses do not acknowledge ordered editor mutations.
    pub fn is_read_only_observation(&self) -> bool {
        matches!(
            self,
            Self::QueryPluginParameters(_)
                | Self::ContinueRetiringEditorReplay
                | Self::ContinuePluginParameters
                | Self::QueryPluginParameterConversion(_)
                | Self::ContinuePluginParameterConversion
                | Self::QueryFailedPluginAutomation { .. }
                | Self::InspectSealedAutomationRecovery { .. }
                | Self::QueryDeviceAutomationCloseSafety { .. }
                | Self::PreparePluginEditorClose { .. }
                | Self::PreparePausedInputMonitor { .. }
                | Self::PreviewArrangementRange { .. }
                | Self::RenderMetronomeScene { .. }
                | Self::RemoveClipSilence {
                    action: crate::remove_silence::SilenceAction::Preview { .. },
                    ..
                }
        )
    }
    /// The canonical `ExportRange` parts of an export request; `Export` is its
    /// automatic whole-project Main spelling. Other requests return `None`.
    pub(in crate::service) fn into_export_range(self) -> Option<ExportRangeParts> {
        match self {
            Request::Export(path) => Some((path, None, ControlledExport::whole_main())),
            Request::ExportRange {
                path,
                start,
                frames,
                signal,
                control,
                format,
                publication,
                options,
            } => Some((
                path,
                frames,
                ControlledExport {
                    start,
                    signal,
                    control,
                    format,
                    publication,
                    options,
                },
            )),
            _ => None,
        }
    }

    /// Control requests that must observe the completed parameter gesture.
    /// Project replacement keeps previews intact until candidate publication;
    /// only the successful `project_replaced` path retires their ownership.
    pub fn finalizes_parameter_gesture(&self) -> bool {
        matches!(
            self,
            Request::CommitMidiTake { .. }
                | Request::ReplaceClipSampleFile { .. }
                | Request::InsertProjectSample { .. }
                | Request::ChangeProjectSampleRate { .. }
                | Request::Undo
                | Request::TakeBackSplit { .. }
                | Request::ReorderTracks { .. }
                | Request::ReparentTracks { .. }
                | Request::MoveTrackDevices { .. }
                | Request::ReorderDevices { .. }
                | Request::ReorderDevicesInSection { .. }
                | Request::MoveExistingClips { .. }
                | Request::PaintMidiClip(_)
                | Request::EditArrangementSection { .. }
                | Request::SamplerEdit(SamplerEdit::History(_))
                | Request::SamplerEdit(SamplerEdit::Midi(_))
                | Request::AssignSampler { .. }
                | Request::LoadFirstSampler { .. }
                | Request::Redo
                | Request::SaveNew(_)
                | Request::CollectSamples(_)
                | Request::SaveVersion(_)
                | Request::SaveProjectAs { .. }
                | Request::SaveCurrent
                | Request::SaveCurrentWithFormatUpgrade { .. }
                | Request::SaveDefaultTemplate
                | Request::SaveDevicePreset { .. }
                | Request::SaveDeviceDefault { .. }
                | Request::SaveTrackDefault { .. }
                | Request::SaveChainPreset { .. }
                | Request::SaveDeviceUnitPreset { .. }
                | Request::SaveDeviceUnitDefault { .. }
                | Request::AppendChainPreset { .. }
                | Request::LoadPackagePreset { .. }
                | Request::LoadDevicePreset { .. }
                | Request::CompareDevice { .. }
                | Request::Export(_)
                | Request::ExportRange { .. }
                | Request::BounceArrangement { .. }
                | Request::PasteBounce { .. }
                | Request::ConvertClip { .. }
                | Request::RemoveClipSilence {
                    action: crate::remove_silence::SilenceAction::Apply { .. }
                        | crate::remove_silence::SilenceAction::Direct,
                    ..
                }
                | Request::TuningLibrary {
                    operation: crate::tuning_gesture::TuningLibraryOperation::Save { .. }
                        | crate::tuning_gesture::TuningLibraryOperation::Load { .. }
                        | crate::tuning_gesture::TuningLibraryOperation::Import { .. }
                        | crate::tuning_gesture::TuningLibraryOperation::Export { .. },
                    ..
                }
        )
    }

    pub fn plans_background_import(&self) -> bool {
        matches!(
            self,
            Self::ImportAudioBatch {
                work: crate::import_batch_decode::AudioBatchWork::Plan(_),
                ..
            }
        )
    }

    /// Construct bounded owned-path metadata without decoding on the UI thread.
    pub fn audio_batch(
        paths: Vec<PathBuf>,
        destination: AudioBatchDestination,
        context: AudioBatchContext,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        let control = Arc::new(AudioBatchControl::new(paths.len()).map_err(|e| e.to_string())?);
        Ok((
            Self::ImportAudioBatch {
                work: crate::import_batch_decode::AudioBatchWork::Inline,
                paths,
                destination,
                context,
                control: Arc::clone(&control),
                options: Default::default(),
                audition_timing: None,
            },
            control,
        ))
    }

    /// Commit one finalized recording through the existing atomic import path.
    /// The caller must validate clock alignment and source identity before passing
    /// the Arrangement start and the offset of the visible pass within the file.
    /// A stale context is refused by the worker.
    pub fn recorded_audio_take(
        path: PathBuf,
        track: hex_project::TrackId,
        start: u64,
        source_offset: u64,
        context: AudioBatchContext,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        let (mut request, control) = Self::audio_batch(
            vec![path],
            AudioBatchDestination::Track { track, start },
            context,
        )?;
        if let Self::ImportAudioBatch { options, .. } = &mut request {
            options.recording_offset = source_offset;
        }
        Ok((request, control))
    }

    /// Commit one finalized recording into an empty console cell as a clip that
    /// repeats its whole length. The caller must validate the source identity
    /// and that the cell is still empty; a stale context is refused.
    pub fn recorded_console_take(
        path: PathBuf,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        context: AudioBatchContext,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        Self::recorded_console_take_with_period(path, track, scene, context, None)
    }

    /// Keep a quantized take on its acknowledged musical period. A free
    /// take repeats exactly the number of frames actually recorded.
    pub fn recorded_console_take_with_period(
        path: PathBuf,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        context: AudioBatchContext,
        period: Option<hex_project::BeatTime>,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        let cell = crate::import_batch::ConsoleDestination::Cell { track, scene };
        let (mut request, control) =
            Self::audio_batch(vec![path], AudioBatchDestination::Console(cell), context)?;
        if let Self::ImportAudioBatch { work, options, .. } = &mut request {
            *work = crate::import_batch_decode::AudioBatchWork::Recording(
                crate::import_batch::ConsoleRecording {
                    earlier: Vec::new(),
                    frames: None,
                    scene: None,
                },
            );
            options.console_repeat = period.map_or(
                hex_project::SessionAudioRepeat::Source,
                hex_project::SessionAudioRepeat::Musical,
            );
            options.validate().map_err(|error| error.to_string())?;
        }
        Ok((request, control))
    }

    /// Commit one complete recording. Earlier cells end at the given offsets
    /// into the same file. Only the last cell joins the current playback.
    pub fn recorded_console_sequence(
        path: PathBuf,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        context: AudioBatchContext,
        period: Option<hex_project::BeatTime>,
        earlier: Vec<hex_project::CapturedAudioCell>,
        frames: u64,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        if frames == 0 || earlier.len() >= hex_project::MAX_SCENES {
            return Err("invalid length or cell count for recording".into());
        }
        let (mut request, control) =
            Self::recorded_console_take_with_period(path, track, scene, context, period)?;
        let Self::ImportAudioBatch {
            work: crate::import_batch_decode::AudioBatchWork::Recording(recording),
            ..
        } = &mut request
        else {
            return Err("could not prepare recorded audio cells".into());
        };
        recording.earlier = earlier;
        recording.frames = Some(frames);
        Ok((request, control))
    }

    /// One confirmed pass. Preserve the writer's file-to-track mapping and
    /// admit the entire row together, including the optional instrument.
    pub fn recorded_console_scene(
        files: Vec<(hex_project::TrackId, PathBuf)>,
        scene: hex_project::SceneId,
        context: AudioBatchContext,
        period: Option<hex_project::BeatTime>,
        frames: u64,
        midi: Option<crate::midi_recording::SceneMidiTake>,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        use crate::import_batch::{ConsoleDestination, ConsoleRecording, console::SceneRecording};
        let Some(&(track, _)) = files.first() else {
            return Err("scene recording needs an audio file".into());
        };
        // At most four physical input pairs and one routed print.
        if files.len() > 5
            || frames == 0
            || files.iter().enumerate().any(|(i, (id, path))| {
                files[..i]
                    .iter()
                    .any(|(other, file)| other == id || file == path)
            })
        {
            return Err("invalid or duplicate scene recording destination".into());
        }
        let (tracks, paths) = files.into_iter().unzip();
        let destination = AudioBatchDestination::Console(ConsoleDestination::Cell { track, scene });
        let (mut request, control) = Self::audio_batch(paths, destination, context)?;
        if let Self::ImportAudioBatch { work, options, .. } = &mut request {
            *work = crate::import_batch_decode::AudioBatchWork::Recording(ConsoleRecording {
                earlier: Vec::new(),
                frames: Some(frames),
                scene: Some(Box::new(SceneRecording { tracks, midi })),
            });
            options.console_repeat = period.map_or(
                hex_project::SessionAudioRepeat::Source,
                hex_project::SessionAudioRepeat::Musical,
            );
            options.validate().map_err(|error| error.to_string())?;
        }
        Ok((request, control))
    }

    /// Preserve the captured authored frame while monitoring the imported
    /// source from its beginning on the applied output's clock.
    pub fn browser_audio_batch(
        path: PathBuf,
        track: hex_project::TrackId,
        start: u64,
        context: AudioBatchContext,
        audition_timing: Option<hex_engine::playback::BrowserAuditionTiming>,
    ) -> Result<(Self, Arc<AudioBatchControl>), String> {
        let (mut request, control) = Self::audio_batch(
            vec![path],
            AudioBatchDestination::Track { track, start },
            context,
        )?;
        if let Self::ImportAudioBatch {
            audition_timing: captured,
            ..
        } = &mut request
        {
            *captured = audition_timing;
        }
        Ok((request, control))
    }

    pub fn is_project_open(&self) -> bool {
        matches!(
            self,
            Self::NewWithAudioMode { .. }
                | Self::OpenWithAudioMode { .. }
                | Self::Open(_)
                | Self::OpenWith { .. }
        )
    }
}
