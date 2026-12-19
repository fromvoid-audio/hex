#!/usr/bin/env python3
"""Verify the two pinned external future-compatibility patches and provenance."""
import difflib
import hashlib
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
PATCHES = {
    "block": (
        "0.1.6",
        "0d8c1fef690941d3e7788d328517591fecc684c084084702d6ff1641e993699a",
        "enum Class { }",
        "#[repr(C)]\nstruct Class {\n    _private: [u8; 0],\n}",
    ),
    "proc-macro-error2": (
        "2.0.1",
        "11ec05c52be0a07b08061f7dd003e7d7092e0472bc731b4af7bb1ef876109802",
        "extern crate proc_macro;",
        "pub extern crate proc_macro;",
    ),
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def section(source, name):
    match = re.search(r"(?ms)^\[" + re.escape(name) + r"\]\s*\n(.*?)(?=^\[|\Z)", source)
    return match.group(1) if match else ""


def string_value(source, key):
    match = re.search(r'(?m)^\s*' + re.escape(key) + r'\s*=\s*"([^"\n]*)"', source)
    return match.group(1) if match else None


def require(condition: bool, message: str = "check failed") -> None:
    if not condition:
        raise ValueError(message)


def check():
    workspace = (ROOT / "Cargo.toml").read_text()
    lock = re.split(r"(?m)^\[\[package\]\]\s*\n", (ROOT / "Cargo.lock").read_text())
    require(
        string_value(section(workspace, "workspace.lints.rust"), "unsafe_code") == "forbid",
        'Cargo.toml must enforce unsafe_code = "forbid"',
    )
    for name, (version, checksum, old, new) in PATCHES.items():
        relative = f"third_party/{name}"
        vendor = ROOT / relative
        manifest = json.loads((vendor / "hex-provenance.json").read_text())
        require(
            manifest["package"] == name and manifest["version"] == version,
            f"manifest package/version mismatch for {name}",
        )
        require(manifest["archive_sha256"] == checksum, f"archive_sha256 mismatch for {name}")
        require(
            manifest["archive_url"] == f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            f"archive_url mismatch for {name}",
        )
        require(
            bool(re.search(
                r'(?m)^' + re.escape(name) + r'\s*=\s*\{\s*path\s*=\s*"'
                + re.escape(relative) + r'"\s*\}\s*$', section(workspace, "patch.crates-io"),
            )),
            f"Cargo.toml missing [patch.crates-io] entry for {name}",
        )
        excluded = re.search(r"(?s)exclude\s*=\s*(\[.*?\])", section(workspace, "workspace"))
        require(
            bool(excluded and relative in json.loads(excluded.group(1))),
            f"Cargo.toml workspace must exclude {relative}",
        )
        package = section((vendor / "Cargo.toml").read_text(), "package")
        require(
            string_value(package, "name") == name and string_value(package, "version") == version,
            f"{relative}/Cargo.toml package/version mismatch",
        )
        entries = [entry for entry in lock if string_value(entry, "name") == name]
        require(
            len(entries) == 1 and string_value(entries[0], "version") == version,
            f"Cargo.lock entry mismatch for {name}",
        )
        require(
            string_value(entries[0], "source") is None and string_value(entries[0], "checksum") is None,
            f"Cargo.lock entry for {name} must be path-patched",
        )
        require(set(manifest["patched_files"]) == {"src/lib.rs"}, f"unexpected patched_files for {name}")
        metadata = {"HEX-PATCHES.md", "hex-provenance.json", "hex-patches.diff"}
        # Finder metadata is ignored by Git and is not a dependency build input.
        # Keep symlinks and every other unexpected file visible to this check.
        actual = {
            path.relative_to(vendor).as_posix() for path in vendor.rglob("*")
            if path.is_symlink() or (path.is_file() and path.name != ".DS_Store")
        }
        require(
            actual == set(manifest["original_files"]) | metadata,
            f"unexpected files in {relative}: {sorted(actual - set(manifest['original_files']) - metadata)}",
        )
        for path, original in manifest["original_files"].items():
            require(
                sha((vendor / path).read_bytes()) == manifest["patched_files"].get(path, original),
                f"hash mismatch for {relative}/{path}",
            )
        patched = (vendor / "src/lib.rs").read_text()
        require(patched.count(new) == 1, f"expected single patch replacement in {relative}/src/lib.rs")
        # Explicit C is the previous implicit ABI, including macro-expanded callbacks.
        # Reverse this exact finite delta before checking the published archive hash.
        if name == "block":
            require(patched.count('extern "C" ') == 10, "expected 10 explicit extern \"C\" markers in block")
            require(
                not re.search(r'extern\s+(?:fn|\{)', patched),
                "implicit extern ABI remains in block/src/lib.rs",
            )
            original = patched.replace('extern "C" ', 'extern ')
        else:
            original = patched
        original = original.replace(new, old, 1)
        require(
            sha(original.encode()) == manifest["original_files"]["src/lib.rs"],
            f"reversed {relative}/src/lib.rs does not match original hash",
        )
        diff = "".join(difflib.unified_diff(
            original.splitlines(keepends=True), patched.splitlines(keepends=True),
            fromfile="a/src/lib.rs", tofile="b/src/lib.rs", n=0 if name == "block" else 3,
        ))
        require(
            (vendor / "hex-patches.diff").read_text() == diff,
            f"{relative}/hex-patches.diff does not match generated diff",
        )
    print("dependency patches passed: pinned baselines, exact opaque-marker/C-ABI/visibility deltas, excluded native dependencies")


if __name__ == "__main__":
    try:
        check()
    except (AssertionError, KeyError, ValueError, OSError) as error:
        raise SystemExit(f"dependency patch/provenance mismatch: {error}") from error
