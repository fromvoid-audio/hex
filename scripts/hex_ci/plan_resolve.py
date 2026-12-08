"""Git change classification, plan resolution, reuse checks, and base-advance carry."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from urllib.parse import unquote

from hex_ci.plan_policy import (
    CARRY_BLOCKING_NAMES,
    EXCLUDED_FFI_CRATES,
    excluded_crate_owners,
    PATH_RUNTIME_CONSUMERS,
    POLICY_VERSION,
    PROFILE_PACKAGE,
    PROFILE_SAFE_KEYS,
    RUNTIME_CONSUMERS,
    TOOLING,
    TOOLING_PREFIXES,
    UI_PACKAGES,
)
from hex_ci.plan_modules import (
    boundary_selection,
    dependency_closure,
    metadata_path,
    owner_package,
    test_only_owner,
)

# Bound by scripts/ci_plan.py at import time (or defaulted on demand).
python_tests = None


def _python_tests():
    global python_tests
    if python_tests is None:
        import python_test_plan as _pt
        python_tests = _pt
    return python_tests


def git(root: Path, *args: str, env=None) -> bytes:
    return subprocess.check_output(["git", *args], cwd=root, env=env)


def runtime_inputs(root: Path, env=None) -> dict:
    digest = hashlib.sha256()
    paths = sorted(set(git(root, "ls-files", "-z", "--cached", "--others",
                           "--exclude-standard", env=env).decode().rstrip("\0").split("\0")) - {""})
    symlinks = [name for name in paths if (root / name).is_symlink()]
    for name in paths:
        if metadata_path(name):
            continue
        path = root / name
        mode = (0o120000 if path.is_symlink() else 0o100755 if path.is_file() and path.stat().st_mode & 0o111
                else 0o100644 if path.is_file() else 0)
        content = os.readlink(path).encode() if path.is_symlink() else (
            path.read_bytes() if path.is_file() else b"<missing>")
        for value in (name.encode(), str(mode).encode(), content):
            digest.update(len(value).to_bytes(8, "big"))
            digest.update(value)
    return {"version": POLICY_VERSION, "sha256": digest.hexdigest(),
            "symlinks": symlinks,
            "metadata_exclusions": [p for p in paths if metadata_path(p)]}


def committed_runtime_inputs(root: Path, source: str, *, env=None) -> dict:
    """Hash actual committed bytes/modes without checkout, filters or exports.

    Reuse reconstruction may read current selection sources only after this
    identity equals the current executable-input identity. Gitlinks and other
    unknown tree entries cannot establish that proof and require fresh checks.
    """
    return _committed_runtime_inputs(root, source, env=env)


def _committed_runtime_inputs(root: Path, source: str, *, env=None, selection_view: Path | None = None) -> dict:
    """Optionally populate an empty private view with non-executable regular files."""
    if selection_view is not None and (selection_view.is_symlink() or not selection_view.is_dir()
                                       or any(selection_view.iterdir())):
        raise ValueError("historical selection view must be an empty private directory")
    entries = []
    for raw in git(root, "ls-tree", "-rz", "--full-tree", source, env=env).split(b"\0"):
        if not raw:
            continue
        header, name = raw.split(b"\t", 1)
        mode, kind, oid = header.split()
        if kind != b"blob" or mode not in {b"100644", b"100755", b"120000"}:
            raise ValueError("historical runtime inputs contain an unsupported Git tree entry")
        entries.append((name.decode(), mode, oid))
    entries.sort()
    executable = [(name, mode, oid) for name, mode, oid in entries if not metadata_path(name)]
    if selection_view is not None and any(mode == b"120000" for _, mode, _ in executable):
        raise ValueError("historical selection cannot follow executable-source symlinks")
    blobs = subprocess.run(["git", "cat-file", "--batch"], cwd=root, env=env,
                           input=b"".join(oid + b"\n" for _, _, oid in executable),
                           capture_output=True, check=True).stdout
    digest = hashlib.sha256()
    offset = 0
    for name, mode, oid in executable:
        end = blobs.find(b"\n", offset)
        fields = blobs[offset:end].split() if end >= 0 else []
        if len(fields) != 3 or fields[:2] != [oid, b"blob"]:
            raise ValueError("historical runtime blob is unavailable")
        size = int(fields[2])
        start = end + 1
        if size < 0 or blobs[start + size:start + size + 1] != b"\n":
            raise ValueError("historical runtime blob is incomplete")
        for value in (name.encode(), str(int(mode, 8)).encode(), blobs[start:start + size]):
            digest.update(len(value).to_bytes(8, "big"))
            digest.update(value)
        if selection_view is not None:
            relative = Path(name)
            if relative.is_absolute() or relative.drive or ".." in relative.parts:
                raise ValueError("historical source path escapes its private view")
            destination = selection_view / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(blobs[start:start + size])
        offset = start + size + 1
    if offset != len(blobs):
        raise ValueError("historical runtime blob response has unexpected data")
    return {"version": POLICY_VERSION, "sha256": digest.hexdigest(),
            "symlinks": [name for name, mode, _ in entries if mode == b"120000"],
            "metadata_exclusions": [name for name, _, _ in entries if metadata_path(name)]}


def changed_paths(root: Path, base: str, source: str, *, env=None, include_worktree: bool = True) -> list[str]:
    """Both rename sides participate; historical reconstruction excludes current edits."""
    paths = set()
    comparisons = ((base, source), (source,)) if include_worktree else ((base, source),)
    for arguments in comparisons:
        fields = git(root, "diff", "--name-status", "-z", "--find-renames", *arguments, env=env).decode().split("\0")
        index = 0
        while index < len(fields) and fields[index]:
            status = fields[index]
            count = 2 if status[0] in "RC" else 1
            paths.update(fields[index + 1:index + 1 + count])
            index += count + 1
    if include_worktree:
        paths.update(git(root, "ls-files", "--others", "--exclude-standard", "-z", env=env).decode().split("\0"))
    return sorted(paths - {""})


def require_qualifying_inputs(inputs: dict) -> None:
    if any(not metadata_path(name) for name in inputs.get("symlinks", [])):
        raise ValueError("qualifying executable source inputs cannot be symlinks")


def cargo_inventory(metadata: dict, root: Path) -> list[dict]:
    members = set(metadata["workspace_members"])
    inventory = []
    for package in metadata["packages"]:
        if package["id"] not in members:
            continue
        manifest_path = Path(package["manifest_path"]).resolve()
        manifest = manifest_path.relative_to(root.resolve()).as_posix()
        targets = []
        for target in package["targets"]:
            entry = {key: target[key] for key in ("name", "kind", "required-features") if key in target}
            reviewed_test_path = (package["name"] == "hex-ui" or
                                  (package["name"] == "hex-session" and
                                   target.get("name") == "automation_take_density"))
            if reviewed_test_path and target.get("kind") == ["test"] and target.get("src_path"):
                source = Path(target["src_path"]).resolve()
                if source.is_relative_to(manifest_path.parent):
                    entry["src_path"] = source.relative_to(manifest_path.parent).as_posix()
            targets.append(entry)
        inventory.append({
            "name": package["name"], "manifest": manifest,
            "features": package["features"],
            "targets": targets,
            # Include dev, build, optional and target-dependent declarations:
            # default resolve.nodes alone omits some required configurations.
            "dependencies": [{k: d.get(k) for k in
                              ("name", "rename", "kind", "optional", "target", "features", "uses_default_features", "path")}
                             for d in package["dependencies"]],
        })
    if len(inventory) != len(members) or not inventory:
        raise ValueError("incomplete workspace Cargo inventory")
    return sorted(inventory, key=lambda item: item["name"])


def classify(paths: list[str], inventory: list[dict]) -> tuple[str, list[str], list[str]]:
    changed = set()
    scopes = set()
    reasons = []
    for path in paths:
        if metadata_path(path):
            continue
        if (
            path in TOOLING
            or (path.startswith(TOOLING_PREFIXES) and path.endswith(".py"))
            or (path.startswith("scripts/tests/test_") and path.endswith(".py"))
        ):
            scopes.add("tooling")
            continue
        owners = [p for p in inventory if path.startswith(str(Path(p["manifest"]).parent) + "/")]
        owner = max(owners, key=lambda p: len(p["manifest"]), default=None)
        if (owner and path.endswith(".rs") and not path.endswith("/build.rs")
                and Path(path).relative_to(Path(owner["manifest"]).parent).parts[0]
                in {"src", "tests", "examples", "benches"}):
            scopes.add("ui" if owner["name"] in UI_PACKAGES else "rust")
            changed.add(owner["name"])
        elif owner and (path == owner["manifest"] or path.endswith("/build.rs")):
            scopes.add("rust")
            changed.add(owner["name"])
            reasons.append("package build/config input: include owner and declared consumers: " + path)
        else:
            inventory_names = {p["name"] for p in inventory}
            ffi_info = next(
                (info for info in EXCLUDED_FFI_CRATES.values()
                 if path.startswith(str(info["prefix"]))
                 and all(owner in inventory_names for owner in excluded_crate_owners(info))),
                None,
            )
            if ffi_info is not None:
                prefix = str(ffi_info["prefix"])
                ffi_owners = excluded_crate_owners(ffi_info)
                if ffi_info.get("check_crate"):
                    scopes.add("rust")
                    changed.update(ffi_owners)
                    reasons.append(
                        "excluded patched dependency: include owning consumers and third-party checks: "
                        + path
                    )
                    continue
                relative = Path(path).relative_to(prefix.rstrip("/"))
                if (path.endswith(".rs") and not path.endswith("/build.rs")
                        and relative.parts and relative.parts[0] in {"src", "tests"}):
                    scopes.add("rust")
                    changed.update(ffi_owners)
                    reasons.append("excluded FFI/SHM crate source: include owning adapter and manifest tests: " + path)
                    continue
                if path in {str(ffi_info["manifest"]), prefix + "Cargo.lock"}:
                    scopes.add("rust")
                    changed.update(ffi_owners)
                    reasons.append("excluded FFI/SHM crate config: include owning adapter and manifest tests: " + path)
                    continue
            scopes.add("full")
            reasons.append("high-risk or unknown input: " + path)
    path_consumers = set().union(*(PATH_RUNTIME_CONSUMERS.get(path, set()) for path in paths))
    missing = path_consumers - {p["name"] for p in inventory}
    if missing:
        raise ValueError("reviewed path consumers missing from Cargo inventory: " + ", ".join(sorted(missing)))
    if path_consumers:
        reasons.append("path-included source: include reviewed theme consumers")
    # Traverse normal/build dependencies and reviewed runtime edges transitively,
    # then include direct 1-hop dev-dependency consumers without re-expanding
    # through test-only chains.
    prod = set(changed) | path_consumers
    while True:
        next_prod = prod | {p["name"] for p in inventory
                            if any(d["name"] in prod and d.get("kind") != "dev"
                                   for d in p["dependencies"])}
        next_prod |= {consumer for owner in prod for consumer in RUNTIME_CONSUMERS.get(owner, set())
                      if any(p["name"] == consumer for p in inventory)}
        if next_prod == prod:
            break
        prod = next_prod
    dev_consumers = {p["name"] for p in inventory
                     if any(d["name"] in prod and d.get("kind") == "dev"
                            for d in p["dependencies"])} - prod
    affected = prod | dev_consumers
    if scopes == {"ui"} and affected - UI_PACKAGES - {"hex-desktop"}:
        scopes.add("rust")
        reasons.append("UI has additional consumers: include their package configurations")
    if scopes == {"ui"} and any(set(p["features"]) - ({"ui-test-support", "ui-unit-tier"} if p["name"] == "hex-ui" else set())
                                for p in inventory if p["name"] in UI_PACKAGES):
        scopes.add("rust")
        reasons.append("additional UI features require affected-package configurations")
    scope = ("full" if "full" in scopes else "rust" if "rust" in scopes
             or "ui" in scopes and "tooling" in scopes else
             "metadata" if not scopes else next(iter(scopes)))
    if not reasons:
        reasons.append("known " + scope + " inputs; prose does not widen executable scope")
    return scope, sorted(affected), reasons


def health_selection(paths: list[str], inventory: list[dict]) -> dict:
    """Post-merge main health: the merged change's own packages, not every consumer.

    A short signal that main is not red right after a merge, never qualification.
    Tooling paths add the Python self-tests; unknown/high-risk inputs test the
    workspace; prose alone keeps the metadata check.
    """
    owners, python, workspace = set(), False, []
    for path in paths:
        if metadata_path(path):
            continue
        scope = classify([path], inventory)[0]
        if scope == "tooling":
            python = True
        elif scope in {"rust", "ui"} and owner_package(path, inventory):
            owners.add(owner_package(path, inventory))
            owners.update(PATH_RUNTIME_CONSUMERS.get(path, set()))
        else:
            workspace.append(path)
    return {"packages": sorted(owners), "python": python, "workspace_inputs": workspace}


def strip_toml_comment(line: str) -> str:
    quote = None
    for index, char in enumerate(line):
        if quote:
            quote = None if char == quote else quote
        elif char in "\"'":
            quote = char
        elif char == "#":
            return line[:index]
    return line


def manifest_sections(text: str) -> dict[str, list[str]] | None:
    """Root-manifest tables to their meaningful lines; None when not plainly parseable."""
    sections: dict[str, list[str]] = {"": []}
    current = ""
    for raw in text.splitlines():
        line = strip_toml_comment(raw).strip()
        if not line:
            continue
        if line.startswith("["):
            if not line.endswith("]") or line.startswith("[["):
                return None
            current = line.strip("[] ")
            if current in sections:
                return None
            sections[current] = []
        else:
            sections[current].append(line)
    return sections


def profile_only_packages(root: Path, base: str, source: str, inventory: list[dict], *, env=None) -> list[str] | None:
    """Workspace packages named by a root-manifest change that only retunes their profiles.

    Every changed table must be `[profile.NAME.package.MEMBER]` (never `"*"`) using
    only PROFILE_SAFE_KEYS. Such a change alters how those packages compile, not
    what they mean, so their own suites verify it (user policy, 1 November 2026).
    Anything else returns None and keeps the comprehensive audit.
    """
    def read(revision: str) -> str | None:
        result = subprocess.run(["git", "show", f"{revision}:Cargo.toml"], cwd=root, env=env, capture_output=True)
        return result.stdout.decode(errors="replace") if result.returncode == 0 else None

    old_text, new_text = read(base), read(source)
    old = None if old_text is None else manifest_sections(old_text)
    new = None if new_text is None else manifest_sections(new_text)
    if old is None or new is None:
        return None
    names = {package["name"] for package in inventory}
    packages = set()
    for header in sorted(set(old) | set(new)):
        if old.get(header) == new.get(header):
            continue
        match = PROFILE_PACKAGE.fullmatch(header)
        if not match or match.group(1) not in names:
            return None
        for line in [*old.get(header, []), *new.get(header, [])]:
            key = line.split("=", 1)[0].strip().strip('"') if "=" in line else None
            if key not in PROFILE_SAFE_KEYS:
                return None
        packages.add(match.group(1))
    return sorted(packages) or None


def crate_root_path(package: str, inventory: list[dict], root: Path) -> str | None:
    directory = Path(next(p for p in inventory if p["name"] == package)["manifest"]).parent
    return next((str(directory / "src" / name) for name in ("lib.rs", "main.rs")
                 if (root / directory / "src" / name).is_file()), None)


def resolve(root: Path, *, profile: str, base: str, source: str, metadata: dict,
            allow_same_tree_merge: bool = False, env=None) -> dict:
    if profile not in {"edit", "merge", "full", "release", "health"}:
        raise ValueError("unknown check profile")
    source_sha = git(root, "rev-parse", "--verify", source + "^{commit}", env=env).decode().strip()
    base_sha = git(root, "rev-parse", "--verify", base + "^{commit}", env=env).decode().strip()
    head = git(root, "rev-parse", "HEAD", env=env).decode().strip()
    if head != source_sha:
        if (not allow_same_tree_merge or git(root, "rev-parse", "HEAD^{tree}", env=env)
                != git(root, "rev-parse", source_sha + "^{tree}", env=env)):
            raise ValueError("requested source is not the current checkout")
        subprocess.run(["git", "merge-base", "--is-ancestor", source_sha, head], cwd=root, env=env, check=True)
    if subprocess.run(["git", "merge-base", "--is-ancestor", base_sha, source_sha],
                      cwd=root, env=env, capture_output=True).returncode != 0:
        raise ValueError(f"base {base_sha[:12]} is not an ancestor of source {source_sha[:12]}; "
                         "merge the current base into the candidate first, then rerun "
                         "(--carry-report <last passed summary.json> reuses unaffected steps)")
    paths = changed_paths(root, base_sha, source_sha, env=env)
    return _resolve_selection(root, profile, base_sha, source_sha, paths,
                              cargo_inventory(metadata, root), runtime_inputs(root, env=env), env=env)


def _resolve_selection(root: Path, profile: str, base_sha: str, source_sha: str, paths: list[str],
                       inventory: list[dict], inputs: dict, *, env=None, selection_root: Path | None = None) -> dict:
    """Select from admitted inputs; Git stays at root, source parsing may use a private view."""
    if not paths:
        raise ValueError("empty scope is not qualifying test evidence; use --profile full for an audit")
    selection_root = root if selection_root is None else selection_root
    if profile in {"merge", "full", "release"}:
        require_qualifying_inputs(inputs)
    if profile == "health" and git(root, "rev-parse", "--verify", source_sha + "^1", env=env).decode().strip() != base_sha:
        raise ValueError("health checks a merge commit against its first parent: use --base SOURCE^1")
    # A profile-only root-manifest change selects the retuned packages as if
    # their crate roots changed: their whole suites test, consumers lint.
    selection_paths = paths
    profile_packages = profile_only_packages(root, base_sha, source_sha, inventory, env=env) if "Cargo.toml" in paths else None
    profile_roots = [crate_root_path(p, inventory, selection_root) for p in profile_packages or []]
    if profile_packages and all(profile_roots):
        selection_paths = [p for p in paths if p != "Cargo.toml"] + profile_roots
    scope, affected, reasons = classify(selection_paths, inventory)
    if selection_paths is not paths:
        reasons.append("profile-only root manifest change: owner suites of " + ", ".join(profile_packages)
                       + " (codegen keys only; semantics unchanged)")
    executable = [p for p in selection_paths if not metadata_path(p)]
    if profile == "merge" and scope in {"rust", "ui"} and executable:
        owners = [test_only_owner(selection_root, p, inventory) for p in executable]
        if all(owners):
            excluded = sorted(set(affected) - set(owners))
            scope, affected = "rust", sorted(set(owners))
            reasons.append("test-only inputs (cfg(test) modules or owner test targets): owner packages "
                           "only; consumers cannot observe them: " + ", ".join(excluded))
    if profile in {"full", "release"}:
        scope = "full"
        reasons.append("explicit full audit/release request")
    result = {"policy_version": POLICY_VERSION, "profile": profile,
              "base": base_sha, "source": source_sha,
              "tree": git(root, "rev-parse", source_sha + "^{tree}", env=env).decode().strip(),
              "paths": paths, "scope": scope, "reasons": reasons,
              "affected_packages": affected, "cargo_inventory": inventory,
              "runtime_inputs": inputs,
              "python_tests": _python_tests().select(
                  profile, [path for path in selection_paths if not metadata_path(path)],
                  inventory, UI_PACKAGES, _python_tests().available_modules(selection_root), env=env),
              "qualifies_merge": profile in {"merge", "full", "release"}}
    if scope in {"rust", "ui"}:
        result["boundary"] = boundary_selection(selection_root, selection_paths, inventory, affected)
    if profile == "health":
        result["health"] = health_selection(selection_paths, inventory)
    result["plan_sha256"] = hashlib.sha256(json.dumps(result, sort_keys=True).encode()).hexdigest()
    return result


def reuse_checks(root: Path, plan: dict, report: Path, env=None) -> dict:
    """Reuse runtime checks only for an ordered, prose-only continuation."""
    _check_reuse_context(plan, env)
    report = report.resolve()
    return reuse_checks_from_snapshot(root, plan, report, report.read_bytes(), env=env)


def reuse_checks_from_snapshot(root: Path, plan: dict, report: Path, raw: bytes, *, env=None) -> dict:
    """Validate caller-checked bytes from the resolved report path without rereading it."""
    _check_reuse_context(plan, env)
    evidence = json.loads(raw)
    if not isinstance(evidence, dict):
        raise ValueError("runtime report must be an object")
    if evidence.get("native_acceptance_opt_in") is not False:
        raise ValueError("native/external acceptance opt-in is present or unknown; runtime reuse refused")
    old_plan = evidence.get("plan")
    if old_plan is not None and not isinstance(old_plan, dict):
        raise ValueError("historical report plan must be an object")
    steps = evidence.get("steps")
    reported_inputs = evidence.get("runtime_inputs")
    if (evidence.get("schema_version") != 2 or evidence.get("mode") not in {"full", "merge", "release"}
            or evidence.get("status") != "passed" or evidence.get("exit_code") != 0
            or evidence.get("stale") is not False or evidence.get("dirty") is not False
            or not isinstance(evidence.get("start_tree"), dict)
            or evidence.get("start_tree") != evidence.get("end_tree")
            or not isinstance(steps, list) or not steps
            or any(not isinstance(s, dict) or s.get("status") != "passed" for s in steps)
            or old_plan is not None and old_plan.get("qualifies_merge") is not True
            or not isinstance(reported_inputs, dict)
            or reported_inputs.get("sha256") != plan["runtime_inputs"]["sha256"]):
        raise ValueError("runtime report is incomplete/failed/stale/partial or executable inputs changed")
    previous = evidence["commit"]
    if (not isinstance(previous, str) or re.fullmatch(r"[0-9a-f]{40}", previous) is None
            or git(root, "rev-parse", "--verify", previous + "^{commit}", env=env).decode().strip() != previous):
        raise ValueError("historical report requires a canonical source commit")
    subprocess.run(["git", "merge-base", "--is-ancestor", previous, plan["source"]], cwd=root, env=env, check=True)
    delta = changed_paths(root, previous, plan["source"], env=env)
    if not delta or any(not metadata_path(p) for p in delta):
        raise ValueError("reused runtime evidence requires a nonempty prose-only continuation")
    # The current canonical plan's inventory remains applicable because every
    # manifest, policy and executable input must be identical to the old commit.
    # Reconstruct from Git, never from the old plan's declared selection/hash.
    historical_inputs = committed_runtime_inputs(root, previous, env=env)
    if (historical_inputs["sha256"] != runtime_inputs(root, env=env)["sha256"]
            or evidence.get("runtime_inputs") != historical_inputs):
        raise ValueError("historical runtime inputs differ from committed/current executable source")
    if old_plan is not None:
        if (old_plan.get("profile") != evidence["mode"]
                or old_plan.get("source") != previous):
            raise ValueError("historical plan mode/source differs from its report")
        base = old_plan.get("base")
        if (not isinstance(base, str) or re.fullmatch(r"[0-9a-f]{40}", base) is None
                or git(root, "rev-parse", "--verify", base + "^{commit}", env=env).decode().strip() != base
                or subprocess.run(["git", "merge-base", "--is-ancestor", base, previous],
                                  cwd=root, env=env, capture_output=True).returncode != 0):
            raise ValueError("historical plan requires a canonical ancestor base")
        expected = _resolve_selection(root, evidence["mode"], base, previous,
            changed_paths(root, base, previous, env=env, include_worktree=False),
            plan["cargo_inventory"], historical_inputs, env=env)
        if old_plan != expected:
            raise ValueError("historical plan differs from source-bound selection")
    cache = evidence.get("target_cache")
    dependency = cache.get("dependency_inputs") if isinstance(cache, dict) else None
    if not isinstance(dependency, dict):
        raise ValueError("runtime report lacks guarded toolchain/dependency identity")
    result = dict(plan)
    result["reuse"] = {"report": str(report), "sha256": hashlib.sha256(raw).hexdigest(),
                       "source": previous, "dependency_inputs": dependency,
                       "native_acceptance_opt_in": False}
    result["reasons"] = [*plan["reasons"], "runtime inputs identical; metadata continuation checked separately"]
    result.pop("plan_sha256")
    result["plan_sha256"] = hashlib.sha256(json.dumps(result, sort_keys=True).encode()).hexdigest()
    return result


def _check_reuse_context(plan: dict, env) -> None:
    if plan["profile"] != "merge":
        raise ValueError("runtime reuse requires an explicit merge profile")
    if _python_tests().native_acceptance_inputs(os.environ if env is None else env):
        raise ValueError("native/external acceptance inputs require fresh checks; runtime reuse refused")
    if plan["runtime_inputs"].get("symlinks"):
        raise ValueError("runtime continuation cannot certify external repository symlink targets")


def carry_basis(root: Path, plan: dict, evidence: dict, env=None) -> dict:
    """Prove a candidate differs from a passed one only by verbatim base-advance inputs.

    The earlier candidate (merge of the PR onto an older base) passed every step.
    The new candidate merged a newer base. Results may carry only when every
    executable path changed since the earlier candidate came unmodified from the
    base advance, touches none of the PR's own paths, and is ordinary package
    source (no manifest, lockfile, toolchain, build script, tooling or unknown
    input). Returns the directly changed owner packages and the Python selection
    that those paths require; callers decide per step and rerun on any doubt.

    The caller first admits its current canonical plan and complete report steps.
    This owner reconstructs the old selection from raw committed source in a
    disposable, non-executable view. Ordinary source-only delta rules keep the
    loaded policy and Cargo inventory applicable; no historical code is run.
    """
    if plan["profile"] != "merge":
        raise ValueError("base-advance carry requires an explicit merge profile")
    if _python_tests().native_acceptance_inputs(os.environ if env is None else env):
        raise ValueError("native/external acceptance inputs require fresh checks")
    if not isinstance(evidence, dict) or not isinstance(evidence.get("plan"), dict):
        raise ValueError("carried report requires an object and historical plan")
    old = evidence["plan"]
    steps = evidence.get("steps") or []
    tree = evidence.get("start_tree")
    if (evidence.get("schema_version") != 2 or evidence.get("mode") != "merge"
            or evidence.get("status") != "passed" or evidence.get("exit_code") != 0
            or evidence.get("stale") is not False or evidence.get("dirty") is not False
            or evidence.get("native_acceptance_opt_in") is not False
            or not isinstance(tree, dict) or not tree or tree != evidence.get("end_tree")
            or evidence.get("resume") or old.get("reuse")
            or old.get("qualifies_merge") is not True or old.get("profile") != "merge"
            or not isinstance(steps, list) or not steps
            or any(not isinstance(s, dict) or s.get("status") not in {"passed", "carried"} for s in steps)):
        raise ValueError("carried report is not a complete passed merge-profile run")
    if old.get("cargo_inventory") != plan["cargo_inventory"]:
        raise ValueError("Cargo workspace inventory changed since the carried report")
    previous, previous_base = old["source"], old["base"]
    for sha in (previous, previous_base):
        if (not isinstance(sha, str) or re.fullmatch(r"[0-9a-f]{40}", sha) is None
                or git(root, "rev-parse", "--verify", sha + "^{commit}", env=env).decode().strip() != sha):
            raise ValueError("historical carry requires canonical source/base commits")
    if evidence.get("commit") != previous or tree.get("commit") != previous:
        raise ValueError("carried report does not identify its own candidate")
    for ancestor, descendant, what in ((previous_base, plan["base"], "base"),
                                       (previous, plan["source"], "candidate"),
                                       (previous_base, previous, "historical base")):
        if subprocess.run(["git", "merge-base", "--is-ancestor", ancestor, descendant],
                          cwd=root, env=env, capture_output=True).returncode != 0:
            raise ValueError(f"carried report's {what} is not an ancestor of the current {what}")
    delta = changed_paths(root, previous, plan["source"], env=env)
    executable = [p for p in delta if not metadata_path(p)]
    upstream = set(changed_paths(root, previous_base, plan["base"], env=env))
    own = set(changed_paths(root, previous_base, previous, env=env, include_worktree=False))

    def blob(revision: str, path: str) -> str | None:
        result = subprocess.run(["git", "rev-parse", "--verify", "--quiet", f"{revision}:{path}"],
                                cwd=root, env=env, capture_output=True, text=True)
        return result.stdout.strip() if result.returncode == 0 else None

    inventory = plan["cargo_inventory"]
    owners = set()
    for path in executable:
        if path in own:
            raise ValueError("candidate's own path changed since the carried report: " + path)
        if path not in upstream or blob(plan["source"], path) != blob(plan["base"], path):
            raise ValueError("change is not a verbatim base-advance input: " + path)
        if Path(path).name in CARRY_BLOCKING_NAMES or classify([path], inventory)[0] not in {"rust", "ui"}:
            raise ValueError("dependency, toolchain, build, tooling or unknown input changed: " + path)
        owner = owner_package(path, inventory)
        if owner is None:
            raise ValueError("changed input has no workspace owner: " + path)
        owners.add(owner)
    with tempfile.TemporaryDirectory(prefix="hex-ci-selection-") as directory:
        view = Path(directory)
        historical = _committed_runtime_inputs(root, previous, env=env, selection_view=view)
        if evidence.get("runtime_inputs") != historical:
            raise ValueError("historical carry inputs differ from committed source")
        expected = _resolve_selection(root, "merge", previous_base, previous, sorted(own),
                                       inventory, historical, env=env, selection_root=view)
        if old != expected:
            raise ValueError("historical carry plan differs from source-bound selection")
    return {"report_commit": previous, "report_base": previous_base,
            "delta_paths": delta, "delta_owners": sorted(owners),
            "python_tests": _python_tests().select(
                "merge", executable, inventory, UI_PACKAGES,
                _python_tests().available_modules(root), env=env)}


def check_metadata(root: Path, base: str, source: str) -> list[str]:
    """Check changed prose without pretending to automate editorial claims."""
    checked = []
    for name in changed_paths(root, base, source):
        if not metadata_path(name):
            raise ValueError("metadata-only check received executable input: " + name)
        path = root / name
        if not path.exists():  # Deleted prose still participates in the plan.
            continue
        text = path.read_text(encoding="utf-8")
        if any(line.startswith(("<<<<<<< ", ">>>>>>> ")) for line in text.splitlines()):
            raise ValueError("unresolved prose conflict: " + name)
        for target in re.findall(r"\]\(<?([^\s)>]+)>?\)", text):
            if ":" in target or target.startswith(("/", "#")):
                continue
            relative = unquote(target.split("#", 1)[0])
            destination = (path.parent / relative).resolve()
            if not destination.is_relative_to(root.resolve()) or not destination.exists():
                raise ValueError(f"broken repository link in {name}: {target}")
        checked.append(name)
    subprocess.run(["git", "diff", "--check", base, source], cwd=root, check=True)
    return checked

