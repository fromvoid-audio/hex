#!/usr/bin/env python3
"""AI-assisted documentation sync and release verification for the hex user guide.

Maintains docs/manual/manual.md in Ableton Live reference manual format with:
- versioned "what's new" sections for every release
- standout features comparing hex against other daws
- explicit [early / underdeveloped] maturity callouts
- deterministic verification run as a mandatory gate by `ship`

Supports Antigravity CLI (`agy`) headless mode first, with automatic fallback to
`codex` (`codex exec`) or `claude` (`claude -p`), or a custom command template.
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
STATE_REL = Path("docs/manual/manual-state.json")
STATE_SCHEMA = 1

SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.]+)?$")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
HEADING_RE = re.compile(r"^(#{1,6})\s+(.+?)\s*$")
CODE_SPAN_RE = re.compile(r"`[^`]*`")
INTERNAL_LINK_RE = re.compile(r"\[[^\]]+\]\(#([a-z0-9_-]+)\)")

# Required top-level chapter keywords (lowercase substrings matched against H1 titles).
REQUIRED_CHAPTER_PREFIXES = (
    "welcome to hex",
    "what's new in hex",
    "standout features",
    "keyboard shortcut reference",
    "development maturity",
)

UNDERDEVELOPED_MARKER = "[early / underdeveloped]"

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
                "Targeted updates to existing manual sections when user-visible behavior, "
                "devices, shortcuts, standout features, or maturity status changed. "
                "Return an empty array if only the what's new section needs updating."
            ),
            "items": {
                "type": "object",
                "additionalProperties": False,
                "required": ["action", "target_heading", "content"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["replace_section", "append_section", "insert_subsection"],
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
                        "minLength": 1,
                        "description": (
                            "Lowercase Markdown content. For `replace_section`, provide the new "
                            "body below the heading (without repeating the heading line). For "
                            "`append_section`, provide paragraphs/bullets/rows to append at the "
                            "end of the section. For `insert_subsection`, include the new `##` "
                            "or `###` heading line and its body."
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


def upsert_whats_new(markdown: str, version: str, body_markdown: str) -> str:
    """Insert or replace `## what's new in <version>` at the top of `# what's new in hex`.

    Preserves all previous version subsections untouched below the new entry.
    """
    clean_body = body_markdown.strip()
    heading_line = f"## what's new in {version}"
    if clean_body.lower().startswith(heading_line.lower()):
        clean_body = clean_body.split("\n", 1)[1].strip() if "\n" in clean_body else ""
    if not clean_body:
        raise SyncError(f"empty what's new content for version {version}")

    lines = markdown.splitlines()
    headings = parse_headings(markdown)
    wn_start, wn_end, _ = find_section_bounds(lines, headings, "what's new in hex", level=1)

    target_title = f"what's new in {version}".lower()
    existing_h2 = [
        item for item in headings if wn_start < item["line"] < wn_end and item["level"] == 2
    ]

    new_block = [heading_line, "", *clean_body.splitlines(), ""]

    for item in existing_h2:
        if item["title"].strip().lower() == target_title:
            sub_start, sub_end, _ = find_section_bounds(lines, headings, item["title"], level=2)
            updated = lines[:sub_start] + new_block + lines[sub_end:]
            return "\n".join(updated).rstrip() + "\n"

    # Insert right before the first existing H2 (newest version first), or at end of chapter.
    insert_at = existing_h2[0]["line"] if existing_h2 else wn_end
    prefix = lines[:insert_at]
    if prefix and prefix[-1].strip() != "":
        prefix.append("")
    updated = prefix + new_block + lines[insert_at:]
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
        if not target or not content:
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
            f"manual should have full Ableton-style chapter structure (>= 8 H1 chapters, found {len(h1_titles)})"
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

    if UNDERDEVELOPED_MARKER not in markdown.lower():
        errors.append(
            f"manual must explicitly mark underdeveloped components with {UNDERDEVELOPED_MARKER!r}"
        )

    for line_no, line in enumerate(markdown.splitlines(), start=1):
        match = FORBIDDEN_DAW_BRAND_RE.search(line)
        if match:
            errors.append(
                f"line {line_no}: manual must not name commercial daws ({match.group(0)!r}); "
                "describe hex's workflows and contrast with traditional daws generically"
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


def detect_provider(requested: str, ai_cmd: str | None) -> tuple[str, str]:
    """Resolve the AI CLI backend ('agy', 'codex', 'claude', or 'custom')."""
    env_provider = os.environ.get("HEX_DOCS_AI_PROVIDER") or os.environ.get("SHIP_DOCS_AI_PROVIDER")
    choice = (requested if requested != "auto" else (env_provider or "auto")).strip().lower()

    if choice == "custom" or ai_cmd:
        cmd = ai_cmd or os.environ.get("HEX_DOCS_AI_CMD") or os.environ.get("SHIP_DOCS_AI_CMD")
        if not cmd:
            raise SyncError("provider 'custom' requires --ai-cmd or HEX_DOCS_AI_CMD")
        return ("custom", cmd)

    candidates = (choice,) if choice in ("agy", "codex", "claude") else ("agy", "codex", "claude")
    for name in candidates:
        binary = shutil.which(name)
        if binary:
            return (name, binary)

    raise SyncError(
        "no supported AI CLI found on PATH (checked: "
        + ", ".join(candidates)
        + "). Install Antigravity CLI (`agy`) or Codex CLI (`codex`), "
        + "or configure --provider custom / HEX_DOCS_AI_CMD."
    )


def invoke_ai(
    provider: str,
    executable: str,
    prompt_text: str,
    workdir: Path,
    model: str | None = None,
    timeout: int = 300,
) -> dict:
    """Invoke the configured AI CLI in headless structured-JSON mode and return parsed JSON."""
    with tempfile.TemporaryDirectory(prefix="hex-doc-sync-") as tmp:
        stage = Path(tmp)
        schema_path = stage / "schema.json"
        prompt_path = stage / "prompt.txt"
        result_path = stage / "result.json"
        schema_json = json.dumps(RESPONSE_SCHEMA, indent=2, sort_keys=True)
        schema_path.write_text(schema_json + "\n", encoding="utf-8")
        prompt_path.write_text(prompt_text, encoding="utf-8")

        if provider == "agy":
            cmd = [
                executable,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--json-schema",
                str(schema_path),
                "--disable-slash-commands",
            ]
            if model:
                cmd.extend(["--model", model])
            stream_payload = json.dumps({"event": "user", "message": {"content": prompt_text}}) + "\n"
            proc = subprocess.run(
                cmd,
                input=stream_payload,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            if proc.returncode != 0:
                raise SyncError(f"agy failed (exit {proc.returncode}): {proc.stderr[-2000:]}")
            parsed_result = None
            for raw_line in proc.stdout.splitlines():
                raw_line = raw_line.strip()
                if not raw_line:
                    continue
                try:
                    event = json.loads(raw_line)
                except ValueError:
                    continue
                if event.get("event") == "result":
                    parsed_result = event.get("result") or {}
            if not isinstance(parsed_result, dict):
                raise SyncError("agy produced no terminal result event")
            if parsed_result.get("status") not in (None, "SUCCESS"):
                raise SyncError(
                    f"agy returned status={parsed_result.get('status')}: {parsed_result.get('error', '')}"
                )
            structured = parsed_result.get("structured_output")
            if isinstance(structured, dict):
                return structured
            response_text = parsed_result.get("response", "")
            try:
                return json.loads(response_text)
            except ValueError as exc:
                raise SyncError(f"agy output was not valid JSON: {exc}") from exc

        if provider == "codex":
            cmd = [
                executable,
                "exec",
                "--ephemeral",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--output-schema",
                str(schema_path),
                "--output-last-message",
                str(result_path),
                "--json",
                "-",
            ]
            if model:
                cmd.extend(["-m", model])
            proc = subprocess.run(
                cmd,
                input=prompt_text,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            if proc.returncode != 0 or not result_path.is_file():
                raise SyncError(f"codex exec failed (exit {proc.returncode}): {proc.stderr[-2000:]}")
            try:
                return json.loads(result_path.read_text(encoding="utf-8"))
            except ValueError as exc:
                raise SyncError(f"codex output was not valid JSON: {exc}") from exc

        if provider == "claude":
            cmd = [
                executable,
                "-p",
                "--output-format",
                "json",
                "--json-schema",
                schema_json,
            ]
            if model:
                cmd.extend(["--model", model])
            proc = subprocess.run(
                cmd,
                input=prompt_text,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            if proc.returncode != 0:
                raise SyncError(f"claude failed (exit {proc.returncode}): {proc.stderr[-2000:]}")
            try:
                envelope = json.loads(proc.stdout)
            except ValueError as exc:
                raise SyncError(f"claude output was not valid JSON: {exc}") from exc
            if isinstance(envelope, dict) and isinstance(envelope.get("structured_output"), dict):
                return envelope["structured_output"]
            if isinstance(envelope, dict) and isinstance(envelope.get("result"), str):
                return json.loads(envelope["result"])
            raise SyncError("claude output did not contain structured_output")

        if provider == "custom":
            rendered = executable.format(
                prompt_file=str(prompt_path),
                schema_file=str(schema_path),
                output_file=str(result_path),
            )
            argv = shlex.split(rendered)
            proc = subprocess.run(
                argv,
                input=prompt_text,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            if proc.returncode != 0:
                raise SyncError(f"custom AI command failed (exit {proc.returncode}): {proc.stderr[-2000:]}")
            raw_json = result_path.read_text(encoding="utf-8") if result_path.is_file() else proc.stdout
            try:
                return json.loads(raw_json)
            except ValueError as exc:
                raise SyncError(f"custom AI output was not valid JSON: {exc}") from exc

        raise SyncError(f"unsupported provider: {provider!r}")


def collect_change_context(
    root: Path,
    base_ref: str | None,
    head_sha: str,
    max_commits: int = 200,
) -> dict:
    """Gather bounded commit history and touched-area summary between base_ref and head_sha."""
    range_spec = f"{base_ref}..{head_sha}" if base_ref else head_sha
    raw_log = git_output(
        root,
        "log",
        "--first-parent",
        f"--max-count={max_commits}",
        "--format=%H%x1f%ad%x1f%s",
        "--date=short",
        range_spec,
    )
    commits: list[dict] = []
    for line in raw_log.splitlines():
        if not line.strip():
            continue
        parts = line.split("\x1f", 2)
        if len(parts) == 3:
            commits.append({"sha": parts[0][:10], "date": parts[1], "subject": parts[2]})

    stat_summary = ""
    if base_ref:
        stat_summary = git_output(root, "diff", "--stat", "--summary", base_ref, head_sha)
        if len(stat_summary) > 12000:
            stat_summary = stat_summary[:12000] + "\n... (diff stat truncated)"

    return {
        "base": base_ref,
        "head": head_sha,
        "commit_count": len(commits),
        "commits": commits,
        "diff_stat": stat_summary,
    }


def build_prompt(
    version: str,
    previous_version: str | None,
    tag: str | None,
    changes: dict,
    manual_markdown: str,
) -> str:
    """Construct the structured prompt instructing the AI how to update the Hex user guide."""
    headings = parse_headings(manual_markdown)
    toc_lines = [f"{'  ' * (h['level'] - 1)}- {'#' * h['level']} {h['title']}" for h in headings]

    # Include Chapter 2 (what's new), Chapter 3 (standout), and Chapter 27 (maturity) excerpts
    # plus full TOC so the AI can make surgical, context-accurate updates.
    lines = manual_markdown.splitlines()
    excerpt_chunks: list[str] = []
    for chapter_name in (
        "what's new in hex",
        "standout features",
        "development maturity, known limitations and roadmap gaps",
    ):
        try:
            start, end, _ = find_section_bounds(lines, headings, chapter_name, level=1)
            chunk = "\n".join(lines[start:end])
            if len(chunk) > 8000:
                chunk = chunk[:8000] + "\n... (truncated)"
            excerpt_chunks.append(chunk)
        except SyncError:
            pass

    commit_lines = [f"- {c['sha']} ({c['date']}): {c['subject']}" for c in changes["commits"]]
    commit_block = "\n".join(commit_lines) if commit_lines else "(no new commits since last sync)"

    return f"""you are maintaining the official user guide (`docs/manual/manual.md`) for the **hex** native digital audio workstation, organized as a structured numbered reference manual.

target release:
- version: {version}
- previous version: {previous_version or 'unknown'}
- tag: {tag or f'v{version}'}
- git base: {changes['base'] or 'initial'}
- git head: {changes['head']}
- commit count in range: {changes['commit_count']}

strict rules (must follow all):
1. all app-owned prose and every markdown heading MUST be strictly **lowercase** (exact file paths, urls, and inline `code` tokens keep their exact case).
2. be 100% factual and grounded strictly in the commits and existing manual below. never invent unimplemented features, never exaggerate alpha/beta maturity, and never copy third-party manual prose.
3. NEVER mention any existing daw product names anywhere in the document. present hex clearly as its own workstation with its own features and interpretation of what a daw can be (drawing inspiration from many daws without naming commercial/external daws).
3. write a clear, user-facing `whats_new_markdown` body for `## what's new in {version}` (do NOT include the `## what's new in {version}` heading line itself; use `###` subheadings like `### highlights`, `### instruments and effects`, `### arrangement, editing and mixing`, `### fixes and stability`). focus on user-visible workflows, shortcuts, devices, routing, browser, and reliability improvements; skip purely internal refactors unless they improve observable performance or reliability.
4. if any commit adds/changes user-visible features, shortcuts, devices, standout differentiators, or matures/adds an underdeveloped component, emit surgical `section_updates` targeting exact existing headings from the table of contents below. keep `[early / underdeveloped]` markers accurate.
5. return valid json conforming strictly to the provided json schema.

current manual table of contents:
{chr(10).join(toc_lines)}

relevant existing manual sections:
{chr(10).join(excerpt_chunks)}

commits since last sync ({changes['base'] or 'initial'}..{changes['head'][:10]}):
{commit_block}

diff stat summary:
{changes['diff_stat'] or '(none)'}
"""


def find_default_base(root: Path, state: dict | None, previous_version: str | None, head_sha: str) -> str | None:
    if state and isinstance(state.get("last_synced_commit"), str):
        candidate = state["last_synced_commit"]
        if SHA_RE.fullmatch(candidate) and git_is_ancestor(root, candidate, head_sha):
            return candidate
    if previous_version:
        for ref in (f"v{previous_version}", previous_version):
            result = subprocess.run(
                ["git", "rev-parse", "--verify", f"{ref}^{{commit}}"],
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
            )
            if result.returncode == 0:
                sha = result.stdout.strip()
                if git_is_ancestor(root, sha, head_sha):
                    return sha
    # Fall back to latest reachable v* tag.
    result = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v*", head_sha],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode == 0 and result.stdout.strip():
        return git_output(root, "rev-parse", "--verify", f"{result.stdout.strip()}^{{commit}}")
    return None


def run_update(root: Path, args: argparse.Namespace) -> dict:
    version = args.version
    if not SEMVER_RE.fullmatch(version):
        raise SyncError(f"invalid --version: {version!r}")

    manual_path = root / MANUAL_REL
    if not manual_path.is_file():
        raise SyncError(f"manual not found: {manual_path}")
    original_markdown = manual_path.read_text(encoding="utf-8")
    head_sha = resolve_head(root, args.head)
    state = load_state(root)

    already_synced = (
        not args.force
        and state is not None
        and state.get("last_synced_commit") == head_sha
        and has_whats_new_version(original_markdown, version)
    )
    if already_synced:
        print(f"manual already up to date for {version} at {head_sha[:8]}")
        return {
            "status": "up_to_date",
            "version": version,
            "head": head_sha,
            "ai_invoked": False,
        }

    base_ref = find_default_base(root, state, args.previous_version, head_sha)
    changes = collect_change_context(root, base_ref, head_sha, max_commits=args.max_commits)
    prompt_text = build_prompt(version, args.previous_version, args.tag, changes, original_markdown)

    if args.dry_run:
        provider_info = "dry-run"
        try:
            prov, exe = detect_provider(args.provider, args.ai_cmd)
            provider_info = f"{prov} ({exe})"
        except SyncError as exc:
            provider_info = f"unavailable: {exc}"
        return {
            "status": "dry_run",
            "version": version,
            "base": base_ref,
            "head": head_sha,
            "commit_count": changes["commit_count"],
            "provider": provider_info,
            "prompt_bytes": len(prompt_text.encode("utf-8")),
        }

    provider, executable = detect_provider(args.provider, args.ai_cmd)
    print(
        f"syncing hex manual for {version} ({changes['commit_count']} commits since "
        f"{(base_ref or 'initial')[:8]}) using {provider}..."
    )
    response = invoke_ai(
        provider=provider,
        executable=executable,
        prompt_text=prompt_text,
        workdir=root,
        model=args.model,
        timeout=args.timeout,
    )

    if not isinstance(response, dict):
        raise SyncError("AI response must be a JSON object")
    whats_new = response.get("whats_new_markdown")
    section_updates = response.get("section_updates", [])
    summary = response.get("summary", "")
    if not isinstance(whats_new, str) or len(whats_new.strip()) < 20:
        raise SyncError("AI response missing valid whats_new_markdown")
    if not isinstance(section_updates, list):
        raise SyncError("AI response section_updates must be a list")

    updated_markdown = upsert_whats_new(original_markdown, version, whats_new)
    if section_updates:
        updated_markdown = apply_section_updates(updated_markdown, section_updates)

    errors = verify_manual_content(updated_markdown, version=version)
    if errors:
        raise SyncError(
            "AI-generated manual update failed validation (original files preserved):\n  - "
            + "\n  - ".join(errors)
        )

    existing_versions = list(state.get("versions_documented", [])) if state else []
    if version not in existing_versions:
        existing_versions.insert(0, version)

    new_state = {
        "schema": STATE_SCHEMA,
        "last_synced_commit": head_sha,
        "last_synced_version": version,
        "versions_documented": existing_versions,
        "provider": provider,
        "synced_at": datetime.now(timezone.utc).isoformat(),
    }

    atomic_write_bytes(manual_path, updated_markdown.encode("utf-8"))
    atomic_write_bytes(root / STATE_REL, encode_json(new_state))

    print(f"manual updated for {version} at {head_sha[:8]}: {summary}")
    return {
        "status": "updated",
        "version": version,
        "head": head_sha,
        "provider": provider,
        "ai_invoked": True,
        "section_updates_applied": len(section_updates),
        "summary": summary,
    }


def run_status(root: Path) -> dict:
    head_sha = resolve_head(root, None)
    state = load_state(root)
    synced = state is not None and state.get("last_synced_commit") == head_sha
    available_providers = [name for name in ("agy", "codex", "claude") if shutil.which(name)]
    pending_commits = 0
    if state and isinstance(state.get("last_synced_commit"), str):
        base = state["last_synced_commit"]
        if SHA_RE.fullmatch(base) and git_is_ancestor(root, base, head_sha):
            pending_commits = int(git_output(root, "rev-list", "--first-parent", "--count", f"{base}..{head_sha}"))
    return {
        "head": head_sha,
        "synced_to_head": synced,
        "pending_commits": pending_commits,
        "available_ai_providers": available_providers,
        "state": state,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_update = sub.add_parser("update", help="Update manual.md and manual-state.json using AI.")
    p_update.add_argument("--version", required=True, help="Target release version (e.g. 0.1.2).")
    p_update.add_argument("--previous-version", help="Previous release version (e.g. 0.1.1).")
    p_update.add_argument("--tag", help="Target git tag (e.g. v0.1.2).")
    p_update.add_argument("--head", help="Target commit SHA (defaults to HEAD).")
    p_update.add_argument(
        "--provider",
        default="auto",
        choices=("auto", "agy", "codex", "claude", "custom"),
        help="AI CLI backend (default: auto -> agy, then codex, then claude).",
    )
    p_update.add_argument("--ai-cmd", help="Custom AI command template when --provider=custom.")
    p_update.add_argument("--model", help="Optional model override passed to the AI CLI.")
    p_update.add_argument("--timeout", type=int, default=300, help="AI CLI timeout in seconds.")
    p_update.add_argument("--max-commits", type=int, default=200, help="Maximum commits sent in prompt.")
    p_update.add_argument("--dry-run", action="store_true", help="Inspect prompt size & changes without calling AI.")
    p_update.add_argument("--force", action="store_true", help="Re-run AI even if already synced to HEAD.")

    p_verify = sub.add_parser("verify", help="Verify manual structure, lowercase rules, and version coverage.")
    p_verify.add_argument("--version", help="Require a populated `what's new in <version>` section.")
    p_verify.add_argument("--head", help="Expected HEAD SHA for --require-synced.")
    p_verify.add_argument(
        "--require-synced",
        action="store_true",
        help="Fail if manual-state.json last_synced_commit does not match HEAD.",
    )

    sub.add_parser("status", help="Show manual sync status and available AI CLI providers.")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    root = Path(__file__).resolve().parent.parent
    try:
        if args.command == "update":
            result = run_update(root, args)
        elif args.command == "verify":
            result = verify_repo_docs(
                root,
                version=args.version,
                head=args.head,
                require_synced=args.require_synced,
            )
        else:
            result = run_status(root)
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0
    except (SyncError, OSError, subprocess.TimeoutExpired) as exc:
        print(f"manual sync error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
