from pathlib import Path
import unittest

import mpk_mini_3 as mpk


class ProgramTests(unittest.TestCase):
    def test_hex_variants_only_replace_the_name_slot_and_encoders(self):
        original = bytes.fromhex("f0 47 7f 49 64 01 76 02") + bytes([42] * 245) + b"\xf7"
        for slot, mode in [(1, 1), (2, 0)]:
            data = mpk.preset(original, slot)
            self.assertEqual(data[7], slot)
            self.assertEqual(data[24:92], original[24:92])
            self.assertEqual(data[252:], original[252:])
            for i in range(8):
                start = 92 + i * 20
                self.assertEqual(data[start:start + 4], bytes([mode, i + 1, 0, 127]))

    def test_refuse_wrong_slot_model_or_malformed_program(self):
        valid = bytes.fromhex("f0 47 7f 49 64 01 76 01") + bytes(245) + b"\xf7"
        for data in [valid[:-1], valid.replace(b"I", b"J"), valid[:8] + b"\x80" + valid[9:]]:
            with self.assertRaises(ValueError):
                mpk.validate(data, 1)
        with self.assertRaises(ValueError):
            mpk.validate(valid, 2)

    def test_export_matches_both_shipped_slots(self):
        directory = Path(__file__).resolve().parents[1] / "presets" / "mpk-mini-3"
        source = (directory / "hex-absolute.syx").read_bytes()
        for slot, name in [(1, "hex-relative"), (2, "hex-absolute")]:
            data = (directory / f"{name}.syx").read_bytes()
            self.assertEqual(mpk.preset(source, slot), data)
            self.assertEqual(len(data), 254)
