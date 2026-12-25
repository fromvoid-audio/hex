"""macOS app bundle inventory, code signing, update-helper staging, and distribution verification."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys

from hex_ci import delivery_errors as _errors
from hex_ci.delivery_errors import (
    DeliveryError,
    IDENTITY,
    _api,
    assert_identity,
    is_update_runtime,
    sha,
)

def inventory(app: Path, *, signed_payload: bool = False, include_receipt: bool = False) -> dict[str, str]:
    result = {}
    for path in sorted(app.rglob("*")):
        if path.is_symlink():
            raise DeliveryError(f"symlink in staged app: {path}")
        relative = path.relative_to(app).as_posix()
        if not include_receipt and relative == "Contents/Resources/test-build.json":
            continue
        # Signing changes native code and creates the resource seal. The seal
        # itself authenticates those files and the pre-signing bundled receipt.
        if signed_payload and (relative == "Contents/MacOS/hex" or relative.startswith("Contents/_CodeSignature/")):
            continue
        if path.is_file():
            result[relative] = sha(path)
    return result


def signing_configuration(configuration: dict) -> dict[str, str]:
    signing = configuration.get("signing")
    if (not isinstance(signing, dict) or set(signing) != {"certificate_sha1", "team_identifier"}
            or not isinstance(signing.get("certificate_sha1"), str)
            or re.fullmatch(r"[0-9A-F]{40}", signing["certificate_sha1"]) is None
            or not isinstance(signing.get("team_identifier"), str)
            or re.fullmatch(r"[A-Z0-9]{10}", signing["team_identifier"]) is None):
        raise DeliveryError("configure an explicit Developer ID certificate SHA1 and team in scripts/hex-test-build.json")
    return dict(signing)


def native_signature(binary: Path) -> dict[str, str | None]:
    bounded = {"timeout": 30} if is_update_runtime() else {}
    result = subprocess.run(["codesign", "--display", "--verbose=4", "--requirements", "-", str(binary)],
                            check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **bounded)
    lines = result.stdout.splitlines()
    fields = dict(line.split("=", 1) for line in lines if "=" in line and not line.startswith("designated =>"))
    return {"identifier": fields.get("Identifier"), "team_identifier": fields.get("TeamIdentifier"),
            "designated_requirement": next((line for line in lines if line.startswith("designated =>")), None)}


def verify_signed_bundle(app: Path, signing: dict[str, str], actual: dict) -> None:
    signing = signing_configuration({"signing": signing})
    requirement = (f'identifier "{IDENTITY}" and anchor apple generic and '
                   f'certificate leaf[subject.OU] = "{signing["team_identifier"]}" and '
                   'certificate leaf[field.1.2.840.113635.100.6.1.13] exists and '
                   f'certificate leaf = H"{signing["certificate_sha1"]}"')
    _api("run")(["codesign", "--verify", "--strict", "--test-requirement", "=" + requirement, str(app)])
    designated = actual.get("designated_requirement") or ""
    if (actual.get("identifier") != IDENTITY or actual.get("team_identifier") != signing["team_identifier"]
            or "cdhash" in designated.lower() or f'identifier "{IDENTITY}"' not in designated
            or signing["team_identifier"] not in designated):
        raise DeliveryError("signed app has no stable configured identifier/team designated requirement")


UPDATE_HELPER_ID = "org.portalsurfer.hex.update"
UPDATE_HELPER = Path("Contents/Helpers/hex-update.app")
UPDATE_RUNTIME_SCRIPTS = (
    "hex-test-build.py",
    "pending_update_exit.py",
    "hex-test-build.json",
    "hex_ci/__init__.py",
    "hex_ci/source_provenance.py",
    "hex_ci/delivery_errors.py",
    "hex_ci/delivery_signing.py",
    "hex_ci/delivery_staging.py",
    "hex_ci/delivery_activation.py",
)


def _python_runtime_identity() -> dict:
    """Pin the already-running local interpreter; never invoke a tool installer."""
    process = subprocess.run(["/bin/ps", "-ww", "-p", str(os.getpid()), "-o", "comm="],
                             capture_output=True, text=True, check=True, timeout=10)
    lines = process.stdout.splitlines()
    if len(lines) != 1:
        raise DeliveryError("cannot identify local Python interpreter")
    path = Path(lines[0].strip())
    if not path.is_absolute():
        raise DeliveryError("local Python interpreter path is ambiguous")
    _api("assert_plain_path")(path)
    metadata = path.stat()
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 128 * 1024 * 1024:
        raise DeliveryError("local Python interpreter is not a supported executable")
    digest = sha(path)
    after = path.stat()
    if (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns):
        raise DeliveryError("local Python interpreter changed while inspected")
    return {"version": 1, "interpreter": str(path), "interpreter_sha256": digest,
            "interpreter_device": metadata.st_dev, "interpreter_inode": metadata.st_ino}


def stage_update_supervisor(stage: Path, signing: dict) -> dict:
    """Create the fixed-purpose signed helper as a sealed nested app."""
    helper = stage / UPDATE_HELPER
    contents = helper / "Contents"
    executable = contents / "MacOS/hex-update"
    resources = contents / "Resources"
    executable.parent.mkdir(parents=True)
    scripts = resources / "runtime/scripts"
    scripts.mkdir(parents=True)
    for name in UPDATE_RUNTIME_SCRIPTS:
        dest = scripts / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(_api("ROOT") / "scripts" / name, dest)
    shutil.copy2(_api("ROOT") / "scripts/hex-update-entry.py", resources / "entry.py")
    # The existing verifier validates optional discovery/instance receipts using
    # this exact original source closure; keep it inside the signed helper.
    native = _api("discovery_builder")()
    native_destination = resources / "runtime/crates/hex-plugin-scan/native"
    native_destination.mkdir(parents=True)
    for name in native.SOURCES:
        shutil.copy2(native.resolve_source(name), native_destination / name)
    _api("write_json")(resources / "policy.json", _api("_python_runtime_identity")())
    with (contents / "Info.plist").open("wb") as output:
        plistlib.dump({"CFBundleExecutable": "hex-update", "CFBundleIdentifier": UPDATE_HELPER_ID,
                       "CFBundlePackageType": "APPL", "CFBundleVersion": "1", "LSBackgroundOnly": True}, output)
    subprocess.run(["/usr/bin/swiftc", "-O", str(_api("ROOT") / "scripts/hex-update-launcher.swift"),
                    "-o", str(executable)], check=True, capture_output=True, timeout=120)
    subprocess.run(["/usr/bin/codesign", "--force", "--sign", signing["certificate_sha1"],
                    "--identifier", UPDATE_HELPER_ID, "--timestamp=none", str(helper)],
                   check=True, capture_output=True, timeout=120)
    evidence = {"identifier": UPDATE_HELPER_ID, "executable_sha256": sha(executable),
                "native_sources": list(native.SOURCES), "native_sdk_pins": native.PINS}
    verify_update_supervisor(stage, {"update_supervisor": evidence, "signing": signing})
    return evidence


def candidate_native_provenance(app: Path, receipt: dict):
    """Hash the candidate's signed source closure without executing its code."""
    evidence = receipt.get("update_supervisor")
    if not isinstance(evidence, dict):
        raise DeliveryError("candidate native provenance unavailable")
    names = evidence.get("native_sources")
    pins = evidence.get("native_sdk_pins")
    if (not isinstance(names, list) or not 0 < len(names) <= 256
            or not isinstance(pins, dict) or not pins
            or any(not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9_.-]+", name) is None for name in names)
            or len(set(names)) != len(names)):
        raise DeliveryError("candidate native provenance is invalid")
    root = app / UPDATE_HELPER / "Contents/Resources/runtime/crates/hex-plugin-scan/native"
    digest = hashlib.sha256()
    total = 0
    for name in names:
        path = root / name
        _api("assert_plain_path")(path)
        info = path.stat()
        if not stat.S_ISREG(info.st_mode) or info.st_size > 16 * 1024 * 1024:
            raise DeliveryError("candidate native source is invalid")
        total += info.st_size
        if total > 64 * 1024 * 1024:
            raise DeliveryError("candidate native sources are too large")
        with path.open("rb") as source:
            content = source.read(info.st_size + 1)
        if len(content) != info.st_size:
            raise DeliveryError("candidate native source changed")
        digest.update(name.encode() + b"\0" + content + b"\0")
    return digest.hexdigest(), pins


def verify_update_supervisor(app: Path, receipt: dict) -> None:
    evidence = receipt.get("update_supervisor")
    if not isinstance(evidence, dict) or evidence.get("identifier") != UPDATE_HELPER_ID:
        raise DeliveryError("invalid update helper receipt")
    helper = app / UPDATE_HELPER
    executable = helper / "Contents/MacOS/hex-update"
    _api("assert_plain_path")(executable)
    if sha(executable) != evidence.get("executable_sha256"):
        raise DeliveryError("update helper executable changed")
    signing = signing_configuration({"signing": receipt.get("signing")})
    requirement = (f'identifier "{UPDATE_HELPER_ID}" and anchor apple generic and '
                   f'certificate leaf[subject.OU] = "{signing["team_identifier"]}" and '
                   'certificate leaf[field.1.2.840.113635.100.6.1.13] exists and '
                   f'certificate leaf = H"{signing["certificate_sha1"]}"')
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--test-requirement",
                    "=" + requirement, str(helper)], check=True, capture_output=True, timeout=15)
    actual = _api("native_signature")(executable)
    if actual.get("identifier") != UPDATE_HELPER_ID or actual.get("team_identifier") != signing["team_identifier"]:
        raise DeliveryError("update helper signer or identifier differs")


def sign_bundle(app: Path, signing: dict[str, str]) -> None:
    # No identity search or ad-hoc fallback: keychain/signing failures abort
    # before publication. Local test signing does not request notarization.
    _api("run")(["codesign", "--force", "--sign", signing["certificate_sha1"], "--identifier", IDENTITY,
         "--timestamp=none", str(app)])


def verify_native_executable(binary: Path) -> None:
    # Covers legacy linker-signed code and the input/output native executable;
    # schema-2 verification additionally requires the full signed bundle seal.
    _api("run")(["codesign", "--verify", "--strict", "--ignore-resources", str(binary)])


def verify(app: Path) -> dict:
    if (app / "Contents/Resources/release-build.json").exists():
        return verify_distribution(app)
    assert_identity(app)
    receipt = json.loads((app / "Contents/Resources/test-build.json").read_text())
    actual = _api("native_signature")(app / "Contents/MacOS/hex")
    signed = actual.get("team_identifier") not in (None, "not set")
    if receipt.get("schema") == 2:
        configured = signing_configuration(json.loads((_api("ROOT") / "scripts/hex-test-build.json").read_text()))
        if receipt.get("signing") != configured:
            raise DeliveryError("signed receipt does not match the configured certificate/team")
        _api("verify_signed_bundle")(app, configured, actual)
    elif signed:
        raise DeliveryError("signed app requires a sealed schema-2 receipt; refusing legacy verification")
    if receipt.get("files") != _api("inventory")(app, signed_payload=receipt.get("schema") == 2):
        raise DeliveryError(f"artifact checksum mismatch: {app}")
    if not os.access(app / "Contents/MacOS/hex", os.X_OK):
        raise DeliveryError("packaged binary is not executable")
    _api("verify_native_executable")(app / "Contents/MacOS/hex")
    if receipt.get("update_supervisor") is not None:
        verify_update_supervisor(app, receipt)
    if receipt.get("vst3_discovery") is not None:
        _api("verify_discovery_package")(app, receipt)
    if receipt.get("vst3_instance") is not None:
        _api("verify_instance_package")(app, receipt)
    return receipt


def verify_distribution(app: Path) -> dict:
    """Verify the sealed distribution receipt, shared by release and installer.

    The full bundle seal authenticates all resources. Distribution archive hashes
    and notarization/stapling are checked by hex-release; local launch verification
    never needs a network call. No distribution receipt is a test-build receipt.
    """
    assert_identity(app)
    resources = app / "Contents/Resources"
    receipt = json.loads((resources / "release-build.json").read_bytes())
    if (not isinstance(receipt, dict) or receipt.get("schema") != 1
            or receipt.get("channel") not in {"beta", "nightly", "stable"}
            or receipt.get("profile") != "release"
            or receipt.get("verification") != {"mode": "full-ci", "tests": "passed"}
            or type(receipt.get("build")) is not int or receipt["build"] < 1
            or not isinstance(receipt.get("source"), str)
            or re.fullmatch(r"[0-9a-f]{40}", receipt["source"]) is None):
        raise DeliveryError("invalid distribution receipt")
    signing = signing_configuration(json.loads((_api("ROOT") / "scripts/hex-test-build.json").read_bytes()))
    if receipt.get("signing") != signing:
        raise DeliveryError("distribution signer differs from configuration")
    _api("verify_signed_bundle")(app, signing, _api("native_signature")(app / "Contents/MacOS/hex"))
    signature = subprocess.run(["codesign", "--display", "--verbose=4", "--entitlements", "-", str(app)],
                               check=True, capture_output=True)
    entitlements = plistlib.loads(signature.stdout)
    details = signature.stderr.decode("utf-8", errors="replace")
    if (not re.search(r"flags=.*\bruntime\b", details)
            or not re.search(r"(?m)^Timestamp=.+", details)
            or entitlements != {"com.apple.security.device.audio-input": True}):
        raise DeliveryError("distribution app requires timestamp, hardened runtime and exact audio-input entitlement")
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    if info.get("NSMicrophoneUsageDescription") != "hex uses audio input to record audio into your project.":
        raise DeliveryError("distribution microphone usage description differs")
    for key, expected in (("CFBundleVersion", str(receipt["build"])),
                          ("CFBundleShortVersionString", receipt["target"]),
                          ("HexReleaseVersion", receipt["version"]),
                          ("HexReleaseChannel", receipt["channel"]),
                          ("HexSourceRevision", receipt["source"])):
        if info.get(key) != expected:
            raise DeliveryError("distribution metadata differs from sealed receipt")
    for filename, key in (("notes.json", "notes_sha256"), ("snapshot.json", "snapshot_sha256"),
                          ("TESTING.md", "checklist_sha256"), ("local-ci-summary.json", "ci_report_sha256"),
                          ("manual/documentation.json", "documentation_sha256")):
        if sha(resources / filename) != receipt.get(key):
            raise DeliveryError("distribution resource differs from sealed receipt")
    documentation = json.loads((resources / "manual/documentation.json").read_bytes())
    if (documentation.get("schema") != 1 or documentation.get("version") != receipt["version"]
            or documentation.get("source") != receipt["source"]
            or set(documentation.get("outputs", {})) != {"hex-manual.pdf", "hex-manual-web.tar.gz"}):
        raise DeliveryError("distribution manual provenance differs")
    # The app carries the PDF; the online manual is published beside the release.
    if sha(resources / "manual/hex-manual.pdf") != documentation["outputs"]["hex-manual.pdf"]:
        raise DeliveryError("distribution manual bytes differ")
    if not os.access(app / "Contents/MacOS/hex", os.X_OK):
        raise DeliveryError("distribution executable is not executable")
    _api("verify_native_executable")(app / "Contents/MacOS/hex")
    return receipt


