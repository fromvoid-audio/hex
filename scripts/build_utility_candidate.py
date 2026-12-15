"""Build the separate Utility candidate with shipping DSP for native comparison."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

import build_device_package as builder

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "third_party/hex-device-abi-qual/fixtures/utility"


def compile_dsp(library, source):
    # Resolve exact artifacts from this Cargo invocation, never a stale glob.
    result = subprocess.run(
        ["cargo", "build", "--locked", "--release", "-p", "hex-devices", "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    libs = {}
    for line in result.stdout.splitlines():
        item = json.loads(line)
        if item["reason"] == "compiler-artifact":
            for name in item["filenames"]:
                if name.endswith(".rlib"):
                    libs[item["target"]["name"]] = Path(name)
    args = ["rustc", "--edition=2024", "--crate-type=staticlib", "-Dwarnings", "-O",
            "-Cpanic=abort", "-L", f"dependency={libs['hex_lattice'].parent}"]
    for name in ("hex_devices", "hex_lattice", "hex_lattice_contract"):
        args.extend(["--extern", f"{name}={libs[name]}"])
    subprocess.run([*args, source, "-o", library], check=True, cwd=ROOT)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--verify", action="store_true", help="execute only this locally built candidate in a fresh test library")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        library = Path(temp) / "libutility.a"
        compile_dsp(library, SOURCE / "dsp.rs")
        builder.build_package(
            c_source=SOURCE / "device.c", static_library=library,
            type_id="hex.pkg.utility.full", display_name="utility candidate",
            publisher_id="hex.factory", device_kind=1, capabilities=1 | 4 | 16 | 1024 | 2048,
            version=(1, 0, 0), state_version=1, ui_version=1,
            ui_schema=json.loads((SOURCE / "panel.json").read_text()),
            notice_text="hex utility comparison build", auth_token="", reviewer_note="",
            out_archive=args.out / "utility.hexdevice", out_receipt=args.out / "receipt.json",
            signing_key=args.key, openssl=args.openssl,
        )

        if args.verify:
            root = Path(temp) / "library"
            archive = (args.out / "utility.hexdevice").resolve()
            subprocess.run(["cargo", "run", "--locked", "-p", "hex-session", "--example",
                            "hex-device-check", "--", archive, "--probe-local-build", root],
                           cwd=ROOT, check=True)
            module, = root.glob("generations/*/*/bin/device.*")
            env = dict(os.environ, HEX_UTILITY_MODULE=str(module), HEX_UTILITY_TEST_DIR=temp)
            subprocess.run(["cargo", "test", "--locked", "-p", "hex-audio", "--features",
                            "allocation-probe", "--test", "utility_candidate", "--", "--ignored"],
                           cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    main()
