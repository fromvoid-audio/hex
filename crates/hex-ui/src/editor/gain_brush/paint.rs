//! Map the painted track interval to source envelopes and sounding note attacks.
use hex_project::{
    AudioViewProjection, BeatTime, Clip, ClipCommand, Invalid, MAX_AUDIO_POINTS, Project,
    SOURCE_GAIN_UNITY, SourceGainPoint, TrackId,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sample {
    pub frame: u64,
    pub level: f32,
}

impl Sample {
    pub fn velocity(self) -> u8 {
        1 + (126. * self.level).round() as u8
    }
    fn gain(self, frame: u64) -> SourceGainPoint {
        SourceGainPoint {
            frame,
            gain_q16: (self.level * 2. * SOURCE_GAIN_UNITY as f32).round() as u32,
        }
    }
}

// Sorted even when the pointer retraces a section of a freehand stroke.
fn at(path: &[Sample], frame: u64) -> Sample {
    let i = path.partition_point(|p| p.frame < frame);
    let a = path[i.saturating_sub(1)];
    let b = path[i.min(path.len() - 1)];
    let level = if a.frame == b.frame {
        a.level
    } else {
        a.level
            + (b.level - a.level) * ((frame - a.frame) as f64 / (b.frame - a.frame) as f64) as f32
    };
    Sample { frame, level }
}

fn guard(points: &[SourceGainPoint], frame: u64) -> SourceGainPoint {
    let i = points.partition_point(|p| p.frame < frame);
    let gain_q16 = match (i.checked_sub(1).map(|j| points[j]), points.get(i)) {
        (Some(a), Some(b)) => (a.gain_q16 as f64
            + (b.gain_q16 as f64 - a.gain_q16 as f64) * (frame - a.frame) as f64
                / (b.frame - a.frame) as f64)
            .round() as u32,
        (Some(p), None) => p.gain_q16,
        (None, Some(p)) => p.gain_q16,
        _ => SOURCE_GAIN_UNITY,
    };
    SourceGainPoint { frame, gain_q16 }
}

fn splice(points: &mut Vec<SourceGainPoint>, mut paint: Vec<SourceGainPoint>, length: u64) {
    let first = paint[0].frame;
    let last = paint.last().unwrap().frame;
    let lo = first.saturating_sub(1);
    let hi = last.saturating_add(1).min(length - 1);
    if first > lo {
        paint.insert(0, guard(points, lo));
    }
    if last < hi {
        paint.push(guard(points, hi));
    }
    let start = points.partition_point(|p| p.frame < lo);
    let end = points.partition_point(|p| p.frame <= hi);
    points.splice(start..end, paint);
}

fn audio_points(
    project: &Project,
    clip: &Clip,
    path: &[Sample],
    start: u64,
    end: u64,
) -> Result<Option<Vec<SourceGainPoint>>, Invalid> {
    let edit = clip.audio_edit();
    let projection = AudioViewProjection::new(clip, project.tempo_map())?;
    if edit.is_some_and(|e| e.domain.events.is_some()) || projection.content_window().is_some() {
        return Err(Invalid(
            "Consolidate directed or event audio before painting gain",
        ));
    }
    let frames = project
        .asset(clip.asset())
        .ok_or(Invalid("missing audio asset"))?
        .playback_frames();
    let mut points = edit.map_or_else(Vec::new, |e| e.domain.source_gain.clone());
    let mut changed = false;
    let mut passes = 0;
    let (offset, length, phase, looping) = edit.map_or(
        (
            clip.source_offset(),
            clip.source_length(),
            clip.source_phase(),
            clip.looping(),
        ),
        |e| {
            (
                e.domain.source_offset,
                e.domain.source_length,
                e.domain.source_phase,
                e.domain.looping,
            )
        },
    );
    // Repeated placements share one source. Later passes overwrite earlier ones.
    if projection.occurrence_count() > MAX_AUDIO_POINTS as u64 {
        return Err(Invalid("Too many repeats for gain painting"));
    }
    let warp = edit.filter(|e| e.domain.warp_enabled);
    let mut root_pins = Vec::new();
    // A straight line on the timeline needs a source knot at each change
    // of slope in the warp map, including tempo changes inside a segment.
    if let Some(e) = warp {
        let phase = e.domain.warp_phase_beat()?;
        let markers = &e
            .domain
            .warp
            .as_ref()
            .ok_or(Invalid("missing warp map"))?
            .markers;
        let period = markers
            .last()
            .ok_or(Invalid("missing warp endpoint"))?
            .beat
            .raw();
        let limit = e.domain.clock.length();
        let mut pin = |beat: u64| -> Result<(), Invalid> {
            if beat < limit {
                if root_pins.len() >= MAX_AUDIO_POINTS {
                    return Err(Invalid("Too many warp changes for gain painting"));
                }
                root_pins.push(e.root_frame_at(beat, project.tempo_map())?);
            }
            Ok(())
        };
        for marker in markers {
            let mut beat = marker.beat.raw();
            loop {
                if let Some(local) = beat.checked_sub(phase) {
                    if local >= limit {
                        break;
                    }
                    pin(local)?;
                }
                if !looping || period == 0 {
                    break;
                }
                let Some(next) = beat.checked_add(period) else {
                    break;
                };
                beat = next;
            }
        }
        let origin = e.processing_origin()?;
        for point in e.processing_tempo(project.tempo_map()).points() {
            if let Ok(local) = u64::try_from(i128::from(point.beat().raw()) - origin) {
                pin(local)?;
            }
        }
    }
    for index in 0..projection.occurrence_count() {
        let o = projection.occurrence(index)?;
        let mut left = start.max(o.destination_start);
        let right = end.min(o.destination_end - 1);
        if left > right {
            continue;
        }
        let pins = root_pins
            .iter()
            .filter_map(|root| {
                root.checked_sub(o.root_start)
                    .and_then(|d| o.destination_start.checked_add(d))
            })
            .collect::<Vec<_>>();
        let position = |frame: u64| -> Result<u64, Invalid> {
            let root = o.root_start + (frame - o.destination_start);
            if let Some(e) = warp {
                let beat = e.root_position_at(root, project.tempo_map())?;
                let q = e.domain.warp_source_position_q32(
                    u128::from(beat) + u128::from(e.domain.warp_phase_beat()?),
                )?;
                return u64::try_from(q >> 32)
                    .map_err(|_| Invalid("invalid gain brush warp position"));
            }
            root.checked_add(phase)
                .ok_or(Invalid("gain brush frame overflow"))
        };
        while left <= right {
            let pos = position(left)?;
            if !looping && pos >= length {
                break;
            }
            passes += 1;
            if passes > MAX_AUDIO_POINTS {
                return Err(Invalid("Too many source repeats for gain painting"));
            }
            let mut last = right;
            if position(right)? / length != pos / length {
                let mut high = right;
                last = left;
                while high - last > 1 {
                    let mid = last + (high - last) / 2;
                    if position(mid)? / length == pos / length {
                        last = mid
                    } else {
                        high = mid
                    }
                }
            }
            let mut knots = vec![left, last];
            let a = path.partition_point(|p| p.frame < left);
            let b = path.partition_point(|p| p.frame <= last);
            knots.extend(path[a..b].iter().map(|p| p.frame));
            knots.extend(
                pins.iter()
                    .copied()
                    .filter(|f| (*f >= left) && (*f <= last)),
            );
            knots.sort_unstable();
            knots.dedup();
            let mut paint = Vec::new();
            for frame in knots {
                let point = at(path, frame).gain(offset + position(frame)? % length);
                if paint
                    .last()
                    .is_some_and(|p: &SourceGainPoint| p.frame == point.frame)
                {
                    paint.pop();
                }
                paint.push(point);
            }
            splice(&mut points, paint, frames);
            changed = true;
            left = last + 1;
        }
    }
    if points.len() > MAX_AUDIO_POINTS {
        return Err(Invalid(
            "Gain envelope is full · shorten the stroke or simplify the curve",
        ));
    }
    Ok(changed.then_some(points))
}

pub(super) fn command(
    project: &Project,
    track: TrackId,
    path: &[Sample],
) -> Result<Option<ClipCommand>, Invalid> {
    if path.len() < 2 {
        return Ok(None);
    }
    let start = path[0].frame;
    let end = path.last().unwrap().frame;
    let track = project
        .track(track)
        .ok_or(Invalid("missing gain brush track"))?;
    let mut audio = Vec::new();
    let mut velocities = Vec::new();
    for clip in track.clips() {
        if clip.start() < end
            && clip.start() + clip.duration() > start
            && let Some(points) = audio_points(project, clip, path, start, end)?
        {
            audio.push((clip.id(), points));
        }
    }
    let tempo = project.tempo_map();
    for clip in track.midi_clips() {
        let clip_end = clip
            .start()
            .raw()
            .checked_add(clip.arrangement_length().raw())
            .ok_or(Invalid("MIDI clip end overflow"))?;
        if tempo.beat_to_frame(clip.start())? > end
            || tempo.beat_to_frame(BeatTime::from_raw(clip_end))? <= start
        {
            continue;
        }
        let mut changes = Vec::new();
        let playback = clip.source_playback()?;
        for note in clip.notes() {
            let plan = playback.note_occurrences(note.start(), note.duration())?;
            // Seek directly to the last attack in range, even for long loops.
            let onset = |i: u64| -> Result<u64, Invalid> {
                let occurrence = plan
                    .iter()
                    .nth(i as usize)
                    .ok_or(Invalid("invalid MIDI occurrence"))?;
                let raw = clip
                    .start()
                    .raw()
                    .checked_add(occurrence.timeline_start().raw())
                    .ok_or(Invalid("velocity brush time overflow"))?;
                tempo.beat_to_frame(BeatTime::from_raw(raw))
            };
            let (mut lo, mut hi) = (0, plan.count());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if onset(mid)? <= end {
                    lo = mid + 1
                } else {
                    hi = mid
                }
            }
            if lo > 0 {
                let frame = onset(lo - 1)?;
                if frame >= start {
                    let value = at(path, frame).velocity();
                    if value != note.velocity() {
                        changes.push((note.id(), value));
                    }
                }
            }
        }
        if !changes.is_empty() {
            velocities.push((clip.id(), changes));
        }
    }
    Ok((!audio.is_empty() || !velocities.is_empty())
        .then_some(ClipCommand::PaintClipDynamics { audio, velocities }))
}
