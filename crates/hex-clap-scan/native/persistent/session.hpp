#pragma once
// Isolated CLAP plugin session ownership: dlopen/dlsym, port/param validation,
// lifecycle log, GUI state, and clean teardown/unload.

#ifdef HEX_CLAP_LIVE
#import <AppKit/AppKit.h>
#endif
#include "audio_worker.hpp"
#include "../macos_runtime.hpp"
#include "../platform_identity.hpp"
#include <dlfcn.h>
#include <algorithm>
#include <string>
#include <vector>

namespace PersistentHelper {

struct Session {
  PersistentHost host;
  Stream stream;
  AudioWorker worker;

  void* module = nullptr;
  const clap_plugin_entry_t* entry = nullptr;
  const clap_plugin_t* plugin = nullptr;
  const clap_plugin_audio_ports_t* audio_ports = nullptr;
  const clap_plugin_note_ports_t* note_ports = nullptr;
  const clap_plugin_render_t* render = nullptr;
  const clap_plugin_params_t* params = nullptr;
  const clap_plugin_state_t* state = nullptr;
  const clap_plugin_latency_t* latency = nullptr;
  const clap_plugin_tail_t* tail = nullptr;
  const clap_plugin_gui_t* gui = nullptr;

  bool entry_ready = false;
  bool initialized = false;
  bool ports_validated = false;
  bool active = false;
  bool processing = false;
  bool sleeping = false;
  bool faulted = false;

  // Embedded Cocoa GUI lifecycle state (main thread only; zero pointers escape IPC)
#ifdef HEX_CLAP_LIVE
  NSWindow* editor = nil;
  bool editor_close_requested = false;
  bool editor_launched = false;
#endif
  bool gui_created = false;
  bool gui_visible = false;
  bool gui_parent_attached = false;
  bool gui_can_resize = false;
  uint64_t last_gui_gen = 0;
  uint64_t active_gui_gen = 0;
  uint64_t gui_parent_token = 0;
  uint64_t synthetic_cocoa_parent_sentinel = 0;
  uint32_t gui_width = 0;
  uint32_t gui_height = 0;
  double gui_scale = 1.0;
  std::string gui_api;

  std::string plugin_id;
  std::string plugin_name;
  uint32_t api_version[3] = {0, 0, 0};

  uint32_t audio_in_count = 0;
  uint32_t audio_out_count = 0;
  uint32_t audio_in_channels = 0;
  uint32_t audio_out_channels = 0;
  uint32_t note_in_count = 0;
  uint32_t note_out_count = 0;
  uint32_t note_in_supported_dialects = 0;
  uint32_t note_in_preferred_dialect = 0;
  std::vector<ParamDesc> param_descs;

  uint32_t sample_rate = 0;
  uint32_t min_frames = 0;
  uint32_t max_frames = 0;
  uint32_t fixed_latency = 0;
  uint32_t current_tail = 0;
  uint32_t max_tail = 0;
  uint32_t drained_frames = 0;
  uint32_t block_index = 0;
  uint64_t frame_clock = 0;

  std::vector<std::string> lifecycle;
  std::string runtime_before;

  void log_lifecycle(const std::string& step) {
    if (lifecycle.size() < MAX_LIFECYCLE_LOG) lifecycle.push_back(step);
  }

  uint32_t destroy_gui_if_open() {
    if (!gui_created || !plugin || !gui) return 0;
    if (gui_visible && gui->hide) {
      (void)gui->hide(plugin);
      gui_visible = false;
      log_lifecycle("gui hide main");
    }
    {
      std::lock_guard<std::mutex> lk(host.gui_mu);
      host.gui_live = false;
      host.active_gui_gen = 0;
      host.gui_parent_attached = false;
      host.gui_can_resize = false;
      host.gui_events.clear();
      host.refused_callbacks_this_destroy = 0;
    }
    if (gui->destroy) {
      gui->destroy(plugin);
    }
#ifdef HEX_CLAP_LIVE
    [editor orderOut:nil];
    editor = nil;
#endif
    host.service_main(plugin);
    uint32_t refused = 0;
    {
      std::lock_guard<std::mutex> lk(host.gui_mu);
      refused = host.refused_callbacks_this_destroy;
      host.gui_events.clear();
    }
    gui_created = false;
    gui_visible = false;
    gui_parent_attached = false;
    gui_can_resize = false;
    active_gui_gen = 0;
    gui_parent_token = 0;
    synthetic_cocoa_parent_sentinel = 0;
    gui_width = 0;
    gui_height = 0;
    gui_scale = 1.0;
    gui_api.clear();
    log_lifecycle("gui destroy main");
    return refused;
  }

  void teardown_all(std::string& err) {
    if (processing && plugin) {
      AudioJob stop_job;
      stop_job.kind = AudioJob::Stop;
      stop_job.plugin = plugin;
      stop_job.host = &host;
      worker.submit(stop_job);
      processing = false;
      sleeping = false;
      log_lifecycle("stop audio");
    }
    worker.shutdown();
    if (gui_created && plugin) {
      (void)destroy_gui_if_open();
    }
    if (active && plugin) {
      plugin->deactivate(plugin);
      active = false;
      host.phase.store(PersistentHost::inactive);
      log_lifecycle("deactivate main");
    }
    if (plugin) {
      plugin->destroy(plugin);
      plugin = nullptr;
      initialized = false;
      log_lifecycle("destroy main");
    }
    if (entry_ready && entry) {
      entry->deinit();
      entry_ready = false;
      log_lifecycle("entry deinit main");
    }
    if (module) {
      if (dlclose(module) != 0) {
        err = "dlclose failed";
      }
      module = nullptr;
      log_lifecycle("unload main");
    }
    ports_validated = false;
    audio_ports = nullptr;
    note_ports = nullptr;
    render = nullptr;
    params = nullptr;
    state = nullptr;
    latency = nullptr;
    tail = nullptr;
    gui = nullptr;
  }

  ~Session() {
    if (faulted) {
      std::_Exit(3);
    }
    std::string ignored;
    try {
      teardown_all(ignored);
    } catch (...) {
      std::fputs("persistent helper cleanup failed\n", stderr);
      std::_Exit(3);
    }
  }

  const ParamDesc* find_param(uint32_t id) const {
    for (const auto& p : param_descs) {
      if (p.id == id) return &p;
    }
    return nullptr;
  }

  double read_primary_gain() const {
    if (!params || !params->get_value || param_descs.empty()) return 1.0;
    double v = param_descs[0].default_value;
    if (!params->get_value(plugin, param_descs[0].id, &v) || !std::isfinite(v)) {
      return param_descs[0].default_value;
    }
    return v;
  }

  bool validate_and_query_ports(std::string& err) {
    if (!audio_ports || !audio_ports->count || !audio_ports->get) {
      err = "audio ports extension missing";
      return false;
    }
    audio_in_count = audio_ports->count(plugin, true);
    audio_out_count = audio_ports->count(plugin, false);
    if (audio_in_count != 1 || audio_out_count != 1) {
      err = "unsupported audio bus count (expected 1 stereo in, 1 stereo out)";
      return false;
    }
    clap_audio_port_info_t in_info{};
    clap_audio_port_info_t out_info{};
    if (!audio_ports->get(plugin, 0, true, &in_info) ||
        !audio_ports->get(plugin, 0, false, &out_info)) {
      err = "audio port query failed";
      return false;
    }
    auto valid_stereo = [](const clap_audio_port_info_t& info) {
      return info.channel_count == 2 && (info.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0 &&
#ifdef HEX_CLAP_LIVE
             // In-place support is optional. We always supply separate buffers.
             (!info.port_type || !std::strcmp(info.port_type, CLAP_PORT_STEREO));
#else
             info.port_type && !std::strcmp(info.port_type, CLAP_PORT_STEREO) &&
             info.in_place_pair == CLAP_INVALID_ID;
#endif
    };
    if (!valid_stereo(in_info) || !valid_stereo(out_info)) {
      err = "expected main stereo audio ports";
      return false;
    }
    audio_in_channels = in_info.channel_count;
    audio_out_channels = out_info.channel_count;

    note_in_count = 0;
    note_out_count = 0;
    note_in_supported_dialects = 0;
    note_in_preferred_dialect = 0;
    if (note_ports && note_ports->count) {
      note_in_count = note_ports->count(plugin, true);
      note_out_count = note_ports->count(plugin, false);
      if (note_in_count > 1 || note_out_count > 0) {
        err = "unsupported note port count";
        return false;
      }
      if (note_in_count == 1) {
        clap_note_port_info_t ninfo{};
        if (!note_ports->get || !note_ports->get(plugin, 0, true, &ninfo)) {
          err = "note port info query failed";
          return false;
        }
        const uint32_t allowed = CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_CLAP;
        if ((ninfo.supported_dialects & allowed) == 0 ||
            (ninfo.supported_dialects & ~allowed) != 0 ||
            (ninfo.preferred_dialect & ninfo.supported_dialects) == 0 ||
            !std::memchr(ninfo.name, 0, sizeof(ninfo.name)) || ninfo.name[0] == '\0') {
          err = "unsupported note port dialect or metadata";
          return false;
        }
        note_in_supported_dialects = ninfo.supported_dialects;
        note_in_preferred_dialect = ninfo.preferred_dialect;
      }
    }

    param_descs.clear();
    if (params && params->count && params->get_info) {
      uint32_t pcount = params->count(plugin);
#ifdef HEX_CLAP_LIVE
      // Only a bounded parameter preview travels in the port query. Opaque
      // state and the plug-in's editor own the full parameter set.
      pcount = std::min(pcount, MAX_PARAMS);
#else
      if (pcount > MAX_PARAMS) {
        err = "parameter count exceeds ceiling";
        return false;
      }
#endif
      for (uint32_t i = 0; i < pcount; ++i) {
        clap_param_info_t pi{};
        if (!params->get_info(plugin, i, &pi) ||
            !std::memchr(pi.name, 0, sizeof(pi.name)) ||
            !std::isfinite(pi.min_value) || !std::isfinite(pi.max_value) ||
            !std::isfinite(pi.default_value) || pi.min_value > pi.max_value ||
            pi.default_value < pi.min_value || pi.default_value > pi.max_value) {
          err = "invalid parameter descriptor";
          return false;
        }
        ParamDesc pd;
        pd.id = pi.id;
        pd.flags = pi.flags;
        pd.min_value = pi.min_value;
        pd.max_value = pi.max_value;
        pd.default_value = pi.default_value;
        pd.name = std::string(pi.name);
        param_descs.push_back(std::move(pd));
      }
    }

    if (tail && tail->get) {
      uint32_t t = tail->get(plugin);
      if (t > MAX_TAIL_FRAMES) {
        err = "unbounded initial tail reported";
        return false;
      }
      current_tail = t;
    } else {
      current_tail = 0;
    }
    ports_validated = true;
    log_lifecycle("query ports main");
    return true;
  }
};

}  // namespace PersistentHelper
