"""Rust module tree, feature-gate inspection, and owner-boundary selection."""
from __future__ import annotations

import contextlib
from pathlib import Path
import re

from hex_ci.plan_policy import (
    ADDITIVE_TEST_FEATURES,
    CONTROLLER_PUBLICATION_TESTS,
    CONTROLLER_PUBLICATION_UNIT,
    CONTROLLER_SESSION_ACTION_UNIT,
    DEVICE_STORAGE_TEST_FILTERS,
    EXCLUDED_FFI_CRATES,
    excluded_crate_owners,
    INLINE_MOD_LINE,
    MOD_LINE,
    PATH_ATTRIBUTE,
    PATH_RUNTIME_CONSUMERS,
    REVIEWED_EQUIVALENT_FEATURE_CFGS,
    RUNTIME_CONSUMERS,
    SINGLE_RUN_COMPANION_FEATURES,
    TEST_ATTRIBUTE,
    TEST_CFG,
    UI_DEFAULT_LIB_UNIT_CFG,
    UI_DEFAULT_LIB_UNIT_MODULES,
    UI_DEFAULT_STANDALONE_TESTS,
    UI_EXTRA_TEST_FEATURES,
    UI_EXTRA_TEST_TARGETS,
    UI_FEATURE_EQUIVALENT_TEST_CFGS,
    UI_INTEGRATION_PAIRS,
    UI_MODULE_TEST_DEPENDENCIES,
    UI_PREFIX_COHORTS,
    UI_UNIT_COHORTS,
    UI_UNIT_FEATURES,
    UI_UNIT_HARNESS_FILES,
    UI_UNIT_HARNESS_MODULES,
    UI_UNIT_TARGETS,
    UI_UNIT_TIER_TEST_CFGS,
    WAVEFORM_PAINT_GEOMETRY_CONSUMERS,
    WAVEFORM_PAINT_GEOMETRY_TESTS,
    WAVEFORM_PAINT_GEOMETRY_UNIT,
    _RUST_STR_OR_COMMENT,
)

def metadata_path(path: str) -> bool:
    if any(
        path.startswith(str(info["prefix"]))
        for info in EXCLUDED_FFI_CRATES.values()
        if info.get("check_crate")
    ):
        return False
    return (path.endswith(".md") or path.startswith(("docs/", "research/"))) and path != "docs/changelog.json"


def owner_package(path: str, inventory: list[dict]) -> str | None:
    owners = [p for p in inventory if path.startswith(str(Path(p["manifest"]).parent) + "/")]
    owner = max(owners, key=lambda p: len(p["manifest"]), default=None)
    return None if owner is None else owner["name"]


def dependency_closure(packages: list[str], inventory: list[dict]) -> set[str]:
    """Packages plus every workspace dependency of any kind, optional or target-specific."""
    by_name = {p["name"]: p for p in inventory}
    closure = set(packages)
    pending = list(packages)
    while pending:
        package = by_name.get(pending.pop())
        for dependency in package["dependencies"] if package else ():
            if dependency["name"] in by_name and dependency["name"] not in closure:
                closure.add(dependency["name"])
                pending.append(dependency["name"])
    return closure


_MODULE_SCAN_CACHE: dict[tuple, object] | None = None
_MODULE_SCAN_CACHE_ROOT: Path | None = None


@contextlib.contextmanager
def cache_readonly_module_scans(workspace_root: Path):
    """Cache source-tree scans under one immutable workspace root (test helper).

    Only scans whose root lies inside `workspace_root` are cached; temporary
    fixtures outside that root always read fresh from disk. Disabled by default
    so live `local-ci.py` runs always read fresh on-disk state.
    """
    global _MODULE_SCAN_CACHE, _MODULE_SCAN_CACHE_ROOT
    resolved_root = workspace_root.resolve()
    previous_cache = _MODULE_SCAN_CACHE
    previous_root = _MODULE_SCAN_CACHE_ROOT
    _MODULE_SCAN_CACHE = {}
    _MODULE_SCAN_CACHE_ROOT = resolved_root
    try:
        yield _MODULE_SCAN_CACHE
    finally:
        _MODULE_SCAN_CACHE = previous_cache
        _MODULE_SCAN_CACHE_ROOT = previous_root


def _package_feature_gated(
    directory: Path, package_name: str, features: tuple[str, ...], has_unit_tier: bool
) -> bool:
    resolved_dir = directory.resolve()
    cache_key = None
    if (_MODULE_SCAN_CACHE is not None and _MODULE_SCAN_CACHE_ROOT is not None
            and resolved_dir.is_relative_to(_MODULE_SCAN_CACHE_ROOT)):
        cache_key = ("single_run", resolved_dir, package_name, features, has_unit_tier)
        if cache_key in _MODULE_SCAN_CACHE:
            return bool(_MODULE_SCAN_CACHE[cache_key])
    needles = tuple(f'feature = "{feature}"' for feature in features)
    unit_sources = UI_DEFAULT_LIB_UNIT_MODULES if package_name == "hex-ui" else {}
    check_companion = package_name == "hex-ui" and has_unit_tier
    companion = 'feature = "ui-unit-tier"'
    gated = False
    for source in directory.rglob("*.rs"):
        if not source.is_file():
            continue
        relative = source.relative_to(directory)
        # Examples are not executed by unit/module test runs and stay checked
        # in default configuration by affected-clippy (Pulse #8985).
        if relative.parts and relative.parts[0] == "examples":
            continue
        in_src = check_companion and len(relative.parts) > 1 and relative.parts[0] == "src"
        text = source.read_text(errors="replace")
        if not any(needle in text for needle in needles) and (not in_src or companion not in text):
            continue
        rel = relative.as_posix()
        equivalent = REVIEWED_EQUIVALENT_FEATURE_CFGS.get((package_name, rel))
        for line in text.splitlines():
            stripped = line.strip()
            if ("not(" in line and any(needle in line for needle in needles)
                    and (stripped != UI_DEFAULT_LIB_UNIT_CFG or rel not in unit_sources)
                    and stripped != equivalent):
                gated = True
                break
            if (in_src and companion in line
                    and stripped not in UI_UNIT_TIER_TEST_CFGS
                    and stripped != equivalent):
                gated = True
                break
        if gated:
            break
    if cache_key is not None:
        _MODULE_SCAN_CACHE[cache_key] = gated
    return gated


def single_run_packages(root: Path, affected: list[str], inventory: list[dict]) -> dict[str, str]:
    """Affected packages with a reviewed additive feature test configuration.

    An unreviewed negative gate in Rust `src/` or `tests/` keeps both default
    and feature runs. Non-tested `examples/` and explicitly reviewed equivalent
    fallbacks remain linted in default configuration by `affected-clippy`.
    """
    selected = {}
    for package in inventory:
        reviewed = ADDITIVE_TEST_FEATURES.get(package["name"])
        if package["name"] not in affected or not reviewed:
            continue
        companions = SINGLE_RUN_COMPANION_FEATURES.get(package["name"], frozenset())
        declared = set(package["features"]) - {"default"} - companions
        if not declared or not declared.issubset(reviewed):
            continue
        features = tuple(sorted(declared))
        directory = root / Path(package["manifest"]).parent
        if not _package_feature_gated(
            directory, package["name"], features, "ui-unit-tier" in package["features"]
        ):
            selected[package["name"]] = ",".join(features)
    return selected


def _scan_module_declarations(source_root: Path) -> tuple[bool, dict[Path, list[tuple[Path, list[str]]]]]:
    resolved_root = source_root.resolve()
    cache_key = None
    if (_MODULE_SCAN_CACHE is not None and _MODULE_SCAN_CACHE_ROOT is not None
            and resolved_root.is_relative_to(_MODULE_SCAN_CACHE_ROOT)):
        cache_key = ("declarations", resolved_root)
        if cache_key in _MODULE_SCAN_CACHE:
            return _MODULE_SCAN_CACHE[cache_key]
    declaration = re.compile(r"(pub(\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
    path_attribute = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
    found: dict[Path, list[tuple[Path, list[str]]]] = {}
    has_include = False
    for parent in sorted(f for f in source_root.rglob("*.rs") if f.is_file()):
        text = parent.read_text(errors="replace")
        if "include!(" in text:
            has_include = True
        lines = text.splitlines()
        parent_resolved = parent.resolve()
        for index, line in enumerate(lines):
            match = declaration.fullmatch(line.rstrip())
            if not match:
                continue
            attributes = []
            cursor = index - 1
            while cursor >= 0 and lines[cursor].startswith(("#[", "//")):
                attributes.append(lines[cursor].strip())
                cursor -= 1
            name = match.group(3)
            explicit = next((path_attribute.fullmatch(a).group(1) for a in attributes
                             if path_attribute.fullmatch(a)), None)
            if explicit:
                targets = [parent.parent / explicit]
            else:
                base = parent.parent if parent.name in {"mod.rs", "lib.rs", "main.rs"} else parent.with_suffix("")
                targets = [base / f"{name}.rs", base / name / "mod.rs"]
            for target in targets:
                found.setdefault(target.resolve(), []).append((parent_resolved, attributes))
    result = (has_include, found)
    if cache_key is not None:
        _MODULE_SCAN_CACHE[cache_key] = result
    return result


def module_declarations(source_root: Path) -> dict[Path, list[tuple[Path, list[str]]]]:
    """Map each declared module file to (declaring file, attributes) pairs.

    Only top-level `mod NAME;` lines (no indentation) are indexed; `#[path]` is
    resolved relative to the declaring file's directory, as rustc does outside
    inline modules. Declarations nested in inline modules are not indexed, so
    their files stay unproven rather than misattributed.
    """
    _, found = _scan_module_declarations(source_root)
    return {
        target: [(parent, list(attributes)) for parent, attributes in entries]
        for target, entries in found.items()
    }


def _brace_delta(line: str) -> int:
    cleaned = _RUST_STR_OR_COMMENT.sub("", line)
    return cleaned.count("{") - cleaned.count("}")


def _scan_source_modules(
    source_root: Path, *, workspace_root: Path | None = None
) -> tuple[dict[Path, str], frozenset[str]] | None:
    """Walk reachable crate modules once, collecting module paths and tested subtrees."""
    resolved_source = source_root.resolve()
    resolved_workspace = None if workspace_root is None else workspace_root.resolve()
    cache_key = None
    if (_MODULE_SCAN_CACHE is not None and _MODULE_SCAN_CACHE_ROOT is not None
            and resolved_source.is_relative_to(_MODULE_SCAN_CACHE_ROOT)):
        cache_key = ("modules", resolved_source, resolved_workspace)
        if cache_key in _MODULE_SCAN_CACHE:
            return _MODULE_SCAN_CACHE[cache_key]
    root_files: list[Path] = []
    for name in ("lib.rs", "main.rs"):
        candidate = source_root / name
        if candidate.is_file():
            root_files.append(candidate.resolve())
    bin_dir = source_root / "bin"
    if bin_dir.is_dir():
        for entry in sorted(bin_dir.iterdir()):
            if entry.is_file() and entry.suffix == ".rs":
                root_files.append(entry.resolve())
            elif entry.is_dir() and (entry / "main.rs").is_file():
                root_files.append((entry / "main.rs").resolve())
    if not root_files:
        if cache_key is not None:
            _MODULE_SCAN_CACHE[cache_key] = None
        return None
    root_set = frozenset(root_files)
    paths: dict[Path, str] = {r: "" for r in root_files}
    tested_subtrees: set[str] = set()
    pending = list(reversed(root_files))
    while pending:
        parent = pending.pop()
        text = parent.read_text(errors="replace")
        if "include!(" in text:
            if cache_key is not None:
                _MODULE_SCAN_CACHE[cache_key] = None
            return None
        if TEST_ATTRIBUTE.search(text):
            ancestor = paths[parent]
            while ancestor:
                tested_subtrees.add(ancestor)
                ancestor = ancestor.rpartition("::")[0]
        lines = text.splitlines()
        depth = 0
        inline_mods: list[tuple[int, str]] = []
        base = parent.parent if (parent in root_set or parent.name == "mod.rs") else parent.with_suffix("")
        for index, line in enumerate(lines):
            stripped = line.strip()
            inline_match = INLINE_MOD_LINE.match(stripped)
            match = MOD_LINE.fullmatch(stripped)
            if match:
                attributes, cursor = [], index - 1
                while cursor >= 0 and lines[cursor].lstrip().startswith(("#[", "//")):
                    attributes.append(lines[cursor].strip())
                    cursor -= 1
                name = match.group(3)
                explicit = next((PATH_ATTRIBUTE.fullmatch(a).group(1) for a in attributes
                                 if PATH_ATTRIBUTE.fullmatch(a)), None)
                inline_parts = [mod_name for _, mod_name in inline_mods]
                mod_dir = base.joinpath(*inline_parts) if inline_parts else base
                if explicit:
                    targets = ([mod_dir / explicit, parent.parent / explicit]
                               if inline_parts else [parent.parent / explicit])
                else:
                    targets = [mod_dir / f"{name}.rs", mod_dir / name / "mod.rs"]
                targets = [t.resolve() for t in targets]
                if resolved_workspace is not None and any(not t.is_relative_to(resolved_workspace) for t in targets):
                    raise ValueError("source module path escapes the verified workspace")
                target = next((t for t in targets if t.is_file()), None)
                if target is not None and target not in paths:
                    parts = [p for p in (paths[parent], *inline_parts, name) if p]
                    paths[target] = "::".join(parts)
                    pending.append(target)
            depth_before = depth
            depth = max(0, depth + _brace_delta(line))
            if inline_match and depth > depth_before:
                inline_mods.append((depth_before, inline_match.group(3)))
            while inline_mods and depth <= inline_mods[-1][0]:
                inline_mods.pop()
    result = (paths, frozenset(tested_subtrees))
    if cache_key is not None:
        _MODULE_SCAN_CACHE[cache_key] = result
    return result


def module_paths(source_root: Path, *, workspace_root: Path | None = None) -> dict[Path, str] | None:
    """Rust module path of every file reachable from the crate root.

    Walks top-level `mod NAME;` declarations from lib.rs (or main.rs), resolving
    `#[path]` as rustc does. Returns None when the crate includes source text
    (`include!`), so a module filter can never miss included tests.
    """
    scan = _scan_source_modules(source_root, workspace_root=workspace_root)
    return None if scan is None else dict(scan[0])


def doc_example_owners(root: Path, paths: list[str], inventory: list[dict]) -> list[str]:
    """Owners whose changed Rust files carry doc examples (fenced code in doc comments)."""
    owners = set()
    for path in paths:
        file = root / path
        if not path.endswith(".rs") or not file.is_file():
            continue
        if any(line.lstrip().startswith(("///", "//!")) and "```" in line
               for line in file.read_text(errors="replace").splitlines()):
            owner = owner_package(path, inventory)
            if owner:
                owners.add(owner)
    return sorted(owners)


from hex_ci.plan_module_filters import module_test_filters  # noqa: E402, F401


def test_only_owner(root: Path, path: str, inventory: list[dict]) -> str | None:
    """Owner of a Rust file no other package can observe, or None when unproven.

    Integration tests, benches and examples are owner-only targets. A `src/`
    file qualifies only when every declaration of it is directly preceded by
    `#[cfg(test)]` or `#[cfg(all(test, …))]`, or lives in a file that itself
    qualifies. `any(`/`not(` conditions, `include!(` in the package, missing,
    undeclared or inline-nested files are not proven and keep consumers.
    """
    owner = owner_package(path, inventory)
    package = next((p for p in inventory if p["name"] == owner), None)
    if package is None or not path.endswith(".rs") or path.endswith("/build.rs"):
        return None
    directory = root / Path(package["manifest"]).parent
    file = (root / path).resolve()
    if not file.is_file():
        return None
    relative = file.relative_to(directory.resolve())
    if relative.parts[0] in {"tests", "benches", "examples"}:
        return owner
    if relative.parts[0] != "src":
        return None
    source_root = directory / "src"
    has_include, declarations = _scan_module_declarations(source_root)
    if has_include:
        return None

    def gated(module: Path, seen: frozenset) -> bool:
        uses = declarations.get(module, [])
        if not uses or module in seen:
            return False
        return all(any(TEST_CFG.fullmatch(a) and "any(" not in a and "not(" not in a for a in attributes)
                   or gated(parent, seen | {module}) for parent, attributes in uses)

    return owner if gated(file, frozenset()) else None


def ui_standalone_unit_targets(root: Path, paths: list[str], package: dict) -> dict[str, list[str]]:
    """Route only reviewed standalone test inputs without expanding source-owner cohorts."""
    directory = Path(package["manifest"]).parent
    roots = {f"tests/{target}.rs": target for target in (*UI_DEFAULT_STANDALONE_TESTS, *UI_UNIT_FEATURES)}
    selected: dict[str, set[str]] = {}
    whole_targets = set()
    for path in paths:
        relative_path = Path(path)
        file = root / relative_path
        if not relative_path.is_relative_to(directory) or file.is_symlink() or not file.is_file():
            return {}
        relative = relative_path.relative_to(directory).as_posix()
        target = roots.get(relative) or UI_UNIT_HARNESS_FILES.get(relative)
        if target is not None:
            whole_targets.add(target)
            continue
        filters = UI_UNIT_HARNESS_MODULES.get(relative)
        if filters is None:
            return {}
        for name in filters:
            selected.setdefault(UI_UNIT_TARGETS[name], set()).add(name)
    for target in whole_targets:
        selected[target] = set()
    for target in selected:
        matches = [entry for entry in package["targets"] if entry.get("name") == target and entry["kind"] == ["test"]]
        feature = UI_UNIT_FEATURES.get(target)
        expected_features = {feature} if feature else set()
        if len(matches) != 1 or matches[0].get("src_path") != f"tests/{target}.rs":
            return {}
        if (set(matches[0].get("required-features", ())) != expected_features
                or expected_features - package["features"].keys()):
            return {}
    return {target: sorted(filters) for target, filters in sorted(selected.items())}


def boundary_selection(root: Path, paths: list[str], inventory: list[dict], affected: list[str]) -> dict:
    """Narrow only reviewed runtime relationships; Cargo closure remains the lint boundary.

    Compressor state/DSP uses the unchanged Lattice host interfaces. Its real
    registry, session revision, callback/allocation, persistence and panel tests
    cover the dynamic path that Cargo edges cannot name. Other device modules,
    registration, host APIs, macros and build inputs retain package coverage.
    This is a reviewed ownership rule, not inference from diff size or signatures.
    """
    executable = [p for p in paths if not metadata_path(p)]
    names = {p["name"] for p in inventory}
    missing = {consumer for owner in affected for consumer in RUNTIME_CONSUMERS.get(owner, set())} - names
    if missing:
        raise ValueError("reviewed runtime consumers missing from Cargo inventory: " + ", ".join(sorted(missing)))
    path_consumers = set().union(*(PATH_RUNTIME_CONSUMERS.get(path, set()) for path in executable))
    missing = path_consumers - (names & set(affected))
    if missing:
        raise ValueError("reviewed path consumers missing from affected packages: " + ", ".join(sorted(missing)))
    compressor = {"crates/hex-devices/src/compressor.rs", "crates/hex-devices/src/compressor/tests.rs"}
    # hex-sandbox and hex-ui-kit have no compressor code, fixtures or tests;
    # both are linted with every other Cargo consumer.
    known_consumers = {"hex-devices", "hex-engine", "hex-audio", "hex-ui", "hex-ui-kit", "hex-storage",
                       "hex-desktop", "hex-cli", "hex-export", "hex-session", "hex-media", "hex-stream",
                       "hex-sandbox", "hex-editor-backend", "hex-native-audio", "hex-ui-model"}
    # Derive reviewed consumer features from the authoritative reviewed feature
    # registries so new reviewed test-support features don't silently disable
    # the compressor boundary, while any unreviewed feature still widens it.
    reviewed_features = {
        name: set(ADDITIVE_TEST_FEATURES.get(name, ())) | set(SINGLE_RUN_COMPANION_FEATURES.get(name, ()))
        for name in known_consumers
    }
    reviewed_features["hex-sandbox"] |= {"ui-test-support"}
    reviewed_features["hex-ui-kit"] |= {"ui-test-support"}
    narrow = bool(executable) and set(executable) <= compressor and set(affected) <= known_consumers
    narrow = narrow and all(set(p["features"]) <= reviewed_features.get(p["name"], set())
                            for p in inventory if p["name"] in affected)
    if narrow:
        # Macro exports/includes can introduce consumers not represented by the
        # reviewed runtime relationship. Never try to parse Rust with a regex.
        narrow = all((root / p).is_file() and not any(token in (root / p).read_text()
                     for token in ("macro_rules!", "macro_export", "include!", "include_str!", "include_bytes!", "#[path"))
                     for p in compressor)
    tests = []
    if narrow:
        tests = [
            {"package": "hex-devices", "lib": True, "filter": "compressor::"},
            {"package": "hex-engine", "lib": True, "filter": "compressor"},
            {"package": "hex-engine", "test": "devices_and_automation", "filter": "device_chain::"},
            {"package": "hex-storage", "lib": True, "filter": "compressor"},
            {"package": "hex-audio", "lib": True, "filter": "compressor", "features": "allocation-probe"},
            {"package": "hex-audio", "test": "device_comparison", "filter": "", "features": "allocation-probe"},
            {"package": "hex-audio", "test": "allocation_probe_calibration", "filter": "", "features": "allocation-probe"},
            {"package": "hex-ui", "lib": True, "filter": "compressor", "features": "ui-test-support"},
        ]
    tested = owner_test_packages(paths, inventory, affected)
    # Only owners of changed files get module filters; a runtime consumer tested
    # on another owner's behalf has no changed file and keeps its whole suite.
    single_run = {} if narrow else single_run_packages(root, tested, inventory)
    standalone = {}
    if tested == ["hex-ui"] and single_run.get("hex-ui") == "ui-test-support":
        package = next(p for p in inventory if p["name"] == "hex-ui")
        standalone = ui_standalone_unit_targets(root, executable, package)
    module_filters = {} if narrow or standalone else module_test_filters(root, paths, inventory, tested)
    excluded_ffi = sorted(
        key for key, info in EXCLUDED_FFI_CRATES.items()
        if (not narrow and info.get("trigger_on_owner", True)
            and any(owner in tested for owner in excluded_crate_owners(info)))
        or any(p.startswith(str(info["prefix"])) for p in executable)
    )
    return {"kind": "compressor" if narrow else "packages", "tests": tests,
            "module_filters": module_filters,
            **({"ui_standalone_unit_targets": standalone} if standalone else {}),
            **({"excluded_ffi_crates": excluded_ffi} if excluded_ffi else {}),
            "doc_example_owners": doc_example_owners(root, paths, inventory),
            "test_packages": [] if narrow else tested,
            "single_run": single_run,
            "lint_packages": affected,
            "excluded_behavior_packages": sorted(set(affected) - {t["package"] for t in tests}) if narrow else [],
            "excluded_configurations": (["unrelated instrument/export and whole UI/audio suites: compressor-only implementation; unchanged shared host/registration/build inputs"] if narrow else []),
            "excluded_packages": sorted({p["name"] for p in inventory} - set(affected)),
            "rationale": ("unchanged host interfaces/registration; real compressor host, history, allocation, save/reopen and UI consumers; other device behavior omitted; all Cargo consumers linted"
                          if narrow else "owner packages and reviewed runtime consumers test in every configuration; every transitive Cargo consumer compiles and lints; consumer suites rely on the owner's boundary tests")}


def owner_test_packages(paths: list[str], inventory: list[dict], affected: list[str]) -> list[str]:
    """Packages whose test suites a merge runs: the boundary owners.

    The owning crate's tests guard its public contract. Cargo consumers still
    compile and lint against it, but their suites are not rerun: a consumer
    regression is a missing owner boundary test, fixed there (user policy,
    1 November 2026). Reviewed runtime consumers without a Cargo edge test too.
    A manifest or build-script change can alter how consumers build, so it keeps
    the whole affected closure.
    """
    executable = [p for p in paths if not metadata_path(p)]
    if any(p.endswith(("Cargo.toml", "/build.rs")) for p in executable):
        return sorted(affected)
    owners = {owner for p in executable if (owner := owner_package(p, inventory))}
    owners |= {
        owner for p in executable
        for info in EXCLUDED_FFI_CRATES.values()
        if p.startswith(str(info["prefix"]))
        for owner in excluded_crate_owners(info)
    }
    owners |= {consumer for owner in set(owners) for consumer in RUNTIME_CONSUMERS.get(owner, set())}
    owners |= set().union(*(PATH_RUNTIME_CONSUMERS.get(path, set()) for path in executable))
    tested = sorted(owners & set(affected))
    return tested or sorted(affected)

