// ORIGINAL bounded persistent isolated CLAP helper for macOS arm64.
// Manages one isolated CLAP plugin instance across its full lifecycle over
// length-delimited binary stdin/stdout frames. No third-party admission or
// realtime callback claims.

#include "persistent/dsp_ops.hpp"
#include "persistent/gui_ops.hpp"
#include "persistent/lifecycle_ops.hpp"
#include <cerrno>
#include <csignal>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#ifdef HEX_CLAP_LIVE
#include <poll.h>
#endif
#include <stdexcept>
#include <string>
#include <sys/resource.h>
#include <unistd.h>
#include <vector>

using namespace Controlled;
using namespace PersistentHelper;

namespace {

// Duplicate inherited stdin/stdout pipes to private FD_CLOEXEC descriptors and
// redirect fd 0/1 to /dev/null before loading any third-party CLAP binary so
// stray plugin prints cannot corrupt HCLPPR01 wire framing.
bool isolate_stdio_ipc() {
  int in_fd = ::fcntl(STDIN_FILENO, F_DUPFD_CLOEXEC, 3);
  if (in_fd < 0) return false;
  int out_fd = ::fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 3);
  if (out_fd < 0) {
    ::close(in_fd);
    return false;
  }
  int devnull = ::open("/dev/null", O_RDWR | O_CLOEXEC);
  if (devnull < 0) {
    ::close(in_fd);
    ::close(out_fd);
    return false;
  }
  if (::dup2(devnull, STDIN_FILENO) < 0 || ::dup2(devnull, STDOUT_FILENO) < 0) {
    if (devnull > STDERR_FILENO) ::close(devnull);
    ::close(in_fd);
    ::close(out_fd);
    return false;
  }
  if (devnull > STDERR_FILENO) ::close(devnull);
  g_ipc_in_fd = in_fd;
  g_ipc_out_fd = out_fd;
  return true;
}

#ifdef HEX_CLAP_LIVE
// The command loop is also the Cocoa main thread. A stopped transport may
// leave the input pipe idle indefinitely. Bound event work between requests.
bool await_editor_input(Session& session) {
  while (session.editor && session.gui_visible && !session.editor_close_requested) {
    @autoreleasepool {
      for (int i = 0; i < 16; ++i) {
        NSEvent* event = [NSApp nextEventMatchingMask:NSEventMaskAny
            untilDate:[NSDate distantPast] inMode:NSDefaultRunLoopMode dequeue:YES];
        if (!event) break;
        [NSApp sendEvent:event];
      }
      [NSApp updateWindows];
      if (![session.editor isVisible]) {
        session.editor_close_requested = PersistentHost::gui_request_hide(&session.host.host);
        break;
      }
      uint32_t width, height;
      {
        std::lock_guard<std::mutex> lock(session.host.gui_mu);
        width = session.host.gui_width;
        height = session.host.gui_height;
      }
      if (width != session.gui_width || height != session.gui_height) {
        [session.editor setContentSize:NSMakeSize(width, height)];
        session.gui_width = width;
        session.gui_height = height;
      }
      session.host.service_main(session.plugin);
    }
    pollfd input{g_ipc_in_fd, POLLIN, 0};
    const int ready = ::poll(&input, 1, 8);
    if (ready > 0) return true;
    if (ready < 0 && errno != EINTR) return false;
  }
  return true;
}
#endif
}  // namespace

static int run_helper(int argc, char** argv) {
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
  if (setrlimit(RLIMIT_CORE, &core) != 0) {
    std::fprintf(stderr, "failed to disable core dumps: %s\n", std::strerror(errno));
    return 2;
  }
  std::signal(SIGPIPE, SIG_IGN);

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

  if (!isolate_stdio_ipc()) {
    std::fputs("failed to isolate IPC stdio descriptors\n", stderr);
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
#ifdef HEX_CLAP_LIVE
    @autoreleasepool {
    if (!await_editor_input(session)) return 2;
#endif
    uint8_t hdr[12];
    ReadResult rr = read_exact(g_ipc_in_fd, hdr, sizeof(hdr));
    if (rr == ReadResult::Eof) break;
    if (rr != ReadResult::Ok) return 2;
    if (std::memcmp(hdr, "HCLPPQ01", 8) != 0) return 2;

    uint32_t payload_len = 0;
    for (unsigned i = 0; i < 4; ++i) payload_len |= uint32_t(hdr[8 + i]) << (8 * i);
    if (payload_len < 17 || payload_len > MAX_FRAME_PAYLOAD) return 2;

    std::vector<uint8_t> payload(payload_len);
    if (read_exact(g_ipc_in_fd, payload.data(), payload.size()) != ReadResult::Ok) {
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
      keep_running = false;
    } catch (...) {
      session.faulted = true;
      write_error(expected_gen, op_gen, opcode, ERR_PROTOCOL, true,
                  "plugin threw non-standard exception");
      keep_running = false;
    }
#ifdef HEX_CLAP_LIVE
    }
#endif
  }
  return 0;
}

int main(int argc, char** argv) {
#ifdef HEX_CLAP_LIVE
  @autoreleasepool { return run_helper(argc, argv); }
#else
  return run_helper(argc, argv);
#endif
}
