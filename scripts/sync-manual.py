#!/usr/bin/env python3
"""AI-assisted documentation sync and release verification for the hex user guide."""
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

_SCRIPTS_DIR = str(Path(__file__).resolve().parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from sync_manual_content import (  # noqa: E402, F401
    CODE_SPAN_RE,
    FORBIDDEN_DAW_BRAND_RE,
    HEADING_RE,
    INTERNAL_LINK_RE,
    MANUAL_REL,
    REQUIRED_CHAPTER_PREFIXES,
    RESPONSE_SCHEMA,
    SEMVER_RE,
    SHA_RE,
    STATE_REL,
    STATE_SCHEMA,
    SyncError,
    UNDERDEVELOPED_MARKER,
    apply_section_updates,
    atomic_write_bytes,
    encode_json,
    find_section_bounds,
    git_is_ancestor,
    git_output,
    has_whats_new_version,
    load_state,
    pandoc_slug,
    parse_headings,
    resolve_head,
    upsert_whats_new,
    verify_manual_content,
    verify_repo_docs,
)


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
4. write a clear, user-facing `whats_new_markdown` body for `## what's new in {version}` (do NOT include the `## what's new in {version}` heading line itself; use `###` subheadings like `### highlights`, `### instruments and effects`, `### arrangement, editing and mixing`, `### fixes and stability`). keep each bullet concise (ideally under 280 characters) and focused on user-visible workflows, shortcuts, devices, routing, browser, and reliability improvements because these bullets also populate hex's in-app changelog; skip purely internal refactors unless they improve observable performance or reliability.
5. if any commit adds/changes user-visible features, shortcuts, devices, standout differentiators, or matures/adds an underdeveloped component, emit surgical `section_updates` targeting exact existing headings from the table of contents below. keep `[early / underdeveloped]` markers accurate.
6. return valid json conforming strictly to the provided json schema.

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
