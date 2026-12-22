#[cfg(all(test, feature = "ui-test-support"))]
use super::EditorView;
use gpui::{App, Global};
use hex_engine::AudioSourceContext;
use hex_session::service::PluginEditorCloseAttempt;
use std::time::Duration;
use std::{cell::Cell, sync::Arc};

mod editor_view;
#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod window_tests;

/// One UI-owned close decision. Freeze gesture admission while draining the
/// existing FIFO, awaiting Session's ordered custody read, and showing consent.
/// The five-second drain/read bound refuses close; it never discards a take.
#[derive(Default)]
pub(super) struct AutomationClosePreflight {
    state: PreflightState,
    window: Option<gpui::AnyWindowHandle>,
    update: Option<u64>,
    vst3: Option<Arc<PluginEditorCloseAttempt>>,
}

#[derive(Clone, Copy, Default)]
enum PreflightState {
    #[default]
    Idle,
    Draining {
        quit: bool,
        deadline: std::time::Instant,
    },
    Waiting {
        request: u64,
        quit: bool,
        generation: u64,
        revision: u64,
        deadline: std::time::Instant,
    },
    Ready {
        request: u64,
        quit: bool,
        generation: u64,
        revision: u64,
        safety: CloseSafety,
    },
    Dispatching {
        request: u64,
        quit: bool,
        generation: u64,
        revision: u64,
        safety: CloseSafety,
    },
    Saving {
        quit: bool,
        correlation: hex_session::service::SaveCorrelation,
    },
    Held {
        quit: bool,
        context: AudioSourceContext,
        admitted_edits: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum CloseSafety {
    Safe { admitted_edits: bool },
    AutomationBlocked,
    EditorTransferring,
    EditorUnresolved,
    EditorAdmissionRefused,
    Stale,
}

impl AutomationClosePreflight {
    pub(super) fn frozen(&self) -> bool {
        !matches!(self.state, PreflightState::Idle)
    }
    pub(super) fn waiting(&self) -> bool {
        matches!(
            self.state,
            PreflightState::Draining { .. }
                | PreflightState::Waiting { .. }
                | PreflightState::Saving { .. }
        )
    }
    pub(super) fn blocks_update_approval(&self) -> bool {
        self.frozen() && !matches!(self.state, PreflightState::Held { .. })
    }
    pub(super) fn awaiting_update(&self) -> bool {
        self.update.is_some() && self.blocks_update_approval()
    }
    pub(super) fn update_safe(&self, id: u64, context: AudioSourceContext) -> bool {
        self.held_for(context) && self.update.is_none_or(|expected| expected == id)
    }

    fn native_hold_valid(&self) -> bool {
        self.vst3.as_ref().is_some_and(|owner| owner.is_valid())
    }

    fn held_for(&self, context: AudioSourceContext) -> bool {
        matches!(self.state, PreflightState::Held { context: held, .. } if held == context)
            && self.native_hold_valid()
    }

    pub(super) fn admitted_vst3_edits(&self) -> bool {
        matches!(
            self.state,
            PreflightState::Held {
                admitted_edits: true,
                ..
            }
        )
    }

    pub(super) fn mark_vst3_edits_saved(&mut self) {
        if let PreflightState::Held { admitted_edits, .. } = &mut self.state {
            *admitted_edits = false;
        }
    }
    pub(super) fn cancel_update(&mut self, id: u64, release_unowned_hold: bool) {
        if self.update == Some(id)
            || (release_unowned_hold
                && self.update.is_none()
                && matches!(self.state, PreflightState::Held { .. }))
        {
            self.update = None;
            self.state = PreflightState::Idle;
            self.vst3 = None;
        }
    }

    fn observe(
        &mut self,
        request_id: u64,
        safety: CloseSafety,
        observed_generation: u64,
        observed_revision: u64,
    ) {
        let PreflightState::Waiting {
            request,
            quit,
            generation,
            revision,
            deadline,
        } = self.state
        else {
            return;
        };
        // Events may drain before the timer runs. Leave expired requests
        // waiting so the normal timeout path releases the hold and cancels close.
        if request_id != request || std::time::Instant::now() >= deadline {
            return;
        }
        let safety = if observed_generation == generation && observed_revision == revision {
            safety
        } else {
            CloseSafety::Stale
        };
        self.state = if safety == CloseSafety::EditorTransferring {
            PreflightState::Draining { quit, deadline }
        } else {
            PreflightState::Ready {
                request,
                quit,
                generation,
                revision,
                safety,
            }
        };
    }
}

/// Bound for joining the project workers when hex quits. macOS termination
/// exits without dropping the editor, so a cancelled export's cleanup would
/// otherwise be cut off; the UI never waits longer than this.
const QUIT_SHUTDOWN_BOUND: Duration = Duration::from_secs(1);

/// Drive the actual worker and window events until close reaches its prompt.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn wait_for_close_prompt(
    editor: &gpui::Entity<EditorView>,
    cx: &mut gpui::TestAppContext,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        editor.update(cx, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
        });
        cx.run_until_parked();
        if cx.has_pending_prompt() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "close prompt did not arrive"
        );
        std::thread::yield_now();
    }
}

/// App-wide quit custody shared by Hex's own Quit paths and OS termination
/// requests (Dock Quit, logout, restart, shutdown), which macOS delivers through
/// the patched GPUI `App::on_should_quit` hook.
///
/// An OS request routes through [`EditorView::request_quit`], so it gets the
/// same refusals and unsaved-work prompt as menu Quit; it stays deferred until
/// that flow either quits ([`quit_confirmed`]: reply terminate) or does not
/// ([`quit_refused`]: reply cancel). Once quitting is confirmed, Hex's own
/// `cx.quit()` re-enters the hook and is answered at once, so the user is never
/// prompted twice. Without this global (tests, profiling tools) both helpers
/// fall back to plain `cx.quit()` / nothing.
#[derive(Default)]
struct QuitGate {
    confirmed: Cell<bool>,
    quit_issued: Cell<bool>,
    os_request_pending: Cell<bool>,
}

impl Global for QuitGate {}

/// Route OS termination requests through the editor's quit policy.
pub(super) fn install_quit_gate(cx: &mut App) {
    cx.set_global(QuitGate::default());
    cx.on_should_quit(|cx| {
        let gate = cx.global::<QuitGate>();
        if gate.confirmed.get() {
            cx.reply_to_quit(true);
            return;
        }
        gate.os_request_pending.set(true);
        let editor = cx.windows().into_iter().find_map(|handle| {
            handle
                .update(cx, |_, window, cx| super::window_editor_entity(window, cx))
                .ok()
                .flatten()
                .map(|editor| (handle, editor))
        });
        let Some((handle, editor)) = editor else {
            // No editor holds work that a prompt could protect.
            quit_confirmed(cx);
            return;
        };
        if handle
            .update(cx, |_, window, cx| {
                editor.update(cx, |view, cx| view.request_quit(window, cx))
            })
            .is_err()
        {
            quit_refused(cx);
        }
    });
}

/// The user's quit is settled: answer a pending OS request with terminate, or
/// start Hex's own quit once.
pub(super) fn quit_confirmed(cx: &App) {
    let Some(gate) = cx.try_global::<QuitGate>() else {
        cx.quit();
        return;
    };
    gate.confirmed.set(true);
    // Either answer starts termination; later confirmations are no-ops.
    let issued = gate.quit_issued.replace(true);
    if gate.os_request_pending.replace(false) {
        cx.reply_to_quit(true);
    } else if !issued {
        cx.quit();
    }
}

/// Quitting was refused or cancelled: keep hex open and answer a pending OS
/// request with cancel.
pub(super) fn quit_refused(cx: &App) {
    if cx
        .try_global::<QuitGate>()
        .is_some_and(|gate| gate.os_request_pending.replace(false))
    {
        cx.reply_to_quit(false);
    }
}

pub(super) fn requires_close_confirmation(
    unsaved: bool,
    worker_requests_pending: usize,
    local_requests_pending: usize,
    duplicate_pending: bool,
    opening_project: bool,
    export_pending: bool,
    device_gesture_pending: bool,
) -> bool {
    unsaved
        || worker_requests_pending > 0
        || local_requests_pending > 0
        || duplicate_pending
        || opening_project
        || export_pending
        || device_gesture_pending
}
