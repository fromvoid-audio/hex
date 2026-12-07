#pragma once
// Bounded CLAP host callbacks (params, latency, tail, thread-check, GUI) and
// input event queue for the persistent isolated CLAP helper.

#include "protocol.hpp"
#include <clap/ext/audio-ports.h>
#include <clap/ext/gui.h>
#include <clap/ext/latency.h>
#include <clap/ext/note-ports.h>
#include <clap/ext/params.h>
#include <clap/ext/render.h>
#include <clap/ext/state.h>
#include <clap/ext/tail.h>
#include <clap/ext/thread-check.h>
#include <array>
#include <atomic>
#include <mutex>
#include <string>
#include <thread>
#include <variant>
#include <vector>

namespace PersistentHelper {

using PersistentInputEvent =
    std::variant<clap_event_param_value_t, clap_event_midi_t, clap_event_note_t>;

struct PersistentInputEvents {
  std::array<PersistentInputEvent, MAX_BLOCK_EVENTS> values{};
  uint32_t count = 0;
  clap_input_events_t in{this, size, get};

  static uint32_t size(const clap_input_events_t* p) {
    if (!p || !p->ctx) return 0;
    return static_cast<const PersistentInputEvents*>(p->ctx)->count;
  }
  static const clap_event_header_t* get(const clap_input_events_t* p, uint32_t idx) {
    if (!p || !p->ctx) return nullptr;
    const auto& x = *static_cast<const PersistentInputEvents*>(p->ctx);
    if (idx >= x.count) return nullptr;
    return std::visit([](const auto& ev) { return &ev.header; }, x.values[idx]);
  }
};

struct PersistentHost {
  enum Phase { inactive, activating, active, starting, processing, stopping };
  std::atomic<Phase> phase{inactive};
  std::atomic<bool> invalidated{false};
  std::thread::id main_tid = std::this_thread::get_id();
  std::atomic<unsigned> op_callbacks{0};
  std::atomic<unsigned> restart{0};
  std::atomic<unsigned> wake{0};
  std::atomic<unsigned> callback{0};
  std::atomic<unsigned> latency_changes{0};
  std::atomic<unsigned> tail_changes{0};
  unsigned serviced = 0;

  // GUI host callback fencing & bounded event queue
  mutable std::mutex gui_mu;
  bool gui_live = false;
  uint64_t active_gui_gen = 0;
  bool gui_can_resize = false;
  bool gui_parent_attached = false;
  uint32_t gui_width = 0;
  uint32_t gui_height = 0;
  uint32_t refused_callbacks_this_destroy = 0;
  std::atomic<uint32_t> refused_callbacks_total{0};
  std::vector<GuiHostEvent> gui_events;

  clap_host_t host{
      CLAP_VERSION_INIT,
      this,
      "hex persistent clap helper",
      "hex",
      "https://invalid.example",
      "persistent-v1",
      extension,
      request_restart,
      request_process,
      request_callback,
  };

  static PersistentHost* self_ptr(const clap_host_t* p) {
    return (p && p->host_data) ? static_cast<PersistentHost*>(p->host_data) : nullptr;
  }
  static bool is_main(const clap_host_t* p) {
    auto* x = self_ptr(p);
    return x && std::this_thread::get_id() == x->main_tid && !audio_thread;
  }
  static bool is_audio(const clap_host_t*) { return audio_thread; }

  static void latency_changed(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p) || x.phase.load() != activating) x.invalidated = true;
    ++x.latency_changes;
  }
  static void tail_changed(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    auto ph = x.phase.load();
    if (!is_audio(p) || (ph != starting && ph != processing && ph != stopping)) {
      x.invalidated = true;
    }
    ++x.tail_changes;
  }
  static uint32_t supported_dialects(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return 0;
    auto& x = *xp;
    if (!is_main(p)) {
      x.invalidated = true;
      return 0;
    }
    return CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_CLAP;
  }
  static void rescan(const clap_host_t* p, uint32_t) {
    if (auto* xp = self_ptr(p)) xp->invalidated = true;
  }
  static void request_restart(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    ++x.restart;
  }
  static void request_process(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    ++x.wake;
  }
  static void request_callback(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    ++x.callback;
  }

  static void gui_resize_hints_changed(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p)) {
      x.invalidated = true;
      ++x.refused_callbacks_total;
      return;
    }
    std::lock_guard<std::mutex> lk(x.gui_mu);
    if (!x.gui_live || x.active_gui_gen == 0) {
      ++x.refused_callbacks_this_destroy;
      ++x.refused_callbacks_total;
      return;
    }
    if (x.gui_events.size() >= MAX_GUI_EVENTS) {
      x.invalidated = true;
      return;
    }
    x.gui_events.push_back(
        GuiHostEvent{GUI_EV_RESIZE_HINTS_CHANGED, x.active_gui_gen, 0, 0, false});
  }

  static bool gui_request_resize(const clap_host_t* p, uint32_t width,
                                 uint32_t height) {
    auto* xp = self_ptr(p);
    if (!xp) return false;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p)) {
      x.invalidated = true;
      ++x.refused_callbacks_total;
      return false;
    }
    std::lock_guard<std::mutex> lk(x.gui_mu);
    if (!x.gui_live || x.active_gui_gen == 0) {
      ++x.refused_callbacks_this_destroy;
      ++x.refused_callbacks_total;
      return false;
    }
    if (!x.gui_can_resize || width < GUI_MIN_DIM || width > GUI_MAX_DIM ||
        height < GUI_MIN_DIM || height > GUI_MAX_DIM) {
      return false;
    }
    if (x.gui_events.size() >= MAX_GUI_EVENTS) {
      x.invalidated = true;
      return false;
    }
    x.gui_width = width;
    x.gui_height = height;
    x.gui_events.push_back(
        GuiHostEvent{GUI_EV_REQUEST_RESIZE, x.active_gui_gen, width, height, false});
    return true;
  }

  static bool gui_request_show(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return false;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p)) {
      x.invalidated = true;
      ++x.refused_callbacks_total;
      return false;
    }
    std::lock_guard<std::mutex> lk(x.gui_mu);
    if (!x.gui_live || x.active_gui_gen == 0) {
      ++x.refused_callbacks_this_destroy;
      ++x.refused_callbacks_total;
      return false;
    }
    if (!x.gui_parent_attached) return false;
    if (x.gui_events.size() >= MAX_GUI_EVENTS) {
      x.invalidated = true;
      return false;
    }
    x.gui_events.push_back(
        GuiHostEvent{GUI_EV_REQUEST_SHOW, x.active_gui_gen, 0, 0, false});
    return true;
  }

  static bool gui_request_hide(const clap_host_t* p) {
    auto* xp = self_ptr(p);
    if (!xp) return false;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p)) {
      x.invalidated = true;
      ++x.refused_callbacks_total;
      return false;
    }
    std::lock_guard<std::mutex> lk(x.gui_mu);
    if (!x.gui_live || x.active_gui_gen == 0) {
      ++x.refused_callbacks_this_destroy;
      ++x.refused_callbacks_total;
      return false;
    }
    if (x.gui_events.size() >= MAX_GUI_EVENTS) {
      x.invalidated = true;
      return false;
    }
    x.gui_events.push_back(
        GuiHostEvent{GUI_EV_REQUEST_HIDE, x.active_gui_gen, 0, 0, false});
    return true;
  }

  static void gui_closed(const clap_host_t* p, bool was_destroyed) {
    auto* xp = self_ptr(p);
    if (!xp) return;
    auto& x = *xp;
    ++x.op_callbacks;
    if (!is_main(p)) {
      x.invalidated = true;
      ++x.refused_callbacks_total;
      return;
    }
    std::lock_guard<std::mutex> lk(x.gui_mu);
    if (!x.gui_live || x.active_gui_gen == 0) {
      ++x.refused_callbacks_this_destroy;
      ++x.refused_callbacks_total;
      return;
    }
    if (x.gui_events.size() >= MAX_GUI_EVENTS) {
      x.invalidated = true;
      return;
    }
    x.gui_events.push_back(
        GuiHostEvent{GUI_EV_CLOSED, x.active_gui_gen, 0, 0, was_destroyed});
  }

  static const void* extension(const clap_host_t*, const char* id) {
    if (!id) return nullptr;
    static const clap_host_thread_check_t tc{is_main, is_audio};
    static const clap_host_note_ports_t np{supported_dialects, rescan};
    static const clap_host_latency_t lat{latency_changed};
    static const clap_host_tail_t tl{tail_changed};
    static const clap_host_gui_t gui_ext{
        gui_resize_hints_changed,
        gui_request_resize,
        gui_request_show,
        gui_request_hide,
        gui_closed,
    };
    if (!std::strcmp(id, CLAP_EXT_THREAD_CHECK)) return &tc;
    if (!std::strcmp(id, CLAP_EXT_NOTE_PORTS)) return &np;
    if (!std::strcmp(id, CLAP_EXT_LATENCY)) return &lat;
    if (!std::strcmp(id, CLAP_EXT_TAIL)) return &tl;
    if (!std::strcmp(id, CLAP_EXT_GUI)) return &gui_ext;
    return nullptr;
  }

  void begin_op() { op_callbacks.store(0); }

  bool is_bounded(std::string& reason) const {
    if (invalidated.load()) {
      reason = "host callback phase or thread violation";
      return false;
    }
    if (op_callbacks.load() > MAX_OP_CALLBACKS) {
      reason = "host callback ceiling exceeded";
      return false;
    }
    if (restart.load() > 0) {
      reason = "plugin requested restart";
      return false;
    }
    return true;
  }

  void service_main(const clap_plugin_t* p) {
    if (!p || !p->on_main_thread) return;
    unsigned n = callback.exchange(0);
    if (n > MAX_OP_CALLBACKS) {
      invalidated = true;
      return;
    }
    for (unsigned i = 0; i < n; ++i) p->on_main_thread(p);
    serviced += n;
  }

  std::vector<std::string> records() const {
    std::vector<std::string> out;
    auto push = [&](const std::string& s) {
      if (out.size() < MAX_LIFECYCLE_LOG) out.push_back(s);
    };
    for (unsigned i = 0; i < std::min(serviced, 32u); ++i) {
      push("request_callback serviced main");
    }
    for (unsigned i = 0; i < std::min(callback.load(), 32u); ++i) {
      push("request_callback during destroy retained");
    }
    for (unsigned i = 0; i < std::min(wake.load(), 32u); ++i) {
      push("request_process");
    }
    if (latency_changes.load() > 0) push("latency_changed main");
    if (tail_changes.load() > 0) push("tail_changed audio");
    return out;
  }
};

// Restores PersistentHost::phase if a plugin callback throws across a
// transitional phase boundary.
struct PhaseGuard {
  std::atomic<PersistentHost::Phase>& phase;
  PersistentHost::Phase rollback;
  bool active = true;

  PhaseGuard(std::atomic<PersistentHost::Phase>& target, PersistentHost::Phase enter,
             PersistentHost::Phase on_unwind)
      : phase(target), rollback(on_unwind) {
    phase.store(enter);
  }
  PhaseGuard(const PhaseGuard&) = delete;
  PhaseGuard& operator=(const PhaseGuard&) = delete;
  void commit(PersistentHost::Phase next) {
    phase.store(next);
    active = false;
  }
  ~PhaseGuard() {
    if (active) phase.store(rollback);
  }
};

struct ParamDesc {
  uint32_t id = 0;
  uint32_t flags = 0;
  double min_value = 0.0;
  double max_value = 0.0;
  double default_value = 0.0;
  std::string name;
};

}  // namespace PersistentHelper
