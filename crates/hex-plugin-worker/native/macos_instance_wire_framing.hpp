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
    if(!std::memcmp(magic,"HXVIOB01",8)) limit=51+hex_instance::max_instrument_outputs*(4+2*127);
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

} // namespace hex_instance_wire
