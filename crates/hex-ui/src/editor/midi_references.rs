//! Optional arrangement context. Only rectangles cross into paint, so the
//! foreground scene remains the sole owner of hits, selection and editing.
use super::midi_scene::{InsertGeometry, MidiScene, SceneKey};
use hex_project::{BeatTime, MidiNoteInsert, MidiNoteOccurrencePlan, MidiSourcePlayback, Project};
use std::{ops::Range, sync::Arc};

const MAX_RECTS: usize = 8192;

#[derive(Default)]
pub(super) struct References {
    pub enabled: bool,
    cache: Option<(SceneKey, Arc<[InsertGeometry]>)>,
}

impl References {
    pub(super) fn visible(
        &mut self,
        project: &Project,
        scene: &MidiScene,
    ) -> Option<Arc<[InsertGeometry]>> {
        if !self.enabled {
            return None;
        }
        let key = scene.key();
        if let Some((cached, rects)) = &self.cache
            && *cached == key
        {
            return Some(Arc::clone(rects));
        }
        let rects: Arc<[_]> = project_notes(project, scene).into();
        self.cache = Some((key, Arc::clone(&rects)));
        Some(rects)
    }
}

// One source position can occur many times in the song. Use the first
// continuous pass of the edited placement, clipped to the roll viewport.
struct Pass {
    song: Range<i128>,
    origin: i128,
    reversed: bool,
}

impl Pass {
    fn new(playback: MidiSourcePlayback, start: BeatTime, viewport: Range<i128>) -> Option<Self> {
        let start = i128::from(start.raw());
        let duration = playback
            .repeat_boundaries()
            .ok()?
            .and_then(|b| b.boundary(0))
            .unwrap_or(playback.arrangement_duration().raw());
        let reversed = playback.playback_reversed();
        let phase = i128::from(playback.source_phase_at_elapsed(BeatTime::ZERO)?.raw());
        let (origin, visible) = if reversed {
            let origin = start + phase + 1;
            (origin, origin - viewport.end..origin - viewport.start)
        } else {
            let origin = start - phase;
            (origin, origin + viewport.start..origin + viewport.end)
        };
        let song = start.max(visible.start)..(start + i128::from(duration)).min(visible.end);
        (!song.is_empty()).then_some(Self {
            song,
            origin,
            reversed,
        })
    }

    fn source(&self, gate: Range<i128>) -> Option<(BeatTime, BeatTime)> {
        let left = self.song.start.max(gate.start);
        let right = self.song.end.min(gate.end);
        if left >= right {
            return None;
        }
        let start = if self.reversed {
            self.origin - right
        } else {
            left - self.origin
        };
        Some((
            BeatTime::from_raw(start.try_into().ok()?),
            BeatTime::from_raw((right - left).try_into().ok()?),
        ))
    }
}

// The project iterator supports constant-time nth. Seek directly to a
// sustaining gate even if millions of short loops precede this viewport.
fn gates(
    plan: MidiNoteOccurrencePlan,
    clip_start: i128,
    song: Range<i128>,
) -> impl Iterator<Item = Range<i128>> {
    let gate = move |index| {
        let occurrence = plan.iter().nth(usize::try_from(index).ok()?)?;
        let start = clip_start + i128::from(occurrence.timeline_start().raw());
        Some(start..start + i128::from(occurrence.gate_duration().raw()))
    };
    let (mut low, mut high) = (0, plan.count());
    while low < high {
        let mid = low + (high - low) / 2;
        if gate(mid).is_some_and(|g| g.end <= song.start) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    (low..plan.count())
        .map_while(gate)
        .take_while(move |g| g.start < song.end)
}

fn project_notes(project: &Project, scene: &MidiScene) -> Vec<InsertGeometry> {
    let key = scene.key();
    let mut rects = Vec::new();
    let Some(focus) = project.midi_clip(key.clip) else {
        return rects;
    };
    let viewport = key.beat_start..key.beat_start.saturating_add(i128::from(key.beat_span));
    let Some(pass) = focus
        .source_playback()
        .ok()
        .and_then(|p| Pass::new(p, focus.start(), viewport))
    else {
        return rects;
    };
    for track in project.tracks() {
        if track.midi_clips().iter().any(|clip| clip.id() == key.clip) {
            continue;
        }
        for clip in track.midi_clips() {
            let start = i128::from(clip.start().raw());
            if !clip.active()
                || start >= pass.song.end
                || start + i128::from(clip.arrangement_length().raw()) <= pass.song.start
            {
                continue;
            }
            let Ok(playback) = clip.source_playback() else {
                continue;
            };
            for note in clip.notes() {
                if !note.active() || !key.pitch.contains(note.pitch()) {
                    continue;
                }
                let Ok(plan) = playback.note_occurrences(note.start(), note.duration()) else {
                    continue;
                };
                for gate in gates(plan, start, pass.song.clone()) {
                    let Some((start, duration)) = pass.source(gate) else {
                        continue;
                    };
                    if let Some(rect) = scene.insert_geometry(MidiNoteInsert {
                        active: true,
                        start,
                        duration,
                        pitch: note.pitch(),
                        velocity: note.velocity(),
                        channel: note.channel(),
                    }) {
                        rects.push(rect);
                        if rects.len() == MAX_RECTS {
                            return rects;
                        }
                    }
                }
            }
        }
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seek_preserves_sustains_and_excludes_touching_edges() {
        let b = BeatTime::from_raw;
        let p =
            MidiSourcePlayback::new(b(10), b(0), Some((b(0), b(10))), b(10_000_000_000)).unwrap();
        let plan = p.note_occurrences(b(2), b(5)).unwrap();
        let late = 9_000_000_000i128;
        assert_eq!(
            gates(plan, 100, late + 104..late + 122).collect::<Vec<_>>(),
            [late + 102..late + 107, late + 112..late + 117]
        );
        assert_eq!(gates(plan, 100, 107..112).count(), 0);
    }

    #[test]
    fn source_offset_and_loop_seam_clip_the_first_visible_pass() {
        let b = BeatTime::from_raw;
        let p = MidiSourcePlayback::new(b(12), b(2), Some((b(3), b(10))), b(30))
            .unwrap()
            .with_playback_offset(b(2))
            .unwrap();
        let pass = Pass::new(p, b(20), 5..20).unwrap();
        assert_eq!(pass.song, 21..26);
        assert_eq!(pass.source(20..28), Some((b(5), b(5))));
    }
}
