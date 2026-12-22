"""Build the single-use macOS arm64 CLAP helper using Hex's pinned CLAP headers."""
import argparse
from pathlib import Path
import platform
import subprocess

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
    subprocess.run(
        ["xcrun", "clang++", "-std=c++17", "-O2", "-Wall", "-Wextra", "-Werror",
         "-arch", "arm64", "-DHEX_CLAP_LIVE", "-I", sdk / "include",
         NATIVE / "persistent_helper.cpp", "-pthread", "-o", output / "hex-clap-live"],
        check=True, timeout=90,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.sdk.resolve(strict=True), args.output)
