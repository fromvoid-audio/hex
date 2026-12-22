#pragma once
// Wire framing constants and length-delimited stdin/stdout helpers for the
// persistent isolated arm64 macOS CLAP helper (`HCLPPQ01`/`HCLPPR01`).

#include "../offline_wire.hpp"
#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <errno.h>
#include <string>
#include <unistd.h>
#include <vector>

namespace PersistentHelper {

using namespace Controlled;

constexpr size_t MAX_FRAME_PAYLOAD = 256 * 1024;
constexpr uint32_t MAX_BLOCK_FRAMES = 1024;
constexpr uint32_t MAX_BLOCK_EVENTS = 128;
constexpr size_t MAX_STATE_BYTES = 65536;
constexpr uint32_t MAX_PARAMS = 64;
constexpr uint32_t MAX_LATENCY_FRAMES = 4096;
constexpr uint32_t MAX_TAIL_FRAMES = 4096;
constexpr unsigned MAX_OP_CALLBACKS = 128;
constexpr size_t MAX_LIFECYCLE_LOG = 256;
constexpr size_t MAX_GUI_EVENTS = 128;
constexpr uint32_t GUI_MIN_DIM = 64;
constexpr uint32_t GUI_MAX_DIM = 8192;
constexpr double GUI_MIN_SCALE = 0.5;
constexpr double GUI_MAX_SCALE = 4.0;

constexpr uint8_t OP_DISCOVER = 22;
constexpr uint8_t OP_CREATE_INIT = 1;
constexpr uint8_t OP_QUERY_PORTS = 2;
constexpr uint8_t OP_ACTIVATE = 3;
constexpr uint8_t OP_START_PROCESSING = 4;
constexpr uint8_t OP_PROCESS_BLOCK = 5;
constexpr uint8_t OP_STOP_PROCESSING = 6;
constexpr uint8_t OP_DEACTIVATE = 7;
constexpr uint8_t OP_FLUSH_PARAMS = 8;
constexpr uint8_t OP_SAVE_STATE = 9;
constexpr uint8_t OP_LOAD_STATE = 10;
constexpr uint8_t OP_RESET = 11;
constexpr uint8_t OP_DESTROY_UNLOAD = 12;
constexpr uint8_t OP_GUI_QUERY = 13;
constexpr uint8_t OP_GUI_CREATE = 14;
constexpr uint8_t OP_GUI_SET_SCALE = 15;
constexpr uint8_t OP_GUI_SET_SIZE = 16;
constexpr uint8_t OP_GUI_SET_PARENT = 17;
constexpr uint8_t OP_GUI_SHOW = 18;
constexpr uint8_t OP_GUI_HIDE = 19;
constexpr uint8_t OP_GUI_DESTROY = 20;
constexpr uint8_t OP_GUI_DRAIN_EVENTS = 21;

constexpr uint16_t ERR_PROTOCOL = 1;
constexpr uint16_t ERR_GENERATION = 2;
constexpr uint16_t ERR_PHASE = 3;
constexpr uint16_t ERR_INIT_FAILED = 4;
constexpr uint16_t ERR_BUS_LAYOUT = 5;
constexpr uint16_t ERR_ACTIVATE_FAILED = 6;
constexpr uint16_t ERR_VALIDATION = 7;
constexpr uint16_t ERR_STATE_LOAD_REFUSED = 8;
constexpr uint16_t ERR_STATE_SAVE_FAILED = 9;
constexpr uint16_t ERR_PROCESS_FAULT = 10;
constexpr uint16_t ERR_TEARDOWN_FAULT = 11;
constexpr uint16_t ERR_GUI_UNSUPPORTED = 12;
constexpr uint16_t ERR_GUI_FAILED = 13;

constexpr uint8_t GUI_EV_REQUEST_RESIZE = 1;
constexpr uint8_t GUI_EV_REQUEST_SHOW = 2;
constexpr uint8_t GUI_EV_REQUEST_HIDE = 3;
constexpr uint8_t GUI_EV_CLOSED = 4;
constexpr uint8_t GUI_EV_RESIZE_HINTS_CHANGED = 5;

struct GuiHostEvent {
  uint8_t kind = 0;
  uint64_t gui_gen = 0;
  uint32_t width = 0;
  uint32_t height = 0;
  bool was_destroyed = false;
};

constexpr uint32_t STATUS_SLEEP_SKIPPED = 5;

inline int g_ipc_in_fd = STDIN_FILENO;
inline int g_ipc_out_fd = STDOUT_FILENO;

enum class ReadResult { Ok, Eof, Error };

ReadResult read_exact(int fd, uint8_t* buf, size_t n) {
  size_t off = 0;
  while (off < n) {
    ssize_t got = ::read(fd, buf + off, n - off);
    if (got < 0 && errno == EINTR) continue;
    if (got == 0) return off == 0 ? ReadResult::Eof : ReadResult::Error;
    if (got < 0) return ReadResult::Error;
    off += size_t(got);
  }
  return ReadResult::Ok;
}

bool write_exact(int fd, const uint8_t* buf, size_t n) {
  size_t off = 0;
  while (off < n) {
    ssize_t sent = ::write(fd, buf + off, n - off);
    if (sent < 0 && errno == EINTR) continue;
    if (sent <= 0) return false;
    off += size_t(sent);
  }
  return true;
}

bool send_frame(const std::vector<uint8_t>& payload) {
  if (payload.size() > MAX_FRAME_PAYLOAD) return false;
  uint8_t hdr[12];
  std::memcpy(hdr, "HCLPPR01", 8);
  uint32_t len = uint32_t(payload.size());
  for (unsigned i = 0; i < 4; ++i) hdr[8 + i] = uint8_t(len >> (8 * i));
  return write_exact(g_ipc_out_fd, hdr, sizeof(hdr)) &&
         (payload.empty() || write_exact(g_ipc_out_fd, payload.data(), payload.size()));
}

void write_error(uint64_t instance_gen, uint64_t op_gen, uint8_t opcode,
                 uint16_t err_code, bool faulted, const std::string& msg,
                 const std::vector<std::string>& lifecycle = {}) {
  auto build = [&](bool include_lifecycle) {
    Writer w;
    w.u(instance_gen, 8);
    w.u(op_gen, 8);
    w.u(opcode, 1);
    w.u(0, 1);
    w.u(err_code, 2);
    w.u(faulted ? 1 : 0, 1);
    std::string clipped = msg.size() > 500 ? msg.substr(0, 500) : msg;
    w.text(clipped);
    if (include_lifecycle) {
      size_t lc = std::min(lifecycle.size(), MAX_LIFECYCLE_LOG);
      w.u(lc, 4);
      for (size_t i = 0; i < lc; ++i) w.text(lifecycle[i]);
    } else {
      w.u(0, 4);
    }
    return w;
  };
  Writer w = build(true);
  if (w.b.size() > MAX_FRAME_PAYLOAD) {
    w = build(false);
  }
  if (!send_frame(w.b)) {
    std::_Exit(4);
  }
}

void write_ok(uint64_t instance_gen, uint64_t op_gen, uint8_t opcode,
              const Writer& body) {
  Writer w;
  w.u(instance_gen, 8);
  w.u(op_gen, 8);
  w.u(opcode, 1);
  w.u(1, 1);
  if (!body.b.empty()) w.raw(body.b.data(), body.b.size());
  if (w.b.size() > MAX_FRAME_PAYLOAD) {
    write_error(instance_gen, op_gen, opcode, ERR_PROTOCOL, false,
                "response frame exceeds maximum payload size");
    return;
  }
  if (!send_frame(w.b)) {
    std::_Exit(4);
  }
}

}  // namespace PersistentHelper
