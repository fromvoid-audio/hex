#!/usr/bin/env python3
"""Stage a standalone host SDK with the Hex validator and matching sources."""
import argparse
import os
from pathlib import Path
import shutil

ROOT = Path(__file__).resolve().parents[1]
CHECKER = "hex-device-check.exe" if os.name == "nt" else "hex-device-check"
ABI = Path("third_party/hex-device-abi-qual")


def stage(destination: Path, checker: Path) -> None:
    if not checker.is_file():
        raise FileNotFoundError("build the hex-device-check example first")
    destination.mkdir(parents=True)
    for path in [
        Path("LICENSE"), Path("scripts/build_device_package.py"),
        ABI / "include/hex_device_abi_v1.h",
        ABI / "fixtures/resource_player_v1.c", ABI / "fixtures/midi_velocity_v1.c",
        ABI / "fixtures/soft_clip_v1.c", ABI / "fixtures/sine_v1.c",
    ]:
        (destination / path).parent.mkdir(exist_ok=True, parents=True)
        shutil.copy2(ROOT / path, destination / path)
    shutil.copy2(checker, destination / CHECKER)
    shutil.copy2(ROOT / "scripts/device_sdk/hex-device", destination / "hex-device")
    shutil.copy2(ROOT / "docs/device-sdk.md", destination / "README.md")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--checker", type=Path, default=ROOT / "target/debug/examples" / CHECKER)
    args = parser.parse_args()
    stage(args.destination, args.checker)
