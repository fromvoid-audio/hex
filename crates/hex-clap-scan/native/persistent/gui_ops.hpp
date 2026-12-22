#pragma once
// Generation-fenced macOS Cocoa GUI opcode handlers.

#include "session.hpp"

namespace PersistentHelper {

inline bool handle_gui_op(Session& session, Reader& r, const std::vector<uint8_t>& payload,
                      uint64_t expected_gen, uint64_t op_gen, uint8_t opcode,
                      bool& keep_running) {
  (void)keep_running;
  switch (opcode) {
        case OP_GUI_QUERY: {
          auto api_bytes = r.blob(32);
          uint8_t is_floating = uint8_t(r.u(1));
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_query requires initialized non-faulted instance");
            break;
          }
          std::string api(api_bytes.begin(), api_bytes.end());
          if (api.empty() || api.find('\0') != std::string::npos || is_floating > 1) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "invalid gui_query API or floating flag");
            break;
          }
          bool has_ext = (session.gui != nullptr);
          bool api_supported = false;
          bool has_preferred = false;
          std::string preferred_api;
          bool preferred_floating = false;
          if (has_ext) {
            if (session.gui->is_api_supported) {
              api_supported = session.gui->is_api_supported(
                  session.plugin, api.c_str(), is_floating != 0);
            }
            if (session.gui->get_preferred_api) {
              const char* pref_ptr = nullptr;
              bool pref_fl = false;
              if (session.gui->get_preferred_api(session.plugin, &pref_ptr, &pref_fl) &&
                  pref_ptr) {
                size_t pref_len = ::strnlen(pref_ptr, 33);
                if (pref_len <= 32) {
                  has_preferred = true;
                  preferred_api.assign(pref_ptr, pref_len);
                  preferred_floating = pref_fl;
                }
              }
            }
          }
          std::string bound_err;
          if (!session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
            break;
          }
          session.log_lifecycle("gui query main");
          Writer body;
          body.u(has_ext ? 1 : 0, 1);
          body.u(api_supported ? 1 : 0, 1);
          body.u(has_preferred ? 1 : 0, 1);
          body.text(preferred_api);
          body.u(preferred_floating ? 1 : 0, 1);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_CREATE: {
          uint64_t gui_gen = r.u(8);
          auto api_bytes = r.blob(32);
          uint8_t is_floating = uint8_t(r.u(1));
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_create requires initialized non-faulted instance");
            break;
          }
          if (session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false,
                        "gui instance already created");
            break;
          }
          if (gui_gen == 0 || gui_gen <= session.last_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "non-monotonic or zero gui_gen");
            break;
          }
          std::string api(api_bytes.begin(), api_bytes.end());
          if (is_floating > 1 || api.empty() || api.find('\0') != std::string::npos) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "invalid gui_create API or floating flag");
            break;
          }
          if (api != CLAP_WINDOW_API_COCOA || is_floating != 0) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_UNSUPPORTED, false,
                        "only embedded cocoa CLAP GUI is supported");
            break;
          }
          if (!session.gui || !session.gui->is_api_supported || !session.gui->create ||
              !session.gui->destroy || !session.gui->get_size ||
              !session.gui->set_parent || !session.gui->show || !session.gui->hide) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_UNSUPPORTED, false,
                        "plugin does not expose complete CLAP_EXT_GUI vtable");
            break;
          }
          if (!session.gui->is_api_supported(session.plugin, CLAP_WINDOW_API_COCOA, false)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_UNSUPPORTED, false,
                        "plugin refused embedded cocoa GUI API");
            break;
          }
          if (!session.gui->create(session.plugin, CLAP_WINDOW_API_COCOA, false)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->create returned false");
            break;
          }
          struct GuiCreateGuard {
            Session* session;
            bool committed = false;
            ~GuiCreateGuard() {
              if (!committed && session && session->gui && session->gui->destroy &&
                  session->plugin) {
                session->gui->destroy(session->plugin);
              }
            }
          } gui_guard{&session};
          uint32_t w = 0;
          uint32_t h = 0;
          bool got_size = session.gui->get_size(session.plugin, &w, &h);
          if (!got_size || w < GUI_MIN_DIM || w > GUI_MAX_DIM || h < GUI_MIN_DIM ||
              h > GUI_MAX_DIM) {
            session.log_lifecycle("gui create invalid size rollback main");
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "plugin reported invalid GUI dimensions");
            break;
          }
          bool can_resize =
              session.gui->can_resize ? session.gui->can_resize(session.plugin) : false;
          clap_gui_resize_hints_t hints{};
          bool has_hints = false;
          if (can_resize && session.gui->get_resize_hints) {
            has_hints = session.gui->get_resize_hints(session.plugin, &hints);
          }
          if (!has_hints) {
            hints.can_resize_horizontally = can_resize;
            hints.can_resize_vertically = can_resize;
            hints.preserve_aspect_ratio = false;
            hints.aspect_ratio_width = 0;
            hints.aspect_ratio_height = 0;
          }

          session.last_gui_gen = gui_gen;
          session.active_gui_gen = gui_gen;
          session.gui_created = true;
          gui_guard.committed = true;
          session.gui_visible = false;
          session.gui_parent_attached = false;
          session.gui_parent_token = 0;
          session.synthetic_cocoa_parent_sentinel = 0;
          session.gui_can_resize = can_resize;
          session.gui_width = w;
          session.gui_height = h;
          session.gui_scale = 1.0;
          session.gui_api = CLAP_WINDOW_API_COCOA;
          {
            std::lock_guard<std::mutex> lk(session.host.gui_mu);
            session.host.gui_live = true;
            session.host.active_gui_gen = gui_gen;
            session.host.gui_can_resize = can_resize;
            session.host.gui_parent_attached = false;
            session.host.gui_width = w;
            session.host.gui_height = h;
            session.host.gui_events.clear();
          }
          session.log_lifecycle("gui create main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
              break;
            }
          }

          Writer body;
          body.u(gui_gen, 8);
          body.text(session.gui_api);
          body.u(w, 4);
          body.u(h, 4);
          body.u(can_resize ? 1 : 0, 1);
          body.f64(session.gui_scale);
          body.u(hints.can_resize_horizontally ? 1 : 0, 1);
          body.u(hints.can_resize_vertically ? 1 : 0, 1);
          body.u(hints.preserve_aspect_ratio ? 1 : 0, 1);
          body.u(hints.aspect_ratio_width, 4);
          body.u(hints.aspect_ratio_height, 4);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_SET_SCALE: {
          uint64_t gui_gen = r.u(8);
          double scale = r.f64();
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_set_scale requires live GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_set_scale");
            break;
          }
          if (!std::isfinite(scale) || scale < GUI_MIN_SCALE || scale > GUI_MAX_SCALE) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "GUI scale must be finite and within 0.5..=4.0");
            break;
          }
          if (session.gui->set_scale &&
              !session.gui->set_scale(session.plugin, scale)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->set_scale returned false");
            break;
          }
          session.gui_scale = scale;
          session.log_lifecycle("gui set_scale main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(gui_gen, 8);
          body.f64(scale);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_SET_SIZE: {
          uint64_t gui_gen = r.u(8);
          uint32_t width = uint32_t(r.u(4));
          uint32_t height = uint32_t(r.u(4));
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_set_size requires live GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_set_size");
            break;
          }
          if (width < GUI_MIN_DIM || width > GUI_MAX_DIM || height < GUI_MIN_DIM ||
              height > GUI_MAX_DIM) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "GUI dimensions must be within 64..=8192");
            break;
          }
          if (!session.gui_can_resize) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin GUI is not resizable");
            break;
          }
          uint32_t adj_w = width;
          uint32_t adj_h = height;
          if (session.gui->adjust_size) {
            if (!session.gui->adjust_size(session.plugin, &adj_w, &adj_h) ||
                adj_w < GUI_MIN_DIM || adj_w > GUI_MAX_DIM || adj_h < GUI_MIN_DIM ||
                adj_h > GUI_MAX_DIM) {
              write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                          "plugin gui->adjust_size refused or returned invalid size");
              break;
            }
          }
          if (!session.gui->set_size ||
              !session.gui->set_size(session.plugin, adj_w, adj_h)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->set_size returned false");
            break;
          }
          uint32_t final_w = adj_w;
          uint32_t final_h = adj_h;
          if (!session.gui->get_size(session.plugin, &final_w, &final_h) ||
              final_w < GUI_MIN_DIM || final_w > GUI_MAX_DIM ||
              final_h < GUI_MIN_DIM || final_h > GUI_MAX_DIM) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "plugin reported invalid size after gui->set_size");
            break;
          }
          session.gui_width = final_w;
          session.gui_height = final_h;
          {
            std::lock_guard<std::mutex> lk(session.host.gui_mu);
            session.host.gui_width = final_w;
            session.host.gui_height = final_h;
          }
          session.log_lifecycle("gui set_size main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(gui_gen, 8);
          body.u(final_w, 4);
          body.u(final_h, 4);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_SET_PARENT: {
          uint64_t gui_gen = r.u(8);
          uint64_t parent_token = r.u(8);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_set_parent requires live GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_set_parent");
            break;
          }
          if (session.gui_visible) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false,
                        "cannot rebind GUI parent while visible");
            break;
          }
          if (parent_token == 0) {
            write_error(expected_gen, op_gen, opcode, ERR_VALIDATION, false,
                        "GUI parent token must be non-zero");
            break;
          }
#ifdef HEX_CLAP_LIVE
          if (session.editor) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false, "editor already attached");
            break;
          }
          if (!session.editor_launched) {
            [NSApplication sharedApplication];
            [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
            [NSApp finishLaunching];
            session.editor_launched = true;
          }
          NSWindow* window = [[NSWindow alloc]
              initWithContentRect:NSMakeRect(0, 0, session.gui_width, session.gui_height)
              styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable
              backing:NSBackingStoreBuffered defer:YES];
          [window setReleasedWhenClosed:NO];
          [window setTitle:[NSString stringWithUTF8String:session.plugin_id.c_str()] ?: @"clap"];
          [window center];
          clap_window_t win{};
          win.api = CLAP_WINDOW_API_COCOA;
          win.cocoa = (__bridge void*)window.contentView;
          if (!win.cocoa || !session.gui->set_parent(session.plugin, &win)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin refused cocoa editor view");
            break;
          }
          session.editor = window;
#else
          // Synthetic Cocoa parent pointers are strictly confined to Hex's controlled
          // test fixture (`org.hex.controlled.gui-fixture`). Real third-party CLAP
          // plugins expect a genuine AppKit `NSView*` and would SIGSEGV dereferencing
          // a `uint64_t*` sentinel; refuse them until real view embedding is wired.
          if (session.plugin_id != "org.hex.controlled.gui-fixture") {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_UNSUPPORTED, false,
                        "synthetic Cocoa parent sentinel is restricted to controlled test fixtures");
            break;
          }
          // Isolated synthetic Cocoa parent handle confined strictly to helper memory.
          const uint64_t prev_sentinel = session.synthetic_cocoa_parent_sentinel;
          session.synthetic_cocoa_parent_sentinel = parent_token;
          clap_window_t win{};
          win.api = CLAP_WINDOW_API_COCOA;
          win.cocoa = &session.synthetic_cocoa_parent_sentinel;
          if (!session.gui->set_parent(session.plugin, &win)) {
            session.synthetic_cocoa_parent_sentinel = prev_sentinel;
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->set_parent returned false");
            break;
          }
#endif
          session.gui_parent_attached = true;
          session.gui_parent_token = parent_token;
          {
            std::lock_guard<std::mutex> lk(session.host.gui_mu);
            session.host.gui_parent_attached = true;
          }
          session.log_lifecycle("gui set_parent main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(gui_gen, 8);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_SHOW: {
          uint64_t gui_gen = r.u(8);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_show requires live GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_show");
            break;
          }
          if (!session.gui_parent_attached) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false,
                        "gui_show requires attached parent");
            break;
          }
          if (session.gui_visible) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false,
                        "GUI already visible");
            break;
          }
          if (!session.gui->show(session.plugin)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->show returned false");
            break;
          }
          {
            std::lock_guard<std::mutex> lk(session.host.gui_mu);
            session.gui_width = session.host.gui_width;
            session.gui_height = session.host.gui_height;
          }
#ifdef HEX_CLAP_LIVE
          session.editor_close_requested = false;
          [session.editor makeKeyAndOrderFront:nil];
#endif
          session.gui_visible = true;
          session.log_lifecycle("gui show main");
          std::string bound_err;
          if (!session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
            break;
          }
          Writer body;
          body.u(gui_gen, 8);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_HIDE: {
          uint64_t gui_gen = r.u(8);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_hide requires live GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_hide");
            break;
          }
          if (!session.gui_visible) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, false,
                        "gui_hide requires visible GUI");
            break;
          }
          if (!session.gui->hide(session.plugin)) {
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, false,
                        "plugin gui->hide returned false");
            break;
          }
#ifdef HEX_CLAP_LIVE
          [session.editor orderOut:nil];
#endif
          session.gui_visible = false;
          session.log_lifecycle("gui hide main");
          {
            std::string bound_err;
            if (!session.host.is_bounded(bound_err)) {
              session.faulted = true;
              write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
              break;
            }
          }
          Writer body;
          body.u(gui_gen, 8);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_DESTROY: {
          uint64_t gui_gen = r.u(8);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted || !session.gui_created) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_destroy requires live non-faulted GUI");
            break;
          }
          if (gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_destroy");
            break;
          }
          uint32_t refused = session.destroy_gui_if_open();
          std::string bound_err;
          if (!session.host.is_bounded(bound_err)) {
            session.faulted = true;
            write_error(expected_gen, op_gen, opcode, ERR_GUI_FAILED, true, bound_err);
            break;
          }
          Writer body;
          body.u(gui_gen, 8);
          body.u(refused, 4);
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }

        case OP_GUI_DRAIN_EVENTS: {
          uint64_t expected_gui_gen = r.u(8);
          check(r.at == payload.size(), "trailing request bytes");
          if (!session.initialized || session.faulted) {
            write_error(expected_gen, op_gen, opcode, ERR_PHASE, session.faulted,
                        "gui_drain_events requires initialized non-faulted instance");
            break;
          }
          if (expected_gui_gen != 0 && expected_gui_gen != session.active_gui_gen) {
            write_error(expected_gen, op_gen, opcode, ERR_GENERATION, false,
                        "stale gui_gen in gui_drain_events");
            break;
          }
          std::vector<GuiHostEvent> drained;
          {
            std::lock_guard<std::mutex> lk(session.host.gui_mu);
            if (session.host.gui_live && session.host.active_gui_gen != 0) {
              for (const auto& ev : session.host.gui_events) {
                if (ev.gui_gen == session.host.active_gui_gen) {
                  drained.push_back(ev);
                }
              }
            }
            session.host.gui_events.clear();
          }
          Writer body;
          body.u(drained.size(), 4);
          for (const auto& ev : drained) {
            body.u(ev.kind, 1);
            body.u(ev.gui_gen, 8);
            body.u(ev.width, 4);
            body.u(ev.height, 4);
            body.u(ev.was_destroyed ? 1 : 0, 1);
          }
          write_ok(expected_gen, op_gen, opcode, body);
          break;
        }


    default:
      return false;
  }
  return true;
}

}  // namespace PersistentHelper
