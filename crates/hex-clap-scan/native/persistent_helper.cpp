// ORIGINAL bounded persistent isolated CLAP helper for macOS arm64.
// Manages one isolated CLAP plugin instance across its full lifecycle over
// length-delimited binary stdin/stdout frames. No third-party admission or
// realtime callback claims.

#include "persistent/dsp_ops.hpp"
#include "persistent/gui_ops.hpp"
#include "persistent/lifecycle_ops.hpp"
#include <cstdio>
#include <cstring>
#include <stdexcept>
#include <string>
#include <sys/resource.h>
#include <unistd.h>
#include <vector>

using namespace Controlled;
using namespace PersistentHelper;

int main(int argc, char** argv) {
#if defined(__APPLE__) && defined(__aarch64__)
  if (argc == 2 && !std::strcmp(argv[1], "--runtime-identity")) {
    try {
      std::puts(HexMacRuntime::snapshot().c_str());
      return 0;
    } catch (const std::exception& e) {
      std::fprintf(stderr, "runtime identity: %s\n", e.what());
      return 2;
    }
  }
#endif
  rlimit core{0, 0};
  setrlimit(RLIMIT_CORE, &core);

  if (argc != 2) {
    std::fputs("usage: hex-clap-persistent-helper <instance_gen>\n", stderr);
    return 2;
  }
  uint64_t expected_gen = 0;
  try {
    size_t idx = 0;
    std::string arg(argv[1]);
    expected_gen = std::stoull(arg, &idx, 10);
    if (idx != arg.size() || expected_gen == 0) return 2;
  } catch (...) {
    return 2;
  }

  Session session;
#if defined(__APPLE__) && defined(__aarch64__)
  try {
    session.runtime_before = HexMacRuntime::snapshot();
  } catch (const std::exception& e) {
    std::fprintf(stderr, "initial runtime snapshot failed: %s\n", e.what());
    return 2;
  }
#endif

  uint64_t last_op_gen = 0;
  bool keep_running = true;

  while (keep_running) {
    uint8_t hdr[12];
    ReadResult rr = read_exact(STDIN_FILENO, hdr, sizeof(hdr));
    if (rr == ReadResult::Eof) break;
    if (rr != ReadResult::Ok) return 2;
    if (std::memcmp(hdr, "HCLPPQ01", 8) != 0) return 2;

    uint32_t payload_len = 0;
    for (unsigned i = 0; i < 4; ++i) payload_len |= uint32_t(hdr[8 + i]) << (8 * i);
    if (payload_len < 17 || payload_len > MAX_FRAME_PAYLOAD) return 2;

    std::vector<uint8_t> payload(payload_len);
    if (read_exact(STDIN_FILENO, payload.data(), payload.size()) != ReadResult::Ok) {
      return 2;
    }

    uint64_t req_gen = 0;
    uint64_t op_gen = 0;
    uint8_t opcode = 0;
    try {
      Reader r{payload};
      req_gen = r.u(8);
      op_gen = r.u(8);
      opcode = uint8_t(r.u(1));

      if (req_gen != expected_gen || op_gen <= last_op_gen) {
        write_error(expected_gen, op_gen, opcode, ERR_GENERATION, session.faulted,
                    "stale or mismatched instance/operation generation");
        continue;
      }
      last_op_gen = op_gen;
      session.host.begin_op();

      bool handled =
          handle_lifecycle_op(session, r, payload, expected_gen, op_gen, opcode, keep_running) ||
          handle_dsp_op(session, r, payload, expected_gen, op_gen, opcode, keep_running) ||
          handle_gui_op(session, r, payload, expected_gen, op_gen, opcode, keep_running);
      if (!handled) {
        write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, session.faulted,
                    "unknown opcode");
      }
    } catch (const std::exception& e) {
      session.faulted = true;
      write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, true, e.what());
    } catch (...) {
      session.faulted = true;
      write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, true,
                  "plugin threw non-standard exception");
    }
  }
  return 0;
}
