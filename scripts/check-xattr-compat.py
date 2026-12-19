#!/usr/bin/env python3
"""Verify the external xattr patch and compile its real public API regression.

Requires the requested Rust target to be installed. Native runs execute the
filesystem regression; cross runs compile it without claiming runtime evidence.
Use `cargo +1.94.0` through RUSTUP_TOOLCHAIN=1.94.0 for the cloud toolchain.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import re

ROOT = Path(__file__).resolve().parents[1]
VENDOR = ROOT / "third_party/xattr"
ARCHIVE_SHA256 = "6d1526bbe5aaeb5eb06885f4d987bcdfa5e23187055de9b83fe00156a821fabc"


def require(condition: bool, message: str = "xattr provenance check failed") -> None:
    if not condition:
        raise SystemExit(message)


def verify():
    provenance = json.loads((VENDOR / "hex-provenance.json").read_text())
    require(
        (provenance["package"], provenance["version"], provenance["archive_sha256"]) == (
            "xattr", "0.2.3", ARCHIVE_SHA256),
        "xattr package/version/archive_sha256 mismatch",
    )
    require(
        set(provenance["patched_files"]) == {"src/sys/mod.rs", "src/sys/linux_macos/macos.rs"},
        f"unexpected xattr patched_files: {provenance['patched_files']}",
    )
    expected = provenance["original_files"] | provenance["patched_files"]
    # Finder metadata is ignored by Git and is not a dependency build input.
    # Keep symlinks and every other unexpected file visible to this check.
    extras = {
        p.relative_to(VENDOR).as_posix()
        for p in VENDOR.rglob("*")
        if "target" not in p.relative_to(VENDOR).parts
        and (p.is_symlink() or (p.is_file() and p.name != ".DS_Store"))
    } - set(expected)
    require(
        extras == {"hex-provenance.json", "hex-patches.diff", "HEX-PATCHES.md"},
        f"unexpected files in third_party/xattr: {sorted(extras)}",
    )
    for name, digest in expected.items():
        path = VENDOR / name
        require(
            not path.is_symlink() and path.is_file(),
            f"xattr tracked file must be a regular non-symlink file: {name}",
        )
        require(
            hashlib.sha256(path.read_bytes()).hexdigest() == digest,
            f"xattr file hash mismatch: {name}",
        )
    verify_cumulative_patch(provenance)
    workspace = (ROOT / "Cargo.toml").read_text()
    require(
        bool(re.search(r'(?m)^exclude = \[.*"third_party/xattr".*\]$', workspace)),
        "third_party/xattr must be excluded from Cargo.toml workspace",
    )
    require(
        bool(re.search(r'(?m)^xattr = \{ path = "third_party/xattr" \}$', workspace)),
        "Cargo.toml must patch xattr to third_party/xattr",
    )
    require(
        '[workspace.lints.rust]\nunsafe_code = "forbid"' in workspace,
        'Cargo.toml must enforce [workspace.lints.rust] unsafe_code = "forbid"',
    )
    packages = re.split(r"(?m)^\[\[package\]\]\s*\n", (ROOT / "Cargo.lock").read_text())
    xattr = [p.strip() for p in packages if re.search(r'(?m)^name = "xattr"$', p)]
    require(
        xattr == ['name = "xattr"\nversion = "0.2.3"\ndependencies = [\n "libc",\n]'],
        f"unexpected xattr entry in Cargo.lock: {xattr}",
    )
    print("xattr provenance and dependency boundary passed", flush=True)


def verify_cumulative_patch(provenance: dict):
    """Reverse-apply hex-patches.diff onto private copies and check original_files hashes."""
    patched = list(provenance["patched_files"])
    originals = provenance["original_files"]
    with tempfile.TemporaryDirectory(prefix="hex-xattr-patch-") as directory:
        restored = Path(directory)
        for name in patched:
            relative = Path(name)
            require(
                not relative.is_absolute() and ".." not in relative.parts,
                f"unsafe xattr patched path: {name}",
            )
            destination = restored / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(VENDOR / relative, destination)
        result = subprocess.run(
            ["git", "-c", "core.autocrlf=false", "apply", "--reverse", "--unidiff-zero",
             str((VENDOR / "hex-patches.diff").resolve())],
            cwd=restored,
            capture_output=True,
            text=True,
            timeout=30,
        )
        require(
            result.returncode == 0,
            f"xattr patch reverse-apply failed: {result.stderr.strip()}",
        )
        for name in patched:
            path = restored / name
            require(not path.is_symlink() and path.is_file(), f"invalid restored path: {name}")
            require(
                hashlib.sha256(path.read_bytes()).hexdigest() == originals[name],
                f"xattr patch does not restore original {name}",
            )
        actual = {
            path.relative_to(restored).as_posix()
            for path in restored.rglob("*")
            if path.is_file() or path.is_symlink()
        }
        require(
            actual == set(patched),
            f"unexpected files after reverse-apply: {sorted(actual ^ set(patched))}",
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", help="installed target; defaults to rustc host")
    parser.add_argument(
        "--provenance-only",
        action="store_true",
        help="verify xattr provenance and dependency boundaries without compiling",
    )
    args = parser.parse_args()
    verify()
    if args.provenance_only:
        return
    host = next(line.split(": ", 1)[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host: "))
    target = args.target or host
    if "linux" not in target and "apple-darwin" not in target:
        parser.error("regression supports Linux and macOS targets")
    # Apply the warning regression to xattr itself, beyond dependency cap-lints.
    command = ["cargo", "rustc", "--locked", "-p", "xattr", "--lib", "--target", target,
               "--message-format=json", "--", "-D", "deprecated"]
    result = subprocess.run(command, cwd=ROOT, text=True, stdout=subprocess.PIPE, check=True)
    artifacts = {}
    for line in result.stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact":
            for filename in message["filenames"]:
                if filename.endswith(".rlib"):
                    artifacts[message["target"]["name"]] = Path(filename)
    with tempfile.TemporaryDirectory(prefix="hex-xattr-regression-") as tmp:
        binary = Path(tmp) / "missing-attribute"
        command = ["rustc", "--edition=2024", "--test", "--target", target,
                   str(ROOT / "scripts/tests/xattr_missing_attribute.rs"),
                   "--extern", f"xattr={artifacts['xattr']}",
                   "-L", f"dependency={artifacts['libc'].parent}", "-o", str(binary)]
        if target != host:
            command += ["--emit=metadata"]
        subprocess.run(command, cwd=ROOT, check=True)
        if target == host:
            subprocess.run([str(binary)], check=True)
        else:
            print(f"public API regression compiled for {target}; cross run, no execution")


if __name__ == "__main__":
    main()
