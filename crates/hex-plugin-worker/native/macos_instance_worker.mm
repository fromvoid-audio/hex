// Ordinary one-module/one-instance native worker. ABI/foreign process lifetime
// stays here. It is crash isolation for user-selected code, not a security sandbox.
#import <Foundation/Foundation.h>
#include "macos_worker_audio_lane.hpp"
#include "macos_worker_main_lane.hpp"
#include "macos_worker_runtime.hpp"
#include "macos_worker_state.hpp"
#include <array>
#include <atomic>
#include <cstring>
#include <memory>
#include <mutex>
#include <new>
#include <optional>
#include <thread>
#include <unistd.h>

#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
#include "macos_slice_clock_observation.hpp"
#endif

int main(int argc, char** argv) {
    using namespace hex_worker;
    using namespace Steinberg;
    using namespace Steinberg::Vst;
    // No SDK entry or protocol/guardian is used by the actual waitable-child
    // preflight. The caller must observe normal direct reap before loading code.
    if (argc == 2 && !std::strcmp(argv[1], "--child-custody-probe")) return 0;
    const bool offline = argc == 3 && !std::strcmp(argv[2], "--offline");
    // Explicit source-bound qualification mode. Production launchers do not
    // advertise SDK groups before the grouped recorder is ready.
    const bool editor_groups = argc == 3 && !std::strcmp(argv[2], "--test-grouped-editor");
    const bool supervised = (argc == 2 || offline || editor_groups) && !std::strcmp(argv[1], "--supervised");
    if (argc != 1 && !supervised) return Configuration;
    const auto* prepare_panel = std::getenv("HEX_VST3_PREPARE_PANEL");
    const bool interactive_insert = supervised && !offline && prepare_panel && !std::strcmp(prepare_panel, "1");
    const auto* transport_space = std::getenv("HEX_VST3_TRANSPORT_SPACE");
    const bool reserve_space = supervised && !offline && transport_space && !std::strcmp(transport_space, "1");
    const auto* shm_ring_env = std::getenv("HEX_VST3_SHM_RING");
    const bool use_shm_ring = supervised && shm_ring_env && !std::strcmp(shm_ring_env, "1");
    const auto process_mode = offline ? kOffline : kRealtime;
    // The joining host reserves one paired slot for this native child.
    const auto* deadline_admitted = std::getenv("HEX_VST3_WORKER_DEADLINE_ADMITTED");
    const bool try_worker_deadline = supervised && !offline && deadline_admitted && !std::strcmp(deadline_admitted, "1");
    // Static lifetime keeps cancellation live through main-thread TLS/atexit
    // cleanup registered by subsequently loaded SDK modules, not just main.
    static CancellationGuardian guardian;
    if (supervised && !guardian.start()) return Configuration;
    const auto channels = isolate_channel();
    const int channel = channels.audio;
    const int control_channel = channels.control;
    if (channel < 0) return Configuration;
    struct FdGuard {
        int fd = -1;
        ~FdGuard() { if (fd >= 0) ::close(fd); }
    } control_channel_guard{control_channel};
    CFRunLoopRef main_runloop = CFRunLoopGetCurrent();
    hex_worker::MainRunLoopWakeSource main_wake_source(main_runloop);
    const auto* message_diagnostics = std::getenv("HEX_VST3_MESSAGE_DIAGNOSTICS");
    const bool trace_messages = message_diagnostics && !std::strcmp(message_diagnostics, "1");
    Module module;
    hex_instance::Instance instance;
    hex_instance_shm::ShmRing shm_ring;
    hex_instance::EditorWindow editor(supervised ? ::getppid() : 0);
    if (reserve_space) {
        editor.configure_transport_space(
            true,
            [](void* context) { static_cast<CancellationGuardian*>(context)->send_transport_press(); },
            &guardian);
    }
    if (supervised && !offline) {
        editor.configure_solo_keys(
            [](void* context, hex_instance::EditorShortcut shortcut) {
                static_cast<CancellationGuardian*>(context)->send_shortcut(shortcut);
            },
            &guardian);
    }
    std::optional<wire::Config> config;
    uint32_t failure = Configuration;
    bool accepted = false, normal_stop = false;
    uint64_t blocks = 0, frames = 0;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
    OriginalSliceClockObservation slice_clock; // prepared on the main control lane
#endif
    using CloseResult = hex_instance::Instance::CloseResult;
    auto closing = CloseResult::Refused;
    // SDK startup and teardown may autorelease objects with methods in the
    // bundle. Drain those objects before module close can unmap their code.
    @autoreleasepool {
        // Prevent macOS App Nap and timer coalescing on live LSUIElement
        // audio helpers that have no visible editor window.
        struct LiveActivityGuard {
            id activity = nil;
            explicit LiveActivityGuard(bool enable) {
                if (enable) {
                    activity = [[[NSProcessInfo processInfo]
                        beginActivityWithOptions:(NSActivityUserInitiatedAllowingIdleSystemSleep |
                                                  NSActivityLatencyCritical)
                                          reason:@"hex live vst3 audio processing"] retain];
                }
            }
            LiveActivityGuard(const LiveActivityGuard&) = delete;
            LiveActivityGuard& operator=(const LiveActivityGuard&) = delete;
            ~LiveActivityGuard() {
                if (activity) {
                    [[NSProcessInfo processInfo] endActivity:activity];
                    [activity release];
                    activity = nil;
                }
            }
        } live_activity(supervised && !offline);
        try {
            auto request = wire::configuration(channel);
            config.emplace(request);
            auto restoration = wire::startup(channel, *config);
            if (use_shm_ring && !shm_ring.recv_and_map(channel)) { failure = ProtocolFailure; throw Refusal{}; }
            failure = Admission;
            module.open(*config);
            failure = ClassFailure;
            if (!module.has_class(*config)) throw Refusal{};
            TUID cid{};
            std::memcpy(cid, config->cid.data(), 16);
            failure = InstanceOpen;
            if (!instance.open(module.factory, cid, trace_messages, editor_groups, config->inputs == 0)) throw Refusal{};
            // State synchronization can issue kLatencyChanged even before
            // processing. Fold it into the facts we already validate here.
            instance.observe_latency_restarts();
            if (restoration.restored()) {
                failure = Restore;
                if (!instance.restore_initial_state_on_control(restoration.state)) {
                    failure = controller_inventory_failure(instance, failure);
                    throw Refusal{};
                }
            }
            failure = Setup;
            hex_instance::ProcessingConfiguration setup{};
            setup.sample_rate = config->rate;
            setup.maximum_frames = config->maximum;
            setup.input_channels = config->inputs;
            setup.output_channels = config->outputs;
            setup.input_enabled = config->inputs != 0;
            setup.process_mode = process_mode;
            const auto configured = instance.configure(setup, restoration.report_output_buses, restoration.discrete_aux_limit);
            if (configured != hex_instance::ConfigurationResult::Prepared) {
                failure = setup_failure(configured);
                throw Refusal{};
            }
            // The SDK permits latency changes to become observable only after
            // reactivation. Cover startup notifications before publishing facts.
            if (instance.latency_restart()) {
                if (!instance.reactivate_on_control()) throw Refusal{};
                instance.cover_latency_restart(instance.latency_restart());
            }
            failure = HostControl;
            instance.dispatch_host_callbacks();
            if (instance.host_refusals()) throw Refusal{};
            auto latency = instance.reported_latency_on_control();
            auto tail = instance.reported_tail_on_control();
            auto available = instance.presentation_latency_available_on_control();
            auto expression = instance.note_expression_capabilities_on_control();
            if (!latency || !tail || !available || !expression) throw Refusal{};
            failure = ProtocolFailure;
            if (!wire::send(channel, "HXVIFA05", facts_body(*config, *latency, *tail, *available, *expression, restoration)))
                throw Refusal{};
            if (restoration.report_output_buses && !wire::send(channel, "HXVIOB01", output_bus_inventory(*config, instance)))
                throw Refusal{};
            wire::PresentationPlan supplied;
            if (!wire::presentation(channel, *config, supplied)) throw Refusal{};
            failure = Presentation;
            auto presentation = apply_presentation(instance, *available, supplied);
            if (!presentation) throw Refusal{};
            failure = Capture;
            hex_instance::CapturedState initial_state{};
            if (!instance.capture_initial_state_on_control(initial_state)) {
                failure = controller_inventory_failure(instance, failure);
                throw Refusal{};
            }
            failure = HostControl;
            instance.dispatch_host_callbacks();
            if (instance.host_refusals()) throw Refusal{};
            failure = Presentation;
            if (instance.latency_restart()) {
                if (!instance.reactivate_on_control()) throw Refusal{};
                instance.cover_latency_restart(instance.latency_restart());
                presentation = apply_presentation(instance, *available, supplied);
                if (!presentation || instance.latency_restart() || instance.host_refusals()) throw Refusal{};
            }
            const auto final_latency = instance.reported_latency_on_control();
            const auto final_tail = instance.reported_tail_on_control();
            if (!final_latency || !final_tail || *final_latency != *latency || *final_tail != *tail)
                throw Refusal{}; // caller's plan became stale
            instance.finish_startup_latency_observation_on_control();
            const auto hello = ready_body(*config, initial_state, *latency, *tail, *presentation, supplied,
                restoration.restored(), instance.event_input_channels());

            WorkerState state(channel, control_channel, offline, reserve_space, try_worker_deadline,
                trace_messages, process_mode, main_runloop, main_wake_source.get(), guardian,
                instance, shm_ring, editor, *config, restoration, blocks, frames, normal_stop);
            instance.set_main_wake(main_runloop, main_wake_source.get());
            state.latency = latency;
            state.tail = tail;
            state.observed_latency = latency;
            state.observed_tail = tail;
            state.available = available;
            state.expression = expression;
            state.supplied = supplied;
            state.presentation = presentation;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
            state.slice_clock = &slice_clock;
#endif
            state.discrete_aux_enabled = restoration.discrete_aux_limit.has_value();
            state.discrete_aux_bus_count = state.discrete_aux_enabled ? (instance.output_bus_count() - 1) : 0;
            state.discrete_aux_active_mask = state.discrete_aux_enabled
                ? static_cast<uint8_t>(instance.active_aux_outputs_mask() >> 1) : 0;
            if (state.discrete_aux_enabled && (state.discrete_aux_bus_count < 0 ||
                state.discrete_aux_bus_count > static_cast<int32>(*restoration.discrete_aux_limit)))
                throw Refusal{};
            state.discrete_aux_capacity = static_cast<size_t>(state.discrete_aux_bus_count) * static_cast<size_t>(config->maximum);
            if (state.discrete_aux_capacity) {
                state.discrete_aux_storage.reset(new(std::nothrow) std::array<Sample32, 2>[state.discrete_aux_capacity]{});
                state.discrete_aux_slice_storage.reset(new(std::nothrow) std::array<Sample32, 2>[state.discrete_aux_capacity]{});
                if (!state.discrete_aux_storage || !state.discrete_aux_slice_storage) throw Refusal{};
            }
            state.processing_parameters_storage.reset(new(std::nothrow) hex_instance::ProcessingParameterSnapshot{});
            state.feedback_sequences.reset(new(std::nothrow) FeedbackOrigin[hex_instance::HOST_PARAMETER_COUNT]{});
            state.parameter_page_storage.reset(new(std::nothrow) hex_instance::ControllerParameterPage{});
            if (!state.processing_parameters_storage || !state.feedback_sequences || !state.parameter_page_storage)
                throw Refusal{};
            instance.processing_parameters_on_control(state.processing_parameters());
            if (!state.wake_pipe.open() || !state.boundary_done_pipe.open() || !state.worker_done_pipe.open()) {
                failure = HostControl;
                throw Refusal{};
            }
            auto service_modal = [&] { state.service_modal_editor_request(); };
            hex_instance::ModalEditorRequest modal_editor_request(service_modal);
            if (!modal_editor_request) { failure = HostControl; throw Refusal{}; }
            state.modal_editor_request = &modal_editor_request;

            struct WorkerThreadGuard {
                WorkerState& state;
                int control_channel;
                std::thread worker;
                std::thread control_thread;
                ~WorkerThreadGuard() {
                    if (worker.joinable() || control_thread.joinable()) {
                        state.done.store(true, std::memory_order_release);
                        if (!state.worker_failure.load(std::memory_order_acquire)) {
                            state.worker_failure.store(Unexpected, std::memory_order_release);
                        }
                        {
                            std::lock_guard<std::mutex> lock(state.startup_mutex);
                            state.go = true;
                            state.startup_changed.notify_all();
                        }
                        state.wake_pipe.signal();
                        if (state.channel >= 0) ::shutdown(state.channel, SHUT_RDWR);
                        if (control_channel >= 0) ::shutdown(control_channel, SHUT_RDWR);
                    }
                    if (worker.joinable()) worker.join();
                    if (control_thread.joinable()) control_thread.join();
                }
            };
            WorkerThreadGuard threads{state, control_channel, {}, {}};
            threads.worker = std::thread([&, processing_expression = *expression]() mutable {
                run_audio_lane(state, processing_expression);
            });
            // Ready means the actual worker's fallible setProcessing succeeded,
            // not merely that a control-side configuration was copied.
            while (!state.startup.load(std::memory_order_acquire)) {
                if (peer_closed(channel)) std::_Exit(Cancelled);
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.001, true);
            }
            if (instance.host_refusals()) state.worker_failure.store(HostControl);
            accepted = state.startup.load(std::memory_order_acquire) == 1 && !state.worker_failure.load() &&
                wire::send(channel, "HXVIRD06", hello);
            if (!accepted && !state.worker_failure.load()) state.worker_failure.store(Cancelled);
            { std::lock_guard<std::mutex> lock(state.startup_mutex); state.go = true; state.startup_changed.notify_all(); }
            if (accepted && control_channel >= 0) {
                threads.control_thread = std::thread([&] { state.run_control_lane(); });
            }
            // The audio lane is already released. Overlap main-thread AppKit
            // setup with graph preparation without creating a plug-in view.
            if (accepted && interactive_insert) {
                @autoreleasepool { editor.prepare_panel(); }
            }
            run_main_lane(state);
            threads.worker.join();
            if (control_channel >= 0) ::shutdown(control_channel, SHUT_RDWR);
            if (threads.control_thread.joinable()) threads.control_thread.join();
            failure = state.worker_failure.load() & 0xFF;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
            if (normal_stop && !failure) slice_clock.publish_after_join();
#endif
            if (!failure && (!instance.publish_parameter_feedback(state.parameter_feedback) ||
                !instance.synchronize_parameter_feedback_on_control() || instance.host_refusals()))
                failure = HostControl;
        } catch (const Refusal&) {
            error(channel, config ? &*config : nullptr, failure);
        } catch (...) {
            if (module.native_attempted) {
                error(channel, config ? &*config : nullptr, Unexpected);
                std::_Exit(Unexpected);
            }
            error(channel, config ? &*config : nullptr, failure);
        }
        // A private offline instance has no reusable SDK state or editor.
        // After an exact normal stop, successful SDK processing stop and
        // worker join, exit with the complete PCM prefix. Keep the module and
        // objects mapped through process exit, including the autorelease pool.
        // Processing, stop, and controller failures still take the refusal path.
        if (offline && normal_stop && !failure && config) {
            const bool sent = send_retirement(channel, *config, blocks, frames, 0, true, false);
            ::close(channel);
            std::_Exit(sent ? 0 : ProtocolFailure);
        }
        editor.discard_prepared_panel();
        try { if (editor.close()) closing = instance.close_for_retirement(normal_stop && !failure); } catch (...) {}
        instance.set_main_wake(nullptr, nullptr);
    }
    @autoreleasepool {
        bool unloaded = false;
        try { if (closing == CloseResult::Closed) unloaded = module.close(); } catch (...) {}
        // A successful stop can leave a foreign host reference alive. Keep
        // its host pool and module mapped and let the OS reclaim both on exit.
        const bool process_only = closing == CloseResult::RetainedHost && normal_stop && !failure;
        const bool closed = closing == CloseResult::Closed || process_only;
        if (!closed || (!unloaded && !process_only)) failure = Teardown;
        const bool terminal_sent = config && send_retirement(channel, *config, blocks, frames, failure, closed, unloaded);
        ::close(channel);
        if (process_only) std::_Exit(terminal_sent ? 0 : ProtocolFailure);
        if (module.native_attempted && (closing != CloseResult::Closed || !unloaded)) {
            std::_Exit(static_cast<int>(failure ? failure : ProtocolFailure));
        }
        return failure == 0 && normal_stop && closed && unloaded ? 0 : static_cast<int>(failure ? failure : ProtocolFailure);
    }
}
