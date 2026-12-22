#pragma once
// Audio/DSP, parameter-flush, and opaque state save/load opcode handlers.

#include "session.hpp"
#include "../delay_wire.hpp"
#include <limits>

namespace PersistentHelper {

inline bool handle_dsp_op(Session& session, Reader& r, const std::vector<uint8_t>& payload,
                      uint64_t expected_gen, uint64_t op_gen, uint8_t opcode,
                      bool& keep_running) {
  (void)keep_running;
  switch (opcode) {
        case OP_PROCESS_BLOCK: {
          uint32_t frames = uint32_t(r.u(4));
          uint8_t is_drain = uint8_t(r.u(1));
          uint32_t ev_count = uint32_t(r.u(4));

          if (!session.active || (!session.processing && !session.sleeping) ||
              session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "process_block requires started non-faulted instance");
            break;
          }
          if (is_drain > 1 || frames < session.min_frames ||
              frames > session.max_frames || frames > MAX_BLOCK_FRAMES ||
              ev_count > MAX_BLOCK_EVENTS ||
              session.frame_clock > uint64_t(INT64_MAX) - frames) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "block frames, events, or clock ceiling exceeded");
            break;
          }
          if (is_drain == 1) {
            if (ev_count != 0 ||
                uint64_t(session.drained_frames) + frames > session.max_tail) {
              write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                          "drain block carries events or exceeds bounded tail ceiling");
              break;
            }
          }

          PersistentInputEvents in_events;
          bool val_ok = true;
          std::string val_err;
          uint32_t prev_offset = 0;
          for (uint32_t i = 0; i < ev_count; ++i) {
            uint8_t kind = uint8_t(r.u(1));
            uint32_t offset = uint32_t(r.u(4));
            if (offset >= frames || (i > 0 && offset < prev_offset)) {
              val_ok = false;
              val_err = "event offset out of bounds or non-monotonic";
            }
            prev_offset = offset;
            if (kind == 0) {
              uint32_t pid = uint32_t(r.u(4));
              double v = r.f64();
              const ParamDesc* pd = session.find_param(pid);
              if (!pd || !std::isfinite(v) || v < pd->min_value || v > pd->max_value) {
                val_ok = false;
                val_err = "parameter event id or value invalid";
              } else {
                clap_event_param_value_t e{};
                e.header = {sizeof(e), offset, CLAP_CORE_EVENT_SPACE_ID,
                            CLAP_EVENT_PARAM_VALUE, 0};
                e.param_id = pid;
                e.note_id = -1;
                e.port_index = -1;
                e.channel = -1;
                e.key = -1;
                e.value = v;
                in_events.values[in_events.count++] = e;
              }
            } else if (kind == 1) {
              uint16_t port = uint16_t(r.u(2));
              uint8_t d0 = uint8_t(r.u(1));
              uint8_t d1 = uint8_t(r.u(1));
              uint8_t d2 = uint8_t(r.u(1));
              if (session.note_in_count == 0 ||
                  (session.note_in_supported_dialects & CLAP_NOTE_DIALECT_MIDI) == 0 ||
                  port != 0) {
                val_ok = false;
                val_err = "MIDI event unsupported by plugin note ports";
              } else {
                clap_event_midi_t e{};
                e.header = {sizeof(e), offset, CLAP_CORE_EVENT_SPACE_ID,
                            CLAP_EVENT_MIDI, 0};
                e.port_index = port;
                e.data[0] = d0;
                e.data[1] = d1;
                e.data[2] = d2;
                in_events.values[in_events.count++] = e;
              }
            } else if (kind == 2 || kind == 3) {
              int16_t port = int16_t(r.u(2));
              int16_t channel = int16_t(r.u(2));
              int16_t key = int16_t(r.u(2));
              int32_t note_id = int32_t(r.u(4));
              double velocity = r.f64();
              if (session.note_in_count == 0 ||
                  (session.note_in_supported_dialects & CLAP_NOTE_DIALECT_CLAP) == 0 ||
                  port < 0 || static_cast<uint32_t>(port) >= session.note_in_count ||
                  channel < 0 || channel > 15 || key < 0 || key > 127 ||
                  !std::isfinite(velocity) || velocity < 0.0 || velocity > 1.0) {
                val_ok = false;
                val_err = "CLAP note event unsupported or out of range";
              } else {
                clap_event_note_t e{};
                e.header = {sizeof(e),
                            offset,
                            CLAP_CORE_EVENT_SPACE_ID,
                            uint16_t(kind == 2 ? CLAP_EVENT_NOTE_ON : CLAP_EVENT_NOTE_OFF),
                            0};
                e.note_id = note_id;
                e.port_index = port;
                e.channel = channel;
                e.key = key;
                e.velocity = velocity;
                in_events.values[in_events.count++] = e;
              }
            } else {
              val_ok = false;
              val_err = "unknown event kind";
              break;
            }
          }

          if (!val_ok) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false, val_err);
            break;
          }

          std::vector<float> in_left(frames);
          std::vector<float> in_right(frames);
          bool all_zero = true;
          for (uint32_t i = 0; i < frames; ++i) {
            in_left[i] = r.f32();
            if (!std::isfinite(in_left[i]) || (is_drain == 1 && in_left[i] != 0.0f)) {
              val_ok = false;
              val_err = "non-finite or non-zero drain input left PCM";
            }
            if (in_left[i] != 0.0f) all_zero = false;
          }
          for (uint32_t i = 0; i < frames; ++i) {
            in_right[i] = r.f32();
            if (!std::isfinite(in_right[i]) || (is_drain == 1 && in_right[i] != 0.0f)) {
              val_ok = false;
              val_err = "non-finite or non-zero drain input right PCM";
            }
            if (in_right[i] != 0.0f) all_zero = false;
          }
          check(r.at == payload.size(), "trailing request bytes");
          if (!val_ok) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false, val_err);
            break;
          }

          bool wake_requested = session.host.wake.exchange(0) != 0;
          if (session.sleeping && all_zero && in_events.count == 0 && !wake_requested) {
            uint64_t start_f = session.frame_clock;
            session.frame_clock += frames;
            session.block_index += 1;
            if (is_drain == 1) session.drained_frames += frames;
            else session.drained_frames = 0;
            session.log_lifecycle("sleep skip zero audio");

            Writer body;
            body.u(start_f, 8);
            body.u(session.frame_clock, 8);
            body.u(STATUS_SLEEP_SKIPPED, 4);
            body.u(session.fixed_latency, 4);
            body.u(session.current_tail, 4);
            body.u(session.max_tail, 4);
            body.u(session.drained_frames, 4);
            body.u(frames, 4);
            for (uint32_t i = 0; i < frames; ++i) body.f32(0.0f);
            for (uint32_t i = 0; i < frames; ++i) body.f32(0.0f);
            body.u(0, 4);
            write_ok(expected_gen, op_gen, opcode, body);
            break;
          }

          if (session.sleeping) {
            AudioJob wake_job;
            wake_job.kind = AudioJob::Start;
            wake_job.plugin = session.plugin;
            wake_job.host = &session.host;
            session.worker.submit(wake_job);
            if (wake_job.ok) {
              session.processing = true;
              session.sleeping = false;
              session.log_lifecycle("start wake audio");
            }
            std::string bound_err;
            if (!wake_job.ok || !session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                          !wake_job.ok ? wake_job.error : bound_err);
              break;
            }
          }

          AudioJob job;
          job.kind = AudioJob::Process;
          job.plugin = session.plugin;
          job.host = &session.host;
          job.tail_ext = session.tail;
          job.frame_clock = session.frame_clock;
          job.frames = frames;
          job.allow_midi_outputs = (session.note_in_count > 0);
          job.block_index = session.block_index;
          job.in_left = std::move(in_left);
          job.in_right = std::move(in_right);
          job.in_events = in_events;

          session.worker.submit(job);

          std::string bound_err;
          bool host_ok = session.host.is_bounded(bound_err);
          bool lat_ok = true;
          if (job.ok && host_ok && session.latency && session.latency->get) {
            uint32_t lat_now = session.latency->get(session.plugin);
            lat_ok = (lat_now == session.fixed_latency);
          }

          if (!job.ok || !host_ok || !lat_ok) {
            if (job.entered_sleep) {
              session.processing = false;
              session.sleeping = true;
            }
            session.faulted = true;
            std::string reason = !job.ok ? job.error
                                         : (!host_ok ? bound_err
                                                     : "latency drifted during processing");
            write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true, reason);
            break;
          }

          uint64_t start_f = session.frame_clock;
          session.frame_clock += frames;
          session.block_index += 1;
          session.current_tail = job.reported_tail;
          if (job.reported_tail > session.max_tail) session.max_tail = job.reported_tail;
          if (is_drain == 1) session.drained_frames += frames;
          else session.drained_frames = 0;

          if (job.entered_sleep) {
            session.processing = false;
            session.sleeping = true;
            session.log_lifecycle("stop sleep audio");
          }
          session.log_lifecycle("process audio");

          Writer body;
          body.u(start_f, 8);
          body.u(session.frame_clock, 8);
          body.u(uint32_t(job.status), 4);
          body.u(session.fixed_latency, 4);
          body.u(session.current_tail, 4);
          body.u(session.max_tail, 4);
          body.u(session.drained_frames, 4);
          body.u(frames, 4);
          for (float v : job.out_left) body.f32(v);
          for (float v : job.out_right) body.f32(v);
          body.u(job.out_events.size(), 4);
          for (const auto& oe : job.out_events) {
            body.u(oe.offset, 4);
            body.u(oe.flags, 4);
            body.u(oe.parameter, 4);
            body.u(oe.frame, 8);
            body.f64(oe.value);
          }
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_FLUSH_PARAMS: {
          uint32_t count = uint32_t(r.u(4));
          if (!session.initialized || session.active || session.processing ||
              session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "flush_params requires initialized inactive non-faulted instance");
            break;
          }
          if (count > MAX_BLOCK_EVENTS || !session.params || !session.params->flush) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "flush_params count exceeded or extension missing");
            break;
          }
          Events evs;
          bool ok = true;
          for (uint32_t i = 0; i < count; ++i) {
            uint32_t pid = uint32_t(r.u(4));
            double v = r.f64();
            const ParamDesc* pd = session.find_param(pid);
            if (!pd || !std::isfinite(v) || v < pd->min_value || v > pd->max_value) {
              ok = false;
            } else {
              clap_event_param_value_t e{};
              e.header = {sizeof(e), 0, CLAP_CORE_EVENT_SPACE_ID,
                          CLAP_EVENT_PARAM_VALUE, 0};
              e.param_id = pid;
              e.note_id = -1;
              e.port_index = -1;
              e.channel = -1;
              e.key = -1;
              e.value = v;
              evs.values.push_back(e);
            }
          }
          check(r.at == payload.size(), "trailing request bytes");
          if (!ok) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "invalid parameter flush event");
            break;
          }
          session.params->flush(session.plugin, &evs.in, &evs.out);
          if (evs.rejected) {
            write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                        "flush emitted forbidden output event");
            session.faulted = true;
            break;
          }
          session.log_lifecycle("flush params main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true, bound_err);
              break;
            }
          }
          Writer body;
          body.f64(session.read_primary_gain());
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_SAVE_STATE: {
          check(r.at == payload.size(), "trailing request bytes");
          // Live RPCs execute on the helper main thread between completed
          // process calls. Never deactivate the effect for a project snapshot.
#ifdef HEX_CLAP_LIVE
          const bool invalid_phase = session.active != session.processing;
#else
          const bool invalid_phase = session.active || session.processing;
#endif
          if (!session.initialized || invalid_phase || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "save_state requires initialized inactive non-faulted instance");
            break;
          }
          if (!session.state || !session.state->save) {
            write_error(expected_gen, op_gen, opcode, ERR_STATE_SAVE_FAILED, false,
                        "state extension missing");
            break;
          }
          session.stream.bytes.clear();
          session.stream.at = 0;
          session.stream.fault = false;
          bool saved = session.state->save(session.plugin, &session.stream.out);
          if (!saved || session.stream.fault ||
              session.stream.bytes.size() > MAX_STATE_BYTES) {
            write_error(expected_gen, op_gen, opcode, ERR_STATE_SAVE_FAILED, false,
                        "plugin state save failed");
            break;
          }
          session.log_lifecycle("state save main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_STATE_SAVE_FAILED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(session.frame_clock, 8);
          body.blob(session.stream.bytes);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_LOAD_STATE: {
          uint64_t restore_clock = r.u(8);
          auto state_bytes = r.blob(MAX_STATE_BYTES);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.active || session.processing ||
              session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "load_state requires initialized inactive non-faulted instance");
            break;
          }
          if (restore_clock > uint64_t(INT64_MAX)) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "restore frame clock out of bounds");
            break;
          }
          if (!session.state || !session.state->load) {
            write_error(expected_gen, op_gen, opcode, ERR_STATE_LOAD_REFUSED, false,
                        "state extension missing");
            break;
          }
          session.stream.bytes = std::move(state_bytes);
          session.stream.at = 0;
          session.stream.fault = false;
          bool loaded = session.state->load(session.plugin, &session.stream.in);
          if (!loaded || session.stream.fault ||
              session.stream.at != session.stream.bytes.size()) {
            // Atomic refusal: do not fault instance or alter frame_clock.
            write_error(expected_gen, op_gen, opcode, ERR_STATE_LOAD_REFUSED, false,
                        "plugin refused state load; prior state preserved");
            break;
          }
          session.frame_clock = restore_clock;
          session.drained_frames = 0;
          session.log_lifecycle("state load main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_STATE_LOAD_REFUSED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(session.frame_clock, 8);
          body.f64(session.read_primary_gain());
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }


    default:
      return false;
  }
  return true;
}

}  // namespace PersistentHelper
