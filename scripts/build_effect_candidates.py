"""Bundle shipping audio processors as standalone signed comparison devices."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

import build_device_package as builder
from build_utility_candidate import ROOT, compile_dsp

SOURCE = ROOT / "third_party/hex-device-abi-qual/fixtures/effects"
# None means the module reports latency during control-side preparation.
EFFECTS = {
    "compressor": None, "gate": None, "limiter": None, "declick": None,
    "eq": 0, "saturator": 11, "filter": 0,
    "clipper": 11, "transient-shaper": 0, "auto-pan": 0, "chorus": 0,
    "phaser_flanger": 0, "reverb": 0, "overdrive": 11, "delay": 0,
    "rattle": 11, "redux": 0, "erosion": 0, "shifter": 0, "multiband_dynamics": 0,
    "filter_delay": 0, "kiln": 0,
}


def build(name, library, work, args):
    latency = EFFECTS[name]
    meter = name in {"compressor", "gate", "limiter"}
    keyed = name in {"compressor", "gate"}
    prepare = latency is None
    audition = name == "eq"
    wide = name == "eq"
    clock = name in {"auto-pan", "delay", "eq", "filter", "shifter"}
    # Package keys stay stable when a device's display name changes.
    display_name = {"redux": "crush", "erosion": "fray"}.get(name, name.replace("_", " "))
    package = f"hex.pkg.{name}.full"
    source = work / f"{name}.c"
    source.write_text(f'#define SOURCE_ID "hex.{name}"\n#define PACKAGE_ID "{package}"\n'
                      f'#define NODE_STATE {int(name == "eq")}\n#define AUDITION {int(audition)}\n#define METER {int(meter)}\n#define USE_CLOCK {int(clock)}\n#define WIDE {int(wide)}\n#define PREPARE {int(prepare)}\n#define KEYED {int(keyed)}\n#define LATENCY {latency or 0}\n' + (SOURCE / "device.c").read_text())
    archive = args.out / f"{name}.hexdevice"
    capabilities = 1 | 4 | 1024 | 2048 | 4096
    if prepare:
        capabilities |= 1 << 14
    elif latency == 0:
        capabilities |= 1 << 4
    if name == "eq":
        capabilities |= 1 << 5
    if wide:
        capabilities |= 1 << 15
    if keyed:
        capabilities |= 1 << 9
    if audition:
        capabilities |= 1 << 23
    if meter:
        capabilities |= 1 << 22
    if clock:
        capabilities |= 1 << 13
    builder.build_package(
        c_source=source, static_library=library, type_id=package,
        display_name=display_name + " candidate", publisher_id="hex.factory",
        device_kind=1, capabilities=capabilities,
        version=(1, 0, int(name == "eq")), state_version=1, ui_version=1, ui_schema=None,
        notice_text="hex effect comparison build", auth_token="", reviewer_note="",
        out_archive=archive, out_receipt=args.out / f"{name}.json",
        signing_key=args.key, openssl=args.openssl,
    )
    if args.verify:
        root = work / name
        subprocess.run([args.check, archive, "--probe-local-build", root], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--effect", action="append", choices=EFFECTS)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--check", type=Path, default=ROOT / "target/debug/examples/hex-device-check")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        library = work / "libeffects.a"
        compile_dsp(library, SOURCE / "dsp.rs")
        names = list(dict.fromkeys(args.effect or EFFECTS))
        for name in names:
            build(name, library, work, args)
        if args.verify:
            modules = []
            for name in names:
                module, = (work / name).glob("generations/*/*/bin/device.*")
                modules.append(f"{name}={module}")
            env = dict(os.environ, HEX_EFFECT_MODULES="\n".join(modules))
            subprocess.run(["cargo", "test", "--locked", "-p", "hex-audio", "--features",
                            "allocation-probe", "--test", "effect_candidates", "--", "--ignored"],
                           cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    main()
