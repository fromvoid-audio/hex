//! Control-side section color draws; color usage never restricts a valid edit.
use super::{BeatTime, ElementColor, Project, SectionId};
use std::{collections::hash_map::RandomState, hash::BuildHasher, sync::OnceLock};

pub(super) fn duplicate_color(project: &Project, section: SectionId) -> ElementColor {
    // One randomly seeded hasher per process makes the non-security draw stable
    // across preview clones and candidate preparation, without saving RNG state.
    // A new identity gets a new draw. Undo/Redo and reopen restore the snapshot's
    // chosen color rather than calling this selector again.
    static DRAW: OnceLock<RandomState> = OnceLock::new();
    let ticket = DRAW
        .get_or_init(RandomState::new)
        .hash_one((project.next_id, section));
    let [first, rest @ ..] = ElementColor::ALL;
    draw(first, &rest, ticket)
}

pub(super) fn split_color(
    project: &Project,
    section: SectionId,
    at: BeatTime,
    exclude: ElementColor,
) -> ElementColor {
    static DRAW: OnceLock<RandomState> = OnceLock::new();
    let ticket = DRAW
        .get_or_init(RandomState::new)
        .hash_one((project.next_id, section, at));
    draw_excluding(&ElementColor::ALL, exclude, ticket)
}

// A nonempty palette by construction, including a single-color palette. Every
// ticket selects in bounded work without scanning existing sections or retrying.
fn draw(first: ElementColor, rest: &[ElementColor], ticket: u64) -> ElementColor {
    let index = (ticket % (rest.len() as u64 + 1)) as usize;
    rest.get(index).copied().unwrap_or(first)
}

fn draw_excluding(palette: &[ElementColor], exclude: ElementColor, ticket: u64) -> ElementColor {
    let eligible = palette.iter().filter(|&&color| color != exclude).count();
    if eligible == 0 {
        return exclude;
    }
    let target = (ticket % eligible as u64) as usize;
    palette
        .iter()
        .copied()
        .filter(|&color| color != exclude)
        .nth(target)
        .unwrap_or(exclude)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controlled_draws_reach_all_colors_and_allow_single_color_reuse() {
        let [first, rest @ ..] = ElementColor::ALL;
        let draws: Vec<_> = (0..ElementColor::ALL.len() as u64)
            .map(|ticket| draw(first, &rest, ticket))
            .collect();
        assert!(ElementColor::ALL.iter().all(|color| draws.contains(color)));
        for ticket in [0, 1, 9, u64::MAX] {
            assert_eq!(draw(ElementColor::Cyan, &[], ticket), ElementColor::Cyan);
            assert!(ElementColor::ALL.contains(&draw(first, &rest, ticket)));
        }
    }

    #[test]
    fn split_draws_exclude_left_color_and_reach_every_other_color() {
        let excluded = ElementColor::Blue;
        let other_count = ElementColor::ALL.len() - 1;
        let draws: Vec<_> = (0..other_count as u64)
            .map(|ticket| draw_excluding(&ElementColor::ALL, excluded, ticket))
            .collect();
        assert!(!draws.contains(&excluded));
        assert!(
            ElementColor::ALL
                .iter()
                .filter(|&&color| color != excluded)
                .all(|color| draws.contains(color))
        );
        for ticket in [0, 1, 9, u64::MAX] {
            assert_eq!(
                draw_excluding(&[ElementColor::Cyan], ElementColor::Cyan, ticket),
                ElementColor::Cyan
            );
            assert_ne!(
                draw_excluding(&ElementColor::ALL, excluded, ticket),
                excluded
            );
        }
    }
}
