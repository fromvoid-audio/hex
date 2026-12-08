#!/usr/bin/env python3
"""Verify excluded Hex-authored and patched third_party/* crates outside `--workspace`.

Workspace-level `cargo test --workspace` and `cargo clippy --workspace` skip all
members listed in root `Cargo.toml`'s `[workspace] exclude = [...]`. This script
provides explicit clippy, unit-test, and provenance verification for the six
excluded crates that carry Hex-authored code or runtime patches:
  - third_party/hex-shm-ring
  - third_party/hex-device-abi
  - third_party/mts-esp-master
  - third_party/cpal
  - third_party/gpui
  - third_party/xattr
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent


@dataclass(frozen=True)
class CheckCommand:
    crate: str
    kind: str  # "test", "clippy", "provenance"
    argv: tuple[str, ...]
    macos_only: bool = False


EXCLUDED_CRATES: tuple[str, ...] = (
    "hex-shm-ring",
    "hex-device-abi",
    "mts-esp-master",
    "cpal",
    "gpui",
    "xattr",
)


def commands_for_crates(
    crates: tuple[str, ...] = EXCLUDED_CRATES,
    *,
    platform: str = sys.platform,
) -> list[CheckCommand]:
    """Return ordered verification commands for the requested excluded crates."""
    all_commands: dict[str, tuple[CheckCommand, ...]] = {
        "hex-shm-ring": (
            CheckCommand(
                "hex-shm-ring",
                "test",
                (
                    "cargo", "test", "--manifest-path", "third_party/hex-shm-ring/Cargo.toml",
                    "--locked", "--", "--test-threads=1",
                ),
            ),
            CheckCommand(
                "hex-shm-ring",
                "clippy",
                (
                    "cargo", "clippy", "--manifest-path", "third_party/hex-shm-ring/Cargo.toml",
                    "--all-targets", "--locked", "--", "-D", "warnings",
                ),
            ),
        ),
        "hex-device-abi": (
            CheckCommand(
                "hex-device-abi",
                "test",
                ("cargo", "test", "--locked", "-p", "hex-device-abi"),
            ),
            CheckCommand(
                "hex-device-abi",
                "clippy",
                ("cargo", "clippy", "--locked", "-p", "hex-device-abi", "--all-targets", "--", "-D", "warnings"),
            ),
        ),
        "mts-esp-master": (
            CheckCommand(
                "mts-esp-master",
                "test",
                ("cargo", "test", "--manifest-path", "third_party/mts-esp-master/Cargo.toml", "--locked"),
            ),
            CheckCommand(
                "mts-esp-master",
                "clippy",
                (
                    "cargo", "clippy", "--manifest-path", "third_party/mts-esp-master/Cargo.toml",
                    "--all-targets", "--locked", "--", "-D", "warnings",
                ),
            ),
        ),
        "cpal": (
            CheckCommand(
                "cpal",
                "provenance",
                (sys.executable, "scripts/check-cpal-patch.py"),
            ),
            CheckCommand(
                "cpal",
                "clippy",
                ("cargo", "clippy", "--locked", "-p", "cpal", "--lib"),
            ),
            CheckCommand(
                "cpal",
                "test",
                (
                    "cargo", "test", "--manifest-path", "third_party/cpal/Cargo.toml",
                    "--locked", "--lib", "--offline", "input_disconnect_regression",
                ),
                macos_only=True,
            ),
            CheckCommand(
                "cpal",
                "test",
                (
                    "cargo", "test", "--manifest-path", "third_party/cpal/Cargo.toml",
                    "--locked", "--lib", "--offline", "host_timebase_regression",
                ),
                macos_only=True,
            ),
            CheckCommand(
                "cpal",
                "test",
                (
                    "cargo", "test", "--manifest-path", "third_party/cpal/Cargo.toml",
                    "--locked", "--lib", "--offline", "worker_time_constraint_regression",
                ),
                macos_only=True,
            ),
            CheckCommand(
                "cpal",
                "test",
                (
                    "cargo", "test", "--manifest-path", "third_party/cpal/Cargo.toml",
                    "--locked", "--lib", "--offline", "stream_configuration_bounds_regression",
                ),
                macos_only=True,
            ),
        ),
        "gpui": (
            CheckCommand(
                "gpui",
                "provenance",
                (sys.executable, "scripts/check-gpui-patch.py"),
            ),
            CheckCommand(
                "gpui",
                "clippy",
                ("cargo", "clippy", "--locked", "-p", "gpui", "--lib"),
            ),
        ),
        "xattr": (
            CheckCommand(
                "xattr",
                "provenance",
                (sys.executable, "scripts/check-xattr-compat.py", "--provenance-only"),
            ),
            CheckCommand(
                "xattr",
                "clippy",
                ("cargo", "clippy", "--locked", "-p", "xattr", "--lib"),
            ),
            CheckCommand(
                "xattr",
                "test",
                (sys.executable, "scripts/check-xattr-compat.py"),
                macos_only=True,
            ),
        ),
    }
    selected: list[CheckCommand] = []
    for crate in crates:
        if crate not in all_commands:
            raise ValueError(f"unknown excluded third_party crate: {crate}")
        for cmd in all_commands[crate]:
            if cmd.macos_only and platform != "darwin":
                continue
            selected.append(cmd)
    return selected


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--crate",
        action="append",
        choices=EXCLUDED_CRATES,
        help="verify only the named excluded third_party crate(s) (default: all 6)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="print the planned verification commands without executing them",
    )
    args = parser.parse_args(argv)
    crates = tuple(args.crate) if args.crate else EXCLUDED_CRATES
    plan = commands_for_crates(crates)
    for cmd in plan:
        rendered = " ".join(cmd.argv)
        print(f"[{cmd.crate}:{cmd.kind}] {rendered}", flush=True)
        if not args.dry_run:
            result = subprocess.run(cmd.argv, cwd=ROOT)
            if result.returncode != 0:
                return result.returncode
    print(f"excluded third_party checks passed: {', '.join(crates)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
