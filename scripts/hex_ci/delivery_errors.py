"""Delivery error hierarchy, subprocess wrapper, hashing, and path/process guards."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys

IDENTITY = "org.portalsurfer.hex.dev"

_facade = None


def bind_facade(module) -> None:
    global _facade
    _facade = module


def _api(name: str):
    if _facade is not None and hasattr(_facade, name):
        return getattr(_facade, name)
    return globals()[name]


def is_update_runtime() -> bool:
    return _facade is not None and getattr(_facade, "__name__", "") == "hex_update_runtime"


class DeliveryError(Exception):
    """Fail closed without changing projects, preferences or unrelated apps."""


class PublicationUncertain(DeliveryError):
    """The target may have changed; inspect or recover before retrying."""


class PublicationFollowupFailed(DeliveryError):
    """The new target verified, but its post-publication reporting failed."""


def run(argv: list[str], root: Path | None = None, *, env: dict[str, str] | None = None) -> str:
    resolved_root = _api("ROOT") if root is None else root
    bounded = {"timeout": 30} if is_update_runtime() else {}
    if env is not None:
        bounded["env"] = env
    return subprocess.run(argv, cwd=resolved_root, check=True, capture_output=True, text=True, **bounded).stdout.strip()


def sha(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def write_json(path: Path, value: object) -> None:
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w") as output:
        json.dump(value, output, indent=2, sort_keys=True)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    temporary.replace(path)
    sync_directory(path.parent)


def sync_directory(path: Path) -> None:
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def assert_plain_path(path: Path) -> None:
    for component in (path, *path.parents):
        if component.is_symlink():
            raise DeliveryError(f"refusing symlink in application path: {component}")


def assert_identity(app: Path) -> None:
    _api("assert_plain_path")(app)
    with (app / "Contents/Info.plist").open("rb") as source:
        info = plistlib.load(source)
    if info.get("CFBundleIdentifier") != IDENTITY or info.get("CFBundleExecutable") != "hex":
        raise DeliveryError(f"refusing unrelated application: {app}")
    if not (app / "Contents/MacOS/hex").is_file():
        raise DeliveryError(f"missing development executable: {app}")


def assert_inactive(app: Path) -> None:
    prefix = str(app.absolute()).casefold() + "/"
    for line in _api("run")(["ps", "-ww", "-axo", "pid=,comm="]).splitlines():
        fields = line.strip().split(None, 1)
        if len(fields) == 2 and str(Path(fields[1]).absolute()).casefold().startswith(prefix):
            raise DeliveryError(f"hex is running (pid {fields[0]}); save, quit and retry. "
                                "no application was force-quit; disk replacement cannot reload a process")


def assert_recovery_inactive(app: Path) -> None:
    """Never quit; recheck both configured app and raw desktops before mutation."""
    _api("assert_inactive")(app)
    for line in _api("run")(["ps", "-ww", "-axo", "pid=,comm="]).splitlines():
        fields = line.strip().split(None, 1)
        if len(fields) == 2 and Path(fields[1].rstrip("/")).name.casefold() == "hex-desktop":
            raise DeliveryError(f"raw hex-desktop is running (pid {fields[0]}); save, quit and retry; "
                                "no process was terminated")


