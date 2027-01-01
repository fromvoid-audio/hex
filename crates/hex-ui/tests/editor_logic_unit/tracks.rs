//! Exercise the editor's frame boundaries against the shared model. An
//! import alone does not run the dependency's unit tests in this target.
mod group_overlap {
    use hex_project::{AudioEventEdit, AudioEvents};
    use hex_ui_model::group_overlap::group_overlap_spans;

    #[test]
    fn drag_across_repeated_event_bodies_leaves_silent_gaps_unmarked() {
        let root = AudioEvents::identity(48_000)
            .edited(
                AudioEventEdit::Delete {
                    start: 12_000,
                    end: 36_000,
                },
                48_000,
            )
            .unwrap();
        let mut edges = vec![(6_000, 1, 0), (90_000, -1, 0)];
        for origin in [0, 48_000] {
            for event in &root.events {
                edges.extend([(origin + event.start, 0, 1), (origin + event.end, 0, -1)]);
            }
        }
        assert_eq!(
            group_overlap_spans(edges),
            [(6_000, 12_000), (36_000, 60_000), (84_000, 90_000)]
        );
    }
}

mod clone_source_window {
    use hex_ui_model::clone_source_window::clone_source_window;

    #[test]
    fn adjacent_repeats_meet_at_one_frame_without_exposing_the_previous_event() {
        let root = (12_000, 36_000);
        let visible = (48_000, 60_000);
        assert_eq!(clone_source_window(root, (0, 48_000), visible), None);
        assert_eq!(
            clone_source_window(root, (48_000, 96_000), visible),
            Some((12_000, 18_000))
        );
    }
}
