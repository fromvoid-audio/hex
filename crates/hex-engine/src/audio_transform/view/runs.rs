//! Piecewise repeat playback. A run owns one processed root, regardless of
//! how many complete cycles fit before the next change of processing clock.
//! A root spanning a tempo change keeps its exact occurrence-specific DSP.
use super::*;
pub(in crate::audio_transform) mod directed;
use hex_project::{AudioViewMode, TempoMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepeatSchedule {
    Constant(crate::MusicalRepeat),
    DirectedFrames {
        window: hex_project::ContentWindow,
        source: u64,
        period: u64,
        phase: u64,
        fade: Option<Arc<directed::FrameFade>>,
    },
    Runs(Arc<Program>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Program {
    roots: Box<[Run]>,
    read_origin: u64,
    frames: u64,
    fade: Option<RetimedFade>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    index: u64,
    count: u64,
    start: u64,
    end: u64,
    origin: i128,
    frames: u64,
    offset: u64,
    first: u64,
    cycle: u64,
    length: u64,
    clock: Clock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Clock {
    Once,
    Frames {
        period: u64,
        next: u64,
        first_end: u64,
    },
    Beats {
        point: Point,
        next: i128,
        period: i128,
        factor: i128,
    },
}

// Precomputed local Q32 origin. Never round a cycle to an integer period:
// each seam rounds from its own absolute beat, including after a seek.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Point {
    beat: i128,
    frame: i128,
    bpm: i128,
}
const ONE: i128 = 1 << 32;
impl Point {
    fn new(map: &TempoMap, index: usize, shift: i128) -> Result<Self, Invalid> {
        let p = map.points()[index];
        Ok(Self {
            beat: i128::from(p.beat().raw()),
            frame: i128::try_from(map.beat_to_frame_q32(p.beat())?)
                .map_err(|_| Invalid("repeat tempo prefix overflow"))?
                + shift * ONE,
            bpm: i128::from(p.tempo().micro_bpm()),
        })
    }
    fn frame(&self, beat: i128, factor: i128) -> i128 {
        (self.frame + ((beat - self.beat) * factor).div_euclid(self.bpm) + ONE / 2).div_euclid(ONE)
    }
    fn beat(&self, frame: i128, factor: i128) -> i128 {
        if (self.frame + ONE / 2).div_euclid(ONE) == frame {
            return self.beat;
        }
        self.beat + ((frame * ONE - self.frame) * self.bpm + factor / 2).div_euclid(factor)
    }
}

impl Run {
    fn index(&self, position: u64) -> Option<usize> {
        if position >= self.end {
            return None;
        }
        let (base, age) = match &self.clock {
            Clock::Frames {
                first_end, next, ..
            } if position >= *first_end && position < *next => return None,
            Clock::Frames { period, next, .. } if position >= *next => {
                let age = (position - next) % period;
                if age >= self.length {
                    return None;
                }
                (self.cycle, age)
            }
            Clock::Beats {
                point,
                next,
                period,
                factor,
            } if i128::from(position) >= point.frame(*next, *factor) => {
                // Latest beat whose nearest-frame projection is <= position.
                let limit = ((i128::from(position) * ONE + ONE / 2 - point.frame) * point.bpm - 1)
                    .div_euclid(*factor)
                    + point.beat;
                let seam = next + (limit - next).div_euclid(*period) * period;
                let age = u64::try_from(i128::from(position) - point.frame(seam, *factor)).ok()?;
                (self.cycle, age.min(self.length - 1))
            }
            _ => (self.first, position.checked_sub(self.start)?),
        };
        let index = base.checked_add(age)?;
        (index < self.frames).then(|| (self.offset + index) as usize)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RetimedFade {
    shape: hex_project::ClipFade,
    placement: Box<[Point]>,
    author: Box<[Point]>,
    factor: i128,
    reference: i128,
    origin: i128,
    displacement: i128,
    first: i128,
}
impl RetimedFade {
    fn new(edit: &AudioClipEdit, projection: &AudioViewProjection) -> Result<Self, Invalid> {
        let domain = &edit.domain;
        let author = domain
            .fade_projection
            .as_ref()
            .ok_or(Invalid("missing repeat fade clock"))?;
        let tempo = projection.placement_tempo();
        let reference = projection.placement_reference();
        let shift = i128::from(projection.frame_at_elapsed(0)?)
            - hex_project::audio_projection_frame(tempo, reference)?;
        let points = |map: &TempoMap, shift| {
            (0..map.points().len())
                .map(|i| Point::new(map, i, shift))
                .collect::<Result<Box<[_]>, Invalid>>()
        };
        Ok(Self {
            shape: domain.fade,
            placement: points(tempo, shift)?,
            author: points(&author.tempo, 0)?,
            factor: i128::from(tempo.sample_rate()) * 60_000_000,
            reference,
            origin: author.origin_beat_raw,
            displacement: domain.outer_fade_displacement()?,
            first: hex_project::audio_projection_frame(&author.tempo, author.origin_beat_raw)?,
        })
    }
    fn gain(&self, start: u64, position: u64) -> f32 {
        let frame = i128::from(position);
        let elapsed = if position == start {
            0
        } else {
            let i = self
                .placement
                .partition_point(|p| p.frame + ONE / 2 < (frame + 1) * ONE)
                .saturating_sub(1);
            self.placement[i].beat(frame, self.factor) - self.reference
        };
        let age = elapsed + self.displacement;
        if age < 0 {
            return 0.0;
        }
        let beat = self.origin + age;
        let i = self
            .author
            .partition_point(|p| p.beat <= beat)
            .saturating_sub(1);
        let age = self.author[i].frame(beat, self.factor) - self.first;
        u64::try_from(age).map_or(0.0, |age| self.shape.gain_at(age))
    }
}

impl From<crate::MusicalRepeat> for RepeatSchedule {
    fn from(value: crate::MusicalRepeat) -> Self {
        Self::Constant(value)
    }
}
impl RepeatSchedule {
    /// Translate absolute seam and fade clocks on control. Source runs and
    /// directed windows already read relative to the playback start.
    pub(crate) fn relocate(&mut self, from: u64, to: u64) {
        if from == to {
            return;
        }
        let delta = i128::from(to) - i128::from(from);
        match self {
            Self::Constant(repeat) => repeat.displacement += delta,
            Self::Runs(program) if program.fade.is_some() => {
                if let Some(fade) = &mut Arc::make_mut(program).fade {
                    for point in &mut fade.placement {
                        point.frame += delta * ONE;
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn validate(&self, start: u64, frames: u64) -> Result<(), Invalid> {
        match self {
            Self::Constant(repeat) => repeat.validate(start, frames),
            Self::DirectedFrames {
                source,
                period,
                phase,
                ..
            } if phase < period && source.checked_add(*period).is_some_and(|end| end <= frames) => {
                Ok(())
            }
            Self::Runs(program) if program.frames == frames => Ok(()),
            _ => Err(Invalid("repeat schedule differs from prepared roots")),
        }
    }
    pub(crate) fn sample(
        &self,
        start: u64,
        position: u64,
        frames: &[crate::Frame],
        apply_fade: bool,
    ) -> crate::Frame {
        let age = position - start;
        let (index, gain) = match self {
            Self::Constant(repeat) => (repeat.source_index(start, position), None),
            Self::DirectedFrames {
                window,
                source,
                period,
                phase,
                fade,
            } => {
                let index = window
                    .read_position(age)
                    .ok()
                    .map(|pos| (*source + ((pos % period) + phase) % period) as usize);
                let gain = fade
                    .as_ref()
                    .map(|fade| fade.gain(age, *source, *phase, *period));
                (index, gain)
            }
            Self::Runs(program) => {
                let read_position = program.read_origin + age;
                let i = program
                    .roots
                    .partition_point(|run| run.start <= read_position);
                let index = i
                    .checked_sub(1)
                    .and_then(|i| program.roots[i].index(read_position));
                (
                    index,
                    program
                        .fade
                        .as_ref()
                        .filter(|_| apply_fade)
                        .map(|fade| fade.gain(start, position)),
                )
            }
        };
        let sample = index
            .and_then(|i| frames.get(i).copied())
            .unwrap_or_default();
        if let Some(gain) = gain {
            sample.map(|x| x * gain)
        } else {
            sample
        }
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        match self {
            Self::Constant(_) => 0,
            Self::DirectedFrames { fade, .. } => fade.as_ref().map_or(0, |f| {
                std::mem::size_of_val(&**f) + 2 * std::mem::size_of::<usize>()
            }),
            Self::Runs(program) => {
                std::mem::size_of::<Program>()
                    + 2 * std::mem::size_of::<usize>()
                    + std::mem::size_of_val(&*program.roots)
                    + program.fade.as_ref().map_or(0, |fade| {
                        std::mem::size_of_val(&*fade.placement)
                            + std::mem::size_of_val(&*fade.author)
                    })
            }
        }
    }
}

pub(in super::super) fn plan(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
    retimed: bool,
) -> Result<Option<loops::SharedLoopPlan>, Invalid> {
    if !edit
        .placement
        .is_some_and(|p| p.mode == AudioViewMode::Repeat)
    {
        return Ok(None);
    };
    let count = projection.occurrence_count();
    if edit.content_view.is_some() || count == 0 {
        return Ok(None);
    }
    let musical = matches!(edit.domain.clock, AudioDomainClock::Beats(_));
    let tempo = projection.placement_tempo();
    let period = edit.view_end - edit.view_start;
    let mut roots = Vec::new();
    let mut i = 0;
    let mut frames = 0u64;
    let mut shared = false;
    while i < count {
        let first = projection.occurrence(i)?;
        validate_copy(clip, first)?;
        let mut run = Run {
            index: i,
            count: 1,
            start: first.destination_start,
            end: first.destination_end,
            origin: first.root_origin,
            frames: first.root_frame_length,
            offset: frames,
            first: first.root_start,
            cycle: 0,
            length: 0,
            clock: Clock::Once,
        };
        frames = frames
            .checked_add(run.frames)
            .filter(|n| *n <= MAX_AUDIO_DOMAIN_FRAMES)
            .ok_or(Invalid(
                "audio placement exceeds bounded full-root preparation work",
            ))?;
        let mut n = count - i;
        if musical {
            // Only roots wholly inside a constant section can be translated.
            // Jump over the complete run, leaving seam roots to the original DSP.
            let at = tempo
                .points()
                .partition_point(|p| i128::from(p.beat().raw()) <= first.root_origin)
                .saturating_sub(1);
            if let Some(change) = tempo.points().get(at + 1) {
                let room = i128::from(change.beat().raw())
                    - first.root_origin
                    - i128::from(edit.domain.clock.length());
                n = n.min(if room < 0 {
                    1
                } else {
                    u64::try_from(1 + room / i128::from(period)).unwrap_or(u64::MAX)
                });
            }
            if n > 1 {
                let next = projection.occurrence(i + 1)?;
                let beat = projection.placement_reference() + i128::from(next.elapsed_start);
                let shift = i128::from(next.destination_start)
                    - hex_project::audio_projection_frame(tempo, beat)?;
                let point = Point::new(tempo, at, shift)?;
                let factor = i128::from(tempo.sample_rate()) * 60_000_000;
                if i128::from(period) * factor < point.bpm * ONE {
                    return Err(Invalid("musical repeat cycle is shorter than one frame"));
                }
                let last = projection.occurrence(i + n - 1)?;
                if point.frame(beat + i128::from(n - 2) * i128::from(period), factor)
                    != i128::from(last.destination_start)
                {
                    return Err(Invalid("repeat schedule differs from projected seam"));
                }
                run.cycle = next.root_start.min(run.frames - 1);
                run.length = next
                    .root_end
                    .max(first.root_end)
                    .min(run.frames)
                    .saturating_sub(run.cycle)
                    .max(1);
                run.clock = Clock::Beats {
                    point,
                    next: beat,
                    period: i128::from(period),
                    factor,
                };
                run.end = last.destination_end;
            }
        } else if n > 1 {
            let next = projection.occurrence(i + 1)?;
            run.clock = Clock::Frames {
                period: projection.repeat_period(),
                next: next.destination_start,
                first_end: first.destination_end,
            };
            run.cycle = edit.view_start;
            run.length = period;
            run.end = projection.occurrence(count - 1)?.destination_end;
        }
        run.count = n;
        shared |= n > 1;
        roots
            .try_reserve(1)
            .map_err(|_| Invalid("repeat schedule allocation failed"))?;
        roots.push(run);
        i += n;
    }
    if !shared
        && !retimed
        && clip.duration() <= MAX_AUDIO_DOMAIN_FRAMES
        && count <= MAX_VIEW_OCCURRENCES
    {
        return Ok(None);
    }
    let fade = retimed
        .then(|| RetimedFade::new(edit, projection))
        .transpose()?;
    let program = Program {
        roots: roots.into_boxed_slice(),
        read_origin: clip.start(),
        frames,
        fade,
    };
    Ok(Some(loops::SharedLoopPlan::scheduled(
        frames,
        RepeatSchedule::Runs(Arc::new(program)),
    )))
}

impl AudioTransformPreparation {
    pub(super) fn prepare_runs(
        &self,
        target: ViewCompileTarget<'_>,
        source: &Audio,
        window_offset: u64,
        program: &Program,
    ) -> Result<Audio, Invalid> {
        let prepare = |run: &Run| {
            let edit = occurrence_edit(target.edit, run.origin, self, target.tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                target.tempo_map,
                &edit,
                target.asset,
                source,
                window_offset,
            )?;
            if root.frames().len() as u64 != run.frames {
                return Err(Invalid("repeat root differs from projected length"));
            }
            Ok(root)
        };
        if let [root] = &*program.roots {
            return prepare(root);
        }
        let ViewCompileTarget {
            clip,
            asset,
            tempo_map,
            edit,
        } = target;
        if let Some(audio) = self.lookup_key(source, asset, |key| {
            key.matches_view(edit, tempo_map, clip.start(), clip.duration(), true)
        })? {
            return Ok(audio);
        }
        let projection = AudioViewProjection::new(clip, tempo_map)?;
        let mut events =
            if self.entry_limit > 0 && projection.occurrence_count() <= MAX_VIEW_OCCURRENCES {
                PreparedEventOccurrences::admit(
                    projection.occurrence_count(),
                    super::super::preview_peaks::event_source_budget(),
                )
            } else {
                None
            };
        let length = program.frames as usize;
        let reservation =
            self.reserve_with_eviction(length * std::mem::size_of::<crate::Frame>())?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(length)
            .map_err(|_| Invalid("repeat roots allocation failed"))?;
        for run in &program.roots {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let root = prepare(run)?;
            frames.extend_from_slice(root.frames());
            if let Some(table) = events.as_mut() {
                let Some(peaks) = self
                    .event_source_peaks(&root)
                    .filter(|p| p.musical_clock().is_some())
                else {
                    events = None;
                    continue;
                };
                for i in run.index..run.index + run.count {
                    let occurrence = projection.occurrence(i)?;
                    if occurrence.root_frame_length != run.frames {
                        events = None;
                        break;
                    }
                    table.push_at(occurrence, Arc::clone(&peaks), run.origin);
                }
            }
        }
        let audio = crate::audio_from_derived(source.sample_rate(), frames, reservation)?;
        self.retain(Entry {
            source: source.clone(),
            key: EntryKey::View {
                packed_roots: true,
                edit: edit.clone(),
                tempo: self.shared_tempo(tempo_map)?,
                start: clip.start(),
                duration: clip.duration(),
            },
            algorithm_version: hex_warp::ALGORITHM_VERSION,
            conversion: asset.conversion_version(),
            source_rate: asset.source_sample_rate(),
            prepared: audio.clone(),
            event_source_peaks: None,
            event_source_occurrences: events.map(Arc::new),
            event_sources: None,
            musical_outer_peaks: None,
            bytes: length * std::mem::size_of::<crate::Frame>(),
        })?;
        Ok(audio)
    }
}
