//! GPUI tests for the audio-free EQ fixture exercising shared `eq_panel` selection and group moves.
use super::events::handle_graph_event;
use crate::gallery::{EQ_KEY, Gallery};
use gpui::{Modifiers, TestAppContext};
use hex_widgets::{ResponseGraphCreationTrigger, ResponseGraphEvent, ResponseGraphPhase};

#[gpui::test]
fn eq_fixture_exercises_shared_graph_create_drag_cancel_and_remove(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, cx| {
        let mut view = Gallery::new(cx);
        view.select_key_for_test(EQ_KEY, cx);
        view
    });
    let view = window.root(cx).unwrap();
    let event = |phase, node_id, position, modifiers| ResponseGraphEvent {
        phase,
        node_id,
        position,
        modifiers,
    };

    // Create a second node using shared eq_panel geometry.
    view.update(cx, |view, cx| {
        let fixture = view.fixtures.get_mut(EQ_KEY).unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Create(ResponseGraphCreationTrigger::Click),
                0,
                [0.25, 0.75],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        assert_eq!(fixture.eq_local.as_ref().unwrap().state.nodes.len(), 2);
    });

    // Begin, change, and cancel restores pre-drag state.
    let before = view.read_with(cx, |view, _| {
        view.fixtures[EQ_KEY]
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .clone()
    });
    view.update(cx, |view, cx| {
        let fixture = view.fixtures.get_mut(EQ_KEY).unwrap();
        let id = fixture.eq_local.as_ref().unwrap().selected.unwrap().value();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Begin,
                id,
                [0.25, 0.75],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Change,
                id,
                [0.6, 0.3],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Cancel,
                id,
                [0.6, 0.3],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        assert_eq!(fixture.eq_local.as_ref().unwrap().state, before);
    });

    // Shift-select extends group via shared `selection::select_node`, and group
    // drag moves both nodes together via `group_move::values`.
    view.update(cx, |view, cx| {
        let fixture = view.fixtures.get_mut(EQ_KEY).unwrap();
        let ids: Vec<_> = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .map(|n| n.id.value())
            .collect();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        handle_graph_event(
            fixture,
            event(ResponseGraphPhase::Select, ids[0], [0.5, 0.5], shift),
            cx,
        )
        .unwrap();
        assert_eq!(fixture.eq_local.as_ref().unwrap().group.len(), 2);
        let freqs_before: Vec<_> = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .map(|n| n.frequency_hz)
            .collect();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Begin,
                ids[0],
                [0.5, 0.5],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Commit,
                ids[0],
                [0.6, 0.55],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        let freqs_after: Vec<_> = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .map(|n| n.frequency_hz)
            .collect();
        assert!(freqs_after[0] > freqs_before[0] && freqs_after[1] > freqs_before[1]);

        // Collapse group to single node via non-shift Select + Release, then verify
        // Command-drag adjusts Q without moving frequency or gain while Option-drag
        // moves frequency and gain without changing Q, and finally remove the node.
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Select,
                ids[1],
                [0.35, 0.75],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Release,
                ids[1],
                [0.35, 0.75],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        assert!(fixture.eq_local.as_ref().unwrap().group.is_empty());

        let before_q_drag = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .find(|n| n.id.value() == ids[1])
            .copied()
            .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Begin,
                ids[1],
                [0.35, 0.75],
                Modifiers::command(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Commit,
                ids[1],
                [0.55, 0.9],
                Modifiers::command(),
            ),
            cx,
        )
        .unwrap();
        let after_cmd_q = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .find(|n| n.id.value() == ids[1])
            .copied()
            .unwrap();
        assert_eq!(after_cmd_q.frequency_hz, before_q_drag.frequency_hz);
        assert_eq!(after_cmd_q.gain_db, before_q_drag.gain_db);
        assert!(after_cmd_q.q > before_q_drag.q);

        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Begin,
                ids[1],
                [0.35, 0.75],
                Modifiers::alt(),
            ),
            cx,
        )
        .unwrap();
        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Commit,
                ids[1],
                [0.55, 0.6],
                Modifiers::alt(),
            ),
            cx,
        )
        .unwrap();
        let after_opt_drag = fixture
            .eq_local
            .as_ref()
            .unwrap()
            .state
            .nodes
            .iter()
            .find(|n| n.id.value() == ids[1])
            .copied()
            .unwrap();
        assert_eq!(after_opt_drag.q, after_cmd_q.q);
        assert_ne!(after_opt_drag.frequency_hz, after_cmd_q.frequency_hz);

        handle_graph_event(
            fixture,
            event(
                ResponseGraphPhase::Remove,
                ids[1],
                [0.35, 0.75],
                Modifiers::default(),
            ),
            cx,
        )
        .unwrap();
        assert_eq!(fixture.eq_local.as_ref().unwrap().state.nodes.len(), 1);
    });
}
