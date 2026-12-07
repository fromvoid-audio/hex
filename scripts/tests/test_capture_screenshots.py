"""Unit tests for automated release screenshot encoding, validation, and CLI."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location(
    "capture_screenshots",
    Path(__file__).resolve().parents[1] / "capture-screenshots.py",
)
capture = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(capture)


def synthetic_rgba(width: int, height: int, *, solid_black: bool = False) -> bytes:
    if solid_black:
        return b"\x00\x00\x00\xff" * (width * height)
    buf = bytearray(width * height * 4)
    idx = 0
    for y in range(height):
        for x in range(width):
            buf[idx] = (x * 3 + y * 5) & 0xFF
            buf[idx + 1] = (x * 7 + y * 11 + 40) & 0xFF
            buf[idx + 2] = (x * 13 + y * 17 + 80) & 0xFF
            buf[idx + 3] = 255
            idx += 4
    return bytes(buf)


class CaptureScreenshotsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()

    def test_parse_views_accepts_known_views_and_rejects_duplicates_or_unknown(self):
        self.assertEqual(capture.parse_views("arrangement"), ["arrangement"])
        self.assertEqual(capture.parse_views("arrangement, console"), ["arrangement", "console"])
        with self.assertRaisesRegex(capture.Refusal, "at least one"):
            capture.parse_views(" , ")
        with self.assertRaisesRegex(capture.Refusal, "unknown view"):
            capture.parse_views("arrangement,mixer")
        with self.assertRaisesRegex(capture.Refusal, "duplicate view"):
            capture.parse_views("arrangement,arrangement")

    def test_encode_and_validate_png_rejects_blank_small_corrupt_and_symlinked_outputs(self):
        good = self.root / "arrangement.png"
        good.write_bytes(capture.encode_rgba_to_png(900, 600, synthetic_rgba(900, 600)))
        self.assertEqual(capture.validate_png(good), (900, 600))

        blank = self.root / "blank.png"
        # Pad blank PNG above MIN_PNG_BYTES so the interior-color check is exercised directly.
        blank_png = capture.encode_rgba_to_png(900, 600, synthetic_rgba(900, 600, solid_black=True))
        blank_padded = blank_png[:-12] + capture._png_chunk(b"tEXt", b"pad" + b"x" * 20_000) + blank_png[-12:]
        blank.write_bytes(blank_padded)
        with self.assertRaisesRegex(capture.Refusal, "blank or single-color"):
            capture.validate_png(blank)

        tiny = self.root / "tiny.png"
        tiny_png = capture.encode_rgba_to_png(320, 200, synthetic_rgba(320, 200))
        tiny.write_bytes(tiny_png)
        with self.assertRaisesRegex(capture.Refusal, "dimensions"):
            capture.validate_png(tiny)

        bad_sig = self.root / "bad.png"
        bad_sig.write_bytes(b"not a png" * 3000)
        with self.assertRaisesRegex(capture.Refusal, "invalid PNG signature"):
            capture.validate_png(bad_sig)

        no_iend = self.root / "no-iend.png"
        no_iend.write_bytes(good.read_bytes()[:-12])
        with self.assertRaisesRegex(capture.Refusal, "IEND"):
            capture.validate_png(no_iend)

        link = self.root / "link.png"
        link.symlink_to(good)
        with self.assertRaisesRegex(capture.Refusal, "symlink"):
            capture.validate_png(link)

    def test_encode_rgba_rejects_mismatched_buffer_size(self):
        with self.assertRaisesRegex(capture.Refusal, "byte count mismatch"):
            capture.encode_rgba_to_png(100, 100, b"\x00" * 16)

    def test_verify_directory_validates_all_requested_views(self):
        (self.root / "arrangement.png").write_bytes(
            capture.encode_rgba_to_png(900, 600, synthetic_rgba(900, 600))
        )
        capture.verify_directory(self.root, ["arrangement"])
        with self.assertRaisesRegex(capture.Refusal, "missing"):
            capture.verify_directory(self.root, ["arrangement", "console"])


if __name__ == "__main__":
    unittest.main()
