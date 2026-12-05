// Ordinary one-module/one-instance native worker. ABI/foreign process lifetime
// stays here. It is crash isolation for user-selected code, not a security sandbox.
#import <Foundation/Foundation.h>
#include "macos_bundle.hpp"
#include "macos_editor.hpp"
#include "macos_instance.hpp"
#include "macos_instance_wire.hpp"
#include "pluginterfaces/base/iplugincompatibility.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <fcntl.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <pthread.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <optional>
#include <os/log.h>
#include <thread>

#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
#include "macos_slice_clock_observation.hpp"
#endif

namespace wire=hex_instance_wire;
using namespace Steinberg;using namespace Steinberg::Vst;
namespace {
// The processing lane alone owns this policy. Standby header reads, editor
// and state control, startup, and teardown run with ordinary scheduling.
class WorkerDeadline {
    thread_time_constraint_policy_data_t policy_{};
    std::chrono::milliseconds idle_{};
    std::chrono::steady_clock::time_point live_until_{};
    bool active_=false;
public:
    WorkerDeadline(const wire::Config& config,bool enabled) {
        if(!enabled) return;
        const double period_ns=1e9*config.maximum/config.rate;
        // Admit all supported low-latency hardware periods (500 us..=12 ms:
        // 44.1/48/88.2/96 kHz at 64/128/256 frames and 44.1/48 kHz at 512
        // frames) while keeping Mach's minimum computation budget within bounds.
        if(period_ns<500'000.0 || period_ns>12'000'000.0) return;
        mach_timebase_info_data_t clock{};
        if(mach_timebase_info(&clock)!=KERN_SUCCESS || !clock.numer || !clock.denom) return;
        const double ticks_per_ns=static_cast<double>(clock.denom)/clock.numer;
        const double constraint_ns=std::min(period_ns*0.85,10'000'000.0);
        const double computation_ns=std::min(period_ns*0.65,constraint_ns*0.85);
        if(period_ns*ticks_per_ns>std::numeric_limits<uint32_t>::max() ||
            computation_ns*ticks_per_ns<1) return;
        const auto ticks=[&](double ns) { return static_cast<uint32_t>(ns*ticks_per_ns); };
        policy_={ticks(period_ns),ticks(computation_ns),ticks(constraint_ns),true};
        // Retain deadline priority across transient multi-quantum gaps (up to
        // the twelve-quantum concealment bound and 80 ms quiet window) so a brief
        // hiccup never demotes the helper to standard priority mid-stream.
        idle_=std::chrono::milliseconds(std::max(80,static_cast<int>(std::ceil(14*period_ns/1e6))));
    }
    WorkerDeadline(const WorkerDeadline&)=delete;
    WorkerDeadline& operator=(const WorkerDeadline&)=delete;
    ~WorkerDeadline() { leave(); }

    void enter() {
        if(idle_.count()==0 || active_) return;
        const auto thread=pthread_mach_thread_np(pthread_self());
        active_=thread_policy_set(thread,THREAD_TIME_CONSTRAINT_POLICY,
            reinterpret_cast<thread_policy_t>(&policy_),THREAD_TIME_CONSTRAINT_POLICY_COUNT)==KERN_SUCCESS;
        if(!active_) idle_={};
    }

    void pcm_replied() {
        if(active_) live_until_=std::chrono::steady_clock::now()+idle_;
    }

    void end_stream() { live_until_={}; }

    void before_read(int channel,int wake_fd=-1) {
        if(idle_.count()==0) return;
        auto now=std::chrono::steady_clock::now();
        if(live_until_<=now) { leave(); return; }
        enter();
        if(!active_) return;
        while(true) {
            now=std::chrono::steady_clock::now();
            if(live_until_<=now) { leave(); return; }
            const auto wait=std::chrono::ceil<std::chrono::milliseconds>(live_until_-now);
            pollfd inputs[2]={{channel,POLLIN,0},{wake_fd,POLLIN,0}};
            const nfds_t count=wake_fd>=0?2:1;
            const int ready=::poll(inputs,count,static_cast<int>(wait.count()));
            if(ready>0 && ((inputs[0].revents&POLLIN) || (wake_fd>=0 && (inputs[1].revents&POLLIN)))) return;
            if(ready<0 && errno==EINTR) continue;
            leave();
            return;
        }
    }

    void leave() {
        if(!active_) return;
        thread_standard_policy_data_t standard{};
        const auto thread=pthread_mach_thread_np(pthread_self());
        const auto kr=thread_policy_set(thread,THREAD_STANDARD_POLICY,
            reinterpret_cast<thread_policy_t>(&standard),THREAD_STANDARD_POLICY_COUNT);
        active_=false;
        if(kr!=KERN_SUCCESS) {
            static const auto log=os_log_create("org.portalsurfer.hex.vst3","deadline");
            os_log_error(log,"vst3 worker deadline leave failed kern_return=%d",static_cast<int>(kr));
            idle_={};
            return;
        }
        // Best-effort QoS restore so non-deadline standby and resume wakeups
        // stay off background/efficiency throttling when the OS permits it.
        (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED,0);
    }
};

void report_message_activity(const wire::Config& config,bool editor_open,
    const hex_instance::HostMessageDiagnostics& trace,uint64_t pcm_blocks,uint64_t nonzero_input_blocks) {
    static const auto log=os_log_create("org.portalsurfer.hex.vst3","messages");
    const auto count=[](const std::atomic<uint64_t>& value) {
        return static_cast<unsigned long long>(value.load(std::memory_order_relaxed));
    };
    const auto slash=config.root.find_last_of('/');
    const auto* bundle=(slash==std::string::npos)?config.root.c_str():(config.root.c_str()+slash+1);
    os_log(log,"vst3 message diagnostic bundle=%{public}s editor=%{public}s "
        "pcm_blocks=%llu nonzero_input_blocks=%llu messages=%llu binary_attempts=%llu "
        "max_binary_bytes=%u binary_limit=%u binary_writes=%llu binary_oversize=%llu "
        "binary_reads=%llu binary_misses=%llu wrong_thread_reads=%llu",
        bundle,editor_open?"open":"closed",
        static_cast<unsigned long long>(pcm_blocks),static_cast<unsigned long long>(nonzero_input_blocks),
        count(trace.messages),count(trace.binary_attempts),trace.max_binary_bytes.load(std::memory_order_relaxed),
        static_cast<unsigned>(hex_instance::HOST_BINARY_BYTES),count(trace.binary_writes),count(trace.binary_oversize),
        count(trace.binary_reads),count(trace.binary_misses),count(trace.wrong_thread_reads));
}

enum Failure : uint32_t { Configuration=1,Admission=2,ClassFailure=3,Setup=4,Presentation=5,Capture=6,
    Processing=7,ProtocolFailure=8,Cancelled=9,Teardown=10,HostControl=11,Unexpected=12,InstanceOpen=13,Restore=14,
    Quiescence=15,Resume=16,SetupState=17,SetupConfiguration=18,SetupPrecision=19,
    SetupTopology=20,SetupArrangementRefused=21,SetupArrangementMismatch=22,
    SetupProcessing=23,SetupActivation=24,ControllerInventoryCapacity=25,
    ControllerInventoryInvalid=26 };
// Keep the worker exit code in the low byte. The error frame also carries
// the main-lane phase and refusal flags for the exact failed exchange.
constexpr uint32_t runtime_host_failure(uint32_t flags,bool feedback) {
    return 0x80000000u | (feedback?0x40000000u:0u) | ((flags&0x003FFFFFu)<<8) | HostControl;
}
// Keep existing frame shape and old stage codes. New setup reasons remain
// ordinary refusal codes for an older supervisor.
Failure setup_failure(hex_instance::ConfigurationResult result) {
    using Result=hex_instance::ConfigurationResult;
    switch(result) {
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
uint32_t controller_inventory_failure(const hex_instance::Instance& instance,uint32_t fallback) {
    const auto refused=instance.host_refusals();
    if(refused&hex_instance::MetadataCapacity) return ControllerInventoryCapacity;
    if(refused&hex_instance::InvalidMetadata) return ControllerInventoryInvalid;
    return fallback;
}
struct Refusal {}; // Expected local/SDK return-code refusal, never an exception from foreign code.
// Main-lane wait after a published failure: at most `milliseconds` per call,
// never dispatching foreign callbacks. Returns true once the peer has closed
// the socket. Unread request bytes stay for the worker; their readiness
// sleeps rather than turning the wait into a spin.
constexpr int failed_main_wait_ms=5;
// A live capture still waiting on parameter edits after this long is refused
// as still changing (HXVICR02 reason 2). It stays below the host's smallest
// capture deadline (3 s), so continuous edits never fault the lease.
constexpr auto live_settle_limit=std::chrono::milliseconds(1000);
constexpr uint32_t refusal_still_changing=2;
// Non-terminal refusal of exactly one capture operation; the epoch continues.
bool send_still_changing(int channel,const wire::Config& config,uint64_t blocks,uint64_t frames,uint64_t operation) {
    wire::Bytes body;config.stamp(body);
    wire::number(body,blocks,8);wire::number(body,frames,8);wire::number(body,operation,8);
    wire::number(body,refusal_still_changing,1);
    return wire::send(channel,"HXVICR02",body);
}
bool send_state_overflow(int channel,const wire::Config& config,uint64_t blocks,uint64_t frames,uint64_t operation,uint32_t observed) {
    wire::Bytes body;config.stamp(body);
    wire::number(body,blocks,8);wire::number(body,frames,8);wire::number(body,operation,8);
    wire::number(body,1,1);wire::number(body,observed,4);
    return wire::send(channel,"HXVICR02",body);
}
// The processing lane owns reads, including EOF. On macOS a concurrent
// MSG_PEEK can consume its wakeup and leave a partial-frame read blocked.
// poll and FIONREAD observe closure without becoming another socket reader.
bool peer_closed(int channel) {
    pollfd descriptor{channel,POLLIN,0};
    const int ready=::poll(&descriptor,1,0);
    if(ready<=0 || !(descriptor.revents&POLLHUP)) return false;
    int available=0;
    return ::ioctl(channel,FIONREAD,&available)==0 && available==0;
}
bool wait_for_peer_close(int channel) {
    pollfd descriptor{channel,POLLIN,0};
    const int ready=::poll(&descriptor,1,failed_main_wait_ms);
    if(ready==0) return false;
    if(ready>0 && (descriptor.revents&POLLHUP)) return true;
    std::this_thread::sleep_for(std::chrono::milliseconds(failed_main_wait_ms));
    return false;
}
struct Module {
    CFBundleRef bundle=nullptr;IPluginFactory* factory=nullptr;
    bool native_attempted=false,loaded=false,entered=false,opened=false;bool (*exit)()=nullptr;
    // No destructor foreign calls. Refused instance/module teardown keeps all
    // remaining references until this process has actually retired.
    void open(const wire::Config& request) {
        using namespace hex_bundle;
        if(canonical(request.root)!=request.root || request.root.size()>bundle_path_limit)
            throw Refusal{};
        NSString* root=string(request.root);
        const auto info=hex(request.info_hash.data(),request.info_hash.size());
        const auto binary=hex(request.executable_hash.data(),request.executable_hash.size());
        CFURLRef url=CFURLCreateWithFileSystemPath(nullptr,(__bridge CFStringRef)root,kCFURLPOSIXPathStyle,true);
        if(!url) throw Refusal{};
        bundle=CFBundleCreate(nullptr,url);CFRelease(url);
        if(!bundle || executable(bundle,root)!=request.executable ||
            digest(member(root,@"Contents/Info.plist"),65536)!=info ||
            digest(member(root,string(request.executable)))!=binary)
            throw Refusal{};
        native_attempted=true;
        if(!CFBundleLoadExecutable(bundle)) throw Refusal{};loaded=true;
        auto entry=reinterpret_cast<bool(*)(CFBundleRef)>(CFBundleGetFunctionPointerForName(bundle,CFSTR("bundleEntry")));
        exit=reinterpret_cast<bool(*)()>(CFBundleGetFunctionPointerForName(bundle,CFSTR("bundleExit")));
        auto get=reinterpret_cast<IPluginFactory*(*)()>(CFBundleGetFunctionPointerForName(bundle,CFSTR("GetPluginFactory")));
        if(!entry || !exit || !get || !entry(bundle)) throw Refusal{};
        entered=true;factory=get();if(!factory) throw Refusal{};opened=true;
    }
    bool has_class(const wire::Config& request) {
        const auto count=factory->countClasses();if(count<1 || count>256) return false;
        bool matched=false;
        for(int32 n=0;n<count;++n) {
            PClassInfo info{};
            if(factory->getClassInfo(n,&info)!=kResultOk || !std::memchr(info.category,0,sizeof info.category)) return false;
            if(std::memcmp(info.cid,request.cid.data(),16)) continue;
            // A compatibility service can share this CID. Only a single
            // processor descriptor grants ordinary instance admission.
            if(!std::strcmp(info.category,kPluginCompatibilityClass)) continue;
            if(matched || std::strcmp(info.category,kVstAudioEffectClass)) return false;
            matched=true;
        }
        return matched;
    }
    bool close() {
        if(loaded && !opened) return false; // no successful module-entry/factory contract
        @autoreleasepool {
            if(factory) { factory->release();factory=nullptr; }
            if(entered) { if(!exit || !exit()) return false;entered=false; }
        }
        if(loaded) { CFBundleUnloadExecutable(bundle);if(CFBundleIsExecutableLoaded(bundle)) return false;loaded=false; }
        if(bundle) { CFRelease(bundle);bundle=nullptr; }
        return true;
    }
    static std::string hex(const uint8_t* p,size_t count) { return wire::hex(p,count); }
};
struct IsolatedChannels {
    int audio=-1;
    int control=-1;
};
IsolatedChannels isolate_channel() {
    const auto channel=::dup(STDIN_FILENO);if(channel<0) return {};
    int control=-1;
    int kind=0;socklen_t size=sizeof kind;
    if(::getsockopt(STDERR_FILENO,SOL_SOCKET,SO_TYPE,&kind,&size)==0 && kind==SOCK_STREAM) {
        control=::dup(STDERR_FILENO);
        const int enabled=1;
        if(control<0 || ::fcntl(control,F_SETFD,FD_CLOEXEC)<0 ||
            ::setsockopt(control,SOL_SOCKET,SO_NOSIGPIPE,&enabled,sizeof enabled)!=0) {
            if(control>=0) ::close(control);
            ::close(channel);
            return {};
        }
    }
    const int quiet=::open("/dev/null",O_RDWR|O_CLOEXEC);
    const int enabled=1;
    if(quiet<0 || ::fcntl(channel,F_SETFD,FD_CLOEXEC)<0 ||
        ::setsockopt(channel,SOL_SOCKET,SO_NOSIGPIPE,&enabled,sizeof enabled)!=0 ||
        ::dup2(quiet,STDIN_FILENO)<0 || ::dup2(quiet,STDOUT_FILENO)<0 || ::dup2(quiet,STDERR_FILENO)<0) {
        if(quiet>=0) ::close(quiet);
        if(control>=0) ::close(control);
        ::close(channel);
        return {};
    }
    ::close(quiet);return {channel,control};
}
// Supervised clients provide an independent cancellation socket on stdout.
// Start before any foreign entry: even a hung bundleEntry/unload cannot stop
// this lane from retiring the entire isolated process. It never unloads SDK
// code, signals another PID or touches the Hex callback. EOF/any byte cancels.
class CancellationGuardian {
    int channel=-1;
    std::atomic<bool> complete{false};
    std::thread watch;
public:
    bool start() {
        channel=::dup(STDOUT_FILENO);if(channel<0) return false;
        int kind=0;socklen_t size=sizeof kind;
        const int enabled=1;
        if(::fcntl(channel,F_SETFD,FD_CLOEXEC)<0 ||
            ::getsockopt(channel,SOL_SOCKET,SO_TYPE,&kind,&size)!=0 || kind!=SOCK_STREAM ||
            ::setsockopt(channel,SOL_SOCKET,SO_NOSIGPIPE,&enabled,sizeof enabled)!=0) {
            ::close(channel);channel=-1;return false;
        }
        try {
            watch=std::thread([this] {
                uint8_t byte=0;ssize_t count=0;
                do { count=::read(channel,&byte,1); } while(count<0 && errno==EINTR);
                if(!complete.load(std::memory_order_acquire)) std::_Exit(Cancelled);
            });
        } catch(...) { ::close(channel);channel=-1;return false; }
        return true;
    }
    // Reverse direction only. Never stall the AppKit lane or encode a
    // transport key as a cancellation, controller or audio message.
    void send_transport_press() const {
        const uint8_t press=1;
        if(channel>=0) (void)::send(channel,&press,1,MSG_DONTWAIT);
    }
    ~CancellationGuardian() {
        if(channel<0) return;
        complete.store(true,std::memory_order_release);
        ::shutdown(channel,SHUT_RDWR);
        if(watch.joinable()) watch.join();
        ::close(channel);
    }
};
void error(int channel,const wire::Config* config,uint32_t reason) {
    wire::Bytes out;wire::number(out,1,2);wire::number(out,config?1:0,1);
    if(config) for(auto id:config->binding) wire::number(out,id,8);
    wire::number(out,reason,4);wire::send(channel,"HXVIER01",out);
}
bool send_retirement(int channel,const wire::Config& config,uint64_t blocks,uint64_t frames,
    uint32_t failure,bool closed,bool unloaded) {
    wire::Bytes terminal;config.stamp(terminal);wire::number(terminal,blocks,8);wire::number(terminal,frames,8);
    wire::number(terminal,failure,4);wire::number(terminal,closed?1:0,1);wire::number(terminal,unloaded?1:0,1);
    return wire::send(channel,"HXVITR01",terminal);
}
wire::Bytes state_payload(const wire::Config& config,const hex_instance::CapturedState& state) {
    wire::Bytes out{'H','X','V','S',1,static_cast<uint8_t>((state.component?1:0)|(state.controller?2:0)),0,0};
    out.insert(out.end(),config.cid.begin(),config.cid.end());
    out.insert(out.end(),config.executable_hash.begin(),config.executable_hash.end());
    out.insert(out.end(),config.info_hash.begin(),config.info_hash.end());
    wire::number(out,state.component_bytes,4);wire::number(out,state.controller_bytes,4);
    out.insert(out.end(),state.bytes.begin(),state.bytes.begin()+state.component_bytes+state.controller_bytes);return out;
}
// Pre-admission facts only. A label that cannot be represented makes this
// optional inventory unavailable without disturbing ordinary stereo playback.
wire::Bytes output_bus_inventory(const wire::Config& config,const hex_instance::Instance& instance) {
    wire::Bytes out;
    config.stamp(out);
    out.insert(out.end(),config.cid.begin(),config.cid.end());
    const auto count_at=out.size();
    out.push_back(0);
    const auto count=instance.output_bus_count();
    if(count<1 || count>hex_instance::max_instrument_outputs) return out;
    for(int32 index=0;index<count;++index) {
        BusInfo info{}; bool active=false;
        if(!instance.negotiated_output_bus(index,info,active) || !hex_instance::controller_text(info.name)) {
            out.resize(count_at+1); return out;
        }
        const auto length=std::find(std::begin(info.name),std::end(info.name),0)-std::begin(info.name);
        wire::number(out,index,1);
        wire::number(out,info.channelCount,1);
        wire::number(out,(active?1:0)|((info.flags&BusInfo::kDefaultActive)?2:0)|(info.busType==kAux?4:0),1);
        wire::number(out,length,1);
        for(auto n=0;n<length;++n) wire::number(out,static_cast<uint16>(info.name[n]),2);
    }
    out[count_at]=static_cast<uint8_t>(count);
    return out;
}
wire::Bytes facts_body(const wire::Config& config,uint32 latency,uint32 tail,bool presentation_available,hex_instance::NoteExpressionCapabilities expression,const wire::Startup& startup) {
    wire::Bytes out;config.stamp(out);out.insert(out.end(),config.cid.begin(),config.cid.end());
    out.insert(out.end(),config.executable_hash.begin(),config.executable_hash.end());
    out.insert(out.end(),config.info_hash.begin(),config.info_hash.end());
    uint64_t rate=0;std::memcpy(&rate,&config.rate,8);wire::number(out,rate,8);
    wire::number(out,config.maximum,2);wire::number(out,config.inputs,1);wire::number(out,config.outputs,1);
    wire::number(out,latency,4);wire::number(out,tail,4);wire::number(out,presentation_available?1:0,1);
    wire::number(out,expression.tuning,2);wire::number(out,expression.brightness,2);wire::number(out,expression.unreadable,2);
    startup.acknowledge(out);return out;
}
// The SDK defines zero as its sentinel for unknown latency. Only encode it at
// the SDK boundary: the host receipt never reports it as measured frames.
std::optional<uint8_t> apply_presentation(hex_instance::Instance& instance,bool available,const wire::PresentationPlan& plan) {
    using Result=hex_instance::Instance::PresentationResult;
    if(!plan.known && !available) return 0;
    if(!plan.known && !plan.allow_unknown) return std::nullopt;
    const auto values=plan.known.value_or(wire::Presentation{});
    const auto input=plan.known && plan.known_mode!=4?values.input:0;
    const auto output=plan.known && plan.known_mode!=3?values.output:0;
    const auto result=instance.set_presentation_latency(input,output);
    if(!available && result==Result::Absent) return 0;
    if(available && result==Result::Applied) return plan.known?plan.known_mode:2;
    return std::nullopt;
}
void presentation_receipt(wire::Bytes& out,uint8_t mode,const wire::PresentationPlan& plan) {
    wire::number(out,mode,1);wire::number(out,plan.known?plan.known_mode:0,1);
    if(plan.known) { wire::number(out,plan.known->input,4);wire::number(out,plan.known->output,4); }
}
wire::Bytes ready_body(const wire::Config& config,const hex_instance::CapturedState& state,
    uint32 latency,uint32 tail,uint8_t presentation,const wire::PresentationPlan& plan,bool restored,int32 event_channels) {
    wire::Bytes out;config.stamp(out);out.insert(out.end(),config.cid.begin(),config.cid.end());
    uint64_t rate=0;std::memcpy(&rate,&config.rate,8);wire::number(out,rate,8);
    wire::number(out,config.maximum,2);wire::number(out,config.inputs,1);wire::number(out,config.outputs,1);
    wire::number(out,latency,4);wire::number(out,tail,4);presentation_receipt(out,presentation,plan);
    wire::number(out,restored?1:0,1);
    // State existence is not availability or an application/graph ACK.
    wire::number(out,state.component?1:0,1);wire::number(out,event_channels,1);
    auto payload=state_payload(config,state);
    wire::number(out,payload.size(),4);out.insert(out.end(),payload.begin(),payload.end());
    return out;
}
}
int main(int argc,char** argv) {
    // No SDK entry or protocol/guardian is used by the actual waitable-child
    // preflight. The caller must observe normal direct reap before loading code.
    if(argc==2 && !std::strcmp(argv[1],"--child-custody-probe")) return 0;
    const bool offline=argc==3 && !std::strcmp(argv[2],"--offline");
    // Explicit source-bound qualification mode. Production launchers do not
    // advertise SDK groups before the grouped recorder is ready.
    const bool editor_groups=argc==3 && !std::strcmp(argv[2],"--test-grouped-editor");
    const bool supervised=(argc==2 || offline || editor_groups) && !std::strcmp(argv[1],"--supervised");
    if(argc!=1 && !supervised) return Configuration;
    const auto* transport_space=std::getenv("HEX_VST3_TRANSPORT_SPACE");
    const bool reserve_space=supervised && !offline && transport_space && !std::strcmp(transport_space,"1");
    const auto* shm_ring_env=std::getenv("HEX_VST3_SHM_RING");
    const bool use_shm_ring=supervised && shm_ring_env && !std::strcmp(shm_ring_env,"1");
    const auto process_mode=offline?kOffline:kRealtime;
    // The joining host reserves one paired slot for this native child.
    const auto* deadline_admitted=std::getenv("HEX_VST3_WORKER_DEADLINE_ADMITTED");
    const bool try_worker_deadline=supervised && !offline && deadline_admitted
        && !std::strcmp(deadline_admitted,"1");
    // Static lifetime keeps cancellation live through main-thread TLS/atexit
    // cleanup registered by subsequently loaded SDK modules, not just main.
    static CancellationGuardian guardian;
    if(supervised && !guardian.start()) return Configuration;
    const auto channels=isolate_channel();
    const int channel=channels.audio;
    const int control_channel=channels.control;
    if(channel<0) return Configuration;
    struct FdGuard {
        int fd=-1;
        ~FdGuard() { if(fd>=0) ::close(fd); }
    } control_channel_guard{control_channel};
    CFRunLoopRef main_runloop=CFRunLoopGetCurrent();
    const auto wake_main=[&] {
        if(main_runloop) CFRunLoopWakeUp(main_runloop);
    };
    const auto* message_diagnostics=std::getenv("HEX_VST3_MESSAGE_DIAGNOSTICS");
    const bool trace_messages=message_diagnostics && !std::strcmp(message_diagnostics,"1");
    Module module;hex_instance::Instance instance;
    hex_instance_shm::ShmRing shm_ring;
    hex_instance::EditorWindow editor(supervised?::getppid():0);
    if(reserve_space) {
        editor.configure_transport_space(
            true,
            [](void* context) {
                static_cast<CancellationGuardian*>(context)->send_transport_press();
            },
            &guardian);
    }
    std::optional<wire::Config> config;
    uint32_t failure=Configuration;bool accepted=false,normal_stop=false;
    uint64_t blocks=0,frames=0;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
    OriginalSliceClockObservation slice_clock; // prepared on the main control lane
#endif
    using CloseResult=hex_instance::Instance::CloseResult;
    auto closing=CloseResult::Refused;
    // SDK startup and teardown may autorelease objects with methods in the
    // bundle. Drain those objects before module close can unmap their code.
    @autoreleasepool {
        try {
            auto request=wire::configuration(channel);config.emplace(request);
            auto restoration=wire::startup(channel,*config);
            if(use_shm_ring && !shm_ring.recv_and_map(channel)) { failure=ProtocolFailure;throw Refusal{}; }
            failure=Admission;module.open(*config);
            failure=ClassFailure;if(!module.has_class(*config)) throw Refusal{};
            TUID cid{};std::memcpy(cid,config->cid.data(),16);
            failure=InstanceOpen;
            if(!instance.open(module.factory,cid,trace_messages,editor_groups,config->inputs==0)) throw Refusal{};
            // State synchronization can issue kLatencyChanged even before
            // processing. Fold it into the facts we already validate here.
            instance.observe_latency_restarts();
            if(restoration.restored()) {
                failure=Restore;
                if(!instance.restore_initial_state_on_control(restoration.state)) {
                    failure=controller_inventory_failure(instance,failure);throw Refusal{};
                }
            }
            failure=Setup;hex_instance::ProcessingConfiguration setup{};
            setup.sample_rate=config->rate;setup.maximum_frames=config->maximum;
            setup.input_channels=config->inputs;setup.output_channels=config->outputs;
            setup.input_enabled=config->inputs!=0;
            setup.process_mode=process_mode;
            const auto configured=instance.configure(setup,restoration.report_output_buses,restoration.discrete_aux_limit);
            if(configured!=hex_instance::ConfigurationResult::Prepared) {
                failure=setup_failure(configured);throw Refusal{};
            }
            // The SDK permits latency changes to become observable only after
            // reactivation. Cover startup notifications before publishing facts.
            if(instance.latency_restart()) {
                if(!instance.reactivate_on_control()) throw Refusal{};
                instance.cover_latency_restart(instance.latency_restart());
            }
            failure=HostControl;instance.dispatch_host_callbacks();
            if(instance.host_refusals()) throw Refusal{};
            auto latency=instance.reported_latency_on_control();
            auto tail=instance.reported_tail_on_control();
            auto observed_latency=latency;
            auto observed_tail=tail;
            auto available=instance.presentation_latency_available_on_control();
            auto expression=instance.note_expression_capabilities_on_control();
            if(!latency || !tail || !available || !expression) throw Refusal{};
            failure=ProtocolFailure;
            if(!wire::send(channel,"HXVIFA05",facts_body(*config,*latency,*tail,*available,*expression,restoration))) throw Refusal{};
            if(restoration.report_output_buses && !wire::send(channel,"HXVIOB01",output_bus_inventory(*config,instance))) throw Refusal{};
            wire::PresentationPlan supplied;
            if(!wire::presentation(channel,*config,supplied)) throw Refusal{};
            failure=Presentation;
            auto presentation=apply_presentation(instance,*available,supplied);
            if(!presentation) throw Refusal{};
            failure=Capture;hex_instance::CapturedState state{};
            if(!instance.capture_initial_state_on_control(state)) {
                failure=controller_inventory_failure(instance,failure);throw Refusal{};
            }
            failure=HostControl;instance.dispatch_host_callbacks();
            if(instance.host_refusals()) throw Refusal{};
            failure=Presentation;
            if(instance.latency_restart()) {
                if(!instance.reactivate_on_control()) throw Refusal{};
                instance.cover_latency_restart(instance.latency_restart());
                presentation=apply_presentation(instance,*available,supplied);
                if(!presentation || instance.latency_restart() || instance.host_refusals()) throw Refusal{};
            }
            const auto final_latency=instance.reported_latency_on_control();
            const auto final_tail=instance.reported_tail_on_control();
            if(!final_latency || !final_tail || *final_latency!=*latency || *final_tail!=*tail) throw Refusal{}; // caller's plan became stale
            instance.finish_startup_latency_observation_on_control();
            const auto hello=ready_body(*config,state,*latency,*tail,*presentation,supplied,restoration.restored(),
                                        instance.event_input_channels());
            const bool discrete_aux_enabled=restoration.discrete_aux_limit.has_value();
            const int32 discrete_aux_bus_count=discrete_aux_enabled?(instance.output_bus_count()-1):0;
            const uint8_t discrete_aux_active_mask=discrete_aux_enabled
                ? static_cast<uint8_t>(instance.active_aux_outputs_mask()>>1)
                : 0;
            if(discrete_aux_enabled && (discrete_aux_bus_count<0 ||
                discrete_aux_bus_count>static_cast<int32>(*restoration.discrete_aux_limit)))
                throw Refusal{};
            const size_t discrete_aux_capacity=static_cast<size_t>(discrete_aux_bus_count)*static_cast<size_t>(config->maximum);
            std::unique_ptr<std::array<Sample32,2>[]> discrete_aux_storage;
            std::unique_ptr<std::array<Sample32,2>[]> discrete_aux_slice_storage;
            if(discrete_aux_capacity) {
                discrete_aux_storage.reset(new(std::nothrow) std::array<Sample32,2>[discrete_aux_capacity]{});
                discrete_aux_slice_storage.reset(new(std::nothrow) std::array<Sample32,2>[discrete_aux_capacity]{});
                if(!discrete_aux_storage || !discrete_aux_slice_storage) throw Refusal{};
            }
            struct FeedbackOrigin { uint64 sequence=0; bool editor_input=false; };
            std::unique_ptr<hex_instance::ProcessingParameterSnapshot> processing_parameters_storage(
                new(std::nothrow) hex_instance::ProcessingParameterSnapshot{});
            std::unique_ptr<FeedbackOrigin[]> feedback_sequences(
                new(std::nothrow) FeedbackOrigin[hex_instance::HOST_PARAMETER_COUNT]{});
            if(!processing_parameters_storage || !feedback_sequences) throw Refusal{};
            auto& processing_parameters=*processing_parameters_storage;
            instance.processing_parameters_on_control(processing_parameters);
            hex_instance::ParameterChanges parameter_input,parameter_output;
            hex_instance::ParameterFeedback parameter_feedback;
            std::atomic<uint64_t> diagnostic_pcm_blocks{0},diagnostic_nonzero_input_blocks{0};
            std::atomic<bool> done{false};std::atomic<uint32_t> worker_failure{0},startup{0},phase{0};
            std::atomic<bool> worker_retiring{false};
            std::mutex startup_mutex;std::condition_variable startup_changed;bool go=false;
            const auto control_failure=[&](uint32_t code) {
                // Share the epoch wait mutex so failure publication cannot
                // lose a wake between its predicate check and actual wait.
                { std::lock_guard<std::mutex> lock(startup_mutex);
                  uint32_t clear=0;worker_failure.compare_exchange_strong(clear,code); }
                startup_changed.notify_all();
                wake_main();
            };
            // One serialized epoch mailbox, never a second request reader. The
            // processing lane is stopped and waiting at every epoch SDK step.
            // Live capture below has its own bounded nonwaiting slot in this
            // same worker. Mutex/condition waits live only in the epoch path.
            enum EpochStage { Idle,FactsRequested,FactsSent,CaptureRequested,CaptureSent,FlushRequested,FlushSent,ReactivateRequested,ReactivateSent,RestoreRequested,RestoreSent,ResumeRequested,ResumeConfigured,Restarted,ResumeSent };
            EpochStage epoch_stage=Idle;
            uint64_t next_graph=0,next_epoch=0;
            uint64_t capture_operation=0,flush_operation=0,reactivate_operation=0,restore_operation=0;
            std::optional<wire::Startup> pending_restore;
            hex_instance::ParameterFeedback flushed_values;
            uint8_t flush_disposition=0;
            bool flush_while_idle=false;
            wire::PresentationPlan next_presentation;
            // Single live capture slot. Main exclusively writes its result
            // after Requested/acquire, then Complete/release transfers it back
            // to the original processing reader. No SDK wait, extra reader or
            // concurrent socket writer is added to the PCM path.
            enum LiveCaptureStage { LiveIdle,LiveFeedbackPending,LiveRequested,LiveComplete,LiveOverflow,LiveFailed };
            std::atomic<LiveCaptureStage> live_stage{LiveIdle};
            hex_instance::CapturedState live_state{};
            uint32_t live_overflow=0;
            uint32_t live_failure=0;
            // One main-produced copied page. Processing only publishes/polls
            // this request and never waits for the SDK getter or shares a
            // controller pointer. This bounded slot is separate from Host.
            enum PageStage {PageIdle,PageFeedbackPending,PageRequested,PageComplete,PageFailed};
            std::atomic<PageStage> page_stage{PageIdle};
            hex_instance::ControllerQuery page_query{};
            auto parameter_page_storage=std::make_unique<hex_instance::ControllerParameterPage>();
            auto& parameter_page=*parameter_page_storage;
            hex_instance::EditorState editor_state=hex_instance::EditorState::Closed;
            bool editor_edits_sealed=false;
            bool editor_admission_changed=false;
            uint64_t editor_frontier=0;
            std::optional<hex_instance::EditorPosition> detached_editor_position;
            uint32_t page_failure=0;
            std::atomic<bool> pcm_since_main_pump{false};
            auto observe_editor_visibility=[&] {
                if(page_stage.load(std::memory_order_acquire)!=PageRequested ||
                   page_query.kind!=hex_instance::EDITOR_VISIBILITY) return false;
                detached_editor_position.reset();
                editor_state=editor.is_open()?hex_instance::EditorState::Open:hex_instance::EditorState::Closed;
                page_stage.store(PageComplete,std::memory_order_release);
                return true;
            };
            auto service_modal_editor_request=[&] {
                if(observe_editor_visibility()) return;
                const auto stage=page_stage.load(std::memory_order_acquire);
                if((stage==PageRequested || stage==PageFeedbackPending) &&
                   hex_instance::closes_open_editor(page_query.kind) && editor.is_open()) {
                    // Leave the request pending. The existing turn owns the
                    // detach and its ACK after AppKit and foreign code return.
                    hex_instance::ModalEditorRequest::cancel_file_picker(NSApp);
                }
            };
            hex_instance::ModalEditorRequest modal_editor_request(service_modal_editor_request);
            if(!modal_editor_request) { failure=HostControl;throw Refusal{}; }
            struct CompletedEdit {hex_instance::EditEvent edit{};uint64_t first_frame=0;};
            struct CompletedEditRing {
                enum : size_t { capacity=hex_instance::HOST_EDIT_COUNT*2 };
                std::array<CompletedEdit,capacity> entries{};
                std::atomic<uint64_t> written{0},read{0};
                size_t size() const {
                    const auto w=written.load(std::memory_order_acquire);
                    const auto r=read.load(std::memory_order_acquire);
                    return static_cast<size_t>(w-r);
                }
                size_t free_slots() const {
                    const auto used=size();
                    return used>=hex_instance::HOST_EDIT_COUNT?0:hex_instance::HOST_EDIT_COUNT-used;
                }
                bool push(const CompletedEdit& entry) {
                    const auto w=written.load(std::memory_order_relaxed);
                    const auto r=read.load(std::memory_order_acquire);
                    if(w-r>=capacity) return false;
                    entries[w%capacity]=entry;
                    written.store(w+1,std::memory_order_release);
                    return true;
                }
                size_t drain(std::array<CompletedEdit,hex_instance::HOST_EDIT_COUNT>& out) {
                    const auto r=read.load(std::memory_order_relaxed);
                    const auto w=written.load(std::memory_order_acquire);
                    const size_t count=std::min<size_t>(static_cast<size_t>(w-r),out.size());
                    for(size_t n=0;n<count;++n) out[n]=entries[(r+n)%capacity];
                    if(count) read.store(r+count,std::memory_order_release);
                    return count;
                }
            } completed_edits_ring;
            struct WakePipe {
                int fds[2]={-1,-1};
                bool open() {
                    if(::pipe(fds)!=0) return false;
                    for(int fd : fds) {
                        const int flags=::fcntl(fd,F_GETFL,0);
                        if(::fcntl(fd,F_SETFD,FD_CLOEXEC)<0 || flags<0 || ::fcntl(fd,F_SETFL,flags|O_NONBLOCK)<0) {
                            close();return false;
                        }
                    }
                    return true;
                }
                void signal() const {
                    const uint8_t b=1;
                    if(fds[1]>=0) (void)::write(fds[1],&b,1);
                }
                void drain() const {
                    uint8_t buf[16];
                    if(fds[0]>=0) while(::read(fds[0],buf,sizeof buf)>0) {}
                }
                void close() {
                    for(int& fd : fds) { if(fd>=0) { ::close(fd); fd=-1; } }
                }
                ~WakePipe() { close(); }
            } wake_pipe;
            if(!wake_pipe.open()) { failure=HostControl;throw Refusal{}; }
            std::atomic<uint64_t> blocks_atomic{0};
            wire::LiveBinding live_binding{config->binding[2],config->binding[3]};
            uint64_t audio_edit_query_operation=0,audio_page_operation=0,audio_live_operation=0;
            uint64_t control_edit_query_operation=0,control_page_operation=0,control_live_operation=0;
            std::atomic<bool> parameter_feedback_pending{false};
            std::atomic<bool> worker_in_poll{false};
            std::atomic<uint64_t> boundary_drain_seq{0};
            auto live_started=std::chrono::steady_clock::now();
            const auto send_edit_receipts=[&](int reply_fd,const wire::Config& reply_config,
                uint64_t reply_blocks,uint64_t reply_frames,const wire::Packet& packet,uint64_t& op_counter) {
                if(op_counter==std::numeric_limits<uint64_t>::max() || packet.capture_operation!=op_counter+1) return false;
                if(packet.observe_latency) instance.observe_latency_restarts();
                std::array<CompletedEdit,hex_instance::HOST_EDIT_COUNT> batch{};
                const size_t count=completed_edits_ring.drain(batch);
                const uint64_t stamped_blocks=reply_fd==control_channel?blocks_atomic.load(std::memory_order_acquire):reply_blocks;
                if(reply_fd==control_channel && (stamped_blocks<packet.request_sequence || !reply_config.maximum ||
                    stamped_blocks>std::numeric_limits<uint64_t>::max()/reply_config.maximum)) return false;
                const uint64_t stamped_frames=reply_fd==control_channel
                    ? stamped_blocks*static_cast<uint64_t>(reply_config.maximum)
                    : reply_frames;
                wire::Bytes body;reply_config.stamp(body);wire::number(body,stamped_blocks,8);wire::number(body,stamped_frames,8);
                auto pending=instance.pending_parameter_edits();
                const auto ready=instance.ready_parameter_edits();
                if(reply_fd==control_channel) {
                    if(pending<ready) pending=ready;
                    if(pending>hex_instance::HOST_REQUEST_COUNT) pending=hex_instance::HOST_REQUEST_COUNT;
                }
                wire::number(body,packet.capture_operation,8);wire::number(body,pending,2);wire::number(body,ready,2);wire::number(body,count,2);
                for(size_t n=0;n<count;++n) {
                    const auto& record=batch[n];const auto& value=record.edit;
                    wire::number(body,value.sequence,8);wire::number(body,value.gesture,8);
                    uint64_t bits=0;std::memcpy(&bits,&value.normalized,8);wire::number(body,bits,8);
                    wire::number(body,value.id,4);wire::number(body,value.kind,4);wire::number(body,record.first_frame,8);
                }
                if(packet.observe_latency) wire::number(body,instance.latency_restart(),8);
                if(!wire::send(reply_fd,packet.observe_latency?"HXVIGE02":"HXVIGE01",body)) return false;
                op_counter=packet.capture_operation;
                return true;
            };
            const auto send_page_reply=[&](int reply_fd,const wire::Config& reply_config,
                uint64_t reply_blocks,uint64_t reply_frames,const wire::Packet& request,bool poll,uint64_t& op_counter) {
                auto state=page_stage.load(std::memory_order_acquire);
                if(!poll) {
                    if(state!=PageIdle || op_counter==std::numeric_limits<uint64_t>::max() ||
                        request.capture_operation!=op_counter+1) return false;
                    page_query=request.parameter_query;
                    op_counter=request.capture_operation;
                    const bool visibility=page_query.kind==hex_instance::EDITOR_VISIBILITY;
                    const bool needs_feedback=!visibility && parameter_feedback_pending.load(std::memory_order_acquire);
                    page_stage.store(needs_feedback?PageFeedbackPending:PageRequested,std::memory_order_release);
                    if(needs_feedback) wake_pipe.signal();
                    else wake_main();
                    if(visibility || hex_instance::closes_open_editor(page_query.kind))
                        modal_editor_request.notify();
                } else if(state==PageIdle || request.capture_operation!=op_counter ||
                          !(request.parameter_query==page_query)) return false;
                if(state==PageFailed) {control_failure(page_failure);return false;}
                const bool complete=poll && state==PageComplete;
                wire::Bytes body;reply_config.stamp(body);wire::number(body,reply_blocks,8);wire::number(body,reply_frames,8);
                wire::number(body,op_counter,8);
                if(complete && page_query.kind==hex_instance::SEAL_EDITOR_EDITS) {
                    wire::number(body,5,1);wire::number(body,editor_edits_sealed?1:0,1);
                } else if(complete && page_query.kind==hex_instance::READ_EDITOR_FRONTIER) {
                    wire::number(body,6,1);wire::number(body,editor_frontier,8);
                } else if(complete && hex_instance::editor_admission_request(page_query.kind)) {
                    wire::number(body,7,1);wire::number(body,page_query.kind,1);
                    wire::number(body,page_query.revision,8);
                    wire::number(body,editor_admission_changed?1:0,1);
                    if(editor_admission_changed && page_query.kind==hex_instance::HOLD_EDITOR_ADMISSION)
                        wire::number(body,editor_frontier,8);
                } else if(complete && hex_instance::editor_request(page_query.kind)) {
                    wire::number(body,4,1);
                    if(detached_editor_position) {
                        const bool has_size=detached_editor_position->has_size();
                        wire::number(body,has_size?5:3,1);
                        uint64_t x=0,y=0;
                        std::memcpy(&x,&detached_editor_position->x,8);
                        std::memcpy(&y,&detached_editor_position->y,8);
                        wire::number(body,x,8);wire::number(body,y,8);
                        if(has_size) {
                            wire::number(body,detached_editor_position->width,2);
                            wire::number(body,detached_editor_position->height,2);
                        }
                    } else wire::number(body,static_cast<uint8_t>(editor_state),1);
                } else if(complete) {
                    wire::number(body,parameter_page.changed?2:(parameter_page.conversion?3:1),1);
                    wire::number(body,parameter_page.revision,8);wire::number(body,parameter_page.total,2);
                    if(!parameter_page.changed && parameter_page.conversion) {
                        const auto& value=parameter_page.converted;
                        wire::number(body,value.id,4);wire::number(body,value.status,1);
                        uint64_t bits=0;std::memcpy(&bits,&value.normalized,8);wire::number(body,bits,8);
                        const auto kind=std::isnan(value.plain)?3:(std::isinf(value.plain)?(value.plain<0?1:2):0);
                        wire::number(body,kind,1);
                        const double plain=kind?0:value.plain;std::memcpy(&bits,&plain,8);wire::number(body,bits,8);
                        wire::number(body,value.formatted?1:0,1);
                        for(const auto unit:value.display) wire::number(body,static_cast<uint16_t>(unit),2);
                    } else if(!parameter_page.changed) {
                        wire::number(body,parameter_page.first,2);wire::number(body,parameter_page.count,1);
                        const auto number=[&](double value) {
                            uint64_t bits=0;std::memcpy(&bits,&value,8);wire::number(body,bits,8);
                        };
                        const auto plain=[&](double value) {
                            const auto kind=std::isnan(value)?3:(std::isinf(value)?(value<0?1:2):0);
                            wire::number(body,kind,1);number(kind?0:value);
                        };
                        const auto text=[&](const String128& value) {
                            for(const auto unit:value) wire::number(body,static_cast<uint16_t>(unit),2);
                        };
                        for(uint16 n=0;n<parameter_page.count;++n) {
                            const auto& value=parameter_page.parameters[n];const auto& info=value.info;
                            wire::number(body,info.id,4);wire::number(body,static_cast<uint32>(info.flags),4);
                            wire::number(body,static_cast<uint32>(info.stepCount),4);wire::number(body,static_cast<uint32>(info.unitId),4);
                            number(value.normalized);number(info.defaultNormalizedValue);
                            plain(value.plain);plain(value.default_plain);
                            text(info.title);text(info.shortTitle);text(info.units);
                            wire::number(body,(value.formatted?1:0)|(value.default_formatted?2:0),1);
                            text(value.display);text(value.default_display);
                            wire::number(body,value.editor_sequence,8);
                        }
                        for(const auto byte:parameter_page.descriptor_signature) wire::number(body,byte,1);
                    }
                } else wire::number(body,0,1);
                if(!wire::send(reply_fd,"HXVIMD03",body)) return false;
                if(complete) page_stage.store(PageIdle,std::memory_order_release);
                return true;
            };
            const auto handle_live_capture=[&](int reply_fd,const wire::Config& reply_config,
                uint64_t reply_blocks,uint64_t reply_frames,const wire::Packet& packet,int received,uint64_t& op_counter) {
                const auto stage=live_stage.load(std::memory_order_acquire);
                if(received==6) {
                    if(stage!=LiveIdle || op_counter==std::numeric_limits<uint64_t>::max() ||
                        packet.capture_operation!=op_counter+1) { control_failure(ProtocolFailure);return false; }
                    op_counter=packet.capture_operation;
                    live_started=std::chrono::steady_clock::now();
                    const bool needs_feedback=parameter_feedback_pending.load(std::memory_order_acquire) || instance.pending_parameter_edits();
                    live_stage.store(needs_feedback?LiveFeedbackPending:LiveRequested,std::memory_order_release);
                    if(needs_feedback) wake_pipe.signal();
                    else wake_main();
                } else if(stage==LiveIdle || packet.capture_operation!=op_counter) {
                    control_failure(ProtocolFailure);return false;
                }
                if(received==7 && stage==LiveFailed) { control_failure(live_failure);return false; }
                if(received==7 && stage==LiveOverflow) {
                    if(!send_state_overflow(reply_fd,reply_config,reply_blocks,reply_frames,op_counter,live_overflow)) std::_Exit(Cancelled);
                    live_stage.store(LiveIdle,std::memory_order_release);
                    return true;
                }
                auto pending=LiveFeedbackPending;
                if(received==7 && stage==LiveFeedbackPending &&
                    std::chrono::steady_clock::now()-live_started>=live_settle_limit &&
                    live_stage.compare_exchange_strong(pending,LiveIdle,std::memory_order_acq_rel)) {
                    if(!send_still_changing(reply_fd,reply_config,reply_blocks,reply_frames,op_counter)) std::_Exit(Cancelled);
                    return true;
                }
                const bool complete=received==7 && stage==LiveComplete;
                wire::Bytes body;reply_config.stamp(body);
                wire::number(body,reply_blocks,8);wire::number(body,reply_frames,8);wire::number(body,op_counter,8);
                wire::number(body,complete?1:0,1);
                const auto payload=complete?state_payload(reply_config,live_state):wire::Bytes{};
                wire::number(body,payload.size(),4);body.insert(body.end(),payload.begin(),payload.end());
                if(!wire::send(reply_fd,"HXVLCA02",body)) std::_Exit(Cancelled);
                if(complete) live_stage.store(LiveIdle,std::memory_order_release);
                return true;
            };
            std::thread worker([&,processing_expression=*expression]() mutable {
                bool started=false;
                try {
                    // Match the Rust transport worker's high QoS baseline so
                    // instances beyond MAX_DEADLINE_PAIRS and post-idle wakeups
                    // stay off background/efficiency throttling.
                    if(!offline) (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED,0);
                    started=instance.start_processing();if(!started) worker_failure.store(Processing);
                    startup.store(started?1:2,std::memory_order_release);
                    { std::unique_lock<std::mutex> lock(startup_mutex);startup_changed.wait(lock,[&]{return go;}); }
                    const auto complete_edit=[&](const hex_instance::EditEvent& event) {
                        (void)completed_edits_ring.push({event,frames});instance.complete_parameter_edit();
                    };
                    hex_instance::EditorTouch editor_touch;
                    const auto drain_edit_boundaries=[&] {
                        // A late End may arrive after the last Perform reached DSP.
                        // Keep its hold terminal even if the ordered reader gets it
                        // before the next real PCM call. Only PCM can restore sound.
                        hex_instance::EditEvent event{};
                        while(completed_edits_ring.free_slots()>0 && instance.peek_parameter_edit(event) && event.kind!=hex_instance::Perform) {
                            if(event.cohort) {
                                if(event.batch_remaining>completed_edits_ring.free_slots()) break;
                                bool boundary_only=true;
                                for(size_t n=0;n<event.batch_remaining;++n) {
                                    hex_instance::EditEvent next{};
                                    if(!instance.peek_parameter_edit(next,n) || next.kind==hex_instance::Perform) {
                                        boundary_only=false;break;
                                    }
                                }
                                if(!boundary_only) break;
                            }
                            editor_touch.applied(event);
                            instance.consume_parameter_edit();complete_edit(event);
                        }
                    };
                    const auto read_edit_receipts=[&](const wire::Packet& packet) {
                        drain_edit_boundaries();
                        return send_edit_receipts(channel,*config,blocks,frames,packet,audio_edit_query_operation);
                    };
                    std::array<hex_instance::EditEvent,hex_instance::HOST_EDIT_COUNT> applying_edits{};size_t applying_edit_count=0;
                    std::array<bool,hex_instance::HOST_EDIT_COUNT> editor_capture{};
                    const auto last_editor_edit=[&](ParamID id) {
                        for(size_t n=applying_edit_count;n>0;--n)
                            if(applying_edits[n-1].kind==hex_instance::Perform && applying_edits[n-1].id==id) return n-1;
                        return applying_edit_count;
                    };
                    const auto staged_editor_sequence=[&](ParamID id)->uint64 {
                        const auto index=last_editor_edit(id);
                        return index<applying_edit_count?applying_edits[index].sequence:0;
                    };
                    // An output-only observation can echo a preceding quantum.
                    // Keep the sequence of the last input for each parameter
                    // until a later input replaces it. Native editor input owns
                    // its controller target: processor smoothing/echo must not
                    // replay over it, including after End or in output-only blocks.
                    // Authored host input resumes ordinary processor feedback.
                    // Inventory refreshes
                    // preserve the sorted ID set, including across epochs.
                    const auto feedback_sequence=[&](ParamID id,std::optional<uint64> input,bool editor_input=false,uint64 restart_floor=0) -> std::optional<FeedbackOrigin> {
                        const auto* info=processing_parameters.find(id);
                        if(!info) return std::nullopt;
                        auto& sequence=feedback_sequences[info-processing_parameters.parameters.data()];
                        if(input) sequence={*input,editor_input};
                        else if(restart_floor>sequence.sequence) sequence={restart_floor,false};
                        return sequence;
                    };
                    const auto conflicts_with_prior_cohort=[&](const hex_instance::EditEvent& event) {
                        const auto index=last_editor_edit(event.id);
                        return index<applying_edit_count && applying_edits[index].cohort!=event.cohort;
                    };
                    enum class BatchFit { Ready, Wait, Invalid };
                    const auto preflight_group=[&](const hex_instance::EditEvent& first,size_t later_points,
                            const hex_instance::ParameterPoint* later,const hex_instance::EditorTouch* touch,
                            std::optional<ParamID> dense) {
                        constexpr auto maximum=hex_instance::PARAMETER_POINT_COUNT;
                        std::array<hex_instance::ParameterPoint,maximum> points{};
                        auto count=parameter_input.size();
                        if(count>points.size()) return BatchFit::Invalid;
                        for(size_t n=0;n<count;++n) if(!parameter_input.point(n,points[n])) return BatchFit::Invalid;
                        auto preview=touch?std::optional{*touch}:std::nullopt;
                        for(size_t n=0;n<first.batch_remaining;++n) {
                            hex_instance::EditEvent event{};
                            if(!instance.peek_parameter_edit(event,n) || event.cohort!=first.cohort ||
                                    event.batch_remaining!=first.batch_remaining-n)
                                return BatchFit::Invalid;
                            if(preview && !preview->can_stage(event)) return BatchFit::Wait;
                            // A later cohort cannot erase an earlier one. The
                            // dense owner supplies PCM for its ID, while its
                            // editor values remain in the ordered receipt batch.
                            if(event.kind==hex_instance::Perform && conflicts_with_prior_cohort(event))
                                return BatchFit::Wait;
                            if(event.kind==hex_instance::Perform && event.id!=dense) {
                                const auto* info=processing_parameters.find(event.id);
                                if(!info || (info->flags&(ParameterInfo::kIsReadOnly|ParameterInfo::kIsHidden)))
                                    return BatchFit::Invalid;
                                const bool takes=preview && preview->would_capture(event) && !preview->masks(event.id);
                                bool duplicate=false;
                                size_t kept=0;
                                for(size_t i=0;i<count;++i) {
                                    const auto point=points[i];
                                    if(takes && point.id==event.id) continue;
                                    if(point.id==event.id && point.offset==0) duplicate=true;
                                    points[kept++]=point;
                                }
                                count=kept;
                                size_t projected=count+later_points;
                                if(preview && later) for(size_t i=0;i<later_points;++i)
                                    if(preview->masks(later[i].id) || (takes && later[i].id==event.id)) --projected;
                                if(!duplicate) {
                                    if(projected>=maximum || count>=points.size()) return BatchFit::Wait;
                                    points[count++]={0,event.id,event.normalized};
                                }
                            }
                            if(preview) preview->applied(event);
                        }
                        return BatchFit::Ready;
                    };
                    const auto stage_edits=[&](size_t later_points=0,
                            const hex_instance::ParameterPoint* later=nullptr,hex_instance::EditorTouch* touch=nullptr,
                            std::optional<ParamID> dense=std::nullopt) {
                        applying_edit_count=0;hex_instance::EditEvent event{};
                        size_t remaining_group=0;
                        while(applying_edit_count<completed_edits_ring.free_slots() && instance.peek_parameter_edit(event)) {
                            if(!remaining_group && event.cohort) {
                                const auto available=completed_edits_ring.free_slots()-applying_edit_count;
                                if(event.batch_remaining>available) break;
                                switch(preflight_group(event,later_points,later,touch,dense)) {
                                    case BatchFit::Wait: return true;
                                    case BatchFit::Invalid: return false;
                                    case BatchFit::Ready: remaining_group=event.batch_remaining;break;
                                }
                            }
                            if(touch && !touch->can_stage(event)) {
                                if(remaining_group) return false;
                                break;
                            }
                            if(event.kind==hex_instance::Perform && !remaining_group && conflicts_with_prior_cohort(event))
                                break;
                            if(event.kind==hex_instance::Perform && event.id!=dense) {
                                const auto* info=processing_parameters.find(event.id);
                                if(!info || (info->flags&(ParameterInfo::kIsReadOnly|ParameterInfo::kIsHidden))) return false;
                                const bool captures=touch && touch->would_capture(event);
                                editor_capture[applying_edit_count]=captures;
                                const bool takes=captures && !touch->masks(event.id);
                                bool duplicate=false;
                                size_t projected=parameter_input.size()+later_points;
                                for(size_t n=0;n<parameter_input.size();++n) {
                                    hex_instance::ParameterPoint point{};if(!parameter_input.point(n,point)) return false;
                                    if(point.id==event.id) {
                                        if(takes) --projected;
                                        else if(point.offset==0) duplicate=true;
                                    }
                                }
                                if(touch && later) for(size_t n=0;n<later_points;++n)
                                    if(touch->masks(later[n].id) || (takes && later[n].id==event.id)) --projected;
                                if(projected>=hex_instance::PARAMETER_POINT_COUNT && !duplicate) {
                                    if(remaining_group) return false;
                                    break;
                                }
                                if(takes && !parameter_input.erase_input(event.id)) return false;
                                if(!parameter_input.input(event.id,0,event.normalized)) return false;
                            }
                            if(touch) touch->applied(event);
                            applying_edits[applying_edit_count++]=event;instance.consume_parameter_edit();
                            if(remaining_group) --remaining_group;
                        }
                        return !remaining_group;
                    };
                    const auto mirror_flushed_parameters=[&](hex_instance::ParameterFeedback& feedback,uint64 host_frontier,uint64 restart_frontier) {
                        // A zero-frame flush has no timeline ordering between
                        // input and output. Keep the value from a native Perform
                        // for its own controller. The processor may report its
                        // previous value while accepting that edit.
                        for(const auto* changes : {&parameter_input,&parameter_output}) {
                            const bool is_input=changes==&parameter_input;
                            for(size_t n=0;n<changes->size();++n) {
                                hex_instance::ParameterPoint point{};
                                if(!changes->point(n,point)) return false;
                                const auto editor_sequence=staged_editor_sequence(point.id);
                                if(!is_input && editor_sequence) continue;
                                const auto sequence=feedback_sequence(point.id,is_input?
                                    std::optional<uint64>{editor_sequence?editor_sequence:host_frontier}:std::nullopt,
                                    is_input && editor_sequence,restart_frontier);
                                if(!sequence) return false;
                                if(!is_input && sequence->editor_input) continue;
                                if(!feedback.put(point.id,point.normalized,sequence->sequence,sequence->editor_input)) return false;
                            }
                        }
                        return true;
                    };
                    const auto flush_idle_editor=[&] {
                        // Leave a full receipt batch for its reader to consume.
                        // The next poll can apply another fixed-size batch.
                        if(completed_edits_ring.free_slots()==0 || !instance.ready_parameter_edits()) return true;
                        instance.refresh_processing_parameters(processing_parameters);
                        if(!parameter_input.reset(0,false) || !parameter_output.reset(0,true) || !stage_edits()) return false;
                        if(parameter_input.size()) {
                            if(!parameter_input.begin_sdk() || !parameter_output.begin_sdk()) {
                                error(channel,&*config,Processing);std::_Exit(Processing);
                            }
                            ProcessData flush{};flush.processMode=process_mode;flush.symbolicSampleSize=kSample32;
                            flush.inputParameterChanges=&parameter_input;flush.outputParameterChanges=&parameter_output;
                            phase.store(2,std::memory_order_release);
                            const auto host_frontier=instance.editor_frontier_on_worker();
                            const auto restart_frontier=instance.value_restart_frontier_on_worker();
                            const auto result=instance.flush_idle(flush);
                            const bool input_returned=parameter_input.end_sdk(),output_returned=parameter_output.end_sdk();
                            if(!input_returned || !output_returned) {error(channel,&*config,Processing);std::_Exit(Processing);}
                            if(result!=hex_instance::FlushResult::Applied) return false;
                            if(!mirror_flushed_parameters(parameter_feedback,host_frontier,restart_frontier)) return false;
                            instance.publish_parameter_feedback(parameter_feedback);
                        }
                        for(size_t n=0;n<applying_edit_count;++n) complete_edit(applying_edits[n]);
                        return true;
                    };
                    // Explicit host input uses the same parameter-only SDK
                    // exchange in both epochs. Only the non-PCM request waits
                    // for the main lane to mirror values before acknowledging.
                    const auto flush_parameters=[&](const wire::Packet& packet,bool idle)->uint32_t {
                        const auto acknowledge=[&](uint8_t disposition) {
                            std::unique_lock<std::mutex> lock(startup_mutex);
                            flush_operation=packet.capture_operation;flush_disposition=disposition;
                            flush_while_idle=idle;epoch_stage=FlushRequested;
                            startup_changed.notify_all();wake_main();startup_changed.wait(lock,[&]{return epoch_stage==FlushSent || worker_failure.load();});
                            if(idle) epoch_stage=Idle;
                            return worker_failure.load();
                        };
                        const auto expected=packet.expected_editor_admission;
                        instance.refresh_processing_parameters(processing_parameters);
                        if(!parameter_input.reset(0,false) || !parameter_output.reset(0,true)) { error(channel,&*config,Processing);std::_Exit(Processing); }
                        bool valid=true;
                        for(size_t n=0;n<packet.parameter_count;++n) {
                            const auto& point=packet.parameters[n];const auto* info=processing_parameters.find(point.id);
                            if(!info || (info->flags&(ParameterInfo::kIsReadOnly|ParameterInfo::kIsHidden)) ||
                                !parameter_input.input(point.id,0,point.normalized)) valid=false;
                        }
                        // A guarded batch has one admission point. A callback
                        // admitted afterward remains queued for a later SDK
                        // turn and wins over feedback stamped at this point.
                        if(expected && (!valid || instance.pending_parameter_edits() ||
                                        instance.editor_admission_sequence_on_worker()!=*expected)) {
                            flushed_values={};
                            return acknowledge(2);
                        }
                        if(!valid || (!expected && !stage_edits())) return ProtocolFailure;
                        if(expected) applying_edit_count=0;
                        if(!parameter_input.begin_sdk() || !parameter_output.begin_sdk()) { error(channel,&*config,Processing);std::_Exit(Processing); }
                        ProcessData flush{};flush.processMode=process_mode;flush.symbolicSampleSize=kSample32;
                        flush.inputParameterChanges=parameter_input.size()?&parameter_input:nullptr;flush.outputParameterChanges=&parameter_output;
                        phase.store(2,std::memory_order_release);
                        const auto host_frontier=expected.value_or(instance.editor_frontier_on_worker());
                        const auto restart_frontier=instance.value_restart_frontier_on_worker();
                        const auto result=idle?instance.flush_idle(flush):instance.flush_stopped(flush);
                        const bool input_returned=parameter_input.end_sdk(),output_returned=parameter_output.end_sdk();
                        if(!input_returned || !output_returned) { error(channel,&*config,Processing);std::_Exit(Processing); }
                        if(result!=hex_instance::FlushResult::Applied && result!=hex_instance::FlushResult::Empty) return Processing;
                        flushed_values={};
                        if(!mirror_flushed_parameters(flushed_values,host_frontier,restart_frontier)) return ProtocolFailure;
                        for(size_t n=0;n<applying_edit_count;++n) complete_edit(applying_edits[n]);
                        return acknowledge(result==hex_instance::FlushResult::Applied?1:0);
                    };
                    uint64_t idle_flushes=0;
                    const auto page_reply=[&](const wire::Packet& request,bool poll) {
                        return send_page_reply(channel,*config,blocks,frames,request,poll,audio_page_operation);
                    };
                    wire::Packet packet{};
                    hex_instance::InputNotes input_notes;
                    hex_instance::OutputNotes output_notes;
                    hex_instance::HeldInputNotes held_notes;
                    std::array<float,wire::max_frames> left{},right{},aux_left{},aux_right{},output_left{},output_right{};
                    float* input_pointers[]={left.data(),right.data()};float* output_pointers[]={output_left.data(),output_right.data()};
                    AudioBusBuffers input{},output{};
                    input.numChannels=instance.configuration()->input_channels;output.numChannels=config->outputs;
                    const auto input_silence=config->inputs?0u:(uint64_t{1}<<input.numChannels)-1;
                    input.channelBuffers32=input_pointers;output.channelBuffers32=output_pointers;
                    ProcessData data{};data.processMode=process_mode;data.symbolicSampleSize=kSample32;
                    data.numInputs=input.numChannels?1:0;data.numOutputs=1;data.inputs=data.numInputs?&input:nullptr;data.outputs=&output;
                    const auto release_held_notes=[&] {
                        const auto count=held_notes.release_into(packet.notes);
                        if(!count) return true;
                        instance.refresh_processing_parameters(processing_parameters);
                        if(!parameter_output.reset(1,true) || !parameter_output.begin_sdk() ||
                            !input_notes.begin(packet.notes,count)) return false;
                        left[0]=0;right[0]=0;output_left[0]=0;output_right[0]=0;
                        input.silenceFlags=input_silence;output.silenceFlags=0;
                        ProcessContext stopped{};stopped.sampleRate=config->rate;
                        auto release=data;
                        release.numSamples=1;release.processContext=&stopped;
                        release.inputEvents=&input_notes;
                        const auto output_channels=instance.event_output_channels();
                        // A quiescent release has no PCM reply. Refuse renewal if the
                        // processor emits an event that cannot be delivered to the graph.
                        if(output_channels && !output_notes.begin(1,output_channels,0)) return false;
                        release.outputEvents=output_channels?&output_notes:nullptr;
                        release.inputParameterChanges=nullptr;release.outputParameterChanges=&parameter_output;
                        const auto restart_frontier=instance.value_restart_frontier_on_worker();
                        const bool processed=instance.process(release);
                        const bool parameters_returned=parameter_output.end_sdk(), notes_returned=input_notes.end();
                        const bool outputs_returned=!output_channels || output_notes.end();
                        if(!processed || !parameters_returned || !notes_returned || !outputs_returned ||
                            (output_channels && !output_notes.valid())) return false;
                        for(size_t index=0;index<parameter_output.size();++index) {
                            hex_instance::ParameterPoint point{};
                            if(!parameter_output.point(index,point)) return false;
                            const auto sequence=feedback_sequence(point.id,std::nullopt,false,restart_frontier);
                            if(!sequence) return false;
                            if(sequence->editor_input) continue;
                            if(!parameter_feedback.put(point.id,point.normalized,sequence->sequence,sequence->editor_input)) return false;
                        }
                        return true;
                    };
                    // A live SDK failure waits only for the next serialized
                    // request to report its error, without another DSP call.
                    // This keeps the failure reply paired with that exchange
                    // instead of racing a later write against child exit.
                    WorkerDeadline deadline(*config,try_worker_deadline);
                    const auto flush_pending_feedback_to_main=[&] {
                        instance.publish_parameter_feedback(parameter_feedback);
                        parameter_feedback_pending.store(parameter_feedback.count!=0,std::memory_order_release);
                        if(page_stage.load(std::memory_order_acquire)==PageFeedbackPending && !parameter_feedback.count) {
                            page_stage.store(PageRequested,std::memory_order_release);
                            wake_main();
                        }
                        if(live_stage.load(std::memory_order_acquire)==LiveFeedbackPending && !parameter_feedback.count && !instance.pending_parameter_edits()) {
                            live_stage.store(LiveRequested,std::memory_order_release);
                            wake_main();
                        }
                    };
                    while(started && (!worker_failure.load() || live_stage.load(std::memory_order_acquire)==LiveFailed || page_stage.load(std::memory_order_acquire)==PageFailed)) {
                        phase.store(1,std::memory_order_release); // receiving a complete frame
                        worker_in_poll.store(true,std::memory_order_release);
                        deadline.before_read(channel,wake_pipe.fds[0]);
                        bool audio_ready=false;
                        while(!audio_ready) {
                            pollfd inputs[2]={{channel,POLLIN,0},{wake_pipe.fds[0],POLLIN,0}};
                            const int ready=::poll(inputs,2,-1);
                            if(ready<0 && errno==EINTR) continue;
                            if(inputs[1].revents&POLLIN) {
                                wake_pipe.drain();
                                drain_edit_boundaries();
                                flush_pending_feedback_to_main();
                                boundary_drain_seq.fetch_add(1,std::memory_order_release);
                                if(!(inputs[0].revents&(POLLIN|POLLHUP|POLLERR))) continue;
                            }
                            audio_ready=true;
                        }
                        worker_in_poll.store(false,std::memory_order_release);
                        const auto* active_shm=shm_ring.active()?&shm_ring:nullptr;
                        const auto received=packet.read(channel,*config,blocks,frames,true,nullptr,active_shm);
                        if(received==2 || received==3) { deadline.end_stream(); deadline.leave(); }
                        if(worker_failure.load()) break;
                        // A late End is not DSP work. Retire its pending
                        // custody even when the next request is save capture;
                        // retain the ordered receipt until its consumer reads.
                        drain_edit_boundaries();
                        flush_pending_feedback_to_main();
                        if(received==10 || received==11) {
                            if(!page_reply(packet,received==11)) {if(!worker_failure.load())worker_failure.store(ProtocolFailure);break;}
                            continue;
                        }
                        if(received==8) {
                            if(idle_flushes==std::numeric_limits<uint64_t>::max() || packet.capture_operation!=idle_flushes+1) {
                                worker_failure.store(ProtocolFailure);break;
                            }
                            if(const auto failure=flush_parameters(packet,true)) {worker_failure.store(failure);break;}
                            ++idle_flushes;continue;
                        }
                        if(received==9) {
                            if(packet.flush_idle_edits && !flush_idle_editor()) {worker_failure.store(Processing);break;}
                            if(!read_edit_receipts(packet)) {worker_failure.store(ProtocolFailure);break;}
                            continue;
                        }
                        if(received==6 || received==7) {
                            if(!handle_live_capture(channel,*config,blocks,frames,packet,received,audio_live_operation)) break;
                            continue;
                        }
                        if((received==2 || received==3) && live_stage.load(std::memory_order_acquire)!=LiveIdle) {
                            worker_failure.store(ProtocolFailure);break;
                        }
                        if(received==2) { worker_retiring.store(true,std::memory_order_release);normal_stop=true;break; }
                        if(received==0) std::_Exit(Cancelled); // EOF never claims cooperative close
                        if(received==3) {
                            if(packet.release_gates) {
                                // Priority Stop already dropped the old callback's output.
                                // Deliver the accepted gates' releases on this lane, with no
                                // returned audio or change to the copied PCM prefix.
                                phase.store(2,std::memory_order_release);
                                if(!release_held_notes()) { error(channel,&*config,Processing);std::_Exit(Processing); }
                            }
                            // Main's epoch handshake drains the last worker-owned
                            // observations before state capture or resume.
                            phase.store(3,std::memory_order_release);
                            if(!instance.stop_processing()) { error(channel,&*config,Quiescence);std::_Exit(Quiescence); }
                            started=false;
                            {
                                std::unique_lock<std::mutex> lock(startup_mutex);
                                epoch_stage=FactsRequested;startup_changed.notify_all();wake_main();
                                startup_changed.wait(lock,[&]{return epoch_stage==FactsSent || worker_failure.load();});
                            }
                            if(worker_failure.load()) break;
                            phase.store(1,std::memory_order_release);
                            auto resumed=packet.read(channel,*config,blocks,frames);
                            uint64_t captures=0,flushes=0,reactivations=0,restores=0;
                            while(resumed==5 || resumed==8 || resumed==9 || resumed==10 || resumed==11 || resumed==12 || resumed==13) {
                                if(resumed==13) {
                                    if(restores==std::numeric_limits<uint64_t>::max() ||
                                       packet.capture_operation!=restores+1 || !packet.restore_state) {
                                        worker_failure.store(ProtocolFailure);break;
                                    }
                                    phase.store(3,std::memory_order_release);
                                    {
                                        std::unique_lock<std::mutex> lock(startup_mutex);
                                        restore_operation=packet.capture_operation;
                                        pending_restore=std::move(packet.restore_state);
                                        packet.restore_state.reset();
                                        epoch_stage=RestoreRequested;
                                        startup_changed.notify_all();wake_main();
                                        startup_changed.wait(lock,[&]{return epoch_stage==RestoreSent || worker_failure.load();});
                                    }
                                    if(worker_failure.load()) break;
                                    ++restores;phase.store(1,std::memory_order_release);
                                    resumed=packet.read(channel,*config,blocks,frames);continue;
                                }
                                if(resumed==12) {
                                    if(reactivations==std::numeric_limits<uint64_t>::max() || packet.capture_operation!=reactivations+1) {
                                        worker_failure.store(ProtocolFailure);break;
                                    }
                                    phase.store(3,std::memory_order_release);
                                    {
                                        std::unique_lock<std::mutex> lock(startup_mutex);
                                        reactivate_operation=packet.capture_operation;epoch_stage=ReactivateRequested;
                                        startup_changed.notify_all();wake_main();
                                        startup_changed.wait(lock,[&]{return epoch_stage==ReactivateSent || worker_failure.load();});
                                    }
                                    if(worker_failure.load()) break;
                                    ++reactivations;phase.store(1,std::memory_order_release);
                                    resumed=packet.read(channel,*config,blocks,frames);continue;
                                }
                                if(resumed==10 || resumed==11) {
                                    if(!page_reply(packet,resumed==11)) {if(!worker_failure.load())worker_failure.store(ProtocolFailure);break;}
                                    resumed=packet.read(channel,*config,blocks,frames);continue;
                                }
                                if(resumed==9) {
                                    if(packet.flush_idle_edits || !read_edit_receipts(packet)) {worker_failure.store(ProtocolFailure);break;}
                                    resumed=packet.read(channel,*config,blocks,frames);continue;
                                }
                                if(resumed==8) {
                                    if(flushes==std::numeric_limits<uint64_t>::max() || packet.capture_operation!=flushes+1) { worker_failure.store(ProtocolFailure);break; }
                                    if(const auto failure=flush_parameters(packet,false)) {worker_failure.store(failure);break;}
                                    ++flushes;phase.store(1,std::memory_order_release);resumed=packet.read(channel,*config,blocks,frames);continue;
                                }
                                if(captures==std::numeric_limits<uint64_t>::max() || packet.capture_operation!=captures+1) {
                                    worker_failure.store(ProtocolFailure);break;
                                }
                                {
                                    std::unique_lock<std::mutex> lock(startup_mutex);
                                    capture_operation=packet.capture_operation;epoch_stage=CaptureRequested;
                                    startup_changed.notify_all();wake_main();
                                    startup_changed.wait(lock,[&]{return epoch_stage==CaptureSent || worker_failure.load();});
                                }
                                if(worker_failure.load()) break;
                                ++captures;resumed=packet.read(channel,*config,blocks,frames);
                            }
                            if(worker_failure.load()) break;
                            if(resumed==2) { normal_stop=true;break; }
                            if(resumed==0) std::_Exit(Cancelled);
                            if(resumed!=4) { worker_failure.store(ProtocolFailure);break; }
                            {
                                std::unique_lock<std::mutex> lock(startup_mutex);
                                next_graph=packet.next_graph;next_epoch=packet.next_epoch;
                                next_presentation=packet.resumed_presentation;
                                epoch_stage=ResumeRequested;startup_changed.notify_all();wake_main();
                                startup_changed.wait(lock,[&]{return epoch_stage==ResumeConfigured || worker_failure.load();});
                                if(!worker_failure.load()) processing_expression=*expression;
                            }
                            if(worker_failure.load()) break;
                            phase.store(2,std::memory_order_release);
                            started=instance.start_processing();
                            if(!started) { worker_failure.store(Resume);break; }
                            {
                                std::unique_lock<std::mutex> lock(startup_mutex);
                                epoch_stage=Restarted;startup_changed.notify_all();wake_main();
                                startup_changed.wait(lock,[&]{return epoch_stage==ResumeSent || worker_failure.load();});
                            }
                            if(worker_failure.load()) break;
                            continue;
                        }
                        if(received!=1) { worker_retiring.store(true,std::memory_order_release);worker_failure.store(ProtocolFailure);break; }
                        if(packet.request_discrete_aux!=discrete_aux_enabled) {
                            worker_retiring.store(true,std::memory_order_release);
                            worker_failure.store(ProtocolFailure);
                            break;
                        }
                        deadline.enter();
                        bool valid=true;output_right.fill(0);input.silenceFlags=input_silence;output.silenceFlags=0;
                        bool nonzero_input=false;
                        for(size_t n=0;n<packet.frames;++n) {
                            left[n]=wire::sample(packet.bytes.data()+wire::header_size+n*8);
                            right[n]=wire::sample(packet.bytes.data()+wire::header_size+n*8+4);
                            valid=valid && (config->inputs==2 || right[n]==0) && (config->inputs!=0 || left[n]==0);
                            if(trace_messages) nonzero_input|=left[n]!=0 || right[n]!=0;
                        }
                        if(packet.has_sidechain) {
                            for(size_t n=0;n<packet.frames;++n) {
                                aux_left[n]=wire::sample(packet.bytes.data()+packet.sidechain_offset+n*8);
                                aux_right[n]=wire::sample(packet.bytes.data()+packet.sidechain_offset+n*8+4);
                            }
                        }
                        const auto event_channels=instance.event_input_channels();
                        const auto output_channels=instance.event_output_channels();
                        // The wire has already validated the notes. A generator
                        // with no event bus still renders with inputEvents=null.
                        if(config->inputs && !event_channels && (packet.note_count || packet.controller_count)) valid=false;
                        if(event_channels) {
                            for (size_t n=0;n<packet.note_count;++n)
                                valid=valid && packet.notes[n].channel<event_channels;
                            for(size_t n=0;n<packet.controller_count;++n)
                                valid=valid && packet.controllers[n].channel<event_channels;
                        }
                        if(!valid) { worker_failure.store(ProtocolFailure);break; }
                        instance.refresh_processing_parameters(processing_parameters);
                        std::array<ParamID,hex_instance::PARAMETER_POINT_COUNT> skipped_stale_zero{};
                        size_t skipped_stale_zero_count=0;
                        size_t active_parameters=0;
                        for(size_t n=0;n<packet.parameter_count;++n) {
                            const auto* info=processing_parameters.find(packet.parameters[n].id);
                            const bool authored=packet.authored_parameters && (n || !packet.manual_parameter);
                            if(!info || (info->flags&(ParameterInfo::kIsReadOnly|ParameterInfo::kIsHidden))) {
                                valid=false;
                            } else if(authored && !info->accepts_authored(packet.authored_steps[n])) {
                                if(info->is_stale_authored_steps(packet.authored_steps[n])) {
                                    if(!packet.parameters[n].offset)
                                        skipped_stale_zero[skipped_stale_zero_count++]=packet.parameters[n].id;
                                    continue;
                                }
                                valid=false;
                            }
                            if(active_parameters!=n) {
                                packet.parameters[active_parameters]=packet.parameters[n];
                                packet.authored_steps[active_parameters]=packet.authored_steps[n];
                            }
                            ++active_parameters;
                        }
                        packet.parameter_count=active_parameters;
                        if(packet.dense_parameter) {
                            const auto* info=processing_parameters.find(packet.dense_id);
                            if(!info) valid=false;
                            else if(!info->accepts_authored(packet.dense_steps)) {
                                if(info->is_stale_authored_steps(packet.dense_steps)) packet.dense_parameter=false;
                                else valid=false;
                            }
                        }
                        if(!valid || (event_channels && !held_notes.stage(packet.notes,packet.note_count,
                                processing_expression.tuning,processing_expression.brightness))) {
                            worker_failure.store(ProtocolFailure);break;
                        }
                        if(!editor_touch.open_quantum(packet.editor_touch)) {
                            worker_failure.store(ProtocolFailure);break;
                        }
                        auto* touch=packet.editor_touch || editor_touch.has_restorations()?&editor_touch:nullptr;
                        if(packet.editor_touch) for(size_t n=0;n<packet.editor_touch->count;++n) {
                            const auto id=packet.editor_touch->targets[n].parameter;
                            const auto* info=processing_parameters.find(id);
                            if(!info || !info->accepts_authored(static_cast<uint32_t>(info->steps)) ||
                                (packet.manual_parameter && packet.parameters[0].id==id)) valid=false;
                        }
                        std::array<hex_instance::ParameterPoint,hex_instance::HOST_EDIT_COUNT> restore_bases{};
                        size_t restore_base_count=0;
                        editor_touch.each_restoration([&](const auto& target,bool ended_in_scope) {
                            if(target.reading && packet.authored_parameters) {
                                for(size_t n=packet.manual_parameter?1:0;n<packet.parameter_count;++n) {
                                    const auto& point=packet.parameters[n];
                                    if(point.offset) break;
                                    if(point.id==target.parameter) return;
                                }
                                for(size_t n=0;n<skipped_stale_zero_count;++n)
                                    if(skipped_stale_zero[n]==target.parameter) return;
                            }
                            if(target.reading && ended_in_scope) valid=false;
                            restore_bases[restore_base_count++]={0,target.parameter,target.base};
                        });
                        if(!valid || restore_base_count>hex_instance::PARAMETER_POINT_COUNT-packet.parameter_count) {
                            worker_failure.store(ProtocolFailure);break;
                        }
                        // Each transport context starts an SDK call, but the
                        // copied exchange and its reply remain one quantum.
                        const auto dense=packet.dense_parameter?std::optional{packet.dense_id}:std::nullopt;
                        packet.reply_parameter_count=0;
                        size_t next_note=0,next_parameter=0,next_controller=0;
                        for(size_t slice=0;slice<=packet.timing_change_count;++slice) {
                            const size_t first=slice?packet.timing_changes[slice-1].offset:0;
                            const size_t end=slice<packet.timing_change_count?packet.timing_changes[slice].offset:packet.frames;
                            const auto width=static_cast<int32_t>(end-first);
                            if(!parameter_input.reset(width,false) || !parameter_output.reset(width,true)) {
                                error(channel,&*config,Processing);std::_Exit(Processing);
                            }
                            // Explicit authored, restored and editor values take precedence at
                            // the same sample. A dense lane owns its parameter at every sample.
                            while(next_controller<packet.controller_count && packet.controllers[next_controller].offset<end) {
                                const auto& point=packet.controllers[next_controller++];
                                const auto id=processing_parameters.assignments[point.channel][point.controller];
                                if(event_channels && id && dense!=id && (!touch || !touch->masks(*id)) &&
                                    !parameter_input.input(*id,point.offset-static_cast<int32>(first),point.normalized)) valid=false;
                            }
                            while(next_parameter<packet.parameter_count && static_cast<size_t>(packet.parameters[next_parameter].offset)<end) {
                                const auto& point=packet.parameters[next_parameter++];
                                if((!touch || !touch->masks(point.id)) &&
                                    !parameter_input.input(point.id,point.offset-static_cast<int32_t>(first),point.normalized)) valid=false;
                            }
                            if(!slice) for(size_t n=0;n<restore_base_count;++n) {
                                const auto& point=restore_bases[n];
                                if(!parameter_input.input(point.id,0,point.normalized)) valid=false;
                            }
                            if(!valid || (!slice && !stage_edits(packet.parameter_count-next_parameter,
                                packet.parameters.data()+next_parameter,touch,dense))) {
                                worker_failure.store(ProtocolFailure);break;
                            }
                            if(packet.dense_parameter &&
                                !parameter_input.input_dense(packet.dense_id,packet.dense_values.data()+first,
                                    static_cast<size_t>(width))) {
                                worker_failure.store(ProtocolFailure);break;
                            }
                            const size_t first_note=next_note;
                            while(next_note<packet.note_count && static_cast<size_t>(packet.notes[next_note].offset)<end)
                                ++next_note;
                            auto* slice_context=slice?&packet.timing_changes[slice-1].context:(packet.context?&*packet.context:nullptr);
                            if(!parameter_input.begin_sdk() || !parameter_output.begin_sdk() ||
                                (event_channels && !input_notes.begin(packet.notes,next_note-first_note,
                                    first_note,static_cast<int32_t>(first),slice_context))) {
                                error(channel,&*config,Processing);std::_Exit(Processing);
                            }
                            float* slice_inputs[]={left.data()+first,right.data()+first};
                            float* slice_outputs[]={output_left.data()+first,output_right.data()+first};
                            auto slice_input=input,slice_output=output;
                            slice_input.channelBuffers32=slice_inputs;slice_output.channelBuffers32=slice_outputs;
                            auto window=data;
                            window.inputs=window.numInputs?&slice_input:nullptr;window.outputs=&slice_output;
                            window.inputParameterChanges=parameter_input.size()?&parameter_input:nullptr;
                            window.outputParameterChanges=&parameter_output;
                            window.inputEvents=event_channels?&input_notes:nullptr;
                            if(output_channels && !output_notes.begin(width,output_channels,
                                hex_instance::OUTPUT_NOTE_COUNT-packet.output_event_count)) {
                                worker_failure.store(Processing);break;
                            }
                            window.outputEvents=output_channels?&output_notes:nullptr;
                            window.processContext=slice_context;
                            window.numSamples=width;phase.store(2,std::memory_order_release);
                            const auto host_frontier=instance.editor_frontier_on_worker();
                            const auto restart_frontier=instance.value_restart_frontier_on_worker();
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
                            const bool observed_slice=slice_clock.begin(*config,blocks,frames,slice,first,static_cast<size_t>(width));
#endif
                            const float* slice_aux_left=packet.has_sidechain?aux_left.data()+first:nullptr;
                            const float* slice_aux_right=packet.has_sidechain?aux_right.data()+first:nullptr;
                            const bool multi_slice=packet.timing_change_count!=0;
                            hex_instance::AuxiliaryOutputBlock discrete_target{};
                            hex_instance::AuxiliaryOutputBlock* discrete_ptr=nullptr;
                            if(discrete_aux_enabled) {
                                discrete_target.frames=discrete_aux_capacity
                                    ? (multi_slice?discrete_aux_slice_storage.get():discrete_aux_storage.get())
                                    : nullptr;
                                discrete_target.capacity=discrete_aux_capacity;
                                discrete_ptr=&discrete_target;
                            }
                            const bool processed=instance.process(window,packet.observe_sdk_timing?&packet.sdk_process_ns:nullptr,
                                slice_aux_left,slice_aux_right,packet.observe_thread_cpu?&packet.sdk_thread_cpu_ns:nullptr,
                                discrete_ptr);
                            if(processed && discrete_aux_enabled && multi_slice && discrete_aux_bus_count>0) {
                                for(int32 bus=0;bus<discrete_aux_bus_count;++bus) {
                                    std::copy_n(
                                        discrete_aux_slice_storage.get()+static_cast<size_t>(bus)*static_cast<size_t>(width),
                                        static_cast<size_t>(width),
                                        discrete_aux_storage.get()+static_cast<size_t>(bus)*static_cast<size_t>(packet.frames)+first);
                                }
                            }
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
                            slice_clock.end(observed_slice,processed);
#endif
                            // No SDK stop/unload beneath a retained borrowed queue.
                            const bool input_returned=parameter_input.end_sdk(),output_returned=parameter_output.end_sdk();
                            const bool notes_returned=!event_channels || input_notes.end();
                            const bool emitted_returned=!output_channels || output_notes.end();
                            if(!input_returned || !output_returned || !notes_returned || !emitted_returned) {
                                error(channel,&*config,Processing);std::_Exit(Processing);
                            }
                            if(!processed || (output_channels && !packet.append_output_slice(first,output_notes))) {
                                worker_failure.store(Processing);break;
                            }
                            // Mirror the latest chronological value per ID. DSP
                            // feedback wins a tie, never a later host point.
                            size_t incoming=0,outgoing=0;
                            while(incoming<parameter_input.size() || outgoing<parameter_output.size()) {
                                hex_instance::ParameterPoint output_point{},input_point{};
                                if(incoming<parameter_input.size() && !parameter_input.point(incoming,input_point)) {valid=false;break;}
                                if(outgoing<parameter_output.size() && !parameter_output.point(outgoing,output_point)) {
                                    valid=false;break;
                                }
                                const bool use_input=incoming<parameter_input.size() &&
                                    (outgoing==parameter_output.size() || input_point.offset<=output_point.offset);
                                const auto point=use_input?input_point:output_point;
                                if(use_input) ++incoming;else ++outgoing;
                                // Native edits enter at quantum offset zero.
                                // A later authored input replaces the sequence.
                                std::optional<uint64> input_sequence;
                                bool editor_input=false;
                                if(use_input) {
                                    const auto editor_sequence=first || point.offset || point.id==dense?0:staged_editor_sequence(point.id);
                                    input_sequence=editor_sequence?editor_sequence:host_frontier;
                                    editor_input=editor_sequence!=0;
                                }
                                const auto sequence=feedback_sequence(point.id,input_sequence,editor_input,restart_frontier);
                                if(!sequence) {valid=false;break;}
                                if(!use_input && sequence->editor_input) continue;
                                if(!parameter_feedback.put(point.id,point.normalized,sequence->sequence,sequence->editor_input)) valid=false;
                            }
                            if(!valid || !packet.append_parameter_reply(first,parameter_output)) {
                                worker_failure.store(ProtocolFailure);break;
                            }
                        }
                        if(worker_failure.load()) break;
                        for(size_t n=0;n<packet.frames;++n) {
                            wire::sample(packet.bytes.data()+wire::header_size+n*8,output_left[n]);
                            wire::sample(packet.bytes.data()+wire::header_size+n*8+4,output_right[n]);
                        }
                        if(touch) packet.editor_restore=editor_touch.processed();
                        if(packet.observe_editor_pcm) {
                            const bool group=packet.editor_touch && packet.editor_touch->count>1;
                            // An overwritten offset-zero value never entered
                            // the SDK, even though its editor callback was consumed.
                            for(size_t n=0;n<applying_edit_count;++n) {
                                const auto& edit=applying_edits[n];
                                if(edit.kind==hex_instance::Perform && edit.id!=dense && last_editor_edit(edit.id)==n &&
                                    (!group || editor_capture[n]) && !packet.append_editor_perform(edit)) {
                                    worker_failure.store(ProtocolFailure);break;
                                }
                            }
                            if(worker_failure.load()) break;
                        }
                        for(size_t n=0;n<applying_edit_count;++n) complete_edit(applying_edits[n]);
                        flush_pending_feedback_to_main();
                        if(discrete_aux_enabled) {
                            packet.reply_discrete_aux_bus_count=static_cast<uint8_t>(discrete_aux_bus_count);
                            packet.reply_discrete_aux_active_mask=discrete_aux_active_mask;
                            packet.reply_discrete_aux_frames=discrete_aux_storage.get();
                        }
                        blocks_atomic.store(blocks+1,std::memory_order_release);
                        if(!packet.write(channel,active_shm)) { worker_failure.store(Cancelled);break; }
                        deadline.pcm_replied();
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
                        slice_clock.replied(blocks);
#endif
                        ++blocks;frames+=packet.frames;
                        pcm_since_main_pump.store(true,std::memory_order_relaxed);
                        if(trace_messages) {
                            diagnostic_pcm_blocks.store(blocks,std::memory_order_relaxed);
                            if(nonzero_input) diagnostic_nonzero_input_blocks.fetch_add(1,std::memory_order_relaxed);
                        }
                    }
                    deadline.leave();
                    if(worker_failure.load()) error(channel,&*config,worker_failure.load());
                    // Never stop/deactivate/unload beneath a main-lane capture,
                    // even on malformed PCM, EOF or a foreign processing fault.
                    if(live_stage.load(std::memory_order_acquire)!=LiveIdle || page_stage.load(std::memory_order_acquire)!=PageIdle)
                        std::_Exit(worker_failure.load()?(worker_failure.load()&0xFF):Cancelled);
                    phase.store(3,std::memory_order_release); // foreign stopping may also refuse/hang
                    if(started && !instance.stop_processing()) worker_failure.store(Teardown);
                } catch(...) {
                    // A foreign exception gives no successful-stage evidence.
                    // Retire this process without stop/deactivate/release/unload.
                    error(channel,&*config,Unexpected);std::_Exit(Unexpected);
                }
                done.store(true,std::memory_order_release);
                if(control_channel>=0) ::shutdown(control_channel,SHUT_RDWR);
                wake_main();
            });
            // Ready means the actual worker's fallible setProcessing succeeded,
            // not merely that a control-side configuration was copied.
            while(!startup.load(std::memory_order_acquire)) {
                if(peer_closed(channel)) std::_Exit(Cancelled);
                CFRunLoopRunInMode(kCFRunLoopDefaultMode,0.001,true);
            }
            if(instance.host_refusals()) worker_failure.store(HostControl);
            accepted=startup.load(std::memory_order_acquire)==1 && !worker_failure.load() && wire::send(channel,"HXVIRD06",hello);
            if(!accepted && !worker_failure.load()) worker_failure.store(Cancelled);
            { std::lock_guard<std::mutex> lock(startup_mutex);go=true;startup_changed.notify_all(); }
            std::thread control_thread;
            if(accepted && control_channel>=0) {
                control_thread=std::thread([&] {
                    if(!offline) (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED,0);
                    std::unique_ptr<wire::Packet> control_packet(new(std::nothrow) wire::Packet{});
                    if(!control_packet) { control_failure(HostControl); return; }
                    wire::Config control_config=*config;
                    while(!done.load(std::memory_order_acquire)) {
                        const auto received=control_packet->read(control_channel,control_config,0,0,false,&live_binding);
                        control_config.binding[2]=control_packet->request_graph;
                        control_config.binding[3]=control_packet->request_epoch;
                        if(received==0) break;
                        const bool pending_page_fail=received==11 && page_stage.load(std::memory_order_acquire)==PageFailed;
                        const bool pending_live_fail=received==7 && live_stage.load(std::memory_order_acquire)==LiveFailed;
                        if(worker_failure.load() && !pending_page_fail && !pending_live_fail) {
                            error(control_channel,&control_config,worker_failure.load());
                            break;
                        }
                        if(received<0) {
                            control_failure(ProtocolFailure);
                            error(control_channel,&control_config,ProtocolFailure);
                            break;
                        }
                        if(received==10 || received==11) {
                            if(received==11 && page_stage.load(std::memory_order_acquire)==PageFeedbackPending &&
                                worker_in_poll.load(std::memory_order_acquire)) {
                                wake_pipe.signal();
                            }
                            if(!send_page_reply(control_channel,control_config,control_packet->request_sequence,
                                control_packet->request_frame,*control_packet,received==11,control_page_operation)) {
                                const auto code=worker_failure.load()?worker_failure.load():ProtocolFailure;
                                control_failure(code);
                                error(control_channel,&control_config,code);
                                break;
                            }
                            continue;
                        }
                        if(received==6 || received==7) {
                            if(received==7 && live_stage.load(std::memory_order_acquire)==LiveFeedbackPending &&
                                worker_in_poll.load(std::memory_order_acquire)) {
                                wake_pipe.signal();
                            }
                            if(!handle_live_capture(control_channel,control_config,control_packet->request_sequence,
                                control_packet->request_frame,*control_packet,received,control_live_operation)) {
                                const auto code=worker_failure.load()?worker_failure.load():ProtocolFailure;
                                error(control_channel,&control_config,code);
                                break;
                            }
                            continue;
                        }
                        if(received==9) {
                            if(instance.ready_parameter_edits()>0 &&
                                worker_in_poll.load(std::memory_order_acquire)) {
                                const auto before=boundary_drain_seq.load(std::memory_order_acquire);
                                wake_pipe.signal();
                                if(completed_edits_ring.size()==0) {
                                    const auto deadline_at=std::chrono::steady_clock::now()+std::chrono::milliseconds(2);
                                    while(boundary_drain_seq.load(std::memory_order_acquire)==before &&
                                        worker_in_poll.load(std::memory_order_acquire) &&
                                        std::chrono::steady_clock::now()<deadline_at) {
                                        std::this_thread::sleep_for(std::chrono::microseconds(50));
                                    }
                                }
                            }
                            if(!send_edit_receipts(control_channel,control_config,0,0,*control_packet,control_edit_query_operation)) {
                                const auto code=worker_failure.load()?worker_failure.load():ProtocolFailure;
                                control_failure(code);
                                error(control_channel,&control_config,code);
                                break;
                            }
                            continue;
                        }
                    }
                });
            }
            // Pump the helper main lane, never the Hex callback. Unsupported
            // restart/control requests cannot be silently acknowledged as applied.
            // Foreign timers and controller calls can also autorelease work
            // on turns that do not visit the editor's AppKit event pump.
            auto next_message_report=std::chrono::steady_clock::now();
            next_message_report=std::chrono::steady_clock::time_point::min();
            constexpr auto quiet_pcm_window=std::chrono::milliseconds(40);
            constexpr double quiet_main_wait=0.008;
            const double pcm_only_wait=std::clamp(config->maximum/config->rate/3.0,0.001,0.002);
            auto active_pcm_until=std::chrono::steady_clock::now()+quiet_pcm_window;
            std::optional<std::chrono::steady_clock::time_point> retirement_deadline;
            const auto may_cancel_closed_peer=[&] {
                if(!worker_retiring.load(std::memory_order_acquire)) return true;
                const auto now=std::chrono::steady_clock::now();
                // Give an already admitted terminal reply a bounded chance to
                // finish; a hung foreign stop cannot hold a closed peer forever.
                if(!retirement_deadline) retirement_deadline=now+std::chrono::milliseconds(250);
                return now>=*retirement_deadline;
            };
            while(!done.load(std::memory_order_acquire)) @autoreleasepool {
                try {
                    if(trace_messages) {
                        const auto now=std::chrono::steady_clock::now();
                        if(now>=next_message_report) {
                            if(const auto* trace=instance.message_diagnostics_on_control())
                                report_message_activity(*config,editor.is_open(),*trace,
                                    diagnostic_pcm_blocks.load(std::memory_order_relaxed),
                                    diagnostic_nonzero_input_blocks.load(std::memory_order_relaxed));
                            next_message_report=now+std::chrono::seconds(2);
                        }
                    }
                    if(worker_failure.load()) {
                        // The joining worker/guardian owns terminal progress.
                        // Do not dispatch more foreign callbacks after failure.
                        // Block briefly instead of spinning, and retire on EOF
                        // unless the worker itself is receiving (it then sees
                        // EOF and finishes); a hung DSP/stop never returns.
                        if(wait_for_peer_close(channel) && phase.load(std::memory_order_acquire)!=1 &&
                            !done.load(std::memory_order_acquire)) {
                            if(may_cancel_closed_peer()) std::_Exit(Cancelled);
                            std::this_thread::sleep_for(std::chrono::milliseconds(failed_main_wait_ms));
                        }
                        continue;
                    }
                    // The worker owns active response framing. Publishing a
                    // main-lane failure lets it finish any current response
                    // before sending the terminal error; a direct main write
                    // could interleave an error header/body with PCM/receipts.
                    if(!instance.synchronize_parameter_feedback_on_control()) {
                        control_failure(runtime_host_failure(instance.host_refusals(),true));continue;
                    }
                    instance.dispatch_host_callbacks();
                    if(const auto flags=instance.host_refusals()) {
                        control_failure(runtime_host_failure(flags,false));continue;
                    }
                    if(page_stage.load(std::memory_order_acquire)==PageRequested &&
                       !observe_editor_visibility()) {
                        page_failure=0;
                        try {
                            // Acquire the exact prior worker publication even
                            // if it arrived after this main iteration's sync.
                            if(!instance.synchronize_parameter_feedback_on_control()) page_failure=HostControl;
                            else if(page_query.kind==hex_instance::READ_EDITOR_FRONTIER)
                                editor_frontier=instance.editor_admission_sequence_on_worker();
                            else if(page_query.kind==hex_instance::HOLD_EDITOR_ADMISSION) {
                                editor_admission_changed=instance.hold_editor_admission_on_control(page_query.revision);
                                if(editor_admission_changed) editor_frontier=instance.editor_admission_sequence_on_worker();
                            } else if(page_query.kind==hex_instance::RELEASE_EDITOR_ADMISSION)
                                editor_admission_changed=instance.release_editor_admission_on_control(page_query.revision);
                            else if(hex_instance::editor_request(page_query.kind)) {
                                @autoreleasepool {
                                    const bool was_open=editor.is_open();
                                    const auto kind=page_query.kind;
                                    const bool guarded=kind==hex_instance::DETACH_EDITOR_WHEN_IDLE;
                                    const auto admission=guarded?instance.begin_editor_detach_on_control():hex_instance::EditorDetachAdmission::Granted;
                                    const bool allowed=admission==hex_instance::EditorDetachAdmission::Granted;
                                    struct DetachGuard {
                                        decltype(instance)& owner;
                                        bool held;
                                        ~DetachGuard() { if(held) owner.end_editor_detach_on_control(); }
                                    } guard{instance,guarded && allowed};
                                    detached_editor_position=allowed &&
                                        (kind==hex_instance::DETACH_EDITOR || guarded)?editor.position():std::nullopt;
                                    const auto placement=kind==hex_instance::REOPEN_EDITOR && page_query.id!=0?
                                        std::optional<hex_instance::EditorPosition>(hex_instance::editor_reopen_position(page_query)):
                                        std::nullopt;
                                    if(admission==hex_instance::EditorDetachAdmission::Refused)
                                        page_failure=HostControl;
                                    else if(!allowed)
                                        editor_state=hex_instance::EditorState::GestureActive;
                                    else if(kind==hex_instance::SEAL_EDITOR_EDITS)
                                        editor_edits_sealed=instance.seal_editor_edits_on_control();
                                    else if(kind==hex_instance::REOPEN_EDITOR && was_open)
                                        editor_state=hex_instance::EditorState::Open;
                                    else if(!editor.close()) page_failure=Teardown;
                                    else if(kind==hex_instance::DETACH_EDITOR || guarded)
                                        editor_state=was_open?hex_instance::EditorState::Open:hex_instance::EditorState::Closed;
                                    else if(was_open || kind==hex_instance::CLOSE_EDITOR)
                                        editor_state=hex_instance::EditorState::Closed;
                                    else if(const auto result=editor.open(instance.create_editor_on_control(),
                                        kind!=hex_instance::REOPEN_EDITOR,placement))
                                        editor_state=*result;
                                    else page_failure=Teardown;
                                }
                            } else if(!instance.parameter_page_on_control(page_query,parameter_page)) page_failure=HostControl;
                        } catch(...) {
                            if(hex_instance::editor_request(page_query.kind)) editor.quarantine();
                            page_failure=Unexpected;
                        }
                        page_stage.store(page_failure?PageFailed:PageComplete,std::memory_order_release);
                        if(page_failure) control_failure(page_failure);
                    }
                    if(worker_failure.load()) continue;
                    if(live_stage.load(std::memory_order_acquire)==LiveRequested) {
                        // Admission observes only that instant's queue. Main
                        // callbacks may arrive before or during SDK capture.
                        // Discard that staged snapshot and retry after actual
                        // processing, never publish pre-edit component state.
                        if(instance.pending_parameter_edits()) {
                            live_stage.store(LiveFeedbackPending,std::memory_order_release);
                        } else {
                            const auto admission_revision=instance.host_callback_revision_on_control();
                            try {
                                const auto captured=instance.synchronize_parameter_feedback_on_control()?
                                    instance.capture_current_state_on_control(live_state,live_overflow):hex_instance::Instance::CaptureResult::Refused;
                                instance.dispatch_host_callbacks();
                                live_failure=captured!=hex_instance::Instance::CaptureResult::Refused && !instance.host_refusals()?0:Capture;
                                if(!live_failure && captured==hex_instance::Instance::CaptureResult::Overflow &&
                                    !instance.pending_parameter_edits() && instance.host_callback_revision_on_control()==admission_revision) {
                                    live_stage.store(LiveOverflow,std::memory_order_release);
                                } else {
                                    live_stage.store(live_failure?LiveFailed:
                                        (instance.pending_parameter_edits() || instance.host_callback_revision_on_control()!=admission_revision?
                                            LiveFeedbackPending:LiveComplete),std::memory_order_release);
                                }
                            } catch(...) { live_failure=Unexpected; }
                            if(live_failure) live_stage.store(LiveFailed,std::memory_order_release);
                        }
                        if(live_failure) {
                            // Refusal/exception cannot admit another DSP call.
                            // The original worker reports the failure at its
                            // current exchange boundary, then exits without
                            // stop/unload beneath the failed capture owner.
                            control_failure(live_failure);
                        }
                    }
                    if(worker_failure.load()) continue;
                    EpochStage stage;
                    { std::lock_guard<std::mutex> lock(startup_mutex);stage=epoch_stage; }
                    if(stage==FactsRequested) {
                        // The worker waits on this acknowledged epoch barrier;
                        // its pending value buffer is exclusively borrowed here.
                        if(!instance.publish_parameter_feedback(parameter_feedback) ||
                            !instance.synchronize_parameter_feedback_on_control()) {
                            error(channel,&*config,HostControl);std::_Exit(HostControl);
                        }
                        latency=instance.reported_latency_on_control();
                        tail=instance.reported_tail_on_control();
                        available=instance.presentation_latency_available_on_control();
                        expression=instance.note_expression_capabilities_on_control();
                        if(!latency || !tail || !available || !expression) { error(channel,&*config,Quiescence);std::_Exit(Quiescence); }
                        observed_latency=latency;
                        observed_tail=tail;
                        auto body=facts_body(*config,*latency,*tail,*available,*expression,restoration);
                        wire::number(body,blocks,8);wire::number(body,frames,8);
                        if(!wire::send(channel,"HXVIQF04",body)) std::_Exit(Cancelled);
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=FactsSent;startup_changed.notify_all();
                    } else if(stage==ReactivateRequested) {
                        try {
                            const auto covered=instance.latency_restart();
                            if(!instance.reactivate_on_control()) { error(channel,&*config,Quiescence);std::_Exit(Quiescence); }
                            latency=instance.reported_latency_on_control();
                            tail=instance.reported_tail_on_control();
                            available=instance.presentation_latency_available_on_control();
                            expression=instance.note_expression_capabilities_on_control();
                            if(!latency || !tail || !available || !expression || instance.host_refusals()) {
                                error(channel,&*config,Quiescence);std::_Exit(Quiescence);
                            }
                            observed_latency=latency;
                            observed_tail=tail;
                            instance.cover_latency_restart(covered);
                            auto body=facts_body(*config,*latency,*tail,*available,*expression,restoration);
                            wire::number(body,blocks,8);wire::number(body,frames,8);wire::number(body,reactivate_operation,8);
                            if(!wire::send(channel,"HXVIAR03",body)) std::_Exit(Cancelled);
                        } catch(...) {
                            // Foreign activation/facts have unknown side effects.
                            // Never retry teardown/release/unload beneath them.
                            error(channel,&*config,Unexpected);std::_Exit(Unexpected);
                        }
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=ReactivateSent;startup_changed.notify_all();
                    } else if(stage==RestoreRequested) {
                        try {
                            if(!pending_restore || instance.pending_parameter_edits()) {
                                error(channel,&*config,Restore);std::_Exit(Restore);
                            }
                            const bool keep_output_buses=restoration.report_output_buses;
                            const auto keep_discrete_aux_limit=restoration.discrete_aux_limit;
                            auto next_restoration=std::move(*pending_restore);
                            pending_restore.reset();
                            next_restoration.report_output_buses=keep_output_buses;
                            next_restoration.discrete_aux_limit=keep_discrete_aux_limit;
                            parameter_feedback={};
                            if(!instance.restore_quiescent_state_on_control(next_restoration.state)) {
                                error(channel,&*config,Restore);std::_Exit(Restore);
                            }
                            instance.dispatch_host_callbacks();
                            latency=instance.reported_latency_on_control();
                            tail=instance.reported_tail_on_control();
                            available=instance.presentation_latency_available_on_control();
                            expression=instance.note_expression_capabilities_on_control();
                            if(!latency || !tail || !available || !expression || instance.host_refusals()) {
                                error(channel,&*config,Restore);std::_Exit(Restore);
                            }
                            observed_latency=latency;
                            observed_tail=tail;
                            restoration=std::move(next_restoration);
                            auto body=facts_body(*config,*latency,*tail,*available,*expression,restoration);
                            wire::number(body,blocks,8);wire::number(body,frames,8);wire::number(body,restore_operation,8);
                            if(!wire::send(channel,"HXVIWR01",body)) std::_Exit(Cancelled);
                        } catch(...) {
                            error(channel,&*config,Unexpected);std::_Exit(Unexpected);
                        }
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=RestoreSent;startup_changed.notify_all();
                    } else if(stage==FlushRequested) {
                        // The original worker is waiting at this barrier. Synchronize controller values before ACK;
                        // neither flush nor mirror advances the PCM prefix.
                        auto pending=flushed_values;
                        if(!instance.publish_parameter_feedback(pending) || !instance.synchronize_parameter_feedback_on_control()) {
                            error(channel,&*config,HostControl);std::_Exit(HostControl);
                        }
                        instance.dispatch_host_callbacks();
                        if(instance.host_refusals()) { error(channel,&*config,HostControl);std::_Exit(HostControl); }
                        if(!flush_while_idle) {
                            const auto current_latency=instance.reported_latency_on_control(),current_tail=instance.reported_tail_on_control();
                            if(!current_latency || !current_tail) {
                                error(channel,&*config,HostControl);std::_Exit(HostControl);
                            }
                            // Parameters such as limiter style can change algorithmic
                            // latency/tail immediately during a stopped flush. Keep the
                            // quiescent epoch's acknowledged latency/tail intact so Resume
                            // still refuses stale facts until explicit reactivation, while
                            // Capture can read the flushed state cleanly.
                            observed_latency=current_latency;
                            observed_tail=current_tail;
                        }
                        const auto* snapshot=instance.parameter_snapshot();
                        wire::Bytes body;config->stamp(body);wire::number(body,blocks,8);wire::number(body,frames,8);
                        wire::number(body,flush_operation,8);wire::number(body,flush_disposition,1);wire::number(body,flushed_values.count,2);
                        for(uint32 n=0;n<flushed_values.count;++n) {
                            const auto id=flushed_values.at(n).id;
                            const hex_instance::ParameterSnapshot::Parameter* value=nullptr;
                            if(snapshot) for(uint32 i=0;i<snapshot->count;++i) if(snapshot->parameters[i].info.id==id) value=&snapshot->parameters[i];
                            if(!value) { error(channel,&*config,HostControl);std::_Exit(HostControl); }
                            wire::number(body,id,4);uint64_t bits=0;std::memcpy(&bits,&value->value,8);wire::number(body,bits,8);
                        }
                        if(!wire::send(channel,"HXVIFL01",body)) std::_Exit(Cancelled);
                        std::lock_guard<std::mutex> lock(startup_mutex);epoch_stage=FlushSent;startup_changed.notify_all();
                    } else if(stage==CaptureRequested) {
                        hex_instance::CapturedState current{};
                        const auto admission_revision=instance.host_callback_revision_on_control();
                        // A stopped read cannot silently process a newly
                        // admitted gesture or publish a mixed component/controller
                        // cut. Edits that keep arriving refuse only this capture
                        // (still changing); the stopped epoch stays usable.
                        bool changing=instance.pending_parameter_edits();
                        uint32_t observed=0;
                        auto captured=hex_instance::Instance::CaptureResult::Captured;
                        if(!changing) captured=instance.capture_current_state_on_control(current,observed);
                        if(captured==hex_instance::Instance::CaptureResult::Refused) { error(channel,&*config,Capture);std::_Exit(Capture); }
                        instance.dispatch_host_callbacks();
                        const auto current_latency=instance.reported_latency_on_control();
                        const auto current_tail=instance.reported_tail_on_control();
                        if(instance.host_refusals() || !current_latency || !current_tail || !observed_latency || !observed_tail || *current_latency!=*observed_latency || *current_tail!=*observed_tail) {
                            error(channel,&*config,Capture);std::_Exit(Capture);
                        }
                        changing=changing || instance.pending_parameter_edits() || instance.host_callback_revision_on_control()!=admission_revision;
                        if(changing) {
                            if(!send_still_changing(channel,*config,blocks,frames,capture_operation)) std::_Exit(Cancelled);
                            std::lock_guard<std::mutex> lock(startup_mutex);
                            epoch_stage=CaptureSent;startup_changed.notify_all();
                            continue;
                        }
                        if(captured==hex_instance::Instance::CaptureResult::Overflow) {
                            if(!send_state_overflow(channel,*config,blocks,frames,capture_operation,observed)) std::_Exit(Cancelled);
                            std::lock_guard<std::mutex> lock(startup_mutex);
                            epoch_stage=CaptureSent;startup_changed.notify_all();
                            continue;
                        }
                        wire::Bytes body;config->stamp(body);
                        wire::number(body,blocks,8);wire::number(body,frames,8);wire::number(body,capture_operation,8);
                        const auto payload=state_payload(*config,current);wire::number(body,payload.size(),4);
                        body.insert(body.end(),payload.begin(),payload.end());
                        if(!wire::send(channel,"HXVICS02",body)) std::_Exit(Cancelled);
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=CaptureSent;startup_changed.notify_all();
                    } else if(stage==ResumeRequested) {
                        // An editor seal is terminal for this actual helper.
                        // Never acknowledge an epoch that cannot accept edits.
                        if(instance.editor_edits_sealed_on_control()) { error(channel,&*config,Resume);std::_Exit(Resume); }
                        if(instance.latency_restart()) { error(channel,&*config,Quiescence);std::_Exit(Quiescence); }
                        supplied=next_presentation;
                        presentation=apply_presentation(instance,*available,supplied);
                        if(!presentation) { error(channel,&*config,Presentation);std::_Exit(Presentation); }
                        const auto current_latency=instance.reported_latency_on_control();
                        const auto current_tail=instance.reported_tail_on_control();
                        if(!current_latency || !current_tail || *current_latency!=*latency || *current_tail!=*tail || instance.host_refusals()) {
                            error(channel,&*config,Presentation);std::_Exit(Presentation);
                        }
                        if(instance.latency_restart()) { error(channel,&*config,Quiescence);std::_Exit(Quiescence); }
                        // The old input/reply sequence is quiescent. Only this
                        // acknowledged transition changes its wire binding;
                        // no old queued request is accepted under the new one.
                        config->binding[2]=next_graph;config->binding[3]=next_epoch;
                        live_binding.store(next_graph,next_epoch);
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=ResumeConfigured;startup_changed.notify_all();
                    } else if(stage==Restarted) {
                        auto body=facts_body(*config,*latency,*tail,*available,*expression,restoration);
                        wire::number(body,blocks,8);wire::number(body,frames,8);
                        presentation_receipt(body,*presentation,supplied);
                        if(!wire::send(channel,"HXVIRR04",body)) std::_Exit(Cancelled);
                        std::lock_guard<std::mutex> lock(startup_mutex);
                        epoch_stage=ResumeSent;startup_changed.notify_all();
                    }
                    if(peer_closed(channel) && phase.load(std::memory_order_acquire)!=1 && !done.load(std::memory_order_acquire) && may_cancel_closed_peer()) {
                        // EOF is cancellation, not the graceful HXVE terminal.
                        // Retire the isolated process rather than wait on hung DSP
                        // or unload code beneath its processing thread.
                        std::_Exit(Cancelled);
                    }
                    try {
                        if(!editor.pump(reserve_space,[&] { guardian.send_transport_press(); }))
                            control_failure(Teardown);
                    } catch(...) {
                        editor.quarantine();
                        control_failure(Unexpected);
                    }
                    // AppKit and admitted control work use the fast cadence.
                    // With PCM only, bound the main-lane wait relative to the
                    // admitted quantum. The worker still receives PCM directly.
                    const auto now=std::chrono::steady_clock::now();
                    if(pcm_since_main_pump.exchange(false,std::memory_order_relaxed))
                        active_pcm_until=now+quiet_pcm_window;
                    const bool busy=editor.is_open() || stage!=Idle ||
                        page_stage.load(std::memory_order_acquire)!=PageIdle ||
                        live_stage.load(std::memory_order_acquire)!=LiveIdle;
                    const double wait=busy ? 0.001 :
                        (now<active_pcm_until ? pcm_only_wait : quiet_main_wait);
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode,wait,true);
                } catch(...) { control_failure(Unexpected); }
            }
            worker.join();
            if(control_channel>=0) ::shutdown(control_channel,SHUT_RDWR);
            if(control_thread.joinable()) control_thread.join();
            failure=worker_failure.load()&0xFF;
#if defined(HEX_ORIGINAL_SLICE_CLOCK_OBSERVATION)
            if(normal_stop && !failure) slice_clock.publish_after_join();
#endif
            if(!failure && (!instance.publish_parameter_feedback(parameter_feedback) ||
                !instance.synchronize_parameter_feedback_on_control() || instance.host_refusals())) failure=HostControl;
        } catch(const Refusal&) {
            error(channel,config?&*config:nullptr,failure);
        } catch(...) {
            if(module.native_attempted) {
                error(channel,config?&*config:nullptr,Unexpected);std::_Exit(Unexpected);
            }
            error(channel,config?&*config:nullptr,failure);
        }
        // A private offline instance has no reusable SDK state or editor.
        // After an exact normal stop, successful SDK processing stop and
        // worker join, exit with the complete PCM prefix. Keep the module and
        // objects mapped through process exit, including the autorelease pool.
        // Processing, stop, and controller failures still take the refusal path.
        if(offline && normal_stop && !failure && config) {
            const bool sent=send_retirement(channel,*config,blocks,frames,0,true,false);
            ::close(channel);
            std::_Exit(sent?0:ProtocolFailure);
        }
        try { if(editor.close()) closing=instance.close_for_retirement(normal_stop && !failure); } catch(...) {}
    }
    @autoreleasepool {
        bool unloaded=false;
        try { if(closing==CloseResult::Closed) unloaded=module.close(); } catch(...) {}
        // A successful stop can leave a foreign host reference alive. Keep
        // its host pool and module mapped and let the OS reclaim both on exit.
        const bool process_only=closing==CloseResult::RetainedHost && normal_stop && !failure;
        const bool closed=closing==CloseResult::Closed || process_only;
        if(!closed || (!unloaded && !process_only)) failure=Teardown;
        const bool terminal_sent=config && send_retirement(channel,*config,blocks,frames,failure,closed,unloaded);
        ::close(channel);
        if(process_only) std::_Exit(terminal_sent?0:ProtocolFailure);
        return failure==0 && normal_stop && closed && unloaded?0:static_cast<int>(failure?failure:ProtocolFailure);
    }
}
