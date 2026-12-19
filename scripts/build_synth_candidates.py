"""Sign independent Sine, FM4, Operator, Wavetable, Classic Sampler, Multisample and subtractive voice comparisons for a local host."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

import build_device_package as builder
from build_utility_candidate import ROOT, compile_dsp

SOURCE = ROOT / "third_party/hex-device-abi-qual/fixtures/synths"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--check", type=Path, default=ROOT / "target/debug/examples/hex-device-check")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        library = work / "libsynths.a"
        compile_dsp(library, SOURCE / "dsp.rs")
        modules = []
        # Absolute ceilings. Mutable voices report the actual prepared release.
        for name, release_ms in (
            ("fm4", 120_000), ("subtractive", 10_000), ("sine", 50),
            ("operator", 600_000), ("wavetable", 10_000), ("sampler", 60_000),
            ("multisample", 10_000),
        ):
            analytic = name == "sine"
            prepare = not analytic
            wide = name in ("operator", "multisample", "wavetable")
            expressive = name not in ("sine", "operator", "fm4")
            capabilities = 2 | 8 | 16 | (1 << 24) | (1 << 26) | (1 << 28) | (1 << 33) | (1 << 32) | (1 << 31) | (1 << 16) | (0 if analytic else 4 | 128 | 1024)
            modulation = name == "fm4"
            if modulation:
                capabilities |= (1 << 29) | (1 << 30)
            clocked = name in ("operator", "wavetable")
            if clocked:
                capabilities |= 1 << 27
            pitch_timbre = name in ("fm4", "operator")
            if pitch_timbre:
                capabilities |= 1 << 25
            elif expressive:
                capabilities |= 1 << 6
            if prepare:
                capabilities |= (1 << 17) | (1 << 18)
            borrowed = name in ("wavetable", "sampler", "multisample")
            if borrowed:
                capabilities |= (1 << 8) | (1 << 19)
            if wide:
                capabilities |= 1 << 15
            resource_tail = name == "sampler"
            stateful = resource_tail or name == "wavetable"
            if stateful:
                capabilities |= 1 << 5
            if resource_tail:
                capabilities |= 1 << 21
            package = "hex.pkg.sampler.modes" if resource_tail else f"hex.pkg.{name}.full"
            patch = {"sine": 6, "operator": 9, "sampler": 9, "fm4": 9, "wavetable": 16}.get(name, 7)
            source = work / f"{name}.c"
            source.write_text(f'#define SOURCE_ID "hex.instrument.{name}"\n'
                              f'#define PACKAGE_ID "{package}"\n'
                              f'#define PACKAGE_PATCH {patch}\n'
                              f'#define MULTI {int(name == "multisample")}\n'
                              f'#define BORROWED {int(borrowed)}\n'
                              f'#define STATEFUL {int(stateful)}\n'
                              f'#define RESOURCE_TAIL {int(resource_tail)}\n'
                              f'#define WIDE {int(wide)}\n'
                              f'#define PREPARE {int(prepare)}\n'
                              f'#define MODULATION {int(modulation)}\n'
                              f'#define CLOCKED {int(clocked)}\n'
                              f'#define PITCH_TIMBRE {int(pitch_timbre)}\n'
                              f'#define EXPRESSIVE {int(expressive)}\n'
                              f'#define ANALYTIC {int(analytic)}\n'
                              f'#define TAIL_FRAMES {release_ms * 384}u\n' + (SOURCE / "device.c").read_text())
            archive = args.out / f"{name}.hexdevice"
            builder.build_package(
                c_source=source, static_library=library, type_id=package,
                display_name=name + (" modes candidate" if resource_tail else " candidate"), publisher_id="hex.factory",
                device_kind=2, capabilities=capabilities,
                version=(1, 0, patch), state_version=1, ui_version=1, ui_schema=None,
                notice_text="hex synth comparison build", auth_token="", reviewer_note="",
                out_archive=archive, out_receipt=args.out / f"{name}.json",
                signing_key=args.key, openssl=args.openssl,
            )
            if args.verify:
                root = work / name
                subprocess.run([args.check, archive, "--probe-local-build", root], check=True)
                module, = root.glob("generations/*/*/bin/device.*")
                modules.append(f"{name}={module}")
        if args.verify:
            env = dict(os.environ, HEX_SYNTH_MODULES="\n".join(modules))
            subprocess.run(["cargo", "test", "--locked", "-p", "hex-audio", "--features",
                            "allocation-probe", "--test", "synth_candidates", "--", "--ignored"],
                           cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    main()
