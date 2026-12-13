#!/usr/bin/env python3
"""Enforce the device composition boundary, not DSP/plot geometry or pixels.

This deliberately small Rust token scan ignores comments and literals, balances
function bodies, and checks named production entry points. It is an architectural
guard against accidental style forks, not a Rust compiler or a security sandbox.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent
UI = Path("crates/hex-ui/src")
UI_KIT = Path("crates/hex-ui-kit/src")
SANDBOX = Path("crates/hex-sandbox/src")
PANEL = UI / "editor/device_panel"
RAW = re.compile(r'(?:br|r)(#*)"')
QUOTED = re.compile(r'''(?:b)?"(?:\\.|[^"\\])*"|(?:b)?'(?:\\.|[^'\\\n])' ''', re.X)
WORD = re.compile(r"[A-Za-z_][A-Za-z_0-9]*|0x[0-9a-fA-F_]+|[0-9]+|::")
STYLE_FIELDS = {"background", "surface", "raised", "rail", "border", "text", "muted", "accent", "focus_marker", "dial_rail", "hover", "font_size", "header_background", "header_text"}
COLOR_CONSTRUCTORS = {"rgb", "rgba", "hsla"}
COLOR_STRUCT_LITERALS = {"Rgba", "Hsla"}
STYLE_STRUCT_LITERALS = {"ControlStyle", "DeviceFrameStyle", "ActionStyle", "StyleRefinement"}


def is_test_only_panel_file(relative_to_panel: Path) -> bool:
    """True for unit/UI test modules and fixtures under device_panel/."""
    parts = relative_to_panel.parts
    name = relative_to_panel.name
    return (
        "tests" in parts
        or name == "tests.rs"
        or name.endswith(("_tests.rs", "_test.rs", "_fixture.rs"))
    )


def _cfg_attr_is_test_only(inner: list[Token]) -> bool:
    """True for `#[cfg(test)]` and `#[cfg(all(..., test, ...))]`, false for `not(test)`."""
    if len(inner) == 1 and inner[0].text == "test":
        return True
    if len(inner) >= 4 and inner[0].text == "all" and inner[1].text == "(" and inner[-1].text == ")":
        depth = 0
        part: list[str] = []
        for tok in inner[2:-1]:
            if tok.text == "," and depth == 0:
                if part == ["test"]:
                    return True
                part = []
                continue
            if tok.text == "(":
                depth += 1
            elif tok.text == ")":
                depth -= 1
            part.append(tok.text)
        if part == ["test"]:
            return True
    return False


def strip_cfg_test_items(stream: list[Token]) -> list[Token]:
    """Omit inline `#[cfg(test)]` and `#[cfg(all(test, ...))]` items when scanning production helpers."""
    result: list[Token] = []
    i = 0
    n = len(stream)
    while i < n:
        if (
            i + 4 < n
            and stream[i].text == "#"
            and stream[i + 1].text == "["
            and stream[i + 2].text == "cfg"
            and stream[i + 3].text == "("
        ):
            k = i + 4
            pdepth = 1
            while k < n and pdepth:
                pdepth += (stream[k].text == "(") - (stream[k].text == ")")
                k += 1
            if pdepth == 0 and k < n and stream[k].text == "]" and _cfg_attr_is_test_only(stream[i + 4:k - 1]):
                j = k + 1
                while j < n and stream[j].text == "#":
                    j += 1
                    if j < n and stream[j].text == "[":
                        depth = 1
                        j += 1
                        while j < n and depth:
                            depth += (stream[j].text == "[") - (stream[j].text == "]")
                            j += 1
                while j < n and stream[j].text not in {"{", ";"}:
                    j += 1
                if j < n and stream[j].text == ";":
                    i = j + 1
                    continue
                if j < n and stream[j].text == "{":
                    depth = 1
                    j += 1
                    while j < n and depth:
                        depth += (stream[j].text == "{") - (stream[j].text == "}")
                        j += 1
                    i = j
                    continue
        result.append(stream[i])
        i += 1
    return result


def is_return_type_position(stream: list[Token], index: int) -> bool:
    type_start = index
    while type_start >= 2 and stream[type_start - 1].text == "::":
        type_start -= 2
    return type_start > 0 and stream[type_start - 1].text == ">"


def hardcoded_color_call_errors(stream: list[Token], label: str) -> list[str]:
    """Flag hardcoded non-theme rgb(...)/rgba(...)/hsla(...) literals and Rgba/Hsla structs."""
    errors: list[str] = []
    n = len(stream)
    for index, token in enumerate(stream):
        following = stream[index + 1].text if index + 1 < n else ""
        previous = stream[index - 1].text if index else ""
        if token.text in COLOR_CONSTRUCTORS and following == "(" and previous != "fn":
            depth = 1
            j = index + 2
            arg_tokens: list[tuple[int, Token]] = []
            while j < n and depth:
                t = stream[j].text
                if t == "(":
                    depth += 1
                elif t == ")":
                    depth -= 1
                    if depth == 0:
                        break
                arg_tokens.append((depth, stream[j]))
                j += 1
            if any(
                t.text.startswith("0x") or (arg_depth == 1 and t.text[:1].isdigit())
                for arg_depth, t in arg_tokens
            ):
                errors.append(
                    f"{label}:{token.line}: hardcoded non-theme {token.text}(...) color literal; use a semantic theme role"
                )
        if token.text in COLOR_STRUCT_LITERALS and following == "{" and not is_return_type_position(stream, index):
            errors.append(
                f"{label}:{token.line}: hardcoded non-theme {token.text} color literal; use a semantic theme role"
            )
    return errors


def editor_rgba_literal_errors(stream: list[Token], label: str) -> list[str]:
    """Reject raw hardcoded `rgba(0x...)` literals across `hex-ui/src/editor/**`."""
    prod_stream = strip_cfg_test_items(stream)
    errors: list[str] = []
    n = len(prod_stream)
    for index, token in enumerate(prod_stream):
        following = prod_stream[index + 1].text if index + 1 < n else ""
        previous = prod_stream[index - 1].text if index else ""
        if token.text == "rgba" and following == "(" and previous != "fn":
            depth = 1
            j = index + 2
            arg_tokens: list[Token] = []
            while j < n and depth:
                t = prod_stream[j].text
                if t == "(":
                    depth += 1
                elif t == ")":
                    depth -= 1
                    if depth == 0:
                        break
                arg_tokens.append(prod_stream[j])
                j += 1
            if (
                len(arg_tokens) == 1
                and arg_tokens[0].text.startswith("0x")
            ) or any(
                t.text.startswith("0x") and len(t.text.replace("_", "")) >= 8
                for t in arg_tokens
            ):
                errors.append(
                    f"{label}:{token.line}: hardcoded non-theme rgba(0x...) color literal; use a semantic theme role"
                )
    return errors


def subdirectory_style_errors(stream: list[Token], label: str) -> list[str]:
    """Check non-panel device_panel/ files and subdirectories for hardcoded colors and style structs."""
    prod_stream = strip_cfg_test_items(stream)
    errors = hardcoded_color_call_errors(prod_stream, label)
    n = len(prod_stream)
    for index, token in enumerate(prod_stream):
        following = prod_stream[index + 1].text if index + 1 < n else ""
        if token.text in STYLE_STRUCT_LITERALS and following == "{" and not is_return_type_position(prod_stream, index):
            errors.append(f"{label}:{token.line}: resolve device styles in theme/device.rs")
    return errors


@dataclass(frozen=True)
class Token:
    text: str
    line: int


def tokens(source: str) -> list[Token]:
    """Rust identifiers/punctuation with nested comments and quoted data skipped."""
    result = []
    i, line = 0, 1
    while i < len(source):
        start = i
        if source.startswith("//", i):
            end = source.find("\n", i)
            i = len(source) if end < 0 else end
        elif source.startswith("/*", i):
            i += 2
            depth = 1
            while i < len(source) and depth:
                if source.startswith("/*", i):
                    depth += 1
                    i += 2
                elif source.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
        else:
            raw = RAW.match(source, i)
            quoted = QUOTED.match(source, i)
            if raw:
                marker = '"' + raw.group(1)
                end = source.find(marker, raw.end())
                i = len(source) if end < 0 else end + len(marker)
            elif quoted:
                i = quoted.end()
            elif source[i].isspace():
                i += 1
            else:
                word = WORD.match(source, i)
                value = word.group() if word else source[i]
                result.append(Token(value, line))
                i += len(value)
        line += source[start:i].count("\n")
    return result


def functions(stream: list[Token]) -> dict[str, list[Token]]:
    result = {}
    for index, token in enumerate(stream[:-1]):
        if token.text != "fn":
            continue
        name = stream[index + 1].text
        opening = index + 2
        while opening < len(stream) and stream[opening].text not in {"{", ";"}:
            opening += 1
        if opening == len(stream) or stream[opening].text != "{":
            continue
        depth, end = 1, opening + 1
        while end < len(stream) and depth:
            depth += (stream[end].text == "{") - (stream[end].text == "}")
            end += 1
        if depth == 0:
            result[name] = stream[opening + 1:end - 1]
    return result


def chrome_errors(stream: list[Token], label: str, *, paint: bool = True) -> list[str]:
    errors = []
    for index, token in enumerate(stream):
        previous = stream[index - 1].text if index else ""
        following = stream[index + 1].text if index + 1 < len(stream) else ""
        if paint and previous == "." and following == "(" and (
            token.text in {"bg", "background", "border_color", "border", "border_1", "border_2", "with_header_colors", "with_device_selection"}
            or token.text.startswith(("rounded", "border_l", "border_r", "border_t", "border_b"))
        ):
            errors.append(f"{label}:{token.line}: device chrome must come from hex-widgets ({token.text})")
        if token.text in STYLE_STRUCT_LITERALS and following == "{" and not is_return_type_position(stream, index):
            errors.append(f"{label}:{token.line}: resolve device styles in theme/device.rs")
        if token.text.startswith("0x"):
            errors.append(f"{label}:{token.line}: device-local color literal; use a semantic theme role")
        if previous == "." and token.text in STYLE_FIELDS and following == "=":
            errors.append(f"{label}:{token.line}: style field overrides belong in theme/device.rs ({token.text})")
    errors.extend(hardcoded_color_call_errors(stream, label))
    return errors


def require_calls(stream: list[Token], calls: tuple[str, ...], label: str) -> list[str]:
    # A gallery child module may inherit a normal `use ... as ...` module alias.
    aliases = {
        stream[index + 2].text: "device_composition"
        for index, token in enumerate(stream[:-2])
        if token.text == "device_composition" and stream[index + 1].text == "as"
    }
    code = "".join(aliases.get(token.text, token.text) for token in stream)
    return [f"{label}: missing shared call {call}" for call in calls if call + "(" not in code]


TRACK_EFFECT = PANEL / "chain_render/effect.rs"
TRACK_INSTRUMENT = PANEL / "chain_render/instrument.rs"
SPLIT_PANEL_BODIES = {
    "eq_panel": PANEL / "eq_panel/render_body.rs",
    "operator_panel": PANEL / "operator_panel/body.rs",
    "package_panel": PANEL / "package_panel/render.rs",
}

ENTRY_POINTS = {
    PANEL / "chain_render.rs": {},  # The host still owns chain navigation chrome.
    TRACK_EFFECT: {
        "render_effect": ("device_frame", "theme::device_frame_style", "effect_body", "device_composition::unsupported_body"),
        "effect_body": ("parameter_rows::body",),
    },
    PANEL / "drum_panel/voice.rs": {
        "body": ("chain_render::effect_body", "operator_panel::render_body", "parameter_rows::body"),
    },
    TRACK_INSTRUMENT: {
        "render_instrument": ("device_frame", "theme::device_frame_style", "parameter_rows::body", "device_composition::unsupported_body"),
    },
    PANEL / "actions.rs": {
        "action_button": ("hex_widgets::device_action", "theme::device_header_action_style"),
    },
    PANEL / "state.rs": {
        "control_style": ("theme::control_style",),
        "device_layout_style": ("theme::device_style",),
    },
    PANEL / "bindings.rs": {
        "parameter_style": ("theme::device_style",),
    },
    PANEL / "parameter_rows.rs": {
        "body": ("device_composition::windowed_body", "parameter_control"),
    },
    PANEL / "return_view.rs": {
        "render_return_effect": ("device_frame", "theme::device_frame_style", "parameter_rows::body", "device_composition::unsupported_body"),
    },
}


def analyze(root: Path, *, gallery: bool = True) -> list[str]:
    errors = []
    cache = {}

    def read(path: Path) -> list[Token]:
        if path in cache:
            return cache[path]
        try:
            cache[path] = tokens((root / path).read_text())
            return cache[path]
        except OSError as error:
            errors.append(f"{path}: {error}")
            return []

    for path, entries in ENTRY_POINTS.items():
        stream = read(path)
        # Host navigation/drop-feedback owns its own paint, but every control
        # style helper still belongs to the product semantic resolver.
        errors.extend(chrome_errors(stream, str(path), paint=False))
        bodies = functions(stream)
        for name, calls in entries.items():
            label = f"{path}::{name}"
            if name not in bodies:
                errors.append(f"{label}: missing production entry point")
                continue
            errors.extend(chrome_errors(bodies[name], label))
            errors.extend(require_calls(bodies[name], calls, label))

    # Discover specialized consumers, including future dedicated panels. Generic
    # devices are covered by the mandatory wrapped/unsupported dispatch above.
    paths = sorted((root / PANEL).glob("*_panel.rs"))
    if not paths:
        errors.append(f"{PANEL}: no device panels found")
    for absolute in paths:
        path = absolute.relative_to(root)
        module = path.stem
        body_path = SPLIT_PANEL_BODIES.get(module, path)
        stream = read(body_path)
        if body_path != path:
            errors.extend(chrome_errors(read(path), str(path)))
        bodies = functions(stream)
        if "render_body" not in bodies:
            errors.append(f"{body_path}: missing render_body composition entry point")
            continue
        errors.extend(chrome_errors(stream, str(body_path)))
        code = "".join(token.text for token in bodies["render_body"])
        if "device_composition::" not in code:
            errors.append(f"{body_path}::render_body: use the shared production composition seam")
        # Every effect consumer must be reachable through both owner dispatches.
        if module in {"operator_panel", "drum_panel"}:
            owner = TRACK_INSTRUMENT
            body = functions(read(owner)).get("render_instrument", [])
            errors.extend(require_calls(body, (f"{module}::render_body",), f"{owner}::render_instrument"))
        else:
            for owner in [TRACK_EFFECT, PANEL / "return_view.rs"]:
                fn = "effect_body" if owner == TRACK_EFFECT else "render_return_effect"
                body = functions(read(owner)).get(fn, [])
                errors.extend(require_calls(body, (f"{module}::render_body",), f"{owner}::{fn}"))

    composition = read(UI_KIT / "device_composition.rs")
    errors.extend(chrome_errors(composition, str(UI_KIT / "device_composition.rs")))
    errors.extend(require_calls(composition, ("hex_widgets::device_body", "theme::device_style"), str(UI_KIT / "device_composition.rs")))
    preview = PANEL / "operator_panel/preview.rs"
    errors.extend(chrome_errors(read(preview), str(preview)))

    # Scan all remaining production files across device_panel/ and its
    # subdirectories so hardcoded rgba(...)/rgb(...)/hsla(...) literals or
    # local style structs cannot hide outside top-level *_panel.rs files.
    strict_checked = set(ENTRY_POINTS) | set(SPLIT_PANEL_BODIES.values()) | {preview}
    strict_checked.update(p.relative_to(root) for p in paths)
    panel_dir = root / PANEL
    if panel_dir.is_dir():
        for absolute in sorted(panel_dir.rglob("*.rs")):
            rel_to_panel = absolute.relative_to(panel_dir)
            if is_test_only_panel_file(rel_to_panel):
                continue
            rel = absolute.relative_to(root)
            if rel in strict_checked:
                continue
            errors.extend(subdirectory_style_errors(read(rel), str(rel)))

    # Guard the rest of crates/hex-ui/src/editor/** against raw rgba(0x...) literals.
    editor_dir = root / UI / "editor"
    if editor_dir.is_dir():
        for absolute in sorted(editor_dir.rglob("*.rs")):
            rel_to_editor = absolute.relative_to(editor_dir)
            if is_test_only_panel_file(rel_to_editor):
                continue
            rel = absolute.relative_to(root)
            if rel.is_relative_to(PANEL):
                continue
            errors.extend(editor_rgba_literal_errors(read(rel), str(rel)))

    if gallery:
        # The sandbox target must import the production owner crate, not a local copy or #[path] shim.
        entry = SANDBOX / "gallery.rs"
        source = (root / entry).read_text() if (root / entry).is_file() else ""
        uses_crate = re.search(r'\buse\s+hex_ui_kit::\{[^}]*\bdevice_composition\b', source) or re.search(r'\buse\s+hex_ui_kit::device_composition\b', source)
        if not uses_crate or re.search(r'#\[\s*path\s*=.*device_composition', source):
            errors.append(f"{entry}: import the owning hex_ui_kit::device_composition module")
        path = SANDBOX / "compositions.rs"
        stream = read(path)
        errors.extend(chrome_errors(stream, str(path)))
        host = SANDBOX / "gallery.rs"
        host_stream = read(host)
        for call in ("utility", "stacked_plot", "split_body", "three_pane", "paired_rails", "centered_rails", "wrapped_body", "unsupported_body"):
            errors.extend(require_calls(host_stream + stream, (f"device_composition::{call}",), str(path)))
        # Gallery navigation may style its own host buttons, but production
        # previews must still use product-resolved styles and the shared frame.
        errors.extend(chrome_errors(host_stream, str(host), paint=False))
        sandbox_code = "".join(token.text for token in host_stream + stream)
        if "device_frame(" not in sandbox_code and "device_frame_with_panels(" not in sandbox_code:
            errors.append("sandbox production preview: missing shared call device_frame")
        errors.extend(require_calls(host_stream + stream, ("theme::device_frame_style", "theme::device_style"), "sandbox production preview"))
    return errors


def main() -> int:
    errors = analyze(ROOT)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print("device composition boundary passed (production, Track/Return, fallback and gallery)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
