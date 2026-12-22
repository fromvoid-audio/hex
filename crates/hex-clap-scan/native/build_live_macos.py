"""Build the single-use macOS arm64 CLAP helper using Hex's pinned CLAP headers."""
import argparse
from pathlib import Path
import platform
import subprocess
import tempfile

from build_macos import PIN, NATIVE, query


def build(sdk: Path, output: Path) -> None:
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise SystemExit("live clap requires macos arm64")
    if query(["git", "rev-parse", "HEAD"], sdk) != PIN or query(
        ["git", "status", "--porcelain", "--", "include", "LICENSE"], sdk
    ):
        raise SystemExit("expected clean pinned clap headers")
    if (sdk / "LICENSE").read_bytes() != (NATIVE / "CLAP-LICENSE.txt").read_bytes():
        raise SystemExit("clap license differs")
    output.mkdir(parents=True, exist_ok=True)
    # A running source launch may still have the prior helper mapped.
    with tempfile.TemporaryDirectory(dir=output) as scratch:
        binary = Path(scratch) / "hex-clap-live"
        subprocess.run(
            ["xcrun", "clang++", "-std=c++17", "-O2", "-Wall", "-Wextra", "-Werror",
             "-arch", "arm64", "-DHEX_CLAP_LIVE", "-I", sdk / "include",
             "-x", "objective-c++", "-fobjc-arc", "-framework", "AppKit",
             NATIVE / "persistent_helper.cpp", "-pthread", "-o", binary],
            check=True, timeout=90,
        )
        binary.replace(output / binary.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.sdk.resolve(strict=True), args.output)
