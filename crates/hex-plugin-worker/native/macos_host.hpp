// Native-helper host context. Bounded metadata transactions are not graph/DSP ACKs.
#pragma once
#include "macos_host_types.hpp"
#include "macos_parameters.hpp"

namespace hex_instance {
// One instance's control owner. Title/value refresh and ordered parameter edits
// are admitted here. IO,
// latency/reload/routing require actual graph preparation and remain explicitly
// unavailable until the product's owning runtime/bridge/PDC contracts exist.
// Callbacks acknowledge queuing rather than DSP application. When a native
// drag saturates the main FIFO, replace a superseded, undispatched value for
// that gesture. A standalone value can supersede another complete standalone
// edit. Explicit gesture boundaries and restart records are never replaced.
class Host final : public IHostApplication, public IComponentHandler, public IComponentHandler2 {
    static constexpr uint64_t HOST_OWNED_BIT=uint64_t{1}<<63;
    static constexpr uint64_t REF_COUNT_MASK=0xffffffffULL;
    std::atomic<uint64_t> ref_state{HOST_OWNED_BIT|1ULL};
    std::atomic<uint32> refusals{0}, tolerated_diagnostics{0};
    HostMessageDiagnostics message_trace{};
    std::unique_ptr<std::array<HostMessage,HOST_MESSAGE_COUNT>> messages;
    std::array<EditEvent,HOST_REQUEST_COUNT> requests{};
    std::array<EditEvent,HOST_EDIT_COUNT> edits{};
    OffThreadCallbackQueue off_thread_callbacks{};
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
    // Descriptor refresh preserves sorted IDs. Only independent Performs
    // supersede each other. A cohort must reach DSP as one ordered batch.
    std::array<std::atomic<uint64>,HOST_PARAMETER_COUNT> latest_perform{};
    void admit_value(ParameterSnapshot::Parameter& info,uint64 next) {
        info.editor_sequence=next;
        if(!cohort) latest_perform[info.sorted_slot].store(next,std::memory_order_release);
    }
    // Main-only fence for kParamValuesChanged restarts; worker samples the
    // matching atomic frontier before DSP so post-invalidation feedback applies.
    uint64 value_restart_floor=0;
    std::atomic<uint64> value_restart_frontier{0};
    // Editor admission also orders gesture and group boundaries. DSP feedback
    // retains its separate fence for the last meaningful value transition.
    std::atomic<uint64> editor_admission_sequence{0};
    std::atomic<CFRunLoopRef> main_wake_runloop{nullptr};
    std::atomic<CFRunLoopSourceRef> main_wake_source{nullptr};
    CFRunLoopRef retained_wake_runloop=nullptr;
    CFRunLoopSourceRef retained_wake_source=nullptr;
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
    ~Host() {
        if (retained_wake_source) CFRelease(retained_wake_source);
        if (retained_wake_runloop) CFRelease(retained_wake_runloop);
    }
    const HostMessageDiagnostics& message_diagnostics() const { return message_trace; }
    uint32 reference_count() const {
        return static_cast<uint32>(ref_state.load(std::memory_order_acquire)&REF_COUNT_MASK);
    }
    uint32 refusal_flags() const { return refusals.load(); }
    uint32 tolerated_flags() const { return tolerated_diagnostics.load(std::memory_order_relaxed); }
    // Do not invent an End or split an atomic group. The caller retains the
    // original source if closing the editor leaves an open gesture/cohort.
    // Normal dispatch, feedback and latency observations stay live.
    bool seal_editor_edits_on_control() {
        if(![NSThread isMainThread] || !accepting || dispatching || applying_saved_state ||
            editor_detaching) return false;
        drain_off_thread_callbacks_on_control();
        if(active_count || cohort) return false;
        editor_edits_sealed=true;
        return true;
    }
    // A temporary hold preserves already admitted edits and the live
    // processor. Only its exact owner can release it, even across retries.
    bool hold_editor_admission_on_control(uint64 ordinal) {
        if(![NSThread isMainThread] || !ordinal || !accepting || dispatching ||
            applying_saved_state || editor_edits_sealed || editor_detaching)
            return false;
        drain_off_thread_callbacks_on_control();
        if(active_count || cohort) return false;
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
        drain_off_thread_callbacks_on_control();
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
    uint32 PLUGIN_API addRef() override {
        uint64_t state=ref_state.load(std::memory_order_acquire);
        while ((state&REF_COUNT_MASK)<std::numeric_limits<uint32>::max()) {
            const uint64_t next=(state&HOST_OWNED_BIT)|((state&REF_COUNT_MASK)+1ULL);
            if (ref_state.compare_exchange_weak(
                    state,next,std::memory_order_acq_rel,std::memory_order_acquire))
                return static_cast<uint32>(next&REF_COUNT_MASK);
        }
        return static_cast<uint32>(state&REF_COUNT_MASK);
    }
    uint32 PLUGIN_API release() override {
        // Floor at 1 while Instance holds host custody so plugin over-release
        // cannot UAF or double-free Instance::host.
        uint64_t state=ref_state.load(std::memory_order_acquire);
        for (;;) {
            const uint32 count=static_cast<uint32>(state&REF_COUNT_MASK);
            const uint32 floor=(state&HOST_OWNED_BIT)?1u:0u;
            if (count<=floor) return count;
            const uint64_t next=(state&HOST_OWNED_BIT)|static_cast<uint64_t>(count-1u);
            if (ref_state.compare_exchange_weak(
                    state,next,std::memory_order_acq_rel,std::memory_order_acquire)) {
                const uint32 remaining=count-1u;
                if (!remaining) delete this;
                return remaining;
            }
        }
    }
    void release_host_owner() {
        uint64_t state=ref_state.load(std::memory_order_acquire);
        while (state&HOST_OWNED_BIT) {
            const uint32 count=static_cast<uint32>(state&REF_COUNT_MASK);
            const uint32 remaining=count>0?count-1u:0u;
            const uint64_t next=static_cast<uint64_t>(remaining);
            if (ref_state.compare_exchange_weak(
                    state,next,std::memory_order_acq_rel,std::memory_order_acquire)) {
                if (!remaining) delete this;
                return;
            }
        }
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
        if(![NSThread isMainThread]) return enqueue_off_thread_edit(0,GroupBegin,0);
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
        if(![NSThread isMainThread]) return enqueue_off_thread_edit(0,GroupEnd,0);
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
                }
        }
        if(terminal==GroupAborted) editor_frontier.store(sequence,std::memory_order_release);
        requests[(first+count++)%requests.size()]={sequence,cohort,0,0,terminal,false,cohort};
        cohort=0;refused_cohort=false;
        pending_edits.fetch_add(1,std::memory_order_release);
        editor_admission_sequence.store(sequence,std::memory_order_release);
        return terminal==GroupEnd?kResultOk:kResultFalse;
    }
    void set_main_wake(CFRunLoopRef runloop, CFRunLoopSourceRef source) {
        if (source && source != retained_wake_source) {
            CFRetain(source);
            if (retained_wake_source) CFRelease(retained_wake_source);
            retained_wake_source = source;
        }
        if (runloop && runloop != retained_wake_runloop) {
            CFRetain(runloop);
            if (retained_wake_runloop) CFRelease(retained_wake_runloop);
            retained_wake_runloop = runloop;
        }
        main_wake_source.store(source, std::memory_order_release);
        main_wake_runloop.store(runloop, std::memory_order_release);
    }
private:
    void wake_main_lane() const {
        if (auto* source = main_wake_source.load(std::memory_order_acquire))
            CFRunLoopSourceSignal(source);
        if (auto* runloop = main_wake_runloop.load(std::memory_order_acquire))
            CFRunLoopWakeUp(runloop);
    }
    void record_off_thread_kind(uint32 kind) {
        uint32 bit=kind<7?(1u<<kind):0u;
        const auto processing=processing_thread.load(std::memory_order_acquire);
        if(processing && pthread_equal(processing,pthread_self())) bit|=(1u<<7);
        off_thread_callbacks.seen_kinds.fetch_or(bit,std::memory_order_relaxed);
    }
    tresult enqueue_off_thread_edit(ParamID id,uint32 kind,ParamValue value) {
        if(!accepting.load(std::memory_order_acquire)) return kResultFalse;
        tolerated_diagnostics.fetch_or(WrongThread,std::memory_order_relaxed);
        if(kind==Perform) {
            if(!std::isfinite(value)) {
                tolerated_diagnostics.fetch_or(InvalidEdit|InvalidEditValue,std::memory_order_relaxed);
                return kInvalidArgument;
            }
            value=std::clamp(value,0.0,1.0);
        }
        record_off_thread_kind(kind);
        if(!off_thread_callbacks.push({value,id,kind})) {
            tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
            return kResultFalse;
        }
        wake_main_lane();
        return kResultOk;
    }
    void drain_off_thread_callbacks_on_control();
    tresult admit_grouped_edit(ParamID id,uint32 kind,ParamValue value) {
        if(![NSThread isMainThread]) return enqueue_off_thread_edit(id,kind,value);
        if(cohort && refused_cohort && kind!=End) return kResultFalse;
        const auto result=admit_edit(id,kind,value);
        if(result!=kResultOk && cohort) poison_cohort();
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
        const bool grouped=cohort!=0;
        requests[(first+count++)%requests.size()]={gesture,gesture,0,id,Begin,true,cohort,1,grouped};
        requests[(first+count++)%requests.size()]={gesture+1,gesture,value,id,Perform,false,cohort,1,grouped};
        requests[(first+count++)%requests.size()]={gesture+2,gesture,0,id,End,false,cohort,1,grouped};
        sequence=gesture+2;
        admit_value(info,gesture+1);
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
                admit_value(*info,next);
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
            admit_value(*info,next);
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
    tresult PLUGIN_API restartComponent(int32 flags) override;
    // At most one request and HOST_PARAMETER_COUNT value reads per call.
    // Only descriptor invalidations also query parameter info. A malformed or
    // reentrant read keeps the last accepted snapshot and stable ParamIDs.
    HostDispatch dispatch(IEditController* controller);
    // Only the control lane configures the admitted effect bus, before processing starts.
    void set_effect_midi_channels_on_control(int16 channels) { midi_mapping_channels=channels; }
    // Startup restoration must rescan actual controller values without
    // fabricating a plug-in restart request or IComponentHandler edit.
    HostDispatch refresh_on_control(IEditController* controller) {
        HostDispatch result{};result.metadata_revision=metadata.revision;
        return refresh_controller_on_control(controller,result);
    }
private:
    HostDispatch refresh_values_on_control(IEditController& controller,HostDispatch result);
    HostDispatch refresh_controller_on_control(IEditController* controller,HostDispatch result);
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
    bool synchronize_parameter_feedback(IEditController* controller);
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
    uint32 pending_parameter_edits() const {
        if(!accepting.load(std::memory_order_acquire)) return 0;
        return pending_edits.load(std::memory_order_acquire)+
            off_thread_callbacks.pending_edits.load(std::memory_order_acquire);
    }
    // Main-only monotonic admission revision also detects an edit that the
    // worker has already completed during a foreign state-read callback.
    uint64 callback_revision_on_control() const { return sequence; }
    uint64 editor_admission_sequence_on_worker() const {
        return editor_admission_sequence.load(std::memory_order_acquire);
    }
    // Last check before lending the queues to the SDK. A combined component
    // can move its own controller from process(), before feedback guards run.
    // Once loaned, the input is immutable until the processor returns.
    bool finalize_editor_input(const ProcessingParameterSnapshot& params,ParameterChanges& input,
        EditEvent* edits_to_apply,size_t count,std::optional<ParamID> dense=std::nullopt) const {
        for(size_t n=0;n<count;++n) {
            auto& edit=edits_to_apply[n];
            if(edit.kind!=Perform || edit.cohort || edit.id==dense) continue;
            const auto* info=params.find(edit.id);
            if(!info) return false;
            const auto slot=info-params.parameters.data();
            if(latest_perform[slot].load(std::memory_order_acquire)<=edit.sequence) continue;
            edit.superseded=true;
            // A newer staged edit already replaced this point in the queue.
            bool replaced=false;
            for(size_t i=n+1;i<count;++i)
                if(edits_to_apply[i].kind==Perform && edits_to_apply[i].id==edit.id) replaced=true;
            if(!replaced && !input.erase_initial_point(edit.id)) return false;
        }
        return true;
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
// Include the preallocated bounded message pool (including each slot's inline
// large binary storage) and both parameter inventories.
static_assert(sizeof(Host)+HOST_MESSAGE_COUNT*sizeof(HostMessage)+
    2*HOST_PARAMETER_COUNT*sizeof(ParameterSnapshot::Parameter)<24*1024*1024,
    "native host, message pool, binary attributes and both inventories stay below twenty-four MiB");
} // namespace hex_instance
#include "macos_host_dispatch.hpp"
