// Out-of-line Host dispatch, controller refresh, and parameter-feedback synchronization.
#pragma once

namespace hex_instance {
inline tresult PLUGIN_API Host::restartComponent(int32 flags) {
    if (![NSThread isMainThread]) {
        if (!accepting.load(std::memory_order_acquire)) return kResultFalse;
        tolerated_diagnostics.fetch_or(WrongThread,std::memory_order_relaxed);
        const uint32 bits=static_cast<uint32>(flags);
        if (bits & ~uint32{0xFFF}) {
            tolerated_diagnostics.fetch_or(UnknownRestart,std::memory_order_relaxed);
            return kInvalidArgument;
        }
        if (!bits) return kResultOk;
        record_off_thread_kind(Restart);
        if (!off_thread_callbacks.push({0,static_cast<ParamID>(bits),Restart})) {
            off_thread_callbacks.overflow_restarts.fetch_or(bits,std::memory_order_release);
        }
        wake_main_lane();
        return kResultOk;
    }
    if (!accepting) return kResultFalse;
    const bool latency_enabled=observes_latency_restarts.load(std::memory_order_acquire);
    // A feedback setter can report changed latency together with the value
    // or I/O change that caused it. Queue the refresh for the next dispatch.
    // Re-entry from metadata getters is still forbidden.
    constexpr int32 latency_flags = kLatencyChanged | kParamValuesChanged | kIoChanged;
    const bool latency_feedback = applying_feedback && (flags & kLatencyChanged) &&
                                  !(flags & ~latency_flags);
    if (dispatching && !latency_feedback) {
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

inline void Host::drain_off_thread_callbacks_on_control() {
    if (![NSThread isMainThread] || !accepting.load(std::memory_order_acquire) ||
        dispatching || applying_saved_state) return;
    if (const uint32 seen=off_thread_callbacks.seen_kinds.load(std::memory_order_relaxed)) {
        if (!off_thread_callbacks.logged_once.exchange(true,std::memory_order_relaxed)) {
            static const auto log=os_log_create("org.portalsurfer.hex.vst3","host");
            os_log(log,"vst3 off-thread IComponentHandler callback deferred to main thread (kinds=0x%x)",
                static_cast<unsigned>(seen));
        }
    }
    OffThreadCallback item{};
    for (size_t drained=0;drained<HOST_OFF_THREAD_CALLBACK_COUNT && off_thread_callbacks.pop(item);++drained) {
        if (item.kind==Restart) {
            (void)restartComponent(static_cast<int32>(item.id));
        } else if (item.kind==GroupBegin) {
            if (advertises_editor_groups && !editor_admission_closed()) {
                if (cohort) {
                    poison_cohort();
                } else if (sequence<=std::numeric_limits<uint64>::max()-2 && make_edit_room(2)) {
                    (void)startGroupEdit();
                } else {
                    tolerated_diagnostics.fetch_or(QueueFull,std::memory_order_relaxed);
                }
            }
        } else if (item.kind==GroupEnd) {
            if (advertises_editor_groups && !editor_admission_closed()) {
                if (cohort) {
                    (void)finishGroupEdit();
                } else {
                    tolerated_diagnostics.fetch_or(InvalidEdit,std::memory_order_relaxed);
                }
            }
        } else {
            (void)admit_grouped_edit(item.id,item.kind,item.value);
        }
        off_thread_callbacks.complete_popped_edit(item.kind);
    }
    if (const uint32 overflow=off_thread_callbacks.overflow_restarts.exchange(0,std::memory_order_acq_rel)) {
        (void)restartComponent(static_cast<int32>(overflow));
    }
}

inline HostDispatch Host::dispatch(IEditController* controller) {
    HostDispatch result{}; result.metadata_revision=metadata.revision;
    if (![NSThread isMainThread]) { refuse(WrongThread); result.disposition=HostDisposition::WrongThread; return result; }
    if (!accepting) { result.disposition=HostDisposition::Retiring; return result; }
    if (dispatching) { recursive=true; refuse(RecursiveRestart); result.disposition=HostDisposition::Recursive; return result; }
    drain_off_thread_callbacks_on_control();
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

inline HostDispatch Host::refresh_values_on_control(IEditController& controller,HostDispatch result) {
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

inline HostDispatch Host::refresh_controller_on_control(IEditController* controller,HostDispatch result) {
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
        // or combine kIsReadOnly with kCanAutomate. Normalize hidden and
        // read-only parameters to non-automatable, non-editable descriptors
        // without killing the helper.
        if(info.flags&ParameterInfo::kIsHidden) info.flags|=ParameterInfo::kIsReadOnly;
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
            current.sorted_slot=n;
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

inline bool Host::synchronize_parameter_feedback(IEditController* controller) {
    if(![NSThread isMainThread] || !accepting || dispatching) return false;
    drain_off_thread_callbacks_on_control();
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
        uint64 active_gesture=0;
        for(size_t i=0;i<active_tokens.size();++i)
            if(active_tokens[i] && active_ids[i]==value.id) {active_gesture=active_tokens[i];break;}
        const bool editing=active_gesture!=0;
        if(editing && value.editor_sequence<active_gesture) continue;
        if(!current_native && (editing || parameter.editor_sequence>value.editor_sequence ||
            parameter.feedback_floor>value.editor_sequence)) continue;
        // Even before the first editor gesture, an equal value needs no
        // setter. Setters can repaint or notify the vendor's editor.
        auto normalized=controller->getParamNormalized(value.id);
        if(recursive) return false;
        // End (including a synthetic standalone End) can precede this mirror.
        // Preserve independent movement and controller rounding after release.
        // A deferred controller still reports our last observation and needs
        // the setter. Later host-authored input follows the normal path.
        const bool moved_ahead=current_native && normalized!=parameter.value;
        if(!moved_ahead && normalized!=value.normalized) {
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
} // namespace hex_instance
