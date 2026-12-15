import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_device_kit as kit  # noqa: E402


class DeviceKitTest(unittest.TestCase):
    def test_collection_only_takes_complete_noncolliding_archives(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            batch = root / "batch"
            batch.mkdir()
            (root / "key.pem").write_bytes(b"private")
            (root / "receipt.json").write_text("{}")
            file = root / "test.hexdevice"
            file.write_bytes(b"first")
            with self.assertRaises(ValueError):
                kit.collect(root, batch, 2)
            self.assertEqual(list(batch.iterdir()), [])
            kit.collect(root, batch, 1)
            file.write_bytes(b"second")
            with self.assertRaises(ValueError):
                kit.collect(root, batch, 1)
            self.assertEqual(list(batch.iterdir()), [batch / file.name])
            self.assertEqual((batch / file.name).read_bytes(), b"first")

    def test_failed_build_is_private_and_an_existing_destination_is_untouched(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            output = root / "kit"
            key = root / "key.pem"
            key.write_bytes(b"private")

            def fail(work, *_):
                (work / "partial.hexdevice").touch()
                raise ValueError("failed probe")

            with patch.object(kit, "assemble", side_effect=fail) as assemble:
                with self.assertRaisesRegex(ValueError, "failed probe"):
                    kit.build(output, key, "openssl")
                self.assertEqual(list(root.iterdir()), [key])
                output.mkdir()
                (output / "saved").write_bytes(b"keep")
                with self.assertRaises(FileExistsError):
                    kit.build(output, key, "openssl")
                assemble.assert_called_once()
                self.assertEqual((output / "saved").read_bytes(), b"keep")
