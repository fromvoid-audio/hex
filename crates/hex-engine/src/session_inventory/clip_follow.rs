//! Console clip follow rules, resolved to playable targets on control.
use hex_project::{ClipFollowTarget, ClipId, Project, SessionCellContent};
use std::{collections::BTreeMap, sync::Arc};

/// What a cell's clip starts next, on the clip's own clock: raw beats for MIDI
/// and frames for audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedClipFollow {
    targets: FollowTargets,
    passes: u16,
    clock: PassClock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FollowTargets {
    One(ClipId),
    /// One of `members`, shared by the clips of a track, except `skip`.
    Pool {
        members: Arc<[ClipId]>,
        skip: Option<ClipId>,
    },
}

impl FollowTargets {
    fn pick(&self, random: u64) -> Option<ClipId> {
        match self {
            Self::One(target) => Some(*target),
            Self::Pool { members, skip } => {
                let open = || members.iter().filter(|member| Some(**member) != *skip);
                let count = u64::try_from(open().count()).ok()?;
                let index = usize::try_from(random.checked_rem(count)?).ok()?;
                open().nth(index).copied()
            }
        }
    }
}

/// Where the passes of one playback end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PassClock {
    /// Length from the source start to the loop end, or to the end.
    first_pass: u64,
    /// Length of one repeat, or zero for a clip that plays once.
    cycle: u64,
    /// Where in the playback a launch begins.
    offset: u64,
}

/// Every rule whose target can play now. Rules without one are left out.
pub(crate) fn prepare(project: &Project) -> BTreeMap<ClipId, PreparedClipFollow> {
    let mut follows = BTreeMap::new();
    let mut orders = BTreeMap::new();
    for cell in project.session_cells() {
        let Some((clip, action)) = cell.content().clip_id().zip(cell.content().follow_action())
        else {
            continue;
        };
        let track = cell.track();
        let (order, pool) = orders.entry(track).or_insert_with(|| {
            let order = project.track_follow_order(track);
            let pool: Arc<[ClipId]> = order.pool().collect();
            (order, pool)
        });
        let targets = match action.target() {
            ClipFollowTarget::Pool { repeat } => FollowTargets::Pool {
                members: Arc::clone(pool),
                skip: (!repeat).then_some(clip),
            },
            ClipFollowTarget::Next | ClipFollowTarget::Clip(_) => {
                let Some(target) = order.target(clip, action) else {
                    continue;
                };
                FollowTargets::One(target)
            }
        };
        if targets.pick(0).is_none() {
            continue;
        }
        let (first_pass, cycle, offset) = match cell.content() {
            SessionCellContent::Midi(clip) => {
                let source = clip.source();
                let length = |start: hex_project::BeatTime, end: hex_project::BeatTime| {
                    end.raw().saturating_sub(start.raw())
                };
                let cycle = if source.looping() {
                    length(source.loop_start(), source.loop_end())
                } else {
                    0
                };
                let first = length(source.source_start(), source.effective_end());
                (first, cycle, clip.playback_offset().raw())
            }
            SessionCellContent::Audio(clip) if clip.launch_repeats() => {
                let Some(cycle) = clip.placement_cycle(project.tempo_map()).ok().flatten() else {
                    continue;
                };
                let Ok(first) = clip.first_pass_frames(project.tempo_map()) else {
                    continue;
                };
                (first, cycle.end() - cycle.start(), 0)
            }
            SessionCellContent::Audio(clip) => {
                let cycle = clip.loop_range();
                let end = cycle.map_or(clip.source_end(), |cycle| cycle.end());
                let first = clip.placement().map_or_else(
                    || end.saturating_sub(clip.source_start()),
                    hex_project::Clip::duration,
                );
                let length = cycle.map_or(0, |cycle| cycle.end().saturating_sub(cycle.start()));
                (first, length, 0)
            }
            SessionCellContent::Stop => continue,
        };
        if first_pass > 0 {
            let follow = PreparedClipFollow {
                targets,
                passes: action.passes(),
                clock: PassClock {
                    first_pass,
                    cycle,
                    offset,
                },
            };
            follows.insert(clip, follow);
        }
    }
    follows
}

impl PreparedClipFollow {
    /// The clip that starts next. The same `random` gives the same clip.
    pub(crate) fn target(&self, random: u64) -> Option<ClipId> {
        self.targets.pick(random)
    }

    /// Times since the launch at which the target may start, given `elapsed`.
    pub(crate) fn candidates(&self, elapsed: u64) -> impl Iterator<Item = u64> {
        self.clock.pass_ends(self.passes, elapsed)
    }
}

impl PassClock {
    /// Passes finished at a position counted from the start of the playback.
    fn passes_finished(self, position: u128) -> u128 {
        let first = u128::from(self.first_pass);
        if position < first {
            return 0;
        }
        match u128::from(self.cycle) {
            0 => 1,
            cycle => (position - first) / cycle + 1,
        }
    }

    /// Pass ends since the launch from the one after `passes` passes on, nearest
    /// first. The last end at or before `elapsed` comes first, so a rounded
    /// clock cannot skip it.
    fn pass_ends(self, passes: u16, elapsed: u64) -> impl Iterator<Item = u64> {
        let offset = u128::from(self.offset);
        let launched = self.passes_finished(offset);
        let (earliest, latest) = if self.cycle == 0 {
            // A clip that plays once hands over at its end.
            (1 + launched, 1)
        } else {
            let earliest = launched + u128::from(passes.max(1));
            let now = self.passes_finished(offset + u128::from(elapsed));
            let earliest = earliest.max(now);
            (earliest, earliest + 2)
        };
        (earliest..=latest).filter_map(move |pass| {
            let position = u128::from(self.first_pass) + (pass - 1) * u128::from(self.cycle);
            u64::try_from(position.checked_sub(offset)?).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(clock: [u64; 3], passes: u16, elapsed: u64) -> Vec<u64> {
        let [first_pass, cycle, offset] = clock;
        let clock = PassClock {
            first_pass,
            cycle,
            offset,
        };
        clock.pass_ends(passes, elapsed).collect()
    }

    #[test]
    fn a_loop_hands_over_after_its_passes_and_at_later_pass_ends() {
        for elapsed in [0, 18, 19] {
            assert_eq!(ends([10, 8, 0], 2, elapsed), [18, 26, 34]);
        }
        assert_eq!(ends([10, 8, 0], 2, 27), [26, 34, 42]);
    }

    #[test]
    fn passes_count_from_a_launch_inside_the_playback() {
        assert_eq!(ends([10, 8, 4], 1, 0), [6, 14, 22]);
        assert_eq!(ends([10, 8, 12], 1, 0), [6, 14, 22]);
    }

    #[test]
    fn a_clip_that_plays_once_hands_over_only_at_its_end() {
        assert_eq!(ends([10, 0, 0], 4, 3), [10]);
        assert_eq!(ends([10, 0, 4], 1, 0), [6]);
        assert!(ends([10, 0, 10], 1, 0).is_empty());
    }
}
