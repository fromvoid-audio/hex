#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Sound,
    Envelopes,
    Motion,
    Voice,
    Performance,
    Matrix,
}
pub const PAGES: [(Page, &str); 5] = [
    (Page::Sound, "sound"),
    (Page::Envelopes, "env"),
    (Page::Motion, "motion"),
    (Page::Voice, "voice"),
    (Page::Performance, "play"),
];
pub const STRIPS: [[u32; 15]; 2] = [
    [13, 1, 126, 4, 5, 2, 3, 114, 115, 116, 117, 118, 10, 9, 8],
    [
        26, 14, 127, 17, 18, 15, 16, 120, 121, 122, 123, 124, 23, 22, 21,
    ],
];
pub const OUTPUT: [u32; 3] = [28, 29, 27];
// Linked envelopes read a at playback, including modulation and automation.
pub fn edit_b(page: Page, b: bool, linked: bool) -> bool {
    b && !(page == Page::Envelopes && linked)
}
pub fn detail(page: Page, b: bool) -> &'static [u32] {
    match (page, b) {
        (Page::Sound | Page::Voice | Page::Matrix, _) => &[],
        (Page::Envelopes, false) => &[
            11, 39, 40, 12, 41, 42, 43, 44, 113, 45, 47, 48, 46, 49, 50, 51, 52, 53, 54, 55,
        ],
        (Page::Envelopes, true) => &[
            24, 76, 77, 25, 78, 79, 80, 81, 113, 82, 84, 85, 83, 86, 87, 88, 89, 90, 91, 92,
        ],
        (Page::Motion, false) => &[
            56, 57, 58, 59, 60, 66, 67, 68, 69, 70, 71, 61, 62, 63, 64, 65, 72, 73, 74, 75,
        ],
        (Page::Motion, true) => &[
            93, 94, 95, 96, 97, 103, 104, 105, 106, 107, 108, 98, 99, 100, 101, 102, 109, 110, 111,
            112,
        ],
        (Page::Performance, false) => &[
            34, 35, 36, 32, 33, 30, 31, 130, 131, 132, 136, 6, 7, 128, 37, 119,
        ],
        (Page::Performance, true) => &[
            34, 35, 36, 32, 33, 133, 134, 135, 130, 131, 132, 136, 19, 20, 129, 38, 125,
        ],
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn controls(page: Page, b: bool) -> Vec<u32> {
        STRIPS
            .iter()
            .flatten()
            .chain(&OUTPUT)
            .chain(detail(page, b))
            .copied()
            .collect()
    }
    #[test]
    fn sound_prioritizes_both_timbres_and_all_controls_remain_reachable() {
        let sound = controls(Page::Sound, false);
        assert!(
            [1, 2, 3, 14, 15, 16, 114, 115, 116, 120, 121, 122, 27]
                .iter()
                .all(|n| sound.contains(n))
        );
        assert!(!sound.contains(&68));
        let mut seen = std::collections::BTreeSet::new();
        for (page, _) in PAGES {
            for b in [false, true] {
                let ids = controls(page, b);
                let unique: std::collections::BTreeSet<_> = ids.iter().copied().collect();
                assert_eq!(ids.len(), unique.len());
                seen.extend(unique);
            }
        }
        assert_eq!(seen, (1..=136).collect());
    }

    #[test]
    fn linked_envelope_edits_follow_the_audible_layer_only_on_env() {
        assert!(!edit_b(Page::Envelopes, true, true));
        assert!(edit_b(Page::Envelopes, true, false));
        assert!(edit_b(Page::Motion, true, true));
        assert!(!edit_b(Page::Envelopes, false, false));
    }
}
