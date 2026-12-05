// ORIGINAL bounded persistent isolated CLAP helper for macOS arm64.
// Manages one isolated CLAP plugin instance across its full lifecycle over
// length-delimited binary stdin/stdout frames. No third-party admission or
// realtime callback claims.
#include "offline_wire.hpp"
#include "delay_wire.hpp"
#include "platform_identity.hpp"
#include "macos_runtime.hpp"
#include <clap/ext/audio-ports.h>
#include <clap/ext/note-ports.h>
#include <clap/ext/render.h>
#include <clap/ext/params.h>
#include <clap/ext/state.h>
#include <clap/ext/latency.h>
#include <clap/ext/tail.h>
#include <clap/ext/thread-check.h>
#include <dlfcn.h>
#include <errno.h>
#include <sys/resource.h>
#include <unistd.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <condition_variable>
#include <cstdio>
#include <cstring>
#include <limits>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <variant>
#include <vector>

using namespace Controlled;

namespace {

constexpr size_t MAX_FRAME_PAYLOAD = 256 * 1024;
constexpr uint32_t MAX_BLOCK_FRAMES = 1024;
constexpr uint32_t MAX_BLOCK_EVENTS = 128;
constexpr size_t MAX_STATE_BYTES = 65536;
constexpr uint32_t MAX_PARAMS = 64;
constexpr uint32_t MAX_LATENCY_FRAMES = 4096;
constexpr uint32_t MAX_TAIL_FRAMES = 4096;
constexpr unsigned MAX_OP_CALLBACKS = 128;
constexpr size_t MAX_LIFECYCLE_LOG = 256;

constexpr uint8_t OP_CREATE_INIT = 1;
constexpr uint8_t OP_QUERY_PORTS = 2;
constexpr uint8_t OP_ACTIVATE = 3;
constexpr uint8_t OP_START_PROCESSING = 4;
constexpr uint8_t OP_PROCESS_BLOCK = 5;
constexpr uint8_t OP_STOP_PROCESSING = 6;
constexpr uint8_t OP_DEACTIVATE = 7;
constexpr uint8_t OP_FLUSH_PARAMS = 8;
constexpr uint8_t OP_SAVE_STATE = 9;
constexpr uint8_t OP_LOAD_STATE = 10;
constexpr uint8_t OP_RESET = 11;
constexpr uint8_t OP_DESTROY_UNLOAD = 12;

constexpr uint16_t ERR_PROTOCOL = 1;
constexpr uint16_t ERR_GENERATION = 2;
constexpr uint16_t ERR_PHASE = 3;
constexpr uint16_t ERR_INIT_FAILED = 4;
constexpr uint16_t ERR_BUS_LAYOUT = 5;
constexpr uint16_t ERR_ACTIVATE_FAILED = 6;
constexpr uint16_t ERR_VALIDATION = 7;
constexpr uint16_t ERR_STATE_LOAD_REFUSED = 8;
constexpr uint16_t ERR_STATE_SAVE_FAILED = 9;
constexpr uint16_t ERR_PROCESS_FAULT = 10;
constexpr uint16_t ERR_TEARDOWN_FAULT = 11;

constexpr uint32_t STATUS_SLEEP_SKIPPED = 5;

enum class ReadResult { Ok, Eof, Error };

ReadResult read_exact(int fd, uint8_t* buf, size_t n) {
  size_t off = 0;
  while (off < n) {
    ssize_t got = ::read(fd, buf + off, n - off);
    if (got < 0 && errno == EINTR) continue;
    if (got == 0) return off == 0 ? ReadResult::Eof : ReadResult::Error;
    if (got < 0) return ReadResult::Error;
    off += size_t(got);
  }
  return ReadResult::Ok;
}

bool write_exact(int fd, const uint8_t* buf, size_t n) {
  size_t off = 0;
  while (off < n) {
    ssize_t sent = ::write(fd, buf + off, n - off);
    if (sent < 0 && errno == EINTR) continue;
    if (sent <= 0) return false;
    off += size_t(sent);
  }
  return true;
}

bool send_frame(const std::vector<uint8_t>& payload) {
  if (payload.size() > MAX_FRAME_PAYLOAD) return false;
  uint8_t hdr[12];
  std::memcpy(hdr, "HCLPPR01", 8);
  uint32_t len = uint32_t(payload.size());
  for (unsigned i = 0; i < 4; ++i) hdr[8 + i] = uint8_t(len >> (8 * i));
  return write_exact(STDOUT_FILENO, hdr, sizeof(hdr)) &&
         (payload.empty() || write_exact(STDOUT_FILENO, payload.data(), payload.size()));
}

using PersistentInputEvent =
    std::variant<clap_event_param_value_t, clap_event_midi_t, clap_event_note_t>;

struct PersistentInputEvents {
  std::array<PersistentInputEvent, MAX_BLOCK_EVENTS> values{};
  uint32_t count = 0;
  clap_input_events_t in{this, size, get};

  static uint32_t size(const clap_input_events_t* p) {
    return static_cast<const PersistentInputEvents*>(p->ctx)->count;
  }
  static const clap_event_header_t* get(const clap_input_events_t* p, uint32_t idx) {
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

  static PersistentHost& self(const clap_host_t* p) {
    return *static_cast<PersistentHost*>(p->host_data);
  }
  static bool is_main(const clap_host_t* p) {
    return std::this_thread::get_id() == self(p).main_tid && !audio_thread;
  }
  static bool is_audio(const clap_host_t*) { return audio_thread; }

  static void latency_changed(const clap_host_t* p) {
    auto& x = self(p);
    ++x.op_callbacks;
    if (!is_main(p) || x.phase.load() != activating) x.invalidated = true;
    ++x.latency_changes;
  }
  static void tail_changed(const clap_host_t* p) {
    auto& x = self(p);
    ++x.op_callbacks;
    auto ph = x.phase.load();
    if (!is_audio(p) || (ph != starting && ph != processing && ph != stopping)) {
      x.invalidated = true;
    }
    ++x.tail_changes;
  }
  static uint32_t supported_dialects(const clap_host_t* p) {
    auto& x = self(p);
    if (!is_main(p)) {
      x.invalidated = true;
      return 0;
    }
    return CLAP_NOTE_DIALECT_MIDI;
  }
  static void rescan(const clap_host_t* p, uint32_t) {
    self(p).invalidated = true;
  }
  static void request_restart(const clap_host_t* p) {
    auto& x = self(p);
    ++x.op_callbacks;
    ++x.restart;
  }
  static void request_process(const clap_host_t* p) {
    auto& x = self(p);
    ++x.op_callbacks;
    ++x.wake;
  }
  static void request_callback(const clap_host_t* p) {
    auto& x = self(p);
    ++x.op_callbacks;
    ++x.callback;
  }

  static const void* extension(const clap_host_t*, const char* id) {
    static const clap_host_thread_check_t tc{is_main, is_audio};
    static const clap_host_note_ports_t np{supported_dialects, rescan};
    static const clap_host_latency_t lat{latency_changed};
    static const clap_host_tail_t tl{tail_changed};
    if (!std::strcmp(id, CLAP_EXT_THREAD_CHECK)) return &tc;
    if (!std::strcmp(id, CLAP_EXT_NOTE_PORTS)) return &np;
    if (!std::strcmp(id, CLAP_EXT_LATENCY)) return &lat;
    if (!std::strcmp(id, CLAP_EXT_TAIL)) return &tl;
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

struct ParamDesc {
  uint32_t id = 0;
  uint32_t flags = 0;
  double min_value = 0.0;
  double max_value = 0.0;
  double default_value = 0.0;
  std::string name;
};

struct AudioJob {
  enum Kind { None, Start, Process, Reset, Stop, Quit };
  Kind kind = None;
  const clap_plugin_t* plugin = nullptr;
  PersistentHost* host = nullptr;
  const clap_plugin_tail_t* tail_ext = nullptr;
  uint64_t frame_clock = 0;
  uint32_t frames = 0;
  bool allow_midi_outputs = false;
  uint32_t block_index = 0;
  std::vector<float> in_left;
  std::vector<float> in_right;
  PersistentInputEvents in_events;

  // Results
  bool ok = false;
  std::string error;
  clap_process_status status = CLAP_PROCESS_ERROR;
  bool entered_sleep = false;
  uint32_t reported_tail = 0;
  std::vector<float> out_left;
  std::vector<float> out_right;
  std::vector<OwnedOutput> out_events;
};

struct AudioWorker {
  std::mutex mu;
  std::condition_variable cv_req;
  std::condition_variable cv_done;
  AudioJob* pending = nullptr;
  bool done = false;
  bool running = false;
  std::thread thread;

  void start() {
    if (running) return;
    running = true;
    thread = std::thread([this] { run(); });
  }

  void submit(AudioJob& job) {
    start();
    std::unique_lock<std::mutex> lk(mu);
    pending = &job;
    done = false;
    cv_req.notify_one();
    cv_done.wait(lk, [this] { return done; });
    pending = nullptr;
  }

  void shutdown() {
    if (!running) return;
    AudioJob quit;
    quit.kind = AudioJob::Quit;
    submit(quit);
    if (thread.joinable()) thread.join();
    running = false;
  }

  ~AudioWorker() { shutdown(); }

 private:
  void run() {
    audio_thread = true;
    for (;;) {
      AudioJob* job = nullptr;
      {
        std::unique_lock<std::mutex> lk(mu);
        cv_req.wait(lk, [this] { return pending != nullptr; });
        job = pending;
        pending = nullptr;
      }
      if (job->kind == AudioJob::Quit) {
        std::unique_lock<std::mutex> lk(mu);
        job->ok = true;
        done = true;
        cv_done.notify_one();
        break;
      }
      execute(*job);
      {
        std::unique_lock<std::mutex> lk(mu);
        done = true;
        cv_done.notify_one();
      }
    }
    audio_thread = false;
  }

  static void execute(AudioJob& job) {
    job.ok = false;
    job.error.clear();
    job.entered_sleep = false;
    job.out_events.clear();
    try {
      if (job.kind == AudioJob::Start) {
        job.host->phase.store(PersistentHost::starting);
        bool started = job.plugin->start_processing(job.plugin);
        job.host->phase.store(started ? PersistentHost::processing
                                      : PersistentHost::active);
        if (!started) {
          job.error = "plugin start_processing returned false";
          return;
        }
        job.ok = true;
        return;
      }
      if (job.kind == AudioJob::Stop) {
        job.host->phase.store(PersistentHost::stopping);
        job.plugin->stop_processing(job.plugin);
        job.host->phase.store(PersistentHost::active);
        job.ok = true;
        return;
      }
      if (job.kind == AudioJob::Reset) {
        if (job.plugin->reset) job.plugin->reset(job.plugin);
        job.ok = true;
        return;
      }
      if (job.kind == AudioJob::Process) {
        job.host->phase.store(PersistentHost::processing);
        job.out_left.assign(job.frames, std::numeric_limits<float>::quiet_NaN());
        job.out_right.assign(job.frames, std::numeric_limits<float>::quiet_NaN());
        float* in_ptrs[2] = {job.in_left.data(), job.in_right.data()};
        float* out_ptrs[2] = {job.out_left.data(), job.out_right.data()};
        clap_audio_buffer_t in_buf{in_ptrs, nullptr, 2, 0, 0};
        clap_audio_buffer_t out_buf{out_ptrs, nullptr, 2, 0, 0};
        job.in_events.in.ctx = &job.in_events;

        OutputEvents midi_outputs;
        ClosedOutput closed_outputs;
        if (job.allow_midi_outputs) {
          midi_outputs.begin(job.block_index, job.frames, job.frame_clock);
        }
        const clap_output_events_t* out_ev_ptr =
            job.allow_midi_outputs ? &midi_outputs.out : &closed_outputs.out;

        clap_process_t proc{
            int64_t(job.frame_clock),
            job.frames,
            nullptr,
            &in_buf,
            &out_buf,
            1,
            1,
            &job.in_events.in,
            out_ev_ptr,
        };
        auto status = job.plugin->process(job.plugin, &proc);
        if (job.allow_midi_outputs) midi_outputs.finish();
        job.status = status;

        bool out_rejected = job.allow_midi_outputs ? midi_outputs.rejected.load()
                                                   : closed_outputs.rejected.load();
        if (out_rejected) {
          job.error = "plugin emitted invalid or forbidden output event";
          return;
        }
        if (status < CLAP_PROCESS_CONTINUE || status > CLAP_PROCESS_SLEEP) {
          job.error = "plugin returned CLAP_PROCESS_ERROR or invalid status";
          return;
        }
        for (uint32_t i = 0; i < job.frames; ++i) {
          if (!std::isfinite(job.out_left[i]) || !std::isfinite(job.out_right[i])) {
            job.error = "plugin produced non-finite output PCM";
            return;
          }
        }
        job.reported_tail = job.tail_ext ? job.tail_ext->get(job.plugin) : 0;
        if (job.reported_tail > MAX_TAIL_FRAMES) {
          job.error = "plugin reported unbounded tail";
          return;
        }
        if (status == CLAP_PROCESS_SLEEP) {
          bool quiet = true;
          for (uint32_t i = 0; i < job.frames; ++i) {
            if (job.out_left[i] != 0.0f || job.out_right[i] != 0.0f) {
              quiet = false;
              break;
            }
          }
          if (job.reported_tail != 0 || !quiet) {
            job.error = "plugin returned SLEEP while non-quiet or non-zero tail";
            return;
          }
          job.host->phase.store(PersistentHost::stopping);
          job.plugin->stop_processing(job.plugin);
          job.host->phase.store(PersistentHost::active);
          job.entered_sleep = true;
        }
        if (job.allow_midi_outputs) {
          job.out_events.assign(midi_outputs.values.begin(),
                                midi_outputs.values.begin() + midi_outputs.count);
        }
        job.ok = true;
      }
    } catch (const std::exception& e) {
      job.error = e.what();
      job.ok = false;
    }
  }
};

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

  bool entry_ready = false;
  bool initialized = false;
  bool ports_validated = false;
  bool active = false;
  bool processing = false;
  bool sleeping = false;
  bool faulted = false;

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
  }

  ~Session() {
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
             info.port_type && !std::strcmp(info.port_type, CLAP_PORT_STEREO) &&
             info.in_place_pair == CLAP_INVALID_ID;
    };
    if (!valid_stereo(in_info) || !valid_stereo(out_info)) {
      err = "audio bus is not non-in-place main stereo float";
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
      if (pcount > MAX_PARAMS) {
        err = "parameter count exceeds ceiling";
        return false;
      }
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

void write_error(uint64_t instance_gen, uint64_t op_gen, uint8_t opcode,
                 uint16_t err_code, bool faulted, const std::string& msg,
                 const std::vector<std::string>& lifecycle = {}) {
  Writer w;
  w.u(instance_gen, 8);
  w.u(op_gen, 8);
  w.u(opcode, 1);
  w.u(0, 1);
  w.u(err_code, 2);
  w.u(faulted ? 1 : 0, 1);
  std::string clipped = msg.size() > 500 ? msg.substr(0, 500) : msg;
  w.text(clipped);
  size_t lc = std::min(lifecycle.size(), MAX_LIFECYCLE_LOG);
  w.u(lc, 4);
  for (size_t i = 0; i < lc; ++i) w.text(lifecycle[i]);
  send_frame(w.b);
}

void write_ok(uint64_t instance_gen, uint64_t op_gen, uint8_t opcode,
              const Writer& body) {
  Writer w;
  w.u(instance_gen, 8);
  w.u(op_gen, 8);
  w.u(opcode, 1);
  w.u(1, 1);
  if (!body.b.empty()) w.raw(body.b.data(), body.b.size());
  send_frame(w.b);
}

}  // namespace

int main(int argc, char** argv) {
#if defined(__APPLE__) && defined(__aarch64__)
  if (argc == 2 && !std::strcmp(argv[1], "--runtime-identity")) {
    try {
      std::puts(HexMacRuntime::snapshot().c_str());
      return 0;
    } catch (const std::exception& e) {
      std::fprintf(stderr, "runtime identity: %s\n", e.what());
      return 2;
    }
  }
#endif
  rlimit core{0, 0};
  setrlimit(RLIMIT_CORE, &core);

  if (argc != 2) {
    std::fputs("usage: hex-clap-persistent-helper <instance_gen>\n", stderr);
    return 2;
  }
  uint64_t expected_gen = 0;
  try {
    size_t idx = 0;
    std::string arg(argv[1]);
    expected_gen = std::stoull(arg, &idx, 10);
    if (idx != arg.size() || expected_gen == 0) return 2;
  } catch (...) {
    return 2;
  }

  Session session;
#if defined(__APPLE__) && defined(__aarch64__)
  try {
    session.runtime_before = HexMacRuntime::snapshot();
  } catch (const std::exception& e) {
    std::fprintf(stderr, "initial runtime snapshot failed: %s\n", e.what());
    return 2;
  }
#endif

  uint64_t last_op_gen = 0;
  bool keep_running = true;

  while (keep_running) {
    uint8_t hdr[12];
    ReadResult rr = read_exact(STDIN_FILENO, hdr, sizeof(hdr));
    if (rr == ReadResult::Eof) break;
    if (rr != ReadResult::Ok) return 2;
    if (std::memcmp(hdr, "HCLPPQ01", 8) != 0) return 2;

    uint32_t payload_len = 0;
    for (unsigned i = 0; i < 4; ++i) payload_len |= uint32_t(hdr[8 + i]) << (8 * i);
    if (payload_len < 17 || payload_len > MAX_FRAME_PAYLOAD) return 2;

    std::vector<uint8_t> payload(payload_len);
    if (read_exact(STDIN_FILENO, payload.data(), payload.size()) != ReadResult::Ok) {
      return 2;
    }

    uint64_t req_gen = 0;
    uint64_t op_gen = 0;
    uint8_t opcode = 0;
    try {
      Reader r{payload};
      req_gen = r.u(8);
      op_gen = r.u(8);
      opcode = uint8_t(r.u(1));

      if (req_gen != expected_gen || op_gen <= last_op_gen) {
        write_error(expected_gen, op_gen, opcode, ERR_GENERATION, session.faulted,
                    "stale or mismatched instance/operation generation");
        continue;
      }
      last_op_gen = op_gen;
      session.host.begin_op();

      switch (opcode) {
        case OP_CREATE_INIT: {
          auto path_bytes = r.blob(2048);
          auto id_bytes = r.blob(256);
          check(r.at == payload.size(), "trailing request bytes");
          if (session.module != nullptr || session.initialized) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "instance already created");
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
#if defined(__APPLE__) && defined(__aarch64__)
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
              if (d && d->id && req_id == d->id) {
                chosen = d;
                break;
              }
            }
          }
          if (!chosen || !chosen->id || !chosen->name ||
              chosen->clap_version.major != 1) {
            fail_init("descriptor missing or incompatible API version");
            break;
          }
          session.plugin_id = chosen->id;
          session.plugin_name = chosen->name;
          session.api_version[0] = chosen->clap_version.major;
          session.api_version[1] = chosen->clap_version.minor;
          session.api_version[2] = chosen->clap_version.revision;

          session.plugin = factory->create_plugin(factory, &session.host.host,
                                                  session.plugin_id.c_str());
          auto* p = session.plugin;
          if (!p || !p->desc || !p->desc->id || session.plugin_id != p->desc->id ||
              !p->init || !p->destroy || !p->activate || !p->deactivate ||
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

          if (!session.render || !session.render->has_hard_realtime_requirement ||
              !session.render->set ||
              session.render->has_hard_realtime_requirement(p) ||
              !session.render->set(p, CLAP_RENDER_OFFLINE)) {
            fail_init("offline render mode refused");
            break;
          }
          if (!session.host.is_bounded(bound_err)) {
            fail_init(bound_err);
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
          if (!session.initialized) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "plugin not initialized");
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
          session.host.phase.store(PersistentHost::activating);
          bool activated =
              session.plugin->activate(session.plugin, double(rate), min_f, max_f);
          if (!activated) {
            session.host.phase.store(PersistentHost::inactive);
            write_error(expected_gen, op_gen, opcode, ERR_ACTIVATE_FAILED, false,
                        "plugin->activate returned false");
            break;
          }
          session.host.phase.store(PersistentHost::active);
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
          std::string bound_err;
          if (!job.ok || !session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                        !job.ok ? job.error : bound_err);
            break;
          }
          session.processing = true;
          session.sleeping = false;
          session.log_lifecycle("start audio");
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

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
                  port < 0 || channel < 0 || channel > 15 || key < 0 || key > 127 ||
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
            std::string bound_err;
            if (!wake_job.ok || !session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_PROCESS_FAULT, true,
                          !wake_job.ok ? wake_job.error : bound_err);
              break;
            }
            session.processing = true;
            session.sleeping = false;
            session.log_lifecycle("start wake audio");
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
          uint32_t lat_now = (session.latency && session.latency->get)
                                 ? session.latency->get(session.plugin)
                                 : session.fixed_latency;
          bool lat_ok = (lat_now == session.fixed_latency);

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

        case OP_STOP_PROCESSING: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.active) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "stop_processing requires active instance");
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
          if (!session.active || session.processing) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "deactivate requires active stopped instance");
            break;
          }
          session.plugin->deactivate(session.plugin);
          session.active = false;
          session.sleeping = false;
          session.host.phase.store(PersistentHost::inactive);
          session.log_lifecycle("deactivate main");
          Writer body;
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
          Writer body;
          body.f64(session.read_primary_gain());
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_SAVE_STATE: {
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.active || session.processing ||
              session.faulted) {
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
          Writer body;
          body.u(session.frame_clock, 8);
          body.f64(session.read_primary_gain());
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
          Writer body;
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_DESTROY_UNLOAD: {
          check(r.at == payload.size(), "trailing request bytes");
          std::string tear_err;
          session.teardown_all(tear_err);
          bool unloaded_cleanly = tear_err.empty();
#if defined(__APPLE__) && defined(__aarch64__)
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
          write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, session.faulted,
                      "unknown opcode");
          break;
      }
    } catch (const std::exception& e) {
      write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, session.faulted,
                  e.what());
    }
  }
  return 0;
}
