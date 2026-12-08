// Shared cross-lane coordination state for the macOS VST3 instance worker:
// epoch mailbox, live state capture slot, parameter page/editor request slot,
// completed edit receipt ring, nonblocking wake pipes, and out-of-band control
// socket lane.
#pragma once

#include "macos_editor.hpp"
#include "macos_instance_shm.hpp"
#include "macos_worker_runtime.hpp"
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <limits>
#include <memory>
#include <mutex>
#include <new>
#include <optional>
#include <poll.h>
#include <pthread.h>

#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
#include "macos_slice_clock_observation.hpp"
#endif

namespace hex_worker {

struct FeedbackOrigin {
    uint64 sequence = 0;
    bool editor_input = false;
};

// One serialized epoch mailbox, never a second request reader. The
// processing lane is stopped and waiting at every epoch SDK step.
// Live capture below has its own bounded nonwaiting slot in this
// same worker. Mutex/condition waits live only in the epoch path.
enum EpochStage {
    Idle, FactsRequested, FactsSent, CaptureRequested, CaptureSent,
    FlushRequested, FlushSent, ReactivateRequested, ReactivateSent,
    RestoreRequested, RestoreSent, ResumeRequested, ResumeConfigured,
    Restarted, ResumeSent
};

// Single live capture slot. Main exclusively writes its result
// after Requested/acquire, then Complete/release transfers it back
// to the original processing reader. No SDK wait, extra reader or
// concurrent socket writer is added to the PCM path.
enum LiveCaptureStage {
    LiveIdle, LiveFeedbackPending, LiveRequested, LiveComplete, LiveOverflow, LiveFailed
};

// One main-produced copied page. Processing only publishes/polls
// this request and never waits for the SDK getter or shares a
// controller pointer. This bounded slot is separate from Host.
enum PageStage {
    PageIdle, PageFeedbackPending, PageRequested, PageComplete, PageFailed
};

struct CompletedEdit {
    hex_instance::EditEvent edit{};
    uint64_t first_frame = 0;
};

struct CompletedEditRing {
    enum : size_t { capacity = hex_instance::HOST_EDIT_COUNT * 2 };
    std::array<CompletedEdit, capacity> entries{};
    std::atomic<uint64_t> written{0}, read{0};
    std::mutex drain_mutex;

    size_t size() const {
        const auto r = read.load(std::memory_order_acquire);
        const auto w = written.load(std::memory_order_acquire);
        return w > r ? static_cast<size_t>(w - r) : 0;
    }

    size_t free_slots() const {
        const auto used = size();
        return used >= hex_instance::HOST_EDIT_COUNT ? 0 : hex_instance::HOST_EDIT_COUNT - used;
    }

    bool push(const CompletedEdit& entry) {
        const auto w = written.load(std::memory_order_relaxed);
        const auto r = read.load(std::memory_order_acquire);
        if (w - r >= capacity) return false;
        entries[w % capacity] = entry;
        written.store(w + 1, std::memory_order_release);
        return true;
    }

    size_t drain(std::array<CompletedEdit, hex_instance::HOST_EDIT_COUNT>& out) {
        std::lock_guard<std::mutex> lock(drain_mutex);
        const auto r = read.load(std::memory_order_relaxed);
        const auto w = written.load(std::memory_order_acquire);
        const size_t count = std::min<size_t>(static_cast<size_t>(w - r), out.size());
        for (size_t n = 0; n < count; ++n) out[n] = entries[(r + n) % capacity];
        if (count) read.store(r + count, std::memory_order_release);
        return count;
    }
};

// Signaled CFRunLoopSource0 so cross-lane wakeups immediately return from
// `CFRunLoopRunInMode(..., returnAfterSourceHandled=true)` without polling.
class MainRunLoopWakeSource {
    CFRunLoopRef runloop_ = nullptr;
    CFRunLoopSourceRef source_ = nullptr;
public:
    MainRunLoopWakeSource() = default;
    explicit MainRunLoopWakeSource(CFRunLoopRef runloop) : runloop_(runloop) {
        if (!runloop_) return;
        CFRunLoopSourceContext context{};
        source_ = CFRunLoopSourceCreate(kCFAllocatorDefault, 0, &context);
        if (source_) CFRunLoopAddSource(runloop_, source_, kCFRunLoopDefaultMode);
    }
    MainRunLoopWakeSource(const MainRunLoopWakeSource&) = delete;
    MainRunLoopWakeSource& operator=(const MainRunLoopWakeSource&) = delete;
    ~MainRunLoopWakeSource() {
        if (source_) {
            if (runloop_) CFRunLoopRemoveSource(runloop_, source_, kCFRunLoopDefaultMode);
            CFRunLoopSourceInvalidate(source_);
            CFRelease(source_);
        }
    }
    CFRunLoopSourceRef get() const { return source_; }
    explicit operator bool() const { return source_ != nullptr; }
};

struct WorkerState {
    // External references owned by main() across startup and retirement.
    int channel = -1;
    int control_channel = -1;
    bool offline = false;
    bool reserve_space = false;
    bool try_worker_deadline = false;
    bool trace_messages = false;
    int32 process_mode = kRealtime;
    CFRunLoopRef main_runloop = nullptr;
    CFRunLoopSourceRef main_wake_source = nullptr;
    CancellationGuardian& guardian;
    hex_instance::Instance& instance;
    hex_instance_shm::ShmRing& shm_ring;
    hex_instance::EditorWindow& editor;
    wire::Config& config;
    wire::Startup& restoration;
    uint64_t& blocks;
    uint64_t& frames;
    bool& normal_stop;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
    OriginalSliceClockObservation* slice_clock = nullptr;
#endif

    // Negotiated startup & quiescent facts (owned by the main lane, read on resume).
    std::optional<uint32> latency;
    std::optional<uint32> tail;
    std::optional<uint32> observed_latency;
    std::optional<uint32> observed_tail;
    std::optional<bool> available;
    std::optional<hex_instance::NoteExpressionCapabilities> expression;
    wire::PresentationPlan supplied;
    std::optional<uint8_t> presentation;

    // Discrete auxiliary output bus configuration & preallocated storage.
    bool discrete_aux_enabled = false;
    int32 discrete_aux_bus_count = 0;
    uint8_t discrete_aux_active_mask = 0;
    size_t discrete_aux_capacity = 0;
    std::unique_ptr<std::array<Sample32, 2>[]> discrete_aux_storage;
    std::unique_ptr<std::array<Sample32, 2>[]> discrete_aux_slice_storage;

    // Processing parameter snapshot & feedback buffers.
    std::unique_ptr<hex_instance::ProcessingParameterSnapshot> processing_parameters_storage;
    std::unique_ptr<FeedbackOrigin[]> feedback_sequences;
    hex_instance::ParameterChanges parameter_input;
    hex_instance::ParameterChanges parameter_output;
    hex_instance::ParameterFeedback parameter_feedback;

    // Lifecycle & synchronization primitives.
    std::atomic<uint64_t> diagnostic_pcm_blocks{0};
    std::atomic<uint64_t> diagnostic_nonzero_input_blocks{0};
    std::atomic<bool> done{false};
    std::atomic<uint32_t> worker_failure{0};
    std::atomic<uint32_t> startup{0};
    std::atomic<uint32_t> phase{0};
    std::atomic<bool> worker_retiring{false};
    std::mutex startup_mutex;
    std::condition_variable startup_changed;
    bool go = false;

    // Serialized epoch mailbox fields (protected by startup_mutex).
    EpochStage epoch_stage = Idle;
    uint64_t next_graph = 0;
    uint64_t next_epoch = 0;
    uint64_t capture_operation = 0;
    uint64_t flush_operation = 0;
    uint64_t reactivate_operation = 0;
    uint64_t restore_operation = 0;
    std::optional<wire::Startup> pending_restore;
    hex_instance::ParameterFeedback flushed_values;
    uint8_t flush_disposition = 0;
    bool flush_while_idle = false;
    wire::PresentationPlan next_presentation;

    // Single live capture slot.
    std::mutex live_slot_mutex;
    std::atomic<LiveCaptureStage> live_stage{LiveIdle};
    hex_instance::CapturedState live_state{};
    uint32_t live_overflow = 0;
    uint32_t live_failure = 0;

    // Single controller parameter page / editor request slot.
    std::mutex page_slot_mutex;
    std::atomic<PageStage> page_stage{PageIdle};
    hex_instance::ControllerQuery page_query{};
    std::unique_ptr<hex_instance::ControllerParameterPage> parameter_page_storage;
    hex_instance::EditorState editor_state = hex_instance::EditorState::Closed;
    bool editor_edits_sealed = false;
    bool editor_admission_changed = false;
    uint64_t editor_frontier = 0;
    std::optional<hex_instance::EditorPosition> detached_editor_position;
    uint32_t page_failure = 0;
    std::atomic<bool> pcm_since_main_pump{false};
    hex_instance::ModalEditorRequest* modal_editor_request = nullptr;

    // Edit receipts & nonblocking cross-lane wake pipes.
    CompletedEditRing completed_edits_ring;
    WakePipe wake_pipe;
    WakePipe boundary_done_pipe;
    WakePipe worker_done_pipe;
    std::atomic<bool> boundary_waiter{false};
    std::atomic<uint64_t> blocks_atomic{0};
    wire::LiveBinding live_binding;
    uint64_t audio_edit_query_operation = 0;
    uint64_t audio_page_operation = 0;
    uint64_t audio_live_operation = 0;
    uint64_t control_edit_query_operation = 0;
    uint64_t control_page_operation = 0;
    uint64_t control_live_operation = 0;
    std::atomic<bool> parameter_feedback_pending{false};
    std::atomic<bool> worker_in_poll{false};
    std::atomic<uint64_t> boundary_drain_seq{0};
    std::chrono::steady_clock::time_point live_started = std::chrono::steady_clock::now();

    WorkerState(int audio_fd, int control_fd, bool offline_mode, bool space_reserved,
        bool worker_deadline, bool messages_traced, int32 mode, CFRunLoopRef runloop,
        CFRunLoopSourceRef wake_source, CancellationGuardian& guard, hex_instance::Instance& inst,
        hex_instance_shm::ShmRing& shm, hex_instance::EditorWindow& ed,
        wire::Config& cfg, wire::Startup& rest, uint64_t& blk, uint64_t& frm, bool& stop)
        : channel(audio_fd), control_channel(control_fd), offline(offline_mode),
          reserve_space(space_reserved), try_worker_deadline(worker_deadline),
          trace_messages(messages_traced), process_mode(mode), main_runloop(runloop),
          main_wake_source(wake_source), guardian(guard), instance(inst), shm_ring(shm), editor(ed),
          config(cfg), restoration(rest), blocks(blk), frames(frm), normal_stop(stop),
          live_binding(cfg.binding[2], cfg.binding[3]) {}

    void wake_main() const {
        if (main_wake_source) CFRunLoopSourceSignal(main_wake_source);
        if (main_runloop) CFRunLoopWakeUp(main_runloop);
    }

    void control_failure(uint32_t code) {
        // Share the epoch wait mutex so failure publication cannot
        // lose a wake between its predicate check and actual wait.
        {
            std::lock_guard<std::mutex> lock(startup_mutex);
            uint32_t clear = 0;
            worker_failure.compare_exchange_strong(clear, code);
        }
        startup_changed.notify_all();
        wake_main();
    }

    hex_instance::ProcessingParameterSnapshot& processing_parameters() {
        return *processing_parameters_storage;
    }

    hex_instance::ControllerParameterPage& parameter_page() {
        return *parameter_page_storage;
    }

    bool observe_editor_visibility() {
        if (page_stage.load(std::memory_order_acquire) != PageRequested ||
            page_query.kind != hex_instance::EDITOR_VISIBILITY) return false;
        detached_editor_position.reset();
        editor_state = editor.is_open() ? hex_instance::EditorState::Open : hex_instance::EditorState::Closed;
        page_stage.store(PageComplete, std::memory_order_release);
        return true;
    }

    void service_modal_editor_request() {
        if (observe_editor_visibility()) return;
        const auto stage = page_stage.load(std::memory_order_acquire);
        if ((stage == PageRequested || stage == PageFeedbackPending) &&
            hex_instance::closes_open_editor(page_query.kind) && editor.is_open()) {
            // Leave the request pending. The existing turn owns the
            // detach and its ACK after AppKit and foreign code return.
            hex_instance::ModalEditorRequest::cancel_file_picker(NSApp);
        }
    }

    bool send_edit_receipts(int reply_fd, const wire::Config& reply_config,
        uint64_t reply_blocks, uint64_t reply_frames, const wire::Packet& packet, uint64_t& op_counter) {
        if (op_counter == std::numeric_limits<uint64_t>::max() || packet.capture_operation != op_counter + 1)
            return false;
        if (packet.observe_latency) instance.observe_latency_restarts();
        std::array<CompletedEdit, hex_instance::HOST_EDIT_COUNT> batch{};
        const size_t count = completed_edits_ring.drain(batch);
        const uint64_t stamped_blocks = reply_fd == control_channel
            ? blocks_atomic.load(std::memory_order_acquire) : reply_blocks;
        if (reply_fd == control_channel && (stamped_blocks < packet.request_sequence || !reply_config.maximum ||
            stamped_blocks > std::numeric_limits<uint64_t>::max() / reply_config.maximum)) return false;
        const uint64_t stamped_frames = reply_fd == control_channel
            ? stamped_blocks * static_cast<uint64_t>(reply_config.maximum)
            : reply_frames;
        wire::Bytes body; reply_config.stamp(body);
        wire::number(body, stamped_blocks, 8); wire::number(body, stamped_frames, 8);
        auto pending = instance.pending_parameter_edits();
        const auto ready = instance.ready_parameter_edits();
        if (pending < ready) pending = ready;
        if (pending > hex_instance::HOST_REQUEST_COUNT) pending = hex_instance::HOST_REQUEST_COUNT;
        wire::number(body, packet.capture_operation, 8);
        wire::number(body, pending, 2); wire::number(body, ready, 2); wire::number(body, count, 2);
        for (size_t n = 0; n < count; ++n) {
            const auto& record = batch[n]; const auto& value = record.edit;
            wire::number(body, value.sequence, 8); wire::number(body, value.gesture, 8);
            uint64_t bits = 0; std::memcpy(&bits, &value.normalized, 8); wire::number(body, bits, 8);
            wire::number(body, value.id, 4); wire::number(body, value.kind, 4);
            wire::number(body, record.first_frame, 8);
        }
        if (packet.observe_latency) wire::number(body, instance.latency_restart(), 8);
        if (!wire::send(reply_fd, packet.observe_latency ? "HXVIGE02" : "HXVIGE01", body)) return false;
        op_counter = packet.capture_operation;
        return true;
    }

    bool send_page_reply(int reply_fd, const wire::Config& reply_config,
        uint64_t reply_blocks, uint64_t reply_frames, const wire::Packet& request,
        bool poll, uint64_t& op_counter) {
        std::lock_guard<std::mutex> page_lock(page_slot_mutex);
        auto state = page_stage.load(std::memory_order_acquire);
        if (!poll) {
            if (state != PageIdle || op_counter == std::numeric_limits<uint64_t>::max() ||
                request.capture_operation != op_counter + 1) return false;
            page_query = request.parameter_query;
            op_counter = request.capture_operation;
            const bool visibility = page_query.kind == hex_instance::EDITOR_VISIBILITY;
            const bool needs_feedback = !visibility && parameter_feedback_pending.load(std::memory_order_acquire);
            page_stage.store(needs_feedback ? PageFeedbackPending : PageRequested, std::memory_order_release);
            if (needs_feedback) wake_pipe.signal();
            else wake_main();
            if ((visibility || hex_instance::closes_open_editor(page_query.kind)) && modal_editor_request)
                modal_editor_request->notify();
        } else if (state == PageIdle || request.capture_operation != op_counter ||
                   !(request.parameter_query == page_query)) return false;
        if (state == PageFailed) { control_failure(page_failure); return false; }
        const bool complete = poll && state == PageComplete;
        wire::Bytes body; reply_config.stamp(body);
        wire::number(body, reply_blocks, 8); wire::number(body, reply_frames, 8);
        wire::number(body, op_counter, 8);
        const auto& page = parameter_page();
        if (complete && page_query.kind == hex_instance::SEAL_EDITOR_EDITS) {
            wire::number(body, 5, 1); wire::number(body, editor_edits_sealed ? 1 : 0, 1);
        } else if (complete && page_query.kind == hex_instance::READ_EDITOR_FRONTIER) {
            wire::number(body, 6, 1); wire::number(body, editor_frontier, 8);
        } else if (complete && hex_instance::editor_admission_request(page_query.kind)) {
            wire::number(body, 7, 1); wire::number(body, page_query.kind, 1);
            wire::number(body, page_query.revision, 8);
            wire::number(body, editor_admission_changed ? 1 : 0, 1);
            if (editor_admission_changed && page_query.kind == hex_instance::HOLD_EDITOR_ADMISSION)
                wire::number(body, editor_frontier, 8);
        } else if (complete && hex_instance::editor_request(page_query.kind)) {
            wire::number(body, 4, 1);
            if (detached_editor_position) {
                const bool has_size = detached_editor_position->has_size();
                wire::number(body, has_size ? 5 : 3, 1);
                uint64_t x = 0, y = 0;
                std::memcpy(&x, &detached_editor_position->x, 8);
                std::memcpy(&y, &detached_editor_position->y, 8);
                wire::number(body, x, 8); wire::number(body, y, 8);
                if (has_size) {
                    wire::number(body, detached_editor_position->width, 2);
                    wire::number(body, detached_editor_position->height, 2);
                }
            } else wire::number(body, static_cast<uint8_t>(editor_state), 1);
        } else if (complete) {
            wire::number(body, page.changed ? 2 : (page.conversion ? 3 : 1), 1);
            wire::number(body, page.revision, 8); wire::number(body, page.total, 2);
            if (!page.changed && page.conversion) {
                const auto& value = page.converted;
                wire::number(body, value.id, 4); wire::number(body, value.status, 1);
                uint64_t bits = 0; std::memcpy(&bits, &value.normalized, 8); wire::number(body, bits, 8);
                const auto kind = std::isnan(value.plain) ? 3 : (std::isinf(value.plain) ? (value.plain < 0 ? 1 : 2) : 0);
                wire::number(body, kind, 1);
                const double plain = kind ? 0 : value.plain; std::memcpy(&bits, &plain, 8); wire::number(body, bits, 8);
                wire::number(body, value.formatted ? 1 : 0, 1);
                for (const auto unit : value.display) wire::number(body, static_cast<uint16_t>(unit), 2);
            } else if (!page.changed) {
                wire::number(body, page.first, 2); wire::number(body, page.count, 1);
                const auto number = [&](double value) {
                    uint64_t bits = 0; std::memcpy(&bits, &value, 8); wire::number(body, bits, 8);
                };
                const auto plain = [&](double value) {
                    const auto kind = std::isnan(value) ? 3 : (std::isinf(value) ? (value < 0 ? 1 : 2) : 0);
                    wire::number(body, kind, 1); number(kind ? 0 : value);
                };
                const auto text = [&](const String128& value) {
                    for (const auto unit : value) wire::number(body, static_cast<uint16_t>(unit), 2);
                };
                for (uint16 n = 0; n < page.count; ++n) {
                    const auto& value = page.parameters[n]; const auto& info = value.info;
                    wire::number(body, info.id, 4); wire::number(body, static_cast<uint32>(info.flags), 4);
                    wire::number(body, static_cast<uint32>(info.stepCount), 4); wire::number(body, static_cast<uint32>(info.unitId), 4);
                    number(value.normalized); number(info.defaultNormalizedValue);
                    plain(value.plain); plain(value.default_plain);
                    text(info.title); text(info.shortTitle); text(info.units);
                    wire::number(body, (value.formatted ? 1 : 0) | (value.default_formatted ? 2 : 0), 1);
                    text(value.display); text(value.default_display);
                    wire::number(body, value.editor_sequence, 8);
                }
                for (const auto byte : page.descriptor_signature) wire::number(body, byte, 1);
            }
        } else wire::number(body, 0, 1);
        if (!wire::send(reply_fd, "HXVIMD03", body)) return false;
        if (complete) page_stage.store(PageIdle, std::memory_order_release);
        return true;
    }

    bool handle_live_capture(int reply_fd, const wire::Config& reply_config,
        uint64_t reply_blocks, uint64_t reply_frames, const wire::Packet& packet,
        int received, uint64_t& op_counter) {
        std::lock_guard<std::mutex> live_lock(live_slot_mutex);
        const auto stage = live_stage.load(std::memory_order_acquire);
        if (received == 6) {
            if (stage != LiveIdle || op_counter == std::numeric_limits<uint64_t>::max() ||
                packet.capture_operation != op_counter + 1) {
                control_failure(ProtocolFailure);
                return false;
            }
            op_counter = packet.capture_operation;
            live_started = std::chrono::steady_clock::now();
            const bool needs_feedback = parameter_feedback_pending.load(std::memory_order_acquire) ||
                instance.pending_parameter_edits();
            live_stage.store(needs_feedback ? LiveFeedbackPending : LiveRequested, std::memory_order_release);
            if (needs_feedback) wake_pipe.signal();
            else wake_main();
        } else if (stage == LiveIdle || packet.capture_operation != op_counter) {
            control_failure(ProtocolFailure);
            return false;
        }
        if (received == 7 && stage == LiveFailed) { control_failure(live_failure); return false; }
        if (received == 7 && stage == LiveOverflow) {
            if (!send_state_overflow(reply_fd, reply_config, reply_blocks, reply_frames, op_counter, live_overflow))
                std::_Exit(Cancelled);
            live_stage.store(LiveIdle, std::memory_order_release);
            return true;
        }
        auto pending = LiveFeedbackPending;
        if (received == 7 && stage == LiveFeedbackPending &&
            std::chrono::steady_clock::now() - live_started >= live_settle_limit &&
            live_stage.compare_exchange_strong(pending, LiveIdle, std::memory_order_acq_rel)) {
            if (!send_still_changing(reply_fd, reply_config, reply_blocks, reply_frames, op_counter))
                std::_Exit(Cancelled);
            return true;
        }
        const bool complete = received == 7 && stage == LiveComplete;
        wire::Bytes body; reply_config.stamp(body);
        wire::number(body, reply_blocks, 8); wire::number(body, reply_frames, 8); wire::number(body, op_counter, 8);
        wire::number(body, complete ? 1 : 0, 1);
        const auto payload = complete ? state_payload(reply_config, live_state) : wire::Bytes{};
        wire::number(body, payload.size(), 4); body.insert(body.end(), payload.begin(), payload.end());
        if (!wire::send(reply_fd, "HXVLCA02", body)) std::_Exit(Cancelled);
        if (complete) live_stage.store(LiveIdle, std::memory_order_release);
        return true;
    }

    void run_control_lane() {
        if (!offline) (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
        std::unique_ptr<wire::Packet> control_packet(new(std::nothrow) wire::Packet{});
        if (!control_packet) { control_failure(HostControl); return; }
        wire::Config control_config = config;
        while (!done.load(std::memory_order_acquire)) {
            const auto received = control_packet->read(control_channel, control_config, 0, 0, false, &live_binding);
            control_config.binding[2] = control_packet->request_graph;
            control_config.binding[3] = control_packet->request_epoch;
            if (received == 0) break;
            const bool pending_page_fail = received == 11 && page_stage.load(std::memory_order_acquire) == PageFailed;
            const bool pending_live_fail = received == 7 && live_stage.load(std::memory_order_acquire) == LiveFailed;
            if (worker_failure.load() && !pending_page_fail && !pending_live_fail) {
                error(control_channel, &control_config, worker_failure.load());
                break;
            }
            if (received < 0) {
                control_failure(ProtocolFailure);
                error(control_channel, &control_config, ProtocolFailure);
                break;
            }
            if (received == 10 || received == 11) {
                if (received == 11 && page_stage.load(std::memory_order_acquire) == PageFeedbackPending &&
                    worker_in_poll.load(std::memory_order_acquire)) {
                    wake_pipe.signal();
                }
                if (!send_page_reply(control_channel, control_config, control_packet->request_sequence,
                    control_packet->request_frame, *control_packet, received == 11, control_page_operation)) {
                    const auto code = worker_failure.load() ? worker_failure.load() : ProtocolFailure;
                    control_failure(code);
                    error(control_channel, &control_config, code);
                    break;
                }
                continue;
            }
            if (received == 6 || received == 7) {
                if (received == 7 && live_stage.load(std::memory_order_acquire) == LiveFeedbackPending &&
                    worker_in_poll.load(std::memory_order_acquire)) {
                    wake_pipe.signal();
                }
                if (!handle_live_capture(control_channel, control_config, control_packet->request_sequence,
                    control_packet->request_frame, *control_packet, received, control_live_operation)) {
                    const auto code = worker_failure.load() ? worker_failure.load() : ProtocolFailure;
                    error(control_channel, &control_config, code);
                    break;
                }
                continue;
            }
            if (received == 9) {
                if (instance.ready_parameter_edits() > 0 &&
                    worker_in_poll.load(std::memory_order_acquire)) {
                    const auto before = boundary_drain_seq.load(std::memory_order_acquire);
                    boundary_done_pipe.drain();
                    boundary_waiter.store(true, std::memory_order_seq_cst);
                    wake_pipe.signal();
                    if (completed_edits_ring.size() == 0) {
                        const auto deadline_at =
                            std::chrono::steady_clock::now() + std::chrono::milliseconds(2);
                        while (boundary_drain_seq.load(std::memory_order_seq_cst) == before &&
                               worker_in_poll.load(std::memory_order_seq_cst)) {
                            const auto now = std::chrono::steady_clock::now();
                            if (now >= deadline_at) break;
                            const auto remaining_ms =
                                std::chrono::ceil<std::chrono::milliseconds>(deadline_at - now).count();
                            pollfd ack{boundary_done_pipe.fds[0], POLLIN, 0};
                            const int ready = ::poll(&ack, 1, static_cast<int>(remaining_ms));
                            if (ready > 0 && (ack.revents & POLLIN)) boundary_done_pipe.drain();
                            else if (ready < 0 && errno != EINTR) break;
                        }
                    }
                    boundary_waiter.store(false, std::memory_order_release);
                }
                if (!send_edit_receipts(control_channel, control_config, 0, 0, *control_packet, control_edit_query_operation)) {
                    const auto code = worker_failure.load() ? worker_failure.load() : ProtocolFailure;
                    control_failure(code);
                    error(control_channel, &control_config, code);
                    break;
                }
                continue;
            }
        }
    }
};

} // namespace hex_worker
