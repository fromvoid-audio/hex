// Native-helper host context. Bounded metadata transactions are not graph/DSP ACKs.
#pragma once
#include "macos_host_messages.hpp"
#include "pluginterfaces/vst/ivsteditcontroller.h"
#include "pluginterfaces/vst/ivsthostapplication.h"
#include "pluginterfaces/vst/ivstmidicontrollers.h"
#include <CommonCrypto/CommonDigest.h>
#include <os/log.h>
#include <algorithm>
#include <limits>
#include <memory>
#include <new>
#include <utility>

namespace hex_instance {
// Rich metadata lives in the helper. This bound admits large modular
// instruments and controllers exposing full per-channel MIDI mappings.
inline constexpr size_t HOST_PARAMETER_COUNT=8192;
// Bounded controller-feedback storage accommodates a full input+output
// parameter block (128 sparse + 1 dense input + 128 distinct outputs) plus
// multi-slice / unconsumed-block headroom without heap allocation.
inline constexpr size_t HOST_FEEDBACK_COUNT=512;
inline constexpr size_t HOST_RESTART_COUNT=8;
// A single native editor event can synchronously report a group of gestures.
// Reserve the burst on main without changing PCM handoff or receipt sizes.
inline constexpr size_t HOST_REQUEST_COUNT=256;
inline constexpr size_t HOST_PRIOR_STEP_COUNT=4;
inline bool supports_authored_parameter_flags(int32 flags) {
    constexpr uint32 supported=ParameterInfo::kCanAutomate|ParameterInfo::kIsWrapAround|
        ParameterInfo::kIsList|ParameterInfo::kIsBypass;
    const auto bits=static_cast<uint32>(flags);
    return (bits&ParameterInfo::kCanAutomate) && !(bits&~supported);
}
// A disengaged entry means the controller supplies no assignment for bus 0.
using ChannelAssignments=std::array<std::optional<ParamID>,kCountCtrlNumber>;
using InstrumentAssignments=std::array<ChannelAssignments,16>;
struct ParameterSnapshot {
    InstrumentAssignments assignments{};
    struct Parameter {
        ParameterInfo info{};
        ParamValue value=0;
        uint32 sorted_slot=0;
        uint64 editor_sequence=0;
        uint64 feedback_floor=0;
        std::array<int32,HOST_PRIOR_STEP_COUNT> prior_steps{};
        uint8_t prior_step_count=0;
        void record_prior_steps(int32 step_count) {
            for(uint8_t n=0;n<prior_step_count;++n) if(prior_steps[n]==step_count) return;
            if(prior_step_count<prior_steps.size()) { prior_steps[prior_step_count++]=step_count; return; }
            for(size_t n=1;n<prior_steps.size();++n) prior_steps[n-1]=prior_steps[n];
            prior_steps[prior_steps.size()-1]=step_count;
        }
    };
    // Rich strings belong to the main SDK lane. Allocate only the validated
    // count, retaining the previous inventory until a full refresh succeeds.
    std::unique_ptr<Parameter[]> parameters;
    // Control-side enumeration indices in ID order. Rich descriptors retain SDK order.
    std::unique_ptr<uint32[]> by_id;
    uint32 count=0;
    uint64 revision=0;
    std::array<unsigned char,32> descriptor_signature{};
    std::optional<uint32> index_for_id(ParamID id) const {
        if(!count || !by_id || !parameters) return std::nullopt;
        const auto* begin=by_id.get();
        const auto* end=begin+count;
        const auto* found=std::lower_bound(begin,end,id,
            [&](uint32 index,ParamID target) { return parameters[index].info.id<target; });
        if(found==end || parameters[*found].info.id!=id) return std::nullopt;
        return *found;
    }
};
// Main-lane display-cache identity only. Encode validated semantic fields,
// including enumeration order, rather than SDK struct padding. Runtime values,
// edit sequences and observation revisions deliberately do not participate.
inline std::array<unsigned char,32> parameter_descriptor_signature(const ParameterSnapshot& snapshot) {
    CC_SHA256_CTX hash{};CC_SHA256_Init(&hash);
    const auto number=[&](uint64 value,size_t bytes) {
        std::array<unsigned char,8> encoded{};
        for(size_t n=0;n<bytes;++n) encoded[n]=static_cast<unsigned char>(value>>(8*n));
        CC_SHA256_Update(&hash,encoded.data(),static_cast<CC_LONG>(bytes));
    };
    const auto text=[&](const String128& value) {
        for(size_t n=0;n<128 && value[n];++n) number(static_cast<uint16>(value[n]),2);
        number(0,2);
    };
    number(1,4); // Signature encoding version, separate from the saved format.
    number(snapshot.count,4);
    for(uint32 n=0;n<snapshot.count;++n) {
        const auto& info=snapshot.parameters[n].info;
        number(info.id,4);number(static_cast<uint32>(info.flags),4);
        number(static_cast<uint32>(info.stepCount),4);number(static_cast<uint32>(info.unitId),4);
        uint64 bits=0;std::memcpy(&bits,&info.defaultNormalizedValue,8);number(bits,8);
        text(info.title);text(info.shortTitle);text(info.units);
    }
    std::array<unsigned char,32> result{};CC_SHA256_Final(result.data(),&hash);return result;
}
// Copied DSP-facing facts contain no controller pointers or strings. Main owns
// the rich snapshot; its one processing reader uses these published copies.
struct ProcessingParameterSnapshot {
    InstrumentAssignments assignments{};
    struct Parameter {
        ParamID id=0;
        int32 flags=0;
        int32 steps=0;
        std::array<int32,HOST_PRIOR_STEP_COUNT> prior_steps{};
        uint8_t prior_step_count=0;
        bool accepts_authored(uint32 expected_steps) const {
            return supports_authored_parameter_flags(flags) &&
                static_cast<uint32>(steps)==expected_steps;
        }
        bool is_stale_authored_steps(uint32 expected_steps) const {
            if(!supports_authored_parameter_flags(flags) ||
                static_cast<uint32>(steps)==expected_steps) return false;
            for(uint8_t n=0;n<prior_step_count;++n)
                if(static_cast<uint32>(prior_steps[n])==expected_steps) return true;
            return false;
        }
    };
    std::array<Parameter,HOST_PARAMETER_COUNT> parameters{};
    uint32 count=0;
    uint64 revision=0;
    void copy_from(const ProcessingParameterSnapshot& source) {
        const auto bounded=std::min<uint32>(source.count,static_cast<uint32>(parameters.size()));
        if(bounded) std::copy_n(source.parameters.data(),bounded,parameters.data());
        assignments=source.assignments;
        count=bounded;
        revision=source.revision;
    }
    const Parameter* find(ParamID id) const {
        const auto end=parameters.begin()+count;
        const auto found=std::lower_bound(parameters.begin(),end,id,
            [](const Parameter& value,ParamID target) { return value.id<target; });
        return found!=end && found->id==id?&*found:nullptr;
    }
};
// Latest processor observations, coalesced by stable ID. This is controller
// synchronization, not an authored gesture or callback-delivery acknowledgement.
struct ParameterFeedback {
    struct Value { ParamID id=0; ParamValue normalized=0; uint64 editor_sequence=0; bool editor_input=false; };
    // The per-epoch feedback obligation is independent of the inventory.
    std::array<Value,HOST_FEEDBACK_COUNT> values{};
    uint32 count=0;
    Value at(uint32 index) const { return values[index]; }
    bool put(ParamID id,ParamValue value,uint64 editor_sequence=0,bool editor_input=false) {
        if(id>0x7FFFFFFFu || !std::isfinite(value) || value<0 || value>1) return false;
        const Value next{id,value,editor_sequence,editor_input};
        for(uint32 n=0;n<count;++n) if(values[n].id==id) { values[n]=next;return true; }
        if(count==values.size()) return false;
        values[count++]=next;return true;
    }
};
inline constexpr size_t HOST_EDIT_COUNT=32;
enum EditKind : uint32 { Restart=0, Begin=1, Perform=2, End=3, GroupBegin=4, GroupEnd=5, GroupAborted=6 };
inline bool is_group_marker(uint32 kind) { return kind>=GroupBegin && kind<=GroupAborted; }
// sequence orders all main callbacks. gesture names the exact Begin sequence;
// normalized is meaningful only for Perform. A queued record is not a DSP ACK.
struct EditEvent {
    uint64 sequence=0,gesture=0;
    ParamValue normalized=0;
    ParamID id=0;
    uint32 kind=Restart;
    bool standalone_begin=false;
    // Main-only grouping before handoff. Wire receivers recover membership
    // from the explicit ordered marker records instead of a fake ParamID.
    uint64 cohort=0;
    // Inclusive unread width in the atomically published worker batch.
    size_t batch_remaining=1;
    // Main stamps the exact gesture's original Begin, even when a later
    // move belongs to a different cohort or Begin is already read on control.
    bool grouped_gesture=false;
    // Worker-only. Preserve the receipt but omit this value from PCM observation.
    bool superseded=false;
};
enum class HostDisposition { Idle, Refreshed, InvalidMetadata, NoController, Recursive, Retiring, WrongThread, Capacity, Pending, EditQueued };
enum class EditorDetachAdmission { Granted, GestureActive, Refused };
struct HostDispatch {
    uint64 sequence=0, metadata_revision=0;
    int32 flags=0;
    HostDisposition disposition=HostDisposition::Idle;
    EditEvent edit{};
};
enum HostRefusal : uint32 { WrongThread=1, UnknownRestart=2, GraphControlRequired=4,
    QueueFull=8, RecursiveRestart=16, InvalidMetadata=32, Retiring=64,
    UnsupportedCapability=128, UnsupportedEdit=256, MessagePoolFull=512, MetadataCapacity=1024, InvalidEdit=2048,
    UnknownEditParameter=1u<<12, ReadOnlyEditParameter=1u<<13, InvalidEditValue=1u<<14,
    DuplicateEditBegin=1u<<15, MissingPerformBegin=1u<<16, MissingEndBegin=1u<<17,
    FeedbackParameterMissing=1u<<18, FeedbackSetterRefused=1u<<19, FeedbackValueInvalid=1u<<20 };

// Bounded lock-free MPSC staging for commercial VST3 plug-ins that invoke
// IComponentHandler / IComponentHandler2 callbacks off the main thread (such
// as Soundtoys AutoGain or background/processing threads). Producers do zero
// locking, allocation, or logging; the main lane replays staged events in FIFO
// order through the ordinary main-thread admission rules.
inline constexpr size_t HOST_OFF_THREAD_CALLBACK_COUNT=256;
inline constexpr size_t HOST_OFF_THREAD_END_RESERVE=64;
struct OffThreadCallback {
    ParamValue value=0;
    ParamID id=0;
    uint32 kind=Restart;
};
struct OffThreadCallbackQueue {
    static_assert((HOST_OFF_THREAD_CALLBACK_COUNT&(HOST_OFF_THREAD_CALLBACK_COUNT-1))==0,
        "off-thread callback queue capacity must be a power of two");
    static_assert(HOST_OFF_THREAD_END_RESERVE<HOST_OFF_THREAD_CALLBACK_COUNT,
        "reserved end capacity must stay strictly smaller than queue capacity");
    struct Slot {
        std::atomic<uint64> turn{0};
        OffThreadCallback event{};
    };
    std::array<Slot,HOST_OFF_THREAD_CALLBACK_COUNT> slots{};
    std::atomic<uint64> write_pos{0};
    std::atomic<uint64> read_pos{0};
    std::atomic<uint32> pending_edits{0};
    std::atomic<uint32> overflow_restarts{0};
    std::atomic<uint32> seen_kinds{0};
    std::atomic<bool> logged_once{false};

    OffThreadCallbackQueue() {
        for(size_t i=0;i<HOST_OFF_THREAD_CALLBACK_COUNT;++i)
            slots[i].turn.store(i,std::memory_order_relaxed);
    }
    bool push(const OffThreadCallback& event) {
        constexpr uint64 mask=HOST_OFF_THREAD_CALLBACK_COUNT-1;
        const bool is_terminal=(event.kind==End || event.kind==GroupEnd);
        const uint64 max_occupancy=is_terminal
            ? HOST_OFF_THREAD_CALLBACK_COUNT
            : (HOST_OFF_THREAD_CALLBACK_COUNT-HOST_OFF_THREAD_END_RESERVE);
        uint64 pos=write_pos.load(std::memory_order_relaxed);
        for(;;) {
            const uint64 r=read_pos.load(std::memory_order_acquire);
            if(pos>=r && (pos-r)>=max_occupancy) return false;
            auto& slot=slots[pos&mask];
            const uint64 turn=slot.turn.load(std::memory_order_acquire);
            const int64 diff=static_cast<int64>(turn)-static_cast<int64>(pos);
            if(diff==0) {
                if(write_pos.compare_exchange_strong(
                        pos,pos+1,std::memory_order_relaxed,std::memory_order_relaxed)) {
                    slot.event=event;
                    if(event.kind!=Restart)
                        pending_edits.fetch_add(1,std::memory_order_release);
                    slot.turn.store(pos+1,std::memory_order_release);
                    return true;
                }
            } else if(diff<0) {
                return false;
            } else {
                pos=write_pos.load(std::memory_order_relaxed);
            }
        }
    }
    bool pop(OffThreadCallback& out) {
        constexpr uint64 mask=HOST_OFF_THREAD_CALLBACK_COUNT-1;
        const uint64 r=read_pos.load(std::memory_order_relaxed);
        auto& slot=slots[r&mask];
        const uint64 turn=slot.turn.load(std::memory_order_acquire);
        if(turn!=r+1) return false;
        out=slot.event;
        slot.turn.store(r+HOST_OFF_THREAD_CALLBACK_COUNT,std::memory_order_release);
        read_pos.store(r+1,std::memory_order_release);
        return true;
    }
    void complete_popped_edit(uint32 kind) {
        if(kind!=Restart) pending_edits.fetch_sub(1,std::memory_order_acq_rel);
    }
};

} // namespace hex_instance
