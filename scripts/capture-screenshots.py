#!/usr/bin/env python3
"""Automated release screenshot capture for hex via offscreen Metal GPU rendering.

Launches the compiled `hex-desktop` binary in isolated `--screenshot-showcase`
mode (no user preferences, recovery journal, physical audio hardware, or macOS
Screen Recording permission), encodes the captured Retina RGBA8 frame to PNG,
validates dimensions and interior pixel variance, and atomically updates the
committed screenshot file.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import zlib

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BINARY = ROOT / "target" / "release" / "hex-desktop"
DEFAULT_OUTPUT_DIR = ROOT / "docs" / "screenshots"
VALID_VIEWS = ("arrangement", "console")
DEFAULT_VIEWS = ("arrangement",)
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
MIN_PNG_BYTES = 16 * 1024
MIN_PNG_WIDTH = 800
MIN_PNG_HEIGHT = 500
MIN_DISTINCT_COLORS = 16
RETINA_PIXELS_PER_METER = 5669  # 144 dpi: two pixels per point.

# Manual device pictures: a 1500 x 640 window whose device strip holds one card.
DEVICE_REFERENCE = re.compile(r"\]\(devices/([a-z0-9][a-z0-9._-]*)\.png\)")
DEVICE_WINDOW = (1500, 640)
DEVICE_CARD_LEFT = 94
DEVICE_CARD_TOP = 826
DEVICE_CARD_BOTTOM = 1222
DEVICE_PANEL_LEFT = 142
DEVICE_CAPTURE_JOBS = 4


class Refusal(ValueError):
    """Raised when screenshot capture or verification cannot safely proceed."""


def parse_views(raw: str) -> list[str]:
    views = [item.strip() for item in raw.split(",") if item.strip()]
    if not views:
        raise Refusal("at least one screenshot view must be specified")
    seen: set[str] = set()
    ordered: list[str] = []
    for view in views:
        if view not in VALID_VIEWS:
            raise Refusal(
                f"unknown view '{view}' (expected one of: {', '.join(VALID_VIEWS)})"
            )
        if view in seen:
            raise Refusal(f"duplicate view '{view}'")
        seen.add(view)
        ordered.append(view)
    return ordered


def _png_chunk(chunk_type: bytes, payload: bytes) -> bytes:
    crc = zlib.crc32(chunk_type)
    crc = zlib.crc32(payload, crc) & 0xFFFFFFFF
    return struct.pack(">I", len(payload)) + chunk_type + payload + struct.pack(">I", crc)


def encode_rgba_to_png(width: int, height: int, rgba: bytes) -> bytes:
    """Encode tightly packed RGBA8 pixels into a standard PNG image."""
    expected = width * height * 4
    if width <= 0 or height <= 0:
        raise Refusal(f"invalid RGBA dimensions: {width}x{height}")
    if len(rgba) != expected:
        raise Refusal(f"RGBA byte count mismatch: got {len(rgba)}, expected {expected}")

    row_bytes = width * 4
    scanlines = bytearray((row_bytes + 1) * height)
    dst = 0
    for y in range(height):
        scanlines[dst] = 0  # Filter type None
        dst += 1
        src = y * row_bytes
        scanlines[dst : dst + row_bytes] = rgba[src : src + row_bytes]
        dst += row_bytes

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    compressed = zlib.compress(bytes(scanlines), level=6)
    return (
        PNG_MAGIC
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"pHYs", struct.pack(">IIB", RETINA_PIXELS_PER_METER, RETINA_PIXELS_PER_METER, 1))
        + _png_chunk(b"IDAT", compressed)
        + _png_chunk(b"IEND", b"")
    )


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def _unfilter_row(filter_type: int, raw: bytes, prev: bytearray, bpp: int) -> bytearray:
    out = bytearray(len(raw))
    if filter_type == 0:
        out[:] = raw
    elif filter_type == 1:
        for i, v in enumerate(raw):
            left = out[i - bpp] if i >= bpp else 0
            out[i] = (v + left) & 0xFF
    elif filter_type == 2:
        for i, v in enumerate(raw):
            out[i] = (v + prev[i]) & 0xFF
    elif filter_type == 3:
        for i, v in enumerate(raw):
            left = out[i - bpp] if i >= bpp else 0
            out[i] = (v + ((left + prev[i]) >> 1)) & 0xFF
    elif filter_type == 4:
        for i, v in enumerate(raw):
            left = out[i - bpp] if i >= bpp else 0
            up = prev[i]
            up_left = prev[i - bpp] if i >= bpp else 0
            out[i] = (v + _paeth(left, up, up_left)) & 0xFF
    else:
        raise Refusal(f"unsupported PNG scanline filter type: {filter_type}")
    return out


def _count_distinct_interior_colors(
    data: bytes, width: int, height: int, bit_depth: int, color_type: int
) -> int:
    if bit_depth != 8 or color_type not in (2, 6):
        return MIN_DISTINCT_COLORS
    bpp = 4 if color_type == 6 else 3
    idats = bytearray()
    pos = 8
    while pos + 12 <= len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        ctype = data[pos + 4 : pos + 8]
        end = pos + 8 + length
        if end + 4 > len(data):
            raise Refusal("truncated PNG chunk stream")
        if ctype == b"IDAT":
            idats.extend(data[pos + 8 : end])
        pos = end + 4
    try:
        raw = zlib.decompress(idats)
    except zlib.error as error:
        raise Refusal(f"corrupt PNG IDAT stream: {error}") from error
    stride = 1 + width * bpp
    if len(raw) < stride * height:
        raise Refusal("truncated PNG pixel data")

    prev = bytearray(width * bpp)
    colors: set[tuple[int, int, int]] = set()
    margin_x = max(1, width // 12)
    margin_y = max(1, height // 12)
    step_x = max(1, (width - 2 * margin_x) // 80)
    step_y = max(1, (height - 2 * margin_y) // 48)
    for y in range(height):
        offset = y * stride
        cur = _unfilter_row(raw[offset], raw[offset + 1 : offset + stride], prev, bpp)
        prev = cur
        if y < margin_y or y >= height - margin_y or (y - margin_y) % step_y != 0:
            continue
        for x in range(margin_x, width - margin_x, step_x):
            p = x * bpp
            colors.add((cur[p], cur[p + 1], cur[p + 2]))
            if len(colors) >= MIN_DISTINCT_COLORS:
                return len(colors)
    return len(colors)


def validate_png(
    path: Path,
    *,
    min_width: int = MIN_PNG_WIDTH,
    min_height: int = MIN_PNG_HEIGHT,
    min_bytes: int = MIN_PNG_BYTES,
    min_colors: int = MIN_DISTINCT_COLORS,
) -> tuple[int, int]:
    """Validate PNG structure, dimensions, and non-blank rendered pixel content."""
    if path.is_symlink():
        raise Refusal(f"screenshot must be a regular file, not a symlink: {path}")
    if not path.is_file():
        raise Refusal(f"screenshot file missing: {path}")
    data = path.read_bytes()
    if len(data) < min_bytes:
        raise Refusal(
            f"screenshot looks blank or truncated ({len(data)} bytes < {min_bytes}): {path}"
        )
    if not data.startswith(PNG_MAGIC):
        raise Refusal(f"invalid PNG signature: {path}")
    if len(data) < 33 or data[12:16] != b"IHDR":
        raise Refusal(f"missing PNG IHDR header: {path}")
    width, height, bit_depth, color_type = struct.unpack(">IIBB", data[16:26])
    if width < min_width or height < min_height:
        raise Refusal(
            f"screenshot dimensions {width}x{height} below minimum {min_width}x{min_height}: {path}"
        )
    if b"IEND" not in data[-32:]:
        raise Refusal(f"missing PNG IEND trailer: {path}")
    distinct = _count_distinct_interior_colors(data, width, height, bit_depth, color_type)
    if distinct < min_colors:
        raise Refusal(
            f"screenshot appears blank or single-color ({distinct} distinct interior colors < {min_colors}): {path}"
        )
    return width, height


def capture_frame(
    binary: Path,
    view: str,
    *,
    width: int,
    height: int,
    timeout: int,
    device: str | None = None,
) -> tuple[int, int, bytes]:
    """Render one offscreen frame and return its pixel size and RGBA bytes."""
    if not binary.is_file():
        raise Refusal(
            f"hex-desktop binary not found: {binary} "
            "(build it first with `cargo build --release --locked -p hex-desktop --bin hex-desktop`)"
        )
    subject = device or view
    with tempfile.TemporaryDirectory(prefix="hex-screenshot-") as tmp:
        stage = Path(tmp).resolve()
        output_rgba = stage / "frame.rgba"
        meta_file = stage / "meta.json"
        cmd = [
            str(binary),
            "--screenshot-showcase",
            "--work-dir",
            str(stage / "work"),
            "--output-rgba",
            str(output_rgba),
            "--meta-file",
            str(meta_file),
            "--view",
            view,
            "--width",
            str(width),
            "--height",
            str(height),
            "--timeout",
            str(timeout),
        ]
        if device is not None:
            cmd += ["--device", device]
        try:
            result = subprocess.run(
                cmd,
                capture_output=True,
                text=True,
                timeout=timeout + 10,
                check=False,
            )
        except subprocess.TimeoutExpired as error:
            raise Refusal(f"timed out capturing showcase '{subject}' after {timeout}s") from error

        if result.returncode != 0:
            detail = (result.stderr or result.stdout).strip()
            raise Refusal(
                f"hex-desktop screenshot capture of '{subject}' failed "
                f"(code {result.returncode}): {detail}"
            )

        if not meta_file.is_file() or not output_rgba.is_file():
            raise Refusal(
                f"hex-desktop exited cleanly but omitted RGBA/metadata output for '{subject}'"
            )

        meta = json.loads(meta_file.read_text(encoding="utf-8"))
        return int(meta.get("width", 0)), int(meta.get("height", 0)), output_rgba.read_bytes()


def publish_png(destination: Path, png: bytes, **minimums: int) -> tuple[int, int]:
    """Validate a PNG beside its destination, then replace the destination with it."""
    if destination.is_symlink():
        raise Refusal(f"refusing to overwrite symlinked screenshot destination: {destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    staged = destination.with_name(f".{destination.name}.{os.getpid()}.tmp")
    try:
        staged.write_bytes(png)
        size = validate_png(staged, **minimums)
        os.replace(staged, destination)
    finally:
        staged.unlink(missing_ok=True)
    return size


def capture_view(
    binary: Path,
    output_dir: Path,
    view: str,
    *,
    width: int,
    height: int,
    timeout: int,
) -> Path:
    destination = output_dir / f"{view}.png"
    png = encode_rgba_to_png(
        *capture_frame(binary, view, width=width, height=height, timeout=timeout)
    )
    png_w, png_h = publish_png(
        destination,
        png,
        min_width=min(width, MIN_PNG_WIDTH),
        min_height=min(height, MIN_PNG_HEIGHT),
    )
    print(f"captured {destination} ({png_w}x{png_h}, {len(png) // 1024} KiB)")
    return destination


def crop_rgba(
    width: int, height: int, rgba: bytes, box: tuple[int, int, int, int]
) -> tuple[int, int, bytes]:
    """Cut the half-open `(left, top, right, bottom)` pixel box out of a frame."""
    left, top, right, bottom = box
    if not (0 <= left < right <= width and 0 <= top < bottom <= height):
        raise Refusal(f"crop {box} is outside the {width}x{height} frame")
    rows = (
        rgba[(y * width + left) * 4 : (y * width + right) * 4] for y in range(top, bottom)
    )
    return right - left, bottom - top, b"".join(rows)


def device_box(
    width: int, height: int, rgba: bytes, *, side_panel: bool
) -> tuple[int, int, int, int]:
    """Find the first device card, or the outlined panels that show its modulator."""
    if len(rgba) != width * height * 4 or height <= DEVICE_CARD_BOTTOM:
        raise Refusal(f"unexpected device frame size {width}x{height}")

    def pixel(x: int, y: int) -> bytes:
        start = (y * width + x) * 4
        return rgba[start : start + 4]

    def is_solid(x: int, color: bytes) -> bool:
        return all(
            pixel(x, y) == color for y in range(DEVICE_CARD_TOP, DEVICE_CARD_BOTTOM)
        )

    top, bottom = DEVICE_CARD_TOP, DEVICE_CARD_BOTTOM
    if side_panel:
        # Each open panel has a two pixel blue outline; macros open two of them.
        # The manual draws its own frame, so the outer outline is left out.
        def is_outline(x: int) -> bool:
            red, _, blue, _ = pixel(x, top)
            return blue > red + 64 and is_solid(x, pixel(x, top))

        left = DEVICE_PANEL_LEFT
        edges = [x for x in range(left, width) if is_outline(x)]
        if len(edges) < 4 or edges[0] != left:
            raise Refusal("the modulator panel is not open")
        return left + 2, top + 2, edges[-1] - 1, bottom - 2
    left = DEVICE_CARD_LEFT
    gap = pixel(left - 2, top)
    if pixel(left, (top + bottom) // 2) == gap:
        raise Refusal("the device strip is empty")
    for x in range(left, width):
        if is_solid(x, gap):
            return left, top, x, bottom
    raise Refusal("the device card is wider than the window")


def manual_devices(manual_dir: Path) -> list[str]:
    """Type IDs of the device pictures the manual shows, in reading order."""
    source = manual_dir / "manual.md"
    if not source.is_file():
        raise Refusal(f"manual not found: {source}")
    devices = list(dict.fromkeys(DEVICE_REFERENCE.findall(source.read_text(encoding="utf-8"))))
    if not devices:
        raise Refusal(f"the manual shows no device pictures: {source}")
    return devices


def capture_manual(binary: Path, manual_dir: Path, *, timeout: int) -> None:
    """Picture every device the manual shows and drop pictures it no longer uses."""
    devices = manual_devices(manual_dir)
    output = manual_dir / "devices"

    def capture(device: str) -> None:
        width, height = DEVICE_WINDOW
        frame = capture_frame(
            binary, "device", width=width, height=height, timeout=timeout, device=device
        )
        try:
            box = device_box(*frame, side_panel=device.startswith("hex.modulator."))
            png = encode_rgba_to_png(*crop_rgba(*frame, box))
            publish_png(
                output / f"{device}.png",
                png,
                min_width=120,
                min_height=120,
                min_bytes=1024,
                min_colors=5,
            )
        except Refusal as error:
            raise Refusal(f"{device}: {error}") from error

    with ThreadPoolExecutor(DEVICE_CAPTURE_JOBS) as pool:
        for _ in pool.map(capture, devices):
            pass
    for stale in output.glob("*.png"):
        if stale.stem not in devices:
            stale.unlink()
    print(f"captured {len(devices)} device pictures in {output}")


def verify_directory(output_dir: Path, views: list[str]) -> None:
    for view in views:
        path = output_dir / f"{view}.png"
        width, height = validate_png(path)
        print(f"verified {path} ({width}x{height})")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Capture or verify automated release screenshots of hex."
    )
    parser.add_argument(
        "--binary",
        type=Path,
        default=DEFAULT_BINARY,
        help="Path to the compiled hex-desktop binary.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=DEFAULT_OUTPUT_DIR,
        help="Output directory for captured PNG screenshots.",
    )
    parser.add_argument(
        "--views",
        default=",".join(DEFAULT_VIEWS),
        help="Comma-separated list of views to capture (arrangement, console).",
    )
    parser.add_argument(
        "--manual",
        type=Path,
        metavar="DIR",
        help="Capture every device picture shown by DIR/manual.md into DIR/devices.",
    )
    parser.add_argument("--width", type=int, default=1500, help="Logical window width.")
    parser.add_argument("--height", type=int, default=920, help="Logical window height.")
    parser.add_argument("--timeout", type=int, default=30, help="Per-view timeout in seconds.")
    parser.add_argument(
        "--verify",
        action="store_true",
        help="Verify existing screenshot PNGs without launching hex.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        views = parse_views(args.views)
        if args.verify:
            verify_directory(args.output, views)
            return 0
        if args.timeout < 1 or args.timeout > 300:
            raise Refusal("timeout must be within 1..=300 seconds")
        if args.manual is not None:
            capture_manual(args.binary, args.manual, timeout=args.timeout)
            return 0
        if args.width < 960 or args.width > 3840 or args.height < 600 or args.height > 2160:
            raise Refusal("window dimensions must be within 960..=3840 x 600..=2160")
        for view in views:
            capture_view(
                args.binary,
                args.output,
                view,
                width=args.width,
                height=args.height,
                timeout=args.timeout,
            )
        return 0
    except Refusal as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
