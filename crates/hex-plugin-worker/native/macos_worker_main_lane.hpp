// Main AppKit / control lane for the macOS VST3 instance worker:
// host callback dispatch, editor/parameter-page servicing, live state capture,
// serialized epoch barriers, and event-driven post-failure retirement wait.
#pragma once

#include "macos_worker_state.hpp"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <optional>
#include <poll.h>

namespace hex_worker {

inline void service_page_request(WorkerState& state) {
    if (state.page_stage.load(std::memory_order_acquire) != PageRequested ||
        state.observe_editor_visibility()) return;
    state.page_failure = 0;
    try {
        // Acquire the exact prior worker publication even
        // if it arrived after this main iteration's sync.
        if (!state.instance.synchronize_parameter_feedback_on_control()) {
            state.page_failure = HostControl;
        } else if (state.page_query.kind == hex_instance::READ_EDITOR_FRONTIER) {
            state.editor_frontier = state.instance.editor_admission_sequence_on_worker();
        } else if (state.page_query.kind == hex_instance::HOLD_EDITOR_ADMISSION) {
            state.editor_admission_changed = state.instance.hold_editor_admission_on_control(state.page_query.revision);
            if (state.editor_admission_changed)
                state.editor_frontier = state.instance.editor_admission_sequence_on_worker();
        } else if (state.page_query.kind == hex_instance::RELEASE_EDITOR_ADMISSION) {
            state.editor_admission_changed = state.instance.release_editor_admission_on_control(state.page_query.revision);
        } else if (hex_instance::editor_request(state.page_query.kind)) {
            @autoreleasepool {
                const bool was_open = state.editor.is_open();
                const auto kind = state.page_query.kind;
                const bool guarded = kind == hex_instance::DETACH_EDITOR_WHEN_IDLE;
                const auto admission = guarded
                    ? state.instance.begin_editor_detach_on_control()
                    : hex_instance::EditorDetachAdmission::Granted;
                const bool allowed = admission == hex_instance::EditorDetachAdmission::Granted;
                struct DetachGuard {
                    hex_instance::Instance& owner;
                    bool held;
                    ~DetachGuard() { if (held) owner.end_editor_detach_on_control(); }
                } guard{state.instance, guarded && allowed};
                state.detached_editor_position = allowed &&
                    (kind == hex_instance::DETACH_EDITOR || guarded) ? state.editor.position() : std::nullopt;
                const auto placement = kind == hex_instance::REOPEN_EDITOR && state.page_query.id != 0
                    ? std::optional<hex_instance::EditorPosition>(hex_instance::editor_reopen_position(state.page_query))
                    : std::nullopt;
                if (admission == hex_instance::EditorDetachAdmission::Refused)
                    state.page_failure = HostControl;
                else if (!allowed)
                    state.editor_state = hex_instance::EditorState::GestureActive;
                else if (kind == hex_instance::SEAL_EDITOR_EDITS)
                    state.editor_edits_sealed = state.instance.seal_editor_edits_on_control();
                else if (kind == hex_instance::REOPEN_EDITOR && was_open)
                    state.editor_state = hex_instance::EditorState::Open;
                else if (!state.editor.close())
                    state.page_failure = Teardown;
                else if (kind == hex_instance::DETACH_EDITOR || guarded)
                    state.editor_state = was_open ? hex_instance::EditorState::Open : hex_instance::EditorState::Closed;
                else if (was_open || kind == hex_instance::CLOSE_EDITOR)
                    state.editor_state = hex_instance::EditorState::Closed;
                else if (const auto result = state.editor.open(
                             state.instance.create_editor_on_control(),
                             kind != hex_instance::REOPEN_EDITOR, placement))
                    state.editor_state = *result;
                else
                    state.page_failure = Teardown;
            }
        } else if (!state.instance.parameter_page_on_control(state.page_query, state.parameter_page())) {
            state.page_failure = HostControl;
        }
    } catch (...) {
        if (hex_instance::editor_request(state.page_query.kind)) state.editor.quarantine();
        state.page_failure = Unexpected;
    }
    state.page_stage.store(state.page_failure ? PageFailed : PageComplete, std::memory_order_release);
    if (state.page_failure) state.control_failure(state.page_failure);
}

inline void service_live_capture(WorkerState& state) {
    if (state.live_stage.load(std::memory_order_acquire) != LiveRequested) return;
    // Admission observes only that instant's queue. Main
    // callbacks may arrive before or during SDK capture.
    // Discard that staged snapshot and retry after actual
    // processing, never publish pre-edit component state.
    if (state.instance.pending_parameter_edits()) {
        state.live_stage.store(LiveFeedbackPending, std::memory_order_release);
    } else {
        const auto admission_revision = state.instance.host_callback_revision_on_control();
        try {
            const auto captured = state.instance.synchronize_parameter_feedback_on_control()
                ? state.instance.capture_current_state_on_control(state.live_state, state.live_overflow)
                : hex_instance::Instance::CaptureResult::Refused;
            state.instance.dispatch_host_callbacks();
            state.live_failure = captured != hex_instance::Instance::CaptureResult::Refused &&
                !state.instance.host_refusals() ? 0 : Capture;
            if (!state.live_failure && captured == hex_instance::Instance::CaptureResult::Overflow &&
                !state.instance.pending_parameter_edits() &&
                state.instance.host_callback_revision_on_control() == admission_revision) {
                state.live_stage.store(LiveOverflow, std::memory_order_release);
            } else {
                state.live_stage.store(state.live_failure ? LiveFailed :
                    (state.instance.pending_parameter_edits() ||
                     state.instance.host_callback_revision_on_control() != admission_revision
                        ? LiveFeedbackPending : LiveComplete),
                    std::memory_order_release);
            }
        } catch (...) { state.live_failure = Unexpected; }
        if (state.live_failure) state.live_stage.store(LiveFailed, std::memory_order_release);
    }
    if (state.live_failure) {
        // Refusal/exception cannot admit another DSP call.
        // The original worker reports the failure at its
        // current exchange boundary, then exits without
        // stop/unload beneath the failed capture owner.
        state.control_failure(state.live_failure);
    }
}

// Returns true when the main loop should immediately continue to the next turn.
inline bool service_epoch_stage(WorkerState& state, EpochStage stage) {
    if (stage == FactsRequested) {
        // The worker waits on this acknowledged epoch barrier;
        // its pending value buffer is exclusively borrowed here.
        if (!state.instance.publish_parameter_feedback(state.parameter_feedback) ||
            !state.instance.synchronize_parameter_feedback_on_control()) {
            error(state.channel, &state.config, HostControl);
            std::_Exit(HostControl);
        }
        state.parameter_feedback_pending.store(false, std::memory_order_release);
        state.latency = state.instance.reported_latency_on_control();
        state.tail = state.instance.reported_tail_on_control();
        state.available = state.instance.presentation_latency_available_on_control();
        state.expression = state.instance.note_expression_capabilities_on_control();
        if (!state.latency || !state.tail || !state.available || !state.expression) {
            error(state.channel, &state.config, Quiescence);
            std::_Exit(Quiescence);
        }
        state.observed_latency = state.latency;
        state.observed_tail = state.tail;
        auto body = facts_body(state.config, *state.latency, *state.tail,
            *state.available, *state.expression, state.restoration);
        wire::number(body, state.blocks, 8);
        wire::number(body, state.frames, 8);
        if (!wire::send(state.channel, "HXVIQF04", body)) std::_Exit(Cancelled);
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = FactsSent;
        state.startup_changed.notify_all();
    } else if (stage == ReactivateRequested) {
        try {
            const auto covered = state.instance.latency_restart();
            if (!state.instance.reactivate_on_control()) {
                error(state.channel, &state.config, Quiescence);
                std::_Exit(Quiescence);
            }
            state.latency = state.instance.reported_latency_on_control();
            state.tail = state.instance.reported_tail_on_control();
            state.available = state.instance.presentation_latency_available_on_control();
            state.expression = state.instance.note_expression_capabilities_on_control();
            if (!state.latency || !state.tail || !state.available || !state.expression || state.instance.host_refusals()) {
                error(state.channel, &state.config, Quiescence);
                std::_Exit(Quiescence);
            }
            state.observed_latency = state.latency;
            state.observed_tail = state.tail;
            state.instance.cover_latency_restart(covered);
            auto body = facts_body(state.config, *state.latency, *state.tail,
                *state.available, *state.expression, state.restoration);
            wire::number(body, state.blocks, 8);
            wire::number(body, state.frames, 8);
            wire::number(body, state.reactivate_operation, 8);
            if (!wire::send(state.channel, "HXVIAR03", body)) std::_Exit(Cancelled);
        } catch (...) {
            // Foreign activation/facts have unknown side effects.
            // Never retry teardown/release/unload beneath them.
            error(state.channel, &state.config, Unexpected);
            std::_Exit(Unexpected);
        }
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = ReactivateSent;
        state.startup_changed.notify_all();
    } else if (stage == RestoreRequested) {
        try {
            if (!state.pending_restore || state.instance.pending_parameter_edits()) {
                error(state.channel, &state.config, Restore);
                std::_Exit(Restore);
            }
            const bool keep_output_buses = state.restoration.report_output_buses;
            const auto keep_discrete_aux_limit = state.restoration.discrete_aux_limit;
            auto next_restoration = std::move(*state.pending_restore);
            state.pending_restore.reset();
            next_restoration.report_output_buses = keep_output_buses;
            next_restoration.discrete_aux_limit = keep_discrete_aux_limit;
            state.parameter_feedback = {};
            state.parameter_feedback_pending.store(false, std::memory_order_release);
            if (!state.instance.restore_quiescent_state_on_control(next_restoration.state)) {
                error(state.channel, &state.config, Restore);
                std::_Exit(Restore);
            }
            state.instance.dispatch_host_callbacks();
            state.latency = state.instance.reported_latency_on_control();
            state.tail = state.instance.reported_tail_on_control();
            state.available = state.instance.presentation_latency_available_on_control();
            state.expression = state.instance.note_expression_capabilities_on_control();
            if (!state.latency || !state.tail || !state.available || !state.expression || state.instance.host_refusals()) {
                error(state.channel, &state.config, Restore);
                std::_Exit(Restore);
            }
            state.observed_latency = state.latency;
            state.observed_tail = state.tail;
            state.restoration = std::move(next_restoration);
            auto body = facts_body(state.config, *state.latency, *state.tail,
                *state.available, *state.expression, state.restoration);
            wire::number(body, state.blocks, 8);
            wire::number(body, state.frames, 8);
            wire::number(body, state.restore_operation, 8);
            if (!wire::send(state.channel, "HXVIWR01", body)) std::_Exit(Cancelled);
        } catch (...) {
            error(state.channel, &state.config, Unexpected);
            std::_Exit(Unexpected);
        }
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = RestoreSent;
        state.startup_changed.notify_all();
    } else if (stage == FlushRequested) {
        // The original worker is waiting at this barrier. Synchronize controller values before ACK;
        // neither flush nor mirror advances the PCM prefix.
        auto pending = state.flushed_values;
        if (!state.instance.publish_parameter_feedback(pending) ||
            !state.instance.synchronize_parameter_feedback_on_control()) {
            error(state.channel, &state.config, HostControl);
            std::_Exit(HostControl);
        }
        state.instance.dispatch_host_callbacks();
        if (state.instance.host_refusals()) {
            error(state.channel, &state.config, HostControl);
            std::_Exit(HostControl);
        }
        if (!state.flush_while_idle) {
            const auto current_latency = state.instance.reported_latency_on_control();
            const auto current_tail = state.instance.reported_tail_on_control();
            if (!current_latency || !current_tail) {
                error(state.channel, &state.config, HostControl);
                std::_Exit(HostControl);
            }
            // Parameters such as limiter style can change algorithmic
            // latency/tail immediately during a stopped flush. Keep the
            // quiescent epoch's acknowledged latency/tail intact so Resume
            // still refuses stale facts until explicit reactivation, while
            // Capture can read the flushed state cleanly.
            state.observed_latency = current_latency;
            state.observed_tail = current_tail;
        }
        const auto* snapshot = state.instance.parameter_snapshot();
        wire::Bytes body; state.config.stamp(body);
        wire::number(body, state.blocks, 8); wire::number(body, state.frames, 8);
        wire::number(body, state.flush_operation, 8);
        wire::number(body, state.flush_disposition, 1);
        const uint32 reply_count = std::min<uint32>(
            state.flushed_values.count, static_cast<uint32>(hex_instance::PARAMETER_POINT_COUNT));
        wire::number(body, reply_count, 2);
        for (uint32 n = 0; n < reply_count; ++n) {
            const auto id = state.flushed_values.at(n).id;
            const hex_instance::ParameterSnapshot::Parameter* value = nullptr;
            if (snapshot) {
                for (uint32 i = 0; i < snapshot->count; ++i)
                    if (snapshot->parameters[i].info.id == id) value = &snapshot->parameters[i];
            }
            if (!value) {
                error(state.channel, &state.config, HostControl);
                std::_Exit(HostControl);
            }
            wire::number(body, id, 4);
            uint64_t bits = 0; std::memcpy(&bits, &value->value, 8);
            wire::number(body, bits, 8);
        }
        if (!wire::send(state.channel, "HXVIFL01", body)) std::_Exit(Cancelled);
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = FlushSent;
        state.startup_changed.notify_all();
    } else if (stage == CaptureRequested) {
        hex_instance::CapturedState current{};
        const auto admission_revision = state.instance.host_callback_revision_on_control();
        // A stopped read cannot silently process a newly
        // admitted gesture or publish a mixed component/controller
        // cut. Edits that keep arriving refuse only this capture
        // (still changing); the stopped epoch stays usable.
        bool changing = state.instance.pending_parameter_edits();
        uint32_t observed = 0;
        auto captured = hex_instance::Instance::CaptureResult::Captured;
        if (!changing) captured = state.instance.capture_current_state_on_control(current, observed);
        if (captured == hex_instance::Instance::CaptureResult::Refused) {
            error(state.channel, &state.config, Capture);
            std::_Exit(Capture);
        }
        state.instance.dispatch_host_callbacks();
        const auto current_latency = state.instance.reported_latency_on_control();
        const auto current_tail = state.instance.reported_tail_on_control();
        if (state.instance.host_refusals() || !current_latency || !current_tail ||
            !state.observed_latency || !state.observed_tail ||
            *current_latency != *state.observed_latency || *current_tail != *state.observed_tail) {
            error(state.channel, &state.config, Capture);
            std::_Exit(Capture);
        }
        changing = changing || state.instance.pending_parameter_edits() ||
            state.instance.host_callback_revision_on_control() != admission_revision;
        if (changing) {
            if (!send_still_changing(state.channel, state.config, state.blocks, state.frames, state.capture_operation))
                std::_Exit(Cancelled);
            std::lock_guard<std::mutex> lock(state.startup_mutex);
            state.epoch_stage = CaptureSent;
            state.startup_changed.notify_all();
            return true;
        }
        if (captured == hex_instance::Instance::CaptureResult::Overflow) {
            if (!send_state_overflow(state.channel, state.config, state.blocks, state.frames, state.capture_operation, observed))
                std::_Exit(Cancelled);
            std::lock_guard<std::mutex> lock(state.startup_mutex);
            state.epoch_stage = CaptureSent;
            state.startup_changed.notify_all();
            return true;
        }
        wire::Bytes body; state.config.stamp(body);
        wire::number(body, state.blocks, 8);
        wire::number(body, state.frames, 8);
        wire::number(body, state.capture_operation, 8);
        const auto payload = state_payload(state.config, current);
        wire::number(body, payload.size(), 4);
        body.insert(body.end(), payload.begin(), payload.end());
        if (!wire::send(state.channel, "HXVICS02", body)) std::_Exit(Cancelled);
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = CaptureSent;
        state.startup_changed.notify_all();
    } else if (stage == ResumeRequested) {
        // An editor seal is terminal for this actual helper.
        // Never acknowledge an epoch that cannot accept edits.
        if (state.instance.editor_edits_sealed_on_control()) {
            error(state.channel, &state.config, Resume);
            std::_Exit(Resume);
        }
        if (state.instance.latency_restart()) {
            error(state.channel, &state.config, Quiescence);
            std::_Exit(Quiescence);
        }
        state.supplied = state.next_presentation;
        state.presentation = apply_presentation(state.instance, *state.available, state.supplied);
        if (!state.presentation) {
            error(state.channel, &state.config, Presentation);
            std::_Exit(Presentation);
        }
        const auto current_latency = state.instance.reported_latency_on_control();
        const auto current_tail = state.instance.reported_tail_on_control();
        if (!current_latency || !current_tail || *current_latency != *state.latency ||
            *current_tail != *state.tail || state.instance.host_refusals()) {
            error(state.channel, &state.config, Presentation);
            std::_Exit(Presentation);
        }
        if (state.instance.latency_restart()) {
            error(state.channel, &state.config, Quiescence);
            std::_Exit(Quiescence);
        }
        // The old input/reply sequence is quiescent. Only this
        // acknowledged transition changes its wire binding;
        // no old queued request is accepted under the new one.
        state.config.binding[2] = state.next_graph;
        state.config.binding[3] = state.next_epoch;
        state.live_binding.store(state.next_graph, state.next_epoch);
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = ResumeConfigured;
        state.startup_changed.notify_all();
    } else if (stage == Restarted) {
        auto body = facts_body(state.config, *state.latency, *state.tail,
            *state.available, *state.expression, state.restoration);
        wire::number(body, state.blocks, 8);
        wire::number(body, state.frames, 8);
        presentation_receipt(body, *state.presentation, state.supplied);
        if (!wire::send(state.channel, "HXVIRR04", body)) std::_Exit(Cancelled);
        std::lock_guard<std::mutex> lock(state.startup_mutex);
        state.epoch_stage = ResumeSent;
        state.startup_changed.notify_all();
    }
    return false;
}

inline void run_main_lane(WorkerState& state) {
    // Pump the helper main lane, never the Hex callback. Unsupported
    // restart/control requests cannot be silently acknowledged as applied.
    // Foreign timers and controller calls can also autorelease work
    // on turns that do not visit the editor's AppKit event pump.
    auto next_message_report = std::chrono::steady_clock::time_point::min();
    constexpr auto quiet_pcm_window = std::chrono::milliseconds(40);
    // Cross-lane control, epoch, feedback, and off-thread host callbacks signal
    // `main_wake_source` + `CFRunLoopWakeUp` so `CFRunLoopRunInMode` returns
    // immediately without high-frequency timer polling. When no editor is open,
    // use coarse safety fallbacks (10 Hz while PCM/DSP is active to detect a
    // closed peer beneath hung DSP; 4 Hz while idle in `AudioLane::poll`),
    // avoiding 125-1000 Hz libdispatch timer churn across dozens of helpers.
    constexpr double editor_open_wait = 0.008;
    constexpr double control_busy_wait = 0.004;
    constexpr double active_pcm_wait = 0.100;
    constexpr double idle_main_wait = 0.250;
    auto active_pcm_until = std::chrono::steady_clock::now() + quiet_pcm_window;
    std::optional<std::chrono::steady_clock::time_point> retirement_deadline;
    const auto may_cancel_closed_peer = [&] {
        if (!state.worker_retiring.load(std::memory_order_acquire)) return true;
        const auto now = std::chrono::steady_clock::now();
        // Give an already admitted terminal reply a bounded chance to
        // finish; a hung foreign stop cannot hold a closed peer forever.
        if (!retirement_deadline) retirement_deadline = now + std::chrono::milliseconds(250);
        return now >= *retirement_deadline;
    };
    while (!state.done.load(std::memory_order_acquire)) @autoreleasepool {
        try {
            if (state.trace_messages) {
                const auto now = std::chrono::steady_clock::now();
                if (now >= next_message_report) {
                    if (const auto* trace = state.instance.message_diagnostics_on_control())
                        report_message_activity(state.config, state.editor.is_open(), *trace,
                            state.diagnostic_pcm_blocks.load(std::memory_order_relaxed),
                            state.diagnostic_nonzero_input_blocks.load(std::memory_order_relaxed));
                    next_message_report = now + std::chrono::seconds(2);
                }
            }
            if (state.worker_failure.load()) {
                // The joining worker/guardian owns terminal progress.
                // Do not dispatch more foreign callbacks after failure.
                // Wait on peer closure and worker completion rather than
                // spinning or sleeping blindly; retire on EOF unless the
                // worker itself is receiving (it then sees EOF and finishes).
                if (wait_for_peer_close(state.channel, state.worker_done_pipe.fds[0]) &&
                    state.phase.load(std::memory_order_acquire) != 1 &&
                    !state.done.load(std::memory_order_acquire)) {
                    if (may_cancel_closed_peer()) std::_Exit(Cancelled);
                    const auto now = std::chrono::steady_clock::now();
                    const auto remaining_ms = retirement_deadline && now < *retirement_deadline
                        ? std::chrono::ceil<std::chrono::milliseconds>(*retirement_deadline - now).count()
                        : failed_main_wait_ms;
                    pollfd done_fd{state.worker_done_pipe.fds[0], POLLIN, 0};
                    (void)::poll(&done_fd, 1, static_cast<int>(std::max<int64_t>(1, remaining_ms)));
                }
                continue;
            }
            // The worker owns active response framing. Publishing a
            // main-lane failure lets it finish any current response
            // before sending the terminal error; a direct main write
            // could interleave an error header/body with PCM/receipts.
            if (!state.instance.synchronize_parameter_feedback_on_control()) {
                state.control_failure(runtime_host_failure(state.instance.host_refusals(), true));
                continue;
            }
            // One idle turn can otherwise cost 250 ms per queued edit.
            // Keep the control cadence while dispatch is making progress,
            // falling back to normal waits when the handoff is full or idle.
            const auto dispatched = state.instance.dispatch_host_callbacks();
            if (const auto flags = state.instance.host_refusals()) {
                state.control_failure(runtime_host_failure(flags, false));
                continue;
            }
            service_page_request(state);
            if (state.worker_failure.load()) continue;
            service_live_capture(state);
            if (state.worker_failure.load()) continue;
            EpochStage stage;
            { std::lock_guard<std::mutex> lock(state.startup_mutex); stage = state.epoch_stage; }
            if (service_epoch_stage(state, stage)) continue;
            if (state.phase.load(std::memory_order_acquire) != 1 &&
                !state.done.load(std::memory_order_acquire) &&
                peer_closed(state.channel) && may_cancel_closed_peer()) {
                // EOF is cancellation, not the graceful HXVE terminal.
                // Retire the isolated process rather than wait on hung DSP
                // or unload code beneath its processing thread.
                std::_Exit(Cancelled);
            }
            try {
                if (!state.editor.pump(state.reserve_space, [&] { state.guardian.send_transport_press(); }))
                    state.control_failure(Teardown);
            } catch (...) {
                state.editor.quarantine();
                state.control_failure(Unexpected);
            }
            const auto now = std::chrono::steady_clock::now();
            if (state.pcm_since_main_pump.exchange(false, std::memory_order_relaxed))
                active_pcm_until = now + quiet_pcm_window;
            const bool control_busy = stage != Idle ||
                dispatched.disposition == hex_instance::HostDisposition::EditQueued ||
                state.page_stage.load(std::memory_order_acquire) != PageIdle ||
                state.live_stage.load(std::memory_order_acquire) != LiveIdle;
            double wait = state.editor.is_open() ? editor_open_wait
                : control_busy ? control_busy_wait
                : (state.phase.load(std::memory_order_acquire) != 1 || now < active_pcm_until)
                    ? active_pcm_wait
                    : idle_main_wait;
            if (state.trace_messages && next_message_report > now) {
                const double until_report = std::chrono::duration<double>(next_message_report - now).count();
                wait = std::min(wait, std::max(0.001, until_report));
            }
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, wait, true);
        } catch (...) { state.control_failure(Unexpected); }
    }
}

} // namespace hex_worker
