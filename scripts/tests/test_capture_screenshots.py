"""Unit tests for automated release screenshot encoding, validation, and CLI."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock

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

    def device_frame(self, *, panel_right=None, card_right=600):
        """A frame with one card on the dark strip, optionally with an open panel."""
        width, height = 700, capture.DEVICE_CARD_BOTTOM + 10
        gap, card, line = b"\x0a\x0a\x0a\xff", b"\x20\x20\x20\xff", b"\x3b\x95\xdf\xff"
        inside = bytearray(gap * width)
        left = capture.DEVICE_CARD_LEFT
        inside[left * 4 : card_right * 4] = card * (card_right - left)
        if panel_right is not None:
            for x in (capture.DEVICE_PANEL_LEFT, panel_right - 2):
                inside[x * 4 : (x + 2) * 4] = line * 2
        rows = capture.DEVICE_CARD_BOTTOM - capture.DEVICE_CARD_TOP
        return (
            width,
            height,
            gap * width * capture.DEVICE_CARD_TOP + bytes(inside) * rows + gap * width * 10,
        )

    def test_device_box_finds_the_card_and_the_open_modulator_panel(self):
        top, bottom = capture.DEVICE_CARD_TOP, capture.DEVICE_CARD_BOTTOM
        frame = self.device_frame(panel_right=400)
        self.assertEqual(
            capture.device_box(*frame, side_panel=False),
            (capture.DEVICE_CARD_LEFT, top, 600, bottom),
        )
        box = capture.device_box(*frame, side_panel=True)
        self.assertEqual(box, (capture.DEVICE_PANEL_LEFT + 2, top + 2, 398, bottom - 2))
        width, height, rgba = capture.crop_rgba(*frame, box)
        self.assertEqual((width, height, len(rgba)), (254, 392, 254 * 392 * 4))
        self.assertEqual(rgba[:4], b"\x20\x20\x20\xff")

    def test_device_box_rejects_closed_panels_empty_strips_and_wide_cards(self):
        with self.assertRaisesRegex(capture.Refusal, "not open"):
            capture.device_box(*self.device_frame(), side_panel=True)
        empty = self.device_frame(card_right=capture.DEVICE_CARD_LEFT)
        with self.assertRaisesRegex(capture.Refusal, "empty"):
            capture.device_box(*empty, side_panel=False)
        with self.assertRaisesRegex(capture.Refusal, "wider"):
            capture.device_box(*self.device_frame(card_right=700), side_panel=False)

    def test_manual_capture_follows_the_manual_and_removes_stale_pictures(self):
        (self.root / "manual.md").write_text(
            "![a](devices/hex.eq.png){.device}\n![b](devices/hex.modulator.lfo.png)\n"
            "![a](devices/hex.eq.png)\n",
            encoding="utf-8",
        )
        devices = self.root / "devices"
        devices.mkdir()
        (devices / "hex.gone.png").write_bytes(b"old")

        def frame(_binary, _view, *, device, **_options):
            width, height = 3000, 1282
            rgba = bytearray(synthetic_rgba(width, height))
            line = b"\x3b\x95\xdf\xff" * 2
            for y in range(height):
                for x, pixels in ((92, b"\x0a\x0a\x0a\xff" * 2), (142, line), (398, line),
                                  (600, b"\x0a\x0a\x0a\xff" * 2)):
                    rgba[(y * width + x) * 4 : (y * width + x) * 4 + 8] = pixels
            return width, height, bytes(rgba)

        with mock.patch.object(capture, "capture_frame", frame):
            capture.capture_manual(self.root / "binary", self.root, timeout=1)
        self.assertEqual(
            sorted(path.name for path in devices.iterdir()),
            ["hex.eq.png", "hex.modulator.lfo.png"],
        )

    def test_manual_capture_requires_device_pictures(self):
        with self.assertRaisesRegex(capture.Refusal, "not found"):
            capture.manual_devices(self.root)
        (self.root / "manual.md").write_text("# hex\n", encoding="utf-8")
        with self.assertRaisesRegex(capture.Refusal, "no device pictures"):
            capture.manual_devices(self.root)

    def test_verify_directory_validates_all_requested_views(self):
        (self.root / "arrangement.png").write_bytes(
            capture.encode_rgba_to_png(900, 600, synthetic_rgba(900, 600))
        )
        capture.verify_directory(self.root, ["arrangement"])
        with self.assertRaisesRegex(capture.Refusal, "missing"):
            capture.verify_directory(self.root, ["arrangement", "console"])


if __name__ == "__main__":
    unittest.main()
