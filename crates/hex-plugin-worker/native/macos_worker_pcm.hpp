// Audio-lane PCM quantum execution and held-note release for the macOS VST3
// instance worker: input validation, authored/editor parameter merging,
// multi-slice SDK process() execution, discrete aux bus copying, and feedback
// publication.
#pragma once

#include "macos_input_notes.hpp"
#include "macos_worker_edits.hpp"
#include <algorithm>
#include <array>
#include <atomic>
#include <cstdint>
#include <optional>

namespace hex_worker {

struct AudioQuantumProcessor {
    WorkerState& state;
    WorkerEditStage& edits;
    hex_instance::NoteExpressionCapabilities& processing_expression;
    wire::Packet& packet;
    hex_instance::InputNotes input_notes;
    hex_instance::OutputNotes output_notes;
    hex_instance::HeldInputNotes held_notes;
    std::array<float, wire::max_frames> left{}, right{}, aux_left{}, aux_right{}, output_left{}, output_right{};
    float* input_pointers[2];
    float* output_pointers[2];
    AudioBusBuffers input{}, output{};
    uint64_t input_silence = 0;
    ProcessData data{};

    AudioQuantumProcessor(WorkerState& worker_state, WorkerEditStage& edit_stage,
        hex_instance::NoteExpressionCapabilities& expr, wire::Packet& pkt)
        : state(worker_state), edits(edit_stage), processing_expression(expr), packet(pkt),
          input_pointers{left.data(), right.data()},
          output_pointers{output_left.data(), output_right.data()} {
        input.numChannels = state.instance.configuration()->input_channels;
        output.numChannels = state.config.outputs;
        input_silence = state.config.inputs ? 0u : (uint64_t{1} << input.numChannels) - 1;
        input.channelBuffers32 = input_pointers;
        output.channelBuffers32 = output_pointers;
        data.processMode = state.process_mode;
        data.symbolicSampleSize = kSample32;
        data.numInputs = input.numChannels ? 1 : 0;
        data.numOutputs = 1;
        data.inputs = data.numInputs ? &input : nullptr;
        data.outputs = &output;
    }

    bool release_held_notes() {
        const auto count = held_notes.release_into(packet.notes);
        if (!count) return true;
        state.instance.refresh_processing_parameters(state.processing_parameters());
        if (!state.parameter_output.reset(1, true) || !state.parameter_output.begin_sdk() ||
            !input_notes.begin(packet.notes, count)) return false;
        left[0] = 0; right[0] = 0; output_left[0] = 0; output_right[0] = 0;
        input.silenceFlags = input_silence; output.silenceFlags = 0;
        ProcessContext stopped{}; stopped.sampleRate = state.config.rate;
        auto release = data;
        release.numSamples = 1;
        release.processContext = &stopped;
        release.inputEvents = &input_notes;
        const auto output_channels = state.instance.event_output_channels();
        // A quiescent release has no PCM reply. Refuse renewal if the
        // processor emits an event that cannot be delivered to the graph.
        if (output_channels && !output_notes.begin(1, output_channels, 0)) return false;
        release.outputEvents = output_channels ? &output_notes : nullptr;
        release.inputParameterChanges = nullptr;
        release.outputParameterChanges = &state.parameter_output;
        const auto restart_frontier = state.instance.value_restart_frontier_on_worker();
        const bool processed = state.instance.process(release);
        const bool parameters_returned = state.parameter_output.end_sdk();
        const bool notes_returned = input_notes.end();
        const bool outputs_returned = !output_channels || output_notes.end();
        if (!processed || !parameters_returned || !notes_returned || !outputs_returned ||
            (output_channels && !output_notes.valid())) return false;
        for (size_t index = 0; index < state.parameter_output.size(); ++index) {
            hex_instance::ParameterPoint point{};
            if (!state.parameter_output.point(index, point)) return false;
            const auto sequence = edits.feedback_sequence(point.id, std::nullopt, false, restart_frontier);
            if (!sequence) return false;
            if (sequence->editor_input) continue;
            if (!state.parameter_feedback.put(point.id, point.normalized, sequence->sequence, sequence->editor_input))
                return false;
        }
        return true;
    }

    // Returns true if the quantum succeeded and the outer loop should continue.
    bool process_pcm_quantum(WorkerDeadline& deadline, const hex_instance_shm::ShmRing* active_shm) {
        deadline.enter();
        bool valid = true;
        output_right.fill(0);
        input.silenceFlags = input_silence;
        output.silenceFlags = 0;
        bool nonzero_input = false;
        for (size_t n = 0; n < packet.frames; ++n) {
            left[n] = wire::sample(packet.bytes.data() + wire::header_size + n * 8);
            right[n] = wire::sample(packet.bytes.data() + wire::header_size + n * 8 + 4);
            valid = valid && (state.config.inputs == 2 || right[n] == 0) && (state.config.inputs != 0 || left[n] == 0);
            if (state.trace_messages) nonzero_input |= left[n] != 0 || right[n] != 0;
        }
        if (packet.has_sidechain) {
            for (size_t n = 0; n < packet.frames; ++n) {
                aux_left[n] = wire::sample(packet.bytes.data() + packet.sidechain_offset + n * 8);
                aux_right[n] = wire::sample(packet.bytes.data() + packet.sidechain_offset + n * 8 + 4);
            }
        }
        const auto event_channels = state.instance.event_input_channels();
        const auto output_channels = state.instance.event_output_channels();
        // The wire has already validated the notes. A generator
        // with no event bus still renders with inputEvents=null.
        if (state.config.inputs && !event_channels && (packet.note_count || packet.controller_count)) valid = false;
        if (event_channels) {
            for (size_t n = 0; n < packet.note_count; ++n)
                valid = valid && packet.notes[n].channel < event_channels;
            for (size_t n = 0; n < packet.controller_count; ++n)
                valid = valid && packet.controllers[n].channel < event_channels;
        }
        if (!valid) { state.worker_failure.store(ProtocolFailure); return false; }
        auto& params = state.processing_parameters();
        state.instance.refresh_processing_parameters(params);
        std::array<ParamID, hex_instance::PARAMETER_POINT_COUNT> skipped_stale_zero{};
        size_t skipped_stale_zero_count = 0;
        size_t active_parameters = 0;
        for (size_t n = 0; n < packet.parameter_count; ++n) {
            const auto* info = params.find(packet.parameters[n].id);
            const bool authored = packet.authored_parameters && (n || !packet.manual_parameter);
            if (!info || (info->flags & (ParameterInfo::kIsReadOnly | ParameterInfo::kIsHidden))) {
                valid = false;
            } else if (authored && !info->accepts_authored(packet.authored_steps[n])) {
                if (info->is_stale_authored_steps(packet.authored_steps[n])) {
                    if (!packet.parameters[n].offset)
                        skipped_stale_zero[skipped_stale_zero_count++] = packet.parameters[n].id;
                    continue;
                }
                valid = false;
            }
            if (active_parameters != n) {
                packet.parameters[active_parameters] = packet.parameters[n];
                packet.authored_steps[active_parameters] = packet.authored_steps[n];
            }
            ++active_parameters;
        }
        packet.parameter_count = active_parameters;
        if (packet.dense_parameter) {
            const auto* info = params.find(packet.dense_id);
            if (!info) valid = false;
            else if (!info->accepts_authored(packet.dense_steps)) {
                if (info->is_stale_authored_steps(packet.dense_steps)) packet.dense_parameter = false;
                else valid = false;
            }
        }
        if (!valid || (event_channels && !held_notes.stage(packet.notes, packet.note_count,
                processing_expression.tuning, processing_expression.brightness))) {
            state.worker_failure.store(ProtocolFailure);
            return false;
        }
        if (!edits.editor_touch.open_quantum(packet.editor_touch)) {
            state.worker_failure.store(ProtocolFailure);
            return false;
        }
        auto& touch = edits.editor_touch;
        if (packet.editor_touch) {
            for (size_t n = 0; n < packet.editor_touch->count; ++n) {
                const auto id = packet.editor_touch->targets[n].parameter;
                const auto* info = params.find(id);
                if (!info || !info->accepts_authored(static_cast<uint32_t>(info->steps)) ||
                    (packet.manual_parameter && packet.parameters[0].id == id)) valid = false;
            }
        }
        std::array<hex_instance::ParameterPoint, hex_instance::HOST_EDIT_COUNT> restore_bases{};
        size_t restore_base_count = 0;
        edits.editor_touch.each_restoration([&](const auto& target, bool ended_in_scope) {
            if (target.reading && packet.authored_parameters) {
                for (size_t n = packet.manual_parameter ? 1 : 0; n < packet.parameter_count; ++n) {
                    const auto& point = packet.parameters[n];
                    if (point.offset) break;
                    if (point.id == target.parameter) return;
                }
                for (size_t n = 0; n < skipped_stale_zero_count; ++n)
                    if (skipped_stale_zero[n] == target.parameter) return;
            }
            if (target.reading && ended_in_scope) valid = false;
            restore_bases[restore_base_count++] = {0, target.parameter, target.base};
        });
        if (!valid || restore_base_count > hex_instance::PARAMETER_POINT_COUNT - packet.parameter_count) {
            state.worker_failure.store(ProtocolFailure);
            return false;
        }
        // Each transport context starts an SDK call, but the
        // copied exchange and its reply remain one quantum.
        const auto dense = packet.dense_parameter ? std::optional{packet.dense_id} : std::nullopt;
        packet.reply_parameter_count = 0;
        size_t next_note = 0, next_parameter = 0, next_controller = 0;
        for (size_t slice = 0; slice <= packet.timing_change_count; ++slice) {
            const size_t first = slice ? packet.timing_changes[slice - 1].offset : 0;
            const size_t end = slice < packet.timing_change_count ? packet.timing_changes[slice].offset : packet.frames;
            const auto width = static_cast<int32_t>(end - first);
            if (!state.parameter_input.reset(width, false) || !state.parameter_output.reset(width, true)) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
            // Explicit authored, restored and editor values take precedence at
            // the same sample. A dense lane owns its parameter at every sample.
            while (next_controller < packet.controller_count && packet.controllers[next_controller].offset < end) {
                const auto& point = packet.controllers[next_controller++];
                const auto id = params.assignments[point.channel][point.controller];
                if (event_channels && id && dense != id && !touch.masks(*id) &&
                    !state.parameter_input.input(*id, point.offset - static_cast<int32>(first), point.normalized))
                    valid = false;
            }
            while (next_parameter < packet.parameter_count &&
                   static_cast<size_t>(packet.parameters[next_parameter].offset) < end) {
                const auto& point = packet.parameters[next_parameter++];
                if (!touch.masks(point.id) &&
                    !state.parameter_input.input(point.id, point.offset - static_cast<int32_t>(first), point.normalized))
                    valid = false;
            }
            if (!slice) {
                for (size_t n = 0; n < restore_base_count; ++n) {
                    const auto& point = restore_bases[n];
                    if (!state.parameter_input.input(point.id, 0, point.normalized)) valid = false;
                }
            }
            if (!valid || (!slice && !edits.stage_edits(packet.parameter_count - next_parameter,
                packet.parameters.data() + next_parameter, &touch, dense))) {
                state.worker_failure.store(ProtocolFailure);
                break;
            }
            if (packet.dense_parameter &&
                !state.parameter_input.input_dense(packet.dense_id, packet.dense_values.data() + first,
                    static_cast<size_t>(width))) {
                state.worker_failure.store(ProtocolFailure);
                break;
            }
            const size_t first_note = next_note;
            while (next_note < packet.note_count && static_cast<size_t>(packet.notes[next_note].offset) < end)
                ++next_note;
            auto* slice_context = slice
                ? &packet.timing_changes[slice - 1].context
                : (packet.context ? &*packet.context : nullptr);
            if (!slice && !edits.finalize_editor_input(dense)) {
                state.worker_failure.store(ProtocolFailure);
                break;
            }
            if (!state.parameter_input.begin_sdk() || !state.parameter_output.begin_sdk() ||
                (event_channels && !input_notes.begin(packet.notes, next_note - first_note,
                    first_note, static_cast<int32_t>(first), slice_context))) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
            float* slice_inputs[] = {left.data() + first, right.data() + first};
            float* slice_outputs[] = {output_left.data() + first, output_right.data() + first};
            auto slice_input = input, slice_output = output;
            slice_input.channelBuffers32 = slice_inputs;
            slice_output.channelBuffers32 = slice_outputs;
            auto window = data;
            window.inputs = window.numInputs ? &slice_input : nullptr;
            window.outputs = &slice_output;
            window.inputParameterChanges = state.parameter_input.size() ? &state.parameter_input : nullptr;
            window.outputParameterChanges = &state.parameter_output;
            window.inputEvents = event_channels ? &input_notes : nullptr;
            if (output_channels && !output_notes.begin(width, output_channels,
                hex_instance::OUTPUT_NOTE_COUNT - packet.output_event_count)) {
                const bool input_returned = state.parameter_input.end_sdk();
                const bool output_returned = state.parameter_output.end_sdk();
                const bool notes_returned = !event_channels || input_notes.end();
                if (!input_returned || !output_returned || !notes_returned) {
                    error(state.channel, &state.config, Processing);
                    std::_Exit(Processing);
                }
                state.worker_failure.store(Processing);
                break;
            }
            window.outputEvents = output_channels ? &output_notes : nullptr;
            window.processContext = slice_context;
            window.numSamples = width;
            state.phase.store(2, std::memory_order_release);
            const auto host_frontier = state.instance.editor_frontier_on_worker();
            const auto restart_frontier = state.instance.value_restart_frontier_on_worker();
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
            const bool observed_slice = state.slice_clock && state.slice_clock->begin(
                state.config, state.blocks, state.frames, slice, first, static_cast<size_t>(width));
#endif
            const float* slice_aux_left = packet.has_sidechain ? aux_left.data() + first : nullptr;
            const float* slice_aux_right = packet.has_sidechain ? aux_right.data() + first : nullptr;
            const bool multi_slice = packet.timing_change_count != 0;
            hex_instance::AuxiliaryOutputBlock discrete_target{};
            hex_instance::AuxiliaryOutputBlock* discrete_ptr = nullptr;
            if (state.discrete_aux_enabled) {
                discrete_target.frames = state.discrete_aux_capacity
                    ? (multi_slice ? state.discrete_aux_slice_storage.get() : state.discrete_aux_storage.get())
                    : nullptr;
                discrete_target.capacity = state.discrete_aux_capacity;
                discrete_ptr = &discrete_target;
            }
            const bool processed = state.instance.process(window,
                packet.observe_sdk_timing ? &packet.sdk_process_ns : nullptr,
                slice_aux_left, slice_aux_right,
                packet.observe_thread_cpu ? &packet.sdk_thread_cpu_ns : nullptr,
                discrete_ptr);
            if (processed && state.discrete_aux_enabled && multi_slice && state.discrete_aux_bus_count > 0) {
                for (int32 bus = 0; bus < state.discrete_aux_bus_count; ++bus) {
                    std::copy_n(
                        state.discrete_aux_slice_storage.get() + static_cast<size_t>(bus) * static_cast<size_t>(width),
                        static_cast<size_t>(width),
                        state.discrete_aux_storage.get() + static_cast<size_t>(bus) * static_cast<size_t>(packet.frames) + first);
                }
            }
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
            if (state.slice_clock) state.slice_clock->end(observed_slice, processed);
#endif
            // No SDK stop/unload beneath a retained borrowed queue.
            const bool input_returned = state.parameter_input.end_sdk();
            const bool output_returned = state.parameter_output.end_sdk();
            const bool notes_returned = !event_channels || input_notes.end();
            const bool emitted_returned = !output_channels || output_notes.end();
            if (!input_returned || !output_returned || !notes_returned || !emitted_returned) {
                error(state.channel, &state.config, Processing);
                std::_Exit(Processing);
            }
            if (!processed || (output_channels && !packet.append_output_slice(first, output_notes))) {
                state.worker_failure.store(Processing);
                break;
            }
            // Mirror the latest chronological value per ID. DSP
            // feedback wins a tie, never a later host point.
            size_t incoming = 0, outgoing = 0;
            while (incoming < state.parameter_input.size() || outgoing < state.parameter_output.size()) {
                hex_instance::ParameterPoint output_point{}, input_point{};
                if (incoming < state.parameter_input.size() && !state.parameter_input.point(incoming, input_point)) {
                    valid = false; break;
                }
                if (outgoing < state.parameter_output.size() && !state.parameter_output.point(outgoing, output_point)) {
                    valid = false; break;
                }
                const bool use_input = incoming < state.parameter_input.size() &&
                    (outgoing == state.parameter_output.size() || input_point.offset <= output_point.offset);
                const auto point = use_input ? input_point : output_point;
                if (use_input) ++incoming; else ++outgoing;
                // Native edits enter at quantum offset zero.
                // A later authored input replaces the sequence.
                std::optional<uint64> input_sequence;
                bool editor_input = false;
                if (use_input) {
                    const auto editor_sequence = first || point.offset || point.id == dense
                        ? 0 : edits.staged_editor_sequence(point.id);
                    input_sequence = editor_sequence ? editor_sequence : host_frontier;
                    editor_input = editor_sequence != 0;
                }
                const auto sequence = edits.feedback_sequence(point.id, input_sequence, editor_input, restart_frontier);
                if (!sequence) { valid = false; break; }
                if (!use_input && sequence->editor_input) continue;
                if (!state.parameter_feedback.put(point.id, point.normalized, sequence->sequence, sequence->editor_input))
                    valid = false;
            }
            if (!valid || !packet.append_parameter_reply(first, state.parameter_output)) {
                state.worker_failure.store(ProtocolFailure);
                break;
            }
        }
        if (state.worker_failure.load()) return false;
        for (size_t n = 0; n < packet.frames; ++n) {
            wire::sample(packet.bytes.data() + wire::header_size + n * 8, output_left[n]);
            wire::sample(packet.bytes.data() + wire::header_size + n * 8 + 4, output_right[n]);
        }
        if (packet.editor_touch || touch.has_restorations()) packet.editor_restore = touch.processed();
        if (packet.observe_editor_pcm) {
            const bool group = packet.editor_touch && packet.editor_touch->count > 1;
            // An overwritten offset-zero value never entered
            // the SDK, even though its editor callback was consumed.
            for (size_t n = 0; n < edits.applying_edit_count; ++n) {
                const auto& edit = edits.applying_edits[n];
                if (edit.kind == hex_instance::Perform && !edit.superseded && edit.id != dense &&
                    edits.last_editor_edit(edit.id) == n &&
                    (!group || edits.editor_capture[n]) && !packet.append_editor_perform(edit)) {
                    state.worker_failure.store(ProtocolFailure);
                    break;
                }
            }
            if (state.worker_failure.load()) return false;
        }
        for (size_t n = 0; n < edits.applying_edit_count; ++n) edits.complete_edit(edits.applying_edits[n]);
        edits.flush_pending_feedback_to_main();
        if (state.discrete_aux_enabled) {
            packet.reply_discrete_aux_bus_count = static_cast<uint8_t>(state.discrete_aux_bus_count);
            packet.reply_discrete_aux_active_mask = state.discrete_aux_active_mask;
            packet.reply_discrete_aux_frames = state.discrete_aux_storage.get();
        }
        state.blocks_atomic.store(state.blocks + 1, std::memory_order_release);
        if (!packet.write(state.channel, active_shm)) {
            state.worker_failure.store(Cancelled);
            return false;
        }
        deadline.pcm_replied();
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
        if (state.slice_clock) state.slice_clock->replied(state.blocks);
#endif
        ++state.blocks;
        state.frames += packet.frames;
        state.pcm_since_main_pump.store(true, std::memory_order_relaxed);
        if (state.trace_messages) {
            state.diagnostic_pcm_blocks.store(state.blocks, std::memory_order_relaxed);
            if (nonzero_input) state.diagnostic_nonzero_input_blocks.fetch_add(1, std::memory_order_relaxed);
        }
        return true;
    }
};

} // namespace hex_worker
