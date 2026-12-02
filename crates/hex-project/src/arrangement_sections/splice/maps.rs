//! Tempo-map, meter-map, and musical loop-region transforms for arrangement
//! section splices.

use super::Transform;
use crate::arrangement_sections::{BeatTime, Invalid, meter};
use crate::{MeterMap, TempoMap, TempoPoint};
use std::collections::BTreeMap;

/// Fence the moved music's tempo. Authored points always stay; a seam that
/// repeats the tempo already in effect there changes no clock, and inserting
/// it anyway piles same-tempo points up with every structural section edit.
pub(in crate::arrangement_sections) fn seam(
    points: &mut BTreeMap<u64, crate::Tempo>,
    beat: u64,
    tempo: crate::Tempo,
) {
    let prevailing = points.range(..=beat).next_back().map(|(_, tempo)| *tempo);
    if points.contains_key(&beat) || prevailing != Some(tempo) {
        points.insert(beat, tempo);
    }
}

pub(super) fn transformed_tempo(old: &TempoMap, transform: Transform) -> Result<TempoMap, Invalid> {
    // Duplicating music cannot change a single global tempo. Preserve its exact
    // clock, including fractional BPMs, rather than adding same-tempo seams.
    if matches!(transform, Transform::Duplicate { .. }) && old.points().len() == 1 {
        return Ok(old.clone());
    }
    let start = transform.start();
    let end = transform.end();
    let length = transform.length();
    let mut points = BTreeMap::<u64, crate::Tempo>::new();
    match transform {
        Transform::Insert { at, length, .. } => {
            let prior = old.points()[old
                .points()
                .partition_point(|point| point.beat() < at)
                .saturating_sub(1)]
            .tempo();
            for point in old.points() {
                if point.beat() < at {
                    points.insert(point.beat().raw(), point.tempo());
                } else {
                    points.insert(
                        point
                            .beat()
                            .raw()
                            .checked_add(length)
                            .ok_or(Invalid("section tempo point overflow"))?,
                        point.tempo(),
                    );
                }
            }
            seam(&mut points, at.raw(), prior);
            seam(&mut points, end.raw(), old.tempo_at(at));
        }
        Transform::Delete { .. } => {
            for point in old.points() {
                if point.beat() < start {
                    points.insert(point.beat().raw(), point.tempo());
                } else if point.beat() >= end {
                    points.insert(point.beat().raw() - length, point.tempo());
                }
            }
            seam(&mut points, start.raw(), old.tempo_at(end));
        }
        Transform::Duplicate { .. } => {
            for point in old.points() {
                let beat = point.beat();
                if beat < end {
                    points.insert(beat.raw(), point.tempo());
                }
                if start <= beat && beat < end {
                    let copied = beat
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("section tempo point overflow"))?;
                    points.insert(copied, point.tempo());
                }
                if beat >= end {
                    let shifted = beat
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("section tempo point overflow"))?;
                    points.insert(shifted, point.tempo());
                }
            }
            seam(&mut points, end.raw(), old.tempo_at(start));
            seam(
                &mut points,
                end.raw()
                    .checked_add(length)
                    .ok_or(Invalid("section tempo end overflow"))?,
                old.tempo_at(end),
            );
        }
    }
    points
        .entry(0)
        .or_insert_with(|| old.tempo_at(BeatTime::ZERO));
    let result = points
        .into_iter()
        .map(|(beat, tempo)| TempoPoint::new(BeatTime::from_raw(beat), tempo))
        .collect();
    TempoMap::new(old.sample_rate(), result)
}

pub(super) fn transformed_meter(old: &MeterMap, transform: Transform) -> Result<MeterMap, Invalid> {
    let start = transform.start();
    let end = transform.end();
    let length = transform.length();
    let mut result = meter::MeterEdit::default();
    match transform {
        Transform::Insert { at, .. } => {
            let prior = old.points()[old
                .points()
                .partition_point(|point| point.beat() < at)
                .saturating_sub(1)]
            .meter();
            for point in old.points() {
                result.original(transform.map_position(point.beat())?, *point);
            }
            result.seam(at, prior);
            result.seam(end, old.meter_at(at));
        }
        Transform::Delete { .. } => {
            for point in old.points() {
                if point.beat() < start || point.beat() >= end {
                    result.original(transform.map_position(point.beat())?, *point);
                }
            }
            result.seam(start, old.meter_at(end));
        }
        Transform::Duplicate { .. } => {
            for point in old.points() {
                let beat = point.beat();
                if beat < end {
                    result.original(beat, *point);
                }
                if beat >= start {
                    result.original(
                        BeatTime::from_raw(
                            beat.raw()
                                .checked_add(length)
                                .ok_or(Invalid("section meter point overflow"))?,
                        ),
                        *point,
                    );
                }
            }
            result.seam(end, old.meter_at(start));
            result.seam(
                BeatTime::from_raw(
                    end.raw()
                        .checked_add(length)
                        .ok_or(Invalid("section meter end overflow"))?,
                ),
                old.meter_at(end),
            );
        }
    }
    result.finish(old.meter_at(BeatTime::ZERO))
}

pub(in crate::arrangement_sections) fn transformed_loop(
    region: Option<crate::LoopRegion>,
    old: &TempoMap,
    new: &TempoMap,
) -> Result<Option<crate::LoopRegion>, Invalid> {
    let Some(region) = region else {
        return Ok(None);
    };
    let start = old.frame_to_beat(region.start())?;
    let end = old.frame_to_beat(region.end())?;
    Ok(Some(crate::LoopRegion::new(
        new.beat_to_frame(start)?,
        new.beat_to_frame(end)?,
        region.enabled(),
    )?))
}
