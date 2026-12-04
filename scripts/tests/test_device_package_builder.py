import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import build_device_package as builder  # noqa: E402
import build_factory_library as factory_builder  # noqa: E402


def _load_hex_test_build():
    spec = importlib.util.spec_from_file_location(
        "hex_test_build_factory_staging", builder.REPO_ROOT / "scripts" / "hex-test-build.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class DevicePackageBuilderTests(unittest.TestCase):
    def test_builds_reproducible_packages_with_provenance_and_refuses_sdk_mismatch(self) -> None:
        fixtures = builder.REPO_ROOT / "third_party" / "hex-device-abi-qual" / "fixtures"
        sdk_sha = builder.sha256_file(builder.PINNED_ABI_HEADER)

        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            r1 = builder.build_package(
                c_source=fixtures / "soft_clip_v1.c",
                type_id="hex.pkg.soft_clip",
                display_name="soft_clip",
                publisher_id="hex.factory",
                device_kind=1,
                capabilities=(1 << 0) | (1 << 2) | (1 << 4) | (1 << 5),
                version=(1, 0, 0),
                state_version=1,
                ui_version=1,
                ui_schema={"controls": ["drive", "mix", "trim"]},
                notice_text="Original Hex fixture.",
                auth_token="reviewed-test-fixture-token-v1",
                reviewer_note="unit test",
                out_archive=out_dir / "a.hexdevice",
                out_receipt=out_dir / "a.receipt.json",
                expected_sdk_header_sha256=sdk_sha,
            )
            r2 = builder.build_package(
                c_source=fixtures / "soft_clip_v1.c",
                type_id="hex.pkg.soft_clip",
                display_name="soft_clip",
                publisher_id="hex.factory",
                device_kind=1,
                capabilities=(1 << 0) | (1 << 2) | (1 << 4) | (1 << 5),
                version=(1, 0, 0),
                state_version=1,
                ui_version=1,
                ui_schema={"controls": ["drive", "mix", "trim"]},
                notice_text="Original Hex fixture.",
                auth_token="reviewed-test-fixture-token-v1",
                reviewer_note="unit test",
                out_archive=out_dir / "b.hexdevice",
                out_receipt=out_dir / "b.receipt.json",
                expected_sdk_header_sha256=sdk_sha,
            )
            self.assertEqual(r1["sdk_abi_header_sha256"], sdk_sha)
            self.assertEqual(r1["source_sha256"], r2["source_sha256"])
            self.assertEqual(r1["content_digests"]["ui/panel.json"], r2["content_digests"]["ui/panel.json"])
            self.assertEqual(r1["content_digests"]["notices/NOTICE.txt"], r2["content_digests"]["notices/NOTICE.txt"])
            self.assertIn("clang", r1["compiler"].lower())
            self.assertEqual(r1["provenance_tier"], "reviewed_development_test")
            parsed_receipt = json.loads((out_dir / "a.receipt.json").read_text(encoding="utf-8"))
            self.assertEqual(parsed_receipt["type_id"], "hex.pkg.soft_clip")

            # SDK header hash mismatch must explicitly refuse.
            with self.assertRaises(ValueError):
                builder.build_package(
                    c_source=fixtures / "soft_clip_v1.c",
                    type_id="hex.pkg.soft_clip",
                    display_name="soft_clip",
                    publisher_id="hex.factory",
                    device_kind=1,
                    capabilities=1,
                    version=(1, 0, 0),
                    state_version=1,
                    ui_version=1,
                    ui_schema=None,
                    notice_text="test",
                    auth_token="tok",
                    reviewer_note="unit test",
                    out_archive=out_dir / "bad.hexdevice",
                    out_receipt=out_dir / "bad.receipt.json",
                    expected_sdk_header_sha256="0" * 64,
                )

    def test_factory_library_parallel_build_preserves_order_and_caches_compiler_identity(self) -> None:
        builder.compiler_identity.cache_clear()
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td) / "factory"
            index = factory_builder.build_factory_library(
                out_dir=out_dir,
                version=(1, 0, 0),
                auth_token="reviewed-test-fixture-token-v1",
            )
            self.assertEqual(index["factory_count"], len(factory_builder.FACTORY_DEVICES))
            self.assertEqual(
                [entry["type_id"] for entry in index["packages"]],
                [spec["type_id"] for spec in factory_builder.FACTORY_DEVICES],
            )
            for entry in index["packages"]:
                archive = out_dir / entry["filename"]
                self.assertTrue(archive.is_file(), f"missing archive {archive}")
                self.assertTrue(archive.read_bytes().startswith(builder.ARCHIVE_MAGIC))
            info = builder.compiler_identity.cache_info()
            self.assertEqual(info.misses, 1)
            self.assertGreaterEqual(info.hits, len(factory_builder.FACTORY_DEVICES))

    def test_factory_library_stages_into_app_bundle_and_refuses_tampering(self) -> None:
        delivery = _load_hex_test_build()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            factory_dir = root / "factory"
            factory_builder.build_factory_library(
                out_dir=factory_dir,
                version=(1, 0, 0),
                auth_token="reviewed-test-fixture-token-v1",
                publisher_id="hex.factory",
            )
            stage = root / "stage.app"
            (stage / "Contents" / "Resources").mkdir(parents=True)
            evidence = delivery.stage_factory_devices(stage, factory_dir)
            self.assertEqual(evidence["count"], 11)
            self.assertEqual(evidence["publisher_id"], "hex.factory")
            self.assertEqual(evidence["resource_dir"], "Contents/Resources/factory-devices")
            dest = stage / "Contents" / "Resources" / "factory-devices"
            self.assertTrue((dest / "factory-library-manifest.json").is_file())
            self.assertEqual(
                {entry["filename"] for entry in evidence["packages"]},
                set(delivery.FACTORY_DEVICE_FILENAMES),
            )
            for entry in evidence["packages"]:
                archive = dest / entry["filename"]
                self.assertTrue(archive.is_file())
                self.assertEqual(delivery.sha(archive), entry["sha256"])

            # Tampered archive digest must refuse and clean up partial staging.
            tampered_dir = root / "tampered"
            tampered_dir.mkdir()
            for item in factory_dir.iterdir():
                if item.is_file():
                    (tampered_dir / item.name).write_bytes(item.read_bytes())
            target = tampered_dir / "hex.pkg.utility.hexdevice"
            raw = bytearray(target.read_bytes())
            raw[-1] ^= 0xFF
            target.write_bytes(bytes(raw))
            tampered_stage = root / "tampered.app"
            (tampered_stage / "Contents" / "Resources").mkdir(parents=True)
            with self.assertRaises(delivery.DeliveryError) as ctx:
                delivery.stage_factory_devices(tampered_stage, tampered_dir)
            self.assertIn("digest mismatch", str(ctx.exception))
            self.assertFalse((tampered_stage / "Contents" / "Resources" / "factory-devices").exists())

            # Missing or symlinked archive must also refuse.
            missing_dir = root / "missing"
            missing_dir.mkdir()
            for item in factory_dir.iterdir():
                if item.is_file() and item.name != "hex.pkg.sampler.hexdevice":
                    (missing_dir / item.name).write_bytes(item.read_bytes())
            with self.assertRaises(delivery.DeliveryError):
                delivery.stage_factory_devices(tampered_stage, missing_dir)
            (missing_dir / "hex.pkg.sampler.hexdevice").symlink_to(
                factory_dir / "hex.pkg.sampler.hexdevice"
            )
            with self.assertRaises(delivery.DeliveryError):
                delivery.stage_factory_devices(tampered_stage, missing_dir)


if __name__ == "__main__":
    unittest.main()
