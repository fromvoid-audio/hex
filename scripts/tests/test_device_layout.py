"""Boundary guard regressions, including mutations of actual production source."""
import importlib.util
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "check-device-layout.py"
SPEC = importlib.util.spec_from_file_location("device_layout_guard", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = guard
SPEC.loader.exec_module(guard)


class DeviceLayoutGuardTests(unittest.TestCase):
    def test_comments_literals_nested_blocks_and_return_types_are_not_chrome(self):
        source = '''
        /* .bg(rgb(0x123456)) /* nested */ fn false_header() {} */
        fn render<'a>() -> hex_widgets::ControlStyle {
            let label = r##"{ fn fake() { .rounded(px(9)) } }"##;
            let escaped = "quote\\\" } .bg(color)";
            let brace = '}';
            shared::body().child(label)
        }
        '''
        stream = guard.tokens(source)
        self.assertEqual(set(guard.functions(stream)), {"render"})
        self.assertEqual(guard.chrome_errors(stream, "fixture"), [])
        self.assertEqual(guard.require_calls(guard.functions(stream)["render"], ("shared::body",), "fixture"), [])

    def test_style_literal_is_distinct_from_return_type(self):
        errors = guard.chrome_errors(guard.tokens("fn style() -> ControlStyle { ControlStyle { surface: palette } }"), "fixture")
        self.assertEqual(len(errors), 1)
        self.assertIn("resolve device styles", errors[0])

    def test_strip_cfg_test_items_handles_compound_all_test_and_keeps_not_test(self):
        source = '''
        #[cfg(test)]
        mod plain_tests { fn x() { let _ = rgba(0x112233ff); } }

        #[cfg(all(test, feature = "ui-test-support"))]
        mod ui_tests { fn y() { let _ = rgba(0x112233ff); } }

        #[cfg(all(feature = "ui-test-support", test))]
        fn helper_test_only() { let _ = rgba(0x112233ff); }

        #[cfg(not(test))]
        fn prod_only() { let _ = rgba(0x112233ff); }
        '''
        errors = guard.editor_rgba_literal_errors(guard.tokens(source), "fixture")
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("prod_only" if "prod_only" in errors[0] else "fixture:12", errors[0])

    def production_copy(self, root, *, gallery=False):
        paths = list(guard.ENTRY_POINTS) + list(guard.SPLIT_PANEL_BODIES.values()) + [guard.UI_KIT / "device_composition.rs", guard.PANEL / "operator_panel/preview.rs"]
        paths += [path.relative_to(guard.ROOT) for path in (guard.ROOT / guard.PANEL).glob("*_panel.rs")]
        if gallery:
            paths += [guard.SANDBOX / name for name in ("gallery.rs", "compositions.rs", "main.rs")]
        for path in paths:
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(guard.ROOT / path, root / path)

    def test_production_boundary_and_negative_controls(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.production_copy(root)
            self.assertEqual(guard.analyze(root, gallery=False), [])

            instrument = root / guard.TRACK_INSTRUMENT
            original = instrument.read_text()
            instrument.write_text(original.replace("wavetable_panel::render_body", "unbound_panel").replace("dyadra_panel::render_body", "unbound_panel"))
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("wavetable_panel::render_body" in error for error in errors), errors)
            self.assertTrue(any("render_instrument: missing shared call dyadra_panel::render_body" in error for error in errors), errors)
            instrument.write_text(original)

            rows = root / guard.PANEL / "parameter_rows.rs"
            rows_original = rows.read_text()
            rows.write_text(rows_original.replace("crate::device_composition::windowed_body(", "local_unstyled_body("))
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("parameter_rows.rs::body" in error and "missing shared call" in error for error in errors), errors)
            rows.write_text(rows_original)

            panel = root / guard.PANEL / "utility_panel.rs"
            original = panel.read_text()
            # A local header/surface fork must fail even when its legitimate
            # shared composition call remains elsewhere in the same function.
            panel.write_text(original.replace("crate::device_composition::utility(active_theme, channels, dials, switches, bass)",
                                              "crate::device_composition::utility(active_theme, channels, dials, switches, bass).bg(rgb(0x474747)).rounded(px(7.0))"))
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("device chrome" in error and "bg" in error for error in errors), errors)
            self.assertTrue(any("color literal" in error for error in errors), errors)
            panel.write_text(original)

            split = root / guard.SPLIT_PANEL_BODIES["eq_panel"]
            original = split.read_text()
            split.write_text(original.replace("device_composition::", "local_skin::"))
            self.assertTrue(any("eq_panel/render_body.rs::render_body" in error
                                for error in guard.analyze(root, gallery=False)))
            split.write_text(original)

            host = root / guard.TRACK_INSTRUMENT
            host_original = host.read_text()
            host.write_text(host_original.replace("device_frame(", "local_header_and_frame("))
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("render_instrument" in error and "missing shared call device_frame" in error for error in errors), errors)
            host.write_text(host_original)

            state = root / guard.PANEL / "state.rs"
            state_original = state.read_text()
            helper = "pub(in crate::editor) fn control_style(theme: impl theme::ThemeSource) -> ControlStyle {"
            for injection in [
                "let fork = hex_widgets::ActionStyle { background: 0x123456, text: 0xffffff, hover_background: 0xabcdef, hover_text: Some(0) };",
                "let fork = ControlStyle { surface: 0x123456, ..theme::device_style(theme::DeviceStyleRole::Control) };",
                "let mut fork = theme::device_style(theme::DeviceStyleRole::Control); fork.surface = theme::color(theme::PaletteRole::Primary);",
            ]:
                state.write_text(state_original.replace(helper, helper + injection))
                errors = guard.analyze(root, gallery=False)
                self.assertTrue(any("style" in error and "theme/device.rs" in error for error in errors), errors)
            state.write_text(state_original)

    def test_return_and_new_panels_use_the_shared_effect_dispatcher(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.production_copy(root)
            owner = root / guard.PANEL / "return_view.rs"
            owner.write_text(owner.read_text()
                             .replace("crate::device_composition::unsupported_body", "custom_error_body")
                             .replace("chain_render::effect_body", "custom_body"))
            (root / guard.PANEL / "future_panel.rs").write_text("fn render_body() { crate::device_composition::body() }")
            errors = guard.analyze(root, gallery=False)
            for call in ("unsupported_body", "chain_render::effect_body"):
                self.assertTrue(any("return_view.rs::render_return_effect" in error and call in error
                                    for error in errors), errors)
            self.assertTrue(any("effect_body" in error and "future_panel::render_body" in error
                                for error in errors), errors)

    def test_gallery_uses_product_styles_and_production_compositions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.production_copy(root, gallery=True)
            self.assertEqual(guard.analyze(root), [])
            preview = root / "crates/hex-sandbox/src/compositions.rs"
            original = preview.read_text()
            preview.write_text(original + "\nfn local_skin() { ControlStyle { surface: palette } }\n")
            self.assertTrue(any("resolve device styles" in error for error in guard.analyze(root)))
            preview.write_text(original.replace("composition::utility", "local_utility").replace("device_composition::utility", "local_utility"))
            self.assertTrue(any("missing shared call device_composition::utility" in error for error in guard.analyze(root)))
            preview.write_text(original)
            entry = root / "crates/hex-sandbox/src/gallery.rs"
            entry.write_text(entry.read_text().replace("device_composition,", "/* removed */"))
            self.assertTrue(any("hex-sandbox" in error and "hex_ui_kit::device_composition" in error for error in guard.analyze(root)))

    def test_device_panel_subdirectories_flag_hardcoded_colors_and_style_structs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.production_copy(root)
            self.assertEqual(guard.analyze(root, gallery=False), [])

            # Nested helper using semantic theme color + 64-bit PRNG hex constant + cfg(test) passes.
            helper = root / guard.PANEL / "modulators/panel/source_controls.rs"
            helper.parent.mkdir(parents=True, exist_ok=True)
            helper.write_text("""
fn prng(seed: u64) -> u64 {
    seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}
fn backdrop() {
    div().bg(rgba(theme::modal_backdrop()));
}
#[cfg(test)]
mod tests {
    fn sample() { let _ = gpui::rgba(0x00000077); }
}
""")
            self.assertEqual(guard.analyze(root, gallery=False), [])

            # Hardcoded rgba(...) in device_panel/ top-level non-panel file fails.
            source_manager = root / guard.PANEL / "source_manager.rs"
            source_manager.write_text("fn overlay() { div().bg(rgba(0x00000077)); }")
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(
                any("source_manager.rs" in error and "rgba(...)" in error for error in errors),
                errors,
            )
            source_manager.unlink()

            # Hardcoded gpui::rgba(...) and hsla(...) in nested subdirectory fail.
            helper.write_text("fn overlay() { div().bg(gpui::rgba(0x00000077)).border_color(hsla(0.0, 0.0, 0.0, 0.5)); }")
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("source_controls.rs" in error and "rgba(...)" in error for error in errors), errors)
            self.assertTrue(any("source_controls.rs" in error and "hsla(...)" in error for error in errors), errors)

            # Style struct literal in nested subdirectory fails.
            helper.write_text("fn skin() { let _ = ControlStyle { surface: color }; }")
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("source_controls.rs" in error and "theme/device.rs" in error for error in errors), errors)
            helper.unlink()

            # Hardcoded rgba(0x...) outside device_panel/ under editor/ fails too.
            lane = root / guard.UI / "editor/track_lane_canvas.rs"
            lane.write_text("fn fade() { window.paint_path(path, rgba(0x000000e0)); }")
            errors = guard.analyze(root, gallery=False)
            self.assertTrue(any("track_lane_canvas.rs" in error and "rgba(0x...)" in error for error in errors), errors)


if __name__ == "__main__":
    unittest.main()
