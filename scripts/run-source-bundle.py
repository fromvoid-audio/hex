"""Build a checkout's optimized desktop and run it inside a disposable macOS bundle."""
from __future__ import annotations

import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

from hex_ci.delivery_staging import stage_app_icon

ROOT = Path(__file__).resolve().parents[1]
EXECUTABLE = "hex-desktop"


def build_executable() -> Path:
    result = subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", EXECUTABLE, "--bin", EXECUTABLE,
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True,
    )
    artifacts = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
    binaries = [Path(event["executable"]) for event in artifacts
                if event.get("reason") == "compiler-artifact" and event.get("executable")
                and event["target"]["name"] == EXECUTABLE
                and event["profile"]["opt_level"] == "3"]
    if len(binaries) != 1 or not binaries[0].is_absolute():
        raise ValueError("could not identify the optimized hex desktop from cargo output")
    return binaries[0]


def run(args: list[str]) -> int:
    binary = build_executable()
    # A fresh private directory keeps independent invocations from replacing
    # either the running executable or the separately installed hex.app.
    scratch = "/private/tmp" if sys.platform == "darwin" else None
    with tempfile.TemporaryDirectory(prefix="hex-source-launch-", dir=scratch) as temporary:
        contents = Path(temporary) / "hex.app" / "Contents"
        resources = contents / "Resources"
        executable = contents / "MacOS" / EXECUTABLE
        executable.parent.mkdir(parents=True)
        resources.mkdir()
        shutil.copy2(binary, executable)
        info = {
            "CFBundleExecutable": EXECUTABLE,
            "CFBundleIdentifier": "org.portalsurfer.hex.source",
            "CFBundleName": "hex",
            "CFBundleDisplayName": "hex",
            "CFBundlePackageType": "APPL",
            "CFBundleIconFile": stage_app_icon(ROOT, resources),
            "NSHighResolutionCapable": True,
            "NSMicrophoneUsageDescription": "hex uses audio input to record audio into your project.",
        }
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        with subprocess.Popen([str(executable), *args], cwd=ROOT) as child:
            while True:
                try:
                    return child.wait()
                except KeyboardInterrupt:
                    # The foreground group also received SIGINT. Keep the
                    # bundle until the desktop actually leaves that group.
                    continue


if __name__ == "__main__":
    try:
        code = run(sys.argv[1:])
    except subprocess.CalledProcessError as error:
        code = error.returncode
    except (OSError, ValueError) as error:
        print(f"hex launch failed: {error}", file=sys.stderr)
        code = 1
    except KeyboardInterrupt:
        code = -2
    sys.exit(code if code >= 0 else 128 - code)
