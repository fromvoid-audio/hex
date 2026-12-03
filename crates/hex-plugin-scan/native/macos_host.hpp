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

// One instance's control owner. Title/value refresh and ordered parameter edits
// are admitted here. IO,
// latency/reload/routing require actual graph preparation and remain explicitly
// unavailable until the product's owning runtime/bridge/PDC contracts exist.
// Callbacks acknowledge queuing rather than DSP application. When a native
// drag saturates the main FIFO, replace a superseded, undispatched value for
// that gesture. A standalone value can supersede another complete standalone
// edit. Explicit gesture boundaries and restart records are never replaced.
class Host final : public IHostApplication, public IComponentHandler, public IComponentHandler2 {
    std::atomic<uint32> references{1}, refusals{0}, tolerated_diagnostics{0};
    HostMessageDiagnostics message_trace{};
    std::unique_ptr<std::array<HostMessage,HOST_MESSAGE_COUNT>> messages;
    std::array<EditEvent,HOST_REQUEST_COUNT> requests{};
    std::array<EditEvent,HOST_EDIT_COUNT> edits{};
    std::atomic<uint64> edits_read{0},edits_written{0};
    std::atomic<uint32> pending_edits{0};
    // The serialized reader opts this instance in. Only the main SDK lane
    // admits and covers restart intent. The ordinal outlives receipt reads.
    std::atomic<bool> observes_latency_restarts{false};
    std::atomic<uint64> pending_latency_restart{0};
    std::array<ParamID,HOST_EDIT_COUNT> active_ids{};
    std::array<uint64,HOST_EDIT_COUNT> active_tokens{};
    std::array<bool,HOST_EDIT_COUNT> active_grouped{};
    size_t first=0, count=0, restart_count=0, active_count=0;
    uint64 sequence=0;
    // Main publishes accepted editor edits; the worker samples this frontier
    // before a host-authored SDK exchange. No controller pointer crosses lanes.
    std::atomic<uint64> editor_frontier{0};
    // Main-only fence for kParamValuesChanged restarts; worker samples the
    // matching atomic frontier before DSP so post-invalidation feedback applies.
    uint64 value_restart_floor=0;
    std::atomic<uint64> value_restart_frontier{0};
    // Editor admission also orders gesture and group boundaries. DSP feedback
    // retains its separate fence for the last meaningful value transition.
    std::atomic<uint64> editor_admission_sequence{0};
    const bool advertises_editor_groups;
    int16 midi_mapping_channels;
    bool controller_maps_midi=false;
    uint64 cohort=0;
    bool refused_cohort=false;
    std::array<uint64,HOST_EDIT_COUNT> cohort_gestures{};
    struct CohortValue { ParamID id=0; uint64 delivered_sequence=0; };
    std::array<CohortValue,HOST_EDIT_COUNT> cohort_values{};
    size_t cohort_value_count=0;
    size_t end_reservations() const { return active_count+(cohort?1:0); }
    std::atomic<bool> accepting{true};
    // Main-lane editor admission can close while accepted work continues to
    // dispatch and the worker drains the exact ordered receipt prefix.
    bool editor_edits_sealed=false;
    bool editor_detaching=false;
    uint64 editor_hold_ordinal=0;
    bool editor_admission_held=false;
    bool editor_admission_closed() const {
        return editor_edits_sealed || editor_detaching || editor_admission_held;
    }
    std::atomic<pthread_t> processing_thread{nullptr};
    bool dispatching=false, recursive=false, applying_feedback=false, applying_saved_state=false;
    ParameterSnapshot metadata{};
    // Two fixed copies, one main producer and one serialized processing reader.
    // Main may coalesce an unread Ready snapshot, never a Reading one. A raced
    // scan defers the existing restart request; neither lane waits or allocates.
    enum SnapshotPhase : uint8_t { Free, Writing, Ready, Reading };
    struct ProcessingSlot {
        std::atomic<uint8_t> phase{Free};
        ProcessingParameterSnapshot snapshot{};
    };
    std::array<ProcessingSlot,2> processing_snapshots{};
    struct FeedbackSlot {
        std::atomic<uint8_t> phase{Free};
        ParameterFeedback snapshot{};
    } feedback;
    static void compact_into(const ParameterSnapshot& source,ProcessingParameterSnapshot& result) {
        result.assignments=source.assignments;
        result.count=source.count;result.revision=source.revision;
        for(uint32 n=0;n<source.count;++n) {
            const auto& parameter=source.parameters[source.by_id[n]];
            result.parameters[n]={parameter.info.id,parameter.info.flags,parameter.info.stepCount,
                parameter.prior_steps,parameter.prior_step_count};
        }
    }
    bool publish_processing_snapshot(const ProcessingParameterSnapshot& next) {
        for(auto& slot:processing_snapshots) {
            auto phase=slot.phase.load(std::memory_order_acquire);
            if((phase!=Free && phase!=Ready) ||
                !slot.phase.compare_exchange_strong(phase,Writing,std::memory_order_acq_rel)) continue;
            slot.snapshot.copy_from(next);
            slot.phase.store(Ready,std::memory_order_release);return true;
        }
        return false;
    }
    void refuse(uint32 why) { refusals.fetch_or(why,std::memory_order_relaxed); }
    static bool valid_text(const String128 value) {
        for (size_t n=0;n<128;++n) {
            const auto c=static_cast<uint16>(value[n]);
            if (!c) return true;
            if (c>=0xD800 && c<=0xDBFF) {
                if (++n>=128) return false;
                const auto next=static_cast<uint16>(value[n]);
                if (next<0xDC00 || next>0xDFFF) return false;
            } else if (c>=0xDC00 && c<=0xDFFF) return false;
        }
        return false;
    }
public:
    static constexpr int32 supported_restarts=kParamValuesChanged|kParamTitlesChanged;
    explicit Host(bool trace_messages=false,bool editor_groups=false,bool instrument=false)
        : messages(new(std::nothrow) std::array<HostMessage,HOST_MESSAGE_COUNT>{}),
          advertises_editor_groups(editor_groups),midi_mapping_channels(instrument?16:0) {
        if (messages) for (auto& message:*messages)
            message.bind(static_cast<IHostApplication*>(this),trace_messages?&message_trace:nullptr);
    }
    const HostMessageDiagnostics& message_diagnostics() const { return message_trace; }
    uint32 reference_count() const { return references.load(); }
    uint32 refusal_flags() const { return refusals.load(); }
    uint32 tolerated_flags() const { return tolerated_diagnostics.load(std::memory_order_relaxed); }
    // Do not invent an End or split an atomic group. The caller retains the
    // original source if closing the editor leaves an open gesture/cohort.
    // Normal dispatch, feedback and latency observations stay live.
    bool seal_editor_edits_on_control() {
        if(![NSThread isMainThread] || !accepting || dispatching || applying_saved_state ||
            active_count || cohort || editor_detaching) return false;
        editor_edits_sealed=true;
        return true;
    }
    // A temporary hold preserves already admitted edits and the live
    // processor. Only its exact owner can release it, even across retries.
    bool hold_editor_admission_on_control(uint64 ordinal) {
        if(![NSThread isMainThread] || !ordinal || !accepting || dispatching ||
            applying_saved_state || active_count || cohort || editor_edits_sealed || editor_detaching)
            return false;
        if(editor_admission_held) return ordinal==editor_hold_ordinal;
        if(ordinal<=editor_hold_ordinal) return false;
        editor_hold_ordinal=ordinal;
        editor_admission_held=true;
        return true;
    }
    bool release_editor_admission_on_control(uint64 ordinal) {
        if(![NSThread isMainThread] || !accepting || dispatching || applying_saved_state ||
            editor_edits_sealed || editor_detaching ||
            !editor_admission_held || ordinal!=editor_hold_ordinal) return false;
        editor_admission_held=false;
        return true;
    }
    // A live processor may still own an audible tail. Fence editor callbacks
    // only for the synchronous window detach, without sealing that processor.
    EditorDetachAdmission begin_editor_detach_on_control() {
        if(![NSThread isMainThread] || !accepting || dispatching || applying_saved_state ||
            editor_edits_sealed || editor_detaching) return EditorDetachAdmission::Refused;
        if(active_count || cohort) return EditorDetachAdmission::GestureActive;
        editor_detaching=true;
        return EditorDetachAdmission::Granted;
    }
    void end_editor_detach_on_control() { editor_detaching=false; }
    // The helper's main lane owns the editor seal and resume transition.
    bool editor_edits_sealed_on_control() const { return editor_edits_sealed; }
    void bind_processing_thread() { processing_thread.store(pthread_self(),std::memory_order_release); }
    // A synchronous SDK state setter may echo parameter edits. The saved
    // bytes already define the processor state and the controller inventory
    // is refreshed after the setters. Do not stage these echoes as live edits.
    template <typename Setter>
    tresult apply_saved_state(Setter set) {
        struct StateApplication {
            bool& active;
            explicit StateApplication(bool& flag):active(flag) { active=true; }
            ~StateApplication() { active=false; }
        } scope(applying_saved_state);
        return set();
    }
    void observe_latency_restarts() {
        observes_latency_restarts.store(true,std::memory_order_release);
    }
    // Only main invokes this after sampling final startup facts, before any
    // processing lane exists. Live observation remains explicitly opt-in.
    void finish_startup_latency_observation_on_control() {
        observes_latency_restarts.store(false,std::memory_order_release);
        pending_latency_restart.store(0,std::memory_order_release);
    }
    uint64 latency_restart() const {
        return pending_latency_restart.load(std::memory_order_acquire);
    }
    void cover_latency_restart(uint64 covered) {
        // Activation may have synchronously caused a newer restart callback.
        pending_latency_restart.compare_exchange_strong(covered,0,std::memory_order_acq_rel);
    }
    uint32 PLUGIN_API addRef() override { return ++references; }
    uint32 PLUGIN_API release() override {
        const auto remaining=--references;
        if (!remaining) delete this;
        return remaining;
    }
    tresult PLUGIN_API queryInterface(const TUID iid,void** out) override {
        if (!out) return kInvalidArgument;
        *out=nullptr;
        if (!iid) return kInvalidArgument;
        if (same(iid,INLINE_UID_OF(FUnknown)) || same(iid,INLINE_UID_OF(IHostApplication)))
            *out=static_cast<IHostApplication*>(this);
        else if (same(iid,INLINE_UID_OF(IComponentHandler))) *out=static_cast<IComponentHandler*>(this);
        else if (advertises_editor_groups && same(iid,INLINE_UID_OF(IComponentHandler2)))
            *out=static_cast<IComponentHandler2*>(this);
        else return kNoInterface;
        addRef(); return kResultOk;
    }
    tresult PLUGIN_API getName(String128 name) override {
        if (![NSThread isMainThread] || !name) return kInvalidArgument;
        std::memset(name,0,sizeof(String128));
        const char16_t label[]=u"hex"; std::memcpy(name,label,sizeof(label)); return kResultOk;
    }
    tresult PLUGIN_API createInstance(TUID cid,TUID iid,void** out) override {
        if (!out) return kInvalidArgument;
        *out=nullptr;
        if (!cid || !iid) return kInvalidArgument;
        const bool message=same(cid,INLINE_UID_OF(IMessage)) && same(iid,INLINE_UID_OF(IMessage));
        const bool attributes=same(cid,INLINE_UID_OF(IAttributeList)) && same(iid,INLINE_UID_OF(IAttributeList));
        if (!message && !attributes) return kNoInterface;
        if (!accepting) return kResultFalse;
        if (![NSThread isMainThread]) {
            const auto processing=processing_thread.load(std::memory_order_acquire);
            if (processing && pthread_equal(processing,pthread_self())) {
                message_trace.processing_thread_messages.fetch_add(1,std::memory_order_relaxed);
            }
        }
        if (messages) for (auto& slot:*messages) if (slot.acquire(attributes)) {
            *out=attributes?static_cast<void*>(static_cast<IAttributeList*>(&slot)):
                            static_cast<void*>(static_cast<IMessage*>(&slot));
            return kResultOk;
        }
        message_trace.pool_exhausted.fetch_add(1,std::memory_order_relaxed);
        tolerated_diagnostics.fetch_or(MessagePoolFull,std::memory_order_relaxed);
        return kOutOfMemory;
    }
    tresult PLUGIN_API beginEdit(ParamID id) override { return admit_grouped_edit(id,Begin,0); }
    tresult PLUGIN_API performEdit(ParamID id,ParamValue value) override { return admit_grouped_edit(id,Perform,value); }
    tresult PLUGIN_API endEdit(ParamID id) override { return admit_grouped_edit(id,End,0); }
    tresult PLUGIN_API setDirty(TBool) override { return kNotImplemented; }
    tresult PLUGIN_API requestOpenEditor(FIDString) override { return kNotImplemented; }
    tresult PLUGIN_API startGroupEdit() override {
        if(!advertises_editor_groups) return kNotImplemented;
        if(![NSThread isMainThread]) {refuse(WrongThread);return kResultFalse;}
        if(!accepting) {refuse(Retiring);return kResultFalse;}
        if(editor_admission_closed() && !applying_saved_state) return kResultFalse;
        if(dispatching) {recursive=true;refuse(RecursiveRestart);return kResultFalse;}
        if(applying_saved_state) return kResultOk;
        if(cohort) {poison_cohort();return kResultFalse;}
        if(sequence>std::numeric_limits<uint64>::max()-2 || !make_edit_room(2)) {
            refuse(QueueFull);return kResultFalse;
        }
        cohort=++sequence;refused_cohort=false;cohort_gestures.fill(0);cohort_value_count=0;
        requests[(first+count++)%requests.size()]={sequence,cohort,0,0,GroupBegin,false,cohort};
        pending_edits.fetch_add(1,std::memory_order_release);
        editor_admission_sequence.store(sequence,std::memory_order_release);
        return kResultOk;
    }
    tresult PLUGIN_API finishGroupEdit() override {
        if(!advertises_editor_groups) return kNotImplemented;
        if(![NSThread isMainThread]) {refuse(WrongThread);return kResultFalse;}
        if(!accepting) {refuse(Retiring);return kResultFalse;}
        if(editor_admission_closed() && !applying_saved_state) return kResultFalse;
        if(dispatching) {recursive=true;refuse(RecursiveRestart);return kResultFalse;}
        if(applying_saved_state) return kResultOk;
        if(!cohort) {refuse(InvalidEdit);return kResultFalse;}
        // Start reserved this terminal's record and one ordinal. Parameter
        // admission cannot spend either reservation.
        ++sequence;
        const auto terminal=refused_cohort?GroupAborted:GroupEnd;
        if(terminal==GroupAborted) {
            for(auto& active:active_tokens)
                if(active && std::find(cohort_gestures.begin(),cohort_gestures.end(),active)!=cohort_gestures.end()) {
                    const auto index=static_cast<size_t>(&active-active_tokens.data());
                    for(uint32 n=0;n<metadata.count;++n)
                        if(metadata.parameters[n].info.id==active_ids[index]) metadata.parameters[n].feedback_floor=sequence;
                    active=0;--active_count;
                }
        }
        if(terminal==GroupAborted) editor_frontier.store(sequence,std::memory_order_release);
        requests[(first+count++)%requests.size()]={sequence,cohort,0,0,terminal,false,cohort};
        cohort=0;refused_cohort=false;
        pending_edits.fetch_add(1,std::memory_order_release);
        editor_admission_sequence.store(sequence,std::memory_order_release);
        return terminal==GroupEnd?kResultOk:kResultFalse;
    }
private:
    tresult admit_grouped_edit(ParamID id,uint32 kind,ParamValue value) {
        if([NSThread isMainThread] && cohort && refused_cohort && kind!=End) return kResultFalse;
        const auto result=admit_edit(id,kind,value);
        if(result!=kResultOk && [NSThread isMainThread] && cohort) poison_cohort();
        return result;
    }
    // A grouped edit refusal is reported by its reserved GroupAborted row.
    // Do not turn that bounded input error into a failure of the PCM lease.
    void refuse_editor_edit(uint32 why) { if(!cohort) refuse(why); }
    CohortValue* cohort_value(ParamID id) {
        for(size_t n=0;n<cohort_value_count;++n) if(cohort_values[n].id==id) return &cohort_values[n];
        return nullptr;
    }
    bool track_cohort_value(const ParameterSnapshot::Parameter& info) {
        if(!cohort || cohort_value(info.info.id)) return true;
        if(cohort_value_count==cohort_values.size()) return false;
        cohort_values[cohort_value_count++]={info.info.id,info.editor_sequence};
        return true;
    }
    void poison_cohort() {
        if(refused_cohort) return;
        refused_cohort=true;
        // Refuse the pending cohort prefix before main can publish it. Any
        // older worker batches keep their exact delivered receipts.
        for(size_t n=0;n<count;) {
            const auto& request=requests[(first+n)%requests.size()];
            if(request.cohort==cohort && request.kind==Perform) {
                erase_request(n);
                pending_edits.fetch_sub(1,std::memory_order_acq_rel);
            } else ++n;
        }
        // Pending values protected the controller from older feedback. Keep
        // that protection only for edits the worker could actually observe.
        for(size_t n=0;n<metadata.count;++n) {
            auto& parameter=metadata.parameters[n];
            if(const auto* value=cohort_value(parameter.info.id))
                parameter.editor_sequence=value->delivered_sequence;
        }
    }
    bool cohort_room(size_t needed) const {
        if(!cohort) return true;
        size_t width=0;
        for(size_t n=count;n>0;--n) {
            if(requests[(first+n-1)%requests.size()].cohort!=cohort) break;
            ++width;
        }
        // One record remains available for finish/abort even at saturation.
        return width+needed+1<=edits.size();
    }
    bool remember_cohort_gesture(uint64 gesture) {
        if(!cohort) return true;
        for(auto& member:cohort_gestures) {
            if(member==gesture) return true;
            if(!member) {member=gesture;return true;}
        }
        return false;
    }
    void erase_request(size_t index) {
        for(size_t next=index+1;next<count;++next)
            requests[(first+next-1)%requests.size()]=requests[(first+next)%requests.size()];
        --count;
    }
    bool replace_queued_perform(const EditEvent& next) {
        // Main owns this FIFO even while the worker drains its separate
        // handoff. Append at the tail to retain increasing receipt sequences.
        for(size_t n=count;n>0;--n) {
            const auto& previous=requests[(first+n-1)%requests.size()];
            if(previous.kind==Restart || is_group_marker(previous.kind) || previous.cohort!=next.cohort) break;
            if(previous.kind!=Perform || previous.gesture!=next.gesture) continue;
            erase_request(n-1);
            requests[(first+count++)%requests.size()]=next;
            return true;
        }
        return false;
    }
    bool make_edit_room(size_t needed) {
        // An older value can be dropped only if its replacement is still in
        // this main-owned FIFO and precedes any intervening restart.
        for(size_t n=0;count+end_reservations()+needed>requests.size();) {
            if(n>=count) return false;
            const auto current=requests[(first+n)%requests.size()];
            bool superseded=false;
            if(current.kind==Perform) for(size_t later=n+1;later<count;++later) {
                const auto& next=requests[(first+later)%requests.size()];
                if(next.kind==Restart || is_group_marker(next.kind) || next.cohort!=current.cohort) break;
                if(next.kind==Perform && next.gesture==current.gesture) {
                    superseded=true;break;
                }
            }
            if(superseded) {
                erase_request(n);
                pending_edits.fetch_sub(1,std::memory_order_acq_rel);
            } else ++n;
        }
        return true;
    }
    bool replace_standalone_edit(ParamID id) {
        // Only replace a complete triplet still owned by the main FIFO, in
        // the same restart segment and after the last explicit edit for id.
        for(size_t n=count;n>0;--n) {
            const auto& end=requests[(first+n-1)%requests.size()];
            if(end.kind==Restart || is_group_marker(end.kind) || end.cohort!=cohort) break;
            if(end.id!=id) continue;
            if(end.kind!=End || n<3) break;
            const auto& begin=requests[(first+n-3)%requests.size()];
            if(!begin.standalone_begin || begin.gesture!=end.gesture) break;
            for(size_t record=0;record<3;++record) erase_request(n-3);
            return true;
        }
        return false;
    }
    tresult admit_standalone_edit(ParameterSnapshot::Parameter& info,ParamValue value) {
        constexpr size_t records=3;
        if(sequence>std::numeric_limits<uint64>::max()-records-(cohort?1:0)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        // Some controllers send a valid value without beginEdit. Present it
        // as a complete one-shot gesture to the existing DSP/receipt path.
        const auto id=info.info.id;
        if(!cohort_room(records) || !track_cohort_value(info)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        const bool has_room=make_edit_room(records);
        if(!has_room && !replace_standalone_edit(id)) return kResultFalse;
        const auto gesture=sequence+1;
        requests[(first+count++)%requests.size()]={gesture,gesture,0,id,Begin,true,cohort};
        requests[(first+count++)%requests.size()]={gesture+1,gesture,value,id,Perform,false,cohort};
        requests[(first+count++)%requests.size()]={gesture+2,gesture,0,id,End,false,cohort};
        sequence=gesture+2;
        info.editor_sequence=gesture+1;
        info.feedback_floor=gesture+2;
        editor_frontier.store(info.feedback_floor,std::memory_order_release);
        if(has_room) pending_edits.fetch_add(records,std::memory_order_release);
        editor_admission_sequence.store(sequence,std::memory_order_release);
        return kResultOk;
    }
    tresult admit_edit(ParamID id,uint32 kind,ParamValue value) {
        if(![NSThread isMainThread]) {refuse(WrongThread);return kResultFalse;}
        if(!accepting) return kResultFalse;
        if(editor_admission_closed() && !applying_saved_state) return kResultFalse;
        if(dispatching) {recursive=true;refuse(RecursiveRestart);return kResultFalse;}
        if(kind==Perform) {
            if(!std::isfinite(value)) {
                tolerated_diagnostics.fetch_or(InvalidEdit|InvalidEditValue,std::memory_order_relaxed);
                return kInvalidArgument;
            }
            value=std::clamp(value,0.0,1.0);
        }
        if(applying_saved_state && id<=0x7FFFFFFFu) return kResultOk;
        if(editor_admission_closed()) return kResultFalse;
        ParameterSnapshot::Parameter* info=nullptr;
        if(const auto found=metadata.index_for_id(id)) info=&metadata.parameters[*found];
        // Commercial VST3s routinely emit beginEdit/performEdit/endEdit for
        // internal, hidden, or read-only UI parameters. Tolerate them as
        // benign no-ops without latching a fatal HostRefusal.
        if(!info) {
            tolerated_diagnostics.fetch_or(UnknownEditParameter,std::memory_order_relaxed);
            return kResultOk;
        }
        if(info->info.flags&(ParameterInfo::kIsReadOnly|ParameterInfo::kIsHidden)) {
            tolerated_diagnostics.fetch_or(ReadOnlyEditParameter,std::memory_order_relaxed);
            return kResultOk;
        }
        size_t active=active_tokens.size(),vacant=active_tokens.size();
        for(size_t n=0;n<active_tokens.size();++n) {
            if(active_tokens[n] && active_ids[n]==id) active=n;
            if(!active_tokens[n]) vacant=n;
        }
        if(kind==Begin && active!=active_tokens.size()) {
            tolerated_diagnostics.fetch_or(DuplicateEditBegin,std::memory_order_relaxed);
            return kResultOk;
        }
        if(kind!=Begin && active==active_tokens.size()) {
            if(kind==Perform) return admit_standalone_edit(*info,value);
            tolerated_diagnostics.fetch_or(MissingEndBegin,std::memory_order_relaxed);
            return kResultOk;
        }
        if(sequence>=std::numeric_limits<uint64>::max()-(cohort?1:0)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        const auto next=sequence+1;
        const auto gesture=kind==Begin?next:active_tokens[active];
        const bool grouped=kind==Begin?cohort!=0:active_grouped[active];
        const EditEvent event{next,gesture,value,id,kind,false,cohort,1,grouped};
        // Reserve one slot for each admitted gesture's End. A new Begin
        // consumes a record and adds a reservation. End spends its own.
        const auto available=requests.size()-count-end_reservations();
        if(kind!=Begin && !remember_cohort_gesture(gesture)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        if(kind==Begin && (vacant==active_tokens.size() || !make_edit_room(2))) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        if(kind!=Perform && !cohort_room(1)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        if(kind==Begin && !remember_cohort_gesture(gesture)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        if(kind==Perform && !track_cohort_value(*info)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        if(kind==Perform && (!available || !cohort_room(1))) {
            if(replace_queued_perform(event)) {
                info->editor_sequence=next;
                editor_frontier.store(next,std::memory_order_release);
                sequence=next;
                editor_admission_sequence.store(next,std::memory_order_release);
                return kResultOk;
            }
            if(!cohort_room(1) || !make_edit_room(1)) {
                tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
                return kResultFalse;
            }
        }
        requests[(first+count)%requests.size()]=event;
        ++count;sequence=next;pending_edits.fetch_add(1,std::memory_order_release);
        if(kind==Perform) {
            info->editor_sequence=next;
            editor_frontier.store(next,std::memory_order_release);
        }
        if(kind==Begin) {
            active_ids[vacant]=id;active_tokens[vacant]=gesture;active_grouped[vacant]=grouped;++active_count;
        }
        if(kind==End) {
            active_tokens[active]=0;--active_count;
            info->feedback_floor=next;
            editor_frontier.store(next,std::memory_order_release);
        }
        editor_admission_sequence.store(next,std::memory_order_release);
        return kResultOk;
    }
public:
    tresult PLUGIN_API restartComponent(int32 flags) override {
        if (![NSThread isMainThread]) { refuse(WrongThread); return kResultFalse; }
        if (!accepting) return kResultFalse;
        const bool latency_enabled=observes_latency_restarts.load(std::memory_order_acquire);
        // A setter may report changed latency while applying host feedback.
        // This records intent only. Metadata getter recursion still refuses.
        if (dispatching && !(applying_feedback && (flags & kLatencyChanged))) {
            recursive=true; refuse(RecursiveRestart); return kResultFalse;
        }
        const uint32 bits=static_cast<uint32>(flags);
        if (bits & ~uint32{0xFFF}) { refuse(UnknownRestart); return kInvalidArgument; }
        // State setters run before the first processing epoch. The current
        // host profile has no saved vendor parameter bindings to remap, and
        // startup refreshes the inventory after applying the state.
        if (applying_saved_state) flags &= ~kParamIDMappingChanged;
        if (!flags) return kResultOk;
        if(cohort) {
            poison_cohort();
            tolerated_diagnostics.fetch_or(UnsupportedCapability,std::memory_order_relaxed);
            return kResultFalse;
        }
        // Benign commercial VST3 capability notifications that Hex does not
        // track directly never latch a fatal HostRefusal.
        if(controller_maps_midi && (flags&kMidiCCAssignmentChanged)) {
            // Rebuild the assignments and descriptor inventory in one publication.
            flags=(flags&~kMidiCCAssignmentChanged)|kParamTitlesChanged;
        }
        constexpr int32 benign_ignored=kMidiCCAssignmentChanged|kPrefetchableSupportChanged|
                                       kRoutingInfoChanged|kNoteExpressionChanged;
        const int32 ignored_bits=flags & benign_ignored;
        flags &= ~benign_ignored;
        if (ignored_bits) {
            tolerated_diagnostics.fetch_or(UnsupportedCapability,std::memory_order_relaxed);
            static const auto log=os_log_create("org.portalsurfer.hex.vst3","host");
            os_log(log,"vst3 restartComponent ignoring benign flags=0x%x",static_cast<unsigned>(ignored_bits));
        }
        // Commercial VST3s emit structural restart flags during preset loads,
        // oversampling toggles, and mode switches. Schedule a controlled
        // parameter resync and log diagnostics instead of killing the helper.
        constexpr int32 structural_flags=kReloadComponent|kIoChanged|kParamIDMappingChanged;
        const int32 structural_bits=flags & structural_flags;
        flags &= ~structural_flags;
        if (structural_bits) {
            tolerated_diagnostics.fetch_or(GraphControlRequired,std::memory_order_relaxed);
            static const auto log=os_log_create("org.portalsurfer.hex.vst3","host");
            os_log(log,"vst3 restartComponent structural flags=0x%x; scheduling parameter resync",
                static_cast<unsigned>(structural_bits));
            flags |= kParamValuesChanged|kParamTitlesChanged;
        }
        const bool latency_changed=(flags & kLatencyChanged)!=0;
        flags &= ~kLatencyChanged;
        if (latency_changed && !latency_enabled) {
            tolerated_diagnostics.fetch_or(GraphControlRequired,std::memory_order_relaxed);
            static const auto log=os_log_create("org.portalsurfer.hex.vst3","host");
            os_log(log,"vst3 restartComponent startup kLatencyChanged tolerated");
        }
        const auto refresh=flags & supported_restarts;
        const int32 unhandled=flags & ~supported_restarts;
        if (unhandled) {
            tolerated_diagnostics.fetch_or(UnsupportedCapability,std::memory_order_relaxed);
        }
        if (!refresh && !latency_changed) {
            return (ignored_bits || unhandled)?kNotImplemented:kResultOk;
        }
        if (sequence>=std::numeric_limits<uint64>::max()-(cohort?1:0)) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        const auto ordinal=++sequence;
        if(refresh) {
            if (count+end_reservations()>=requests.size() || restart_count>=HOST_RESTART_COUNT) {
                // Coalesce burst restart notifications into the newest queued
                // Restart record instead of dropping or killing the helper.
                bool coalesced=false;
                for (size_t n=count;n>0;--n) {
                    auto& existing=requests[(first+n-1)%requests.size()];
                    if (existing.kind==Restart) {
                        existing.id |= static_cast<ParamID>(refresh);
                        existing.sequence=ordinal;
                        coalesced=true;
                        break;
                    }
                }
                if (!coalesced) {
                    tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
                    return kResultFalse;
                }
            } else {
                requests[(first+count)%requests.size()]={ordinal,0,0,static_cast<ParamID>(refresh),Restart};
                ++count;++restart_count;
            }
            if(refresh & kParamValuesChanged) {
                value_restart_floor=ordinal;
                value_restart_frontier.store(ordinal,std::memory_order_release);
                editor_frontier.store(ordinal,std::memory_order_release);
            }
        }
        if(latency_changed && latency_enabled) pending_latency_restart.store(ordinal,std::memory_order_release);
        return kResultOk;
    }
    // At most one request and HOST_PARAMETER_COUNT value reads per call.
    // Only descriptor invalidations also query parameter info. A malformed or
    // reentrant read keeps the last accepted snapshot and stable ParamIDs.
    HostDispatch dispatch(IEditController* controller) {
        HostDispatch result{}; result.metadata_revision=metadata.revision;
        if (![NSThread isMainThread]) { refuse(WrongThread); result.disposition=HostDisposition::WrongThread; return result; }
        if (!accepting) { result.disposition=HostDisposition::Retiring; return result; }
        if (dispatching) { recursive=true; refuse(RecursiveRestart); result.disposition=HostDisposition::Recursive; return result; }
        if (!count) return result;
        const auto request=requests[first];
        result.sequence=request.sequence;
        if(request.kind!=Restart) {
            const auto written=edits_written.load(std::memory_order_relaxed);
            const auto read=edits_read.load(std::memory_order_acquire);
            size_t width=1;
            if(request.cohort) while(width<count &&
                    requests[(first+width)%requests.size()].cohort==request.cohort) ++width;
            if(width>edits.size() || written>std::numeric_limits<uint64>::max()-width ||
                    width>edits.size()-(written-read)) {
                result.disposition=HostDisposition::Pending;return result;
            }
            for(size_t n=0;n<width;++n) {
                auto next=requests[(first+n)%requests.size()];
                next.batch_remaining=width-n;
                if(cohort && next.cohort==cohort && next.kind==Perform)
                    if(auto* value=cohort_value(next.id)) value->delivered_sequence=next.sequence;
                edits[(written+n)%edits.size()]=next;
            }
            // One frontier makes the whole producer cohort visible to PCM.
            edits_written.store(written+width,std::memory_order_release);
            first=(first+width)%requests.size();count-=width;
            result.edit=request;result.disposition=HostDisposition::EditQueued;return result;
        }
        result.flags=static_cast<int32>(request.id);
        result=refresh_controller_on_control(controller,result);
        if(result.disposition!=HostDisposition::Pending) {
            first=(first+1)%requests.size();--count;--restart_count;
        }
        return result;
    }
    // Only the control lane configures the admitted effect bus, before processing starts.
    void set_effect_midi_channels_on_control(int16 channels) { midi_mapping_channels=channels; }
    // Startup restoration must rescan actual controller values without
    // fabricating a plug-in restart request or IComponentHandler edit.
    HostDispatch refresh_on_control(IEditController* controller) {
        HostDispatch result{};result.metadata_revision=metadata.revision;
        return refresh_controller_on_control(controller,result);
    }
private:
    HostDispatch refresh_values_on_control(IEditController& controller,HostDispatch result) {
        // A value invalidation uses the admitted IDs and leaves the processing
        // descriptors intact. Validate the entire observation before publishing.
        std::unique_ptr<ParamValue[]> values;
        if(metadata.count) {
            values.reset(new(std::nothrow) ParamValue[metadata.count]);
            if(!values) {
                refuse(MetadataCapacity);result.disposition=HostDisposition::Capacity;return result;
            }
        }
        for(uint32 n=0;n<metadata.count;++n) {
            const auto value=controller.getParamNormalized(metadata.parameters[n].info.id);
            if(recursive) {result.disposition=HostDisposition::Recursive;return result;}
            if(!std::isfinite(value)) {
                refuse(InvalidMetadata);result.disposition=HostDisposition::InvalidMetadata;return result;
            }
            values[n]=std::clamp(value,0.0,1.0);
        }
        for(uint32 n=0;n<metadata.count;++n) metadata.parameters[n].value=values[n];
        result.metadata_revision=++metadata.revision;
        result.disposition=HostDisposition::Refreshed;
        return result;
    }

    HostDispatch refresh_controller_on_control(IEditController* controller,HostDispatch result) {
        if (![NSThread isMainThread]) { refuse(WrongThread);result.disposition=HostDisposition::WrongThread;return result; }
        if (!accepting) { result.disposition=HostDisposition::Retiring;return result; }
        if (dispatching) { recursive=true;refuse(RecursiveRestart);result.disposition=HostDisposition::Recursive;return result; }
        if (!controller) { refuse(UnsupportedCapability); result.disposition=HostDisposition::NoController; return result; }
        if (metadata.revision==std::numeric_limits<uint64>::max()) {
            refuse(MetadataCapacity); result.disposition=HostDisposition::Capacity; return result;
        }
        dispatching=true; recursive=false;
        struct Leave { bool& flag; ~Leave() { flag=false; } } leave{dispatching};
        if(result.flags==kParamValuesChanged && metadata.revision)
            return refresh_values_on_control(*controller,result);
        ParameterSnapshot staged{};
        const auto total=controller->getParameterCount();
        if (total>static_cast<int32>(HOST_PARAMETER_COUNT)) {
            refuse(MetadataCapacity); result.disposition=HostDisposition::Capacity; return result;
        }
        bool valid=total>=0;
        if (valid) staged.count=static_cast<uint32>(total);
        if (staged.count) {
            staged.parameters.reset(new(std::nothrow) ParameterSnapshot::Parameter[staged.count]);
            staged.by_id.reset(new(std::nothrow) uint32[staged.count]);
            if(!staged.parameters || !staged.by_id) {
                refuse(MetadataCapacity); result.disposition=HostDisposition::Capacity; return result;
            }
        }
        uint32 bypass_count=0;
        for (uint32 i=0;valid && i<staged.count;++i) {
            auto& parameter=staged.parameters[i];
            valid=controller->getParameterInfo(static_cast<int32>(i),parameter.info)==kResultOk;
            if (!valid) break;
            auto& info=parameter.info;
            // Arturia Rev LX-24 exposes private MIDI helpers with this reserved
            // flag and no normalized default. Keep their IDs and live values
            // while publishing stable, non-editable descriptors to the host.
            constexpr int32 private_midi_helper_flag=0x400;
            if(info.flags==private_midi_helper_flag && info.stepCount==0 && info.defaultNormalizedValue==-1) {
                info.defaultNormalizedValue=0;
                info.flags|=ParameterInfo::kIsHidden|ParameterInfo::kIsReadOnly;
            }
            // Commercial VST3s routinely expose kIsHidden without kIsReadOnly,
            // or combine kIsReadOnly with kCanAutomate. Normalize read-only
            // parameters to non-automatable and accept hidden parameters
            // without killing the helper.
            if(info.flags&ParameterInfo::kIsReadOnly) info.flags&=~ParameterInfo::kCanAutomate;
            if(std::isfinite(info.defaultNormalizedValue))
                info.defaultNormalizedValue=std::clamp(info.defaultNormalizedValue,0.0,1.0);
            valid=valid_text(info.title) && valid_text(info.shortTitle) && valid_text(info.units) &&
                  info.id<=0x7FFFFFFFu && info.stepCount>=0 && std::isfinite(info.defaultNormalizedValue);
            if(info.flags&ParameterInfo::kIsBypass) staged.by_id[bypass_count++]=i;
            if (valid) {
                const auto raw_value=controller->getParamNormalized(info.id);
                valid=std::isfinite(raw_value);
                if (valid) parameter.value=std::clamp(raw_value,0.0,1.0);
            }
        }
        if (metadata.revision && staged.count!=metadata.count) valid=false;
        if (recursive) { result.disposition=HostDisposition::Recursive; return result; }
        // Reuse the staged index for bypass-unit validation before ordering it
        // by ID. Both sorts are bounded by the validated inventory count.
        if(valid && bypass_count>1) {
            const auto unit=[&](uint32 index) { return staged.parameters[index].info.unitId; };
            auto* begin=staged.by_id.get();
            std::sort(begin,begin+bypass_count,[&](uint32 a,uint32 b) { return unit(a)<unit(b); });
            valid=std::adjacent_find(begin,begin+bypass_count,[&](uint32 a,uint32 b) {
                return unit(a)==unit(b);
            })==begin+bypass_count;
        }
        if(valid && staged.count) {
            auto* order=staged.by_id.get();
            for(uint32 n=0;n<staged.count;++n) order[n]=n;
            std::sort(order,order+staged.count,[&](uint32 a,uint32 b) {
                return staged.parameters[a].info.id<staged.parameters[b].info.id;
            });
            for(uint32 n=0;valid && n<staged.count;++n) {
                auto& current=staged.parameters[order[n]];
                if(n && current.info.id==staged.parameters[order[n-1]].info.id) valid=false;
                if(metadata.revision) {
                    const auto& prior=metadata.parameters[metadata.by_id[n]];
                    valid=valid && current.info.id==prior.info.id;
                    current.editor_sequence=prior.editor_sequence;
                    current.feedback_floor=prior.feedback_floor;
                    current.prior_steps=prior.prior_steps;
                    current.prior_step_count=prior.prior_step_count;
                    if(supports_authored_parameter_flags(prior.info.flags) &&
                        current.info.stepCount!=prior.info.stepCount)
                        current.record_prior_steps(prior.info.stepCount);
                }
            }
        }
        if (!valid) { refuse(InvalidMetadata); result.disposition=HostDisposition::InvalidMetadata; return result; }
        if(midi_mapping_channels) {
            IMidiMapping* mapping=nullptr;
            const auto found=controller->queryInterface(INLINE_UID_OF(IMidiMapping),reinterpret_cast<void**>(&mapping));
            if(found==kResultOk && mapping) {
                for(int16 channel=0;channel<midi_mapping_channels;++channel) {
                    auto& assignments=staged.assignments[channel];
                    for(CtrlNumber cc=0;cc<kCountCtrlNumber;++cc) {
                        ParamID id=kNoParamId;
                        if(mapping->getMidiControllerAssignment(0,channel,cc,id)==kResultOk &&
                                staged.index_for_id(id)) assignments[cc]=id;
                    }
                }
                mapping->release();
                controller_maps_midi=true;
            } else if(mapping || (found!=kNoInterface && found!=kResultFalse)) {
                if(mapping) mapping->release();
                refuse(InvalidMetadata);result.disposition=HostDisposition::InvalidMetadata;return result;
            } else controller_maps_midi=false;
            if(recursive) {result.disposition=HostDisposition::Recursive;return result;}
        }
        staged.revision=metadata.revision+1;
        std::unique_ptr<ProcessingParameterSnapshot> next(new(std::nothrow) ProcessingParameterSnapshot{});
        if(!next) { refuse(MetadataCapacity); result.disposition=HostDisposition::Capacity; return result; }
        compact_into(staged,*next);
        if(!publish_processing_snapshot(*next)) {
            result.disposition=HostDisposition::Pending;return result;
        }
        staged.descriptor_signature=parameter_descriptor_signature(staged);
        metadata=std::move(staged);
        result.metadata_revision=metadata.revision; result.disposition=HostDisposition::Refreshed;
        return result;
    }
public:
    // Native-control borrowed view only, valid until next dispatch or retirement.
    // A transport consumer must copy/validate its bounded data before crossing IPC.
    const ParameterSnapshot* snapshot() const { return [NSThread isMainThread]?&metadata:nullptr; }
    bool processing_snapshot_on_control(ProcessingParameterSnapshot& target) const {
        if(![NSThread isMainThread]) { target.count=0;target.revision=0;return false; }
        compact_into(metadata,target);
        return true;
    }
    void refresh_processing_snapshot(ProcessingParameterSnapshot& current) {
        // The caller is the same single worker that invokes process/flush.
        // Release a slot only after copying; no SDK or channel I/O spans it.
        for(auto& slot:processing_snapshots) {
            uint8_t phase=Ready;
            if(!slot.phase.compare_exchange_strong(phase,Reading,std::memory_order_acq_rel)) continue;
            if(slot.snapshot.revision>current.revision) current.copy_from(slot.snapshot);
            slot.phase.store(Free,std::memory_order_release);
        }
    }
    // Single serialized producer (worker, or main after its epoch/join barrier);
    // busy control reads leave pending
    // observations with that worker. Replacing Ready merges unread IDs first.
    bool publish_parameter_feedback(ParameterFeedback& pending) {
        if(!pending.count) return true;
        auto phase=feedback.phase.load(std::memory_order_acquire);
        if((phase!=Free && phase!=Ready) ||
            !feedback.phase.compare_exchange_strong(phase,Writing,std::memory_order_acq_rel)) return false;
        auto staged=phase==Ready?feedback.snapshot:ParameterFeedback{};
        for(uint32 n=0;n<pending.count;++n) {
            const auto value=pending.at(n);
            if(!staged.put(value.id,value.normalized,value.editor_sequence,value.editor_input)) {
                feedback.phase.store(phase,std::memory_order_release);return false;
            }
        }
        feedback.snapshot=staged;pending.count=0;
        feedback.phase.store(Ready,std::memory_order_release);return true;
    }
    bool synchronize_parameter_feedback(IEditController* controller) {
        if(![NSThread isMainThread] || !accepting || dispatching) return false;
        uint8_t phase=Ready;
        if(!feedback.phase.compare_exchange_strong(phase,Reading,std::memory_order_acq_rel)) return true;
        const auto staged=feedback.snapshot;
        // Never hold a data slot across foreign code. Slow/refused SDK setters
        // cannot stall the producer, and no SDK pointer crosses this handoff.
        feedback.phase.store(Free,std::memory_order_release);
        if(!controller || metadata.revision==std::numeric_limits<uint64>::max()) return false;
        struct Observation { uint32 index=0; ParamValue normalized=0; };
        std::array<Observation,HOST_FEEDBACK_COUNT> observations{};
        uint32 observed=0;
        dispatching=true;recursive=false;
        struct Leave {
            bool& dispatching;bool& feedback;
            ~Leave(){dispatching=false;feedback=false;}
        } leave{dispatching,applying_feedback};
        for(uint32 n=0;n<staged.count;++n) {
            const auto value=staged.at(n);
            const auto found=metadata.index_for_id(value.id);
            if(!found) {refuse(FeedbackParameterMissing);return false;}
            const uint32 index=*found;
            // During a drag, only the exact latest native input can mirror
            // back to its controller. A deferred controller still needs this
            // value even when the processor finishes before End.
            const auto& parameter=metadata.parameters[index];
            if(value_restart_floor>value.editor_sequence) continue;
            const bool current_native=value.editor_input && parameter.editor_sequence==value.editor_sequence;
            bool editing=false;
            for(size_t i=0;i<active_tokens.size();++i)
                if(active_tokens[i] && active_ids[i]==value.id) {editing=true;break;}
            if(!current_native && (editing || parameter.editor_sequence>value.editor_sequence ||
                parameter.feedback_floor>value.editor_sequence)) continue;
            // Even before the first editor gesture, an equal value needs no
            // setter. Setters can repaint or notify the vendor's editor.
            auto normalized=controller->getParamNormalized(value.id);
            if(recursive) return false;
            if(normalized!=value.normalized) {
                applying_feedback=true;
                const auto updated=controller->setParamNormalized(value.id,value.normalized);
                applying_feedback=false;
                if(updated!=kResultOk) {
                    tolerated_diagnostics.fetch_or(FeedbackSetterRefused,std::memory_order_relaxed);
                    if(updated!=kResultFalse && updated!=kNotImplemented) {
                        static const auto log=os_log_create("org.portalsurfer.hex.vst3","host");
                        os_log(log,"vst3 setParamNormalized id=%u returned %d",
                            static_cast<unsigned>(value.id),static_cast<int>(updated));
                    }
                }
                normalized=controller->getParamNormalized(value.id);
            }
            if(recursive) return false;
            if(!std::isfinite(normalized)) {
                tolerated_diagnostics.fetch_or(FeedbackValueInvalid,std::memory_order_relaxed);
                continue;
            }
            observations[observed++]={index,std::clamp(normalized,0.0,1.0)};
        }
        for(uint32 n=0;n<observed;++n)
            metadata.parameters[observations[n].index].value=observations[n].normalized;
        if(observed) ++metadata.revision;
        return true;
    }
    // One serialized processing consumer; main never overwrites an unread
    // record. Full handoff defers dispatch, preserving main request FIFO.
    bool peek_edit(EditEvent& result,size_t offset=0) const {
        const auto read=edits_read.load(std::memory_order_relaxed);
        if(offset>=edits_written.load(std::memory_order_acquire)-read) return false;
        result=edits[(read+offset)%edits.size()];return true;
    }
    void consume_edit() {
        const auto read=edits_read.load(std::memory_order_relaxed);
        if(read!=edits_written.load(std::memory_order_acquire)) edits_read.store(read+1,std::memory_order_release);
    }
    uint32 ready_parameter_edits() const {
        const auto written=edits_written.load(std::memory_order_acquire);
        const auto read=edits_read.load(std::memory_order_acquire);
        if(written<=read) return 0;
        const auto diff=written-read;
        return static_cast<uint32>(diff>HOST_EDIT_COUNT?HOST_EDIT_COUNT:diff);
    }
    uint32 pending_parameter_edits() const { return pending_edits.load(std::memory_order_acquire); }
    // Main-only monotonic admission revision also detects an edit that the
    // worker has already completed during a foreign state-read callback.
    uint64 callback_revision_on_control() const { return sequence; }
    uint64 editor_admission_sequence_on_worker() const {
        return editor_admission_sequence.load(std::memory_order_acquire);
    }
    uint64 editor_frontier_on_worker() const { return editor_frontier.load(std::memory_order_acquire); }
    uint64 value_restart_frontier_on_worker() const { return value_restart_frontier.load(std::memory_order_acquire); }
    void complete_parameter_edit() { pending_edits.fetch_sub(1,std::memory_order_acq_rel); }
    void stop_accepting() {
        if (![NSThread isMainThread]) { refuse(WrongThread); return; }
        accepting=false;first=0;count=0;restart_count=0;active_count=0;cohort=0;refused_cohort=false;
        active_tokens.fill(0);pending_edits.store(0,std::memory_order_release);
    }
};
// Include the bounded message pool, retained large attributes plus one
// replacement allocation in each concurrently leased message, and both inventories.
static_assert(sizeof(Host)+HOST_MESSAGE_COUNT*sizeof(HostMessage)+
    2*HOST_MESSAGE_COUNT*HOST_BINARY_BYTES+
    2*HOST_PARAMETER_COUNT*sizeof(ParameterSnapshot::Parameter)<24*1024*1024,
    "native host, message pool, binary attributes and both inventories stay below twenty-four MiB");
} // namespace hex_instance
