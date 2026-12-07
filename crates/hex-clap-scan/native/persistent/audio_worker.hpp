#pragma once
// Dedicated single-plugin audio worker thread enforcing CLAP audio-thread
// discipline and bounded output/PCM validation.

#include "host.hpp"
#include "../delay_wire.hpp"
#include <cmath>
#include <condition_variable>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace PersistentHelper {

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
    thread = std::thread([this] { run(); });
    running = true;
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
        PhaseGuard start_phase(job.host->phase, PersistentHost::starting,
                               PersistentHost::active);
        bool started = job.plugin->start_processing(job.plugin);
        start_phase.commit(started ? PersistentHost::processing
                                   : PersistentHost::active);
        if (!started) {
          job.error = "plugin start_processing returned false";
          return;
        }
        job.ok = true;
        return;
      }
      if (job.kind == AudioJob::Stop) {
        PhaseGuard stop_phase(job.host->phase, PersistentHost::stopping,
                              PersistentHost::active);
        job.plugin->stop_processing(job.plugin);
        stop_phase.commit(PersistentHost::active);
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
        job.reported_tail =
            (job.tail_ext && job.tail_ext->get) ? job.tail_ext->get(job.plugin) : 0;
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
          PhaseGuard sleep_stop_phase(job.host->phase, PersistentHost::stopping,
                                      PersistentHost::active);
          job.plugin->stop_processing(job.plugin);
          sleep_stop_phase.commit(PersistentHost::active);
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
    } catch (...) {
      job.error = "plugin threw non-standard exception";
      job.ok = false;
    }
  }
};

}  // namespace PersistentHelper
