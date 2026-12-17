//! A group can contain many cropped copies of one retained source. Compile
//! each equivalent sibling once, then serve its independently editable IDs.
use super::{AudioDomainClock, AudioViewProjection, GroupSource, Invalid, MAX_AUDIO_DOMAIN_FRAMES};
use hex_project::RetainedAudioRoot;

pub(super) struct SourceProgram<'a, 'media> {
    pub source: &'a GroupSource<'media>,
    pub descendants: &'a [GroupSource<'media>],
    pub ids: Vec<u64>,
    pub reuse_previous: bool,
    root_index: usize,
}

fn same_media(left: &GroupSource<'_>, right: &GroupSource<'_>) -> bool {
    std::ptr::eq(left.asset, right.asset)
        && left.window_offset == right.window_offset
        && left.audio.sample_rate() == right.audio.sample_rate()
        && left.audio.shares_pcm_with(right.audio)
}

impl SourceProgram<'_, '_> {
    fn matches(&self, source: &GroupSource<'_>, descendants: &[GroupSource<'_>]) -> bool {
        // A provenance ID can also belong to a fork with different edits.
        self.source.root.clip.id() == source.root.clip.id()
            && same_media(self.source, source)
            && self.source.root.clip == source.root.clip
            && self.source.root.tempo == source.root.tempo
            && self.descendants.len() == descendants.len()
            && self
                .descendants
                .iter()
                .zip(descendants)
                .all(|(a, b)| same_media(a, b))
    }
}

pub(super) fn source_programs<'a, 'media>(
    roots: &[RetainedAudioRoot],
    mut remaining: &'a [GroupSource<'media>],
) -> Result<Vec<SourceProgram<'a, 'media>>, Invalid> {
    let mut programs: Vec<SourceProgram<'a, 'media>> = Vec::new();
    programs
        .try_reserve_exact(roots.len())
        .map_err(|_| Invalid("grouped source plan allocation failed"))?;
    let mut highest_clip_id = None;
    for root in roots {
        let (source, rest) = remaining
            .split_first()
            .filter(|(source, _)| std::ptr::eq(source.root, root))
            .ok_or(Invalid("grouped audio dependency missing"))?;
        let (descendants, rest) = rest
            .split_at_checked(root.clip.retained_audio_roots().count())
            .ok_or(Invalid("grouped audio dependency tree is incomplete"))?;
        remaining = rest;
        // Newly authored siblings commonly arrive in ID order. A new maximum
        // cannot share a processing program with any preceding sibling.
        let id = root.clip.id();
        let matching = if highest_clip_id.is_none_or(|highest| id > highest) {
            highest_clip_id = Some(id);
            None
        } else {
            programs.iter_mut().find(|p| p.matches(source, descendants))
        };
        if let Some(program) = matching {
            program
                .ids
                .try_reserve(1)
                .map_err(|_| Invalid("grouped source plan allocation failed"))?;
            program.ids.push(root.id);
        } else {
            programs.push(SourceProgram {
                source,
                descendants,
                ids: vec![root.id],
                reuse_previous: false,
                root_index: programs.len(),
            });
        }
    }
    if !remaining.is_empty() {
        return Err(Invalid(
            "grouped audio dependency tree differs from its roots",
        ));
    }
    for program in &mut programs {
        program.ids.sort_unstable();
    }
    if programs.len() > 1 {
        cluster_nested_crops(&mut programs)?;
    }
    Ok(programs)
}

/// Keep crops of one nested composite adjacent so rendering only has to
/// hold one root, even with the transform cache disabled. Event destinations
/// are disjoint and the completed peak table is sorted by source ID.
fn cluster_nested_crops(programs: &mut [SourceProgram<'_, '_>]) -> Result<(), Invalid> {
    struct Composite<'a, 'media> {
        index: usize,
        processing: std::borrow::Cow<'a, hex_project::AudioClipEdit>,
        media: &'a [GroupSource<'media>],
    }
    let mut roots = std::collections::BTreeMap::new();
    for (index, program) in programs.iter_mut().enumerate() {
        let Some(anchor) = program.descendants.first() else {
            continue;
        };
        let clip = &program.source.root.clip;
        let edit = clip
            .audio_edit()
            .ok_or(Invalid("grouped audio edit missing"))?;
        let tempo = super::group_tempo(edit)?;
        let projection = AudioViewProjection::new(clip, tempo)?;
        if super::super::view::root_loop(clip, edit, &projection)?.is_none() {
            continue;
        }
        let processing = super::super::processing_root::unfaded_outer_edit(edit, tempo)?;
        let candidates: &mut Vec<Composite<'_, '_>> =
            roots.entry(anchor.root.clip.id()).or_default();
        if let Some(other) = candidates.iter().find(|other| {
            super::same_group_program(&other.processing, &processing, true)
                && other.media.len() == program.descendants.len()
                && other
                    .media
                    .iter()
                    .zip(program.descendants)
                    .all(|(a, b)| same_media(a, b))
        }) {
            program.root_index = other.index;
            program.reuse_previous = true;
        } else {
            candidates.push(Composite {
                index,
                processing,
                media: program.descendants,
            });
        }
    }
    if programs.iter().any(|program| program.reuse_previous) {
        programs.sort_unstable_by_key(|program| (program.root_index, program.reuse_previous));
    }
    Ok(())
}

/// Count each processing program once at its own level, including its
/// distinct nested dependencies, before reserving any PCM.
pub(super) fn admit_work(
    programs: &[SourceProgram<'_, '_>],
    mut work: u64,
) -> Result<u64, Invalid> {
    for program in programs {
        let source = program.source;
        let root = &source.root.clip;
        let root_work = if let Some(inner) = root.audio_edit() {
            inner.validate(root, &source.root.tempo, source.asset.playback_frames())?;
            if inner.placement.is_some() || inner.content_view.is_some() {
                let view = AudioViewProjection::new(root, &source.root.tempo)?;
                if view.occurrence_count() > 8_192 {
                    return Err(Invalid("grouped source exceeds bounded placement work"));
                }
                let mut frames = root.duration();
                for index in 0..view.occurrence_count() {
                    if index == 0 || matches!(inner.domain.clock, AudioDomainClock::Beats(_)) {
                        frames = frames
                            .checked_add(view.occurrence(index)?.root_frame_length)
                            .ok_or(Invalid("grouped source preparation work overflow"))?;
                    }
                }
                frames
            } else {
                root.duration()
                    .checked_add(inner.projected_domain(&source.root.tempo)?.1)
                    .ok_or(Invalid("grouped source preparation work overflow"))?
            }
        } else {
            root.duration()
        };
        // Validate every placement, but charge a shared composite and its
        // descendants only once. Each finite read still counts separately.
        let root_work = if program.reuse_previous {
            root.duration()
        } else {
            root_work
        };
        work = work
            .checked_add(root_work)
            .filter(|work| *work <= MAX_AUDIO_DOMAIN_FRAMES)
            .ok_or(Invalid(
                "grouped audio exceeds bounded aggregate source preparation work",
            ))?;
        if !program.reuse_previous && !program.descendants.is_empty() {
            let children = root
                .audio_edit()
                .and_then(|edit| edit.domain.events.as_ref())
                .ok_or(Invalid("grouped audio dependency tree is incomplete"))?;
            let nested = source_programs(&children.sources, program.descendants)?;
            work = admit_work(&nested, work)?;
        }
    }
    Ok(work)
}
