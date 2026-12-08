// Out-of-line Instance lifecycle: open, state restoration, bus/DSP configuration, and teardown.
#pragma once

namespace hex_instance {
inline bool Instance::open(IPluginFactory* admitted_factory,const TUID class_id,bool trace_messages,bool editor_groups,bool instrument) {
    if (![NSThread isMainThread] || used || !admitted_factory || quarantined.load())
        return false;
    used = true;
    factory = admitted_factory;
    factory->addRef();
    host = new(std::nothrow) Host(trace_messages,editor_groups,instrument);
    if (!host) return false;
    if (factory->createInstance(class_id, INLINE_UID_OF(IComponent),
                                reinterpret_cast<void**>(&component)) != kResultOk || !component)
        return false;
    if (component->initialize(static_cast<IHostApplication*>(host)) != kResultOk)
        return false;
    component_initialized = true;
    if (component->queryInterface(INLINE_UID_OF(IAudioProcessor),
                                   reinterpret_cast<void**>(&processor)) != kResultOk || !processor)
        return false;
    if (!optional(component, INLINE_UID_OF(IEditController), controller)) return false;
    if (controller) {
        bool same_object = false;
        if (!identity(component, controller, same_object) || !same_object) return false;
    } else {
        TUID controller_id{};
        const auto result = component->getControllerClassId(controller_id);
        if (result == kResultOk) {
            TUID zero{};
            if (same(controller_id, zero) ||
                factory->createInstance(controller_id, INLINE_UID_OF(IEditController),
                                        reinterpret_cast<void**>(&controller)) != kResultOk || !controller)
                return false;
            // A malformed factory may hand back the already initialized
            // component. Refuse before a second initialize on that object.
            bool same_object = false;
            if (!identity(component, controller, same_object) || same_object) return false;
            if (controller->initialize(static_cast<IHostApplication*>(host)) != kResultOk)
                return false;
            controller_initialized = true;
        } else if (result != kResultFalse && result != kNotImplemented && result != kNoInterface) {
            return false;
        }
    }
    if (controller) {
        if (controller->setComponentHandler(host) != kResultOk) return false;
        handler_set = true;
        if (!optional(component, INLINE_UID_OF(IConnectionPoint), component_connection) ||
            !optional(controller, INLINE_UID_OF(IConnectionPoint), controller_connection))
            return false;
        if (component_connection && controller_connection && controller_initialized) {
            if (component_connection->connect(controller_connection) != kResultOk) return false;
            connected_component = true;
            if (controller_connection->connect(component_connection) != kResultOk) return false;
            connected_controller = true;
        }
    }
    opened = true;
    return true;
}

inline bool Instance::restore_initial_state_on_control(const CapturedState& state) {
    if (![NSThread isMainThread] || !opened || !component_initialized ||
        configured || configuration_started || active || processing.load() ||
        quarantined.load() || restoration_started || !state.component ||
        state.component_bytes>StateStream::capacity ||
        state.controller_bytes>StateStream::capacity-state.component_bytes ||
        (!state.controller && state.controller_bytes) || (state.controller && !controller) ||
        state.bytes.size()!=state.component_bytes+state.controller_bytes) return false;
    restoration_started=true;
    restore_component_stream=new(std::nothrow) StateStream(state.bytes.data(),state.component_bytes);
    if (!restore_component_stream || !restore_component_stream->valid() ||
        host->apply_saved_state([&] { return component->setState(restore_component_stream); })!=kResultOk ||
        !restore_component_stream->valid() || !restore_component_stream->exclusive()) return false;
    if (controller) {
        if (!sync_controller_component_state(restore_component_stream)) return false;
        if (state.controller) {
            restore_controller_stream=new(std::nothrow) StateStream(
                state.controller_bytes ? state.bytes.data()+state.component_bytes : nullptr,state.controller_bytes);
            if (!restore_controller_stream || !restore_controller_stream->valid() ||
                host->apply_saved_state([&] { return controller->setState(restore_controller_stream); })!=kResultOk ||
                !restore_controller_stream->valid() || !restore_controller_stream->exclusive()) return false;
        }
        if (host->refresh_on_control(controller).disposition!=HostDisposition::Refreshed ||
            host->refusal_flags()) return false;
    }
    restored=true;return true;
}

inline bool Instance::restore_quiescent_state_on_control(const CapturedState& state) {
    if (![NSThread isMainThread] || !opened || !component_initialized ||
        !configured || !active || processing.load() || processing_fault.load() ||
        quarantined.load() || !state.component ||
        state.component_bytes>StateStream::capacity ||
        state.controller_bytes>StateStream::capacity-state.component_bytes ||
        (!state.controller && state.controller_bytes) || (state.controller && !controller) ||
        state.bytes.size()!=state.component_bytes+state.controller_bytes)
        return false;
    if (component->setActive(false)!=kResultOk) return refuse_cleanup();
    active=false;
    const auto* component_ptr=state.component_bytes ? state.bytes.data() : nullptr;
    if (!restore_component_stream) {
        restore_component_stream=new(std::nothrow) StateStream(component_ptr,state.component_bytes);
        if (!restore_component_stream || !restore_component_stream->valid())
            return refuse_cleanup();
    } else if (!restore_component_stream->reset_read_only_on_control(component_ptr,state.component_bytes)) {
        return refuse_cleanup();
    }
    if (host->apply_saved_state([&] { return component->setState(restore_component_stream); })!=kResultOk ||
        !restore_component_stream->valid() || !restore_component_stream->exclusive())
        return refuse_cleanup();
    if (controller) {
        if (!sync_controller_component_state(restore_component_stream)) return refuse_cleanup();
        if (state.controller) {
            const auto* controller_ptr=state.controller_bytes ? state.bytes.data()+state.component_bytes : nullptr;
            if (!restore_controller_stream) {
                restore_controller_stream=new(std::nothrow) StateStream(controller_ptr,state.controller_bytes);
                if (!restore_controller_stream || !restore_controller_stream->valid())
                    return refuse_cleanup();
            } else if (!restore_controller_stream->reset_read_only_on_control(controller_ptr,state.controller_bytes)) {
                return refuse_cleanup();
            }
            if (host->apply_saved_state([&] { return controller->setState(restore_controller_stream); })!=kResultOk ||
                !restore_controller_stream->valid() || !restore_controller_stream->exclusive())
                return refuse_cleanup();
        }
        if (host->refresh_on_control(controller).disposition!=HostDisposition::Refreshed ||
            host->refusal_flags())
            return refuse_cleanup();
    }
    if (component->setActive(true)!=kResultOk) return refuse_cleanup();
    active=true;
    restored=true;
    return true;
}

inline ConfigurationResult Instance::configure(const ProcessingConfiguration& request,bool report_output_buses,
                                               std::optional<uint8_t> discrete_aux_limit) {
    if (![NSThread isMainThread] || !opened || !component_initialized || !processor ||
        active || configuration_started || processing.load() || quarantined.load())
        return ConfigurationResult::InvalidState;
    if (!valid_configuration(request) ||
        (discrete_aux_limit && *discrete_aux_limit>max_discrete_aux_stereo_buses))
        return ConfigurationResult::InvalidConfiguration;
    // The wire stays float. Only a double-only processor needs conversion.
    if (request.precision!=kSample32) return ConfigurationResult::UnsupportedPrecision;
    configuration_started = true;
    if (processor->canProcessSampleSize(kSample32)!=kResultOk) {
        if (processor->canProcessSampleSize(kSample64)!=kResultOk)
            return ConfigurationResult::UnsupportedPrecision;
        double_processing_.reset(new (std::nothrow) DoubleProcessing);
        if (!double_processing_ || !double_processing_->reserve(request.maximum_frames))
            return ConfigurationResult::SetupRefused;
    }
    const auto input_count=component->getBusCount(kAudio,kInput);
    const auto output_count=component->getBusCount(kAudio,kOutput);
    // An instrument may advertise one main or auxiliary audio input. Keep
    // its native layout and provide silence in that SDK slot; the wire and
    // graph still see a zero-input instrument.
    auto sdk=request;
    const bool silent_input=!request.input_channels && input_count==1;
    BusType first_input_type=kMain;
    if (silent_input) {
        BusInfo info{};
        if (!audio_bus_info(component,kInput,0,info) || info.channelCount>2 ||
            (info.busType!=kMain && info.busType!=kAux))
            return ConfigurationResult::UnsupportedTopology;
        first_input_type=info.busType;
        sdk.input_channels=info.channelCount;
        sdk.input_enabled=true;
    }
    const bool multiple_outputs=!request.input_channels && output_count>1;
    const int32 max_outputs=discrete_aux_limit
        ? 1+static_cast<int32>(*discrete_aux_limit)
        : max_instrument_outputs;
    BusInfo first_output{};
    if (!audio_buses(component,kInput,input_count,sdk.input_channels,false,first_input_type) ||
        (multiple_outputs
            ? output_count>max_outputs || !request.output_enabled ||
                !audio_bus_info(component,kOutput,0,kMain,first_output)
            : !audio_buses(component,kOutput,output_count,request.output_channels,false)))
        return ConfigurationResult::UnsupportedTopology;
    int32 event_channels=0;
    const auto event_count=component->getBusCount(kEvent,kInput);
    // Instruments require a supported layout. Effects may keep processing
    // audio when bus zero is absent or cannot supply main MIDI events.
    if (!request.input_channels && (event_count<0 || event_count>1))
        return ConfigurationResult::UnsupportedTopology;
    if (event_count>0) {
        BusInfo event{};
        if (component->getBusInfo(kEvent,kInput,0,event)==kResultOk &&
            event.mediaType==kEvent && event.direction==kInput && event.busType==kMain &&
            event.channelCount>=1 && event.channelCount<=16) {
            event_channels=event.channelCount;
        } else if (!request.input_channels) {
            return ConfigurationResult::UnsupportedTopology;
        }
    }
    int32 output_event_channels=0;
    const auto output_event_buses=component->getBusCount(kEvent,kOutput);
    if(output_event_buses<0 || output_event_buses>1) return ConfigurationResult::UnsupportedTopology;
    if(output_event_buses==1) {
        BusInfo info{};
        if(component->getBusInfo(kEvent,kOutput,0,info)!=kResultOk || info.mediaType!=kEvent ||
            info.direction!=kOutput || info.busType!=kMain || info.channelCount<1 || info.channelCount>16)
            return ConfigurationResult::UnsupportedTopology;
        output_event_channels=info.channelCount;
    }
    if (silent_input && !event_channels) return ConfigurationResult::UnsupportedTopology;
    auto main_input=arrangement(sdk.input_channels);
    if (silent_input &&
        (processor->getBusArrangement(kInput,0,main_input)!=kResultOk ||
         SpeakerArr::getChannelCount(main_input)!=sdk.input_channels))
        return ConfigurationResult::ArrangementMismatch;
    const auto main_output=arrangement(request.output_channels);
    AudioInputLayout inputs{};
    if (input_count) inputs[0]=main_input;
    const auto auxiliary_input_matches=[&](int32 index,SpeakerArrangement& actual) {
        BusInfo info{};
        return audio_bus_info(component,kInput,index,kAux,info) &&
            processor->getBusArrangement(kInput,index,actual)==kResultOk &&
            actual && SpeakerArr::getChannelCount(actual)==info.channelCount;
    };
    for (int32 i=1;i<input_count;++i)
        if (!auxiliary_input_matches(i,inputs[i])) return ConfigurationResult::ArrangementMismatch;
    InstrumentOutputLayout outputs{};
    outputs[0]=main_output;
    const auto additional_output_matches=[&](int32 index,SpeakerArrangement& actual) {
        BusInfo info{};
        if (!(audio_bus_info(component,kOutput,index,info) &&
            (info.busType==kMain || info.busType==kAux) &&
            processor->getBusArrangement(kOutput,index,actual)==kResultOk &&
            SpeakerArr::getChannelCount(actual)==info.channelCount)) return false;
        if (output_bus_info_) output_bus_info_[index]=info;
        return true;
    };
    for (int32 i=1;i<output_count;++i)
        if (!additional_output_matches(i,outputs[i])) return ConfigurationResult::ArrangementMismatch;
    SpeakerArrangement observed{};
    // Some instruments refuse a redundant setBusArrangements call.
    const bool reuse_layout=(silent_input || multiple_outputs) &&
        processor->getBusArrangement(kOutput,0,observed)==kResultOk && observed==main_output;
    auto requested_inputs=inputs;
    auto requested_outputs=outputs;
    if (!reuse_layout &&
        processor->setBusArrangements(input_count?requested_inputs.data():nullptr,input_count,
                                      requested_outputs.data(),output_count)!=kResultOk)
        return ConfigurationResult::ArrangementRefused;
    if (component->getBusCount(kAudio,kInput)!=input_count ||
        component->getBusCount(kAudio,kOutput)!=output_count ||
        !audio_buses(component,kInput,input_count,sdk.input_channels,true,first_input_type) ||
        !audio_bus_info(component,kOutput,0,kMain,first_output) ||
        first_output.channelCount!=request.output_channels ||
        processor->getBusArrangement(kOutput,0,observed)!=kResultOk || observed!=main_output ||
        (input_count && (processor->getBusArrangement(kInput,0,observed)!=kResultOk || observed!=main_input)))
        return ConfigurationResult::ArrangementMismatch;
    for (int32 i=1;i<input_count;++i)
        if (!auxiliary_input_matches(i,observed) || observed!=inputs[i])
            return ConfigurationResult::ArrangementMismatch;
    if (report_output_buses) {
        output_bus_info_.reset(new (std::nothrow) BusInfo[output_count]);
        if (!output_bus_info_) return ConfigurationResult::SetupRefused;
    }
    for (int32 i=1;i<output_count;++i)
        if (!additional_output_matches(i,observed) || observed!=outputs[i])
            return ConfigurationResult::ArrangementMismatch;
    ProcessSetup setup{};
    setup.processMode = request.process_mode; setup.symbolicSampleSize = double_processing_?kSample64:kSample32;
    setup.maxSamplesPerBlock = request.maximum_frames; setup.sampleRate = request.sample_rate;
    if (processor->setupProcessing(setup) != kResultOk) return ConfigurationResult::SetupRefused;
    // Activate the first stereo/mono kAux sidechain input bus on effects
    // when exposed; keep any additional trailing input buses inactive.
    int32 aux_in_channels=0;
    for (int32 i=1;i<input_count;++i) {
        BusInfo aux_info{};
        if (i==1 && request.input_channels>0 &&
            audio_bus_info(component,kInput,1,kAux,aux_info) &&
            aux_info.channelCount>=1 && aux_info.channelCount<=2 &&
            component->activateBus(kAudio,kInput,1,true)==kResultOk) {
            aux_in_channels=aux_info.channelCount;
            aux_input_channels_=aux_in_channels;
        } else if (component->activateBus(kAudio,kInput,i,false)!=kResultOk) {
            return ConfigurationResult::ActivationRefused;
        }
    }
    // Activate multi-out stereo/mono instrument buses when exposed so
    // voices routed to auxiliary buses render into real buffers; decline
    // or unsupported channel widths fall back to inactive null slots.
    output_bus_count_=output_count;
    uint32_t active_out_mask=0;
    for (int32 i=1;i<output_count;++i) {
        const int32 bus_channels=SpeakerArr::getChannelCount(outputs[i]);
        if (multiple_outputs && bus_channels>=1 && bus_channels<=2 &&
            component->activateBus(kAudio,kOutput,i,true)==kResultOk) {
            active_out_mask|=(uint32_t{1}<<i);
            active_aux_outputs_mask_=active_out_mask;
        } else if (component->activateBus(kAudio,kOutput,i,false)!=kResultOk) {
            return ConfigurationResult::ActivationRefused;
        }
    }
    if (component->activateBus(kAudio,kOutput,0,request.output_enabled)!=kResultOk)
        return ConfigurationResult::ActivationRefused;
    output_active = request.output_enabled;
    if (sdk.input_channels) {
        if (component->activateBus(kAudio,kInput,0,sdk.input_enabled)!=kResultOk)
            return ConfigurationResult::ActivationRefused;
        input_active = sdk.input_enabled;
    }
    if (event_channels) {
        if (component->activateBus(kEvent,kInput,0,true)!=kResultOk)
            return ConfigurationResult::ActivationRefused;
        event_input_channels_=event_channels;
    }
    if(output_event_channels) {
        if(component->activateBus(kEvent,kOutput,0,true)!=kResultOk) return ConfigurationResult::ActivationRefused;
        event_output_channels_=output_event_channels;
    }
    if (component->setActive(true) != kResultOk) return ConfigurationResult::ActivationRefused;
    active = true;
    configuration_=sdk;
    if (output_bus_info_) output_bus_info_[0]=first_output;
    if (double_processing_) {
        if (!double_processing_->aux_input.prepare(aux_in_channels,request.maximum_frames) ||
            !double_processing_->instrument_outputs.prepare(output_count,outputs,active_out_mask,request.maximum_frames))
            return ConfigurationResult::SetupRefused;
    } else {
        if (!aux_input_.prepare(aux_in_channels,request.maximum_frames) ||
            !instrument_outputs_.prepare(output_count,outputs,active_out_mask,request.maximum_frames))
            return ConfigurationResult::SetupRefused;
    }
    silent_input_=silent_input;
    configured = true;
    return ConfigurationResult::Prepared;
}

inline bool Instance::close_objects(bool clean_stop) {
    if (![NSThread isMainThread] || processing.load() || quarantined.load()) return false;
    if (host) host->stop_accepting();
    // Stop/join is the caller's prerequisite. Never release/unload past a
    // refused teardown step; its foreign state cannot be assumed rolled back.
    if (active) {
        if (component->setActive(false) != kResultOk) return refuse_cleanup();
        active = false;
    }
    // After a clean STOP, the joined worker and inactive component need no
    // further bus reconfiguration before checked termination. Partial or
    // failed setup retains the existing conservative cleanup path.
    if (clean_stop) {
        input_active = false;
        aux_input_channels_ = 0;
        active_aux_outputs_mask_ = 0;
        event_input_channels_ = 0;
        event_output_channels_ = 0;
        output_active = false;
    } else {
        if (aux_input_channels_) {
            if (component->activateBus(kAudio, kInput, 1, false) != kResultOk) return refuse_cleanup();
            aux_input_channels_ = 0;
        }
        for (int32 i = 1; i < output_bus_count_; ++i) {
            if (active_aux_outputs_mask_ & (uint32_t{1} << i)) {
                if (component->activateBus(kAudio, kOutput, i, false) != kResultOk) return refuse_cleanup();
            }
        }
        active_aux_outputs_mask_ = 0;
        if (input_active) {
            if (component->activateBus(kAudio, kInput, 0, false) != kResultOk) return refuse_cleanup();
            input_active = false;
        }
        if(event_output_channels_) {
            if(component->activateBus(kEvent,kOutput,0,false)!=kResultOk) return refuse_cleanup();
            event_output_channels_=0;
        }
        if (event_input_channels_) {
            if (component->activateBus(kEvent,kInput,0,false)!=kResultOk) return refuse_cleanup();
            event_input_channels_=0;
        }
        if (output_active) {
            if (component->activateBus(kAudio, kOutput, 0, false) != kResultOk) return refuse_cleanup();
            output_active = false;
        }
    }
    if (connected_controller) {
        if (controller_connection->disconnect(component_connection) != kResultOk) return refuse_cleanup();
        connected_controller = false;
    }
    if (connected_component) {
        if (component_connection->disconnect(controller_connection) != kResultOk) return refuse_cleanup();
        connected_component = false;
    }
    if (handler_set) {
        if (controller->setComponentHandler(nullptr) != kResultOk) return refuse_cleanup();
        handler_set = false;
    }
    if (controller_initialized) {
        if (controller->terminate() != kResultOk) return refuse_cleanup();
        controller_initialized = false;
    }
    if (component_initialized) {
        if (component->terminate() != kResultOk) return refuse_cleanup();
        component_initialized = false;
    }
    opened = false;
    if (controller_connection) { controller_connection->release(); controller_connection = nullptr; }
    if (component_connection) { component_connection->release(); component_connection = nullptr; }
    if (controller) { controller->release(); controller = nullptr; }
    if (processor) { processor->release(); processor = nullptr; }
    if (component) { component->release(); component = nullptr; }
    // Foreign component/controller references have retired first. A retained
    // stream keeps its control lease and module until process retirement.
    if (component_stream) {
        if (!component_stream->dispose_on_control()) return refuse_cleanup();
        component_stream=nullptr;
    }
    if (controller_stream) {
        if (!controller_stream->dispose_on_control()) return refuse_cleanup();
        controller_stream=nullptr;
    }
    if (restore_component_stream) {
        if (!restore_component_stream->dispose_on_control()) return refuse_cleanup();
        restore_component_stream=nullptr;
    }
    if (restore_controller_stream) {
        if (!restore_controller_stream->dispose_on_control()) return refuse_cleanup();
        restore_controller_stream=nullptr;
    }
    if (factory) { factory->release(); factory = nullptr; }
    return true;
}
} // namespace hex_instance
