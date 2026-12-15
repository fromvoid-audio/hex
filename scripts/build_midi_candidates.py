"""Build and compare the eight standalone stock MIDI processors."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

import build_device_package as builder
from build_utility_candidate import ROOT, compile_dsp

SOURCE = ROOT / "third_party/hex-device-abi-qual/fixtures/midi"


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
        library = work / "libmidi.a"
        compile_dsp(library, SOURCE / "dsp.rs")
        modules = []
        for name in ("pitch", "chord", "velocity", "scale", "random", "cc_control",
                     "note_length", "arpeggiator"):
            package = f"hex.pkg.midi.{name}"
            source = work / f"{name}.c"
            source.write_text(f'#define SOURCE_ID "hex.midi.{name}"\n'
                              f'#define TYPE_ID "{package}"\n' + (SOURCE / "device.c").read_text())
            archive = args.out / f"{name}.hexdevice"
            builder.build_package(
                c_source=source, static_library=library, type_id=package,
                display_name=name.replace("_", " ") + " candidate", publisher_id="hex.factory",
                device_kind=3, capabilities=1049628,
                version=(1, 0, 0), state_version=1, ui_version=1, ui_schema=None,
                notice_text="hex MIDI comparison build", auth_token="", reviewer_note="",
                out_archive=archive, out_receipt=args.out / f"{name}.json",
                signing_key=args.key, openssl=args.openssl,
            )
            if args.verify:
                root = work / name
                subprocess.run([args.check, archive, "--probe-local-build", root], check=True)
                module, = root.glob("generations/*/*/bin/device.*")
                modules.append(f"{name}={module}")
        if args.verify:
            env = dict(os.environ, HEX_MIDI_MODULES="\n".join(modules))
            subprocess.run(["cargo", "test", "--locked", "-p", "hex-audio", "--features",
                            "allocation-probe", "--test", "midi_candidates", "--", "--ignored"],
                           cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    main()
