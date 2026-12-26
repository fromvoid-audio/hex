#!/usr/bin/env python3
"""Build and probe the signed macOS arm64 comparison kit from trusted local source."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import zipfile

from build_device_package import sha256_file
from build_effect_candidates import EFFECTS
from package_device_sdk import CHECKER, ROOT, stage

AUDIO = "01 Audio effects"
NOTES = "02 Instruments and MIDI"
PROFILES = "03 Racks hardware and modulation"
SDK = "Hex-Device-SDK-v1-macOS-arm64"
MODULATORS = (
    "adsr", "ahd_release", "audio_rate", "button", "buttons", "envelope_follower",
    "lfo", "macro_four", "macro", "math", "mix", "note_counter",
    "note_snapshots", "ramp", "random_hold", "steps",
)


def collect(directory, batch, count):
    files = sorted(directory.glob("*.hexdevice"))
    if len(files) != count:
        raise ValueError(f"expected {count} packages in {directory}, found {len(files)}")
    for path in files:
        dest = batch / path.name
        if not path.is_file() or path.is_symlink() or dest.exists():
            raise ValueError(f"invalid or duplicate device file {path.name}")
        path.rename(dest)


def assemble(work, key, openssl):
    kit = work / "kit"
    for batch in (AUDIO, NOTES, PROFILES):
        (kit / batch).mkdir(parents=True)
    # Use this invocation's executable even with a custom Cargo target directory.
    result = subprocess.run(
        ["cargo", "build", "--locked", "-p", "hex-session", "--example",
         "hex-device-check", "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    checker, = (Path(item["executable"]) for item in map(json.loads, result.stdout.splitlines())
                if item.get("reason") == "compiler-artifact" and item.get("executable")
                and item["target"]["name"] == CHECKER)
    sdk = work / SDK
    stage(sdk, checker)
    signing = ["--key", key, "--openssl", openssl]
    candidates = (
        ("build_utility_candidate", AUDIO, 1),
        ("build_effect_candidates", AUDIO, len(EFFECTS)),
        ("build_synth_candidates", NOTES, 3),
        ("build_midi_candidates", NOTES, 8),
    )
    for builder, batch, count in candidates:
        directory = work / builder
        subprocess.run([sys.executable, ROOT / "scripts" / f"{builder}.py", directory,
                        *signing], cwd=ROOT, check=True)
        collect(directory, kit / batch, count)

    profiles = {name: ["--" + name.replace("_", "-")] for name in
                ("external_audio", "external_instrument", "drum_rack", "midi_rack")}
    profiles.update({name: ["--modulator", name] for name in MODULATORS})
    for name, options in profiles.items():
        directory = work / name.replace("_", " ")
        command = [sys.executable, sdk / "hex-device"]
        subprocess.run([*command, "new", directory, "--publisher", "hex.factory",
                        "--type-id", f"hex.pkg.profile.{name}", *options], check=True)
        subprocess.run([*command, "build", directory, *signing], check=True)
        collect(directory / "dist", kit / PROFILES, 1)

    files = sorted(kit.glob("*/*.hexdevice"))
    result = subprocess.run([sdk / CHECKER, "--probe-local-kit", work / "library", *files],
                            check=True, stdout=subprocess.PIPE, text=True)
    lines = result.stdout.splitlines()
    expected = sum(count for _, _, count in candidates) + len(profiles)
    if len(files) != expected or len(lines) != len(files):
        raise ValueError("incomplete kit inventory")
    inventory = kit / "Publisher fingerprints.txt"
    inventory.write_text("".join(
        f"{path.relative_to(kit)} · {line}\n"
        for path, line in zip(files, lines)
    ))
    archive = Path(shutil.make_archive(str(kit / SDK), "zip", work, SDK))
    with zipfile.ZipFile(archive) as zipped:
        if zipped.testzip() is not None:
            raise ValueError("invalid SDK archive")
    (kit / "SHA256SUMS").write_text("".join(
        f"{sha256_file(path)}  {path.relative_to(kit)}\n"
        for path in [*files, inventory, archive]
    ))
    return kit


def build(destination, key, openssl):
    if os.path.lexists(destination):
        raise FileExistsError(f"choose a new kit directory: {destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        kit = assemble(Path(temp).resolve(), key.resolve(strict=True), openssl)
        if os.path.lexists(destination):
            raise FileExistsError(f"kit destination appeared during build: {destination}")
        kit.rename(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--openssl", default=os.environ.get("OPENSSL", "openssl"))
    args = parser.parse_args()
    if sys.platform != "darwin" or platform.machine() != "arm64":
        parser.error("this comparison kit requires macOS arm64")
    os.environ["PYTHONDONTWRITEBYTECODE"] = "1"
    try:
        build(args.out, args.key, args.openssl)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    print(args.out)
