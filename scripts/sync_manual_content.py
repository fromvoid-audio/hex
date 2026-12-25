"""AI-assisted documentation sync and release verification for the hex user guide.

Maintains docs/manual/manual.md as a short reference manual:
- how to use hex, chapter by chapter
- every native device and modulator, and every keyboard shortcut
- what's new in the latest version only; older notes move to docs/release-notes.md
- deterministic verification run as a mandatory gate by `ship`

Release documentation is generated with GPT through Codex CLI.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

MANUAL_REL = Path("docs/manual/manual.md")
HISTORY_REL = Path("docs/release-notes.md")
STATE_REL = Path("docs/manual/manual-state.json")
STATE_SCHEMA = 1

SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.]+)?$")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
HEADING_RE = re.compile(r"^(#{1,6})\s+(.+?)\s*$")
CODE_SPAN_RE = re.compile(r"`[^`]*`")
INTERNAL_LINK_RE = re.compile(r"\[[^\]]+\]\(#([a-z0-9_-]+)\)")

# Required top-level chapter keywords (lowercase substrings matched against H1 titles).
REQUIRED_CHAPTER_PREFIXES = (
    "first steps",
    "tracks",
    "instruments",
    "audio effects",
    "midi effects",
    "modulators",
    "keyboard shortcuts",
    "what's new in hex",
)

# Existing DAW product names must never appear anywhere in the shipped Hex user guide.
FORBIDDEN_DAW_BRAND_RE = re.compile(
    r"\b(?:ableton|bitwig|studio\s+one|fl\s+studio|fruity\s+loops|logic\s+pro|garageband|pro\s+tools|cubase|nuendo|reaper|reason|ardour|renoise|cakewalk|digital\s+performer|mixbus|lmms)\b",
    re.IGNORECASE,
)

RESPONSE_SCHEMA = {
    "type": "object",
    "additionalProperties": False,
    "required": ["whats_new_markdown", "section_updates", "summary"],
    "properties": {
        "whats_new_markdown": {
            "type": "string",
            "minLength": 20,
            "description": (
                "Lowercase Markdown body for the `## what's new in <version>` section "
                "(do NOT include the `## what's new in <version>` heading line itself). "
                "Use `###` subheadings (e.g. `### highlights`, `### instruments and effects`, "
                "`### arrangement, editing and mixing`, `### fixes and stability`) and concise "
                "factual bullet points grounded strictly in the provided commits."
            ),
        },
        "section_updates": {
            "type": "array",
            "description": (
                "Corrections to existing manual sections found while reviewing the whole manual: "
                "changed behavior, devices or shortcuts, outdated statements, repetition and "
                "wording that can be shorter. Return an empty array if every section is right."
            ),
            "items": {
                "type": "object",
                "additionalProperties": False,
                "required": ["action", "target_heading", "content"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["replace_section", "append_section", "insert_subsection", "remove_section"],
                    },
                    "target_heading": {
                        "type": "string",
                        "minLength": 1,
                        "description": (
                            "Exact lowercase heading text (without leading `#` hashes) of an "
                            "existing H1/H2/H3 section in manual.md."
                        ),
                    },
                    "content": {
                        "type": "string",
                        "description": (
                            "Lowercase Markdown content. For `replace_section`, provide the new "
                            "body below the heading (without repeating the heading line). For "
                            "`append_section`, provide paragraphs/bullets/rows to append at the "
                            "end of the section. For `insert_subsection`, include the new `##` "
                            "or `###` heading line and its body. For `remove_section`, use an empty string."
                        ),
                    },
                },
            },
        },
        "summary": {
            "type": "string",
            "minLength": 5,
            "description": "Concise 1-3 sentence summary of what was updated in the manual.",
        },
    },
}


class SyncError(ValueError):
    """Typed refusal for invalid state, missing AI CLI, or failed doc verification."""


def git_output(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise SyncError(f"git {' '.join(args)} failed: {detail}")
    return result.stdout.strip()


def git_is_ancestor(root: Path, ancestor: str, descendant: str) -> bool:
    result = subprocess.run(
        ["git", "merge-base", "--is-ancestor", ancestor, descendant],
        cwd=root,
        capture_output=True,
        check=False,
    )
    return result.returncode == 0


def resolve_head(root: Path, explicit_head: str | None) -> str:
    if explicit_head:
        resolved = git_output(root, "rev-parse", "--verify", f"{explicit_head}^{{commit}}")
    else:
        resolved = git_output(root, "rev-parse", "HEAD")
    if not SHA_RE.fullmatch(resolved):
        raise SyncError(f"invalid commit sha: {resolved}")
    return resolved


def atomic_write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_path, path)
    finally:
        tmp_path.unlink(missing_ok=True)


def encode_json(value: object) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode("utf-8")


def load_state(root: Path) -> dict | None:
    path = root / STATE_REL
    if not path.exists():
        return None
    if path.is_symlink() or not path.is_file():
        raise SyncError(f"{STATE_REL} must be a regular file")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise SyncError(f"invalid {STATE_REL}: {exc}") from exc
    if not isinstance(data, dict) or data.get("schema") != STATE_SCHEMA:
        raise SyncError(f"unsupported or malformed {STATE_REL} schema")
    return data


def pandoc_slug(heading_text: str) -> str:
    """Compute Pandoc-compatible heading identifier for internal `#anchor` validation."""
    cleaned = CODE_SPAN_RE.sub(lambda m: m.group(0)[1:-1], heading_text)
    cleaned = cleaned.lower()
    cleaned = re.sub(r"[^\w\s-]", "", cleaned)
    cleaned = re.sub(r"\s+", "-", cleaned.strip())
    cleaned = re.sub(r"-+", "-", cleaned)
    return cleaned


def parse_headings(markdown: str) -> list[dict]:
    """Parse markdown headings outside fenced code blocks with line indices."""
    lines = markdown.splitlines()
    in_fence = False
    headings: list[dict] = []
    slug_counts: dict[str, int] = {}
    for idx, line in enumerate(lines):
        stripped = line.lstrip()
        if stripped.startswith("```") or stripped.startswith("~~~"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        match = HEADING_RE.match(line)
        if not match:
            continue
        level = len(match.group(1))
        title = match.group(2).strip()
        base_slug = pandoc_slug(title)
        count = slug_counts.get(base_slug, 0)
        slug_counts[base_slug] = count + 1
        slug = base_slug if count == 0 else f"{base_slug}-{count}"
        headings.append({"line": idx, "level": level, "title": title, "slug": slug})
    if in_fence:
        raise SyncError("unbalanced fenced code block in docs/manual/manual.md")
    return headings


def find_section_bounds(lines: list[str], headings: list[dict], title: str, level: int | None = None) -> tuple[int, int, dict]:
    """Return (heading_line_idx, exclusive_end_line_idx, heading_dict) for an exact heading title."""
    needle = title.strip().lower()
    matches = [
        (pos, item)
        for pos, item in enumerate(headings)
        if item["title"].strip().lower() == needle and (level is None or item["level"] == level)
    ]
    if not matches:
        raise SyncError(f"heading not found in manual: {title!r}")
    if len(matches) > 1:
        raise SyncError(f"ambiguous heading in manual (multiple matches): {title!r}")
    pos, target = matches[0]
    start = target["line"]
    end = len(lines)
    for later in headings[pos + 1 :]:
        if later["level"] <= target["level"]:
            end = later["line"]
            break
    return start, end, target


def has_whats_new_version(markdown: str, version: str) -> bool:
    headings = parse_headings(markdown)
    lines = markdown.splitlines()
    try:
        wn_start, wn_end, _ = find_section_bounds(lines, headings, "what's new in hex", level=1)
    except SyncError:
        return False
    expected = f"what's new in {version}".lower()
    for item in headings:
        if wn_start < item["line"] < wn_end and item["level"] == 2:
            if item["title"].strip().lower() == expected:
                sub_start, sub_end, _ = find_section_bounds(lines, headings, item["title"], level=2)
                body = "\n".join(lines[sub_start + 1 : sub_end]).strip()
                return len(body) >= 20
    return False


def replace_whats_new(markdown: str, version: str, body_markdown: str) -> tuple[str, str]:
    """Make `version` the only release in `# what's new in hex`.

    Returns the updated manual and the verbatim sections of any other version, which
    belong in the release history.
    """
    clean_body = body_markdown.strip()
    heading_line = f"## what's new in {version}"
    if clean_body.lower().startswith(heading_line.lower()):
        clean_body = clean_body.split("\n", 1)[1].strip() if "\n" in clean_body else ""
    if not clean_body:
        raise SyncError(f"empty what's new content for version {version}")

    lines = markdown.splitlines()
    headings = parse_headings(markdown)
    start, end, _ = find_section_bounds(lines, headings, "what's new in hex", level=1)
    releases = [item for item in headings if start < item["line"] < end and item["level"] == 2]
    bounds = [item["line"] for item in releases] + [end]

    retired = [
        "\n".join(lines[bounds[idx] : bounds[idx + 1]]).strip()
        for idx, item in enumerate(releases)
        if item["title"].strip().lower() != f"what's new in {version}".lower()
    ]
    updated = lines[: bounds[0]]
    if updated and updated[-1].strip():
        updated.append("")
    updated += [heading_line, "", *clean_body.splitlines(), "", *lines[end:]]
    return "\n".join(updated).rstrip() + "\n", "\n\n".join(retired)


def archive_whats_new(history: str, retired: str) -> str:
    """Put retired release sections, newest first, at the top of the release history."""
    if not retired:
        return history
    lines = history.splitlines()
    headings = parse_headings(history)
    start, end, _ = find_section_bounds(lines, headings, "what's new in hex", level=1)
    known = {item["title"].strip().lower() for item in headings if item["level"] == 2}
    for item in parse_headings(retired):
        if item["level"] == 2 and item["title"].strip().lower() in known:
            raise SyncError(f"{HISTORY_REL} already contains {item['title']!r}")
    first = next((h["line"] for h in headings if start < h["line"] < end and h["level"] == 2), end)
    updated = lines[:first]
    if updated and updated[-1].strip():
        updated.append("")
    updated += [*retired.splitlines(), "", *lines[first:]]
    return "\n".join(updated).rstrip() + "\n"


def apply_section_updates(markdown: str, updates: list[dict]) -> str:
    """Apply validated section updates to docs/manual/manual.md."""
    current = markdown
    for idx, item in enumerate(updates):
        if not isinstance(item, dict):
            raise SyncError(f"section_updates[{idx}] must be an object")
        action = item.get("action")
        target = str(item.get("target_heading", "")).strip()
        content = str(item.get("content", "")).strip()
        if not target or (not content and action != "remove_section"):
            raise SyncError(f"section_updates[{idx}] requires non-empty target_heading and content")

        lines = current.splitlines()
        headings = parse_headings(current)
        start, end, target_meta = find_section_bounds(lines, headings, target)

        if action == "replace_section":
            heading_line = lines[start]
            body_lines = content.splitlines()
            if body_lines and HEADING_RE.match(body_lines[0]):
                if body_lines[0].lstrip("#").strip().lower() == target_meta["title"].lower():
                    body_lines = body_lines[1:]
            replacement = [heading_line, "", *body_lines, ""]
            lines = lines[:start] + replacement + lines[end:]
        elif action == "append_section":
            prefix = lines[:end]
            if prefix and prefix[-1].strip() != "":
                prefix.append("")
            lines = prefix + content.splitlines() + [""] + lines[end:]
        elif action == "insert_subsection":
            content_lines = content.splitlines()
            if not content_lines or not HEADING_RE.match(content_lines[0]):
                raise SyncError(
                    f"section_updates[{idx}] insert_subsection content must start with a markdown heading"
                )
            prefix = lines[:end]
            if prefix and prefix[-1].strip() != "":
                prefix.append("")
            lines = prefix + content_lines + [""] + lines[end:]
        elif action == "remove_section":
            lines = lines[:start] + lines[end:]
        else:
            raise SyncError(f"unsupported section_updates[{idx}] action: {action!r}")

        current = "\n".join(lines).rstrip() + "\n"
    return current


def verify_manual_content(markdown: str, version: str | None = None) -> list[str]:
    """Return a list of verification errors for docs/manual/manual.md (empty = valid)."""
    errors: list[str] = []
    try:
        headings = parse_headings(markdown)
    except SyncError as exc:
        return [str(exc)]

    h1_titles = [h["title"].lower() for h in headings if h["level"] == 1]
    if len(h1_titles) < 8:
        errors.append(
            f"manual should have full chapter structure (>= 8 H1 chapters, found {len(h1_titles)})"
        )
    for required in REQUIRED_CHAPTER_PREFIXES:
        if not any(required in title for title in h1_titles):
            errors.append(f"missing required top-level chapter matching {required!r}")

    # Enforce Hex's lowercase rule on headings (outside backtick code spans).
    for heading in headings:
        prose_only = CODE_SPAN_RE.sub("", heading["title"])
        if prose_only != prose_only.lower():
            errors.append(
                f"line {heading['line'] + 1}: heading violates lowercase convention: {heading['title']!r}"
            )

    releases = [h for h in headings if h["level"] == 2 and h["title"].lower().startswith("what's new in ")]
    if len(releases) > 1:
        errors.append(f"manual must only describe the latest release; move older notes to {HISTORY_REL}")

    for line_no, line in enumerate(markdown.splitlines(), start=1):
        match = FORBIDDEN_DAW_BRAND_RE.search(line)
        if match:
            errors.append(
                f"line {line_no}: manual must not name commercial daws ({match.group(0)!r}); "
                "describe hex on its own terms"
            )

    if version:
        if not SEMVER_RE.fullmatch(version):
            errors.append(f"invalid target version: {version!r}")
        elif not has_whats_new_version(markdown, version):
            errors.append(
                f"missing or empty '## what's new in {version}' section under '# what's new in hex'"
            )

    valid_slugs = {h["slug"] for h in headings}
    in_fence = False
    for line_no, line in enumerate(markdown.splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("```") or stripped.startswith("~~~"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        for match in INTERNAL_LINK_RE.finditer(line):
            anchor = match.group(1)
            if anchor not in valid_slugs:
                errors.append(f"line {line_no}: broken internal anchor link #{anchor}")

    return errors


def verify_repo_docs(
    root: Path,
    version: str | None = None,
    head: str | None = None,
    require_synced: bool = False,
) -> dict:
    """Validate docs/manual/manual.md and docs/manual/manual-state.json."""
    manual_path = root / MANUAL_REL
    if not manual_path.is_file():
        raise SyncError(f"manual not found: {manual_path}")
    markdown = manual_path.read_text(encoding="utf-8")
    errors = verify_manual_content(markdown, version=version)

    state = load_state(root)
    if state is None:
        errors.append(f"missing {STATE_REL}; run `scripts/sync-manual.py update` first")
    else:
        synced_sha = state.get("last_synced_commit")
        if not isinstance(synced_sha, str) or not SHA_RE.fullmatch(synced_sha):
            errors.append(f"{STATE_REL}: invalid last_synced_commit")
        versions = state.get("versions_documented")
        if not isinstance(versions, list) or not all(isinstance(v, str) for v in versions):
            errors.append(f"{STATE_REL}: versions_documented must be a list of strings")
        elif version and version not in versions:
            errors.append(f"{STATE_REL}: version {version!r} is not recorded in versions_documented")
        if require_synced:
            expected_head = resolve_head(root, head)
            if synced_sha != expected_head:
                errors.append(
                    f"documentation is out of date: synced to {str(synced_sha)[:8]}, "
                    f"but HEAD is {expected_head[:8]}; run `ship docs` or `scripts/sync-manual.py update`"
                )

    if errors:
        bullet_list = "\n  - ".join(errors)
        raise SyncError(f"manual verification failed:\n  - {bullet_list}")

    return {
        "status": "ok",
        "manual": str(MANUAL_REL),
        "version": version,
        "state": state,
    }


