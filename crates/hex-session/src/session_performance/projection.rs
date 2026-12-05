//! Span building, Arrangement loop-wrap projection, Session MIDI note
//! projection, and `hex-project` command derivation for Session performance
//! commits.

use super::binding::{SessionPerformanceBinding, SessionPerformanceError};
use hex_engine::{AppliedSessionRouteTarget, AppliedSessionRouteTransition, SessionMidiOrigin};
use hex_project::{BeatTime, Command, LoopRegion, MidiNoteInsert, Project, TimeRange};

/// Maximum number of notes projected into one Arrangement MIDI clip segment.
const MAX_PROJECTED_CLIP_NOTES: usize = 16_384;

#[derive(Clone, Copy, Debug)]
struct TrackSpan {
    perf_start: u64,
    perf_end: u64,
    owner: AppliedSessionRouteTarget,
}

fn build_track_spans(
    start_frame: u64,
    end_frame: u64,
    initial: AppliedSessionRouteTarget,
    events: &[AppliedSessionRouteTransition],
) -> Vec<TrackSpan> {
    let mut spans = Vec::new();
    let mut current_start = start_frame;
    let mut current_owner = initial;
    for &event in events {
        let at = event.performance_frame.clamp(start_frame, end_frame);
        if at > current_start {
            spans.push(TrackSpan {
                perf_start: current_start,
                perf_end: at,
                owner: current_owner,
            });
            current_start = at;
        }
        // Same-frame transitions supersede zero-duration intervals in FIFO order.
        current_owner = event.target;
    }
    if end_frame > current_start {
        spans.push(TrackSpan {
            perf_start: current_start,
            perf_end: end_frame,
            owner: current_owner,
        });
    }
    spans
}

/// Split one performance interval `[perf_start, perf_end)` into linear
/// Arrangement content-frame segments `(arr_start, arr_end, seg_perf_start)`.
fn project_to_arrangement_segments(
    perf_origin: u64,
    perf_start: u64,
    perf_end: u64,
    loop_region: Option<LoopRegion>,
) -> Result<Vec<(u64, u64, u64)>, SessionPerformanceError> {
    if perf_end <= perf_start {
        return Ok(Vec::new());
    }
    let Some(region) = loop_region else {
        return Ok(vec![(perf_start, perf_end, perf_start)]);
    };
    let loop_start = region.start();
    let loop_end = region.end();
    let loop_len = loop_end
        .checked_sub(loop_start)
        .filter(|len| *len > 0)
        .ok_or(SessionPerformanceError::TimingDiscontinuity)?;

    let mut segments = Vec::new();
    let mut cursor = perf_start;
    let mut content = if perf_origin < loop_end {
        let elapsed = perf_start
            .checked_sub(perf_origin)
            .ok_or(SessionPerformanceError::TimingDiscontinuity)?;
        let raw = perf_origin
            .checked_add(elapsed)
            .ok_or(SessionPerformanceError::TimingDiscontinuity)?;
        if raw < loop_end {
            raw
        } else {
            loop_start + ((raw - loop_end) % loop_len)
        }
    } else {
        perf_start
    };
    while cursor < perf_end {
        let remaining = perf_end - cursor;
        let to_wrap = if content < loop_end {
            loop_end - content
        } else {
            remaining
        };
        let step = remaining.min(to_wrap);
        segments.push((content, content + step, cursor));
        cursor += step;
        content += step;
        if content == loop_end && cursor < perf_end {
            content = loop_start;
        }
    }
    Ok(segments)
}

/// Project notes from a Session MIDI clip onto a clip-local Arrangement span
/// `[0, clip_length)` starting at `elapsed_start` beats after clip launch.
fn project_session_midi_notes(
    clip: &hex_project::SessionMidiClip,
    elapsed_start: BeatTime,
    clip_length: BeatTime,
) -> Result<Vec<MidiNoteInsert>, SessionPerformanceError> {
    if !clip.active() || clip_length.raw() == 0 {
        return Ok(Vec::new());
    }
    let source = clip.source();
    let source_start = source.source_start().raw();
    let effective_end = source.effective_end().raw();
    let looping = source.looping();
    let loop_start = source.loop_start().raw();
    let loop_end = source.loop_end().raw();
    let base_offset = clip
        .playback_offset()
        .raw()
        .checked_add(elapsed_start.raw())
        .ok_or(SessionPerformanceError::TimingDiscontinuity)?;
    let span_end = base_offset
        .checked_add(clip_length.raw())
        .ok_or(SessionPerformanceError::TimingDiscontinuity)?;

    let mut projected = Vec::new();
    if !looping {
        let window_start = source_start
            .checked_add(base_offset)
            .ok_or(SessionPerformanceError::TimingDiscontinuity)?;
        let window_end = source_start
            .checked_add(span_end)
            .ok_or(SessionPerformanceError::TimingDiscontinuity)?
            .min(effective_end);
        for note in source.notes() {
            if !note.active() {
                continue;
            }
            let n_start = note.start().raw();
            if n_start < window_start || n_start >= window_end {
                continue;
            }
            let n_end = n_start
                .checked_add(note.duration().raw())
                .ok_or(SessionPerformanceError::TimingDiscontinuity)?
                .min(window_end);
            if n_end <= n_start {
                continue;
            }
            if projected.len() >= MAX_PROJECTED_CLIP_NOTES {
                return Err(SessionPerformanceError::Overflow);
            }
            projected.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(n_start - window_start),
                duration: BeatTime::from_raw(n_end - n_start),
                pitch: note.pitch(),
                channel: note.channel(),
                velocity: note.velocity(),
            });
        }
        return Ok(projected);
    }

    let loop_len = loop_end
        .checked_sub(loop_start)
        .filter(|len| *len > 0)
        .ok_or(SessionPerformanceError::UnsupportedSource(
            "session midi clip loop has zero length",
        ))?;
    let first_cycle_len = loop_end
        .checked_sub(source_start)
        .filter(|len| *len > 0)
        .ok_or(SessionPerformanceError::UnsupportedSource(
            "session midi clip start is past loop end",
        ))?;

    // Walk elapsed beats [base_offset, span_end) cycle by cycle.
    let mut elapsed = base_offset;
    while elapsed < span_end {
        let (cycle_source_start, cycle_source_end) = if elapsed < first_cycle_len {
            let s = source_start + elapsed;
            let step = (span_end - elapsed).min(loop_end - s);
            (s, s + step)
        } else {
            let into_loop = (elapsed - first_cycle_len) % loop_len;
            let s = loop_start + into_loop;
            let step = (span_end - elapsed).min(loop_end - s);
            (s, s + step)
        };
        let seg_len = cycle_source_end - cycle_source_start;
        let dest_base = elapsed - base_offset;
        for note in source.notes() {
            if !note.active() {
                continue;
            }
            let n_start = note.start().raw();
            if n_start < cycle_source_start || n_start >= cycle_source_end {
                continue;
            }
            let n_end = n_start
                .checked_add(note.duration().raw())
                .ok_or(SessionPerformanceError::TimingDiscontinuity)?
                .min(loop_end);
            let local_start = dest_base + (n_start - cycle_source_start);
            let local_end = (dest_base + (n_end - cycle_source_start)).min(clip_length.raw());
            if local_end <= local_start {
                continue;
            }
            if projected.len() >= MAX_PROJECTED_CLIP_NOTES {
                return Err(SessionPerformanceError::Overflow);
            }
            projected.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(local_start),
                duration: BeatTime::from_raw(local_end - local_start),
                pitch: note.pitch(),
                channel: note.channel(),
                velocity: note.velocity(),
            });
        }
        elapsed += seg_len;
    }
    Ok(projected)
}

pub(super) fn derive_commands(
    project: &Project,
    binding: &SessionPerformanceBinding,
    events: &[AppliedSessionRouteTransition],
    end_frame: u64,
) -> Result<Vec<Command>, SessionPerformanceError> {
    let mut commands = Vec::new();
    for &track in &binding.tracks {
        let initial = binding
            .initial_routes
            .get(&track)
            .copied()
            .unwrap_or(AppliedSessionRouteTarget::Arrangement);
        let track_events: Vec<_> = events
            .iter()
            .copied()
            .filter(|e| e.track == track)
            .collect();
        let spans = build_track_spans(binding.start_frame, end_frame, initial, &track_events);

        for span in spans {
            let segments = project_to_arrangement_segments(
                binding.start_frame,
                span.perf_start,
                span.perf_end,
                binding.loop_region,
            )?;
            for (arr_start, arr_end, seg_perf_start) in segments {
                let duration = arr_end - arr_start;
                if duration == 0 {
                    continue;
                }
                match span.owner {
                    AppliedSessionRouteTarget::Arrangement => {
                        // Existing Arrangement clips remain untouched.
                    }
                    AppliedSessionRouteTarget::Silence => {
                        let range = TimeRange::new(vec![track], arr_start, arr_end)
                            .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                        commands.push(Command::from(hex_project::ClipCommand::DeleteTimeRange {
                            range,
                        }));
                    }
                    AppliedSessionRouteTarget::SessionMidi { clip, origin } => {
                        let session_clip = project.session_midi_clip(clip).ok_or(
                            SessionPerformanceError::UnsupportedSource(
                                "session midi clip no longer exists",
                            ),
                        )?;
                        let start_beat = binding
                            .tempo
                            .frame_to_beat(arr_start)
                            .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                        let end_beat = binding
                            .tempo
                            .frame_to_beat(arr_end)
                            .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                        let length_raw = end_beat
                            .raw()
                            .checked_sub(start_beat.raw())
                            .filter(|len| *len > 0)
                            .ok_or(SessionPerformanceError::TimingDiscontinuity)?;
                        let length = BeatTime::from_raw(length_raw);
                        let perf_beat = binding
                            .tempo
                            .frame_to_beat(seg_perf_start)
                            .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                        let elapsed_start = session_midi_elapsed(origin, perf_beat);
                        let notes =
                            project_session_midi_notes(session_clip, elapsed_start, length)?;
                        commands.push(Command::from(
                            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                                track,
                                start: start_beat,
                                length,
                                notes,
                            },
                        ));
                    }
                    AppliedSessionRouteTarget::SessionAudio { clip, launch_frame } => {
                        let session_clip = project.session_audio_clip(clip).ok_or(
                            SessionPerformanceError::UnsupportedSource(
                                "session audio clip no longer exists",
                            ),
                        )?;
                        if !session_clip.active() {
                            let range = TimeRange::new(vec![track], arr_start, arr_end)
                                .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                            commands.push(Command::from(
                                hex_project::ClipCommand::DeleteTimeRange { range },
                            ));
                            continue;
                        }
                        let source_start = session_clip.source_start();
                        let source_end = session_clip.source_end();
                        let source_length = source_end
                            .checked_sub(source_start)
                            .filter(|len| *len > 0)
                            .ok_or(SessionPerformanceError::UnsupportedSource(
                                "session audio clip has zero source length",
                            ))?;
                        let elapsed = seg_perf_start.saturating_sub(launch_frame);
                        if let Some(loop_range) = session_clip.loop_range() {
                            let loop_len = loop_range.end().saturating_sub(loop_range.start());
                            if loop_len == 0 {
                                return Err(SessionPerformanceError::UnsupportedSource(
                                    "session audio loop has zero length",
                                ));
                            }
                            let first_len = loop_range.end().saturating_sub(source_start);
                            if elapsed < first_len && loop_range.start() != source_start {
                                let intro_rem = first_len - elapsed;
                                let intro_dur = duration.min(intro_rem);
                                commands.push(Command::from(hex_project::ClipCommand::PlaceClip {
                                    track,
                                    asset: session_clip.asset(),
                                    start: arr_start,
                                    duration: intro_dur,
                                    source_offset: source_start + elapsed,
                                    source_length,
                                    looping: false,
                                }));
                                if intro_dur < duration {
                                    commands.push(Command::from(
                                        hex_project::ClipCommand::PlaceClip {
                                            track,
                                            asset: session_clip.asset(),
                                            start: arr_start + intro_dur,
                                            duration: duration - intro_dur,
                                            source_offset: loop_range.start(),
                                            source_length: loop_len,
                                            looping: true,
                                        },
                                    ));
                                }
                            } else {
                                let offset = if elapsed < first_len {
                                    source_start + elapsed
                                } else {
                                    loop_range.start() + ((elapsed - first_len) % loop_len)
                                };
                                commands.push(Command::from(hex_project::ClipCommand::PlaceClip {
                                    track,
                                    asset: session_clip.asset(),
                                    start: arr_start,
                                    duration,
                                    source_offset: offset,
                                    source_length: loop_len,
                                    looping: true,
                                }));
                            }
                        } else {
                            let remaining =
                                source_end.saturating_sub(source_start.saturating_add(elapsed));
                            if remaining == 0 {
                                let range = TimeRange::new(vec![track], arr_start, arr_end)
                                    .map_err(|_| SessionPerformanceError::TimingDiscontinuity)?;
                                commands.push(Command::from(
                                    hex_project::ClipCommand::DeleteTimeRange { range },
                                ));
                            } else {
                                let audible = duration.min(remaining);
                                commands.push(Command::from(hex_project::ClipCommand::PlaceClip {
                                    track,
                                    asset: session_clip.asset(),
                                    start: arr_start,
                                    duration: audible,
                                    source_offset: source_start + elapsed,
                                    source_length,
                                    looping: false,
                                }));
                                if audible < duration {
                                    let range =
                                        TimeRange::new(vec![track], arr_start + audible, arr_end)
                                            .map_err(|_| {
                                            SessionPerformanceError::TimingDiscontinuity
                                        })?;
                                    commands.push(Command::from(
                                        hex_project::ClipCommand::DeleteTimeRange { range },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(commands)
}

fn session_midi_elapsed(origin: SessionMidiOrigin, performance_beat: BeatTime) -> BeatTime {
    let delta = performance_beat
        .raw()
        .saturating_sub(origin.performance_anchor.raw());
    BeatTime::from_raw(origin.elapsed_at_anchor.raw().saturating_add(delta))
}
