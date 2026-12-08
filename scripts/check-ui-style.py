#!/usr/bin/env python3
"""Source guard for app text routing, font selection, and bundle naming.

Replaces the brittle variable-name allowlist with a Rust comment/string-aware
scan that targets unnormalized raw text expressions (string literals,
`format!`/`concat!`/`stringify!`, `String`/`SharedString` constructors,
`.to_string()`/`.to_owned()`, and local unnormalized text bindings) passed to
`.child(...)`, `.children(...)`, or caption helpers, while allowing arbitrary
typed GPUI element variables and preserving narrow source-text exceptions.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent

# Narrow source-preserving exceptions where verbatim external/diagnostic text is
# intentionally displayed without lowercasing. Raw string literals and format!
# expressions in these files remain forbidden.
VERBATIM_BINDING_EXCEPTIONS: dict[str, frozenset[str]] = {
    "crates/hex-ui/src/log_viewer.rs": frozenset({"display", "detail", "session", "status"}),
    "crates/hex-ui/src/log_viewer/render.rs": frozenset({"display", "detail", "session", "status"}),
    "crates/hex-ui/src/editor/issue_report.rs": frozenset({"preview_text", "line"}),
    "crates/hex-ui/src/editor/issue_report/overlay.rs": frozenset({"preview_text", "line"}),
}
VERBATIM_EXPRESSION_EXCEPTIONS: dict[str, frozenset[str]] = {
    "crates/hex-ui/src/editor/render/status_bar.rs": frozenset({"error.display_text()"}),
    "crates/hex-ui/src/editor/display_error.rs": frozenset({"self.display_text()"}),
}

MASTER_TOKEN_RE = re.compile(
    r"(?P<line_comment>//[^\n]*)"
    r"|(?P<block_open>/\*)"
    r'|(?P<raw_str>(?:br|r)(?P<raw_hashes>#*)")'
    r'|(?P<str>(?:b)?"(?:\\.|[^"\\])*")'
    r"|(?P<char>(?:b)?'(?:\\.|[^'\\\n])')"
    r"|(?P<ident>[A-Za-z_][A-Za-z_0-9]*)"
    r"|(?P<punct>::|=>|->|[^\sA-Za-z_0-9])"
)
SCAN_TRIGGERS = (".child", "device_caption", "device_inline_caption", ".font_family")

TEXT_TYPES = re.compile(
    r"\b(?:str|String|SharedString|Cow\s*<\s*(?:'[a-zA-Z_][a-zA-Z0-9_]*\s*,\s*)?str\s*>)\b"
)
RAW_TEXT_MACRO = frozenset({"format", "concat", "stringify"})
RAW_TEXT_CONSTRUCTOR_TYPES = frozenset({"String", "SharedString"})
RAW_TEXT_CONSTRUCTOR_METHODS = frozenset({"from", "new", "new_static"})
RAW_TEXT_CONVERSIONS = frozenset({"to_string", "to_owned", "as_str"})
ELEMENT_TRANSFORM_METHODS = frozenset({"map", "filter_map", "flat_map"})
CAPTION_HELPERS = frozenset({"device_caption", "device_inline_caption"})


@dataclass(frozen=True)
class Token:
    kind: str  # "ident", "str", "char", "punct"
    text: str
    line: int


def tokenize(source: str) -> list[Token]:
    """Tokenize Rust source while skipping line and nested block comments."""
    result: list[Token] = []
    pos = 0
    line = 1
    n = len(source)
    match_token = MASTER_TOKEN_RE.search
    while pos < n:
        match = match_token(source, pos)
        if match is None:
            break
        start = match.start()
        if start > pos:
            line += source.count("\n", pos, start)
        kind = match.lastgroup
        if kind == "line_comment":
            pos = match.end()
        elif kind == "block_open":
            i = match.end()
            depth = 1
            while i < n and depth:
                next_open = source.find("/*", i)
                next_close = source.find("*/", i)
                if next_close < 0:
                    line += source.count("\n", i, n)
                    i = n
                    break
                if 0 <= next_open < next_close:
                    depth += 1
                    line += source.count("\n", i, next_open + 2)
                    i = next_open + 2
                else:
                    depth -= 1
                    line += source.count("\n", i, next_close + 2)
                    i = next_close + 2
            pos = i
        elif kind == "raw_str":
            marker = '"' + (match.group("raw_hashes") or "")
            end = source.find(marker, match.end())
            end_pos = n if end < 0 else end + len(marker)
            result.append(Token("str", source[start:end_pos], line))
            line += source.count("\n", start, end_pos)
            pos = end_pos
        else:
            value = match.group()
            result.append(Token(kind or "punct", value, line))
            if kind == "str":
                line += value.count("\n")
            pos = match.end()
    return result


def find_matching(tokens: list[Token], open_index: int) -> int:
    """Return index of matching closing bracket/paren/brace or len(tokens) - 1."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    opener = tokens[open_index].text
    closer = pairs[opener]
    depth = 1
    i = open_index + 1
    n = len(tokens)
    while i < n and depth:
        t = tokens[i].text
        if t == opener:
            depth += 1
        elif t == closer:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return n - 1


def split_top_level(tokens: list[Token], separator: str = ",") -> list[list[Token]]:
    """Split a token slice on top-level `separator` tokens."""
    parts: list[list[Token]] = []
    current: list[Token] = []
    depth = 0
    for tok in tokens:
        if tok.text in ("(", "[", "{"):
            depth += 1
        elif tok.text in (")", "]", "}"):
            depth = max(0, depth - 1)
        if depth == 0 and tok.text == separator:
            parts.append(current)
            current = []
        else:
            current.append(tok)
    if current:
        parts.append(current)
    return parts


def compact_tokens(tokens: list[Token]) -> str:
    return "".join(tok.text for tok in tokens)


def contains_theme_text_call(tokens: list[Token]) -> bool:
    for i, tok in enumerate(tokens):
        if (
            tok.kind == "ident"
            and tok.text in ("text", "text_opt")
            and i >= 2
            and tokens[i - 1].text == "::"
            and tokens[i - 2].text == "theme"
            and i + 1 < len(tokens)
            and tokens[i + 1].text == "("
        ):
            return True
    return False


def starts_with_theme_text(tokens: list[Token]) -> bool:
    """True if expression begins with `theme::text(...)` or `crate::theme::text(...)`."""
    idx = 0
    while idx < len(tokens) and tokens[idx].text in ("&", "mut"):
        idx += 1
    for prefix in (
        ("theme", "::", "text", "("),
        ("crate", "::", "theme", "::", "text", "("),
        ("hex_ui_kit", "::", "theme", "::", "text", "("),
    ):
        if idx + len(prefix) <= len(tokens) and tuple(
            t.text for t in tokens[idx : idx + len(prefix)]
        ) == prefix:
            return True
    return False


def strip_wrapping_parens(tokens: list[Token]) -> list[Token]:
    while (
        len(tokens) >= 2
        and tokens[0].text == "("
        and find_matching(tokens, 0) == len(tokens) - 1
    ):
        tokens = tokens[1:-1]
    return tokens


def trailing_method_chain(tokens: list[Token]) -> list[str]:
    """Return top-level method names chained at the outer expression level."""
    methods: list[str] = []
    depth = 0
    i = 0
    n = len(tokens)
    while i < n:
        t = tokens[i].text
        if t in ("(", "[", "{"):
            depth += 1
        elif t in (")", "]", "}"):
            depth = max(0, depth - 1)
        elif depth == 0 and t == "." and i + 2 < n and tokens[i + 1].kind == "ident" and tokens[i + 2].text == "(":
            methods.append(tokens[i + 1].text)
        i += 1
    return methods


def extract_single_identifier(tokens: list[Token]) -> str | None:
    """Extract `var` from `var`, `&var`, `var.clone()`, `var.into()`, `var.as_str()`."""
    tokens = strip_wrapping_parens(tokens)
    if not tokens:
        return None
    idx = 0
    while idx < len(tokens) and tokens[idx].text in ("&", "mut"):
        idx += 1
    if idx >= len(tokens) or tokens[idx].kind != "ident":
        return None
    name = tokens[idx].text
    rest = tokens[idx + 1 :]
    if not rest:
        return name
    i = 0
    while i < len(rest):
        if (
            i + 3 < len(rest)
            and rest[i].text == "."
            and rest[i + 1].text in ("clone", "into", "as_str", "to_string", "to_owned")
            and rest[i + 2].text == "("
            and rest[i + 3].text == ")"
        ):
            i += 4
        else:
            return None
    return name


def is_raw_text_expr(
    tokens: list[Token],
    raw_vars: set[str],
    *,
    allow_containers: bool = False,
    verbatim_vars: frozenset[str] = frozenset(),
    verbatim_exprs: frozenset[str] = frozenset(),
) -> bool:
    """Return True if `tokens` is an unnormalized raw text expression."""
    tokens = strip_wrapping_parens(tokens)
    if not tokens:
        return False

    compact = compact_tokens(tokens)
    if compact in verbatim_exprs:
        return False
    if starts_with_theme_text(tokens):
        return False

    # Unwrap leading reference `&` / `&mut`.
    if tokens[0].text == "&":
        idx = 2 if len(tokens) > 1 and tokens[1].text == "mut" else 1
        return is_raw_text_expr(
            tokens[idx:],
            raw_vars,
            allow_containers=allow_containers,
            verbatim_vars=verbatim_vars,
            verbatim_exprs=verbatim_exprs,
        )

    # Direct string literal (possibly followed by `.into()` / `.to_string()` / `.to_owned()`).
    if tokens[0].kind == "str":
        return True

    # `format!(...)`, `concat!(...)`, `stringify!(...)`
    if (
        len(tokens) >= 3
        and tokens[0].kind == "ident"
        and tokens[0].text in RAW_TEXT_MACRO
        and tokens[1].text == "!"
        and tokens[2].text in ("(", "[", "{")
    ):
        return True

    # `[std::string::]String::from(...)` / `[gpui::]SharedString::from(...)` / `new*`
    for i in range(len(tokens) - 3):
        if (
            tokens[i].text in RAW_TEXT_CONSTRUCTOR_TYPES
            and tokens[i + 1].text == "::"
            and tokens[i + 2].text in RAW_TEXT_CONSTRUCTOR_METHODS
            and tokens[i + 3].text == "("
        ):
            # Only if this constructor is the head expression (preceded only by path segments).
            prefix_ok = all(
                tokens[j].kind == "ident" or tokens[j].text == "::" for j in range(i)
            )
            if prefix_ok:
                close = find_matching(tokens, i + 3)
                inner = tokens[i + 4 : close]
                if not starts_with_theme_text(inner):
                    return True

    # Local variable known to hold raw text.
    ident = extract_single_identifier(tokens)
    if ident is not None:
        if ident in verbatim_vars:
            return False
        if ident in raw_vars:
            return True

    # Top-level `.to_string()`, `.to_owned()`, `.as_str()` without `theme::text(...)`.
    chain = trailing_method_chain(tokens)
    if chain and chain[-1] in RAW_TEXT_CONVERSIONS and not contains_theme_text_call(tokens):
        return True

    # Top-level `if ... { <raw> } else { <raw> }`
    if tokens[0].text == "if":
        depth = 0
        i = 1
        n = len(tokens)
        branches: list[list[Token]] = []
        while i < n:
            if tokens[i].text == "{" and depth == 0:
                close = find_matching(tokens, i)
                branches.append(tokens[i + 1 : close])
                i = close + 1
                continue
            if tokens[i].text in ("(", "["):
                depth += 1
            elif tokens[i].text in (")", "]"):
                depth = max(0, depth - 1)
            i += 1
        if branches and any(
            is_raw_text_expr(
                branch,
                raw_vars,
                allow_containers=allow_containers,
                verbatim_vars=verbatim_vars,
                verbatim_exprs=verbatim_exprs,
            )
            for branch in branches
        ):
            return True

    # Top-level `match ... { pat => <raw>, ... }`
    if tokens[0].text == "match":
        i = 1
        n = len(tokens)
        while i < n and tokens[i].text != "{":
            i += 1
        if i < n:
            close = find_matching(tokens, i)
            body = tokens[i + 1 : close]
            for arm in split_top_level(body, ","):
                # Find top-level `=>`
                depth = 0
                for k, tok in enumerate(arm):
                    if tok.text in ("(", "[", "{"):
                        depth += 1
                    elif tok.text in (")", "]", "}"):
                        depth = max(0, depth - 1)
                    elif depth == 0 and tok.text == "=>":
                        rhs = arm[k + 1 :]
                        if is_raw_text_expr(
                            rhs,
                            raw_vars,
                            allow_containers=allow_containers,
                            verbatim_vars=verbatim_vars,
                            verbatim_exprs=verbatim_exprs,
                        ):
                            return True
                        break

    # Containers passed to `.children(...)` (or `let items = ["Raw"]`).
    if allow_containers:
        # If the container is transformed via `.map(...)` / `.filter_map(...)` / `.flat_map(...)`,
        # each mapped element is checked independently inside the closure body.
        if any(method in ELEMENT_TRANSFORM_METHODS for method in chain):
            return False

        # `[elem1, elem2]`
        if tokens[0].text == "[" and find_matching(tokens, 0) == len(tokens) - 1:
            inner = tokens[1:-1]
            return any(
                is_raw_text_expr(
                    item,
                    raw_vars,
                    allow_containers=False,
                    verbatim_vars=verbatim_vars,
                    verbatim_exprs=verbatim_exprs,
                )
                for item in split_top_level(inner, ",")
            )

        # `vec![elem1, elem2]`
        if (
            len(tokens) >= 4
            and tokens[0].text == "vec"
            and tokens[1].text == "!"
            and tokens[2].text in ("[", "(", "{")
            and find_matching(tokens, 2) == len(tokens) - 1
        ):
            inner = tokens[3:-1]
            return any(
                is_raw_text_expr(
                    item,
                    raw_vars,
                    allow_containers=False,
                    verbatim_vars=verbatim_vars,
                    verbatim_exprs=verbatim_exprs,
                )
                for item in split_top_level(inner, ",")
            )

        # `Some(expr)` or `Option::Some(expr)`
        some_open = None
        if len(tokens) >= 3 and tokens[0].text == "Some" and tokens[1].text == "(":
            some_open = 1
        elif (
            len(tokens) >= 5
            and tokens[0].text == "Option"
            and tokens[1].text == "::"
            and tokens[2].text == "Some"
            and tokens[3].text == "("
        ):
            some_open = 3
        if some_open is not None and find_matching(tokens, some_open) == len(tokens) - 1:
            inner = tokens[some_open + 1 : -1]
            return is_raw_text_expr(
                inner,
                raw_vars,
                allow_containers=False,
                verbatim_vars=verbatim_vars,
                verbatim_exprs=verbatim_exprs,
            )

    return False


def scan_file(rel_path: str, source: str) -> list[str]:
    """Scan one Rust file for unnormalized text children, captions, and font overrides."""
    if not any(trigger in source for trigger in SCAN_TRIGGERS):
        return []
    errors: list[str] = []
    tokens = tokenize(source)
    n = len(tokens)
    verbatim_vars = VERBATIM_BINDING_EXCEPTIONS.get(rel_path, frozenset())
    verbatim_exprs = VERBATIM_EXPRESSION_EXCEPTIONS.get(rel_path, frozenset())

    # Track local bindings per lexical brace depth so inner scopes inherit outer
    # bindings without leaking into sibling functions.
    scope_stack: list[set[str]] = [set()]
    theme_text_scope_stack: list[set[str]] = [set()]

    def current_raw_vars() -> set[str]:
        merged: set[str] = set()
        for scope in scope_stack:
            merged |= scope
        return merged

    def current_theme_text_vars() -> set[str]:
        merged: set[str] = set()
        for scope in theme_text_scope_stack:
            merged |= scope
        return merged

    def is_tracked_theme_text(expr_tokens: list[Token], theme_vars: set[str]) -> bool:
        if starts_with_theme_text(expr_tokens):
            return True
        if not expr_tokens:
            return False
        if len(expr_tokens) == 1 and expr_tokens[0].kind == "ident" and expr_tokens[0].text in theme_vars:
            return True
        if (
            len(expr_tokens) == 5
            and expr_tokens[0].kind == "ident"
            and expr_tokens[0].text in theme_vars
            and expr_tokens[1].text == "."
            and expr_tokens[2].text == "clone"
            and expr_tokens[3].text == "("
            and expr_tokens[4].text == ")"
        ):
            return True
        return False

    i = 0
    while i < n:
        tok = tokens[i]

        if tok.text == "{":
            scope_stack.append(set())
            theme_text_scope_stack.append(set())
            i += 1
            continue
        if tok.text == "}":
            if len(scope_stack) > 1:
                scope_stack.pop()
            if len(theme_text_scope_stack) > 1:
                theme_text_scope_stack.pop()
            i += 1
            continue

        # Track `let [mut] ident [: Type] = expr;` bindings.
        if tok.text == "let":
            j = i + 1
            if j < n and tokens[j].text == "mut":
                j += 1
            if j < n and tokens[j].kind == "ident":
                var_name = tokens[j].text
                k = j + 1
                ty_tokens: list[Token] = []
                if k < n and tokens[k].text == ":":
                    k += 1
                    depth = 0
                    while k < n and not (depth == 0 and tokens[k].text in ("=", ";")):
                        if tokens[k].text in ("(", "[", "{", "<"):
                            depth += 1
                        elif tokens[k].text in (")", "]", "}", ">"):
                            depth = max(0, depth - 1)
                        ty_tokens.append(tokens[k])
                        k += 1
                if k < n and tokens[k].text == "=":
                    rhs_start = k + 1
                    depth = 0
                    rhs_end = rhs_start
                    while rhs_end < n and not (depth == 0 and tokens[rhs_end].text == ";"):
                        if tokens[rhs_end].text in ("(", "[", "{"):
                            depth += 1
                        elif tokens[rhs_end].text in (")", "]", "}"):
                            depth = max(0, depth - 1)
                        rhs_end += 1
                    rhs = tokens[rhs_start:rhs_end]
                    ty_text = " ".join(t.text for t in ty_tokens)
                    is_text_typed = bool(TEXT_TYPES.search(ty_text)) and not contains_theme_text_call(rhs)
                    is_raw_rhs = is_raw_text_expr(
                        rhs,
                        current_raw_vars(),
                        allow_containers=True,
                        verbatim_vars=frozenset(),
                        verbatim_exprs=verbatim_exprs,
                    )
                    if is_text_typed or is_raw_rhs:
                        scope_stack[-1].add(var_name)
                        theme_text_scope_stack[-1].discard(var_name)
                    else:
                        # Shadowing a text variable with a GPUI element clears it in this scope.
                        scope_stack[-1].discard(var_name)
                        if is_tracked_theme_text(rhs, current_theme_text_vars()):
                            theme_text_scope_stack[-1].add(var_name)
                        else:
                            theme_text_scope_stack[-1].discard(var_name)

        # Check `.child(...)` and `.children(...)`.
        if (
            tok.text == "."
            and i + 2 < n
            and tokens[i + 1].kind == "ident"
            and tokens[i + 1].text in ("child", "children")
            and tokens[i + 2].text == "("
        ):
            method = tokens[i + 1].text
            close = find_matching(tokens, i + 2)
            arg_tokens = tokens[i + 3 : close]
            if is_raw_text_expr(
                arg_tokens,
                current_raw_vars(),
                allow_containers=(method == "children"),
                verbatim_vars=verbatim_vars,
                verbatim_exprs=verbatim_exprs,
            ):
                errors.append(
                    f"{rel_path}:{tok.line}: route text through theme::text instead of passing raw text to .{method}(...)"
                )

        # Check `hex_widgets::device_caption(...)` / `device_inline_caption(...)`.
        if (
            tok.kind == "ident"
            and tok.text in CAPTION_HELPERS
            and i + 1 < n
            and tokens[i + 1].text == "("
            and (i == 0 or tokens[i - 1].text != "fn")
        ):
            close = find_matching(tokens, i + 1)
            args = split_top_level(tokens[i + 2 : close], ",")
            if args and not is_tracked_theme_text(args[0], current_theme_text_vars()):
                errors.append(
                    f"{rel_path}:{tok.line}: route {tok.text} text through theme::text"
                )

        # Check `.font_family(...)`.
        if (
            tok.text == "."
            and i + 2 < n
            and tokens[i + 1].text == "font_family"
            and tokens[i + 2].text == "("
        ):
            close = find_matching(tokens, i + 2)
            arg = compact_tokens(tokens[i + 3 : close])
            if arg not in ("theme::FONT_FAMILY", "crate::theme::FONT_FAMILY", "hex_ui_kit::theme::FONT_FAMILY"):
                errors.append(f"{rel_path}:{tok.line}: use the required theme font")

        i += 1

    return errors


def analyze(root: Path = ROOT) -> list[str]:
    """Run all UI style checks against `root` and return any errors."""
    errors: list[str] = []
    editor_root = root / "crates/hex-ui/src/editor"

    for crate_src in (
        root / "crates/hex-ui/src",
        root / "crates/hex-ui-kit/src",
        root / "crates/hex-sandbox/src",
    ):
        if not crate_src.exists():
            continue
        for path in sorted(crate_src.rglob("*.rs")):
            rel_path = path.relative_to(root).as_posix()
            errors.extend(scan_file(rel_path, path.read_text()))

    # A generic lowercase pass over either error surface would corrupt source paths.
    error_status = (editor_root / "render/status_bar.rs").read_text()
    error_tooltip = (editor_root / "display_error.rs").read_text()
    if ".child(error.display_text())" not in error_status or "ErrorTooltip(message.clone())" not in error_status:
        errors.append("editor/render/status_bar.rs: status and tooltip must use typed source-preserving error text")
    if ".child(self.display_text())" not in error_tooltip or "self.0.display_text()" not in error_tooltip:
        errors.append("editor/display_error.rs: error tooltip must share source-preserving status text")

    for root_view in ("app.rs", "editor/render.rs"):
        app = (root / "crates/hex-ui/src" / root_view).read_text()
        if ".font_family(theme::FONT_FAMILY)" not in app:
            errors.append(f"{root_view}: root UI must inherit Ioskeley Mono")

    log_viewer_path = root / "crates/hex-ui/src/log_viewer/render.rs"
    if log_viewer_path.exists():
        log_viewer = log_viewer_path.read_text()
        if ".font_family(theme::FONT_FAMILY)" not in log_viewer:
            errors.append("log_viewer/render.rs: root UI must inherit Ioskeley Mono")
        if ".pl(px(theme::TITLEBAR_LEADING_INSET))" not in log_viewer:
            errors.append("log_viewer/render.rs: reserve the shared native titlebar leading inset")

    # The shared top toolbar reserves space for native window controls;
    # one EditorView renders both pending-backend startup and the loaded editor.
    # The generated demo retains its separate toolbar with the same leading inset.
    header = (editor_root / "header.rs").read_text()
    if ".pl(px(theme::TITLEBAR_LEADING_INSET))" not in header:
        errors.append("editor/header.rs: reserve the native-control leading inset")

    for top_row in ("editor/render.rs",):
        source = (root / "crates/hex-ui/src" / top_row).read_text()
        surface_path = editor_root / "surface_views.rs"
        surface_source = surface_path.read_text() if surface_path.exists() else ""
        if "self.transport(window, cx)" not in source and not (
            "self.surfaces.transport.clone()" in source
            and (
                "view.transport(window, cx)" in surface_source
                or "view.transport(tempo_control, window, cx)" in surface_source
            )
        ):
            errors.append(f"{top_row}: use the shared top toolbar")

    demo_toolbar = (root / "crates/hex-ui/src/layout/transport.rs").read_text()
    if ".pl(px(theme::TITLEBAR_LEADING_INSET))" not in demo_toolbar:
        errors.append("layout/transport.rs: reserve the shared native titlebar leading inset")

    for bundle_script, required in (
        ("scripts/hex-test-build.py", True),
        ("scripts/hex-release.py", False),
        ("scripts/hex_ci/delivery_activation.py", False),
    ):
        bundle_path = root / bundle_script
        if not required and not bundle_path.exists():
            continue
        source = bundle_path.read_text()
        for key in ("CFBundleName", "CFBundleDisplayName"):
            if f'"{key}": "hex"' not in source:
                errors.append(f"{bundle_script}: {key} must be lowercase hex")

    return errors


def main() -> int:
    errors = analyze(ROOT)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print("UI style passed: centralized lowercase text, Ioskeley Mono, lowercase bundle name")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
