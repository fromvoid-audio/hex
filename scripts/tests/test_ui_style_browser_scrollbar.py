"""Native wrapper registrations keep raw text and unrelated components guarded."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class BrowserScrollbarStyleGuardTests(unittest.TestCase):
    def test_wrapper_names_do_not_escape_their_owners(self):
        self.check_registered_views(outside_owner=True)

    def test_registered_owners_reject_raw_and_unknown_children(self):
        self.check_registered_views(outside_owner=False)

    def check_registered_views(self, *, outside_owner):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            shutil.copy2(ROOT / "scripts/check-ui-style.py", root / "scripts/check-ui-style.py")
            files = {
                "crates/hex-ui/src/app.rs": ".font_family(theme::FONT_FAMILY)",
                "crates/hex-ui/src/editor/render/status_bar.rs": '.child(error.display_text()) ErrorTooltip(message.clone())',
                "crates/hex-ui/src/editor/render.rs": '.font_family(theme::FONT_FAMILY) self.transport(window, cx)',
                "crates/hex-ui/src/editor/display_error.rs": '.child(self.display_text()) self.0.display_text()',
                "crates/hex-ui/src/editor/header.rs": '.pl(px(theme::TITLEBAR_LEADING_INSET))',
                "crates/hex-ui/src/layout/transport.rs": '.pl(px(theme::TITLEBAR_LEADING_INSET))',
                "scripts/hex-test-build.py": '"CFBundleName": "hex"\n"CFBundleDisplayName": "hex"',
                "crates/hex-ui/src/editor/track_performance/tests.rs": '.child(super::super::render(&self.state, self.owner, self.now))',
                "crates/hex-ui/src/editor/console_mixer.rs": '.child(peak_box).child(db_scale_ruler(height, width))',
                "crates/hex-ui/src/editor/console_returns.rs": '.child(fader).child(left_col)',
                "crates/hex-ui/src/editor/track_io.rs": '.child(input_picker).child(monitor_row).child(output_picker)',
                "crates/hex-ui/src/editor/device_panel/device_picker.rs": '.child(section_header("recent", "selector", false))',
                "crates/hex-ui/src/editor/browser.rs": '.child(self.browser_results(rows, count, cx)) .child(super::clip_name::passive_name_header(name, fill, true))',
                "crates/hex-ui/src/editor/browser/samples.rs": '.child(self.browser_permission_recovery_card(spec, cx)).child(actions)',
                "crates/hex-ui/src/editor/browser/view.rs": '.child(self.browser_folder_permission_card(&path, cx)).child(layout::crevice_resize_divider_line(group, selector, active))',
                "crates/hex-ui/src/editor/workspace_view.rs": ".child(self.browser_outer_resize_gutter(window, cx))",
                "crates/hex-ui/src/editor/browser/layout/sidebar.rs": '.child(toggle).child(swatch)',
                "crates/hex-ui/src/editor/browser/scrollbar.rs": '.child(list) .child(self.browser_scrollbar(cx))',
                "crates/hex-ui/src/editor/track_meters.rs": '.child(bar) .child(bars.id(id))',
                "crates/hex-ui/src/editor/musical_audio_controls.rs": '.child(grid) .child(sliders::grain_row(view, clip_id, grain_ms, cx))',
                "crates/hex-ui/src/editor/arrangement_audio_panel.rs": '.child(header_toggles)',
                "crates/hex-ui/src/editor/arrangement_audio_panel/source_view.rs": '.child(divider())',
                "crates/hex-ui/src/editor/audio_event_editor/view/toolbar.rs": '.child(divider())',
                "crates/hex-ui/src/editor/tracks.rs": '.child(toggle_button_with_style(label, tooltip, id, style)) .child(framed_clip) .child(super::clip_name::passive_name_header(name, fill, true))',
                "crates/hex-ui/src/editor/clip_boundary.rs": '.child(paint)',
                "crates/hex-ui/src/editor/clip_border_ui_test.rs": '.child(super::pixel_backdrop_shell(body, bounds, style, true, selector))',
                "crates/hex-ui/src/editor/time_move_preview.rs": '.child(super::clip_name::passive_name_header(name, fill, true))',
                "crates/hex-ui/src/editor/console_mixer.rs": '.child(activator) .child(solo) .child(gain) .child(pan) .child(toggles) .child(controls) .child(column) .child(super::track_meters::render(id, peaks, height)) .child(self.main_track_controls(cx)) .child(self.console_return_paging(page, frame, cx))',
                "crates/hex-ui/src/editor/session_grid/paint.rs": '.child(session_clip_backdrop(clip, fill, stroke)) .child(super::clip_boundary::backdrop_shell(body, left, width, style, true, selector)) .child(self.console_mixer_row(page, width, scenes, cx)) .child(self.console_main_header(width, cx)) .child(body)',
                "crates/hex-ui/src/editor/console_returns.rs": '.child(button(glyph, label, id)) .child(self.track_name_label(target, name, cx)) .child(gain) .child(mute) .child(controls) .child(header) .child(mixer) .child(self.sample_arm_button(arm, cx)) .child(super::track_meters::render_return(id, levels, height))',
                "crates/hex-ui/src/editor/mixer.rs": '.child(self.main_volume(cx))',
                "crates/hex-ui/src/editor/return_tracks.rs": '.child(super::waveform::toggle_button_with_style(label, tooltip, id, style))',
                "crates/hex-ui/src/editor/device_panel/auto_pan_panel.rs": (
                    ".child(rate_mode) .child(sync_division) .child(a) .child(b) .child(stereo_mode) "
                    ".child(invert) .child(dial_row(offset, shape)) .child(main_caption) .child(amount) "
                    ".child(mod_mode) .child(stereo_rail) .child(main_rail)"
                ),
                "crates/hex-ui/src/editor/device_panel/modulators/source_card.rs": '.child(parameter_control_with_presentation(view, cx, id, identity, row)) .child(control_row)',
                "crates/hex-ui/src/editor/device_panel/operator_panel/waveform_editor.rs": ".child(\n  hex_widgets::device_inline_caption(\n    theme::text(readout), style))",
                "crates/hex-ui/src/editor/device_panel/operator_panel/global.rs": ".child(voices) .child(glide_enabled) .child(glide_time)",
                "crates/hex-ui/src/editor/device_panel/operator_panel.rs": ".child(performance_column(view, cx, device, identity, parameters))",
                "crates/hex-ui/src/editor/device_panel/saturator_panel.rs": '.child(ws_caption) .child(dial_row(ws_drive, ws_curve))',
            }
            for name, text in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            def run():
                return subprocess.run([sys.executable, str(root / "scripts/check-ui-style.py")], capture_output=True, text=True)
            baseline = run()
            self.assertEqual(baseline.returncode, 0, baseline.stderr)
            expected_errors = set()
            for name, content in [
                ("other.rs", ".child(peak_box)"),
                ("editor/console_mixer.rs", '.child(left_col).child("Raw meter caption")'),
                ("editor/device_panel/device_picker.rs", '.child(div().child("Raw section title"))'),
                ("editor/musical_audio_controls.rs", '.child(grid).child("Raw caption")'),
                ("other.rs", '.child(sliders::grain_row(view, clip_id, grain_ms, cx))'),
                ("editor/render/status_bar.rs", '.child("Raw error")'),
                ("other.rs", ".child(ctx.button(cx))"),
                ("other.rs", ".child(stereo_rail)"),
                ("editor/device_panel/auto_pan_panel.rs", '.child(div().child("Unnormalized"))'),
                ("editor/device_panel/auto_pan_panel.rs", ".child(self.unregistered_component(cx))"),
                ("other.rs", '.child(super::super::render(&self.state, self.owner, self.now))'),
                ("editor/track_performance/tests.rs", '.child("Unnormalized")'),
                ("editor/track_performance/tests.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(self.browser_results(rows, count, cx))'),
                ("other.rs", '.child(self.browser_scrollbar(cx))'),
                ("other.rs", '.child(list)'),
                ("other.rs", '.child(ws_caption)'),
                ("editor/device_panel/operator_panel.rs", '.child("Raw caption")'),
                ("editor/device_panel/operator_panel/waveform_editor.rs", '.child(hex_widgets::device_inline_caption("Raw", style))'),
                ("editor/device_panel/operator_panel/waveform_editor.rs", '.child(hex_widgets::device_inline_caption(readout, style))'),
                ("other.rs", '.child(hex_widgets::device_inline_caption(theme::text(readout), style))'),
                ("editor/device_panel/operator_panel/global.rs", '.child("Raw caption")'),
                ("other.rs", ".child(glide_enabled)"),
                ("other.rs", ".child(glide_time)"),
                ("other.rs", ".child(voices)"),
                ("other.rs", ".child(performance_column(view, cx, device, identity, parameters))"),
                ("editor/device_panel/saturator_panel.rs", '.child("Raw caption")'),
                ("editor/device_panel/saturator_panel.rs", '.child(unknown_dial)'),
                ("other.rs", '.child(bar)'),
                ("other.rs", '.child(framed_clip)'),
                ("other.rs", '.child(paint)'),
                ("other.rs", '.child(session_clip_backdrop(clip, fill, stroke))'),
                ("other.rs", '.child(self.main_volume(cx))'),
                ("editor/console_returns.rs", '.child("Unnormalized")'),
                ("editor/console_returns.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(self.console_return_paging(page, frame, cx))'),
                ("editor/mixer.rs", '.child("Unnormalized")'),
                ("editor/mixer.rs", '.child(self.unregistered_component(cx))'),
                ("editor/console_mixer.rs", '.child("Unnormalized")'),
                ("editor/console_mixer.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(self.console_mixer_row(page, width, scenes, cx))'),
                ("other.rs", '.child(self.console_main_header(width, cx))'),
                ("other.rs", '.child(self.main_track_controls(cx))'),
                ("editor/session_grid/paint.rs", '.child("Unnormalized")'),
                ("editor/session_grid/paint.rs", '.child(self.unregistered_component(cx))'),
                ("editor/time_move_preview.rs", '.child("Unnormalized")'),
                ("editor/time_move_preview.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(super::pixel_backdrop_shell(body, bounds, style, true, selector))'),
                ("editor/clip_border_ui_test.rs", '.child("Unnormalized")'),
                ("editor/clip_border_ui_test.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(backdrop_shell(body, left, width, style, true, selector))'),
                ("other.rs", '.child(super::clip_name::passive_name_header(name, fill, true))'),
                ("other.rs", '.child(trailing_edge(notch, color, hover))'),
                ("editor/clip_boundary.rs", '.child("Unnormalized")'),
                ("editor/clip_boundary.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(toggle_button_with_style(label, tooltip, id, style))'),
                ("other.rs", '.child(super::waveform::toggle_button_with_style(label, tooltip, id, style))'),
                ("other.rs", '.child(parameter_control_with_presentation(view, cx, id, identity, row))'),
                ("other.rs", '.child(control_row)'),
                ("editor/device_panel/modulators/source_card.rs", '.child("Unnormalized")'),
                ("editor/device_panel/modulators/source_card.rs", '.child(self.unregistered_component(cx))'),
                ("editor/tracks.rs", '.child("Unnormalized")'),
                ("editor/tracks.rs", '.child(self.unregistered_component(cx))'),
                ("editor/return_tracks.rs", '.child("Unnormalized")'),
                ("editor/return_tracks.rs", '.child(self.unregistered_component(cx))'),
                ("other.rs", '.child(bars.id(id))'),
                ("editor/track_meters.rs", '.child("Unnormalized")'),
                ("editor/track_meters.rs", '.child(self.unregistered_component(cx))'),
                ("editor/browser.rs", '.child("Unnormalized")'),
                ("editor/browser.rs", '.child(self.unregistered_component(cx))'),
                ("editor/browser/layout/sidebar.rs", '.child(toggle).child("Unnormalized")'),
                ("other.rs", ".child(self.browser_outer_resize_gutter(window, cx))"),
                ("other.rs", ".child(layout::crevice_resize_divider_line(group, selector, active))"),
                ("editor/workspace_view.rs", '.child(self.browser_outer_resize_gutter(window, cx)).child("Raw")'),
                ("editor/browser/view.rs", '.child(layout::crevice_resize_divider_line(group, selector, active)).child("Raw")'),
                ("other.rs", ".child(toggle)"),
                ("other.rs", ".child(swatch)"),
                ("other.rs", ".child(actions)"),
                ("other.rs", ".child(self.browser_permission_recovery_card(spec, cx))"),
                ("other.rs", ".child(self.browser_folder_permission_card(&path, cx))"),
                ("editor/browser/samples.rs", '.child(actions).child("Unnormalized")'),
                ("editor/browser/scrollbar.rs", '.child("Unnormalized")'),
                ("editor/browser/scrollbar.rs", '.child(self.unregistered_component(cx))'),
            ]:
                if (name == "other.rs") != outside_owner:
                    continue
                path = root / "crates/hex-ui/src" / name
                original = path.read_text() if path.exists() else ""
                line = original.count("\n") + 2
                with path.open("a") as source:
                    source.write(f"\n{content}")
                expected_errors.add(
                    f"crates/hex-ui/src/{name}:{line}: route text through theme::text or add an explicit view component"
                )
            result = run()
            self.assertNotEqual(result.returncode, 0)
            self.assertSetEqual(set(result.stderr.splitlines()), expected_errors)


if __name__ == "__main__":
    unittest.main()
