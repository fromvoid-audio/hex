"""UI style guard regressions: raw text fails, arbitrary typed GPUI elements pass."""
from __future__ import annotations

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


def write_minimal_ui_fixture(root: Path, extra_files: dict[str, str] | None = None) -> None:
    (root / "scripts").mkdir(parents=True, exist_ok=True)
    shutil.copy2(ROOT / "scripts/check-ui-style.py", root / "scripts/check-ui-style.py")
    files = {
        "crates/hex-ui/src/app.rs": ".font_family(theme::FONT_FAMILY)",
        "crates/hex-ui/src/editor/render/status_bar.rs": ".child(error.display_text()) ErrorTooltip(message.clone())",
        "crates/hex-ui/src/editor/render.rs": ".font_family(theme::FONT_FAMILY) self.transport(window, cx)",
        "crates/hex-ui/src/editor/display_error.rs": ".child(self.display_text()) self.0.display_text()",
        "crates/hex-ui/src/editor/header.rs": ".pl(px(theme::TITLEBAR_LEADING_INSET))",
        "crates/hex-ui/src/layout/transport.rs": ".pl(px(theme::TITLEBAR_LEADING_INSET))",
        "scripts/hex-test-build.py": '"CFBundleName": "hex"\n"CFBundleDisplayName": "hex"',
    }
    if extra_files:
        files.update(extra_files)
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)


def run_style_guard(root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(root / "scripts/check-ui-style.py")],
        capture_output=True,
        text=True,
    )


class UiStyleGuardTests(unittest.TestCase):
    def test_arbitrary_typed_gpui_elements_and_themed_text_pass(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            write_minimal_ui_fixture(
                root,
                {
                    "crates/hex-ui/src/editor/focal_points.rs": """
fn render() {
    let toggle_button = div().child(theme::text("toggle"));
    let workspace_content = self.any_view_component(cx);
    let lower_row = div().child(theme::text(format!("row {}", 1)));
    let label = "raw source";
    let label = div().child(theme::text(label));
    div()
        .child(toggle_button)
        .child(workspace_content)
        .child(lower_row)
        .child(label)
        .child(hex_widgets::device_caption(theme::text("drive"), style))
        .child(hex_widgets::device_inline_caption(theme::text(readout), style))
        .children([("a", 1)].map(|(id, _)| div().child(theme::text(id))));
}
""",
                    "crates/hex-ui/src/editor/comments.rs": """
// .child("commented out raw text")
/* .children(["nested /* comment */"]) .font_family("Helvetica") */
fn render() {
    div().child(any_element_var).children(element_iter);
}
""",
                },
            )
            result = run_style_guard(root)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_raw_text_in_child_children_bindings_and_captions_fails(self):
        cases = [
            ("raw_literal_child", 'fn f() { div().child("Raw Title"); }'),
            ("raw_string_child", 'fn f() { div().child(r#"Raw Title"#); }'),
            ("format_child", 'fn f() { div().child(format!("Track {}", 1)); }'),
            ("concat_child", 'fn f() { div().child(concat!("A", "B")); }'),
            ("string_from_child", 'fn f() { div().child(String::from("Raw")); }'),
            ("shared_string_child", 'fn f() { div().child(gpui::SharedString::from("Raw")); }'),
            ("to_string_child", 'fn f() { div().child(value.to_string()); }'),
            ("if_literal_child", 'fn f() { div().child(if on { "On" } else { "Off" }); }'),
            ("children_array_literal", 'fn f() { div().children(["Raw One", "Raw Two"]); }'),
            ("children_some_literal", 'fn f() { div().children(Some("Raw")); }'),
            ("children_vec_format", 'fn f() { div().children(vec![format!("Raw {}", 1)]); }'),
            ("generic_var_name_row_literal", 'fn f() { let row = "UPPERCASE"; div().child(row); }'),
            ("generic_var_name_content_format", 'fn f() { let content = format!("Bad"); div().child(content); }'),
            ("generic_var_name_detail_typed", 'fn f() { let detail: String = source(); div().child(detail); }'),
            ("generic_var_name_a_children", 'fn f() { let a = "Raw"; div().children([a]); }'),
            ("device_caption_raw", 'fn f() { div().child(hex_widgets::device_caption("Raw", style)); }'),
            ("device_inline_caption_unwrapped", 'fn f() { div().child(hex_widgets::device_inline_caption(readout, style)); }'),
            ("wrong_font_family", 'fn f() { div().font_family("Helvetica"); }'),
        ]
        for case_name, snippet in cases:
            with self.subTest(case=case_name):
                with tempfile.TemporaryDirectory() as temporary:
                    root = Path(temporary)
                    write_minimal_ui_fixture(
                        root,
                        {"crates/hex-ui/src/editor/negative_case.rs": snippet},
                    )
                    result = run_style_guard(root)
                    self.assertNotEqual(result.returncode, 0, f"expected failure for {case_name}")
                    self.assertIn("negative_case.rs", result.stderr)


if __name__ == "__main__":
    unittest.main()
