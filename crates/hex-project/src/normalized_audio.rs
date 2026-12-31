//! Atomic adoption of normalized samples. No file operations or rendering.
use crate::{
    AssetId, AudioEvents, Clip, ClipFade, ClipGain, ClipId, Created, IDENTITY_CONVERSION, Invalid,
    Project, SessionAudioClip, SessionCellContent, audio_event_group, audio_events,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// A clip or one of its local reads, scoped to the requesting project revision.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct NormalizeTarget {
    pub clip: ClipId,
    pub event: Option<u64>,
}

/// A newly rendered project-rate file. The session owns preparation and
/// verifies the media in this same order before committing the project edit.
#[derive(Clone, Debug)]
pub struct NormalizedSample {
    pub target: NormalizeTarget,
    pub path: PathBuf,
    pub frames: u64,
}

impl SessionAudioClip {
    /// The launch and one complete cycle cover every audible sample, even
    /// when a repeated region begins before the launch point.
    pub fn normalization_window(&self) -> std::ops::Range<u64> {
        match self.loop_range {
            Some(cycle) => self.source_start().min(cycle.start())..cycle.end(),
            None => self.source_start()..self.source_end(),
        }
    }

    fn adopt_normalized(&mut self, asset: AssetId, frames: u64) -> Result<(), Invalid> {
        let window = self.normalization_window();
        if frames != window.end - window.start {
            return Err(Invalid("normalized console length changed"));
        }
        if let Some(cycle) = self.loop_range {
            self.loop_range = Some(cycle.remap_frames(cycle.start() - window.start, frames)?);
        }
        self.replace_window(asset, self.source_start() - window.start..frames)?;
        self.body_mut().gain = ClipGain::UNITY;
        Ok(())
    }
}

impl Project {
    /// Prepare one complete event independently of the visible parent window.
    /// Its own fade and source processes count toward the peak. The level is
    /// removed before measurement, including for previously silent gain settings.
    pub fn isolated_normalization_event(&self, clip: ClipId, id: u64) -> Result<Clip, Invalid> {
        let original = self.clip(clip).ok_or(Invalid("audio clip is missing"))?;
        let mut edit = original.audio_event_root();
        let mut events = original.editable_audio_events()?;
        audio_events::promote_sources(self, original, &mut edit, &mut events)?;
        let mut event = events
            .events
            .iter()
            .find(|e| e.id == id)
            .copied()
            .ok_or(Invalid("audio event is missing"))?;
        event.active = true;
        event.gain = ClipGain::UNITY;
        event.end = event.length();
        event.start = 0;
        audio_event_group::isolated_events(self, original, &events, vec![event], event.end)
    }

    pub(crate) fn commit_normalized_audio(
        &mut self,
        samples: Vec<NormalizedSample>,
    ) -> Result<Created, Invalid> {
        if samples.is_empty() || samples.len() > crate::MAX_ASSETS.saturating_sub(self.assets.len())
        {
            return Err(Invalid("invalid normalized sample count"));
        }
        let mut paths: BTreeSet<_> = self.assets().map(|asset| asset.path()).collect();
        let mut targets = BTreeSet::new();
        for sample in &samples {
            if sample.frames == 0 || !paths.insert(&sample.path) || !targets.insert(sample.target) {
                return Err(Invalid("invalid or duplicate normalized sample"));
            }
        }
        // The media bank binds new assets in allocation order. Group the edits
        // only after assigning the IDs so that an event batch promotes once.
        let mut clips = BTreeMap::<ClipId, BTreeMap<Option<u64>, (AssetId, u64)>>::new();
        for NormalizedSample {
            target,
            path,
            frames,
        } in samples
        {
            let asset = self.add_prepared_asset(
                path,
                self.sample_rate(),
                frames,
                frames,
                IDENTITY_CONVERSION,
            )?;
            clips
                .entry(target.clip)
                .or_default()
                .insert(target.event, (asset, frames));
        }
        let linked: Vec<_> = clips
            .keys()
            .copied()
            .filter(|&id| self.clip_alias(id).is_some())
            .collect();
        if !linked.is_empty() {
            crate::clip_alias_commands::unique(self, linked)?;
        }
        for (clip, mut replacements) in clips {
            if let Some((asset, frames)) = replacements.remove(&None) {
                if !replacements.is_empty() {
                    return Err(Invalid("cannot normalize a clip and its events together"));
                }
                if let Some(original) = self.clip(clip) {
                    if frames != original.duration() {
                        return Err(Invalid("normalized clip length changed"));
                    }
                    let sample = plain_sample(original, asset, frames)?;
                    *self.clip_mut(clip)? = sample;
                } else {
                    let cell = self
                        .session
                        .cells
                        .iter_mut()
                        .find_map(|cell| match &mut cell.content {
                            SessionCellContent::Audio(item) if item.id() == clip => Some(item),
                            _ => None,
                        })
                        .ok_or(Invalid("normalized audio clip is missing"))?;
                    cell.adopt_normalized(asset, frames)?;
                }
            } else {
                let original = self
                    .clip(clip)
                    .ok_or(Invalid("normalized audio clip is missing"))?;
                let mut edit = original.audio_event_root();
                let mut events = original.editable_audio_events()?;
                audio_events::promote_sources(self, original, &mut edit, &mut events)?;
                self.replace_normalized_reads(&mut events, replacements)?;
                let candidate = audio_event_group::finish_candidate(self, original, edit, events)?;
                *self.clip_mut(clip)? = candidate;
            }
        }
        Ok(Created::None)
    }

    fn replace_normalized_reads(
        &self,
        events: &mut AudioEvents,
        mut replacements: BTreeMap<Option<u64>, (AssetId, u64)>,
    ) -> Result<(), Invalid> {
        let mut last_source = events
            .sources
            .iter()
            .map(|source| source.id)
            .max()
            .unwrap_or(0);
        let mut used = BTreeSet::new();
        for event in &mut events.events {
            if let Some((asset, frames)) = replacements.remove(&Some(event.id)) {
                if frames != event.length() {
                    return Err(Invalid("normalized event length changed"));
                }
                let original = events
                    .sources
                    .iter()
                    .find(|root| root.id == event.source)
                    .ok_or(Invalid("event source is missing"))?;
                let mut sample = plain_sample(&original.clip, asset, frames)?;
                sample.start = 0;
                sample.active = true;
                last_source = last_source
                    .checked_add(1)
                    .ok_or(Invalid("event source identity exhausted"))?;
                events.sources.push(self.restore_retained_audio_root(
                    last_source,
                    sample.retained_snapshot(),
                    self.tempo_map.clone(),
                )?);
                event.source = last_source;
                event.source_start = 0;
                event.gain = ClipGain::UNITY;
                event.fade = None;
            }
            used.insert(event.source);
        }
        if !replacements.is_empty() {
            return Err(Invalid("normalized audio event is missing"));
        }
        events.sources.retain(|source| used.contains(&source.id));
        Ok(())
    }
}

fn plain_sample(original: &Clip, asset: AssetId, frames: u64) -> Result<Clip, Invalid> {
    Ok(Clip {
        asset,
        duration: frames,
        source_offset: 0,
        source_length: frames,
        source_phase: 0,
        looping: false,
        gain: ClipGain::UNITY,
        fade: ClipFade::neutral(frames)?,
        edit: None,
        ..original.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioEventEdit, AudioEventFade, ClipCommand, Command, Editor};

    fn fixture() -> (Editor, ClipId) {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "quiet".into(),
                    path: "original.wav".into(),
                    sample_rate: 48000,
                    frames: 96000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        (editor, clip)
    }

    fn media(clip: ClipId, event: Option<u64>, frames: u64, path: &str) -> NormalizedSample {
        NormalizedSample {
            target: NormalizeTarget { clip, event },
            frames,
            path: path.into(),
        }
    }

    #[test]
    fn new_media_detaches_only_the_normalized_clip_and_reopens_at_unity() {
        let (mut editor, clip) = fixture();
        let Created::Clips { first: copy, .. } = editor
            .execute(ClipCommand::DuplicateAliasClips(vec![clip]).into())
            .unwrap()
        else {
            panic!("alias")
        };
        editor
            .execute(
                ClipCommand::SetAudioClipGain {
                    clip: copy,
                    millidb: 9000,
                }
                .into(),
            )
            .unwrap();
        let before = editor.project().clone();
        editor
            .execute(
                ClipCommand::CommitNormalizedAudio(vec![media(copy, None, 96000, "new.wav")])
                    .into(),
            )
            .unwrap();
        let after = editor.project();
        let baked = after.clip(copy).unwrap();
        assert_ne!(baked.asset(), before.clip(copy).unwrap().asset());
        assert_eq!(baked.start(), 96000);
        assert!(baked.audio_edit().is_none());
        assert_eq!(baked.gain(), ClipGain::UNITY);
        assert!(after.clip_alias(copy).is_none());
        assert_eq!(after.clip(clip), before.clip(clip));
        assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), *after);
        assert!(editor.undo());
        assert_eq!(editor.project().clip_alias(copy), before.clip_alias(copy));
        assert_eq!(editor.project().clip(copy), before.clip(copy));
    }

    #[test]
    fn separated_reads_take_files_in_request_order_and_fail_together() {
        let (mut editor, clip) = fixture();
        let op = |operation| Command::from(ClipCommand::EditAudioEvents { clip, operation });
        for at in [24_000, 48_000] {
            editor.execute(op(AudioEventEdit::Split { at })).unwrap();
        }
        editor
            .execute(op(AudioEventEdit::SetFade {
                event: 1,
                fade: Some(
                    AudioEventFade::new(0, ClipFade::new(24000, 0, 500, 0).unwrap()).unwrap(),
                ),
            }))
            .unwrap();
        editor
            .execute(op(AudioEventEdit::SetRangeActive {
                start: 48000,
                end: 96000,
                active: false,
            }))
            .unwrap();
        let before = editor.project().clone();
        assert!(
            before
                .isolated_normalization_event(clip, 1)
                .unwrap()
                .audio_events()
                .events[0]
                .fade
                .is_some()
        );
        assert!(
            before
                .isolated_normalization_event(clip, 3)
                .unwrap()
                .audio_events()
                .events[0]
                .active
        );
        let last = media(clip, Some(3), 48000, "last.wav");
        let first = media(clip, Some(1), 24000, "first.wav");
        for bad in [
            media(clip, Some(1), 24001, "short.wav"),
            media(clip, Some(1), 24000, "last.wav"),
            media(clip, Some(1), 24000, "original.wav"),
            media(clip, Some(99), 24000, "missing.wav"),
            media(clip, Some(3), 48000, "dup.wav"),
            media(clip, None, 96000, "mix.wav"),
        ] {
            assert!(
                editor
                    .execute(ClipCommand::CommitNormalizedAudio(vec![last.clone(), bad]).into())
                    .is_err()
            );
            assert_eq!(editor.project(), &before);
        }
        editor
            .execute(ClipCommand::CommitNormalizedAudio(vec![last, first]).into())
            .unwrap();
        let after = editor.project();
        let events = after.clip(clip).unwrap().audio_events();
        let [a, b, c] = events.events.as_slice() else {
            panic!("three events")
        };
        assert_eq!((a.start, b.start, c.start, c.end), (0, 24000, 48000, 96000));
        assert!(!c.active);
        assert!(a.fade.is_none());
        let asset = |id| events.retained_source(id).unwrap().clip.asset();
        assert_eq!(asset(b.source), before.clip(clip).unwrap().asset());
        assert!(asset(c.source) < asset(a.source));
        assert_eq!(
            after.asset(asset(c.source)).unwrap().path(),
            std::path::Path::new("last.wav")
        );
        assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), *after);
        assert!(editor.undo());
        assert_eq!(editor.project().clip(clip), before.clip(clip));
    }

    #[test]
    fn warped_read_projects_to_the_same_frame_span_for_render_and_adoption() {
        let (mut editor, clip) = fixture();
        let settings = editor
            .project()
            .audio_warp_settings_for_enable(clip)
            .unwrap();
        editor
            .execute(
                ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::Split {
                        at: crate::BeatTime::ONE.raw(),
                    },
                }
                .into(),
            )
            .unwrap();
        let isolated = editor
            .project()
            .isolated_normalization_event(clip, 2)
            .unwrap();
        assert_eq!(isolated.duration(), 72000);
        editor
            .execute(
                ClipCommand::CommitNormalizedAudio(vec![media(
                    clip,
                    Some(2),
                    isolated.duration(),
                    "warped.wav",
                )])
                .into(),
            )
            .unwrap();
        let result = editor.project().clip(clip).unwrap();
        let events = result.audio_events();
        let tail = events.events[1];
        assert_eq!(
            (result.duration(), tail.start, tail.end, tail.source_start),
            (96000, 24000, 96000, 0)
        );
        assert!(
            events
                .retained_source(tail.source)
                .unwrap()
                .clip
                .audio_edit()
                .is_none()
        );
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
    }

    #[test]
    fn console_rebases_launch_before_or_inside_the_loop() {
        for launch in [12000, 36000] {
            let (mut editor, source) = fixture();
            let track = editor.project().tracks()[0].id();
            let asset = editor.project().clip(source).unwrap().asset();
            let Created::Scene(scene) = editor
                .execute(
                    ClipCommand::AddScene {
                        name: "cycle".into(),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("scene")
            };
            let Created::SessionClip(clip) = editor
                .execute(
                    ClipCommand::CreateSessionAudioClip {
                        track,
                        scene,
                        name: "loop".into(),
                        asset,
                        source_start: launch,
                        source_end: 96000,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("clip")
            };
            editor
                .execute(
                    ClipCommand::SetSessionAudioClipLoop {
                        clip,
                        loop_range: Some(
                            crate::SessionAudioLoop::new(24000, 72000)
                                .unwrap()
                                .with_period(crate::BeatTime::ONE)
                                .unwrap(),
                        ),
                    }
                    .into(),
                )
                .unwrap();
            let before = editor.project().session_audio_clip(clip).unwrap().clone();
            let start = launch.min(24000);
            assert_eq!(before.normalization_window(), start..72000);
            editor
                .execute(
                    ClipCommand::CommitNormalizedAudio(vec![media(
                        clip,
                        None,
                        72000 - start,
                        "loop.wav",
                    )])
                    .into(),
                )
                .unwrap();
            let after = editor.project().session_audio_clip(clip).unwrap();
            assert_ne!(after.asset(), asset);
            assert_eq!(
                after.loop_range().unwrap().period(),
                Some(crate::BeatTime::ONE)
            );
            for t in [0, 71999 - launch, 72000 - launch, 143000, 9000000] {
                assert_eq!(
                    after.source_frame_at(t).unwrap() + start,
                    before.source_frame_at(t).unwrap()
                );
            }
            assert_eq!(
                Project::from_snapshot(editor.project().snapshot()).unwrap(),
                *editor.project()
            );
        }
    }
}
