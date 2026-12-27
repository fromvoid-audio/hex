// Dedicated audio/processing worker lane for the macOS VST3 instance worker:
// poll loop with Mach time-constraint deadline management, quiescent epoch
// stop/restore/reactivate/capture/resume handshake, and request dispatch.
#pragma once

#include "macos_worker_pcm.hpp"
#include <atomic>
#include <cstdint>
#include <limits>
#include <mutex>
#include <poll.h>
#include <pthread.h>

namespace hex_worker {

struct AudioLane {
    WorkerState& state;
    WorkerEditStage edits;
    hex_instance::NoteExpressionCapabilities processing_expression;
    wire::Packet packet{};
    AudioQuantumProcessor pcm;

    AudioLane(WorkerState& worker_state, hex_instance::NoteExpressionCapabilities expr)
        : state(worker_state), edits(worker_state), processing_expression(expr),
          pcm(worker_state, edits, processing_expression, packet) {}

    bool page_reply(const wire::Packet& request, bool poll) {
        return state.send_page_reply(
            state.channel, state.config, state.blocks, state.frames, request, poll, state.audio_page_operation);
    }

    // Returns true if processing resumed and the outer loop should continue,
    // or false if the outer loop should exit (normal stop or failure).
    bool handle_quiescent_epoch(bool& started) {
        if (packet.release_gates) {
            // Priority Stop already dropped the old callback's output.
            // Deliver the accepted gates' releases on this lane, with no
            // returned audio or change to the copied PCM prefix.
            state.phase.store(2, std::memory_order_release);
            if (!pcm.release_held_notes()) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
        }
        // Main's epoch handshake drains the last worker-owned
        // observations before state capture or resume.
        state.phase.store(3, std::memory_order_release);
        if (!state.instance.stop_processing()) {
            error(state.channel, &state.config, Quiescence);
            std::_Exit(Quiescence);
        }
        started = false;
        {
            std::unique_lock<std::mutex> lock(state.startup_mutex);
            state.epoch_stage = FactsRequested;
            state.startup_changed.notify_all();
            state.wake_main();
            state.startup_changed.wait(lock, [&] {
                return state.epoch_stage == FactsSent || state.worker_failure.load();
            });
        }
        if (state.worker_failure.load()) return false;
        state.phase.store(1, std::memory_order_release);
        auto resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
        uint64_t captures = 0, flushes = 0, reactivations = 0, restores = 0;
        while (resumed == 5 || resumed == 8 || resumed == 9 || resumed == 10 ||
               resumed == 11 || resumed == 12 || resumed == 13) {
            if (resumed == 13) {
                if (restores == std::numeric_limits<uint64_t>::max() ||
                    packet.capture_operation != restores + 1 || !packet.restore_state) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                state.phase.store(3, std::memory_order_release);
                {
                    std::unique_lock<std::mutex> lock(state.startup_mutex);
                    state.restore_operation = packet.capture_operation;
                    state.pending_restore = std::move(packet.restore_state);
                    packet.restore_state.reset();
                    state.epoch_stage = RestoreRequested;
                    state.startup_changed.notify_all();
                    state.wake_main();
                    state.startup_changed.wait(lock, [&] {
                        return state.epoch_stage == RestoreSent || state.worker_failure.load();
                    });
                }
                if (state.worker_failure.load()) break;
                ++restores;
                state.phase.store(1, std::memory_order_release);
                resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
                continue;
            }
            if (resumed == 12) {
                if (reactivations == std::numeric_limits<uint64_t>::max() ||
                    packet.capture_operation != reactivations + 1) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                state.phase.store(3, std::memory_order_release);
                {
                    std::unique_lock<std::mutex> lock(state.startup_mutex);
                    state.reactivate_operation = packet.capture_operation;
                    state.epoch_stage = ReactivateRequested;
                    state.startup_changed.notify_all();
                    state.wake_main();
                    state.startup_changed.wait(lock, [&] {
                        return state.epoch_stage == ReactivateSent || state.worker_failure.load();
                    });
                }
                if (state.worker_failure.load()) break;
                ++reactivations;
                state.phase.store(1, std::memory_order_release);
                resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
                continue;
            }
            if (resumed == 10 || resumed == 11) {
                if (!page_reply(packet, resumed == 11)) {
                    if (!state.worker_failure.load()) state.worker_failure.store(ProtocolFailure);
                    break;
                }
                resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
                continue;
            }
            if (resumed == 9) {
                if (packet.flush_idle_edits || !edits.read_edit_receipts(packet)) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
                continue;
            }
            if (resumed == 8) {
                if (flushes == std::numeric_limits<uint64_t>::max() ||
                    packet.capture_operation != flushes + 1) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                if (const auto code = edits.flush_parameters(packet, false)) {
                    state.worker_failure.store(code);
                    break;
                }
                ++flushes;
                state.phase.store(1, std::memory_order_release);
                resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
                continue;
            }
            if (captures == std::numeric_limits<uint64_t>::max() ||
                packet.capture_operation != captures + 1) {
                state.worker_failure.store(ProtocolFailure);
                break;
            }
            {
                std::unique_lock<std::mutex> lock(state.startup_mutex);
                state.capture_operation = packet.capture_operation;
                state.epoch_stage = CaptureRequested;
                state.startup_changed.notify_all();
                state.wake_main();
                state.startup_changed.wait(lock, [&] {
                    return state.epoch_stage == CaptureSent || state.worker_failure.load();
                });
            }
            if (state.worker_failure.load()) break;
            ++captures;
            resumed = packet.read(state.channel, state.config, state.blocks, state.frames);
        }
        if (state.worker_failure.load()) return false;
        if (resumed == 2) { state.normal_stop = true; return false; }
        if (resumed == 0) std::_Exit(Cancelled);
        if (resumed != 4) { state.worker_failure.store(ProtocolFailure); return false; }
        {
            std::unique_lock<std::mutex> lock(state.startup_mutex);
            state.next_graph = packet.next_graph;
            state.next_epoch = packet.next_epoch;
            state.next_presentation = packet.resumed_presentation;
            state.epoch_stage = ResumeRequested;
            state.startup_changed.notify_all();
            state.wake_main();
            state.startup_changed.wait(lock, [&] {
                return state.epoch_stage == ResumeConfigured || state.worker_failure.load();
            });
            if (!state.worker_failure.load()) processing_expression = *state.expression;
        }
        if (state.worker_failure.load()) return false;
        state.phase.store(2, std::memory_order_release);
        started = state.instance.start_processing();
        if (!started) { state.worker_failure.store(Resume); return false; }
        {
            std::unique_lock<std::mutex> lock(state.startup_mutex);
            state.epoch_stage = Restarted;
            state.startup_changed.notify_all();
            state.wake_main();
            state.startup_changed.wait(lock, [&] {
                return state.epoch_stage == ResumeSent || state.worker_failure.load();
            });
        }
        return !state.worker_failure.load();
    }

    void run() {
        bool started = false;
        try {
            // Elevate the live audio lane's non-RT baseline to user-interactive
            // QoS so instances beyond MAX_DEADLINE_PAIRS and post-idle wakeups
            // stay off background/efficiency throttling and are not deprioritized
            // below host UI repaints.
            if (!state.offline) (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
            started = state.instance.start_processing();
            if (!started) state.worker_failure.store(Processing);
            state.startup.store(started ? 1 : 2, std::memory_order_release);
            state.wake_main();
            {
                std::unique_lock<std::mutex> lock(state.startup_mutex);
                state.startup_changed.wait(lock, [&] { return state.go; });
            }
            uint64_t idle_flushes = 0;
            // A live SDK failure waits only for the next serialized
            // request to report its error, without another DSP call.
            // This keeps the failure reply paired with that exchange
            // instead of racing a later write against child exit.
            WorkerDeadline deadline(state.config, state.try_worker_deadline);
            while (started && !state.done.load(std::memory_order_acquire) &&
                   (!state.worker_failure.load() ||
                    state.live_stage.load(std::memory_order_acquire) == LiveFailed ||
                    state.page_stage.load(std::memory_order_acquire) == PageFailed)) {
                state.phase.store(1, std::memory_order_release); // receiving a complete frame
                state.worker_in_poll.store(true, std::memory_order_release);
                bool audio_ready = false;
                while (!audio_ready && !state.done.load(std::memory_order_acquire)) {
                    pollfd inputs[2] = {{state.channel, POLLIN, 0}, {state.wake_pipe.fds[0], POLLIN, 0}};
                    // Control wakes and interruptions must keep the original
                    // audio expiry. Only a PCM reply extends the live window.
                    const int timeout = deadline.poll_timeout_ms();
                    const int ready = ::poll(inputs, 2, timeout);
                    if (ready < 0) {
                        if (errno == EINTR) continue;
                        state.worker_failure.store(ProtocolFailure);
                        break;
                    }
                    if (ready == 0) {
                        deadline.leave();
                        continue;
                    }
                    if (inputs[1].revents & POLLIN) {
                        state.wake_pipe.drain();
                        edits.drain_edit_boundaries();
                        edits.flush_pending_feedback_to_main();
                        state.boundary_drain_seq.fetch_add(1, std::memory_order_seq_cst);
                        if (state.boundary_waiter.load(std::memory_order_seq_cst))
                            state.boundary_done_pipe.signal();
                        if (state.done.load(std::memory_order_acquire)) break;
                        if (!(inputs[0].revents & (POLLIN | POLLHUP | POLLERR))) {
                            if (timeout == 0) deadline.leave();
                            continue;
                        }
                    }
                    audio_ready = true;
                }
                state.worker_in_poll.store(false, std::memory_order_seq_cst);
                if (state.boundary_waiter.load(std::memory_order_seq_cst))
                    state.boundary_done_pipe.signal();
                if (!audio_ready || state.done.load(std::memory_order_acquire)) break;
                const auto* active_shm = state.shm_ring.active() ? &state.shm_ring : nullptr;
                const auto received = packet.read(state.channel, state.config, state.blocks, state.frames, true, nullptr, active_shm);
                if (received == 2 || received == 3) { deadline.end_stream(); deadline.leave(); }
                if (state.worker_failure.load()) break;
                // A late End is not DSP work. Retire its pending
                // custody even when the next request is save capture;
                // retain the ordered receipt until its consumer reads.
                edits.drain_edit_boundaries();
                edits.flush_pending_feedback_to_main();
                if (received == 10 || received == 11) {
                    if (!page_reply(packet, received == 11)) {
                        if (!state.worker_failure.load()) state.worker_failure.store(ProtocolFailure);
                        break;
                    }
                    continue;
                }
                if (received == 8) {
                    if (idle_flushes == std::numeric_limits<uint64_t>::max() ||
                        packet.capture_operation != idle_flushes + 1) {
                        state.worker_failure.store(ProtocolFailure);
                        break;
                    }
                    if (const auto code = edits.flush_parameters(packet, true)) {
                        state.worker_failure.store(code);
                        break;
                    }
                    ++idle_flushes;
                    continue;
                }
                if (received == 9) {
                    if (packet.flush_idle_edits && !edits.flush_idle_editor()) {
                        state.worker_failure.store(Processing);
                        break;
                    }
                    if (!edits.read_edit_receipts(packet)) {
                        state.worker_failure.store(ProtocolFailure);
                        break;
                    }
                    continue;
                }
                if (received == 6 || received == 7) {
                    if (!state.handle_live_capture(state.channel, state.config, state.blocks, state.frames,
                            packet, received, state.audio_live_operation)) break;
                    continue;
                }
                if ((received == 2 || received == 3) && state.live_stage.load(std::memory_order_acquire) != LiveIdle) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                if (received == 2) {
                    state.worker_retiring.store(true, std::memory_order_release);
                    state.normal_stop = true;
                    break;
                }
                if (received == 0) std::_Exit(Cancelled); // EOF never claims cooperative close
                if (received == 3) {
                    if (!handle_quiescent_epoch(started)) break;
                    continue;
                }
                if (received != 1) {
                    state.worker_retiring.store(true, std::memory_order_release);
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                if (packet.request_discrete_aux != state.discrete_aux_enabled) {
                    state.worker_retiring.store(true, std::memory_order_release);
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
                if (!pcm.process_pcm_quantum(deadline, active_shm)) break;
            }
            deadline.leave();
            if (state.worker_failure.load()) error(state.channel, &state.config, state.worker_failure.load());
            // Never stop/deactivate/unload beneath a main-lane capture,
            // even on malformed PCM, EOF or a foreign processing fault.
            if (state.live_stage.load(std::memory_order_acquire) != LiveIdle ||
                state.page_stage.load(std::memory_order_acquire) != PageIdle)
                std::_Exit(state.worker_failure.load() ? (state.worker_failure.load() & 0xFF) : Cancelled);
            state.phase.store(3, std::memory_order_release); // foreign stopping may also refuse/hang
            if (started && !state.instance.stop_processing()) state.worker_failure.store(Teardown);
        } catch (...) {
            // A foreign exception gives no successful-stage evidence.
            // Retire this process without stop/deactivate/release/unload.
            error(state.channel, &state.config, Unexpected);
            std::_Exit(Unexpected);
        }
        state.done.store(true, std::memory_order_release);
        state.worker_done_pipe.signal();
        if (state.control_channel >= 0) ::shutdown(state.control_channel, SHUT_RDWR);
        state.wake_main();
    }
};

inline void run_audio_lane(WorkerState& state, hex_instance::NoteExpressionCapabilities processing_expression) {
    AudioLane lane(state, processing_expression);
    lane.run();
}

} // namespace hex_worker
