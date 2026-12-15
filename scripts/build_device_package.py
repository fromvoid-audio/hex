#!/usr/bin/env python3
"""Reproducible local builder and verifier for `.hexdevice` native packages (#2997).

Compiles an independently authored C99 device source against the pinned Hex C ABI v1
header (`third_party/hex-device-abi-qual/include/hex_device_abi_v1.h`), emits a
deterministic `.hexdevice` archive (`HEXDEV01` format matching `hex-storage::device_packages`),
and writes a provenance/build receipt containing source, pinned SDK header, compiler,
target, and content SHA-256 hashes.

Supply an Ed25519 private key to sign a distribution manifest. Unsigned development/test
packages use an explicitly isolated `reviewed_development_test` provenance tier.
"""

from __future__ import annotations

import argparse
import functools
import hashlib
import json
import platform
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
PINNED_ABI_HEADER = REPO_ROOT / "third_party" / "hex-device-abi-qual" / "include" / "hex_device_abi_v1.h"
ARCHIVE_MAGIC = b"HEXDEV01"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def host_target() -> tuple[str, str]:
    sys_name = platform.system().lower()
    os_name = "macos" if sys_name == "darwin" else sys_name
    machine = platform.machine().lower()
    arch_map = {"arm64": "aarch64", "amd64": "x86_64"}
    return os_name, arch_map.get(machine, machine)


@functools.lru_cache(maxsize=16)
def compiler_identity(cc: str) -> str:
    out = subprocess.check_output([cc, "--version"], text=True, stderr=subprocess.STDOUT)
    return out.splitlines()[0].strip() if out else cc


def sign_manifest(manifest: dict[str, Any], key: Path, openssl: str) -> None:
    """Sign the canonical manifest with OpenSSL 3+, keeping the private key local."""
    public = subprocess.check_output(
        [openssl, "pkey", "-in", str(key), "-pubout", "-outform", "DER"]
    )
    # RFC 8410 SubjectPublicKeyInfo for Ed25519, followed by the raw public key.
    if len(public) != 44 or public[:12] != bytes.fromhex("302a300506032b6570032100"):
        raise ValueError("expected an Ed25519 private key")
    manifest["provenance"] = {
        "tier": "signed_distribution",
        "publisher_key_id": public[12:].hex(),
        "signature_hex": "",
    }
    message = b"HEXDEV01/Ed25519/v1\0" + json.dumps(
        manifest, sort_keys=True, ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    manifest["provenance"]["signature_hex"] = sign_bytes(message, key, openssl).hex()


def sign_bytes(message: bytes, key: Path, openssl: str) -> bytes:
    with tempfile.TemporaryDirectory() as td:
        path = Path(td) / "message"
        path.write_bytes(message)
        signature = subprocess.check_output(
            [openssl, "pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(path)]
        )
    if len(signature) != 64:
        raise ValueError("expected a 64-byte Ed25519 signature")
    return signature


PROFILE_FILES = {
    4: "hardware.json", 5: "hardware.json", 6: "rack.json", 7: "rack.json", 8: "modulator.json",
}


def compile_module(c_source: Path, rust_dsp: Path | None, static_library: Path | None,
                   cc: str, target_os: str, type_id: str, capabilities: int) -> tuple[str, bytes]:
    ext = "dylib" if target_os == "macos" else ("dll" if target_os == "windows" else "so")
    native_rel = f"bin/device.{ext}"

    with tempfile.TemporaryDirectory(prefix="hex-pkg-build-") as td:
        tmp_native = Path(td) / f"device.{ext}"
        objects = [str(static_library)] if static_library else []
        if rust_dsp is not None:
            obj = Path(td) / "dsp.o"
            subprocess.run([
                "rustc", "--edition=2024", "--crate-type=lib", "--emit=obj",
                "-C", "opt-level=3", "-C", "panic=abort", str(rust_dsp), "-o", str(obj),
            ], check=True)
            objects.append(str(obj))
        cmd = [
            cc,
            "-std=c99",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-shared",
            *([] if target_os == "windows" else ["-fPIC"]),
            "-I",
            str(PINNED_ABI_HEADER.parent),
            str(c_source),
            *objects,
            "-o",
            str(tmp_native),
            *([] if target_os == "windows" else ["-lm"]),
        ]
        if target_os == "windows":
            # Clang targeting the MSVC ABI. Export only negotiated entry points.
            cmd.extend(["-Wl,/Brepro", "-Wl,/export:hex_device_abi_v1_entry"])
            if capabilities & (1 << 20):
                cmd.append("-Wl,/export:hex_device_abi_v1_midi")
            if capabilities & ((1 << 14) | (1 << 17)):
                cmd.append("-Wl,/export:hex_device_abi_v1_prepare")
            if capabilities & (1 << 27):
                cmd.extend(["-Wl,/export:hex_device_abi_v1_check_clock",
                            "-Wl,/export:hex_device_abi_v1_instrument_clock"])
            if capabilities & (1 << 26):
                cmd.append("-Wl,/export:hex_device_abi_v1_tuning")
            if capabilities & (1 << 23):
                cmd.append("-Wl,/export:hex_device_abi_v1_audition")
            if capabilities & (1 << 22):
                cmd.append("-Wl,/export:hex_device_abi_v1_take_dynamics_meter")
            if capabilities & (1 << 13):
                cmd.append("-Wl,/export:hex_device_abi_v1_clock")
            if capabilities & (1 << 12):
                cmd.append("-Wl,/export:hex_device_abi_v1_finish_block")
            if capabilities & (1 << 11):  # HEX_CAP_PROCESS_HISTORY
                cmd.extend(["-Wl,/export:hex_device_abi_v1_copy_history", "-Wl,/export:hex_device_abi_v1_is_quiet"])
            if capabilities & (1 << 8):  # HEX_CAP_BORROWED_RESOURCES
                cmd.append("-Wl,/export:hex_device_abi_v1_resources_entry")
        if target_os == "macos":
            # ld otherwise embeds the random temporary output path in LC_ID_DYLIB.
            module_id = sha256_bytes(type_id.encode("utf-8"))
            cmd.append(f"-Wl,-install_name,@rpath/{module_id}.dylib")
        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"native build failed:\n{res.stderr}")
        return native_rel, tmp_native.read_bytes()


def build_package(
    *,
    c_source: Path,
    type_id: str,
    display_name: str,
    publisher_id: str,
    device_kind: int,
    capabilities: int,
    version: tuple[int, int, int],
    state_version: int,
    ui_version: int,
    ui_schema: dict[str, Any] | None,
    notice_text: str,
    auth_token: str,
    reviewer_note: str,
    out_archive: Path,
    out_receipt: Path,
    expected_sdk_header_sha256: str | None = None,
    rust_dsp: Path | None = None,
    static_library: Path | None = None,
    resources: Path | None = None,
    signing_key: Path | None = None,
    openssl: str = "openssl",
    cc: str = "clang",
    min_os_version: str = "14.0",
) -> dict[str, Any]:
    if not PINNED_ABI_HEADER.is_file():
        raise RuntimeError(f"pinned ABI header missing: {PINNED_ABI_HEADER}")
    actual_sdk_sha = sha256_file(PINNED_ABI_HEADER)
    if expected_sdk_header_sha256 and actual_sdk_sha != expected_sdk_header_sha256:
        raise ValueError(
            f"SDK ABI header mismatch: expected {expected_sdk_header_sha256}, got {actual_sdk_sha}"
        )
    if not c_source.is_file():
        raise FileNotFoundError(f"device source missing: {c_source}")

    target_os, target_arch = host_target()
    profile = device_kind in PROFILE_FILES
    if profile:
        if capabilities or rust_dsp or static_library or ui_schema is not None or resources:
            raise ValueError("device profiles accept settings only")
        native_rel = "host/device.json"
        with c_source.open("rb") as source:
            native_bytes = source.read(4097)
        if len(native_bytes) > 4096:
            raise ValueError("device profile exceeds 4096 bytes")
    else:
        native_rel, native_bytes = compile_module(
            c_source, rust_dsp, static_library, cc, target_os, type_id, capabilities
        )

    files: list[tuple[str, bytes]] = [(native_rel, native_bytes)]
    assets: list[str] = []
    ui_rel: str | None = None

    if ui_schema is not None:
        ui_rel = "ui/panel.json"
        ui_bytes = (json.dumps(ui_schema, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
        files.append((ui_rel, ui_bytes))

    if not profile:
        notice_rel = "notices/NOTICE.txt"
        files.append((notice_rel, notice_text.encode("utf-8")))
        assets.append(notice_rel)

    presets: list[str] = []
    if resources is not None:
        for folder, paths in (("assets", assets), ("presets", presets)):
            base = resources / folder
            if base.is_symlink():
                raise ValueError(f"linked resource directory: {folder}")
            for item in sorted(base.rglob("*")):
                if item.is_symlink() or not (item.is_dir() or item.is_file()):
                    raise ValueError(f"invalid resource: {item}")
                if item.is_file():
                    if item.stat().st_size > 16 * 1024 * 1024 or len(files) >= 128:
                        raise ValueError("device resource limit exceeded")
                    rel = item.relative_to(resources).as_posix()
                    files.append((rel, item.read_bytes()))
                    paths.append(rel)
                    if sum(len(data) for _, data in files) > 32 * 1024 * 1024:
                        raise ValueError("device archive limit exceeded")

    # Sort deterministically by path for reproducible archives.
    files.sort(key=lambda item: item[0])
    content_digests = {rel: sha256_bytes(data) for rel, data in files}
    auth_sha = sha256_bytes(auth_token.encode("utf-8"))

    manifest = {
        "schema_version": 1,
        "publisher_id": publisher_id,
        "type_id": type_id,
        "display_name": display_name,
        "package_major": version[0],
        "package_minor": version[1],
        "package_patch": version[2],
        "state_version": state_version,
        "abi_version": 1,
        "ui_version": ui_version,
        "device_kind": device_kind,
        "capabilities": capabilities,
        "target_os": target_os,
        "target_arch": target_arch,
        "min_os_version": min_os_version,
        "native_module_path": native_rel,
        "ui_schema_path": ui_rel,
        "presets": presets,
        "assets": assets,
        "native_dependencies": [],
        "content_digests": content_digests,
        "provenance": {
            "tier": "reviewed_development_test",
            "authorization_sha256": auth_sha,
            "reviewer_note": reviewer_note,
        },
    }

    if signing_key is not None:
        sign_manifest(manifest, signing_key, openssl)

    entries = [
        {
            "path": rel,
            "kind": "regular_file",
            "compression": "stored",
            "compressed_bytes": len(data),
            "expanded_bytes": len(data),
        }
        for rel, data in files
    ]

    header_json = json.dumps(
        {"manifest": manifest, "entries": entries},
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")

    archive_bytes = bytearray()
    archive_bytes.extend(ARCHIVE_MAGIC)
    archive_bytes.extend(struct.pack("<I", len(header_json)))
    archive_bytes.extend(header_json)
    for _, data in files:
        archive_bytes.extend(data)

    out_archive.parent.mkdir(parents=True, exist_ok=True)
    out_archive.write_bytes(archive_bytes)

    receipt = {
        "receipt_version": 1,
        "type_id": type_id,
        "publisher_id": publisher_id,
        "package_version": f"{version[0]}.{version[1]}.{version[2]}",
        "state_version": state_version,
        "abi_version": 1,
        "ui_version": ui_version,
        "target_os": target_os,
        "target_arch": target_arch,
        "compiler": None if profile else compiler_identity(cc),
        "source_path": str(c_source),
        "source_sha256": content_digests[native_rel] if profile else sha256_file(c_source),
        "sdk_abi_header": str(PINNED_ABI_HEADER.relative_to(REPO_ROOT)),
        "sdk_abi_header_sha256": actual_sdk_sha,
        "archive_path": str(out_archive),
        "archive_sha256": sha256_bytes(bytes(archive_bytes)),
        "content_digests": content_digests,
        "provenance_tier": manifest["provenance"]["tier"],
        **{k: v for k, v in manifest["provenance"].items() if k in ("publisher_key_id", "authorization_sha256")},
    }
    if rust_dsp is not None:
        receipt["rust_dsp_sha256"] = sha256_file(rust_dsp)
    if static_library:
        receipt["static_library_sha256"] = sha256_file(static_library)
    out_receipt.parent.mkdir(parents=True, exist_ok=True)
    out_receipt.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return receipt


def parse_version(raw: str) -> tuple[int, int, int]:
    parts = raw.split(".")
    if len(parts) != 3:
        raise argparse.ArgumentTypeError("version must be MAJOR.MINOR.PATCH")
    return int(parts[0]), int(parts[1]), int(parts[2])


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build a reproducible .hexdevice native package.")
    parser.add_argument("--signing-key", type=Path)
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--type-id", required=True)
    parser.add_argument("--display-name", required=True)
    parser.add_argument("--publisher-id", default="hex.factory")
    parser.add_argument("--device-kind", type=int, required=True, choices=[1, 2, 3])
    parser.add_argument("--capabilities", type=int, required=True)
    parser.add_argument("--version", type=parse_version, default=(1, 0, 0))
    parser.add_argument("--state-version", type=int, default=1)
    parser.add_argument("--ui-version", type=int, default=1)
    parser.add_argument("--ui-schema-json", type=Path, default=None)
    parser.add_argument("--notice", default="Hex original native device fixture.")
    parser.add_argument("--auth-token", default="reviewed-test-fixture-token-v1")
    parser.add_argument("--reviewer-note", default="local reproducible dev/test package build")
    parser.add_argument("--expected-sdk-sha256", default=None)
    parser.add_argument("--out-archive", required=True, type=Path)
    parser.add_argument("--out-receipt", required=True, type=Path)
    args = parser.parse_args(argv)

    ui_schema = json.loads(args.ui_schema_json.read_text(encoding="utf-8")) if args.ui_schema_json else None
    try:
        receipt = build_package(
            signing_key=args.signing_key,
            openssl=args.openssl,
            c_source=args.source,
            type_id=args.type_id,
            display_name=args.display_name,
            publisher_id=args.publisher_id,
            device_kind=args.device_kind,
            capabilities=args.capabilities,
            version=args.version,
            state_version=args.state_version,
            ui_version=args.ui_version,
            ui_schema=ui_schema,
            notice_text=args.notice,
            auth_token=args.auth_token,
            reviewer_note=args.reviewer_note,
            out_archive=args.out_archive,
            out_receipt=args.out_receipt,
            expected_sdk_header_sha256=args.expected_sdk_sha256,
        )
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(receipt, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
