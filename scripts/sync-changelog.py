#!/usr/bin/env python3
"""Synchronize and verify the in-app changelog (`changelog/generated.json`) from the release notes.

Single source of truth for `ship` releases:
- Parses `## what's new in <version>` sections under `# what's new in hex`: the latest version from
  `docs/manual/manual.md` and every older one from `docs/release-notes.md`.
- Projects each release into bounded, strictly lowercase entries (`features`, `improvements`, `fixes`)
  compatible with `crates/hex-ui/src/editor/changelog.rs` and `scripts/changelog.py`.
- Stores batches oldest-first (newest batch renders first in hex's UI via `batches.iter().rev()`)
  with verified Git ancestor continuity (`base` -> `source` -> `HEAD`) and section SHA-256 provenance.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from sync_manual_content import (  # noqa: E402
    HISTORY_REL,
    MANUAL_REL,
    SEMVER_RE,
    SHA_RE,
    SyncError,
    atomic_write_bytes,
    find_section_bounds,
    git_is_ancestor,
    git_output,
    parse_headings,
    resolve_head,
)

CHANGELOG_REL = Path("changelog/generated.json")
GENERATOR = "manual release sync"
MAX_DATASET = 1024 * 1024
MAX_BATCHES = 64
MAX_ENTRY_CHARS = 320
MAX_ENTRIES_PER_BATCH = 64
CATEGORIES = ("features", "improvements", "fixes")

WHATS_NEW_H2_RE = re.compile(r"^what's\s+new\s+in\s+([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)\s*$", re.IGNORECASE)
BULLET_RE = re.compile(r"^[-*+]\s+(.*)$")
MD_LINK_RE = re.compile(r"\[([^\]]+)\]\([^)]+\)")
CODE_SPAN_RE = re.compile(r"`([^`]+)`")
BOLD_RE = re.compile(r"\*\*([^*]+)\*\*|__([^_]+)__")
ITALIC_RE = re.compile(r"(?<!\*)\*([^*]+)\*(?!\*)")
FIX_TOKENS = frozenset({"fix", "fixes", "bug", "bugs", "stability", "reliability", "crash", "crashes", "security", "hardening"})
IMPROVEMENT_TOKENS = frozenset({
    "improvement", "improvements", "polish", "arrangement", "editing", "mixing",
    "browser", "routing", "platform", "performance", "ergonomics", "workflow",
    "workflows", "ui", "ux", "changes",
})


def encode_canonical(value: object) -> bytes:
    """Match `scripts/changelog.py::encode` byte-for-byte."""
    return (json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")


def sha256_hex(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def classify_subheading(heading: str | None) -> str:
    if not heading:
        return "features"
    tokens = set(re.findall(r"[a-z]+", heading.lower()))
    if tokens & FIX_TOKENS:
        return "fixes"
    if tokens & IMPROVEMENT_TOKENS:
        return "improvements"
    return "features"


def clean_bullet_text(raw: str) -> str:
    """Convert a markdown bullet body to concise lowercase single-line prose."""
    text = MD_LINK_RE.sub(r"\1", raw)
    text = CODE_SPAN_RE.sub(r"\1", text)
    text = BOLD_RE.sub(lambda m: m.group(1) or m.group(2) or "", text)
    text = ITALIC_RE.sub(r"\1", text)
    text = "".join(" " if ord(ch) < 32 else ch for ch in text)
    text = re.sub(r"\s+", " ", text).strip().lower()
    return text


def _split_long_clause(prefix: str, clause: str, limit: int) -> list[str]:
    """Fallback word-boundary split when an individual clause exceeds `limit`."""
    words = clause.split(" ")
    out: list[str] = []
    current = prefix
    for word in words:
        sep = "" if (not current or current.endswith(": ")) else " "
        candidate = f"{current}{sep}{word}"
        if len(candidate) <= limit:
            current = candidate
            continue
        if current and current != prefix:
            out.append(current.rstrip(" ,;"))
            current = f"{prefix}{word}"
            if len(current) > limit:
                current = current[:limit].rstrip()
        else:
            out.append(candidate[:limit].rstrip())
            current = prefix
    if current and current != prefix:
        out.append(current.rstrip(" ,;"))
    return out


def _split_top_level(text: str, sep: str) -> list[str]:
    """Split `text` on `sep` only when outside parentheses (`(...)`)."""
    parts: list[str] = []
    depth = 0
    start = 0
    i = 0
    n = len(text)
    sep_len = len(sep)
    while i < n:
        ch = text[i]
        if ch == "(":
            depth += 1
            i += 1
        elif ch == ")":
            depth = max(0, depth - 1)
            i += 1
        elif depth == 0 and text.startswith(sep, i):
            piece = text[start:i].strip()
            if piece:
                parts.append(piece)
            i += sep_len
            start = i
        else:
            i += 1
    tail = text[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def split_entry_text(text: str, limit: int = MAX_ENTRY_CHARS) -> list[str]:
    """Keep entries <= `limit` chars without mid-word or mid-parenthesis splits."""
    if not text:
        return []
    if len(text) <= limit:
        return [text]

    prefix = ""
    body = text
    colon_idx = text.find(": ")
    if 0 < colon_idx <= 60:
        prefix = text[: colon_idx + 2]
        body = text[colon_idx + 2 :].strip()

    # Prefer natural top-level clause delimiters: semicolons, sentences, then commas.
    parts = [body]
    chosen_sep = "; "
    for sep in ("; ", ". ", ", "):
        next_parts: list[str] = []
        changed = False
        for part in parts:
            if len(prefix) + len(part) <= limit:
                next_parts.append(part)
                continue
            pieces = _split_top_level(part, sep)
            if len(pieces) > 1:
                changed = True
                next_parts.extend(pieces)
            else:
                next_parts.append(part)
        if changed:
            parts = next_parts
            chosen_sep = sep
        if all(len(prefix) + len(p) <= limit for p in parts):
            break

    chunks: list[str] = []
    current = ""
    for part in parts:
        piece = part.rstrip(";, ")
        if not piece:
            continue
        if len(prefix) + len(piece) > limit:
            if current:
                chunks.append(f"{prefix}{current}")
                current = ""
            chunks.extend(_split_long_clause(prefix, piece, limit))
            continue
        if not current:
            if chunks:
                piece = re.sub(r"^(?:and|plus)\s+", "", piece)
            current = piece
        else:
            joined = f"{current}{chosen_sep}{piece}"
            if len(prefix) + len(joined) <= limit:
                current = joined
            else:
                chunks.append(f"{prefix}{current}")
                current = re.sub(r"^(?:and|plus)\s+", "", piece)
    if current:
        chunks.append(f"{prefix}{current}")

    normalized: list[str] = []
    for chunk in chunks:
        cleaned = chunk.strip()
        if cleaned and not cleaned.endswith((".", "!", "?")):
            if len(cleaned) + 1 <= limit:
                cleaned += "."
        if cleaned:
            normalized.append(cleaned)
    return normalized


def parse_whats_new_sections(markdown: str) -> list[dict]:
    """Parse `## what's new in <version>` sections in oldest-first storage order."""
    lines = markdown.splitlines()
    headings = parse_headings(markdown)
    wn_start, wn_end, _ = find_section_bounds(lines, headings, "what's new in hex", level=1)

    h2_items = [h for h in headings if wn_start < h["line"] < wn_end and h["level"] == 2]
    sections: list[dict] = []
    seen_versions: set[str] = set()

    for idx, item in enumerate(h2_items):
        match = WHATS_NEW_H2_RE.fullmatch(item["title"].strip())
        if not match:
            continue
        version = match.group(1)
        if not SEMVER_RE.fullmatch(version):
            raise SyncError(f"invalid version heading in manual: {item['title']!r}")
        if version in seen_versions:
            raise SyncError(f"duplicate what's new section for version {version}")
        seen_versions.add(version)

        sub_start = item["line"]
        sub_end = h2_items[idx + 1]["line"] if idx + 1 < len(h2_items) else wn_end
        raw_lines = lines[sub_start:sub_end]
        canonical_section = ("\n".join(line.rstrip() for line in raw_lines).strip() + "\n").encode("utf-8")
        section_sha = sha256_hex(canonical_section)

        entries: list[dict] = []
        current_category = "features"
        bullet_buffer: list[str] | None = None
        in_fence = False

        def flush_bullet() -> None:
            nonlocal bullet_buffer
            if bullet_buffer is None:
                return
            cleaned = clean_bullet_text(" ".join(bullet_buffer))
            bullet_buffer = None
            for piece in split_entry_text(cleaned, MAX_ENTRY_CHARS):
                entries.append({"category": current_category, "text": piece})

        for line in raw_lines[1:]:
            stripped = line.strip()
            if stripped.startswith("```") or stripped.startswith("~~~"):
                flush_bullet()
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            if stripped.startswith("### "):
                flush_bullet()
                current_category = classify_subheading(stripped[4:].strip())
                continue
            bullet = BULLET_RE.match(line)
            if bullet:
                flush_bullet()
                bullet_buffer = [bullet.group(1).strip()]
                continue
            if bullet_buffer is not None:
                if not stripped:
                    flush_bullet()
                elif line.startswith(("  ", "\t")):
                    bullet_buffer.append(stripped)
                else:
                    flush_bullet()
        flush_bullet()

        if not entries:
            raise SyncError(f"what's new section for {version} has no bullet entries for in-app changelog")
        if len(entries) > MAX_ENTRIES_PER_BATCH:
            raise SyncError(
                f"what's new section for {version} produced {len(entries)} changelog entries "
                f"(max {MAX_ENTRIES_PER_BATCH}); tighten bullets in {MANUAL_REL}"
            )

        sections.append({
            "version": version,
            "section_sha256": section_sha,
            "entries": entries,
        })

    # Release notes list newest-first; `changelog/generated.json` stores oldest-first
    # so `crates/hex-ui/src/editor/changelog.rs` renders newest-first via `batches.iter().rev()`.
    sections.reverse()
    return sections


def release_sections(root: Path) -> list[dict]:
    """Every release, oldest first: the history followed by the manual's latest version."""
    sections = []
    for relative in (HISTORY_REL, MANUAL_REL):
        path = root / relative
        if not path.is_file():
            raise SyncError(f"release notes not found: {path}")
        sections += parse_whats_new_sections(path.read_text(encoding="utf-8"))
    if not sections:
        raise SyncError("no '## what's new in <version>' sections found")
    versions = [section["version"] for section in sections]
    if len(set(versions)) != len(versions):
        raise SyncError(f"a version is in both {HISTORY_REL} and {MANUAL_REL}")
    return sections


def _commit_utc_timestamp(root: Path, sha: str) -> str:
    iso_raw = git_output(root, "show", "-s", "--format=%cI", sha)
    dt = datetime.fromisoformat(iso_raw.replace("Z", "+00:00")).astimezone(timezone.utc)
    return dt.isoformat()


def _resolve_tag_commit_and_time(root: Path, version: str) -> tuple[str, str] | None:
    for ref in (f"v{version}", version):
        proc = subprocess.run(
            ["git", "rev-parse", "--verify", f"{ref}^{{commit}}"],
            cwd=root,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0:
            sha = proc.stdout.strip()
            if SHA_RE.fullmatch(sha):
                return sha, _commit_utc_timestamp(root, sha)
    return None


def _dedupe_entries(entries: list[dict], seen_texts: set[str]) -> list[dict]:
    deduped: list[dict] = []
    for entry in entries:
        key = " ".join(entry["text"].split())
        if key in seen_texts:
            continue
        seen_texts.add(key)
        deduped.append(entry)
    return deduped


def _matches_existing(
    existing: dict | None,
    source: str,
    prev_source: str | None,
    section_sha: str,
    entries: list[dict],
) -> bool:
    if existing is None or not isinstance(existing.get("generated_at"), str):
        return False
    identity = existing.get("input", {})
    return (
        identity.get("source") == source
        and identity.get("section_sha256") == section_sha
        and identity.get("base") == prev_source
        and existing.get("result", {}).get("entries") == entries
    )


def _load_existing_manual_batches(root: Path) -> dict[str, dict]:
    path = root / CHANGELOG_REL
    if not path.is_file() or path.is_symlink():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    if not isinstance(data, dict) or data.get("format") != 1 or not isinstance(data.get("batches"), list):
        return {}
    by_version: dict[str, dict] = {}
    for batch in data["batches"]:
        if not isinstance(batch, dict) or batch.get("generator") != GENERATOR:
            continue
        identity = batch.get("input")
        if isinstance(identity, dict) and isinstance(identity.get("version"), str):
            by_version[identity["version"]] = batch
    return by_version


def build_dataset(
    root: Path,
    *,
    version: str | None = None,
    head: str | None = None,
    now_iso: str | None = None,
) -> dict:
    """Build the complete format-1 in-app changelog dataset from `docs/manual/manual.md`."""
    sections = release_sections(root)
    if len(sections) > MAX_BATCHES:
        raise SyncError(f"too many release sections ({len(sections)} > {MAX_BATCHES})")

    if version is not None:
        if not SEMVER_RE.fullmatch(version):
            raise SyncError(f"invalid --version: {version!r}")
        if not any(s["version"] == version for s in sections):
            raise SyncError(f"missing '## what's new in {version}' in {MANUAL_REL}; run sync-manual.py update first")

    head_sha = resolve_head(root, head)
    existing_by_version = _load_existing_manual_batches(root)
    timestamp_now = now_iso or datetime.now(timezone.utc).isoformat()

    batches: list[dict] = []
    seen_texts: set[str] = set()
    prev_source: str | None = None

    for idx, section in enumerate(sections):
        ver = section["version"]
        existing = existing_by_version.get(ver)
        is_last = idx == len(sections) - 1

        deduped_entries = _dedupe_entries(section["entries"], seen_texts)
        if not deduped_entries:
            raise SyncError(f"all entries for {ver} duplicated earlier release notes")

        source: str | None = None
        generated_at: str | None = None

        if version is not None and ver == version:
            source = head_sha
            if _matches_existing(existing, source, prev_source, section["section_sha256"], deduped_entries):
                generated_at = existing["generated_at"]
            else:
                generated_at = timestamp_now
        else:
            if existing is not None:
                cand_source = existing.get("input", {}).get("source")
                if (
                    isinstance(cand_source, str)
                    and SHA_RE.fullmatch(cand_source)
                    and git_is_ancestor(root, cand_source, head_sha)
                    and (prev_source is None or git_is_ancestor(root, prev_source, cand_source))
                ):
                    source = cand_source
                    if _matches_existing(existing, source, prev_source, section["section_sha256"], deduped_entries):
                        generated_at = existing["generated_at"]
                    else:
                        generated_at = _commit_utc_timestamp(root, source)
            if source is None:
                tagged = _resolve_tag_commit_and_time(root, ver)
                if tagged is not None and git_is_ancestor(root, tagged[0], head_sha):
                    source, generated_at = tagged
                elif is_last:
                    source = head_sha
                    generated_at = _commit_utc_timestamp(root, head_sha)
                else:
                    raise SyncError(
                        f"cannot resolve git commit for historical release {ver}: "
                        f"expected tag v{ver} reachable from {head_sha[:8]}"
                    )

        if prev_source is not None and not git_is_ancestor(root, prev_source, source):
            raise SyncError(
                f"release {ver} commit {source[:8]} does not descend from prior release {prev_source[:8]}"
            )

        input_obj: dict[str, object] = {
            "format": 1,
            "manual_path": MANUAL_REL.as_posix(),
            "section_sha256": section["section_sha256"],
            "source": source,
            "version": ver,
        }
        if prev_source is not None:
            input_obj["base"] = prev_source

        batch = {
            "generated_at": generated_at,
            "generator": GENERATOR,
            "input": input_obj,
            "input_sha256": sha256_hex(encode_canonical(input_obj)),
            "result": {
                "entries": deduped_entries,
                "reason": "",
            },
        }
        batches.append(batch)
        prev_source = source

    dataset = {"format": 1, "batches": batches}
    raw = encode_canonical(dataset)
    if len(raw) > MAX_DATASET:
        raise SyncError(f"in-app changelog exceeds 1 MiB ({len(raw)} bytes > {MAX_DATASET})")
    return dataset


def run_update(root: Path, args: argparse.Namespace) -> dict:
    dataset = build_dataset(root, version=args.version, head=args.head)
    raw = encode_canonical(dataset)
    out_path = root / CHANGELOG_REL
    unchanged = out_path.is_file() and not out_path.is_symlink() and out_path.read_bytes() == raw

    summary = {
        "path": CHANGELOG_REL.as_posix(),
        "batches": len(dataset["batches"]),
        "bytes": len(raw),
        "versions": [b["input"]["version"] for b in dataset["batches"]],
    }
    if unchanged:
        return {"status": "up_to_date", **summary}
    if args.dry_run:
        return {"status": "dry_run", **summary}
    if out_path.is_symlink():
        raise SyncError(f"{CHANGELOG_REL} must not be a symlink")
    atomic_write_bytes(out_path, raw)
    return {"status": "updated", **summary}


def verify_changelog(
    root: Path,
    *,
    version: str | None = None,
    head: str | None = None,
    require_synced: bool = False,
) -> dict:
    """Strictly verify `changelog/generated.json` against hex-ui contracts and `docs/manual/manual.md`."""
    path = root / CHANGELOG_REL
    if not path.exists() or path.is_symlink() or not path.is_file():
        raise SyncError(f"missing or invalid {CHANGELOG_REL}; run `python3 scripts/sync-changelog.py update`")
    raw = path.read_bytes()
    if len(raw) > MAX_DATASET:
        raise SyncError(f"{CHANGELOG_REL} exceeds 1 MiB ({len(raw)} bytes)")
    try:
        dataset = json.loads(raw.decode("utf-8"))
    except (UnicodeError, ValueError) as exc:
        raise SyncError(f"invalid JSON in {CHANGELOG_REL}: {exc}") from exc

    errors: list[str] = []
    if not isinstance(dataset, dict) or set(dataset) != {"format", "batches"} or dataset["format"] != 1:
        raise SyncError(f"{CHANGELOG_REL} must have format=1 and batches list")
    batches = dataset["batches"]
    if not isinstance(batches, list) or not batches or len(batches) > MAX_BATCHES:
        raise SyncError(f"{CHANGELOG_REL} must contain 1..{MAX_BATCHES} batches")

    head_sha = resolve_head(root, head)
    expected_sections = release_sections(root)

    by_version: dict[str, dict] = {}
    prev_source: str | None = None
    seen_texts: set[str] = set()

    for idx, batch in enumerate(batches):
        if not isinstance(batch, dict):
            errors.append(f"batch[{idx}] must be an object")
            continue
        identity = batch.get("input")
        result = batch.get("result")
        if not isinstance(identity, dict) or not isinstance(result, dict):
            errors.append(f"batch[{idx}] missing input or result object")
            continue
        ver = identity.get("version")
        source = identity.get("source")
        if not isinstance(ver, str) or not SEMVER_RE.fullmatch(ver):
            errors.append(f"batch[{idx}] invalid version: {ver!r}")
        elif ver in by_version:
            errors.append(f"duplicate batch for version {ver}")
        else:
            by_version[ver] = batch

        if not isinstance(source, str) or not SHA_RE.fullmatch(source):
            errors.append(f"batch[{idx}] invalid 40-char git source sha: {source!r}")
        else:
            if not git_is_ancestor(root, source, head_sha):
                errors.append(f"batch[{idx}] ({ver}) source {source[:8]} is not an ancestor of {head_sha[:8]}")
            if prev_source is not None and identity.get("base") != prev_source:
                errors.append(f"batch[{idx}] ({ver}) base does not chain from previous source {prev_source[:8]}")
            prev_source = source

        if batch.get("generator") != GENERATOR:
            errors.append(f"batch[{idx}] ({ver}) unexpected generator {batch.get('generator')!r}")
        elif batch.get("input_sha256") != sha256_hex(encode_canonical(identity)):
            errors.append(f"batch[{idx}] ({ver}) input_sha256 mismatch")

        entries = result.get("entries")
        if not isinstance(entries, list) or not entries or len(entries) > MAX_ENTRIES_PER_BATCH:
            errors.append(f"batch[{idx}] ({ver}) must have 1..{MAX_ENTRIES_PER_BATCH} entries")
        else:
            for e_idx, entry in enumerate(entries):
                if not isinstance(entry, dict) or set(entry) != {"category", "text"}:
                    errors.append(f"batch[{idx}].entries[{e_idx}] must contain only category and text")
                    continue
                cat, text = entry["category"], entry["text"]
                if cat not in CATEGORIES:
                    errors.append(f"batch[{idx}].entries[{e_idx}] invalid category {cat!r}")
                if (
                    not isinstance(text, str)
                    or not (1 <= len(text) <= MAX_ENTRY_CHARS)
                    or text != text.strip()
                    or text != text.lower()
                    or any(ord(ch) < 32 for ch in text)
                ):
                    errors.append(f"batch[{idx}].entries[{e_idx}] invalid lowercase single-line text")
                else:
                    key = " ".join(text.split())
                    if key in seen_texts:
                        errors.append(f"batch[{idx}].entries[{e_idx}] duplicates an earlier entry")
                    seen_texts.add(key)

    expected_versions = [s["version"] for s in expected_sections]
    actual_versions = [b.get("input", {}).get("version") for b in batches if isinstance(b, dict)]
    if actual_versions != expected_versions:
        errors.append(
            f"changelog versions {actual_versions} do not match manual order {expected_versions}; "
            "run `python3 scripts/sync-changelog.py update`"
        )
    else:
        seen_expected: set[str] = set()
        for section, batch in zip(expected_sections, batches):
            ver = section["version"]
            if batch.get("input", {}).get("section_sha256") != section["section_sha256"]:
                errors.append(
                    f"changelog batch {ver} is out of date with {MANUAL_REL}; "
                    "run `python3 scripts/sync-changelog.py update`"
                )
            expected_entries = _dedupe_entries(section["entries"], seen_expected)
            if batch.get("result", {}).get("entries") != expected_entries:
                errors.append(
                    f"changelog entries for {ver} differ from {MANUAL_REL}; "
                    "run `python3 scripts/sync-changelog.py update`"
                )

    if version is not None:
        if not SEMVER_RE.fullmatch(version):
            errors.append(f"invalid target version: {version!r}")
        elif version not in by_version:
            errors.append(f"missing changelog batch for target version {version}")
        elif require_synced:
            target_source = by_version[version].get("input", {}).get("source")
            if target_source != head_sha:
                errors.append(
                    f"changelog for {version} covers {str(target_source)[:8]}, "
                    f"expected {head_sha[:8]}; run `python3 scripts/sync-changelog.py update --version {version} --head {head_sha}`"
                )
    elif require_synced:
        last_source = batches[-1].get("input", {}).get("source")
        if last_source != head_sha:
            errors.append(f"latest changelog batch covers {str(last_source)[:8]}, expected {head_sha[:8]}")

    if errors:
        raise SyncError("in-app changelog verification failed:\n  - " + "\n  - ".join(errors))

    return {
        "status": "ok",
        "path": CHANGELOG_REL.as_posix(),
        "batches": len(batches),
        "bytes": len(raw),
        "versions": expected_versions,
        "version": version,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_update = sub.add_parser("update", help="Sync changelog/generated.json from docs/manual/manual.md.")
    p_update.add_argument("--version", help="Target release version being cut (e.g. 0.1.3).")
    p_update.add_argument("--head", help="Target commit SHA (defaults to HEAD).")
    p_update.add_argument("--dry-run", action="store_true", help="Compute without writing changelog/generated.json.")

    p_verify = sub.add_parser("verify", help="Verify changelog/generated.json against manual and UI contracts.")
    p_verify.add_argument("--version", help="Require a populated batch for this target release version.")
    p_verify.add_argument("--head", help="Expected HEAD SHA for ancestry and --require-synced checks.")
    p_verify.add_argument(
        "--require-synced",
        action="store_true",
        help="Fail if the target/latest batch source SHA does not equal HEAD.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    root = Path(__file__).resolve().parent.parent
    try:
        if args.command == "update":
            result = run_update(root, args)
        else:
            result = verify_changelog(
                root,
                version=args.version,
                head=args.head,
                require_synced=args.require_synced,
            )
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0
    except (SyncError, OSError, ValueError) as exc:
        print(f"changelog sync error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
