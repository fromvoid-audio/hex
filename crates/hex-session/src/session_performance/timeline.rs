//! Turn confirmed route changes into Arrangement ranges per track.

use super::capture::{SessionPerformanceCapture, SessionPerformanceError};
use hex_engine::AppliedSessionRouteTarget as Target;
use hex_project::{
    BeatTime, ClipCommand, ClipId, Command, ConsoleElapsed, ConsoleTake, ConsoleTakeClip, Project,
    TempoMap, TrackCommand, TrackId, grid_beat_at_frame,
};

/// A take placed on the timeline, ready to write as one edit.
#[derive(Clone, Debug)]
pub struct SessionPerformanceTake {
    takes: Vec<ConsoleTake>,
    /// Arrangement clips that writing the take would cut or remove.
    pub replaced_clips: usize,
}

impl SessionPerformanceTake {
    pub fn is_empty(&self) -> bool {
        self.takes.is_empty()
    }

    /// First and last Arrangement frame that the take writes.
    pub fn range(&self) -> Option<(u64, u64)> {
        let start = self.takes.iter().map(|take| take.start).min()?;
        Some((start, self.takes.iter().map(|take| take.end).max()?))
    }

    pub fn command(self) -> Command {
        Command::from(ClipCommand::PlaceConsolePerformance(self.takes.into()))
    }

    /// The clips and `automation` in one undo step.
    pub fn command_with(self, mut automation: Vec<Command>) -> Command {
        if automation.is_empty() {
            return self.command();
        }
        if !self.is_empty() {
            automation.insert(0, self.command());
        }
        Command::from(TrackCommand::RetrospectiveCapture {
            commands: automation,
            session_notes: None,
        })
    }
}

/// Arrangement frames in which one owner played without a break.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    start: u64,
    end: u64,
    /// `None` where the Arrangement itself played.
    played: Option<Option<ConsoleTakeClip>>,
}

/// Raw beats between two frames, exact when both lie on the grid.
fn beats(tempo: &TempoMap, start: u64, end: u64) -> Result<u64, SessionPerformanceError> {
    let beat = |frame| {
        grid_beat_at_frame(tempo, frame)
            .map(BeatTime::raw)
            .map_err(|_| SessionPerformanceError::InvalidTiming)
    };
    beat(end)?
        .checked_sub(beat(start)?)
        .ok_or(SessionPerformanceError::InvalidTiming)
}

impl Stretch {
    /// The same playback, starting at a later Arrangement frame.
    fn starting_at(
        mut self,
        frame: u64,
        tempo: &TempoMap,
    ) -> Result<Self, SessionPerformanceError> {
        if let Some(Some(clip)) = &mut self.played {
            clip.elapsed = match clip.elapsed {
                ConsoleElapsed::Audio(frames) => ConsoleElapsed::Audio(
                    frames
                        .checked_add(frame - self.start)
                        .ok_or(SessionPerformanceError::InvalidTiming)?,
                ),
                ConsoleElapsed::LoopedAudio {
                    launch_frame,
                    frame: prior,
                    region,
                } => ConsoleElapsed::LoopedAudio {
                    launch_frame,
                    frame: prior
                        .checked_add(frame - self.start)
                        .ok_or(SessionPerformanceError::InvalidTiming)?,
                    region,
                },
                ConsoleElapsed::Midi(beat) => ConsoleElapsed::Midi(BeatTime::from_raw(
                    beat.raw()
                        .checked_add(beats(tempo, self.start, frame)?)
                        .ok_or(SessionPerformanceError::InvalidTiming)?,
                )),
            };
        }
        self.start = frame;
        Ok(self)
    }
}

/// Lay `next` over earlier loop passes.
fn paint(
    row: &mut Vec<Stretch>,
    next: Stretch,
    tempo: &TempoMap,
) -> Result<(), SessionPerformanceError> {
    let mut kept = Vec::with_capacity(row.len() + 2);
    for old in row.drain(..) {
        if old.end <= next.start || old.start >= next.end {
            kept.push(old);
            continue;
        }
        if old.start < next.start {
            kept.push(Stretch {
                end: next.start,
                ..old
            });
        }
        if old.end > next.end {
            kept.push(old.starting_at(next.end, tempo)?);
        }
    }
    kept.push(next);
    *row = kept;
    Ok(())
}

/// The clip and its playing time when `owner` takes over at `frame` and `beat`.
fn played(
    owner: Target,
    frame: u64,
    beat: BeatTime,
    region: Option<(u64, u64)>,
) -> Option<Option<ConsoleTakeClip>> {
    match owner {
        Target::Arrangement => None,
        Target::Silence => Some(None),
        Target::SessionMidi { clip, origin } => Some(Some(ConsoleTakeClip {
            id: clip,
            elapsed: ConsoleElapsed::Midi(BeatTime::from_raw(
                origin
                    .elapsed_at_anchor
                    .raw()
                    .saturating_add(beat.raw().saturating_sub(origin.performance_anchor.raw())),
            )),
        })),
        Target::SessionAudio { clip, launch_frame } => Some(Some(ConsoleTakeClip {
            id: clip,
            elapsed: match region {
                Some(region) => ConsoleElapsed::LoopedAudio {
                    launch_frame,
                    frame,
                    region,
                },
                None => ConsoleElapsed::Audio(frame.saturating_sub(launch_frame)),
            },
        })),
    }
}

pub(super) fn resolve(
    capture: &SessionPerformanceCapture,
    project: &Project,
) -> Result<SessionPerformanceTake, SessionPerformanceError> {
    let tempo = &capture.tempo;
    let mut takes = Vec::new();
    let mut replaced_clips = 0;
    for (&track, &initial) in &capture.routes {
        let first = capture.start.performance_frame;
        // Changes at one frame keep their order, so the last one wins.
        let mut owners = vec![(first, capture.start_beat, initial)];
        for event in capture.events.iter().filter(|event| event.track == track) {
            if owners
                .last()
                .is_some_and(|last| last.0 == event.performance_frame)
            {
                owners.pop();
            }
            owners.push((event.performance_frame, event.beat, event.target));
        }
        let mut row = Vec::new();
        for (index, &(from, beat, owner)) in owners.iter().enumerate() {
            let until = owners.get(index + 1).map_or(capture.end, |next| next.0);
            let mut rest = played(
                owner,
                from,
                beat,
                capture
                    .start
                    .loop_region
                    .filter(|&(_, end)| capture.start.content_frame < end),
            );
            let mut at = from;
            while at < until {
                let start = capture
                    .content_at(at)
                    .ok_or(SessionPerformanceError::InvalidTiming)?;
                let mut length = until - at;
                if let Some((_, end)) = capture.start.loop_region
                    && start < end
                {
                    length = length.min(end - start);
                }
                let stretch = Stretch {
                    start,
                    end: start + length,
                    played: rest,
                };
                if capture.start.loop_region.is_none() {
                    // Monotonic time cannot cover an earlier pass. Avoid
                    // rebuilding an entire row for every scene change.
                    row.push(stretch);
                } else {
                    paint(&mut row, stretch, tempo)?;
                }
                rest = stretch.starting_at(stretch.end, tempo)?.played;
                at += length;
            }
        }
        row.sort_unstable_by_key(|stretch| stretch.start);
        row.retain(|stretch| stretch.played.is_some());
        if row.is_empty() {
            continue;
        }
        replaced_clips += overlapped_clips(project, track, &row)?;
        for stretch in row {
            let clip = stretch.played.flatten();
            if clip.is_some_and(|clip| !in_console(project, track, clip.id)) {
                return Err(SessionPerformanceError::ClipRemoved);
            }
            takes.push(ConsoleTake {
                track,
                start: stretch.start,
                end: stretch.end,
                clip,
            });
        }
    }
    Ok(SessionPerformanceTake {
        takes,
        replaced_clips,
    })
}

fn in_console(project: &Project, track: TrackId, clip: ClipId) -> bool {
    project
        .session_cells()
        .iter()
        .any(|cell| cell.track() == track && cell.clip_id() == Some(clip))
}

fn overlapped_clips(
    project: &Project,
    track: TrackId,
    row: &[Stretch],
) -> Result<usize, SessionPerformanceError> {
    let track = project
        .track(track)
        .ok_or(SessionPerformanceError::TrackRemoved)?;
    let hit = |start: u64, end: u64| {
        row.iter()
            .any(|stretch| stretch.start < end && start < stretch.end)
    };
    let mut count = track
        .clips()
        .iter()
        .filter(|clip| hit(clip.start(), clip.start().saturating_add(clip.duration())))
        .count();
    for clip in track.midi_clips() {
        let end = BeatTime::from_raw(clip.start().raw().saturating_add(clip.length().raw()));
        let frame = |beat| {
            project
                .tempo_map()
                .beat_to_frame(beat)
                .map_err(|_| SessionPerformanceError::InvalidTiming)
        };
        count += usize::from(hit(frame(clip.start())?, frame(end)?));
    }
    Ok(count)
}
