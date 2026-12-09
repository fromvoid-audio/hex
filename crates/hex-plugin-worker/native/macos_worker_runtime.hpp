// Runtime support for the ordinary macOS VST3 instance worker:
// Mach real-time deadline policy, diagnostic logging, failure/refusal helpers,
// nonblocking wake pipes, peer-close observation, CFBundle module custody,
// isolated duplex/cancellation channels, and wire response builders.
#pragma once

#import <Foundation/Foundation.h>
#include "macos_bundle.hpp"
#include "macos_instance.hpp"
#include "macos_instance_wire.hpp"
#include "pluginterfaces/base/iplugincompatibility.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <errno.h>
#include <fcntl.h>
#include <limits>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <optional>
#include <os/log.h>
#include <poll.h>
#include <pthread.h>
#include <string>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <thread>
#include <unistd.h>

namespace hex_worker {
namespace wire = hex_instance_wire;
using namespace Steinberg;
using namespace Steinberg::Vst;

// The processing lane alone owns this policy. Standby header reads, editor
// and state control, startup, and teardown run with ordinary scheduling.
class WorkerDeadline {
    thread_time_constraint_policy_data_t policy_{};
    std::chrono::milliseconds idle_{};
    std::chrono::steady_clock::time_point live_until_{};
    bool active_ = false;
public:
    WorkerDeadline(const wire::Config& config, bool enabled) {
        if (!enabled) return;
        const double period_ns = 1e9 * config.maximum / config.rate;
        // Admit all supported low-latency hardware periods (500 us..=12 ms:
        // 44.1/48/88.2/96 kHz at 64/128/256 frames and 44.1/48 kHz at 512
        // frames) while keeping Mach's minimum computation budget within bounds.
        if (period_ns < 500'000.0 || period_ns > 12'000'000.0) return;
        mach_timebase_info_data_t clock{};
        if (mach_timebase_info(&clock) != KERN_SUCCESS || !clock.numer || !clock.denom) return;
        const double ticks_per_ns = static_cast<double>(clock.denom) / clock.numer;
        const double constraint_ns = std::min(period_ns * 0.85, 10'000'000.0);
        const double computation_ns = std::min(period_ns * 0.65, constraint_ns * 0.85);
        if (period_ns * ticks_per_ns > std::numeric_limits<uint32_t>::max() ||
            computation_ns * ticks_per_ns < 1) return;
        const auto ticks = [&](double ns) { return static_cast<uint32_t>(ns * ticks_per_ns); };
        policy_ = {ticks(period_ns), ticks(computation_ns), ticks(constraint_ns), true};
        // Retain deadline priority across transient multi-quantum gaps (up to
        // the 2 + 60 transport concealment bound and 80 ms quiet window) so a
        // brief hiccup never demotes the helper to standard priority mid-stream.
        idle_ = std::chrono::milliseconds(std::max(80, static_cast<int>(std::ceil(62 * period_ns / 1e6))));
    }
    WorkerDeadline(const WorkerDeadline&) = delete;
    WorkerDeadline& operator=(const WorkerDeadline&) = delete;
    ~WorkerDeadline() { leave(); }

    void enter() {
        if (idle_.count() == 0 || active_) return;
        const auto thread = pthread_mach_thread_np(pthread_self());
        active_ = thread_policy_set(thread, THREAD_TIME_CONSTRAINT_POLICY,
            reinterpret_cast<thread_policy_t>(&policy_), THREAD_TIME_CONSTRAINT_POLICY_COUNT) == KERN_SUCCESS;
        if (!active_) idle_ = {};
    }

    void pcm_replied() {
        if (active_) live_until_ = std::chrono::steady_clock::now() + idle_;
    }

    void end_stream() { live_until_ = {}; }

    void before_read(int channel, int wake_fd = -1) {
        if (idle_.count() == 0) return;
        auto now = std::chrono::steady_clock::now();
        if (live_until_ <= now) { leave(); return; }
        enter();
        if (!active_) return;
        while (true) {
            now = std::chrono::steady_clock::now();
            if (live_until_ <= now) { leave(); return; }
            const auto wait = std::chrono::ceil<std::chrono::milliseconds>(live_until_ - now);
            pollfd inputs[2] = {{channel, POLLIN, 0}, {wake_fd, POLLIN, 0}};
            const nfds_t count = wake_fd >= 0 ? 2 : 1;
            const int ready = ::poll(inputs, count, static_cast<int>(wait.count()));
            if (ready > 0 && ((inputs[0].revents & POLLIN) || (wake_fd >= 0 && (inputs[1].revents & POLLIN)))) return;
            if (ready < 0 && errno == EINTR) continue;
            leave();
            return;
        }
    }

    void leave() {
        if (!active_) return;
        thread_standard_policy_data_t standard{};
        const auto thread = pthread_mach_thread_np(pthread_self());
        const auto kr = thread_policy_set(thread, THREAD_STANDARD_POLICY,
            reinterpret_cast<thread_policy_t>(&standard), THREAD_STANDARD_POLICY_COUNT);
        active_ = false;
        if (kr != KERN_SUCCESS) {
            static const auto log = os_log_create("org.portalsurfer.hex.vst3", "deadline");
            os_log_error(log, "vst3 worker deadline leave failed kern_return=%d", static_cast<int>(kr));
            idle_ = {};
            return;
        }
        // Best-effort QoS restore so non-deadline standby and resume wakeups
        // stay off background/efficiency throttling when the OS permits it.
        (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
};

inline void report_message_activity(const wire::Config& config, bool editor_open,
    const hex_instance::HostMessageDiagnostics& trace, uint64_t pcm_blocks, uint64_t nonzero_input_blocks) {
    static const auto log = os_log_create("org.portalsurfer.hex.vst3", "messages");
    const auto count = [](const std::atomic<uint64_t>& value) {
        return static_cast<unsigned long long>(value.load(std::memory_order_relaxed));
    };
    const auto slash = config.root.find_last_of('/');
    const auto* bundle = (slash == std::string::npos) ? config.root.c_str() : (config.root.c_str() + slash + 1);
    os_log(log, "vst3 message diagnostic bundle=%{public}s editor=%{public}s "
        "pcm_blocks=%llu nonzero_input_blocks=%llu messages=%llu binary_attempts=%llu "
        "max_binary_bytes=%u binary_limit=%u binary_writes=%llu binary_oversize=%llu "
        "binary_reads=%llu binary_misses=%llu wrong_thread_reads=%llu",
        bundle, editor_open ? "open" : "closed",
        static_cast<unsigned long long>(pcm_blocks), static_cast<unsigned long long>(nonzero_input_blocks),
        count(trace.messages), count(trace.binary_attempts), trace.max_binary_bytes.load(std::memory_order_relaxed),
        static_cast<unsigned>(hex_instance::HOST_BINARY_BYTES), count(trace.binary_writes), count(trace.binary_oversize),
        count(trace.binary_reads), count(trace.binary_misses), count(trace.wrong_thread_reads));
}

enum Failure : uint32_t {
    Configuration = 1, Admission = 2, ClassFailure = 3, Setup = 4, Presentation = 5, Capture = 6,
    Processing = 7, ProtocolFailure = 8, Cancelled = 9, Teardown = 10, HostControl = 11, Unexpected = 12,
    InstanceOpen = 13, Restore = 14, Quiescence = 15, Resume = 16, SetupState = 17, SetupConfiguration = 18,
    SetupPrecision = 19, SetupTopology = 20, SetupArrangementRefused = 21, SetupArrangementMismatch = 22,
    SetupProcessing = 23, SetupActivation = 24, ControllerInventoryCapacity = 25,
    ControllerInventoryInvalid = 26
};

// Keep the worker exit code in the low byte. The error frame also carries
// the main-lane phase and refusal flags for the exact failed exchange.
constexpr uint32_t runtime_host_failure(uint32_t flags, bool feedback) {
    return 0x80000000u | (feedback ? 0x40000000u : 0u) | ((flags & 0x003FFFFFu) << 8) | HostControl;
}

// Keep existing frame shape and old stage codes. New setup reasons remain
// ordinary refusal codes for an older supervisor.
inline Failure setup_failure(hex_instance::ConfigurationResult result) {
    using Result = hex_instance::ConfigurationResult;
    switch (result) {
        case Result::Prepared: return Setup;
        case Result::InvalidState: return SetupState;
        case Result::InvalidConfiguration: return SetupConfiguration;
        case Result::UnsupportedPrecision: return SetupPrecision;
        case Result::UnsupportedTopology: return SetupTopology;
        case Result::ArrangementRefused: return SetupArrangementRefused;
        case Result::ArrangementMismatch: return SetupArrangementMismatch;
        case Result::SetupRefused: return SetupProcessing;
        case Result::ActivationRefused: return SetupActivation;
    }
    return Setup;
}

inline uint32_t controller_inventory_failure(const hex_instance::Instance& instance, uint32_t fallback) {
    const auto refused = instance.host_refusals();
    if (refused & hex_instance::MetadataCapacity) return ControllerInventoryCapacity;
    if (refused & hex_instance::InvalidMetadata) return ControllerInventoryInvalid;
    return fallback;
}

struct Refusal {}; // Expected local/SDK return-code refusal, never an exception from foreign code.

// Main-lane wait after a published failure: at most `failed_main_wait_ms` per
// call, never dispatching foreign callbacks. Returns true once the peer has
// closed the socket. Unread request bytes stay for the worker; their readiness
// waits on `worker_done_fd` rather than spinning or sleeping blindly.
constexpr int failed_main_wait_ms = 5;
// A live capture still waiting on parameter edits after this long is refused
// as still changing (HXVICR02 reason 2). It stays below the host's smallest
// capture deadline (3 s), so continuous edits never fault the lease.
constexpr auto live_settle_limit = std::chrono::milliseconds(1000);
constexpr uint32_t refusal_still_changing = 2;

struct WakePipe {
    int fds[2] = {-1, -1};
    bool open() {
        if (::pipe(fds) != 0) return false;
        for (int fd : fds) {
            const int flags = ::fcntl(fd, F_GETFL, 0);
            if (::fcntl(fd, F_SETFD, FD_CLOEXEC) < 0 || flags < 0 || ::fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) {
                close();
                return false;
            }
        }
        return true;
    }
    void signal() const {
        if (fds[1] < 0) return;
        const uint8_t b = 1;
        while (::write(fds[1], &b, 1) < 0 && errno == EINTR) {}
    }
    void drain() const {
        if (fds[0] < 0) return;
        uint8_t buf[16];
        for (;;) {
            const ssize_t n = ::read(fds[0], buf, sizeof buf);
            if (n > 0) continue;
            if (n < 0 && errno == EINTR) continue;
            break;
        }
    }
    void close() {
        for (int& fd : fds) {
            if (fd >= 0) { ::close(fd); fd = -1; }
        }
    }
    ~WakePipe() { close(); }
};

// Non-terminal refusal of exactly one capture operation; the epoch continues.
inline bool send_still_changing(int channel, const wire::Config& config,
    uint64_t blocks, uint64_t frames, uint64_t operation) {
    wire::Bytes body; config.stamp(body);
    wire::number(body, blocks, 8); wire::number(body, frames, 8); wire::number(body, operation, 8);
    wire::number(body, refusal_still_changing, 1);
    return wire::send(channel, "HXVICR02", body);
}

inline bool send_state_overflow(int channel, const wire::Config& config,
    uint64_t blocks, uint64_t frames, uint64_t operation, uint32_t observed) {
    wire::Bytes body; config.stamp(body);
    wire::number(body, blocks, 8); wire::number(body, frames, 8); wire::number(body, operation, 8);
    wire::number(body, 1, 1); wire::number(body, observed, 4);
    return wire::send(channel, "HXVICR02", body);
}

// The processing lane owns reads, including EOF. On macOS a concurrent
// MSG_PEEK can consume its wakeup and leave a partial-frame read blocked.
// poll and FIONREAD observe closure without becoming another socket reader.
inline bool peer_closed(int channel) {
    pollfd descriptor{channel, POLLIN, 0};
    const int ready = ::poll(&descriptor, 1, 0);
    if (ready <= 0 || !(descriptor.revents & POLLHUP)) return false;
    int available = 0;
    return ::ioctl(channel, FIONREAD, &available) == 0 && available == 0;
}

// Bounded event wait on peer closure and worker completion. When unread
// request bytes remain on `channel` for the worker thread (POLLIN without
// POLLHUP), wait on `worker_done_fd` with the same bounded timeout so worker
// exit wakes main immediately without spinning or sleeping blindly.
inline bool wait_for_peer_close(int channel, int worker_done_fd) {
    pollfd descriptors[2] = {{channel, POLLIN, 0}, {worker_done_fd, POLLIN, 0}};
    const nfds_t count = worker_done_fd >= 0 ? 2 : 1;
    const int ready = ::poll(descriptors, count, failed_main_wait_ms);
    if (ready == 0) return false;
    if (ready > 0 && (descriptors[0].revents & POLLHUP)) return true;
    if (ready > 0 && count == 2 && (descriptors[1].revents & POLLIN)) return false;
    if (worker_done_fd >= 0) {
        pollfd done_fd{worker_done_fd, POLLIN, 0};
        (void)::poll(&done_fd, 1, failed_main_wait_ms);
    }
    return false;
}

struct Module {
    CFBundleRef bundle = nullptr;
    IPluginFactory* factory = nullptr;
    bool native_attempted = false, loaded = false, entered = false, opened = false;
    bool (*exit)() = nullptr;
    // No destructor foreign calls. Refused instance/module teardown keeps all
    // remaining references until this process has actually retired.
    void open(const wire::Config& request) {
        using namespace hex_bundle;
        if (canonical(request.root) != request.root || request.root.size() > bundle_path_limit)
            throw Refusal{};
        NSString* root = string(request.root);
        const auto info = hex(request.info_hash.data(), request.info_hash.size());
        const auto binary = hex(request.executable_hash.data(), request.executable_hash.size());
        CFURLRef url = CFURLCreateWithFileSystemPath(nullptr, (__bridge CFStringRef)root, kCFURLPOSIXPathStyle, true);
        if (!url) throw Refusal{};
        bundle = CFBundleCreate(nullptr, url); CFRelease(url);
        if (!bundle || executable(bundle, root) != request.executable ||
            digest(member(root, @"Contents/Info.plist"), 65536) != info ||
            digest(member(root, string(request.executable))) != binary)
            throw Refusal{};
        native_attempted = true;
        if (!CFBundleLoadExecutable(bundle)) throw Refusal{};
        loaded = true;
        auto entry = reinterpret_cast<bool(*)(CFBundleRef)>(CFBundleGetFunctionPointerForName(bundle, CFSTR("bundleEntry")));
        exit = reinterpret_cast<bool(*)()>(CFBundleGetFunctionPointerForName(bundle, CFSTR("bundleExit")));
        auto get = reinterpret_cast<IPluginFactory*(*)()>(CFBundleGetFunctionPointerForName(bundle, CFSTR("GetPluginFactory")));
        if (!entry || !exit || !get || !entry(bundle)) throw Refusal{};
        entered = true;
        factory = get();
        if (!factory) throw Refusal{};
        opened = true;
    }
    bool has_class(const wire::Config& request) {
        const auto count = factory->countClasses();
        if (count < 1 || count > 256) return false;
        bool matched = false;
        for (int32 n = 0; n < count; ++n) {
            PClassInfo info{};
            if (factory->getClassInfo(n, &info) != kResultOk || !std::memchr(info.category, 0, sizeof info.category)) return false;
            if (std::memcmp(info.cid, request.cid.data(), 16)) continue;
            // A compatibility service can share this CID. Only a single
            // processor descriptor grants ordinary instance admission.
            if (!std::strcmp(info.category, kPluginCompatibilityClass)) continue;
            if (matched || std::strcmp(info.category, kVstAudioEffectClass)) return false;
            matched = true;
        }
        return matched;
    }
    bool close() {
        if (loaded && !opened) return false; // no successful module-entry/factory contract
        @autoreleasepool {
            if (factory) { factory->release(); factory = nullptr; }
            if (entered) { if (!exit || !exit()) return false; entered = false; }
        }
        if (loaded) {
            CFBundleUnloadExecutable(bundle);
            if (CFBundleIsExecutableLoaded(bundle)) return false;
            loaded = false;
        }
        if (bundle) { CFRelease(bundle); bundle = nullptr; }
        return true;
    }
    static std::string hex(const uint8_t* p, size_t count) { return wire::hex(p, count); }
};

struct IsolatedChannels {
    int audio = -1;
    int control = -1;
};

inline IsolatedChannels isolate_channel() {
    const auto channel = ::dup(STDIN_FILENO);
    if (channel < 0) return {};
    int control = -1;
    int kind = 0; socklen_t size = sizeof kind;
    if (::getsockopt(STDERR_FILENO, SOL_SOCKET, SO_TYPE, &kind, &size) == 0 && kind == SOCK_STREAM) {
        control = ::dup(STDERR_FILENO);
        const int enabled = 1;
        if (control < 0 || ::fcntl(control, F_SETFD, FD_CLOEXEC) < 0 ||
            ::setsockopt(control, SOL_SOCKET, SO_NOSIGPIPE, &enabled, sizeof enabled) != 0) {
            if (control >= 0) ::close(control);
            ::close(channel);
            return {};
        }
    }
    const int quiet = ::open("/dev/null", O_RDWR | O_CLOEXEC);
    const int enabled = 1;
    if (quiet < 0 || ::fcntl(channel, F_SETFD, FD_CLOEXEC) < 0 ||
        ::setsockopt(channel, SOL_SOCKET, SO_NOSIGPIPE, &enabled, sizeof enabled) != 0 ||
        ::dup2(quiet, STDIN_FILENO) < 0 || ::dup2(quiet, STDOUT_FILENO) < 0 || ::dup2(quiet, STDERR_FILENO) < 0) {
        if (quiet >= 0) ::close(quiet);
        if (control >= 0) ::close(control);
        ::close(channel);
        return {};
    }
    ::close(quiet);
    return {channel, control};
}

// Supervised clients provide an independent cancellation socket on stdout.
// Start before any foreign entry: even a hung bundleEntry/unload cannot stop
// this lane from retiring the entire isolated process. It never unloads SDK
// code, signals another PID or touches the Hex callback. EOF/any byte cancels.
class CancellationGuardian {
    int channel = -1;
    std::atomic<bool> complete{false};
    std::thread watch;
public:
    bool start() {
        channel = ::dup(STDOUT_FILENO);
        if (channel < 0) return false;
        int kind = 0; socklen_t size = sizeof kind;
        const int enabled = 1;
        if (::fcntl(channel, F_SETFD, FD_CLOEXEC) < 0 ||
            ::getsockopt(channel, SOL_SOCKET, SO_TYPE, &kind, &size) != 0 || kind != SOCK_STREAM ||
            ::setsockopt(channel, SOL_SOCKET, SO_NOSIGPIPE, &enabled, sizeof enabled) != 0) {
            ::close(channel); channel = -1; return false;
        }
        try {
            watch = std::thread([this] {
                uint8_t byte = 0; ssize_t count = 0;
                do { count = ::read(channel, &byte, 1); } while (count < 0 && errno == EINTR);
                if (!complete.load(std::memory_order_acquire)) std::_Exit(Cancelled);
            });
        } catch (...) { ::close(channel); channel = -1; return false; }
        return true;
    }
    // Reverse direction only. Never stall the AppKit lane or encode a
    // transport key as a cancellation, controller or audio message.
    void send_transport_press() const {
        const uint8_t press = 1;
        if (channel >= 0) (void)::send(channel, &press, 1, MSG_DONTWAIT);
    }
    ~CancellationGuardian() {
        if (channel < 0) return;
        complete.store(true, std::memory_order_release);
        ::shutdown(channel, SHUT_RDWR);
        if (watch.joinable()) watch.join();
        ::close(channel);
    }
};

inline void error(int channel, const wire::Config* config, uint32_t reason) {
    wire::Bytes out; wire::number(out, 1, 2); wire::number(out, config ? 1 : 0, 1);
    if (config) for (auto id : config->binding) wire::number(out, id, 8);
    wire::number(out, reason, 4); wire::send(channel, "HXVIER01", out);
}

inline bool send_retirement(int channel, const wire::Config& config, uint64_t blocks, uint64_t frames,
    uint32_t failure, bool closed, bool unloaded) {
    wire::Bytes terminal; config.stamp(terminal); wire::number(terminal, blocks, 8); wire::number(terminal, frames, 8);
    wire::number(terminal, failure, 4); wire::number(terminal, closed ? 1 : 0, 1); wire::number(terminal, unloaded ? 1 : 0, 1);
    return wire::send(channel, "HXVITR01", terminal);
}

inline wire::Bytes state_payload(const wire::Config& config, const hex_instance::CapturedState& state) {
    wire::Bytes out{'H', 'X', 'V', 'S', 1, static_cast<uint8_t>((state.component ? 1 : 0) | (state.controller ? 2 : 0)), 0, 0};
    out.insert(out.end(), config.cid.begin(), config.cid.end());
    out.insert(out.end(), config.executable_hash.begin(), config.executable_hash.end());
    out.insert(out.end(), config.info_hash.begin(), config.info_hash.end());
    wire::number(out, state.component_bytes, 4); wire::number(out, state.controller_bytes, 4);
    out.insert(out.end(), state.bytes.begin(), state.bytes.begin() + state.component_bytes + state.controller_bytes);
    return out;
}

// Pre-admission facts only. A label that cannot be represented makes this
// optional inventory unavailable without disturbing ordinary stereo playback.
inline wire::Bytes output_bus_inventory(const wire::Config& config, const hex_instance::Instance& instance) {
    wire::Bytes out;
    config.stamp(out);
    out.insert(out.end(), config.cid.begin(), config.cid.end());
    const auto count_at = out.size();
    out.push_back(0);
    const auto count = instance.output_bus_count();
    if (count < 1 || count > hex_instance::max_instrument_outputs) return out;
    for (int32 index = 0; index < count; ++index) {
        BusInfo info{}; bool active = false;
        if (!instance.negotiated_output_bus(index, info, active) || !hex_instance::controller_text(info.name)) {
            out.resize(count_at + 1); return out;
        }
        const auto length = std::find(std::begin(info.name), std::end(info.name), 0) - std::begin(info.name);
        wire::number(out, index, 1);
        wire::number(out, info.channelCount, 1);
        wire::number(out, (active ? 1 : 0) | ((info.flags & BusInfo::kDefaultActive) ? 2 : 0) | (info.busType == kAux ? 4 : 0), 1);
        wire::number(out, length, 1);
        for (auto n = 0; n < length; ++n) wire::number(out, static_cast<uint16>(info.name[n]), 2);
    }
    out[count_at] = static_cast<uint8_t>(count);
    return out;
}

inline wire::Bytes facts_body(const wire::Config& config, uint32 latency, uint32 tail,
    bool presentation_available, hex_instance::NoteExpressionCapabilities expression, const wire::Startup& startup) {
    wire::Bytes out; config.stamp(out); out.insert(out.end(), config.cid.begin(), config.cid.end());
    out.insert(out.end(), config.executable_hash.begin(), config.executable_hash.end());
    out.insert(out.end(), config.info_hash.begin(), config.info_hash.end());
    uint64_t rate = 0; std::memcpy(&rate, &config.rate, 8); wire::number(out, rate, 8);
    wire::number(out, config.maximum, 2); wire::number(out, config.inputs, 1); wire::number(out, config.outputs, 1);
    wire::number(out, latency, 4); wire::number(out, tail, 4); wire::number(out, presentation_available ? 1 : 0, 1);
    wire::number(out, expression.tuning, 2); wire::number(out, expression.brightness, 2); wire::number(out, expression.unreadable, 2);
    startup.acknowledge(out);
    return out;
}

// The SDK defines zero as its sentinel for unknown latency. Only encode it at
// the SDK boundary: the host receipt never reports it as measured frames.
inline std::optional<uint8_t> apply_presentation(hex_instance::Instance& instance,
    bool available, const wire::PresentationPlan& plan) {
    using Result = hex_instance::Instance::PresentationResult;
    if (!plan.known && !available) return 0;
    if (!plan.known && !plan.allow_unknown) return std::nullopt;
    const auto values = plan.known.value_or(wire::Presentation{});
    const auto input = plan.known && plan.known_mode != 4 ? values.input : 0;
    const auto output = plan.known && plan.known_mode != 3 ? values.output : 0;
    const auto result = instance.set_presentation_latency(input, output);
    if (!available && result == Result::Absent) return 0;
    if (available && result == Result::Applied) return plan.known ? plan.known_mode : 2;
    return std::nullopt;
}

inline void presentation_receipt(wire::Bytes& out, uint8_t mode, const wire::PresentationPlan& plan) {
    wire::number(out, mode, 1); wire::number(out, plan.known ? plan.known_mode : 0, 1);
    if (plan.known) { wire::number(out, plan.known->input, 4); wire::number(out, plan.known->output, 4); }
}

inline wire::Bytes ready_body(const wire::Config& config, const hex_instance::CapturedState& state,
    uint32 latency, uint32 tail, uint8_t presentation, const wire::PresentationPlan& plan,
    bool restored, int32 event_channels) {
    wire::Bytes out; config.stamp(out); out.insert(out.end(), config.cid.begin(), config.cid.end());
    uint64_t rate = 0; std::memcpy(&rate, &config.rate, 8); wire::number(out, rate, 8);
    wire::number(out, config.maximum, 2); wire::number(out, config.inputs, 1); wire::number(out, config.outputs, 1);
    wire::number(out, latency, 4); wire::number(out, tail, 4); presentation_receipt(out, presentation, plan);
    wire::number(out, restored ? 1 : 0, 1);
    // State existence is not availability or an application/graph ACK.
    wire::number(out, state.component ? 1 : 0, 1); wire::number(out, event_channels, 1);
    auto payload = state_payload(config, state);
    wire::number(out, payload.size(), 4); out.insert(out.end(), payload.begin(), payload.end());
    return out;
}

} // namespace hex_worker
