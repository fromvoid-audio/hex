#pragma once
// Lifecycle opcode handlers: create/init, port query, activate/deactivate,
// start/stop processing, reset, and destroy/unload.

#include "session.hpp"

namespace PersistentHelper {

inline bool handle_lifecycle_op(Session& session, Reader& r, const std::vector<uint8_t>& payload,
                      uint64_t expected_gen, uint64_t op_gen, uint8_t opcode,
                      bool& keep_running) {
  switch (opcode) {
        case OP_DISCOVER:
        case OP_CREATE_INIT: {
          auto path_bytes = r.blob(2048);
          auto id_bytes = r.blob(512);
          check(r.at == payload.size(), "trailing request bytes");
          if (session.faulted || session.module != nullptr || session.initialized) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        session.faulted ? "session is faulted" : "instance already created");
            break;
          }
          std::string mod_path(path_bytes.begin(), path_bytes.end());
          std::string req_id(id_bytes.begin(), id_bytes.end());
          if (mod_path.empty() || mod_path.find('\0') != std::string::npos) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "invalid module path");
            break;
          }
          auto fail_init = [&](const std::string& reason) {
            std::string tear_err;
            session.teardown_all(tear_err);
// Installed modules may load system frameworks which stay resident after
// dlclose. The live supervisor requires this single-use process to exit.
#if defined(__APPLE__) && defined(__aarch64__) && !defined(HEX_CLAP_LIVE)
            try {
              if (HexMacRuntime::snapshot() != session.runtime_before) {
                if (tear_err.empty()) tear_err = "runtime image remained after failed init unload";
              }
            } catch (const std::exception& e) {
              if (tear_err.empty()) tear_err = e.what();
            }
#endif
            std::string full = tear_err.empty() ? reason : (reason + "; " + tear_err);
            write_error(expected_gen, op_gen, opcode, ERR_INIT_FAILED, false, full,
                        session.lifecycle);
          };

          try {
            session.module = dlopen(mod_path.c_str(), RTLD_NOW | RTLD_LOCAL);
            if (!session.module) {
              fail_init("dlopen failed");
              break;
            }
            session.entry = static_cast<const clap_plugin_entry_t*>(
                dlsym(session.module, "clap_entry"));
            if (!session.entry || session.entry->clap_version.major != 1 ||
                !session.entry->init || !session.entry->deinit ||
                !session.entry->get_factory) {
              fail_init("invalid clap_entry");
              break;
            }
            if (!session.entry->init(mod_path.c_str())) {
              fail_init("clap_entry.init returned false");
              break;
            }
            session.entry_ready = true;
            session.log_lifecycle("entry init main");

            auto* factory = static_cast<const clap_plugin_factory_t*>(
                session.entry->get_factory(CLAP_PLUGIN_FACTORY_ID));
            if (!factory || !factory->get_plugin_count ||
                !factory->get_plugin_descriptor || !factory->create_plugin) {
              fail_init("invalid clap_plugin_factory");
              break;
            }
            uint32_t count = factory->get_plugin_count(factory);
            if (count == 0 || count > 1024) {
              fail_init("invalid factory plugin count");
              break;
            }
            if (opcode == OP_DISCOVER) {
              // No plug-in instance or borrowed pointer crosses the scan boundary.
              Writer body;
              body.u(count, 4);
              auto text = [&](const char* value, size_t limit = 512) {
                size_t len = value ? ::strnlen(value, limit + 1) : 0;
                check(len <= limit, "descriptor text exceeds limit");
                body.text(std::string(value ? value : "", len));
                check(body.b.size() <= MAX_FRAME_PAYLOAD - 18, "descriptor list too large");
              };
              for (uint32_t i = 0; i < count; ++i) {
                auto* d = factory->get_plugin_descriptor(factory, i);
                check(d && d->clap_version.major == 1, "invalid descriptor");
                body.u(d->clap_version.major, 4);
                body.u(d->clap_version.minor, 4);
                body.u(d->clap_version.revision, 4);
                text(d->id);
                text(d->name);
                text(d->vendor);
                text(d->url);
                text(d->manual_url);
                text(d->support_url);
                text(d->version);
                text(d->description);
                size_t n = 0;
                if (d->features) {
                  while (n <= 64 && d->features[n]) ++n;
                }
                check(n <= 64, "too many descriptor features");
                body.u(n, 4);
                for (size_t j = 0; j < n; ++j) text(d->features[j], 128);
              }
              write_ok(expected_gen, op_gen, opcode, body);
              break;
            }
            const clap_plugin_descriptor_t* chosen = nullptr;
            if (req_id.empty()) {
              if (count != 1) {
                fail_init("plugin_id required when factory exports multiple plugins");
                break;
              }
              chosen = factory->get_plugin_descriptor(factory, 0);
            } else {
              for (uint32_t i = 0; i < count; ++i) {
                auto* d = factory->get_plugin_descriptor(factory, i);
                if (d && d->id) {
                  size_t id_len = ::strnlen(d->id, 513);
                  if (id_len <= 512 && req_id.size() == id_len &&
                      std::memcmp(req_id.data(), d->id, id_len) == 0) {
                    chosen = d;
                    break;
                  }
                }
              }
            }
            if (!chosen || !chosen->id || !chosen->name ||
                chosen->clap_version.major != 1) {
              fail_init("descriptor missing or incompatible API version");
              break;
            }
            size_t id_len = ::strnlen(chosen->id, 513);
            size_t name_len = ::strnlen(chosen->name, 513);
            if (id_len == 0 || id_len > 512 || name_len > 512) {
              fail_init("descriptor id or name exceeds text capacity");
              break;
            }
            session.plugin_id.assign(chosen->id, id_len);
            session.plugin_name.assign(chosen->name, name_len);
            session.api_version[0] = chosen->clap_version.major;
            session.api_version[1] = chosen->clap_version.minor;
            session.api_version[2] = chosen->clap_version.revision;

            auto* p = factory->create_plugin(factory, &session.host.host,
                                             session.plugin_id.c_str());
            if (!p || !p->destroy) {
              fail_init("incomplete clap_plugin instance vtable");
              break;
            }
            session.plugin = p;
            size_t desc_id_len =
                (p->desc && p->desc->id) ? ::strnlen(p->desc->id, 513) : 0;
            if (!p->desc || !p->desc->id || desc_id_len != session.plugin_id.size() ||
                std::memcmp(session.plugin_id.data(), p->desc->id, desc_id_len) != 0 ||
                !p->init || !p->activate || !p->deactivate ||
                !p->start_processing || !p->stop_processing || !p->process ||
                !p->get_extension || !p->on_main_thread) {
              fail_init("incomplete clap_plugin instance vtable");
              break;
            }
            session.log_lifecycle("create main");

            if (!p->init(p)) {
              fail_init("plugin->init returned false");
              break;
            }
            session.initialized = true;
            session.log_lifecycle("init main");
            session.host.service_main(p);

            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              fail_init(bound_err);
              break;
            }

            session.audio_ports = static_cast<const clap_plugin_audio_ports_t*>(
                p->get_extension(p, CLAP_EXT_AUDIO_PORTS));
            session.note_ports = static_cast<const clap_plugin_note_ports_t*>(
                p->get_extension(p, CLAP_EXT_NOTE_PORTS));
            session.render = static_cast<const clap_plugin_render_t*>(
                p->get_extension(p, CLAP_EXT_RENDER));
            session.params = static_cast<const clap_plugin_params_t*>(
                p->get_extension(p, CLAP_EXT_PARAMS));
            session.state = static_cast<const clap_plugin_state_t*>(
                p->get_extension(p, CLAP_EXT_STATE));
            session.latency = static_cast<const clap_plugin_latency_t*>(
                p->get_extension(p, CLAP_EXT_LATENCY));
            session.tail = static_cast<const clap_plugin_tail_t*>(
                p->get_extension(p, CLAP_EXT_TAIL));
            session.gui = static_cast<const clap_plugin_gui_t*>(
                p->get_extension(p, CLAP_EXT_GUI));

#ifdef HEX_CLAP_LIVE
            // Realtime is the default when the optional render extension is absent.
            if (session.render && (!session.render->set ||
                !session.render->set(p, CLAP_RENDER_REALTIME))) {
              fail_init("realtime render mode refused");
              break;
            }
#else
            if (!session.render || !session.render->has_hard_realtime_requirement ||
                !session.render->set ||
                session.render->has_hard_realtime_requirement(p) ||
                !session.render->set(p, CLAP_RENDER_OFFLINE)) {
              fail_init("offline render mode refused");
              break;
            }
#endif
            if (!session.host.is_bounded(bound_err)) {
              fail_init(bound_err);
              break;
            }
          } catch (const std::exception& e) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_INIT_FAILED, true, e.what(),
                        session.lifecycle);
            keep_running = false;
            break;
          } catch (...) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_INIT_FAILED, true,
                        "plugin threw non-standard exception during init", session.lifecycle);
            keep_running = false;
            break;
          }

          Writer body;
          body.text(session.plugin_id);
          body.text(session.plugin_name);
          body.u(session.api_version[0], 4);
          body.u(session.api_version[1], 4);
          body.u(session.api_version[2], 4);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_QUERY_PORTS: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "plugin not initialized or session faulted");
            break;
          }
          std::string bus_err;
          if (!session.validate_and_query_ports(bus_err)) {
            write_error(expected_gen, op_gen, opcode, ERR_BUS_LAYOUT, session.faulted,
                        bus_err);
            break;
          }
          uint32_t lat = 0;
          uint8_t lat_known = 0;
          if (session.active && session.latency && session.latency->get) {
            lat = session.latency->get(session.plugin);
            lat_known = 1;
          }
          std::string bound_err;
          if (!session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_BUS_LAYOUT, true,
                        bound_err);
            break;
          }
          Writer body;
          body.text(session.plugin_id);
          body.u(session.audio_in_count, 4);
          body.u(session.audio_out_count, 4);
          body.u(session.audio_in_channels, 4);
          body.u(session.audio_out_channels, 4);
          body.u(session.note_in_count, 4);
          body.u(session.note_out_count, 4);
          body.u(session.note_in_supported_dialects, 4);
          body.u(session.note_in_preferred_dialect, 4);
          body.u(session.param_descs.size(), 4);
          for (const auto& pd : session.param_descs) {
            body.u(pd.id, 4);
            body.u(pd.flags, 4);
            body.f64(pd.min_value);
            body.f64(pd.max_value);
            body.f64(pd.default_value);
            body.text(pd.name);
          }
          body.u(lat_known, 1);
          body.u(lat, 4);
          body.u(session.current_tail, 4);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_ACTIVATE: {
          uint32_t rate = uint32_t(r.u(4));
          uint32_t min_f = uint32_t(r.u(4));
          uint32_t max_f = uint32_t(r.u(4));
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.active || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "activate requires initialized inactive non-faulted instance");
            break;
          }
          if ((rate != 44100 && rate != 48000) || min_f < 1 || max_f < min_f ||
              max_f > MAX_BLOCK_FRAMES) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "invalid sample_rate or block frame bounds");
            break;
          }
          if (!session.ports_validated) {
            std::string bus_err;
            if (!session.validate_and_query_ports(bus_err)) {
              write_error(expected_gen, op_gen, opcode, ERR_BUS_LAYOUT, false, bus_err);
              break;
            }
          }
          PhaseGuard activate_phase(session.host.phase, PersistentHost::activating,
                                    PersistentHost::inactive);
          bool activated =
              session.plugin->activate(session.plugin, double(rate), min_f, max_f);
          if (!activated) {
            activate_phase.commit(PersistentHost::inactive);
            write_error(expected_gen, op_gen, opcode, ERR_ACTIVATE_FAILED, false,
                        "plugin->activate returned false");
            break;
          }
          activate_phase.commit(PersistentHost::active);
          session.active = true;
          session.sample_rate = rate;
          session.min_frames = min_f;
          session.max_frames = max_f;
          session.log_lifecycle("activate main");

          std::string bound_err;
          if (!session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_ACTIVATE_FAILED, true,
                        bound_err);
            break;
          }
          uint32_t lat = (session.latency && session.latency->get)
                             ? session.latency->get(session.plugin)
                             : 0;
          uint32_t tl =
              (session.tail && session.tail->get) ? session.tail->get(session.plugin) : 0;
          if (lat > MAX_LATENCY_FRAMES || tl > MAX_TAIL_FRAMES) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_ACTIVATE_FAILED, true,
                        "latency or tail exceeds fixed ceiling");
            break;
          }
          session.fixed_latency = lat;
          session.current_tail = tl;
          session.max_tail = std::max(lat, tl);
          session.drained_frames = 0;

          Writer body;
          body.u(session.fixed_latency, 4);
          body.u(session.current_tail, 4);
          body.f64(session.read_primary_gain());
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_START_PROCESSING: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.active || session.processing || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "start_processing requires active non-processing instance");
            break;
          }
          AudioJob job;
          job.kind = AudioJob::Start;
          job.plugin = session.plugin;
          job.host = &session.host;
          session.worker.submit(job);
          if (job.ok) {
            session.processing = true;
            session.sleeping = false;
            session.log_lifecycle("start audio");
          }
          std::string bound_err;
          if (!job.ok || !session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                        !job.ok ? job.error : bound_err);
            break;
          }
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_STOP_PROCESSING: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.active || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "stop_processing requires active non-faulted instance");
            break;
          }
          if (session.processing) {
            AudioJob job;
            job.kind = AudioJob::Stop;
            job.plugin = session.plugin;
            job.host = &session.host;
            session.worker.submit(job);
            session.processing = false;
            session.log_lifecycle("stop audio");
            if (!job.ok) {
              session.sleeping = false;
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                          job.error.empty() ? "stop_processing faulted" : job.error);
              break;
            }
          }
          session.sleeping = false;
          if (!session.faulted) {
            session.host.service_main(session.plugin);
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                          bound_err);
              break;
            }
          }
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_DEACTIVATE: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.active || session.processing || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "deactivate requires active stopped non-faulted instance");
            break;
          }
          session.plugin->deactivate(session.plugin);
          session.active = false;
          session.sleeping = false;
          session.host.phase.store(PersistentHost::inactive);
          session.log_lifecycle("deactivate main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true, bound_err);
              break;
            }
          }
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_RESET: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.active || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "reset requires active non-faulted instance");
            break;
          }
          AudioJob job;
          job.kind = AudioJob::Reset;
          job.plugin = session.plugin;
          job.host = &session.host;
          session.worker.submit(job);
          if (!job.ok) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                        job.error);
            break;
          }
          session.drained_frames = 0;
          session.log_lifecycle("reset audio");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true, bound_err);
              break;
            }
          }
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_DESTROY_UNLOAD: {
          check(r.at == payload.size(), "trailing request bytes");
          if (session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_TEARDOWN_FAULT, true,
                        "refusing plugin teardown after session fault", session.lifecycle);
            keep_running = false;
            break;
          }
          std::string tear_err;
          session.teardown_all(tear_err);
          bool unloaded_cleanly = tear_err.empty();
// Installed modules may load system frameworks which stay resident after
// dlclose. The live supervisor requires this single-use process to exit.
#if defined(__APPLE__) && defined(__aarch64__) && !defined(HEX_CLAP_LIVE)
          try {
            if (HexMacRuntime::snapshot() != session.runtime_before) {
              unloaded_cleanly = false;
              if (tear_err.empty()) tear_err = "loaded runtime image remained after dlclose";
            }
          } catch (const std::exception& e) {
            unloaded_cleanly = false;
            if (tear_err.empty()) tear_err = e.what();
          }
#endif
          auto cbs = session.host.records();
          if (!unloaded_cleanly) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_TEARDOWN_FAULT, true,
                        tear_err, session.lifecycle);
            keep_running = false;
            break;
          }
          Writer body;
          body.u(1, 1);
          size_t lc = std::min(session.lifecycle.size(), MAX_LIFECYCLE_LOG);
          body.u(lc, 4);
          for (size_t i = 0; i < lc; ++i) body.text(session.lifecycle[i]);
          size_t cc = std::min(cbs.size(), MAX_LIFECYCLE_LOG);
          body.u(cc, 4);
          for (size_t i = 0; i < cc; ++i) body.text(cbs[i]);
          write_ok(expected_gen, op_gen, opcode, body);
          keep_running = false;
          break;
        }


    default:
      return false;
  }
  return true;
}

}  // namespace PersistentHelper
