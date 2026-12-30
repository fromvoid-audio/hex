//! Bounded control-side playback-rate window decoding and caching for grouped
//! audio clips whose retained roots reference file-backed (`VerifiedAudioFile`)
//! assets.
//!
//! No whole-file resident decode is performed: only the bounded source spans
//! actually read by grouped roots are decoded through `VerifiedWavReader`
//! (reopening under the captured page manifest) and `ResamplePlan` when
//! `source_rate != project_rate`.
use super::{DocumentAudioMode, MediaBank, VerifiedAudioFile};
use hex_engine::{
    Audio, Frame, Invalid,
    audio_transform::{
        AudioTransformPreparation, PreparedAudioWindow, SourceWindows, group_leaf_source_window,
        merge_source_windows, source_window_staging_frames,
    },
};
use hex_media::{ImportError, ResampleKernel, ResamplePlan, ResampleVersion, VerifiedWavReader};
use hex_project::{AssetId, MAX_AUDIO_DOMAIN_FRAMES, Project};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

// Retain at most half the staging allowance between edits. Cached windows
// share their sample storage with the prepared table.
fn window_cache_bytes(derived_limit: usize) -> usize {
    derived_limit / 8
}

const MAX_GROUP_WINDOW_CACHE_ENTRIES: usize = 256;
const COALESCE_GAP_FRAMES: u64 = 4_096;

struct CachedWindow {
    asset: AssetId,
    file: VerifiedAudioFile,
    window: PreparedAudioWindow,
    bytes: usize,
}

/// Control-worker bounded cache of verified playback-rate windows decoded for
/// grouped audio compilation and waveform previews. Never accessed from the
/// audio callback.
pub(crate) struct GroupWindowCache {
    limit: usize,
    entries: VecDeque<CachedWindow>,
    bytes: usize,
}

impl Default for GroupWindowCache {
    fn default() -> Self {
        Self {
            limit: window_cache_bytes(hex_engine::audio_transform::retained_audio_limit_bytes()),
            entries: VecDeque::new(),
            bytes: 0,
        }
    }
}

impl GroupWindowCache {
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn find_covering(
        &self,
        asset: AssetId,
        file: &VerifiedAudioFile,
        start: u64,
        end: u64,
    ) -> Option<PreparedAudioWindow> {
        self.entries
            .iter()
            .find(|entry| {
                entry.asset == asset
                    && entry.file == *file
                    && entry.window.offset() <= start
                    && end <= entry.window.end()
            })
            .map(|entry| entry.window.clone())
    }

    fn insert(&mut self, asset: AssetId, file: VerifiedAudioFile, window: PreparedAudioWindow) {
        let Some(bytes) = window
            .audio()
            .pcm_capacity_frames()
            .checked_mul(std::mem::size_of::<Frame>())
        else {
            return;
        };
        if bytes > self.limit {
            return;
        }
        while !self.entries.is_empty()
            && (self
                .bytes
                .checked_add(bytes)
                .is_none_or(|total| total > self.limit)
                || self.entries.len() >= MAX_GROUP_WINDOW_CACHE_ENTRIES)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(evicted.bytes);
            }
        }
        if self.entries.try_reserve(1).is_err() {
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push_back(CachedWindow {
            asset,
            file,
            window,
            bytes,
        });
    }
}

/// Decode (or reuse cached) bounded playback-rate windows for streamed retained
/// grouped audio roots and — in `DocumentAudioMode::Resident` — non-grouped
/// file-backed clips requiring resident transform preparation (audio events,
/// pitch, warp, source-envelope, fades, placement, or directed content).
/// Returns `Ok(None)` when no eligible clips reference verified file-backed assets.
pub(crate) fn prepare_group_source_windows(
    project: &Project,
    media: &MediaBank,
) -> Result<Option<SourceWindows>, Invalid> {
    prepare_with_limit(project, media, source_window_staging_frames())
}

fn prepare_with_limit(
    project: &Project,
    media: &MediaBank,
    staging: u64,
) -> Result<Option<SourceWindows>, Invalid> {
    let cancel = &media.shutdown;
    if media.verified.is_empty() {
        return Ok(None);
    }
    let allow_clip_windows = media.audio_mode == DocumentAudioMode::Resident;
    let mut ranges = WindowRanges::new();
    let mut anchor_assets: BTreeSet<AssetId> = BTreeSet::new();

    for clip in crate::audio_sources::audio_placements(project) {
        if !clip.has_retained_audio_roots() {
            if !allow_clip_windows {
                continue;
            }
            let asset_id = clip.asset();
            if project.asset_offline(asset_id) || media.resident.contains_key(&asset_id) {
                continue;
            }
            let Some(file) = media.verified.get(&asset_id) else {
                continue;
            };
            let Some(asset) = project.asset(asset_id) else {
                continue;
            };
            if !AudioTransformPreparation::clip_requires_resident_source(clip) {
                continue;
            }
            if super::plain_pitch_requirement(project, clip).is_some() {
                continue;
            }
            let long_streamed_warp = clip.audio_edit().is_some_and(|edit| {
                (clip.duration() > MAX_AUDIO_DOMAIN_FRAMES
                    || asset.playback_frames() > MAX_AUDIO_DOMAIN_FRAMES)
                    && (edit.is_streamed_granular_root()
                        || hex_engine::audio_transform::streamed_repitch_map(
                            edit,
                            project.tempo_map(),
                            asset.playback_frames(),
                            cancel,
                        )
                        .is_ok())
            });
            if long_streamed_warp {
                continue;
            }
            if !file.matches_asset(asset, project.sample_rate()) {
                return Err(Invalid("audio source facts differ from project"));
            }
            match group_leaf_source_window(clip, project.tempo_map(), asset.playback_frames())? {
                Some((start, end)) => {
                    let list = ranges.entry(asset_id).or_default();
                    list.try_reserve(1)
                        .map_err(|_| Invalid("audio window plan allocation failed"))?;
                    list.push((start, end));
                }
                None => {
                    anchor_assets.insert(asset_id);
                }
            }
            continue;
        }
        if project.asset_offline(clip.asset())
            || clip
                .retained_audio_roots()
                .any(|root| project.asset_offline(root.clip.asset()))
        {
            continue;
        }
        for root in clip.retained_audio_roots() {
            let asset_id = root.clip.asset();
            if media.resident.contains_key(&asset_id) {
                continue;
            }
            let Some(file) = media.verified.get(&asset_id) else {
                continue;
            };
            let Some(asset) = project.asset(asset_id) else {
                continue;
            };
            if !file.matches_asset(asset, project.sample_rate()) {
                return Err(Invalid("grouped audio source facts differ from project"));
            }
            if root.clip.has_retained_audio_roots() {
                anchor_assets.insert(asset_id);
                continue;
            }
            match group_leaf_source_window(&root.clip, &root.tempo, asset.playback_frames())? {
                Some((start, end)) => {
                    let list = ranges.entry(asset_id).or_default();
                    list.try_reserve(1)
                        .map_err(|_| Invalid("grouped audio window plan allocation failed"))?;
                    list.push((start, end));
                }
                None => {
                    anchor_assets.insert(asset_id);
                }
            }
        }
    }

    for asset_id in anchor_assets {
        if ranges.get(&asset_id).is_none_or(Vec::is_empty)
            && let Some(asset) = project.asset(asset_id)
            && asset.playback_frames() > 0
        {
            ranges.entry(asset_id).or_default().push((0, 1));
        }
    }

    if ranges.is_empty() {
        return Ok(None);
    }

    if !coalesce_group_ranges(&mut ranges, staging)? {
        // Keep only verified bindings and ranges until the compiler actually
        // needs each source. Do not retain newly charged PCM in the media cache.
        let files = ranges
            .keys()
            .map(|&id| (id, media.verified[&id].clone()))
            .collect::<BTreeMap<_, _>>();
        let shutdown = Arc::clone(&media.shutdown);
        let cache = Arc::clone(&media.group_windows);
        let recent = std::sync::Mutex::new(GroupWindowCache {
            limit: usize::try_from(staging / 2)
                .unwrap_or(usize::MAX)
                .saturating_mul(std::mem::size_of::<Frame>()),
            ..GroupWindowCache::default()
        });
        return Ok(Some(SourceWindows::Deferred(Box::new(
            move |transforms, id, needed| {
                let Some(list) = ranges.get(&id) else {
                    return Ok(None);
                };
                if shutdown.load(Ordering::Acquire) {
                    return Err(Invalid("audio preparation cancelled"));
                }
                let file = &files[&id];
                let &(start, end) = list
                    .iter()
                    .find(|&&(a, b)| needed.is_none_or(|(x, y)| a <= x && y <= b))
                    .ok_or(Invalid("grouped audio source window does not cover clip"))?;
                for store in [&*cache, &recent] {
                    if let Some(window) = store
                        .lock()
                        .map_err(|_| Invalid("grouped audio window cache unavailable"))?
                        .find_covering(id, file, start, end)
                    {
                        return Ok(Some(window));
                    }
                }
                let mut reader = open_verified_reader(file, &shutdown)?;
                let len = usize::try_from(end - start)
                    .map_err(|_| Invalid("grouped audio window size overflow"))?;
                let window =
                    transforms.load_source_window(file.project_rate(), start, len, || {
                        decode_verified_window(&mut reader, file, start, end, &shutdown)
                    })?;
                recent
                    .lock()
                    .map_err(|_| Invalid("grouped audio window cache unavailable"))?
                    .insert(id, file.clone(), window.clone());
                Ok(Some(window))
            },
        ))));
    }

    // A miss must not evict later hits in this pass. Stage only cacheable
    // references to the decoded windows, without holding the lock during I/O.
    let mut pending = GroupWindowCache::default();
    let mut prepared_map: BTreeMap<AssetId, Vec<PreparedAudioWindow>> = BTreeMap::new();
    for (asset_id, list) in ranges {
        let file = media
            .verified
            .get(&asset_id)
            .ok_or(Invalid("grouped audio source missing"))?;
        let mut reader: Option<VerifiedWavReader> = None;
        let mut asset_windows = Vec::new();
        asset_windows
            .try_reserve_exact(list.len())
            .map_err(|_| Invalid("grouped audio window table allocation failed"))?;

        for (start, end) in list {
            if cancel.load(Ordering::Acquire) {
                return Err(Invalid("audio preparation cancelled"));
            }
            let cached = {
                let cache = media
                    .group_windows
                    .lock()
                    .map_err(|_| Invalid("grouped audio window cache unavailable"))?;
                cache.find_covering(asset_id, file, start, end)
            };
            if let Some(window) = cached {
                asset_windows.push(window);
                continue;
            }
            let active_reader = match reader.as_mut() {
                Some(existing) => existing,
                None => {
                    let opened = open_verified_reader(file, cancel)?;
                    reader.insert(opened)
                }
            };
            let frames = decode_verified_window(active_reader, file, start, end, cancel)?;
            let window = PreparedAudioWindow::new(start, Audio::new(file.project_rate(), frames)?)?;
            pending.insert(asset_id, file.clone(), window.clone());
            asset_windows.push(window);
        }
        prepared_map.insert(asset_id, asset_windows);
    }

    if !pending.entries.is_empty() {
        let mut cache = media
            .group_windows
            .lock()
            .map_err(|_| Invalid("grouped audio window cache unavailable"))?;
        for entry in pending.entries {
            cache.insert(entry.asset, entry.file, entry.window);
        }
    }
    Ok(Some(SourceWindows::Prepared(Arc::new(prepared_map))))
}

type WindowRanges = BTreeMap<AssetId, Vec<(u64, u64)>>;

/// Return false when valid ranges need on-demand decoding instead of eager staging.
fn coalesce_group_ranges(ranges: &mut WindowRanges, staging_frames: u64) -> Result<bool, Invalid> {
    // Charge the union of required reads across all files before spending any
    // spare frames on gaps. Optional read-ahead must never make a valid group fail.
    let mut spare = Some(staging_frames);
    for list in ranges.values_mut() {
        let required = merge_source_windows(list, staging_frames)?;
        spare = spare.and_then(|left| left.checked_sub(required));
    }
    let Some(mut spare) = spare else {
        return Ok(false);
    };
    for list in ranges.values_mut() {
        // Required intervals were validated and charged in the first pass.
        let mut available =
            staging_frames / 2 - list.iter().map(|&(start, end)| end - start).sum::<u64>();
        list.dedup_by(|next, previous| {
            let gap = next.0 - previous.1;
            if gap <= COALESCE_GAP_FRAMES && gap <= spare.min(available) {
                available -= gap;
                spare -= gap;
                previous.1 = next.1;
                true
            } else {
                false
            }
        });
    }
    Ok(true)
}

fn open_verified_reader(
    file: &VerifiedAudioFile,
    cancel: &AtomicBool,
) -> Result<VerifiedWavReader, Invalid> {
    let reader = VerifiedWavReader::open_verified_with_cancel(
        file.path(),
        file.reader_limits(),
        file.verified_manifest().clone(),
        || cancel.load(Ordering::Acquire),
    )
    .map_err(map_import_error)?;
    if reader.sample_rate() != file.source_rate()
        || reader.source_frames() != file.source_frames()
        || reader.fingerprint() != file.fingerprint()
    {
        return Err(Invalid("grouped audio source file changed"));
    }
    Ok(reader)
}

fn decode_verified_window(
    reader: &mut VerifiedWavReader,
    file: &VerifiedAudioFile,
    start: u64,
    end: u64,
    cancel: &AtomicBool,
) -> Result<Vec<Frame>, Invalid> {
    let count_u64 = end
        .checked_sub(start)
        .filter(|&len| len > 0)
        .ok_or(Invalid("grouped audio window must not be empty"))?;
    if end > file.playback_frames() {
        return Err(Invalid("grouped audio window exceeds media length"));
    }
    let output_len =
        usize::try_from(count_u64).map_err(|_| Invalid("grouped audio window size overflow"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_len)
        .map_err(|_| Invalid("grouped audio window allocation failed"))?;
    output.resize(output_len, [0.0; 2]);

    if file.source_rate() == file.project_rate() {
        let chunk_max = reader.max_window_frames().clamp(1, 65_536);
        let mut done = 0usize;
        while done < output_len {
            if cancel.load(Ordering::Acquire) {
                return Err(Invalid("audio preparation cancelled"));
            }
            let take = (output_len - done).min(chunk_max);
            let read = reader
                .read_frames_into_with_cancel(
                    start + done as u64,
                    &mut output[done..done + take],
                    || cancel.load(Ordering::Acquire),
                )
                .map_err(map_import_error)?;
            if read != take {
                return Err(Invalid("grouped audio source file changed"));
            }
            if output[done..done + take]
                .iter()
                .any(|frame| !frame[0].is_finite() || !frame[1].is_finite())
            {
                return Err(Invalid("grouped audio source contains non-finite samples"));
            }
            done += take;
        }
    } else {
        let version =
            ResampleVersion::for_conversion(file.conversion_version()).map_err(map_import_error)?;
        let kernel = ResampleKernel::with_version(file.source_rate(), file.project_rate(), version)
            .map_err(map_import_error)?;
        let ratio_ceil = u64::from(file.source_rate())
            .div_ceil(u64::from(file.project_rate()))
            .max(1);
        let halo = (kernel.support_radius() as u64)
            .saturating_mul(2)
            .saturating_add(4);
        let reader_window = reader.max_window_frames() as u64;
        if reader_window <= halo {
            return Err(Invalid(
                "grouped audio resample window exceeds reader limit",
            ));
        }
        let max_out_chunk = (((reader_window - halo) / ratio_ceil).clamp(1, 4_096)) as usize;
        let plan = ResamplePlan::with_kernel(
            kernel,
            file.source_frames(),
            file.reader_limits().reader.max_source_frames,
            file.playback_frames(),
            max_out_chunk,
        )
        .map_err(map_import_error)?;
        let mut source_scratch = Vec::new();
        let mut done = 0usize;
        while done < output_len {
            if cancel.load(Ordering::Acquire) {
                return Err(Invalid("audio preparation cancelled"));
            }
            let take = (output_len - done).min(max_out_chunk);
            let output_start = start + done as u64;
            let (src_first, src_last) = plan
                .required_source_range(output_start, take)
                .map_err(map_import_error)?;
            let needed = usize::try_from(
                src_last
                    .checked_sub(src_first)
                    .ok_or(Invalid("grouped audio resample range reversed"))?,
            )
            .map_err(|_| Invalid("grouped audio resample window overflow"))?;
            if needed > reader.max_window_frames() {
                return Err(Invalid(
                    "grouped audio resample window exceeds reader limit",
                ));
            }
            if source_scratch.len() < needed {
                source_scratch
                    .try_reserve_exact(needed - source_scratch.len())
                    .map_err(|_| Invalid("grouped audio resample scratch allocation failed"))?;
                source_scratch.resize(needed, [0.0; 2]);
            }
            let read = reader
                .read_frames_into_with_cancel(src_first, &mut source_scratch[..needed], || {
                    cancel.load(Ordering::Acquire)
                })
                .map_err(map_import_error)?;
            if read != needed {
                return Err(Invalid("grouped audio source file changed"));
            }
            if source_scratch[..needed]
                .iter()
                .any(|frame| !frame[0].is_finite() || !frame[1].is_finite())
            {
                return Err(Invalid("grouped audio source contains non-finite samples"));
            }
            plan.render_window(
                src_first,
                &source_scratch[..needed],
                output_start,
                &mut output[done..done + take],
            )
            .map_err(map_import_error)?;
            done += take;
        }
    }

    Ok(output)
}

fn map_import_error(error: ImportError) -> Invalid {
    match error {
        ImportError::Cancelled => Invalid("audio preparation cancelled"),
        ImportError::SourceChanged => Invalid("grouped audio source file changed"),
        _ => Invalid("grouped audio source file is unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor};
    #[test]
    fn verified_cache_uses_half_of_staging_without_allocating_up_front() {
        const MIB: usize = 1024 * 1024;
        assert_eq!(window_cache_bytes(1024 * MIB), 128 * MIB);
        assert_eq!(window_cache_bytes(3072 * MIB), 384 * MIB);
        let cache = GroupWindowCache::default();
        assert_eq!(cache.bytes, 0);
        assert_eq!(cache.entries.capacity(), 0);
    }

    #[test]
    fn early_miss_keeps_later_verified_windows_reusable() {
        use super::super::granular_tests::Fixture;
        use hex_project::WarpMode;
        let files = std::array::from_fn::<_, 2, _>(|_| Fixture::new(WarpMode::Complex, false));
        let (editor, bank) = edited_files(&files);
        let prepare = || {
            prepare_group_source_windows(editor.project(), &bank)
                .unwrap()
                .unwrap()
        };
        let SourceWindows::Prepared(first) = prepare() else {
            panic!("expected eager windows")
        };
        let SourceWindows::Prepared(second) = prepare() else {
            panic!("expected eager windows")
        };
        assert_eq!(first.len(), 2);
        let mut shared = 0;
        for (asset, windows) in first.iter() {
            let a = windows[0].audio();
            let b = second[asset][0].audio();
            assert_eq!(a.frames(), b.frames());
            shared += usize::from(a.shares_pcm_with(b));
        }
        assert_eq!(
            shared, 1,
            "the second file was cached at the start of this edit"
        );
    }

    fn edited_files(files: &[super::super::granular_tests::Fixture]) -> (Editor, MediaBank) {
        use hex_project::{AudioEventEdit, ClipCommand};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut bank = files[0].bank();
        bank.audio_mode = DocumentAudioMode::Resident;
        bank.verified.clear();
        bank.group_windows.lock().unwrap().limit = 8192 * std::mem::size_of::<Frame>();
        let mut clips = Vec::new();
        for file in files {
            let Created::Imported { clip, asset, .. } = editor
                .execute(Command::from(ClipCommand::ImportAudioTrack {
                    name: "stem".into(),
                    path: file.file.path().to_owned(),
                    sample_rate: 48_000,
                    frames: 8192,
                }))
                .unwrap()
            else {
                panic!("import")
            };
            bank.verified.insert(asset, file.file.clone());
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::Split { at: 4096 },
                }))
                .unwrap();
            clips.push(clip);
        }
        assert!(
            prepare_group_source_windows(editor.project(), &bank)
                .unwrap()
                .is_none()
        );
        // A partial gain edit genuinely needs both files' source windows.
        for clip in clips {
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::SetGain {
                        event: 1,
                        gain: hex_project::ClipGain::new(-6_000).unwrap(),
                    },
                }))
                .unwrap();
        }
        (editor, bank)
    }
    #[test]
    fn console_only_edits_prepare_verified_windows_for_every_group_file() {
        use super::super::granular_tests::Fixture;
        use hex_project::{
            ClipCommand, SceneSnapshot, SessionCellContentSnapshot, SessionCellSnapshot,
            TrackContentSnapshot,
        };
        let files =
            std::array::from_fn::<_, 2, _>(|_| Fixture::new(hex_project::WarpMode::Complex, false));
        let (mut editor, mut bank) = edited_files(&files);
        let console_only = |project: &Project| {
            let mut image = project.snapshot();
            let first = &project.tracks()[0];
            let body = first.clips()[0].retained_snapshot();
            let scene = image.next_id;
            image.next_id += 1;
            image.session.scenes.push(SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scene,
                name: "launch".into(),
            });
            image.session.cells.push(SessionCellSnapshot {
                track: first.id().value(),
                scene,
                content: SessionCellContentSnapshot::AudioPlacement(Box::new(body)),
            });
            for track in &mut image.tracks {
                track.content = TrackContentSnapshot::Audio(vec![]);
            }
            Project::from_snapshot(image).unwrap()
        };
        let single = console_only(editor.project());
        let track = editor.project().tracks()[0].id();
        let first = editor.project().tracks()[0].clips()[0].id();
        let asset = editor.project().tracks()[1].clips()[0].asset();
        let Created::Clip(second) = editor
            .execute(
                ClipCommand::PlaceClip {
                    track,
                    asset,
                    start: 8192,
                    duration: 4096,
                    source_offset: 0,
                    source_length: 4096,
                    looping: false,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("placement")
        };
        editor
            .execute(ClipCommand::GroupClips(vec![first, second]).into())
            .unwrap();
        let grouped = console_only(editor.project());
        for project in [&single, &grouped] {
            assert!(crate::verified_import::project_uses_ordinary_verified_playback(project));
            let transforms = AudioTransformPreparation::default();
            let windows = prepare_group_source_windows(project, &bank)
                .unwrap()
                .expect("Console must retain verified file reads");
            let revision = transforms
                .with_group_source_windows(windows, || {
                    bank.prepare_with_effects(
                        project,
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                        None,
                        Some(&transforms),
                    )
                })
                .unwrap();
            let id = project.session_audio_placements().next().unwrap().id();
            let mut play = hex_engine::SessionPlayback::new(Arc::new(revision)).unwrap();
            play.apply(hex_engine::SessionPlaybackCommand::LaunchClip {
                clip: id,
                quantization: hex_engine::LaunchQuantization::Immediate,
            })
            .unwrap();
            play.apply(hex_engine::SessionPlaybackCommand::Play)
                .unwrap();
            let mut output = vec![
                [0.; 2];
                project
                    .session_audio_placements()
                    .next()
                    .unwrap()
                    .duration() as usize
            ];
            for block in output.chunks_mut(128) {
                play.render(block).unwrap();
            }
            for part in output.chunks(8192) {
                assert!(part.iter().any(|f| f[0] != 0.0));
            }
        }
        bank.group_windows.lock().unwrap().clear();
        std::fs::write(files[1].file.path(), b"replaced").unwrap();
        assert!(prepare_with_limit(&grouped, &bank, 4 * 8192).is_err());
        bank.device_only.insert(asset);
        assert!(bank.validate_clip_sources(&grouped).is_err());
    }
    #[test]
    fn oversized_project_reads_verified_windows_as_needed() {
        use super::super::granular_tests::Fixture;
        let files =
            std::array::from_fn::<_, 3, _>(|_| Fixture::new(hex_project::WarpMode::Complex, false));
        let (editor, bank) = edited_files(&files);
        let prepare = |staging| {
            let transforms = AudioTransformPreparation::default();
            let windows = prepare_with_limit(editor.project(), &bank, staging)
                .expect("independent windows should fit")
                .unwrap();
            let prepared = transforms
                .with_group_source_windows(windows, || {
                    bank.prepare_with_effects(
                        editor.project(),
                        Arc::new(hex_devices::SineTable::new()),
                        None,
                        None,
                        Some(&transforms),
                    )
                })
                .unwrap();
            let mut playback = hex_engine::SessionPlayback::new(Arc::new(prepared)).unwrap();
            playback
                .apply(hex_engine::SessionPlaybackCommand::Play)
                .unwrap();
            let mut output = vec![[0.0; 2]; 8192];
            for chunk in output.chunks_mut(128) {
                playback.render(chunk).unwrap();
            }
            output
        };
        let expected = prepare(4 * 8192);
        assert!(expected.iter().any(|f| f[0] != 0.0));
        bank.group_windows.lock().unwrap().clear();
        assert_eq!(prepare(2 * 8192), expected);
        let SourceWindows::Deferred(load) = prepare_with_limit(editor.project(), &bank, 2 * 8192)
            .unwrap()
            .unwrap()
        else {
            panic!("expected incremental reads")
        };
        let transforms = AudioTransformPreparation::default();
        let asset = *bank.verified.keys().next().unwrap();
        let read = || load(&transforms, asset, Some((0, 8192)));
        let first = read().unwrap().unwrap();
        assert!(
            first
                .audio()
                .shares_pcm_with(read().unwrap().unwrap().audio())
        );
        assert!(load(&transforms, asset, Some((0, 8193))).is_err());
        bank.shutdown.store(true, Ordering::Release);
        assert_eq!(read().unwrap_err().0, "audio preparation cancelled");
    }

    #[test]
    fn separate_file_windows_share_bounded_preparation_before_optional_padding() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 1).unwrap();
        let mut asset = |name: &str| {
            let Created::Imported { asset, .. } = editor
                .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                    name: name.into(),
                    path: name.into(),
                    sample_rate: 48000,
                    frames: 128,
                }))
                .unwrap()
            else {
                panic!("import");
            };
            asset
        };
        let a = asset("a.wav");
        let b = asset("b.wav");
        let c = asset("c.wav");
        // Extending a second clip by one frame must not exhaust the first
        // asset's domain. Plan ranges only, without allocating the PCM.
        let mut resized =
            WindowRanges::from([(a, vec![(0, MAX_AUDIO_DOMAIN_FRAMES)]), (b, vec![(0, 1)])]);
        coalesce_group_ranges(&mut resized, 2 * MAX_AUDIO_DOMAIN_FRAMES).unwrap();
        assert_eq!(resized[&b], [(0, 1)]);
        // Adjacent read-ahead across both files would exceed the aggregate limit.
        let mut windows = WindowRanges::from([
            (a, vec![(20, 28), (0, 16), (2, 6)]),
            (b, vec![(0, 10), (12, MAX_AUDIO_DOMAIN_FRAMES - 23)]),
            (c, vec![(0, MAX_AUDIO_DOMAIN_FRAMES)]),
        ]);
        let result = coalesce_group_ranges(&mut windows, 2 * MAX_AUDIO_DOMAIN_FRAMES);
        assert!(
            result.is_ok(),
            "optional padding rejected required group audio: {result:?}"
        );
        // Exact reads leave one frame, so neither the 4- nor the 2-frame gap fits.
        assert_eq!(windows[&a], [(0, 16), (20, 28)]);
        assert_eq!(windows[&b], [(0, 10), (12, MAX_AUDIO_DOMAIN_FRAMES - 23)]);
        let mut ordinary = WindowRanges::from([(a, vec![(0, 10), (12, 14)])]);
        coalesce_group_ranges(&mut ordinary, 2 * MAX_AUDIO_DOMAIN_FRAMES).unwrap();
        assert_eq!(ordinary[&a], [(0, 14)]);
        resized.insert(c, vec![(0, MAX_AUDIO_DOMAIN_FRAMES)]);
        assert!(!coalesce_group_ranges(&mut resized, 2 * MAX_AUDIO_DOMAIN_FRAMES).unwrap());
        let n = MAX_AUDIO_DOMAIN_FRAMES;
        let mut crops = WindowRanges::from([(a, vec![(0, n), (n + 10_000, n * 2 + 10_000)])]);
        assert!(coalesce_group_ranges(&mut crops, 2 * n).is_err());
        coalesce_group_ranges(&mut crops, 6 * n).expect("two valid crops fit on a 24 GiB host");
        assert_eq!(crops[&a].len(), 2);
        // A 24 GiB host also admits the third file.
        coalesce_group_ranges(&mut resized, 6 * MAX_AUDIO_DOMAIN_FRAMES).unwrap();
        // Global spare capacity cannot fund a gap beyond one file's limit.
        let mut full = WindowRanges::from([(a, vec![(0, 1), (2, MAX_AUDIO_DOMAIN_FRAMES + 1)])]);
        coalesce_group_ranges(&mut full, 2 * MAX_AUDIO_DOMAIN_FRAMES).unwrap();
        assert_eq!(full[&a].len(), 2);
        let mut oversized = WindowRanges::from([(a, vec![(0, MAX_AUDIO_DOMAIN_FRAMES + 1)])]);
        assert!(coalesce_group_ranges(&mut oversized, 2 * MAX_AUDIO_DOMAIN_FRAMES).is_err());
        assert!(coalesce_group_ranges(&mut oversized, 6 * n).is_err());
        let mut reversed = WindowRanges::from([(a, vec![(0, 10), (4, 3)])]);
        assert!(coalesce_group_ranges(&mut reversed, 2 * MAX_AUDIO_DOMAIN_FRAMES).is_err());
    }
}
