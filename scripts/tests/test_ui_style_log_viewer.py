"""The log-viewer exception preserves source text without opening other routes."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class LogViewerStyleGuardTests(unittest.TestCase):
    def test_only_the_log_viewer_source_bindings_are_exempt(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            shutil.copy2(ROOT / "scripts/check-ui-style.py", root / "scripts/check-ui-style.py")
            files = {
                "crates/hex-ui/src/app.rs": ".font_family(theme::FONT_FAMILY)",
                "crates/hex-ui/src/editor/render/status_bar.rs": ".child(error.display_text()) ErrorTooltip(message.clone())",
                "crates/hex-ui/src/editor/render.rs": ".font_family(theme::FONT_FAMILY) self.transport(window, cx)",
                "crates/hex-ui/src/editor/display_error.rs": ".child(self.display_text()) self.0.display_text()",
                "crates/hex-ui/src/editor/header.rs": ".pl(px(theme::TITLEBAR_LEADING_INSET))",
                "crates/hex-ui/src/layout/transport.rs": ".pl(px(theme::TITLEBAR_LEADING_INSET))",
                "scripts/hex-test-build.py": '"CFBundleName": "hex"\n"CFBundleDisplayName": "hex"',
                "crates/hex-ui/src/log_viewer.rs": """
fn render() {
    let display: String = line.text.clone();
    let session = path.to_string_lossy().into_owned();
    let status: String = self.status.clone();
    let detail: SharedString = detail_line();
    div()
        .child(display)
        .child(session)
        .child(status)
        .child(detail)
        .child(self.query.clone())
        .child(list)
        .child(self.log_scrollbar(cx));
}
""",
            }
            for name, text in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)

            def run():
                return subprocess.run(
                    [sys.executable, str(root / "scripts/check-ui-style.py")],
                    capture_output=True,
                    text=True,
                )

            baseline = run()
            self.assertEqual(baseline.returncode, 0, baseline.stderr)

            # Outside log_viewer.rs, a raw String named `display` must fail.
            other = root / "crates/hex-ui/src/other.rs"
            other.write_text("fn render() { let display: String = raw(); div().child(display); }")
            self.assertIn("other.rs", run().stderr)
            other.unlink()

            # Inside log_viewer.rs, raw string literals and format! must still fail.
            viewer = root / "crates/hex-ui/src/log_viewer.rs"
            viewer.write_text('fn render() { div().child("Unnormalized"); }')
            self.assertIn("log_viewer.rs", run().stderr)
            viewer.write_text('fn render() { div().child(format!("Unnormalized {}", 1)); }')
            self.assertIn("log_viewer.rs", run().stderr)
            viewer.write_text('fn render() { let other_label = "Raw"; div().child(other_label); }')
            self.assertIn("log_viewer.rs", run().stderr)


if __name__ == "__main__":
    unittest.main()
