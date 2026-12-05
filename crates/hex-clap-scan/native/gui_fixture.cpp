// ORIGINAL controlled CLAP GUI extension fixture for arm64 macOS Seatbelt tests (#2534).
// Implements CLAP_EXT_GUI and interacts with clap_host_gui_t strictly on the main thread.
// No third-party code, no foreign window pointers escaping the helper, never forks.
#include "offline_wire.hpp"
#include <clap/ext/audio-ports.h>
#include <clap/ext/gui.h>
#include <clap/ext/latency.h>
#include <clap/ext/note-ports.h>
#include <clap/ext/params.h>
#include <clap/ext/render.h>
#include <clap/ext/state.h>
#include <clap/ext/tail.h>
#include <clap/ext/thread-check.h>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstring>

#ifndef FIXTURE_MODE
#define FIXTURE_MODE 0
#endif

// Modes:
// 0 = gui-cocoa                  (full valid embedded Cocoa lifecycle, repeated open/close)
// 1 = gui-unsupported-api        (reports is_api_supported = false for Cocoa)
// 2 = gui-bad-size               (reports invalid 0x99999 dimensions and rejects set_size)
// 3 = gui-callback-after-destroy (invokes clap_host_gui_t callbacks after gui->destroy)
// 4 = gui-crash-on-show          (crashes with SIGSEGV during gui->show)
// 5 = gui-host-resize-and-close  (invokes resize_hints_changed, request_resize, closed during show)

using namespace Controlled;

namespace {

constexpr const char* gui_plugin_id = "org.hex.controlled.gui-fixture";
constexpr uint32_t GUI_MIN_DIM = 64;
constexpr uint32_t GUI_MAX_DIM = 8192;
constexpr double GUI_MIN_SCALE = 0.5;
constexpr double GUI_MAX_SCALE = 4.0;

static unsigned entries = 0;
static unsigned instances = 0;
static unsigned gui_instances = 0;

static const char* features[] = {"audio-effect", "stereo", nullptr};

static const clap_plugin_descriptor_t descriptor = {
    CLAP_VERSION_INIT,
    gui_plugin_id,
    "original controlled gui",
    "hex",
    "https://invalid.example",
    nullptr,
    nullptr,
    "fixture-v1",
    "controlled original clap gui fixture",
    features,
};

struct Instance {
  clap_plugin_t plugin;
  const clap_host_t* host;
  bool initialized = false;
  bool active = false;
  bool processing = false;
  bool offline = false;
  double gain = 1.0;

  // GUI state (main thread only)
  bool gui_created = false;
  bool gui_visible = false;
  void* parent_ptr = nullptr;
  double gui_scale = 1.0;
  uint32_t gui_width = 640;
  uint32_t gui_height = 480;
  unsigned gui_open_cycles = 0;
  bool callback_after_destroy_armed = false;

  explicit Instance(const clap_host_t* h) : host(h) {
    plugin = {
        &descriptor,
        this,
        init,
        destroy,
        activate,
        deactivate,
        start,
        stop,
        reset,
        process,
        extension,
        on_main,
    };
    ++instances;
  }

  static Instance& self(const clap_plugin_t* p) {
    return *static_cast<Instance*>(p->plugin_data);
  }

  void thread(bool audio) const {
    auto* t = static_cast<const clap_host_thread_check_t*>(
        host->get_extension(host, CLAP_EXT_THREAD_CHECK));
    check(t && (audio ? t->is_audio_thread(host) : t->is_main_thread(host)),
          "gui fixture thread violation");
  }

  static bool init(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(false);
    std::fputs("gui instance init\n", stderr);
    x.initialized = true;
    return true;
  }

  static void destroy(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(false);
    check(!x.active && !x.processing && !x.gui_created,
          "gui fixture destroyed while active or gui still open");
    std::fputs("gui instance destroy\n", stderr);
    --instances;
    delete &x;
  }

  static bool activate(const clap_plugin_t* p, double rate, uint32_t min_f,
                       uint32_t max_f) {
    auto& x = self(p);
    x.thread(false);
    check(x.initialized && !x.active && x.offline, "gui activate order");
    if (!(rate == 44100.0 || rate == 48000.0) || min_f < 1 || max_f < min_f ||
        max_f > 1024) {
      return false;
    }
    x.active = true;
    return true;
  }

  static void deactivate(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(false);
    check(x.active && !x.processing, "gui deactivate order");
    x.active = false;
  }

  static bool start(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(true);
    check(x.active && !x.processing, "gui start order");
    x.processing = true;
    return true;
  }

  static void stop(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(true);
    check(x.processing, "gui stop order");
    x.processing = false;
  }

  static void reset(const clap_plugin_t* p) { self(p).thread(true); }

  static clap_process_status process(const clap_plugin_t* p,
                                     const clap_process_t* b) {
    auto& x = self(p);
    x.thread(true);
    check(x.processing && b && b->audio_inputs_count == 1 &&
              b->audio_outputs_count == 1 && b->frames_count <= 1024 &&
              b->steady_time >= 0,
          "gui process profile");
    for (uint32_t i = 0; i < b->frames_count; ++i) {
      for (unsigned c = 0; c < 2; ++c) {
        b->audio_outputs[0].data32[c][i] =
            float(double(b->audio_inputs[0].data32[c][i]) * x.gain);
      }
    }
    return CLAP_PROCESS_CONTINUE;
  }

  static void on_main(const clap_plugin_t* p) {
    auto& x = self(p);
    x.thread(false);
    if (FIXTURE_MODE == 3 && x.callback_after_destroy_armed) {
      x.callback_after_destroy_armed = false;
      auto* hg = static_cast<const clap_host_gui_t*>(
          x.host->get_extension(x.host, CLAP_EXT_GUI));
      if (hg && hg->request_resize) {
        (void)hg->request_resize(x.host, 900, 700);
      }
    }
  }

  static const void* extension(const clap_plugin_t*, const char* id);
};

// Audio/note/render/params/state/latency/tail minimal extensions
static uint32_t ports_count(const clap_plugin_t* p, bool) {
  Instance::self(p).thread(false);
  return 1;
}

static bool port_get(const clap_plugin_t* p, uint32_t i, bool input,
                     clap_audio_port_info_t* out) {
  Instance::self(p).thread(false);
  if (i != 0 || !out) return false;
  *out = {};
  out->id = input ? 1 : 2;
  std::snprintf(out->name, sizeof(out->name), "%s", "main");
  out->flags = CLAP_AUDIO_PORT_IS_MAIN;
  out->channel_count = 2;
  out->port_type = CLAP_PORT_STEREO;
  out->in_place_pair = CLAP_INVALID_ID;
  return true;
}

static uint32_t notes_count(const clap_plugin_t*, bool) { return 0; }
static bool note_get(const clap_plugin_t*, uint32_t, bool,
                     clap_note_port_info_t*) {
  return false;
}

static bool render_hard(const clap_plugin_t*) { return false; }
static bool render_set(const clap_plugin_t* p, clap_plugin_render_mode mode) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (x.active || mode != CLAP_RENDER_OFFLINE) return false;
  x.offline = true;
  return true;
}

static uint32_t param_count(const clap_plugin_t*) { return 1; }
static bool param_info(const clap_plugin_t* p, uint32_t i,
                       clap_param_info_t* out) {
  Instance::self(p).thread(false);
  if (i != 0 || !out) return false;
  *out = {};
  out->id = gain_id;
  out->flags = CLAP_PARAM_IS_AUTOMATABLE;
  std::snprintf(out->name, sizeof(out->name), "%s", "gain");
  out->min_value = 0.0;
  out->max_value = 2.0;
  out->default_value = 1.0;
  return true;
}
static bool param_value(const clap_plugin_t* p, clap_id id, double* v) {
  Instance::self(p).thread(false);
  if (id != gain_id || !v) return false;
  *v = Instance::self(p).gain;
  return true;
}
static bool param_value_text(const clap_plugin_t*, clap_id, double, char*,
                             uint32_t) {
  return false;
}
static bool param_text_value(const clap_plugin_t*, clap_id, const char*,
                             double*) {
  return false;
}
static void param_flush(const clap_plugin_t* p, const clap_input_events_t* in,
                        const clap_output_events_t*) {
  auto& x = Instance::self(p);
  x.thread(false);
  check(!x.active && !x.processing, "gui flush overlap");
  for (uint32_t i = 0; i < in->size(in); ++i) {
    auto* h = in->get(in, i);
    check(h && h->type == CLAP_EVENT_PARAM_VALUE &&
              h->size == sizeof(clap_event_param_value_t),
          "gui flush event");
    auto* e = reinterpret_cast<const clap_event_param_value_t*>(h);
    check(e->param_id == gain_id && plain(e->value), "gui flush value");
    x.gain = e->value;
  }
}

static uint32_t latency_get(const clap_plugin_t*) { return 0; }
static uint32_t tail_get(const clap_plugin_t*) { return 0; }

// CLAP_EXT_GUI implementation
static bool gui_is_api_supported(const clap_plugin_t* p, const char* api,
                                 bool is_floating) {
  Instance::self(p).thread(false);
  if (FIXTURE_MODE == 1) return false;
  if (!api || is_floating) return false;
  return std::strcmp(api, CLAP_WINDOW_API_COCOA) == 0;
}

static bool gui_get_preferred_api(const clap_plugin_t* p, const char** api,
                                  bool* is_floating) {
  Instance::self(p).thread(false);
  if (FIXTURE_MODE == 1) return false;
  if (!api || !is_floating) return false;
  *api = CLAP_WINDOW_API_COCOA;
  *is_floating = false;
  return true;
}

static bool gui_create(const clap_plugin_t* p, const char* api,
                       bool is_floating) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (x.gui_created) return false;
  if (!gui_is_api_supported(p, api, is_floating)) return false;
  x.gui_created = true;
  x.gui_visible = false;
  x.parent_ptr = nullptr;
  x.gui_scale = 1.0;
  x.gui_width = 640;
  x.gui_height = 480;
  ++x.gui_open_cycles;
  ++gui_instances;
  std::fprintf(stderr, "gui create cycle=%u\n", x.gui_open_cycles);
  return true;
}

static void gui_destroy(const clap_plugin_t* p) {
  auto& x = Instance::self(p);
  x.thread(false);
  check(x.gui_created, "gui destroy without create");
  x.gui_created = false;
  x.gui_visible = false;
  x.parent_ptr = nullptr;
  --gui_instances;
  std::fputs("gui destroy\n", stderr);
  if (FIXTURE_MODE == 3) {
    // Negative control: attempt host GUI callbacks during and after destroy.
    auto* hg = static_cast<const clap_host_gui_t*>(
        x.host->get_extension(x.host, CLAP_EXT_GUI));
    if (hg) {
      if (hg->request_resize) (void)hg->request_resize(x.host, 800, 600);
      if (hg->closed) hg->closed(x.host, true);
      if (hg->resize_hints_changed) hg->resize_hints_changed(x.host);
    }
    x.callback_after_destroy_armed = true;
    x.host->request_callback(x.host);
  }
}

static bool gui_set_scale(const clap_plugin_t* p, double scale) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created) return false;
  if (!std::isfinite(scale) || scale < GUI_MIN_SCALE || scale > GUI_MAX_SCALE) {
    return false;
  }
  x.gui_scale = scale;
  return true;
}

static bool gui_get_size(const clap_plugin_t* p, uint32_t* width,
                         uint32_t* height) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created || !width || !height) return false;
  if (FIXTURE_MODE == 2) {
    *width = 0;
    *height = 99999;
    return true;
  }
  *width = x.gui_width;
  *height = x.gui_height;
  return true;
}

static bool gui_can_resize(const clap_plugin_t* p) {
  auto& x = Instance::self(p);
  x.thread(false);
  return x.gui_created;
}

static bool gui_get_resize_hints(const clap_plugin_t* p,
                                 clap_gui_resize_hints_t* hints) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created || !hints) return false;
  hints->can_resize_horizontally = true;
  hints->can_resize_vertically = true;
  hints->preserve_aspect_ratio = false;
  hints->aspect_ratio_width = 0;
  hints->aspect_ratio_height = 0;
  return true;
}

static bool gui_adjust_size(const clap_plugin_t* p, uint32_t* width,
                            uint32_t* height) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created || !width || !height) return false;
  if (FIXTURE_MODE == 2) return false;
  if (*width < GUI_MIN_DIM || *width > GUI_MAX_DIM || *height < GUI_MIN_DIM ||
      *height > GUI_MAX_DIM) {
    return false;
  }
  return true;
}

static bool gui_set_size(const clap_plugin_t* p, uint32_t width,
                         uint32_t height) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created) return false;
  if (FIXTURE_MODE == 2) return false;
  if (width < GUI_MIN_DIM || width > GUI_MAX_DIM || height < GUI_MIN_DIM ||
      height > GUI_MAX_DIM) {
    return false;
  }
  x.gui_width = width;
  x.gui_height = height;
  return true;
}

static bool gui_set_parent(const clap_plugin_t* p,
                           const clap_window_t* window) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created || !window || !window->api ||
      std::strcmp(window->api, CLAP_WINDOW_API_COCOA) != 0 || !window->cocoa) {
    return false;
  }
  x.parent_ptr = window->cocoa;
  return true;
}

static bool gui_set_transient(const clap_plugin_t* p, const clap_window_t*) {
  Instance::self(p).thread(false);
  return false;
}

static void gui_suggest_title(const clap_plugin_t* p, const char*) {
  Instance::self(p).thread(false);
}

static bool gui_show(const clap_plugin_t* p) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created || !x.parent_ptr) return false;
  if (FIXTURE_MODE == 4) {
    std::fputs("gui crash-on-show raising SIGSEGV\n", stderr);
    std::fflush(stderr);
    std::raise(SIGSEGV);
  }
  x.gui_visible = true;
  if (FIXTURE_MODE == 5) {
    auto* hg = static_cast<const clap_host_gui_t*>(
        x.host->get_extension(x.host, CLAP_EXT_GUI));
    check(hg != nullptr, "host CLAP_EXT_GUI missing");
    if (hg->resize_hints_changed) hg->resize_hints_changed(x.host);
    if (hg->request_resize && hg->request_resize(x.host, 800, 600)) {
      x.gui_width = 800;
      x.gui_height = 600;
    }
    if (hg->closed) hg->closed(x.host, false);
  }
  return true;
}

static bool gui_hide(const clap_plugin_t* p) {
  auto& x = Instance::self(p);
  x.thread(false);
  if (!x.gui_created) return false;
  x.gui_visible = false;
  return true;
}

static const clap_plugin_audio_ports_t ports_ext = {ports_count, port_get};
static const clap_plugin_note_ports_t notes_ext = {notes_count, note_get};
static const clap_plugin_render_t render_ext = {render_hard, render_set};
static const clap_plugin_params_t params_ext = {
    param_count,      param_info,       param_value,
    param_value_text, param_text_value, param_flush,
};
static const clap_plugin_latency_t latency_ext = {latency_get};
static const clap_plugin_tail_t tail_ext = {tail_get};
static const clap_plugin_gui_t gui_ext = {
    gui_is_api_supported, gui_get_preferred_api, gui_create,
    gui_destroy,          gui_set_scale,         gui_get_size,
    gui_can_resize,       gui_get_resize_hints,  gui_adjust_size,
    gui_set_size,         gui_set_parent,        gui_set_transient,
    gui_suggest_title,    gui_show,              gui_hide,
};

const void* Instance::extension(const clap_plugin_t*, const char* id) {
  if (!std::strcmp(id, CLAP_EXT_AUDIO_PORTS)) return &ports_ext;
  if (!std::strcmp(id, CLAP_EXT_NOTE_PORTS)) return &notes_ext;
  if (!std::strcmp(id, CLAP_EXT_RENDER)) return &render_ext;
  if (!std::strcmp(id, CLAP_EXT_PARAMS)) return &params_ext;
  if (!std::strcmp(id, CLAP_EXT_LATENCY)) return &latency_ext;
  if (!std::strcmp(id, CLAP_EXT_TAIL)) return &tail_ext;
  if (!std::strcmp(id, CLAP_EXT_GUI)) return &gui_ext;
  return nullptr;
}

static bool entry_init(const char*) {
  ++entries;
  std::fputs("entry init\n", stderr);
  return true;
}

static void entry_deinit() {
  check(instances == 0 && gui_instances == 0,
        "live gui instance at entry_deinit");
  --entries;
  std::fputs("entry deinit\n", stderr);
}

static uint32_t factory_count(const clap_plugin_factory_t*) { return 1; }
static const clap_plugin_descriptor_t* factory_get(
    const clap_plugin_factory_t*, uint32_t i) {
  return i == 0 ? &descriptor : nullptr;
}
static const clap_plugin_t* factory_create(const clap_plugin_factory_t*,
                                           const clap_host_t* host,
                                           const char* id) {
  if (!host || std::strcmp(id, gui_plugin_id) != 0) return nullptr;
  return &(new Instance(host))->plugin;
}

static const clap_plugin_factory_t factory = {
    factory_count,
    factory_get,
    factory_create,
};

static const void* get_factory(const char* id) {
  return std::strcmp(id, CLAP_PLUGIN_FACTORY_ID) == 0 ? &factory : nullptr;
}

__attribute__((destructor)) static void unloaded() {
  std::fprintf(stderr,
               "fixture unload entries=%u instances=%u gui_instances=%u\n",
               entries, instances, gui_instances);
}

}  // namespace

extern "C" CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    CLAP_VERSION_INIT,
    entry_init,
    entry_deinit,
    get_factory,
};
