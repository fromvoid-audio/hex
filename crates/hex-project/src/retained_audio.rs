//! Bounded retained audio dependencies. Child clip identities are provenance,
//! not new Arrangement objects. Children retain their complete source, finite
//! placement and immutable processing tempo. Each consolidated loop uses one
//! retained slot. Its flat section inventory is validated separately. Other
//! groups charge every root, including descendants, against the project limit.
use crate::{AssetId, Clip, ClipSnapshot, Invalid, Project, RetainedAudioRoot, TempoMap};
use std::sync::Arc;

/// Maximum retained-source levels below an arrangement clip.
pub const MAX_RETAINED_AUDIO_DEPTH: usize = 8;

impl Clip {
    /// All media needed by this clip, including non-destructive grouped roots.
    /// Duplicates are allowed; consumers that own inventories deduplicate them.
    pub fn referenced_assets(&self) -> impl Iterator<Item = AssetId> + '_ {
        std::iter::once(self.asset())
            .chain(self.retained_audio_roots().map(|root| root.clip.asset()))
    }

    /// Retained roots in depth-first order. Flat groups borrow their source
    /// slice directly. Only unfinished ancestor slices need a stack.
    pub fn retained_audio_roots(&self) -> impl Iterator<Item = &RetainedAudioRoot> + '_ {
        let mut current = self.retained_children().iter();
        let mut parents = Vec::new();
        std::iter::from_fn(move || {
            loop {
                let Some(root) = current.next() else {
                    current = parents.pop()?;
                    continue;
                };
                let children = root.clip.retained_children();
                if !children.is_empty() {
                    if !current.as_slice().is_empty() {
                        parents.push(current.clone());
                    }
                    current = children.iter();
                }
                return Some(root);
            }
        })
    }

    fn retained_children(&self) -> &[RetainedAudioRoot] {
        self.audio_edit()
            .and_then(|edit| edit.domain.events.as_ref())
            .map_or(&[], |events| events.sources.as_slice())
    }

    pub fn has_retained_audio_roots(&self) -> bool {
        !self.retained_children().is_empty()
    }
    /// Full, adjacent reads of the same media can be prepared independently.
    /// A cut, reordered or processed container still needs group composition.
    /// IDs inside a retained root are provenance only. Bind playback by the
    /// arrangement clip and cumulative section durations. A child's original
    /// start belongs to its captured processing clock even after duplication.
    pub fn audio_sections(&self) -> Option<&[RetainedAudioRoot]> {
        self.audio_edit()?.sections(self)
    }

    /// Playback positions for complete sections. The validated events cover
    /// one pass exactly, even if a copy retains an earlier processing clock.
    pub fn audio_section_placements(
        &self,
    ) -> Option<impl ExactSizeIterator<Item = (u64, &RetainedAudioRoot)>> {
        let sections = self.audio_sections()?;
        let sequence = self.audio_edit()?.domain.events.as_deref()?;
        Some(
            sequence
                .events
                .iter()
                .zip(sections)
                .map(|(event, section)| (self.start + event.start, section)),
        )
    }

    /// Complete metadata for the storage-owned retained-source adapter.
    pub fn retained_snapshot(&self) -> ClipSnapshot {
        ClipSnapshot {
            active: self.active,
            name: self.name().to_owned(),
            flavor: self.flavor,
            id: self.id.0,
            asset: self.asset.0,
            start: self.start,
            duration: self.duration,
            source_offset: self.source_offset,
            source_length: self.source_length,
            looping: self.looping,
            source_phase: self.source_phase,
            edit: self.edit.as_deref().cloned(),
            fade: self.fade,
            gain: self.gain,
        }
    }
}
impl crate::AudioClipEdit {
    pub(crate) fn sections(&self, clip: &Clip) -> Option<&[RetainedAudioRoot]> {
        clip.start.checked_add(clip.duration)?;
        let sequence = self.domain.events.as_deref()?;
        let period = self.domain.clock.length();
        let complete_pass = match self.placement {
            None => clip.duration == period,
            Some(placement) => {
                placement.mode == crate::AudioViewMode::Repeat
                    && placement.cycle_phase == 0
                    && period > 0
                    && clip.duration > period
                    && placement.outer_length == crate::AudioDomainClock::Frames(clip.duration)
            }
        };
        if !self.frame_event_content_shape()
            || !self.domain.fade.is_neutral()
            || !self.domain.source_gain.is_empty()
            || self.view_start != 0
            || self.view_end != period
            || !complete_pass
            || clip.gain() != crate::ClipGain::UNITY
            || self.repeat_period.is_some()
            || sequence.events.len() < 2
            || sequence.events.len() != sequence.sources.len()
        {
            return None;
        }
        // Plain groups keep their composite root. Independent reads are
        // needed for tempo-dependent placement, fades and long repeat spans.
        let mut independent = period > crate::MAX_AUDIO_DOMAIN_FRAMES;
        let mut cursor = 0;
        for (event, source) in sequence.events.iter().zip(&sequence.sources) {
            let child = &source.clip;
            if event.source != source.id
                || event.start != cursor
                || event.source_start != 0
                || event.length() != child.duration()
                || child.asset() != clip.asset()
                || child.has_retained_audio_roots()
                || event.fade.is_some()
                || event.gain != crate::ClipGain::UNITY
                || event.active != child.active()
                || (self.placement.is_some() && child.active() != sequence.sources[0].clip.active())
            {
                return None;
            }
            independent |= !child.retained_fade().is_neutral()
                || child.audio_edit().is_some_and(|edit| {
                    matches!(edit.domain.clock, crate::AudioDomainClock::Beats(_))
                });
            cursor = event.end;
        }
        (independent && cursor == period).then_some(&sequence.sources)
    }
}
impl RetainedAudioRoot {
    /// Construct a retained root from snapshot metadata for full validation by
    /// [`Project::from_snapshot`]. Does not validate media catalog or depth alone.
    pub fn from_snapshot(
        id: u64,
        snapshot: ClipSnapshot,
        tempo: Arc<TempoMap>,
    ) -> Result<Self, Invalid> {
        // The snapshot is public input. Bound its label before allocating the
        // shared backing, as ordinary snapshot admission does.
        crate::edit::name_valid(&snapshot.name)?;
        Ok(Self {
            id,
            tempo,
            clip: Clip {
                active: snapshot.active,
                name: snapshot.name.into(),
                flavor: snapshot.flavor,
                id: crate::ClipId(snapshot.id),
                asset: AssetId(snapshot.asset),
                start: snapshot.start,
                duration: snapshot.duration,
                source_offset: snapshot.source_offset,
                source_length: snapshot.source_length,
                looping: snapshot.looping,
                source_phase: snapshot.source_phase,
                edit: snapshot.edit.map(Arc::new),
                fade: snapshot.fade,
                gain: snapshot.gain,
            },
        })
    }
}
impl Project {
    /// Restore a bounded retained processing tree against this media catalog.
    /// This does not register its provenance ID or change project/history state.
    pub fn restore_retained_audio_root(
        &self,
        id: u64,
        snapshot: ClipSnapshot,
        tempo: Arc<TempoMap>,
    ) -> Result<RetainedAudioRoot, Invalid> {
        let root = RetainedAudioRoot::from_snapshot(id, snapshot, tempo)?;
        self.validate_retained_audio_root(&root, 1, &mut 0)?;
        Ok(root)
    }
    fn validate_retained_audio_root(
        &self,
        root: &RetainedAudioRoot,
        depth: usize,
        count: &mut usize,
    ) -> Result<(), Invalid> {
        if depth > MAX_RETAINED_AUDIO_DEPTH {
            return Err(Invalid("retained audio nesting limit reached"));
        }
        *count = count
            .checked_add(1)
            .filter(|n| *n <= crate::MAX_CLIPS)
            .ok_or(Invalid("project retained audio root limit reached"))?;
        let clip = &root.clip;
        if root.id == 0
            || clip.id.0 == 0
            || clip.id.0 >= self.next_identity()
            || root.tempo.sample_rate() != self.sample_rate()
        {
            return Err(Invalid("retained audio root identity or clock is invalid"));
        }
        crate::edit::name_valid(clip.name())?;
        let asset = self
            .asset(clip.asset())
            .ok_or(Invalid("retained audio media missing"))?;
        if asset.original_source().is_some() {
            return Err(Invalid(
                "device-original media cannot be a retained audio root",
            ));
        }
        crate::edit::interval_valid(
            clip.start,
            clip.duration,
            clip.source_offset,
            clip.source_length,
            asset,
        )?;
        if (clip.looping && clip.source_phase >= clip.source_length)
            || (!clip.looping && clip.source_phase != 0)
        {
            return Err(Invalid("retained audio source phase is invalid"));
        }
        clip.fade.validate_segment(clip.duration)?;
        if let Some(edit) = clip.audio_edit() {
            if edit.is_streamed_granular_root()
                && edit.projected_domain(&root.tempo)?.1 > crate::MAX_AUDIO_DOMAIN_FRAMES
            {
                return Err(Invalid(
                    "long granular roots cannot yet be nested as retained audio sources",
                ));
            }
            if edit.repeat_period.is_some() {
                return Err(Invalid(
                    "silent repeat gaps cannot yet be nested in grouped audio",
                ));
            }
            if edit.domain.clock.length() > crate::MAX_AUDIO_DOMAIN_FRAMES
                && (edit.plain_frame_event_root()
                    || edit.is_plain_reversed_capture(clip)
                    || (edit.domain.fade_clock == crate::AudioClipFadeClock::Outer
                        && edit.plain_reversed_source(clip).is_some())
                    || edit.is_plain_pitch_source(clip))
            {
                return Err(Invalid(
                    "long frame event timelines, plain reversals and plain pitch cannot be nested as retained audio sources",
                ));
            }
            edit.validate(clip, &root.tempo, asset.playback_frames())?;
            if let Some(events) = &edit.domain.events {
                for child in &events.sources {
                    self.validate_retained_audio_root(child, depth + 1, count)?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn validate_retained_audio_roots(&self) -> Result<(), Invalid> {
        let mut count = 0usize;
        for clip in self.tracks().iter().flat_map(|track| track.clips()).chain(
            self.scene_lanes()
                .flat_map(crate::TrackContent::audio_clips),
        ) {
            let roots = clip.retained_children();
            if roots.is_empty() {
                continue;
            }
            // Only a complete, flat loop qualifies. Check every source against
            // the catalog and its captured clock even when it shares a slot.
            let slots = if clip.audio_sections().is_some() {
                for root in roots {
                    self.validate_retained_audio_root(root, 1, &mut 0)?;
                }
                1
            } else {
                let mut local = 0;
                for root in roots {
                    self.validate_retained_audio_root(root, 1, &mut local)?;
                }
                local
            };
            count = count
                .checked_add(slots)
                .filter(|n| *n <= crate::MAX_CLIPS)
                .ok_or(Invalid("project retained audio root limit reached"))?;
        }
        Ok(())
    }

    /// Incremental validation against a previously validated `before` project.
    /// When sample rate, assets, track count, and identity monotonicity hold
    /// and every modified CoW track carries zero retained audio roots, all
    /// remaining retained roots live on `Arc::ptr_eq`-identical tracks that
    /// were already validated in `before`.
    pub(crate) fn validate_changed_retained_audio_roots(
        &self,
        before: &Self,
    ) -> Result<(), Invalid> {
        let unchanged_context = self.sample_rate() == before.sample_rate()
            && self.next_identity() >= before.next_identity()
            && self.tracks.len() == before.tracks.len()
            && self.assets == before.assets
            && self.scenes().len() == before.scenes().len()
            && self.scenes().iter().zip(before.scenes()).all(|(a, b)| {
                match (&a.timeline, &b.timeline) {
                    (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
            });
        if unchanged_context
            && self.tracks.iter().zip(&before.tracks).all(|(after, old)| {
                after.ptr_eq(old) || after.clips().iter().all(|c| !c.has_retained_audio_roots())
            })
        {
            return Ok(());
        }
        self.validate_retained_audio_roots()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, Editor};
    use std::path::PathBuf;

    #[test]
    fn plain_audio_clip_references_own_asset_and_has_no_retained_roots() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "a".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::ClipCommand::AddAsset {
                path: PathBuf::from("a.wav"),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Clip(clip_id) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let clip = editor.project().clip(clip_id).unwrap();
        assert_eq!(clip.referenced_assets().collect::<Vec<_>>(), vec![asset]);
        assert!(!clip.has_retained_audio_roots());
        assert!(editor.project().validate_retained_audio_roots().is_ok());
    }
}
