use super::{
    Arc, AudioSourceContext, AutomationClosePreflight, CloseSafety, PreflightState,
    requires_close_confirmation,
};

#[test]
fn automation_preflight_correlates_responses_and_keeps_admission_frozen() {
    let mut gate = AutomationClosePreflight::default();
    assert!(!gate.frozen());
    gate.state = PreflightState::Waiting {
        request: 7,
        quit: true,
        generation: 2,
        revision: 3,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(1),
    };
    assert!(gate.frozen());
    gate.observe(
        6,
        CloseSafety::Safe {
            admitted_edits: false,
        },
        2,
        3,
    );
    assert!(matches!(gate.state, PreflightState::Waiting { .. }));
    gate.observe(
        7,
        CloseSafety::Safe {
            admitted_edits: false,
        },
        2,
        4,
    );
    assert!(matches!(
        gate.state,
        PreflightState::Ready {
            safety: CloseSafety::Stale,
            quit: true,
            ..
        }
    ));
    assert!(gate.frozen());
    gate.state = PreflightState::Idle;
    gate.observe(
        7,
        CloseSafety::Safe {
            admitted_edits: false,
        },
        2,
        3,
    );
    assert!(!gate.frozen());
}

#[test]
fn retiring_editor_close_retries_under_the_same_deadline() {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let mut gate = AutomationClosePreflight {
        state: PreflightState::Waiting {
            request: 7,
            quit: true,
            generation: 2,
            revision: 3,
            deadline,
        },
        ..Default::default()
    };
    gate.observe(7, CloseSafety::EditorTransferring, 2, 3);
    assert!(
        matches!(gate.state, PreflightState::Draining { quit: true, deadline: original } if original == deadline)
    );
    gate.observe(
        7,
        CloseSafety::Safe {
            admitted_edits: false,
        },
        2,
        3,
    );
    assert!(matches!(gate.state, PreflightState::Draining { .. }));
    gate.state = PreflightState::Waiting {
        request: 8,
        quit: true,
        generation: 2,
        revision: 3,
        deadline,
    };
    gate.observe(8, CloseSafety::EditorUnresolved, 2, 3);
    assert!(matches!(
        gate.state,
        PreflightState::Ready {
            safety: CloseSafety::EditorUnresolved,
            ..
        }
    ));
    assert!(gate.frozen());
}

#[test]
fn update_readiness_belongs_to_one_update_and_cancellation_releases_it() {
    let context = AudioSourceContext {
        project_generation: 2,
        editor_revision: 3,
    };
    let mut gate = AutomationClosePreflight {
        update: Some(7),
        vst3: Some(Arc::default()),
        state: PreflightState::Held {
            quit: false,
            context,
            admitted_edits: false,
        },
        ..Default::default()
    };
    assert!(gate.update_safe(7, context));
    assert!(!gate.update_safe(8, context));
    gate.cancel_update(8, true);
    assert!(gate.frozen());
    gate.cancel_update(7, true);
    assert!(!gate.frozen());
    assert!(!gate.update_safe(7, context));

    // L3: cancelling an InstallOnQuit update (update == None, state == Held) clears
    // the hold immediately when no close confirmation prompt owns it, and keeps it
    // while a close prompt is open.
    let mut quit_hold = AutomationClosePreflight {
        update: None,
        vst3: Some(Arc::default()),
        state: PreflightState::Held {
            quit: true,
            context,
            admitted_edits: false,
        },
        ..Default::default()
    };
    quit_hold.cancel_update(9, false);
    assert!(quit_hold.frozen());
    quit_hold.cancel_update(9, true);
    assert!(!quit_hold.frozen());
}

#[test]
fn close_confirmation_covers_dirty_and_pending_work() {
    assert!(requires_close_confirmation(
        false, 0, 0, false, false, true, false
    ));
    assert!(!requires_close_confirmation(
        false, 0, 0, false, false, false, false
    ));
    assert!(requires_close_confirmation(
        true, 0, 0, false, false, false, false
    ));
    assert!(requires_close_confirmation(
        false, 1, 0, false, false, false, false
    ));
    assert!(requires_close_confirmation(
        false, 0, 1, false, false, false, false
    ));
    assert!(requires_close_confirmation(
        false, 0, 0, true, false, false, false
    ));
    assert!(requires_close_confirmation(
        false, 0, 0, false, true, false, false
    ));
    assert!(requires_close_confirmation(
        false, 0, 0, false, false, false, true
    ));
}
