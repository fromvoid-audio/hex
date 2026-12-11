"""Optimized artifact compilation and staging of factory devices, VST3 helpers, and changelog."""
from __future__ import annotations

from contextlib import contextmanager
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys

from hex_ci.delivery_errors import (
    DeliveryError,
    IDENTITY,
    _api,
    sha,
)

@contextmanager
def optimized_artifact(runner, *, package: str = "hex-desktop", adopt: bool = False,
                       expected_owner_sha256: str | None = None,
                       expected_recreated_target_identity: dict[str, int] | None = None,
                       recovery_inactive_check=None, verification_check=None, discovery=False,
                       reservation=None, on_admission=None):
    """Build/identify only; shared by delivery and nonactivating review staging.

    The target lock spans compilation, source validation and the caller's copy.
    This helper never installs, activates or launches an application.
    """
    recovery = {"adopt": adopt}
    if reservation is not None:
        recovery["reservation"] = reservation
    argv = ["cargo", "build", "--release", "-p", package, "--locked", "--message-format=json"]
    if discovery:
        if package != "hex-desktop":
            raise DeliveryError("discovery tools require the desktop build")
        argv[5:5] = ["-p", "hex-plugin-scan", "--bin", "hex-desktop", "--bin", "hex-vst3-scan-macos"]
    recovery["requested_build_argv"] = argv
    if verification_check is not None:
        recovery["verification_check"] = verification_check
    if expected_owner_sha256 is not None:
        recovery["expected_owner_sha256"] = expected_owner_sha256
    if expected_recreated_target_identity is not None:
        recovery.update(expected_recreated_target_identity=expected_recreated_target_identity,
                        recovery_inactive_check=recovery_inactive_check)
    with runner.guarded_release(**recovery) as ownership:
        if on_admission is not None:
            on_admission(ownership)
        log_path = runner.output_dir / "optimized-build.log"
        with log_path.open("w") as log, \
                _api("ci").terminal_progress("building optimized hex"):
            process = subprocess.run(argv, cwd=runner.root, env=runner.env,
                                     stdout=subprocess.PIPE, stderr=log, text=True, check=False)
            log.write(process.stdout)
        ownership.update(build_argv=argv, build_exit_code=process.returncode, build_log=str(log_path))
        if process.returncode != 0:
            raise DeliveryError(f"optimized build failed; retained log: {log_path}")
        events = [json.loads(line) for line in process.stdout.splitlines() if line.startswith("{")]
        binaries = [Path(event["executable"]) for event in events
                    if event.get("reason") == "compiler-artifact" and event.get("executable")
                    and event.get("target", {}).get("name") == package
                    and event.get("profile", {}).get("opt_level") == "3"]
        if len(binaries) != 1:
            raise DeliveryError("no unique optimized artifact from Cargo")
        ownership["artifact"] = runner.identify_release_artifact(binaries[0], argv)
        if discovery:
            scanners = [Path(event["executable"]) for event in events
                        if event.get("reason") == "compiler-artifact" and event.get("executable")
                        and event.get("target", {}).get("name") == "hex-vst3-scan-macos"
                        and event.get("profile", {}).get("opt_level") == "3"]
            if len(scanners) != 1:
                raise DeliveryError("no unique optimized discovery scanner from Cargo")
            ownership["discovery_scanner"] = runner.identify_release_artifact(scanners[0], argv)
        runner.validate_release_inputs(ownership)
        if verification_check is not None:
            verification_check()
        if (not runner._capture_repository_state("release_artifact_tree")
                or runner.summary["release_artifact_tree"] != runner.summary["start_tree"]):
            raise DeliveryError("source changed during optimized compilation")
        yield binaries[0], ownership


def stage_app_icon(root: Path, resources: Path) -> str:
    """Copy the shared macOS icon and return its Info.plist filename."""
    icon = root / "assets/app-icon/hex.icns"
    shutil.copy2(icon, resources / icon.name)
    return icon.name


DISCOVERY_ROOT = Path("Contents/Helpers")
DISCOVERY_RECEIPT = Path("Contents/Resources/vst3-discovery.json")
DISCOVERY_APP = "hex-vst3-host.app"
DISCOVERY_SCANNER = "hex-vst3-scan-macos"
INSTANCE_RECEIPT = Path("Contents/Resources/vst3-instance.json")
INSTANCE_APP = "hex-vst3-instance.app"
FACTORY_DEVICES_RESOURCE_DIR = Path("Contents/Resources/factory-devices")
FACTORY_DEVICES_MANIFEST = "factory-library-manifest.json"
FACTORY_DEVICE_FILENAMES = frozenset({
    "hex.pkg.utility.hexdevice",
    "hex.pkg.saturator.hexdevice",
    "hex.pkg.compressor.hexdevice",
    "hex.pkg.gate.hexdevice",
    "hex.pkg.auto_pan.hexdevice",
    "hex.pkg.eq.hexdevice",
    "hex.pkg.eq8.hexdevice",
    "hex.pkg.sine.hexdevice",
    "hex.pkg.operator.hexdevice",
    "hex.pkg.fm4.hexdevice",
    "hex.pkg.sampler.hexdevice",
})


def stage_factory_devices(stage: Path, factory_dir: Path) -> dict:
    """Validate and copy an offline 11-device factory .hexdevice library into the app bundle."""
    if factory_dir.is_symlink() or not factory_dir.is_dir():
        raise DeliveryError(f"factory devices directory is unavailable: {factory_dir}")
    manifest_src = factory_dir / FACTORY_DEVICES_MANIFEST
    if manifest_src.is_symlink() or not manifest_src.is_file():
        raise DeliveryError(f"missing {FACTORY_DEVICES_MANIFEST} in {factory_dir}")
    try:
        manifest = json.loads(manifest_src.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise DeliveryError(f"invalid {FACTORY_DEVICES_MANIFEST}: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise DeliveryError("factory library manifest must have schema_version 1")
    packages = manifest.get("packages")
    if not isinstance(packages, list) or manifest.get("factory_count") != len(FACTORY_DEVICE_FILENAMES):
        raise DeliveryError(
            f"factory library manifest must declare exactly {len(FACTORY_DEVICE_FILENAMES)} packages"
        )
    seen_filenames: set[str] = set()
    staged_entries: list[dict] = []
    dest_dir = stage / FACTORY_DEVICES_RESOURCE_DIR
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True)
    try:
        for entry in packages:
            if not isinstance(entry, dict):
                raise DeliveryError("factory package entry must be an object")
            filename = entry.get("filename")
            expected_sha = entry.get("package_sha256")
            type_id = entry.get("type_id")
            version = entry.get("version")
            if (not isinstance(filename, str) or filename not in FACTORY_DEVICE_FILENAMES
                    or filename in seen_filenames):
                raise DeliveryError(f"unexpected or duplicate factory package filename: {filename!r}")
            if not isinstance(expected_sha, str) or re.fullmatch(r"[0-9a-f]{64}", expected_sha) is None:
                raise DeliveryError(f"invalid package_sha256 for {filename}")
            if not isinstance(type_id, str) or not type_id or not isinstance(version, str) or not version:
                raise DeliveryError(f"missing type_id or version for {filename}")
            archive_src = factory_dir / filename
            if archive_src.is_symlink() or not archive_src.is_file():
                raise DeliveryError(f"factory package archive missing or symlinked: {filename}")
            actual_sha = sha(archive_src)
            if actual_sha != expected_sha:
                raise DeliveryError(
                    f"factory package digest mismatch for {filename}: expected {expected_sha}, got {actual_sha}"
                )
            archive_dst = dest_dir / filename
            shutil.copy2(archive_src, archive_dst)
            seen_filenames.add(filename)
            staged_entries.append({
                "type_id": type_id,
                "filename": filename,
                "version": version,
                "sha256": actual_sha,
                "size_bytes": archive_dst.stat().st_size,
            })
        if seen_filenames != FACTORY_DEVICE_FILENAMES:
            missing = sorted(FACTORY_DEVICE_FILENAMES - seen_filenames)
            raise DeliveryError(f"incomplete factory library; missing packages: {', '.join(missing)}")
        manifest_dst = dest_dir / FACTORY_DEVICES_MANIFEST
        shutil.copy2(manifest_src, manifest_dst)
        return {
            "resource_dir": str(FACTORY_DEVICES_RESOURCE_DIR),
            "manifest_sha256": sha(manifest_dst),
            "publisher_id": str(manifest.get("publisher_id", "")),
            "count": len(staged_entries),
            "packages": sorted(staged_entries, key=lambda item: item["filename"]),
        }
    except Exception:
        shutil.rmtree(dest_dir, ignore_errors=True)
        raise


def discovery_builder():
    native = _api("ROOT") / "crates/hex-plugin-scan/native"
    sys.path.insert(0, str(native))
    try:
        spec = importlib.util.spec_from_file_location("hex_discovery_builder", native / "macos_bootstrap.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        sys.path.pop(0)


def validate_discovery_input(path: Path, candidate: str, *, packaged=False, provenance=None) -> dict:
    _api("assert_plain_path")(path.absolute())
    kwargs = {} if provenance is None else {"expected_source_digest": provenance[0], "expected_sdk_pins": provenance[1]}
    data = _api("discovery_builder")().verify(path, **kwargs)
    if (data.get("scope") != "native-macos-factory-discovery"
            or data.get("source_commit") != candidate or data.get("source_dirty") is not False
            or data.get("package_layout") != ("hex-app-discovery-v1" if packaged else None)):
        raise DeliveryError("discovery helper must be minimal and built from the exact clean candidate")
    return data


def prepare_discovery_input(args, output_dir: Path) -> Path | None:
    """Resolve or build the exact native input before staging the app."""
    receipt = args.vst3_discovery_receipt
    if args.without_vst3_discovery:
        return None
    if receipt is None:
        sdk = args.vst3_sdk or os.environ.get("HEX_VST3_SDK")
        if not sdk:
            raise DeliveryError(
                "set HEX_VST3_SDK or --vst3-sdk to the pinned clean VST3 SDK checkout, "
                "supply --vst3-discovery-receipt, or explicitly use --without-vst3-discovery"
            )
        receipt = _api("discovery_builder")().build(
            Path(sdk), output_dir / "vst3-discovery", discovery_only=True
        )
    _api("validate_discovery_input")(receipt, args.candidate)
    return receipt


def sign_discovery(path: Path, identifier: str, signing: dict) -> None:
    _api("run")(["codesign", "--force", "--sign", signing["certificate_sha1"], "--identifier", identifier,
         "--timestamp=none", str(path)])
    _api("run")(["codesign", "--verify", "--strict", str(path)])
    actual = _api("native_signature")(path)
    if actual["identifier"] != identifier or actual["team_identifier"] != signing["team_identifier"]:
        raise DeliveryError("discovery tool signer/identifier differs from configuration")


def stage_discovery(stage: Path, source: Path, candidate: str, scanner: dict, signing: dict) -> dict:
    data = _api("validate_discovery_input")(source, candidate)
    scanner_path = Path(scanner["path"])
    _api("assert_plain_path")(scanner_path)
    if sha(scanner_path) != scanner["sha256"]:
        raise DeliveryError("optimized discovery scanner changed before staging")
    builder = _api("discovery_builder")()
    builder.macho(scanner_path, 2)
    destination = stage / DISCOVERY_ROOT
    destination.mkdir(parents=True, exist_ok=True)
    shutil.copytree(source.parent / DISCOVERY_APP, destination / DISCOVERY_APP)
    shutil.copy2(scanner_path, destination / DISCOVERY_SCANNER)
    if (builder.inventory(destination / DISCOVERY_APP) != data["bundle_files"]
            or sha(destination / DISCOVERY_SCANNER) != scanner["sha256"]):
        raise DeliveryError("discovery inputs changed during staging")
    if _api("validate_discovery_input")(source, candidate) != data:
        raise DeliveryError("discovery native receipt changed during staging")
    input_receipt_sha256 = sha(source)
    sign_discovery(destination / DISCOVERY_APP, "org.portalsurfer.hex.vst3.discovery", signing)
    sign_discovery(destination / DISCOVERY_SCANNER, "org.portalsurfer.hex.vst3.scan", signing)
    data["bundle_files"] = builder.inventory(destination / DISCOVERY_APP)
    data["signing"] = {"mode": "Developer ID local discovery; not notarized; no added entitlements", **signing}
    data["package_layout"] = "hex-app-discovery-v1"
    packaged_receipt = stage / DISCOVERY_RECEIPT
    _api("write_json")(packaged_receipt, data)
    builder.verify(packaged_receipt)
    # Re-signing is explicit: preserve input provenance and identify final bytes.
    return {"source": candidate, "input_receipt_sha256": input_receipt_sha256, "input_scanner": scanner,
            "root": str(DISCOVERY_ROOT), "scanner_sha256": sha(destination / DISCOVERY_SCANNER),
            "receipt_sha256": sha(packaged_receipt), "signing": signing}


def verify_discovery_package(app: Path, receipt: dict) -> None:
    evidence = receipt["vst3_discovery"]
    if evidence.get("source") != receipt.get("source") or evidence.get("root") != str(DISCOVERY_ROOT):
        raise DeliveryError("discovery package source/location mismatch")
    root = app / DISCOVERY_ROOT
    packaged_receipt = app / DISCOVERY_RECEIPT
    provenance = _api("candidate_native_provenance")(app, receipt) if __name__ == "hex_update_runtime" else None
    data = _api("validate_discovery_input")(packaged_receipt, receipt["source"], packaged=True, provenance=provenance)
    if sha(packaged_receipt) != evidence.get("receipt_sha256") or sha(root / DISCOVERY_SCANNER) != evidence.get("scanner_sha256"):
        raise DeliveryError("discovery package changed")
    _api("discovery_builder")().macho(root / DISCOVERY_SCANNER, 2)
    for path, identifier in [(root / DISCOVERY_APP, "org.portalsurfer.hex.vst3.discovery"),
                             (root / DISCOVERY_SCANNER, "org.portalsurfer.hex.vst3.scan")]:
        _api("run")(["codesign", "--verify", "--strict", str(path)])
        actual = _api("native_signature")(path)
        if actual["identifier"] != identifier or actual["team_identifier"] != receipt["signing"]["team_identifier"]:
            raise DeliveryError("discovery package signer/identifier mismatch")
    if data.get("signing", {}).get("certificate_sha1") != receipt["signing"]["certificate_sha1"]:
        raise DeliveryError("discovery native receipt signer mismatch")


def validate_instance_input(path: Path, candidate: str, *, packaged=False, provenance=None) -> dict:
    _api("assert_plain_path")(path.absolute())
    kwargs = {} if provenance is None else {"expected_source_digest": provenance[0], "expected_sdk_pins": provenance[1]}
    data = _api("discovery_builder")().verify(path, **kwargs)
    if _api("discovery_builder")().is_observation_build(data):
        raise DeliveryError("diagnostic slice clock helper cannot be deployed")
    if (data.get("scope") != "native-macos-instance"
            or data.get("source_commit") != candidate or data.get("source_dirty") is not False
            or data.get("package_layout") != ("hex-app-instance-v1" if packaged else None)):
        raise DeliveryError("instance helper must be minimal and built from the exact clean candidate")
    return data


def stage_instance(stage: Path, source: Path, candidate: str, signing: dict) -> dict:
    data = validate_instance_input(source, candidate)
    builder = _api("discovery_builder")()
    destination = stage / DISCOVERY_ROOT / INSTANCE_APP
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(source.parent / INSTANCE_APP, destination)
    if (builder.inventory(destination) != data["bundle_files"]
            or validate_instance_input(source, candidate) != data):
        raise DeliveryError("instance inputs changed during staging")
    input_receipt_sha256 = sha(source)
    sign_discovery(destination, "org.portalsurfer.hex.vst3.instance", signing)
    data["bundle_files"] = builder.inventory(destination)
    data["signing"] = {"mode": "Developer ID local instance; not notarized; no added entitlements", **signing}
    data["package_layout"] = "hex-app-instance-v1"
    packaged_receipt = stage / INSTANCE_RECEIPT
    _api("write_json")(packaged_receipt, data)
    builder.verify(packaged_receipt)
    return {"source": candidate, "input_receipt_sha256": input_receipt_sha256,
            "root": str(DISCOVERY_ROOT), "receipt_sha256": sha(packaged_receipt), "signing": signing}


def verify_instance_package(app: Path, receipt: dict) -> None:
    evidence = receipt["vst3_instance"]
    if evidence.get("source") != receipt.get("source") or evidence.get("root") != str(DISCOVERY_ROOT):
        raise DeliveryError("instance package source/location mismatch")
    packaged_receipt = app / INSTANCE_RECEIPT
    provenance = _api("candidate_native_provenance")(app, receipt) if __name__ == "hex_update_runtime" else None
    data = validate_instance_input(packaged_receipt, receipt["source"], packaged=True, provenance=provenance)
    if sha(packaged_receipt) != evidence.get("receipt_sha256"):
        raise DeliveryError("instance package changed")
    helper = app / DISCOVERY_ROOT / INSTANCE_APP
    _api("run")(["codesign", "--verify", "--strict", str(helper)])
    actual = _api("native_signature")(helper)
    if (actual["identifier"] != "org.portalsurfer.hex.vst3.instance"
            or actual["team_identifier"] != receipt["signing"]["team_identifier"]
            or data.get("signing", {}).get("certificate_sha1") != receipt["signing"]["certificate_sha1"]):
        raise DeliveryError("instance package signer mismatch")



def changelog_payload(root: Path) -> tuple[bytes | None, dict]:
    """Return validated exact committed bytes for sealing; never generate during build."""
    try:
        dataset = _api("changelog").validate_current(root, if_present=True)
    except (ValueError, OSError, KeyError, TypeError) as error:
        raise DeliveryError(f"invalid changelog; previous app preserved: {error}") from error
    path = root / _api("changelog").DATASET
    if not path.exists():
        return None, {"status": "unavailable", "coverage": []}
    raw = path.read_bytes()
    return raw, {"status": "available" if dataset['batches'] else "unavailable",
                 "sha256": hashlib.sha256(raw).hexdigest(),
                 "coverage": [batch['input']['source'] for batch in dataset['batches']]}


