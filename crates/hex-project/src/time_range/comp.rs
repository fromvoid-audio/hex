//! A take lane is a muted ordinary audio row routed into the comp track.
//! The existing route, mute, clips and media form the complete saved state.
//! Promotion copies dry material only. Mixer and device automation stay put.
use super::{
    AutomationPolicy, Created, Invalid, Project, TimeRange, TrackId, paste_rows_with_policy,
};
use crate::TrackOutputDestination as Output;

pub(crate) fn promote(
    project: &mut Project,
    lane: TrackId,
    target: TrackId,
    start: u64,
    end: u64,
) -> Result<Created, Invalid> {
    let source = project
        .track(lane)
        .ok_or(Invalid("take lane no longer exists"))?;
    let dest = project
        .track(target)
        .ok_or(Invalid("comp track no longer exists"))?;
    if source.is_group()
        || source.is_frozen()
        || !source.muted()
        || source.output_destination() != Output::Track(target)
        || dest.is_frozen()
        || dest.is_group()
        || lane == target
    {
        return Err(Invalid(
            "choose a muted take lane routed to an unfrozen comp track",
        ));
    }
    let range = TimeRange::new(vec![lane], start, end)?.with_transfer_fade(Some(5));
    let mut hits = source
        .clips()
        .iter()
        .filter(|clip| clip.start() < end && clip.start().saturating_add(clip.duration()) > start);
    if hits.next().is_none_or(|clip| {
        !clip.active() || clip.start() > start || clip.start().saturating_add(clip.duration()) < end
    }) || hits.next().is_some()
    {
        return Err(Invalid("select a range inside one active audio take"));
    }
    for track in [source, dest] {
        for clip in track.midi_clips() {
            let last = clip
                .start()
                .raw()
                .checked_add(clip.length().raw())
                .ok_or(Invalid("midi end overflow"))?;
            if project.tempo_map().beat_to_frame(clip.start())? < end
                && project
                    .tempo_map()
                    .beat_to_frame(crate::BeatTime::from_raw(last))?
                    > start
            {
                return Err(Invalid("comping cannot replace midi material"));
            }
        }
    }
    if dest.clips().iter().any(|clip| {
        clip.start() < end
            && clip.start().saturating_add(clip.duration()) > start
            && project.clip_alias(clip.id()).is_some()
    }) {
        return Err(Invalid("unlink destination clips before comping"));
    }
    let mut clipboard = project.capture_time_range(&range)?;
    let [(_, clip)] = clipboard.audio.as_mut_slice() else {
        return Err(Invalid("select one continuous audio take"));
    };
    let frames = crate::clip_fade_split::milliseconds_to_frames(5, project.sample_rate())?;
    *clip = crate::clip_fade_split::fade_cut_edges(
        clip.clone(),
        true,
        true,
        frames,
        project.tempo_map(),
    )?;
    paste_rows_with_policy(
        project,
        &clipboard,
        &[target],
        start,
        AutomationPolicy::Locked,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand as C, Command, Editor, TrackCommand as T};
    #[test]
    fn three_lanes_promote_dry_ranges_keep_originals_and_undo_independently() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 40).unwrap();
        let Created::Track(target) = editor
            .execute(
                T::AddTrack {
                    name: "vocal".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!()
        };
        let mut takes = Vec::new();
        for n in 1..=3 {
            let Created::Track(lane) = editor.execute(T::AddTakeLane { target }.into()).unwrap()
            else {
                panic!()
            };
            assert!(editor.project().track(lane).unwrap().muted());
            let Created::Asset(asset) = editor
                .execute(
                    C::AddAsset {
                        path: format!("/test/{n}.wav").into(),
                        sample_rate: 48000,
                        frames: 96000,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!()
            };
            let Created::Clip(id) = editor
                .execute(
                    C::PlaceClip {
                        track: lane,
                        asset,
                        start: 5000,
                        duration: 90000,
                        source_offset: 123,
                        source_length: 90000,
                        looping: false,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!()
            };
            takes.push((lane, asset, id));
        }
        let originals = editor.project().clone();
        let promote = |n: usize, start, end| {
            Command::from(C::PromoteTakeRange {
                lane: takes[n].0,
                target,
                start,
                end,
            })
        };
        editor.execute(promote(0, 5000, 95000)).unwrap();
        editor.execute(promote(1, 35000, 65000)).unwrap();
        let two = editor.project().clone();
        editor.execute(promote(2, 65000, 95000)).unwrap();
        let p = editor.project();
        let clips = p.track(target).unwrap().clips();
        assert_eq!(clips.len(), 3);
        for (i, &(lane, asset, id)) in takes.iter().enumerate() {
            assert_eq!(p.track(lane), originals.track(lane));
            assert_ne!(clips[i].id(), id);
            assert_eq!(clips[i].asset(), asset);
            assert_eq!(clips[i].source_offset(), 123 + 30000 * i as u64);
            let fade = clips[i].visible_corner_fade(p.tempo_map()).unwrap();
            assert!(fade.fade_in() > 0 && fade.fade_out() > 0);
        }
        assert_eq!(Project::from_snapshot(p.snapshot()).unwrap(), *p);
        assert!(editor.undo());
        assert_eq!(editor.project().track(target), two.track(target));
        assert!(editor.execute(promote(1, 4000, 16000)).is_err());
        assert!(editor.redo());
        editor.execute(T::ToggleMute(takes[0].0).into()).unwrap();
        let before = editor.project().clone();
        assert!(editor.execute(promote(0, 5000, 15000)).is_err());
        assert_eq!(editor.project(), &before);
    }
}
