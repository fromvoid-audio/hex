// Current source-bound startup and quiescence protocol. One retained duplex descriptor;
// plug-in stdio is disconnected before loading. No native pointer is serialized.
#pragma once
#include "macos_state_stream.hpp"
#include "macos_input_notes.hpp"
#include "macos_parameters.hpp"
#include "macos_editor_touch.hpp"
#include "macos_parameter_page.hpp"
#include "macos_processing.hpp"
#include "macos_instance_shm.hpp"
#include "pluginterfaces/vst/ivstmidicontrollers.h"
#include "pluginterfaces/vst/ivstprocesscontext.h"
#include "public.sdk/source/vst/utility/midiconvert.h"
#include <array>
#include <atomic>
#include <cerrno>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <mutex>
#include <optional>
#include <poll.h>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>
#include <sys/socket.h>
#include <unistd.h>

namespace hex_instance_wire {
constexpr size_t config_limit=2*4096+256, max_frames=256, header_size=64;
constexpr size_t timing_size=24;
constexpr size_t extended_timing_size=40;
using Bytes=std::vector<uint8_t>;
inline uint64_t number(const uint8_t* p,size_t n) {
    uint64_t value=0;for(size_t i=0;i<n;++i) value|=uint64_t(p[i])<<(i*8);return value;
}
inline void number(Bytes& out,uint64_t value,size_t n) {
    for(size_t i=0;i<n;++i) out.push_back(static_cast<uint8_t>(value>>(i*8)));
}
// Clean EOF differs from a partial frame. Only the processing lane reads PCM.
inline int read_exact(int fd,uint8_t* p,size_t n,bool frame_started=false) {
    size_t at=0;
    while(at<n) {
        // An incomplete frame must recheck EOF even if another observer has
        // consumed a socket wakeup. Idle header reads remain blocking; this
        // bounded poll only runs after a frame has begun and bytes are absent.
        const bool incomplete=frame_started || at!=0;
        auto count=incomplete ? ::recv(fd,p+at,n-at,MSG_DONTWAIT) : ::read(fd,p+at,n-at);
        if(count<0 && errno==EINTR) continue;
        if(count<0 && incomplete && (errno==EAGAIN || errno==EWOULDBLOCK)) {
            pollfd pending{fd,POLLIN,0};
            const auto ready=::poll(&pending,1,10);
            if(ready<0 && errno!=EINTR) return -1;
            if(ready>0 && (pending.revents&(POLLERR|POLLNVAL))) return -1;
            continue;
        }
        if(count<0) return -1;
        if(!count) return at? -1:0;
        at+=static_cast<size_t>(count);
    }
    return 1;
}
inline bool write_exact(int fd,const uint8_t* p,size_t n) {
    size_t at=0;
    while(at<n) {
        auto count=::write(fd,p+at,n-at);
        if(count<0 && errno==EINTR) continue;
        if(count<=0) return false;at+=static_cast<size_t>(count);
    }
    return true;
}
struct Reader {
    Bytes bytes;size_t at=0;
    uint64_t number(size_t n) {
        if(n>8 || at>bytes.size() || n>bytes.size()-at) throw std::runtime_error("truncated instance configuration");
        auto value=hex_instance_wire::number(bytes.data()+at,n);at+=n;return value;
    }
    template<size_t N> std::array<uint8_t,N> array() {
        std::array<uint8_t,N> result{};
        for(auto& v:result) v=static_cast<uint8_t>(number(1));return result;
    }
    std::string text() {
        const auto n=number(4);
        if(n>4096 || at>bytes.size() || n>bytes.size()-at) throw std::runtime_error("instance path bound");
        std::string result(reinterpret_cast<const char*>(bytes.data()+at),static_cast<size_t>(n));at+=static_cast<size_t>(n);
        if(result.empty() || result.find('\0')!=std::string::npos) throw std::runtime_error("invalid instance path");return result;
    }
};
inline Reader configuration(int fd) {
    std::array<uint8_t,12> header{};
    if(read_exact(fd,header.data(),header.size())!=1 || std::memcmp(header.data(),"HXVICF03",8))
        throw std::runtime_error("instance configuration frame refused");
    const auto size=number(header.data()+8,4);
    if(size>config_limit) throw std::runtime_error("instance configuration byte bound");
    Reader result{Bytes(static_cast<size_t>(size)),0};
    if(read_exact(fd,result.bytes.data(),result.bytes.size())!=1) throw std::runtime_error("truncated instance configuration");
    return result;
}
inline bool send(int fd,const char* magic,const Bytes& body) {
    size_t limit=8192;
    if(!std::memcmp(magic,"HXVIOB01",8)) limit=51+16*(4+2*127);
    if(!std::memcmp(magic,"HXVIMD03",8)) limit=131072;
    if(!std::memcmp(magic,"HXVIQF04",8)) limit=162+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVIAR03",8)) limit=170+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVIWR01",8)) limit=170+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVIRR04",8)) limit=172+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVIFA05",8)) limit=146+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVIRD06",8)) limit=87+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVICS02",8)) limit=62+hex_instance::StateStream::envelope_capacity;
    if(!std::memcmp(magic,"HXVLCA02",8)) limit=63+hex_instance::StateStream::envelope_capacity;
    if(body.size()>limit) return false;
    std::array<uint8_t,12> header{};std::memcpy(header.data(),magic,8);
    for(size_t i=0;i<4;++i) header[8+i]=static_cast<uint8_t>(body.size()>>(i*8));
    return write_exact(fd,header.data(),header.size()) && write_exact(fd,body.data(),body.size());
}
inline std::string hex(const uint8_t* p,size_t n) {
    constexpr char digits[]="0123456789abcdef";std::string value;value.reserve(n*2);
    for(size_t i=0;i<n;++i) { value.push_back(digits[p[i]>>4]);value.push_back(digits[p[i]&15]); }return value;
}
struct Config {
    uint64_t binding[4]{};
    std::array<uint8_t,16> cid{};
    std::array<uint8_t,32> executable_hash{},info_hash{};
    double rate=0;uint16_t maximum=0;uint8_t inputs=0,outputs=0,precision=0;
    std::string root,executable;
    explicit Config(Reader& in) {
        if(in.number(2)!=1) throw std::runtime_error("instance protocol version refused");
        for(auto& id:binding) { id=in.number(8);if(!id) throw std::runtime_error("instance binding missing"); }
        cid=in.array<16>();executable_hash=in.array<32>();info_hash=in.array<32>();
        auto bits=in.number(8);std::memcpy(&rate,&bits,8);
        maximum=static_cast<uint16_t>(in.number(2));inputs=static_cast<uint8_t>(in.number(1));outputs=static_cast<uint8_t>(in.number(1));
        precision=static_cast<uint8_t>(in.number(1));
        if(in.number(3)) throw std::runtime_error("instance reserved bytes refused");
        root=in.text();executable=in.text();
        bool nonzero=false;for(auto v:cid) nonzero=nonzero || v;
        if(in.at!=in.bytes.size() || !nonzero || !std::isfinite(rate) || rate<=0 || rate>768000 ||
            !maximum || maximum>max_frames || inputs>2 || !outputs || outputs>2 || precision!=0)
            throw std::runtime_error("instance configuration unsupported");
    }
    void stamp(Bytes& out) const { number(out,1,2);for(auto id:binding) number(out,id,8); }
};
// Startup is a separate bounded control frame, fully validated before module
// entry. Echoing its exact copied envelope in Facts binds restoration to this
// unique operation without treating an SDK capture as canonical state.
struct Startup {
    bool report_output_buses=false;
    std::optional<uint8_t> discrete_aux_limit;
    Bytes payload;
    hex_instance::CapturedState state{};
    bool restored() const { return !payload.empty(); }
    void acknowledge(Bytes& out) const {
        number(out,restored()?1:0,1);number(out,payload.size(),4);
        out.insert(out.end(),payload.begin(),payload.end());
    }
};
inline bool parse_state_envelope(const Config& config,const Bytes& payload,hex_instance::CapturedState& out) {
    const auto count=payload.size();
    if(count<96 || count>hex_instance::StateStream::envelope_capacity) return false;
    const auto* p=payload.data();
    if(std::memcmp(p,"HXVS",4) || p[4]!=1 || (p[5]&~3) || !(p[5]&1) || p[6] || p[7] ||
        std::memcmp(p+8,config.cid.data(),16) || std::memcmp(p+24,config.executable_hash.data(),32) ||
        std::memcmp(p+56,config.info_hash.data(),32)) return false;
    const auto component=number(p+88,4),controller=number(p+92,4);
    if(component>hex_instance::StateStream::capacity || controller>hex_instance::StateStream::capacity-component || (!(p[5]&2) && controller) || count!=96+component+controller)
        return false;
    out={};
    out.component=true;out.controller=(p[5]&2)!=0;
    out.component_bytes=static_cast<uint32_t>(component);
    out.controller_bytes=static_cast<uint32_t>(controller);
    out.bytes.assign(p+96,p+count);
    return true;
}
inline Startup startup(int fd,const Config& config) {
    std::array<uint8_t,12> header{};
    if(read_exact(fd,header.data(),header.size())!=1)
        throw std::runtime_error("startup state frame refused");
    const bool legacy=!std::memcmp(header.data(),"HXVIST02",8);
    const bool report_buses=!std::memcmp(header.data(),"HXVIST03",8);
    const bool discrete_aux=!std::memcmp(header.data(),"HXVIST04",8);
    if(!legacy && !report_buses && !discrete_aux)
        throw std::runtime_error("startup state frame refused");
    const size_t min_size=discrete_aux?40:39;
    const auto size=number(header.data()+8,4);
    if(size<min_size || size>min_size+hex_instance::StateStream::envelope_capacity)
        throw std::runtime_error("startup state frame bound");
    Reader in{Bytes(static_cast<size_t>(size)),0};
    if(read_exact(fd,in.bytes.data(),in.bytes.size())!=1 || in.number(2)!=1)
        throw std::runtime_error("truncated startup state frame");
    for(auto id:config.binding) if(in.number(8)!=id) throw std::runtime_error("startup state binding mismatch");
    Startup result{};
    result.report_output_buses=report_buses || discrete_aux;
    if(discrete_aux) {
        const auto limit=in.number(1);
        if(limit>static_cast<uint64_t>(hex_instance::max_discrete_aux_stereo_buses))
            throw std::runtime_error("discrete auxiliary output bus limit refused");
        result.discrete_aux_limit=static_cast<uint8_t>(limit);
    }
    const auto known=in.number(1),count=in.number(4);
    if(known>1 || count>hex_instance::StateStream::envelope_capacity || count!=in.bytes.size()-in.at || (!known && count) || (known && count<96))
        throw std::runtime_error("startup state extent refused");
    if(!known) return result;
    result.payload.assign(in.bytes.begin()+in.at,in.bytes.end());
    if(!parse_state_envelope(config,result.payload,result.state))
        throw std::runtime_error("startup state source envelope refused");
    return result;
}
struct Presentation {
    uint32_t input=0,output=0;
};
struct PresentationPlan {
    std::optional<Presentation> known;
    bool allow_unknown=false;
    uint8_t known_mode=1; // 1: both, 3: input only, 4: output only
};
inline bool known_presentation(uint64_t mode,uint32_t input,uint32_t output,PresentationPlan& result) {
    if((mode!=1 && mode!=3 && mode!=4) || (mode==3 && output) || (mode==4 && input)) return false;
    result.known=Presentation{input,output};result.known_mode=static_cast<uint8_t>(mode);return true;
}
// No SDK call occurs inside this parser. Unknown presentation is explicit and
// carries no invented numeric facts. Mixed modes reserve the unknown word as
// zero; the mode retains its unknown identity. All bounds/identity precede application.
inline bool presentation(int fd,const Config& config,PresentationPlan& result) {
    try {
        std::array<uint8_t,12> header{};
        if(read_exact(fd,header.data(),header.size())!=1 || std::memcmp(header.data(),"HXVIPR01",8)) return false;
        const auto size=number(header.data()+8,4);if(size!=35 && size!=43) return false;
        Reader in{Bytes(static_cast<size_t>(size)),0};
        if(read_exact(fd,in.bytes.data(),in.bytes.size())!=1 || in.number(2)!=1) return false;
        for(auto id:config.binding) if(in.number(8)!=id) return false;
        const auto mode=in.number(1);if(mode>4) return false;
        result={};
        result.allow_unknown=mode==2;
        if(mode==1 || mode==3 || mode==4) {
            const auto input=static_cast<uint32_t>(in.number(4)),output=static_cast<uint32_t>(in.number(4));
            if(!known_presentation(mode,input,output,result)) return false;
        }
        return in.at==in.bytes.size();
    } catch(const std::runtime_error&) { return false; }
}
inline float sample(const uint8_t* p) {
    const uint32_t bits=static_cast<uint32_t>(number(p,4));float value=0;std::memcpy(&value,&bits,4);return value;
}
inline void sample(uint8_t* p,float value) {
    uint32_t bits=0;std::memcpy(&bits,&value,4);for(size_t n=0;n<4;++n) p[n]=static_cast<uint8_t>(bits>>(n*8));
}
// Control/main-only atomic (graph, epoch) snapshot. The audio thread never touches it.
struct LiveBinding {
    mutable std::mutex mutex;
    uint64_t graph=0;
    uint64_t epoch=0;
    LiveBinding(uint64_t g,uint64_t e) : graph(g), epoch(e) {}
    std::pair<uint64_t,uint64_t> load() const {
        std::lock_guard<std::mutex> lock(mutex);
        return {graph,epoch};
    }
    void store(uint64_t g,uint64_t e) {
        std::lock_guard<std::mutex> lock(mutex);
        graph=g;
        epoch=e;
    }
};

struct Packet {
    static constexpr size_t timing_change_limit=7, timing_change_bytes=8+extended_timing_size;
    static constexpr size_t editor_touch_bytes=24, editor_restore_bytes=24;
    static constexpr size_t dense_header_bytes=8;
    static constexpr uint64_t dense_parameter_bit=0x0800;
    static constexpr uint64_t sdk_timing_bit=0x0400, sdk_thread_cpu_bit=0x0100;
    static constexpr uint64_t sidechain_pcm_bit=0x0200;
    static constexpr uint64_t discrete_aux_outputs_bit=0x0080;
    static constexpr size_t editor_target_bytes=16, editor_group_header_bytes=16;
    static constexpr size_t editor_group_bytes=editor_group_header_bytes+
        hex_instance::HOST_EDIT_COUNT*editor_target_bytes;
    static constexpr uint64_t editor_touch_bit=0x2000, editor_group_touch_bit=0x1000;
    static constexpr size_t max_discrete_aux_bytes=
        static_cast<size_t>(hex_instance::max_discrete_aux_stereo_buses)*max_frames*8;
    static constexpr size_t max_request_packet_bytes=header_size+max_frames*8+
        hex_instance::INPUT_NOTE_COUNT*12+hex_instance::PARAMETER_POINT_COUNT*20+
        extended_timing_size+timing_change_limit*timing_change_bytes+dense_header_bytes+
        max_frames*8+max_frames*8+editor_group_bytes;
    static constexpr size_t max_reply_packet_bytes=header_size+max_frames*8+
        hex_instance::OUTPUT_NOTE_COUNT*12+hex_instance::PARAMETER_POINT_COUNT*16+
        hex_instance::HOST_EDIT_COUNT*(32+editor_restore_bytes)+16+max_discrete_aux_bytes;
    static constexpr size_t packet_buffer_bytes=
        max_request_packet_bytes>max_reply_packet_bytes?max_request_packet_bytes:max_reply_packet_bytes;
    static_assert(packet_buffer_bytes<=hex_instance_shm::SLOT_CAPACITY,
                  "PCM packet buffer must fit in one shared-memory ring slot");
    struct TimingChange { uint16_t offset=0; Steinberg::Vst::ProcessContext context{}; };
    std::array<uint8_t,packet_buffer_bytes> bytes{};
    std::array<hex_instance::ParameterPoint,hex_instance::PARAMETER_POINT_COUNT> parameters{};
    std::array<uint32_t,hex_instance::PARAMETER_POINT_COUNT> authored_steps{};
    bool authored_parameters=false,manual_parameter=false,dense_parameter=false,observe_sdk_timing=false,observe_thread_cpu=false,has_sidechain=false,request_discrete_aux=false;
    size_t sidechain_offset=0;
    uint8_t reply_discrete_aux_bus_count=0,reply_discrete_aux_active_mask=0;
    const std::array<Steinberg::Vst::Sample32,2>* reply_discrete_aux_frames=nullptr;
    uint64_t sdk_process_ns=0,sdk_thread_cpu_ns=0;
    uint32_t dense_id=0,dense_steps=0;
    std::array<Steinberg::Vst::ParamValue,max_frames> dense_values{};
    std::array<hex_instance::InputNote,hex_instance::INPUT_NOTE_COUNT> notes{};
    struct ControllerPoint { uint16_t offset; uint8_t channel,controller; double normalized; };
    std::array<ControllerPoint,hex_instance::LEGACY_INPUT_NOTE_COUNT> controllers{};
    size_t note_count=0,controller_count=0;
    size_t parameter_count=0;
    std::array<std::array<uint8_t,12>,hex_instance::OUTPUT_NOTE_COUNT> output_events{};
    size_t output_event_count=0,reply_parameter_count=0,timing_change_count=0;
    bool reply_parameters_coalesced=false;
    std::array<hex_instance::ParameterPoint,hex_instance::PARAMETER_POINT_COUNT> reply_parameters{};
    std::array<TimingChange,timing_change_limit> timing_changes{};
    std::optional<Steinberg::Vst::ProcessContext> context;
    std::optional<hex_instance::EditorTouchPlanSet> editor_touch;
    std::array<hex_instance::EditorRestoration,hex_instance::HOST_EDIT_COUNT> editor_restore{};
    bool group_touch=false;
    uint16_t frames=0;bool stop=false,observe_latency=false,flush_idle_edits=false,release_gates=false;
    uint64_t next_graph=0,next_epoch=0;
    uint64_t capture_operation=0;
    uint64_t request_sequence=0,request_frame=0;
    uint64_t request_graph=0,request_epoch=0;
    std::optional<uint64_t> expected_editor_admission;
    hex_instance::ControllerQuery parameter_query{};
    PresentationPlan resumed_presentation;
    std::optional<Startup> restore_state;
    // 0 EOF/cancellation, 1 PCM, 2 terminal, 3 quiesce, 4 resume,
    // 5 quiescent capture, 6 live capture start, 7 live capture poll, 8 parameter-only flush,
    // 9 edit receipts, 10 controller page start, 11 controller page poll,
    // 12 explicit stopped component reactivation, 13 quiescent state restore, -1 malformed.
    // The audio lane reads with check_sequence=true; the dedicated control
    // channel reads non-DSP control requests with check_sequence=false.
    int read(int fd,const Config& config,uint64_t sequence,uint64_t frame,bool check_sequence=true,
             const LiveBinding* live_binding=nullptr,
             const hex_instance_shm::ShmRing* shm=nullptr) {
        auto* p=bytes.data();
        bool from_shm=false;
        size_t shm_packet_len=0;
        if(shm && shm->active()) {
            const auto first=read_exact(fd,p,1);
            if(first!=1) return first;
            if(p[0]==hex_instance_shm::DOORBELL_BYTE) {
                if(!shm->read_request(p,bytes.size(),shm_packet_len) || shm_packet_len<header_size) return -1;
                from_shm=true;
            } else {
                if(read_exact(fd,p+1,header_size-1,true)!=1) return -1;
            }
        } else {
            const auto received=read_exact(fd,p,header_size);
            if(received!=1) return received;
        }
        stop=!std::memcmp(p,"HXVE",4);
        const bool quiesce=!std::memcmp(p,"HXVQ",4),resume=!std::memcmp(p,"HXVR",4),capture=!std::memcmp(p,"HXVC",4);
        const bool edit_query=!std::memcmp(p,"HXVG",4);
        const bool reactivate=!std::memcmp(p,"HXVA",4);
        const bool restore=!std::memcmp(p,"HXVW",4);
        const bool page_start=!std::memcmp(p,"HXVM",4),page_poll=!std::memcmp(p,"HXVN",4);
        const bool live_start=!std::memcmp(p,"HXVL",4),live_poll=!std::memcmp(p,"HXVP",4);
        const bool pcm=!std::memcmp(p,"HXVB",4),flush=!std::memcmp(p,"HXVF",4);
        if(from_shm && !pcm) return -1;
        const auto wire_version=number(p+4,2);
        const bool guarded_flush=flush && wire_version==3;
        output_event_count=0;reply_parameter_count=0;
        reply_parameters_coalesced=false;
        expected_editor_admission.reset();
        restore_state.reset();
        constexpr uint64_t authored_bit=0x8000;
        authored_parameters=pcm && (wire_version&authored_bit);
        observe_sdk_timing=pcm && (wire_version&sdk_timing_bit);sdk_process_ns=0;
        observe_thread_cpu=pcm && (wire_version&sdk_thread_cpu_bit);sdk_thread_cpu_ns=0;
        if(observe_thread_cpu && !observe_sdk_timing) return -1;
        has_sidechain=pcm && (wire_version&sidechain_pcm_bit);sidechain_offset=0;
        request_discrete_aux=pcm && (wire_version&discrete_aux_outputs_bit);
        reply_discrete_aux_bus_count=0;reply_discrete_aux_active_mask=0;reply_discrete_aux_frames=nullptr;
        dense_parameter=pcm && (wire_version&dense_parameter_bit);
        if(dense_parameter && !authored_parameters) return -1;
        observe_editor_pcm=pcm && (wire_version&editor_pcm_bit);reply_editor_count=0;
        const bool touch=pcm && (wire_version&editor_touch_bit);
        group_touch=pcm && (wire_version&editor_group_touch_bit);
        if((touch && group_touch) || ((touch || group_touch) && !observe_editor_pcm)) return -1;
        editor_touch.reset();editor_restore={};
        const auto version=wire_version&~((authored_parameters?authored_bit:0)|
            (observe_editor_pcm?editor_pcm_bit:0)|(touch?editor_touch_bit:0)|
            (group_touch?editor_group_touch_bit:0)|(dense_parameter?dense_parameter_bit:0)|
            (observe_sdk_timing?sdk_timing_bit:0)|(observe_thread_cpu?sdk_thread_cpu_bit:0)|
            (has_sidechain?sidechain_pcm_bit:0)|(request_discrete_aux?discrete_aux_outputs_bit:0));
        release_gates=quiesce && version==2;
        observe_latency=edit_query && (version==2 || version==3);
        flush_idle_edits=edit_query && version==3;
        // Version 6 carries one to seven context changes (count in byte 12).
        // Byte 13 is one when compensation has no initial context. Each
        // record carries a strictly increasing u16 sample offset, six reserved
        // zero bytes and the 40-byte context.
        const bool sliced_timing=pcm && version==6;
        const bool no_initial_context=sliced_timing && p[13]==1;
        const bool extended_timing=pcm && (version==5 || sliced_timing);
        const bool timed=pcm && (version==4 || extended_timing);
        const bool identified_notes=pcm && (version==3 || timed);
        if((!stop && !quiesce && !resume && !capture && !live_start && !live_poll && !pcm && !flush && !edit_query && !page_start && !page_poll && !reactivate && !restore) ||
            ((pcm || flush || edit_query)?(version!=1 && version!=2 && !flush_idle_edits && !identified_notes && !guarded_flush):
                (version!=1 && !release_gates))) return -1;
        note_count=static_cast<size_t>(number(p+8,2));
        const bool dense_notes=note_count>hex_instance::LEGACY_INPUT_NOTE_COUNT;
        if (note_count>notes.size() || (dense_notes && !identified_notes) ||
            (note_count && !pcm) || (version==3 && pcm && !note_count)) return -1;
        const bool has_parameter_field=((pcm || flush) && version==2) || identified_notes || guarded_flush;
        parameter_count=has_parameter_field?static_cast<size_t>(number(p+10,2)):0;
        if(parameter_count>parameters.size() || (dense_parameter && !has_parameter_field) ||
            (authored_parameters && !parameter_count && !dense_parameter)) return -1;
        timing_change_count=sliced_timing?p[12]:0;
        if(sliced_timing && (!timing_change_count || timing_change_count>timing_changes.size() || p[13]>1)) return -1;
        for(size_t n=sliced_timing?14:(resume?11:(has_parameter_field?12:10));n<16;++n) if(p[n]) return -1;
        const auto [expected_graph,expected_epoch]=live_binding
            ? live_binding->load()
            : std::pair<uint64_t,uint64_t>{config.binding[2],config.binding[3]};
        request_graph=expected_graph;
        request_epoch=expected_epoch;
        const uint64_t expected_binding[4]={
            config.binding[0],
            config.binding[1],
            expected_graph,
            expected_epoch,
        };
        for(size_t n=0;n<4;++n) if(number(p+16+n*8,8)!=expected_binding[n]) return -1;
        frames=static_cast<uint16_t>(number(p+6,2));
        if(resume) {
            next_graph=number(p+48,8);next_epoch=number(p+56,8);
            if(frames || p[10]>4 || next_graph<config.binding[2] || next_epoch<=config.binding[3]) return -1;
            resumed_presentation={};
            resumed_presentation.allow_unknown=p[10]==2;
            if(p[10]==1 || p[10]==3 || p[10]==4) {
                if(read_exact(fd,p+header_size,8,true)!=1) return -1;
                if(!known_presentation(p[10],static_cast<uint32_t>(number(p+header_size,4)),static_cast<uint32_t>(number(p+header_size+4,4)),resumed_presentation)) return -1;
            }
            return 4;
        }
        request_sequence=number(p+48,8);
        request_frame=number(p+56,8);
        if(check_sequence) {
            if(request_sequence!=sequence || request_frame!=frame) return -1;
        } else {
            const bool control_allowed=page_start || page_poll || live_start || live_poll ||
                (edit_query && !flush_idle_edits);
            if(!control_allowed || !config.maximum ||
                request_sequence>std::numeric_limits<uint64_t>::max()/config.maximum ||
                request_frame!=request_sequence*config.maximum) return -1;
        }
        if(stop) return frames? -1:2;
        if(quiesce) return frames? -1:3;
        if(page_start || page_poll) {
            if(frames || read_exact(fd,p+header_size,287,true)!=1) return -1;
            capture_operation=number(p+header_size,8);
            parameter_query.first=static_cast<uint16_t>(number(p+header_size+8,2));
            parameter_query.revision=number(p+header_size+10,8);
            parameter_query.kind=p[header_size+18];
            parameter_query.id=static_cast<uint32_t>(number(p+header_size+19,4));
            parameter_query.bits=number(p+header_size+23,8);
            for(size_t n=0;n<128;++n) parameter_query.text[n]=static_cast<Steinberg::Vst::TChar>(number(p+header_size+31+n*2,2));
            if(!capture_operation || !hex_instance::valid_controller_query(parameter_query)) return -1;
            return page_start?10:11;
        }
        if(flush) {
            const size_t prefix=guarded_flush?16:8;
            if((version!=2 && !guarded_flush) || frames || (guarded_flush && !parameter_count) ||
               read_exact(fd,p+header_size,prefix+parameter_count*16,true)!=1) return -1;
            capture_operation=number(p+header_size,8);
            if(guarded_flush) expected_editor_admission=number(p+header_size+8,8);
            return capture_operation && parse_parameters(p+header_size+prefix,1)?8:-1;
        }
        if(restore) {
            if(frames || read_exact(fd,p+header_size,12,true)!=1) return -1;
            capture_operation=number(p+header_size,8);
            const auto count=number(p+header_size+8,4);
            if(!capture_operation || count<96 || count>hex_instance::StateStream::envelope_capacity) return -1;
            Startup next{};
            try {
                next.payload.resize(static_cast<size_t>(count));
            } catch(const std::bad_alloc&) { return -1; }
            if(read_exact(fd,next.payload.data(),next.payload.size(),true)!=1) return -1;
            if(!parse_state_envelope(config,next.payload,next.state)) return -1;
            restore_state=std::move(next);
            return 13;
        }
        if(capture || live_start || live_poll || edit_query || reactivate) {
            if(frames || read_exact(fd,p+header_size,8,true)!=1) return -1;
            capture_operation=number(p+header_size,8);return capture_operation?(reactivate?12:(edit_query?9:(live_start?6:(live_poll?7:5)))):-1;
        }
        if(!frames || frames>config.maximum || frame>std::numeric_limits<uint64_t>::max()-frames || sequence==std::numeric_limits<uint64_t>::max()) return -1;
        const size_t note_bytes=identified_notes?12:8;
        const size_t point_bytes=authored_parameters?20:16;
        const size_t clock_bytes=no_initial_context?0:(extended_timing?extended_timing_size:(timed?timing_size:0));
        const size_t dense_bytes=dense_parameter?dense_header_bytes+static_cast<size_t>(frames)*8:0;
        const size_t sidechain_bytes=has_sidechain?static_cast<size_t>(frames)*8:0;
        const auto payload_bytes=frames*8+note_count*note_bytes+parameter_count*point_bytes+clock_bytes+
            timing_change_count*timing_change_bytes+dense_bytes+sidechain_bytes;
        const auto touch_bytes=group_touch?editor_group_bytes:(touch?editor_touch_bytes:0);
        if(from_shm) {
            if(header_size+payload_bytes+touch_bytes!=shm_packet_len) return -1;
        } else if(read_exact(fd,p+header_size,payload_bytes+touch_bytes,true)!=1) return -1;
        if(has_sidechain) {
            sidechain_offset=header_size+payload_bytes-sidechain_bytes;
            for(size_t n=0;n<frames*2u;++n)
                if(!std::isfinite(sample(p+sidechain_offset+n*4))) return -1;
        }
        if(touch_bytes) {
            const auto* raw=p+header_size+payload_bytes;
            hex_instance::EditorTouchPlanSet plan{};
            plan.scope=number(raw,8);
            plan.count=group_touch?raw[8]:1;
            if(group_touch && (plan.count<2 || plan.count>plan.targets.size() || number(raw+9,7))) return -1;
            const auto* targets=raw+(group_touch?editor_group_header_bytes:8);
            for(size_t n=0;n<plan.count;++n) {
                const auto* row=targets+n*editor_target_bytes;
                auto& target=plan.targets[n];
                target.parameter=static_cast<uint32_t>(number(row,4));
                if(row[4]>1 || number(row+5,3)) return -1;
                target.reading=row[4]!=0;
                const auto bits=number(row+8,8);std::memcpy(&target.base,&bits,8);
            }
            if(group_touch && std::any_of(targets+plan.count*editor_target_bytes,raw+touch_bytes,
                    [](uint8_t byte) {return byte!=0;})) return -1;
            if(!plan.valid()) return -1;
            editor_touch=plan;
        }
        for(size_t n=0;n<frames*2u;++n) if(!std::isfinite(sample(p+header_size+n*4))) return -1;
        const auto* payload=p+header_size+frames*8;
        const auto event_count=note_count;
        note_count=0;controller_count=0;
        uint64_t previous_offset=0;
        for (size_t n=0;n<event_count;++n) {
            const auto* raw=payload+n*note_bytes;
            const auto offset=number(raw,2);
            const auto status=raw[3]&0xf0;
            const auto note_id=identified_notes?number(raw+8,4):0;
            if (offset>=frames || offset<previous_offset ||
                raw[4]>=128 || raw[5]>=128 || raw[6]>1 || raw[7] ||
                (dense_notes && !note_id) ||
                note_id>static_cast<uint64_t>(std::numeric_limits<int32_t>::max())) return -1;
            previous_offset=offset;
            if(status==0xb0 || status==0xd0 || status==0xe0) {
                using namespace Steinberg::Vst;
                const bool pressure=status==0xd0;
                if(raw[2]!=(pressure?2:3) || (pressure && raw[5])) return -1;
                if(note_id) {
                    const bool tuning=status==0xe0;
                    if(!tuning && (status!=0xb0 || raw[4]!=74)) return -1;
                    const int bend=(raw[4]|(raw[5]<<7))-8192;
                    const double cents=std::round(bend*4800.0/(bend<0?8192.0:8191.0));
                    notes[note_count++]={static_cast<int32_t>(offset),static_cast<int16_t>(raw[3]&15),
                        0,0,tuning?hex_instance::InputNoteKind::Tuning:hex_instance::InputNoteKind::Brightness,
                        static_cast<int32_t>(note_id),raw[6]!=0,tuning?0.5+cents/24000.0:raw[5]/127.0};
                    continue;
                }
                if(controller_count>=controllers.size()) return -1;
                auto& point=controllers[controller_count++];
                point.offset=static_cast<uint16_t>(offset);
                point.channel=raw[3]&15;
                if(pressure) {
                    point.controller=kAfterTouch;
                    point.normalized=static_cast<double>(raw[4])/127.0;
                } else if(status==0xe0) {
                    point.controller=kPitchBend;
                    point.normalized=midi14BitToNormalized<double>(raw[4]|(raw[5]<<7));
                } else {
                    point.controller=raw[4];
                    point.normalized=midi7BitToNormalized<double>(raw[5]);
                }
                continue;
            }
            if(raw[2]!=3 || (status!=0x80 && status!=0x90 && status!=0xa0)) return -1;
            using hex_instance::InputNoteKind;
            auto kind=InputNoteKind::Off;
            if(status==0xa0) kind=InputNoteKind::PolyPressure;
            else if(status==0x90 && raw[5]!=0) kind=InputNoteKind::On;
            notes[note_count++]={static_cast<int32_t>(offset),static_cast<int16_t>(raw[3]&0x0f),
                static_cast<int16_t>(raw[4]),raw[5],kind,
                note_id?static_cast<int32_t>(note_id):-1,raw[6]!=0};
        }
        const auto* points=payload+event_count*note_bytes;
        if(!parse_parameters(points,frames)) return -1;
        if(dense_parameter) {
            const auto* raw=p+header_size+payload_bytes-sidechain_bytes-dense_bytes;
            dense_id=static_cast<uint32_t>(number(raw,4));
            dense_steps=static_cast<uint32_t>(number(raw+4,4));
            if(dense_id>0x7FFFFFFFu || dense_steps>0x7FFFFFFFu) return -1;
            for(size_t n=0;n<parameter_count;++n) if(parameters[n].id==dense_id) return -1;
            if(editor_touch) for(size_t n=0;n<editor_touch->count;++n)
                if(editor_touch->targets[n].parameter==dense_id) return -1;
            for(size_t n=0;n<frames;++n) {
                const auto bits=number(raw+dense_header_bytes+n*8,8);
                auto& value=dense_values[n];std::memcpy(&value,&bits,8);
                if(!std::isfinite(value) || value<0 || value>1) return -1;
            }
        }
        context.reset();
        if(!timed) return 1;
        const auto* clock=points+parameter_count*point_bytes;
        if(!no_initial_context &&
            !parse_timing(clock,config.rate,extended_timing,version==5,context.emplace())) return -1;
        constexpr auto playing=Steinberg::Vst::ProcessContext::kPlaying;
        bool prior_playing=context && (context->state&playing);
        for(size_t index=0;index<timing_change_count;++index) {
            const auto* record=clock+clock_bytes+index*timing_change_bytes;
            const auto offset=number(record,2);
            auto& change=timing_changes[index];
            if(!offset || offset>=frames || number(record+2,6) ||
                (index && offset<=timing_changes[index-1].offset) ||
                !parse_timing(record+8,config.rate,true,false,change.context) ||
                (!prior_playing && !(change.context.state&playing))) return -1;
            change.offset=static_cast<uint16_t>(offset);
            prior_playing=(change.context.state&playing)!=0;
        }
        return 1;
    }
    bool parse_timing(const uint8_t* start,double rate,bool extended,bool require_extended_fields,
                      Steinberg::Vst::ProcessContext& value) {
        using Steinberg::Vst::ProcessContext;
        const auto frame=number(start,8),beat=number(start+8,8),tempo=number(start+16,4);
        const auto flags=start[20];
        const auto numerator=start[21],denominator=start[22];
        const auto cycle_start=extended?number(start+24,8):0;
        const auto cycle_end=extended?number(start+32,8):0;
        if(frame>static_cast<uint64_t>(std::numeric_limits<int64_t>::max()) ||
            (flags&~15) || (!extended && (flags&12)) || (require_extended_fields && !(flags&12)) ||
            start[23] || (!(flags&2) && beat) ||
            (!(flags&4) && (numerator || denominator)) ||
            ((flags&4) && (!numerator || numerator>99 || !denominator || denominator>64 ||
                          (denominator&(denominator-1)))) ||
            (!(flags&8) && (cycle_start || cycle_end)) ||
            ((flags&8) && cycle_start>=cycle_end)) return false;
        value={};
        value.sampleRate=rate;
        value.projectTimeSamples=static_cast<int64_t>(frame);
        if(flags&1) value.state|=ProcessContext::kPlaying;
        if(flags&2) {
            value.state|=ProcessContext::kProjectTimeMusicValid;
            value.projectTimeMusic=static_cast<double>(beat)/4294967296.0;
        }
        if(tempo) {
            value.state|=ProcessContext::kTempoValid;
            value.tempo=static_cast<double>(tempo)/1000000.0;
        }
        if(flags&4) {
            value.state|=ProcessContext::kTimeSigValid;
            value.timeSigNumerator=numerator;
            value.timeSigDenominator=denominator;
        }
        if(flags&8) {
            const auto start_music=static_cast<double>(cycle_start)/4294967296.0;
            const auto end_music=static_cast<double>(cycle_end)/4294967296.0;
            // Very distant raw endpoints can round to one SDK quarter-note value.
            if(start_music<end_music) {
                value.state|=ProcessContext::kCycleActive|ProcessContext::kCycleValid;
                value.cycleStartMusic=start_music;
                value.cycleEndMusic=end_music;
            }
        }
        return true;
    }
    bool parse_parameters(const uint8_t* start,int32_t limit) {
        manual_parameter=false;
        for(size_t n=0;n<parameter_count;++n) {
            const auto* point=start+n*(authored_parameters?20:16);
            auto& value=parameters[n];value.offset=static_cast<int32_t>(number(point,2));
            value.id=static_cast<uint32_t>(number(point+4,4));
            const auto bits=number(point+8,8);std::memcpy(&value.normalized,&bits,8);
            const auto kind=number(point+2,2);
            if(kind && (!authored_parameters || n || kind!=1 || value.offset)) return false;
            if(kind) manual_parameter=true;
            if((n && manual_parameter && parameters[0].id==value.id) ||
                value.offset>=limit || value.id>0x7FFFFFFFu ||
                !std::isfinite(value.normalized) || value.normalized<0 || value.normalized>1 ||
                (n && parameters[n-1].offset>value.offset)) return false;
            if(authored_parameters) {
                authored_steps[n]=static_cast<uint32_t>(number(point+16,4));
                if(kind?authored_steps[n]!=0:
                    authored_steps[n]>static_cast<uint32_t>(std::numeric_limits<int32_t>::max())) return false;
            }
        }
        return true;
    }
    // Bounded copied reply for output parameter feedback across one or more
    // SDK slices in a quantum. While total points stay within the fixed 128-point
    // wire budget (including 64+64 across two slices), every point is preserved
    // verbatim with its slice-adjusted sample offset. If a later slice exceeds
    // the 128-point wire budget, coalesce superseded earlier points by ParamID
    // (preserving chronological offset order) and retain at most the 128 latest
    // observations so multi-slice DSP output never terminates PCM delivery.
    bool append_parameter_reply(size_t offset,const hex_instance::ParameterChanges& output) {
        const auto compact_by_id=[&] {
            size_t kept=0;
            for(size_t i=0;i<reply_parameter_count;++i) {
                bool superseded=false;
                for(size_t j=i+1;j<reply_parameter_count;++j) {
                    if(reply_parameters[j].id==reply_parameters[i].id) { superseded=true;break; }
                }
                if(!superseded) reply_parameters[kept++]=reply_parameters[i];
            }
            reply_parameter_count=kept;
        };
        const auto erase_id=[&](uint32_t id) {
            size_t kept=0;
            for(size_t i=0;i<reply_parameter_count;++i) {
                if(reply_parameters[i].id!=id) reply_parameters[kept++]=reply_parameters[i];
            }
            reply_parameter_count=kept;
        };
        for(size_t n=0;n<output.size();++n) {
            hex_instance::ParameterPoint value{};if(!output.point(n,value)) return false;
            if(value.offset<0 || offset>static_cast<size_t>(frames) ||
               static_cast<size_t>(value.offset)>=static_cast<size_t>(frames)-offset) return false;
            value.offset+=static_cast<int32_t>(offset);
            if(reply_parameters_coalesced) {
                erase_id(value.id);
            } else if(reply_parameter_count==reply_parameters.size()) {
                reply_parameters_coalesced=true;
                compact_by_id();
                erase_id(value.id);
            }
            if(reply_parameter_count==reply_parameters.size()) {
                // More than 128 distinct IDs across multiple slices: drop the oldest
                // entry to keep the latest bounded 128 observations in offset order.
                for(size_t i=1;i<reply_parameter_count;++i) reply_parameters[i-1]=reply_parameters[i];
                --reply_parameter_count;
            }
            reply_parameters[reply_parameter_count++]=value;
        }
        for(size_t n=0;n<reply_parameter_count;++n) {
            const auto& value=reply_parameters[n];
            auto* point=bytes.data()+header_size+frames*8+n*16;
            point[0]=static_cast<uint8_t>(value.offset);point[1]=static_cast<uint8_t>(value.offset>>8);
            point[2]=point[3]=0;
            for(size_t byte=0;byte<4;++byte) point[4+byte]=static_cast<uint8_t>(value.id>>(byte*8));
            uint64_t bits=0;std::memcpy(&bits,&value.normalized,8);
            for(size_t byte=0;byte<8;++byte) point[8+byte]=static_cast<uint8_t>(bits>>(byte*8));
        }
        return true;
    }
    // Optional PCM reply tail. Each record is one effective offset-zero
    // input. The ordered receipt reader remains the only boundary owner.
    static constexpr uint64_t editor_pcm_bit=0x4000;
    static constexpr size_t editor_point_bytes=32;
    bool observe_editor_pcm=false;
    size_t reply_editor_count=0;
    bool append_editor_perform(const hex_instance::EditEvent& edit) {
        if(!observe_editor_pcm || reply_editor_count==hex_instance::HOST_EDIT_COUNT) return false;
        const auto offset=header_size+frames*8+reply_parameter_count*16+reply_editor_count*editor_point_bytes;
        if(offset+editor_point_bytes>bytes.size()) return false;
        auto* point=bytes.data()+offset;
        const auto put=[](uint8_t* out,uint64_t value,size_t count) {
            for(size_t n=0;n<count;++n) out[n]=static_cast<uint8_t>(value>>(n*8));
        };
        uint64_t normalized=0;std::memcpy(&normalized,&edit.normalized,8);
        put(point,edit.sequence,8);put(point+8,edit.gesture,8);put(point+16,normalized,8);
        put(point+24,edit.id,4);put(point+28,0,4);
        ++reply_editor_count;return true;
    }
    bool append_output_slice(size_t first,const hex_instance::OutputNotes& notes) {
        if(!notes.valid() || notes.size()>output_events.size()-output_event_count) return false;
        for(size_t n=0;n<notes.size();++n) {
            const auto& event=notes.at(n);
            const auto frame=first+static_cast<size_t>(event.sampleOffset);
            if(frame>=frames) return false;
            auto& out=output_events[output_event_count++];
            out={};out[0]=static_cast<uint8_t>(frame);out[1]=static_cast<uint8_t>(frame>>8);out[2]=3;
            out[6]=(event.flags&Steinberg::Vst::Event::kIsLive)?1:0;
            if(event.type==Steinberg::Vst::Event::kLegacyMIDICCOutEvent) {
                const auto message=hex_instance::channel_voice_output(event.midiCCOut);
                if(!message) return false;
                out[2]=message->length;
                std::copy(message->bytes.begin(),message->bytes.end(),out.begin()+3);
                continue;
            }
            int32_t id=-1;float value=0;
            switch(event.type) {
            case Steinberg::Vst::Event::kNoteOnEvent:
                out[3]=0x90|event.noteOn.channel;out[4]=event.noteOn.pitch;
                id=event.noteOn.noteId;value=event.noteOn.velocity;break;
            case Steinberg::Vst::Event::kNoteOffEvent:
                out[3]=0x80|event.noteOff.channel;out[4]=event.noteOff.pitch;
                id=event.noteOff.noteId;value=event.noteOff.velocity;break;
            case Steinberg::Vst::Event::kPolyPressureEvent:
                out[3]=0xa0|event.polyPressure.channel;out[4]=event.polyPressure.pitch;
                id=event.polyPressure.noteId;value=event.polyPressure.pressure;break;
            default: return false;
            }
            out[5]=static_cast<uint8_t>(std::lround(value*127.0f));
            // MIDI represents a zero-velocity note-on as a release. Preserve
            // the SDK gate even for an onset below the first velocity step.
            if(event.type==Steinberg::Vst::Event::kNoteOnEvent && !out[5]) out[5]=1;
            const uint32_t raw=id==-1?0u:(id==0?UINT32_MAX:static_cast<uint32_t>(id));
            for(size_t byte=0;byte<4;++byte) out[8+byte]=static_cast<uint8_t>(raw>>(byte*8));
        }
        return true;
    }
    bool write(int fd,const hex_instance_shm::ShmRing* shm=nullptr) {
        const uint8_t base_version=output_event_count?3:(reply_parameter_count?2:1);
        bytes[4]=static_cast<uint8_t>(base_version|(request_discrete_aux?discrete_aux_outputs_bit:0));
        bytes[5]=static_cast<uint8_t>(((observe_editor_pcm?editor_pcm_bit:0)|
            (group_touch?editor_group_touch_bit:(editor_touch?editor_touch_bit:0))|
            (observe_sdk_timing?sdk_timing_bit:0)|(observe_thread_cpu?sdk_thread_cpu_bit:0))>>8);
        bytes[8]=static_cast<uint8_t>(output_event_count);bytes[9]=0;
        bytes[10]=static_cast<uint8_t>(reply_parameter_count);
        std::fill(bytes.begin()+11,bytes.begin()+16,0); // Request timing is never echoed.
        bytes[12]=static_cast<uint8_t>(reply_editor_count);
        if(request_discrete_aux) {
            if(reply_discrete_aux_bus_count>hex_instance::max_discrete_aux_stereo_buses) return false;
            const uint8_t valid_mask=static_cast<uint8_t>((1u<<reply_discrete_aux_bus_count)-1u);
            if(reply_discrete_aux_active_mask&~valid_mask) return false;
            bytes[14]=reply_discrete_aux_bus_count;
            bytes[15]=reply_discrete_aux_active_mask;
        }
        auto size=header_size+frames*8+reply_parameter_count*16+reply_editor_count*editor_point_bytes;
        const auto put=[](uint8_t* dst,uint64_t value,size_t count) {
            for(size_t n=0;n<count;++n) dst[n]=static_cast<uint8_t>(value>>(n*8));
        };
        if(output_event_count) {
            const auto start=header_size+frames*8;
            const auto added=output_event_count*output_events.front().size();
            if(size+added>bytes.size()) return false;
            std::memmove(bytes.data()+start+added,bytes.data()+start,size-start);
            std::memcpy(bytes.data()+start,output_events.data(),added);
            size+=added;
        }
        for(const auto& restored:editor_restore) {
            if(!restored.sequence) break;
            if(!editor_touch || (!group_touch && bytes[13]) || size+editor_restore_bytes>bytes.size()) return false;
            auto* out=bytes.data()+size;
            put(out,restored.sequence,8);put(out+8,restored.gesture,8);
            put(out+16,restored.parameter,4);put(out+20,0,4);
            ++bytes[13];size+=editor_restore_bytes;
        }
        if(observe_sdk_timing) {
            if(size+8>bytes.size()) return false;
            put(bytes.data()+size,sdk_process_ns,8);size+=8;
        }
        if(observe_thread_cpu) {
            if(size+8>bytes.size()) return false;
            put(bytes.data()+size,sdk_thread_cpu_ns,8);size+=8;
        }
        if(request_discrete_aux && reply_discrete_aux_bus_count) {
            const size_t aux_frames=static_cast<size_t>(reply_discrete_aux_bus_count)*static_cast<size_t>(frames);
            const size_t aux_bytes=aux_frames*8;
            if(!reply_discrete_aux_frames || aux_bytes>bytes.size()-size) return false;
            for(size_t n=0;n<aux_frames;++n) {
                sample(bytes.data()+size+n*8,reply_discrete_aux_frames[n][0]);
                sample(bytes.data()+size+n*8+4,reply_discrete_aux_frames[n][1]);
            }
            size+=aux_bytes;
        }
        if(shm && shm->active()) {
            if(!shm->write_reply(bytes.data(),size)) return false;
            const uint8_t doorbell=hex_instance_shm::DOORBELL_BYTE;
            return write_exact(fd,&doorbell,1);
        }
        return write_exact(fd,bytes.data(),size);
    }
};
} // namespace hex_instance_wire
