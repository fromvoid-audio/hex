// Audio-lane parameter edit staging, boundary draining, idle/stopped parameter
// flushing, and controller feedback mirroring for the macOS VST3 instance worker.
#pragma once

#include "macos_editor_touch.hpp"
#include "macos_worker_state.hpp"
#include <array>
#include <atomic>
#include <cstdint>
#include <mutex>
#include <optional>

namespace hex_worker {

struct WorkerEditStage {
    WorkerState& state;
    hex_instance::EditorTouch editor_touch;
    std::array<hex_instance::EditEvent, hex_instance::HOST_EDIT_COUNT> applying_edits{};
    size_t applying_edit_count = 0;
    std::array<bool, hex_instance::HOST_EDIT_COUNT> editor_capture{};

    explicit WorkerEditStage(WorkerState& worker_state) : state(worker_state) {}

    void complete_edit(const hex_instance::EditEvent& event) {
        (void)state.completed_edits_ring.push({event, state.frames});
        state.instance.complete_parameter_edit();
    }

    void drain_edit_boundaries() {
        // A late End may arrive after the last Perform reached DSP.
        // Keep its hold terminal even if the ordered reader gets it
        // before the next real PCM call. Only PCM can restore sound.
        hex_instance::EditEvent event{};
        while (state.completed_edits_ring.free_slots() > 0 &&
               state.instance.peek_parameter_edit(event) &&
               event.kind != hex_instance::Perform) {
            if (event.cohort) {
                if (event.batch_remaining > state.completed_edits_ring.free_slots()) break;
                bool boundary_only = true;
                for (size_t n = 0; n < event.batch_remaining; ++n) {
                    hex_instance::EditEvent next{};
                    if (!state.instance.peek_parameter_edit(next, n) || next.kind == hex_instance::Perform) {
                        boundary_only = false;
                        break;
                    }
                }
                if (!boundary_only) break;
            }
            editor_touch.applied(event);
            state.instance.consume_parameter_edit();
            complete_edit(event);
        }
    }

    bool read_edit_receipts(const wire::Packet& packet) {
        drain_edit_boundaries();
        return state.send_edit_receipts(
            state.channel, state.config, state.blocks, state.frames, packet, state.audio_edit_query_operation);
    }

    size_t last_editor_edit(ParamID id) const {
        for (size_t n = applying_edit_count; n > 0; --n)
            if (applying_edits[n - 1].kind == hex_instance::Perform && applying_edits[n - 1].id == id)
                return n - 1;
        return applying_edit_count;
    }

    uint64 staged_editor_sequence(ParamID id) const {
        const auto index = last_editor_edit(id);
        return index < applying_edit_count ? applying_edits[index].sequence : 0;
    }

    // An output-only observation can echo a preceding quantum.
    // Keep the sequence of the last input for each parameter
    // until a later input replaces it. Native editor input owns
    // its controller target: processor smoothing/echo must not
    // replay over it, including after End or in output-only blocks.
    // Authored host input resumes ordinary processor feedback.
    // Inventory refreshes preserve the sorted ID set, including across epochs.
    std::optional<FeedbackOrigin> feedback_sequence(
        ParamID id, std::optional<uint64> input, bool editor_input = false, uint64 restart_floor = 0) {
        auto& params = state.processing_parameters();
        const auto* info = params.find(id);
        if (!info) return std::nullopt;
        auto& sequence = state.feedback_sequences[info - params.parameters.data()];
        if (input) sequence = {*input, editor_input};
        else if (restart_floor > sequence.sequence) sequence = {restart_floor, false};
        return sequence;
    }

    bool conflicts_with_prior_cohort(const hex_instance::EditEvent& event) const {
        const auto index = last_editor_edit(event.id);
        return index < applying_edit_count && applying_edits[index].cohort != event.cohort;
    }

    enum class BatchFit { Ready, Wait, Invalid };

    BatchFit preflight_group(const hex_instance::EditEvent& first, size_t later_points,
        const hex_instance::ParameterPoint* later, const hex_instance::EditorTouch* touch,
        std::optional<ParamID> dense) const {
        // Controller assignments have their own reserve. New edits must
        // fit the authored allowance or wait together for the next block.
        constexpr auto maximum = hex_instance::AUTHORED_POINT_COUNT;
        std::array<hex_instance::ParameterPoint, hex_instance::INPUT_POINT_COUNT> points{};
        auto count = state.parameter_input.size();
        if (count > points.size()) return BatchFit::Invalid;
        for (size_t n = 0; n < count; ++n)
            if (!state.parameter_input.point(n, points[n])) return BatchFit::Invalid;
        auto preview = touch ? std::optional{*touch} : std::nullopt;
        const auto& params = state.processing_parameters();
        for (size_t n = 0; n < first.batch_remaining; ++n) {
            hex_instance::EditEvent event{};
            if (!state.instance.peek_parameter_edit(event, n) || event.cohort != first.cohort ||
                event.batch_remaining != first.batch_remaining - n)
                return BatchFit::Invalid;
            if (preview && !preview->can_stage(event)) return BatchFit::Wait;
            // A later cohort cannot erase an earlier one. The
            // dense owner supplies PCM for its ID, while its
            // editor values remain in the ordered receipt batch.
            if (event.kind == hex_instance::Perform && conflicts_with_prior_cohort(event))
                return BatchFit::Wait;
            if (event.kind == hex_instance::Perform && event.id != dense) {
                const auto* info = params.find(event.id);
                if (!info || (info->flags & (ParameterInfo::kIsReadOnly | ParameterInfo::kIsHidden)))
                    return BatchFit::Invalid;
                const bool takes = preview && preview->takes_input(event);
                bool duplicate = false;
                size_t kept = 0;
                for (size_t i = 0; i < count; ++i) {
                    const auto point = points[i];
                    if (takes && point.id == event.id) continue;
                    if (point.id == event.id && point.offset == 0) duplicate = true;
                    points[kept++] = point;
                }
                count = kept;
                size_t projected = count + later_points;
                if (preview && later)
                    for (size_t i = 0; i < later_points; ++i)
                        if (preview->masks(later[i].id) || (takes && later[i].id == event.id)) --projected;
                if (!duplicate) {
                    if (projected >= maximum || count >= points.size()) return BatchFit::Wait;
                    points[count++] = {0, event.id, event.normalized};
                }
            }
            if (preview && (event.kind != hex_instance::Perform || event.id != dense)) preview->applied(event);
        }
        return BatchFit::Ready;
    }

    bool stage_edits(size_t later_points = 0, const hex_instance::ParameterPoint* later = nullptr,
        hex_instance::EditorTouch* touch = nullptr, std::optional<ParamID> dense = std::nullopt) {
        applying_edit_count = 0;
        hex_instance::EditEvent event{};
        size_t remaining_group = 0;
        const auto& params = state.processing_parameters();
        while (applying_edit_count < state.completed_edits_ring.free_slots() &&
               state.instance.peek_parameter_edit(event)) {
            if (!remaining_group && event.cohort) {
                const auto available = state.completed_edits_ring.free_slots() - applying_edit_count;
                if (event.batch_remaining > available) break;
                switch (preflight_group(event, later_points, later, touch, dense)) {
                    case BatchFit::Wait: return true;
                    case BatchFit::Invalid: return false;
                    case BatchFit::Ready: remaining_group = event.batch_remaining; break;
                }
            }
            if (touch && !touch->can_stage(event)) {
                if (remaining_group) return false;
                break;
            }
            if (event.kind == hex_instance::Perform && !remaining_group && conflicts_with_prior_cohort(event))
                break;
            if (event.kind == hex_instance::Perform && event.id != dense) {
                const auto* info = params.find(event.id);
                if (!info || (info->flags & (ParameterInfo::kIsReadOnly | ParameterInfo::kIsHidden)))
                    return false;
                const bool captures = touch && touch->would_capture(event);
                editor_capture[applying_edit_count] = captures;
                const bool takes = touch && touch->takes_input(event);
                bool duplicate = false;
                size_t projected = state.parameter_input.size() + later_points;
                for (size_t n = 0; n < state.parameter_input.size(); ++n) {
                    hex_instance::ParameterPoint point{};
                    if (!state.parameter_input.point(n, point)) return false;
                    if (point.id == event.id) {
                        if (takes) --projected;
                        else if (point.offset == 0) duplicate = true;
                    }
                }
                if (touch && later)
                    for (size_t n = 0; n < later_points; ++n)
                        if (touch->masks(later[n].id) || (takes && later[n].id == event.id)) --projected;
                if (projected >= hex_instance::AUTHORED_POINT_COUNT && !duplicate) {
                    if (remaining_group) return false;
                    break;
                }
                if (takes && !state.parameter_input.erase_input(event.id)) return false;
                if (!state.parameter_input.input(event.id, 0, event.normalized)) return false;
            }
            if (event.kind == hex_instance::End || (touch && (event.kind != hex_instance::Perform || event.id != dense)))
                editor_touch.applied(event);
            applying_edits[applying_edit_count++] = event;
            state.instance.consume_parameter_edit();
            if (remaining_group) --remaining_group;
        }
        return !remaining_group;
    }

    bool finalize_editor_input(std::optional<ParamID> dense = std::nullopt) {
        return state.instance.finalize_editor_input(state.processing_parameters(), state.parameter_input,
            applying_edits.data(), applying_edit_count, dense);
    }

    bool mirror_flushed_parameters(
        hex_instance::ParameterFeedback& feedback, uint64 host_frontier, uint64 restart_frontier) {
        // A zero-frame flush has no timeline ordering between
        // input and output. Keep the value from a native Perform
        // for its own controller. The processor may report its
        // previous value while accepting that edit.
        for (const auto* changes : {&state.parameter_input, &state.parameter_output}) {
            const bool is_input = changes == &state.parameter_input;
            for (size_t n = 0; n < changes->size(); ++n) {
                hex_instance::ParameterPoint point{};
                if (!changes->point(n, point)) return false;
                const auto editor_sequence = staged_editor_sequence(point.id);
                if (!is_input && editor_sequence) continue;
                const auto sequence = feedback_sequence(point.id, is_input
                    ? std::optional<uint64>{editor_sequence ? editor_sequence : host_frontier}
                    : std::nullopt,
                    is_input && editor_sequence, restart_frontier);
                if (!sequence) return false;
                if (!is_input && sequence->editor_input) continue;
                if (!feedback.put(point.id, point.normalized, sequence->sequence, sequence->editor_input))
                    return false;
            }
        }
        return true;
    }

    bool flush_idle_editor() {
        // Leave a full receipt batch for its reader to consume.
        // The next poll can apply another fixed-size batch.
        if (state.completed_edits_ring.free_slots() == 0 || !state.instance.ready_parameter_edits())
            return true;
        state.instance.refresh_processing_parameters(state.processing_parameters());
        if (!state.parameter_input.reset(0, false) || !state.parameter_output.reset(0, true) ||
            !stage_edits() || !finalize_editor_input())
            return false;
        if (state.parameter_input.size()) {
            if (!state.parameter_input.begin_sdk() || !state.parameter_output.begin_sdk()) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
            ProcessData flush{};
            flush.processMode = state.process_mode;
            flush.symbolicSampleSize = kSample32;
            flush.inputParameterChanges = &state.parameter_input;
            flush.outputParameterChanges = &state.parameter_output;
            state.phase.store(2, std::memory_order_release);
            const auto host_frontier = state.instance.editor_frontier_on_worker();
            const auto restart_frontier = state.instance.value_restart_frontier_on_worker();
            const auto result = state.instance.flush_idle(flush);
            const bool input_returned = state.parameter_input.end_sdk();
            const bool output_returned = state.parameter_output.end_sdk();
            if (!input_returned || !output_returned) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
            if (result != hex_instance::FlushResult::Applied) return false;
            if (!mirror_flushed_parameters(state.parameter_feedback, host_frontier, restart_frontier))
                return false;
        }
        for (size_t n = 0; n < applying_edit_count; ++n) complete_edit(applying_edits[n]);
        flush_pending_feedback_to_main();
        return true;
    }

    // Explicit host input uses the same parameter-only SDK
    // exchange in both epochs. Only the non-PCM request waits
    // for the main lane to mirror values before acknowledging.
    uint32_t flush_parameters(const wire::Packet& packet, bool idle) {
        const auto acknowledge = [&](uint8_t disposition) {
            std::unique_lock<std::mutex> lock(state.startup_mutex);
            state.flush_operation = packet.capture_operation;
            state.flush_disposition = disposition;
            state.flush_while_idle = idle;
            state.epoch_stage = FlushRequested;
            state.startup_changed.notify_all();
            state.wake_main();
            state.startup_changed.wait(lock, [&] {
                return state.epoch_stage == FlushSent || state.worker_failure.load();
            });
            if (idle) state.epoch_stage = Idle;
            return state.worker_failure.load();
        };
        const auto expected = packet.expected_editor_admission;
        auto& params = state.processing_parameters();
        state.instance.refresh_processing_parameters(params);
        if (!state.parameter_input.reset(0, false) || !state.parameter_output.reset(0, true)) {
            error(state.channel, &state.config, Processing);
            std::_Exit(Processing);
        }
        bool valid = true;
        for (size_t n = 0; n < packet.parameter_count; ++n) {
            const auto& point = packet.parameters[n];
            const auto* info = params.find(point.id);
            if (!info || (info->flags & (ParameterInfo::kIsReadOnly | ParameterInfo::kIsHidden)) ||
                !state.parameter_input.input(point.id, 0, point.normalized)) valid = false;
        }
        // A guarded batch has one admission point. A callback
        // admitted afterward remains queued for a later SDK
        // turn and wins over feedback stamped at this point.
        if (expected && (!valid || state.instance.pending_parameter_edits() ||
                         state.instance.editor_admission_sequence_on_worker() != *expected)) {
            state.flushed_values = {};
            return acknowledge(2);
        }
        if (!valid || (!expected && (!stage_edits() || !finalize_editor_input()))) return ProtocolFailure;
        if (expected) applying_edit_count = 0;
        if (!state.parameter_input.begin_sdk() || !state.parameter_output.begin_sdk()) {
            error(state.channel, &state.config, Processing);
            std::_Exit(Processing);
        }
        ProcessData flush{};
        flush.processMode = state.process_mode;
        flush.symbolicSampleSize = kSample32;
        flush.inputParameterChanges = state.parameter_input.size() ? &state.parameter_input : nullptr;
        flush.outputParameterChanges = &state.parameter_output;
        state.phase.store(2, std::memory_order_release);
        const auto host_frontier = expected.value_or(state.instance.editor_frontier_on_worker());
        const auto restart_frontier = state.instance.value_restart_frontier_on_worker();
        const auto result = idle ? state.instance.flush_idle(flush) : state.instance.flush_stopped(flush);
        const bool input_returned = state.parameter_input.end_sdk();
        const bool output_returned = state.parameter_output.end_sdk();
        if (!input_returned || !output_returned) {
            error(state.channel, &state.config, Processing);
            std::_Exit(Processing);
        }
        if (result != hex_instance::FlushResult::Applied && result != hex_instance::FlushResult::Empty)
            return Processing;
        state.flushed_values = {};
        if (!mirror_flushed_parameters(state.flushed_values, host_frontier, restart_frontier))
            return ProtocolFailure;
        for (size_t n = 0; n < applying_edit_count; ++n) complete_edit(applying_edits[n]);
        return acknowledge(result == hex_instance::FlushResult::Applied ? 1 : 0);
    }

    void flush_pending_feedback_to_main() {
        const bool had_feedback = state.parameter_feedback.count != 0;
        const bool published = state.instance.publish_parameter_feedback(state.parameter_feedback);
        state.parameter_feedback_pending.store(state.parameter_feedback.count != 0, std::memory_order_release);
        bool should_wake = had_feedback && published;
        if (!state.parameter_feedback.count) {
            auto expected_page = PageFeedbackPending;
            if (state.page_stage.compare_exchange_strong(
                    expected_page, PageRequested, std::memory_order_acq_rel, std::memory_order_acquire)) {
                should_wake = true;
            }
        }
        if (!state.parameter_feedback.count && !state.instance.pending_parameter_edits()) {
            auto expected_live = LiveFeedbackPending;
            if (state.live_stage.compare_exchange_strong(
                    expected_live, LiveRequested, std::memory_order_acq_rel, std::memory_order_acquire)) {
                should_wake = true;
            }
        }
        if (should_wake) state.wake_main();
    }
};

} // namespace hex_worker
