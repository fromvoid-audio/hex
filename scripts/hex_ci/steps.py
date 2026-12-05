"""Step definitions, test-command builders, merge timing budgets, and carry decisions."""
from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import threading
import time

from hex_ci.plan_policy import UI_EXTRA_TEST_FEATURES, UI_UNIT_FEATURES

GIB = 1024 ** 3
DEFAULT_FULL_MIN_FREE_BYTES = 2 * GIB

_facade = None


def bind_facade(module) -> None:
    global _facade
    _facade = module


def _ci_plan():
    if _facade is not None and hasattr(_facade, "ci_plan"):
        return _facade.ci_plan
    import ci_plan as _cp
    return _cp


def _full_steps():
    if _facade is not None and hasattr(_facade, "FULL_STEPS"):
        return _facade.FULL_STEPS
    return FULL_STEPS


@contextmanager
def terminal_progress(label: str, *, announce: bool = True):
    """Show activity only around work whose child output is captured/logged.

    Callers must not print or inherit subprocess terminal output in this scope.
    Redirected stdout or stderr gets one plain stage line and no worker thread.
    """
    stream = sys.stderr
    if not (sys.stdout.isatty() and stream.isatty()):
        if announce:
            print(f"{label}...", file=stream, flush=True)
        yield
        return

    stopped = threading.Event()

    def draw(frame: str) -> None:
        # Leave a spare column so a narrow/resized terminal never wraps frames.
        width = max(1, shutil.get_terminal_size().columns - 1)
        stream.write(f"\r\033[2K{(frame + ' ' + label)[:width]}")
        stream.flush()

    def animate() -> None:
        frames = "/-\\|"
        index = 0
        while not stopped.wait(0.1):
            try:
                draw(frames[index % len(frames)])
            except (OSError, ValueError):
                # A display error must not replace the actual subprocess result.
                return
            index += 1

    worker = threading.Thread(target=animate, name="hex-terminal-progress")
    try:
        draw("|")
        worker.start()
        yield
    finally:
        stopped.set()
        try:
            if worker.ident is not None:
                worker.join()
        finally:
            try:
                stream.write("\r\033[2K")
                stream.flush()
            except (OSError, ValueError):
                pass


@dataclass(frozen=True)
class Step:
    """A check with a 1–100 character ASCII ID starting with a letter or digit.

    Remaining characters may be letters, digits, underscores or hyphens.
    The runner validates the entire plan before executing any command. IDs are
    used verbatim in numbered log basenames; the index keeps repeated IDs distinct.
    """

    step_id: str
    argv: tuple[str, ...]
    uses_cargo_target: bool = False
    requires_tests: bool = False


QUICK_STEPS = (
    Step("changelog", ("python3", "scripts/changelog.py", "validate", "--if-present")),
    Step("architecture", ("python3", "scripts/check-architecture.py")),
    Step("gpui-patch", ("python3", "scripts/check-gpui-patch.py")),
    Step("cpal-patch", ("python3", "scripts/check-cpal-patch.py")),
    Step("xattr-patch", ("python3", "scripts/check-xattr-compat.py", "--provenance-only")),
    Step("dependency-patches", ("python3", "scripts/check-dependency-patches.py")),
    Step("ui-style", ("python3", "scripts/check-ui-style.py")),
    Step("device-layout", ("python3", "scripts/check-device-layout.py")),
    Step("format", ("cargo", "fmt", "--all", "--check")),
)

# One source of truth schedules every feature-gated UI unit binary in full,
# health and whole-package plans. Preserve the established piano step ID.
def ui_unit_label(target: str) -> str:
    return "piano" if target == "unit_piano_roll" else target.removeprefix("unit_").replace("_", "-")


UI_UNIT_STEPS = tuple(
    Step(f"ui-{ui_unit_label(target)}-unit-tests",
         ("cargo", "test", "-p", "hex-ui", "--features", feature, "--test", target, "--locked"))
    for target, feature in UI_UNIT_FEATURES.items()
)
UI_UNIT_STEP_IDS = frozenset(step.step_id for step in UI_UNIT_STEPS)

UI_FEATURE_TARGET_STEPS = (
    *(Step(f"ui-{target.replace('_', '-')}-tests",
           ("cargo", "test", "-p", "hex-ui", "--features", feature,
            "--test", target, "--locked"), requires_tests=True)
      for target, feature in UI_EXTRA_TEST_FEATURES.items()),
    Step("ui-feature-doctests",
         ("cargo", "test", "-p", "hex-ui", "--features", "ui-test-support", "--doc", "--locked")),
)
UI_FEATURE_TARGET_STEP_IDS = frozenset(step.step_id for step in UI_FEATURE_TARGET_STEPS)

# Cheap failures should stop before self-tests; keep every configuration once.
FULL_STEPS = (
    *QUICK_STEPS,
    Step(
        "runner-tests",
        ("python3", "-m", "unittest", "discover", "-s", "scripts/tests", "-p", "test_*.py"),
        uses_cargo_target=True,
    ),
    Step("dependency-future-lints", ("python3", "scripts/check-dependency-future-lints.py"), uses_cargo_target=True),
    Step("workspace-tests", ("cargo", "test", "--workspace", "--locked")),
    Step("mts-esp-master-tests", ("cargo", "test", "--manifest-path", "third_party/mts-esp-master/Cargo.toml", "--locked"), requires_tests=True),
    Step("hex-shm-ring-tests", ("cargo", "test", "--manifest-path", "third_party/hex-shm-ring/Cargo.toml", "--locked"), requires_tests=True),
    Step("hex-device-abi-tests", ("cargo", "test", "-p", "hex-device-abi", "--locked"), requires_tests=True),
    Step("third-party-excluded-clippy", ("python3", "scripts/check-third-party.py"), uses_cargo_target=True),
    Step("prepared-export-instrument-tests", ("cargo", "test", "-p", "hex-export", "--features", "instrument-test-support", "--locked")),
    Step("ui-feature-tests", ("cargo", "test", "-p", "hex-ui", "--lib", "--features", "ui-test-support", "--locked")),
    *UI_FEATURE_TARGET_STEPS,
    *UI_UNIT_STEPS,
    Step("sandbox-unit-tests", ("cargo", "test", "-p", "hex-ui-kit", "--locked"), requires_tests=True),
    Step("device-gallery-tests", ("cargo", "test", "-p", "hex-sandbox", "--features", "ui-test-support", "--locked")),
    Step("audio-allocation-probe", ("cargo", "test", "-p", "hex-audio", "-p", "hex-plugin-host", "--features", "allocation-probe", "--locked")),
    # Native fixtures serialize on hex-desktop's process-wide output lease;
    # disjoint test processes each own one, so their chains run concurrently.
    Step("desktop-allocation-probe", ("python3", "scripts/test_shards.py", "--shards", "4", "--",
                                      "cargo", "test", "-p", "hex-desktop", "--features", "allocation-probe", "--locked")),
    Step("desktop-ui-tests", ("cargo", "test", "-p", "hex-desktop", "--lib", "--features", "ui-test-support",
                              "--locked", "--",
                              "native_audio::tests::resident_preview::browser_limiter_insertion",
                              "native_audio::tests::sampler::")),
    Step("stream-allocation-probe", ("cargo", "test", "-p", "hex-stream", "--features", "allocation-probe", "--locked")),
    Step("workspace-clippy", ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
    Step("prepared-export-instrument-clippy", ("cargo", "clippy", "-p", "hex-export", "--all-targets", "--features", "instrument-test-support", "--locked", "--", "-D", "warnings")),
    Step("ui-feature-clippy", ("cargo", "clippy", "-p", "hex-ui", "--all-targets", "--features", "ui-test-support", "--locked", "--", "-D", "warnings")),
    Step("desktop-ui-clippy", ("cargo", "clippy", "-p", "hex-desktop", "--all-targets", "--features", "ui-test-support", "--locked", "--", "-D", "warnings")),
    Step("ui-unit-clippy", ("cargo", "clippy", "-p", "hex-ui", "--all-targets", "--features", "ui-unit-tier", "--locked", "--", "-D", "warnings")),
    Step("audio-feature-clippy", ("cargo", "clippy", "-p", "hex-audio", "-p", "hex-desktop", "-p", "hex-plugin-host", "--all-targets", "--features", "allocation-probe", "--locked", "--", "-D", "warnings")),
    Step("vst3-sdk-clippy", ("cargo", "clippy", "-p", "hex-audio", "-p", "hex-plugin-host", "--all-targets", "--features", "vst3-sdk-tests", "--locked", "--", "-D", "warnings")),
    Step("stream-feature-clippy", ("cargo", "clippy", "-p", "hex-stream", "--all-targets", "--features", "allocation-probe", "--locked", "--", "-D", "warnings")),
    Step("desktop-build", ("cargo", "build", "-p", "hex-desktop", "--locked")),
)


# Packages containing process-wide static Mutex fixtures (NATIVE_FIXTURE in
# hex-desktop, serial_output() in hex-audio, CHECKPOINT_GATE in hex-session).
# When cargo-nextest is unavailable, fallback execution shards these crates via
# scripts/test_shards.py so concurrent tests do not serialize inside one process.
MUTEX_SHARDED_PACKAGES = frozenset({"hex-desktop", "hex-audio", "hex-session"})


def runs_rust_tests(argv: tuple[str, ...]) -> bool:
    """Plain `cargo test`, `cargo nextest run`, or the same run via `test_shards.py`."""
    return (argv[:2] == ("cargo", "test")
            or argv[:3] == ("cargo", "nextest", "run")
            or argv[:2] == ("python3", "scripts/test_shards.py"))


def nextest_argv(
    argv: tuple[str, ...],
    *,
    requires_tests: bool = True,
    unit_tier: bool = False,
) -> tuple[str, ...] | None:
    """Translate an eligible `cargo test` or `test_shards.py` argv to `cargo nextest run`.

    Doctests (`--doc`) return None because cargo-nextest does not execute doctests.
    """
    profile_args = ("--profile", "unit") if unit_tier else ()
    if argv[:2] == ("python3", "scripts/test_shards.py"):
        if "--" not in argv:
            return None
        split = argv.index("--")
        shard_opts = argv[2:split]
        inner = argv[split + 1:]
        if inner[:2] != ("cargo", "test") or "--doc" in inner:
            return None
        allow_empty = "--allow-empty" in shard_opts
        filters: list[str] = []
        skips: list[str] = []
        i = 0
        while i < len(shard_opts):
            opt = shard_opts[i]
            if opt == "--filter" and i + 1 < len(shard_opts):
                filters.append(shard_opts[i + 1])
                i += 2
            elif opt == "--skip" and i + 1 < len(shard_opts):
                skips.append(shard_opts[i + 1])
                i += 2
            else:
                i += 1
        no_tests = "--no-tests=pass" if (allow_empty or not requires_tests) else "--no-tests=fail"
        tail: list[str] = list(filters)
        for skip in skips:
            tail.extend(("--skip", skip))
        return ("cargo", "nextest", "run", *profile_args, no_tests, *inner[2:],
                *(("--", *tail) if tail else ()))
    if argv[:2] != ("cargo", "test"):
        return None
    if "--" in argv:
        split = argv.index("--")
        cargo_args = argv[2:split]
        test_args = argv[split + 1:]
    else:
        cargo_args = argv[2:]
        test_args = ()
    if "--doc" in cargo_args or "--no-run" in cargo_args:
        return None
    if any(flag in test_args for flag in ("--list", "--format")):
        return None
    no_tests = "--no-tests=fail" if requires_tests else "--no-tests=pass"
    return ("cargo", "nextest", "run", *profile_args, no_tests, *cargo_args,
            *(("--", *test_args) if test_args else ()))


def sharded_fallback_argv(
    argv: tuple[str, ...],
    *,
    requires_tests: bool = True,
    shards: int = 4,
) -> tuple[str, ...] | None:
    """Wrap single-package Mutex-heavy `cargo test` commands with `test_shards.py`."""
    if argv[:2] != ("cargo", "test"):
        return None
    if "--" in argv:
        split = argv.index("--")
        cargo_args = argv[2:split]
        test_args = argv[split + 1:]
    else:
        cargo_args = argv[2:]
        test_args = ()
    if any(flag in cargo_args for flag in ("--doc", "--no-run", "--workspace")):
        return None
    if any(arg.startswith("-") for arg in test_args):
        return None
    pkgs = [cargo_args[i + 1] for i in range(len(cargo_args) - 1) if cargo_args[i] == "-p"]
    if len(pkgs) != 1 or pkgs[0] not in MUTEX_SHARDED_PACKAGES:
        return None
    shard_flags: list[str] = ["--shards", str(shards)]
    if not requires_tests:
        shard_flags.append("--allow-empty")
    for flt in test_args:
        shard_flags.extend(("--filter", flt))
    return ("python3", "scripts/test_shards.py", *shard_flags, "--", "cargo", "test", *cargo_args)


def _parse_rust_passed_counts(text: str) -> list[int]:
    """Extract passing Rust test counts from either `cargo nextest` or libtest logs."""
    nextest_summaries = re.findall(
        r"^\s*Summary \[\s*\d+(?:\.\d+)?s\] \d+ tests? run: (\d+) passed([^\n]*)$",
        text,
        re.MULTILINE,
    )
    if nextest_summaries:
        return [
            int(passed) for passed, rest in nextest_summaries
            if not re.search(r"\b(?:failed|timed out|aborted)\b", rest)
        ]
    return [int(n) for n in re.findall(r"test result: ok\. (\d+) passed;", text)]


def log_timing_estimates(text: str, duration: float) -> dict[str, float | None]:
    """Diagnostic wall estimates from Cargo/harness logs, never qualification evidence.

    Cargo's Finished duration includes its build phase, not just compiler CPU.
    Rounded or nested harness output can overlap; do not invent a negative residual.
    """
    build = [3600 * float(h or 0) + 60 * float(m or 0) + float(s)
             for h, m, s in re.findall(
                 r"^\s*Finished [^\n]* in (?:(\d+)h )?(?:(\d+)m )?(\d+(?:\.\d+)?)s", text, re.MULTILINE)]
    nextest_rust = [float(s) for s in re.findall(
        r"^\s*Summary \[\s*(\d+(?:\.\d+)?)s\] \d+ tests? run:", text, re.MULTILINE)]
    rust = nextest_rust if nextest_rust else [
        float(s) for s in re.findall(r"^test result: [^\n]*finished in (\d+(?:\.\d+)?)s", text, re.MULTILINE)]
    python = [float(s) for s in re.findall(r"^Ran \d+ tests? in (\d+(?:\.\d+)?)s", text, re.MULTILINE)]
    result = {name: sum(values) if values and math.isfinite(sum(values)) else None
              for name, values in (("cargo_build_phase_seconds", build),
                                   ("rust_harness_seconds", rust), ("python_harness_seconds", python))}
    known = sum(value for value in result.values() if value is not None)
    result["unclassified_seconds"] = round(duration - known, 6) if known <= duration else None
    return result


# Merge budgets:
# - Total merge verification (including preflight, build, Clippy, and tests):
#   <= 180s (3 minutes) so work lands on a ~15-minute cadence.
# - Test execution excluding build phase: <= 60s (owner-boundary policy).
# - Pure unit-tier test execution: < 1.0s per step.
# Exceeding a budget prints a warning with phase/step breakdown; it does not
# fail an otherwise green merge (record recurring overruns in Pulse).
MERGE_TEST_BUDGET_SECONDS = 60.0
MERGE_TOTAL_BUDGET_SECONDS = 180.0
UNIT_TEST_BUDGET_SECONDS = 1.0


# Pure unit-tier workspace crates whose default `affected-tests` suite must
# remain under the < 1.0s unit budget even when a crate root edit triggers a
# whole-package run instead of `module-tests-<pkg>`.
PURE_UNIT_CRATES = frozenset({
    "hex-diagnostics",
    "hex-dsp",
    "hex-lattice-contract",
    "hex-library",
    "hex-midi",
    "hex-mts",
    "hex-plugin-state",
    "hex-preferences",
    "hex-project",
    "hex-text",
    "hex-tuning",
    "hex-ui-kit",
    "hex-ui-model",
})


def _is_unit_tier_step(step_id: str, argv: tuple[str, ...]) -> bool:
    """True for pure unit-tier test steps subject to the < 1.0s execution budget."""
    if (step_id.startswith("ui-unit-") or step_id in UI_UNIT_STEP_IDS
            or step_id in {"ui-default-lib-unit-tests", "ui-default-standalone-tests", "sandbox-unit-tests"}
            or step_id.startswith("module-tests-")):
        return True
    if not runs_rust_tests(argv):
        return False
    if step_id == "affected-tests" and "--doc" not in argv:
        packages = [argv[i + 1] for i, arg in enumerate(argv[:-1]) if arg == "-p"]
        if packages and all(pkg in PURE_UNIT_CRATES for pkg in packages):
            return True
    return any(
        argv[i + 1].startswith("unit_") for i, arg in enumerate(argv[:-1]) if arg == "--test"
    )


def merge_test_budget(
    entries: list,
    reason: str | None,
    *,
    total_wall_seconds: float | None = None,
) -> dict:
    """Compute total merge wall-clock (<= 180s), test-only (<= 60s), and unit (< 1s) budgets.

    Carried steps cost nothing in this run and are excluded.
    """
    spent = []
    unit_over = []
    unit_checked = 0
    phase_build = 0.0
    phase_clippy = 0.0
    phase_test = 0.0
    phase_other = 0.0
    for entry in entries:
        if not isinstance(entry, dict) or entry.get("execution") == "carried":
            continue
        duration = entry.get("duration_seconds")
        if not isinstance(duration, (int, float)):
            continue
        timing = entry.get("timing_estimates") or {}
        argv = tuple(entry.get("argv") or ())
        step_id = str(entry.get("step_id") or "")
        is_clippy = argv[:2] == ("cargo", "clippy")
        is_test = (runs_rust_tests(argv) or timing.get("rust_harness_seconds") is not None
                   or timing.get("python_harness_seconds") is not None)
        is_build = argv[:2] == ("cargo", "build")
        if is_clippy:
            phase_clippy += duration
        elif is_test:
            build_part = min(duration, float(timing.get("cargo_build_phase_seconds") or 0.0))
            test_part = max(0.0, duration - build_part)
            phase_build += build_part
            phase_test += test_part
            spent.append((round(test_part, 3), step_id))
            if _is_unit_tier_step(step_id, argv):
                unit_checked += 1
                harness = timing.get("rust_harness_seconds")
                unit_sec = round(float(harness) if isinstance(harness, (int, float)) else test_part, 3)
                if unit_sec >= UNIT_TEST_BUDGET_SECONDS:
                    unit_over.append((unit_sec, step_id))
        elif is_build:
            phase_build += duration
        else:
            phase_other += duration
    executed_steps_total = phase_build + phase_clippy + phase_test + phase_other
    if total_wall_seconds is not None:
        phase_preflight = max(0.0, total_wall_seconds - executed_steps_total)
        total_seconds = round(total_wall_seconds, 3)
    else:
        phase_preflight = 0.0
        total_seconds = round(executed_steps_total, 3)
    test_total = round(sum(seconds for seconds, _ in spent), 3)
    total_exceeded = total_seconds > MERGE_TOTAL_BUDGET_SECONDS
    test_exceeded = test_total > MERGE_TEST_BUDGET_SECONDS
    return {
        "limit_seconds": MERGE_TEST_BUDGET_SECONDS,
        "test_seconds": test_total,
        "test_exceeded": test_exceeded,
        "total_limit_seconds": MERGE_TOTAL_BUDGET_SECONDS,
        "total_seconds": total_seconds,
        "total_exceeded": total_exceeded,
        "exceeded": total_exceeded or test_exceeded,
        "phases": {
            "preflight": round(phase_preflight, 3),
            "build": round(phase_build, 3),
            "clippy": round(phase_clippy, 3),
            "test": round(phase_test, 3),
            "other": round(phase_other, 3),
        },
        "unit_budget": {
            "limit_seconds": UNIT_TEST_BUDGET_SECONDS,
            "exceeded": bool(unit_over),
            "checked_steps": unit_checked,
            "violations": [{"step_id": step, "seconds": seconds}
                           for seconds, step in sorted(unit_over, reverse=True)],
        },
        "slowest": [{"step_id": step, "seconds": seconds}
                    for seconds, step in sorted(spent, reverse=True)[:3]],
        "over_budget_reason": reason,
    }


def _workspace_crate_dirs(root: Path) -> dict[str, str]:
    """Map relative crate directory (e.g. 'crates/hex-ui') to package name without Cargo."""
    mapping: dict[str, str] = {}
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return mapping
    for manifest in sorted(crates_dir.glob("*/Cargo.toml")):
        try:
            text = manifest.read_text(errors="replace")
        except OSError:
            continue
        in_package = False
        for raw_line in text.splitlines():
            line = raw_line.strip()
            if line.startswith("["):
                in_package = line == "[package]"
                continue
            if in_package:
                match = re.match(r'^name\s*=\s*"([^"]+)"', line)
                if match:
                    rel = manifest.parent.relative_to(root).as_posix()
                    mapping[rel] = match.group(1)
                    break
    return mapping


def quick_steps(
    root: Path,
    env: dict[str, str],
    *,
    base: str | None = None,
    source: str | None = None,
) -> tuple[Step, ...]:
    """Scope `cargo fmt --check` in `--quick` to changed workspace packages when available."""
    changed: list[str] = []
    try:
        if base:
            ref_source = source or "HEAD"
            diff = command_output(["git", "diff", "--name-only", "-z", base, ref_source], root, env)
            if diff.returncode != 0:
                return QUICK_STEPS
            changed.extend(p for p in diff.stdout.split("\0") if p)
        if not base or source in (None, "HEAD"):
            status = command_output(["git", "status", "--porcelain=v1", "--untracked-files=all", "-z"], root, env)
            if status.returncode != 0:
                return QUICK_STEPS
            entries = status.stdout.split("\0")
            index = 0
            while index < len(entries):
                entry = entries[index]
                index += 1
                if len(entry) < 4:
                    continue
                code = entry[:2]
                path = entry[3:]
                if path:
                    changed.append(path)
                if "R" in code or "C" in code:
                    if index < len(entries) and entries[index]:
                        changed.append(entries[index])
                    index += 1
    except OSError:
        return QUICK_STEPS
    if not changed:
        return QUICK_STEPS
    crate_dirs = _workspace_crate_dirs(root)
    packages: set[str] = set()
    for path in changed:
        if path in {"Cargo.toml", "rustfmt.toml", ".rustfmt.toml"}:
            return QUICK_STEPS
        owner = next((pkg for prefix, pkg in crate_dirs.items() if path.startswith(prefix + "/")), None)
        if owner is not None:
            packages.add(owner)
        elif path.endswith(".rs"):
            return QUICK_STEPS
    if not packages:
        return QUICK_STEPS
    fmt_argv = ("cargo", "fmt", *(arg for pkg in sorted(packages) for arg in ("-p", pkg)), "--check")
    return tuple(Step("format", fmt_argv) if step.step_id == "format" else step for step in QUICK_STEPS)


def edit_selection(inventory: list[dict], *, package: str, test_filter: str,
                   features: str = "", lib: bool = False, test: str | None = None) -> dict:
    """Validate an explicit edit target; omissions keep Cargo's package-wide behavior."""
    packages = [item for item in inventory if item["name"] == package]
    if len(packages) != 1 or not test_filter.strip():
        raise ValueError("edit feedback requires one known workspace package and a nonempty test filter")
    owner = packages[0]
    requested_features = {name for name in features.split(",") if name}
    if requested_features - owner["features"].keys():
        raise ValueError("unknown workspace package feature")
    selection = {"package": package, "filter": test_filter, "features": features}
    if lib or test is not None:
        if lib and test is not None:
            raise ValueError("select either a library or a named integration test")
        library_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
        targets = [target for target in owner["targets"]
                   if (bool(library_kinds.intersection(target["kind"])) if lib else
                       "test" in target["kind"] and target["name"] == test)]
        if len(targets) != 1:
            raise ValueError("unknown or ambiguous edit test target")
        enabled = requested_features | ({"default"} if "default" in owner["features"] else set())
        pending = list(enabled)
        while pending:
            for feature in owner["features"].get(pending.pop(), []):
                if feature not in enabled:
                    enabled.add(feature)
                    pending.append(feature)
        if set(targets[0].get("required-features", [])) - enabled:
            raise ValueError("edit test target requires features that are not enabled")
        selection["target"] = {"kind": "lib" if lib else "test", "name": targets[0]["name"]}
    return selection


def boundary_steps(plan: dict) -> tuple[Step, ...]:
    """Compile consumers even when reviewed device behavior tests are narrower."""
    boundary = plan["boundary"]
    inventory = plan["cargo_inventory"]
    names = {p["name"] for p in inventory}
    affected = boundary["lint_packages"]
    if not affected or len(set(affected)) != len(affected) or set(affected) - names:
        raise ValueError("boundary plan requires nonempty known affected packages")
    if sorted(affected) != sorted(plan["affected_packages"]):
        raise ValueError("boundary consumers do not match resolved Cargo closure")
    # Main is formatted; only the changed owners' sources can need it.
    owners = boundary.get("test_packages") or affected
    steps = [*(Step("format", ("cargo", "fmt", *(a for p in owners for a in ("-p", p)), "--check"))
               if s.step_id == "format" else s for s in QUICK_STEPS),
             next(s for s in _full_steps() if s.step_id == "runner-tests")]
    if any(path.endswith(("Cargo.toml", "/build.rs")) for path in plan.get("paths", [])):
        steps.append(next(s for s in _full_steps() if s.step_id == "dependency-future-lints"))
    tests = boundary["tests"]
    # Owners test; every affected consumer still compiles and lints below.
    tested = boundary.get("test_packages", [])
    module_filters = boundary.get("module_filters", {})
    standalone_ui = boundary.get("ui_standalone_unit_targets", {})
    by_name = {p["name"]: p for p in inventory}
    doc_examples = set(boundary.get("doc_example_owners", []))

    def scoped(argv: tuple[str, ...]) -> tuple[str, ...]:
        """Restrict a test command to the changed modules when every owner it tests is module-scoped."""
        owners = [argv[i + 1] for i, arg in enumerate(argv) if arg == "-p"]
        if not owners or any(owner not in module_filters for owner in owners):
            return argv
        names = sorted({name for owner in owners for name in module_filters[owner]})
        # Module paths name only unit tests in the library or binary; integration
        # tests, examples and benches would build and link only to match nothing.
        if "--doc" not in argv and not {"--test", "--example", "--bench", "--lib", "--bins"} & set(argv):
            kinds = {kind for owner in owners for target in by_name[owner]["targets"] for kind in target["kind"]}
            selector = ("--lib", "--bins") if {"lib", "bin"} <= kinds else ("--lib",) if "lib" in kinds else ("--bins",)
            argv = (*(a for a in argv if a != "--all-targets"), *selector)
        if argv[:2] == ("python3", "scripts/test_shards.py"):
            split = argv.index("--")
            # Coverage is verified across module-scoped configurations together.
            return (*argv[:split], "--allow-empty",
                    *(a for name in names for a in ("--filter", name)), *argv[split:])
        return (*argv, "--", *names)
    if boundary["kind"] == "packages":
        if not tested or set(tested) - set(affected) or tests:
            raise ValueError("package boundary must test its owners within the affected closure")
        # Reviewed additive test features run once, with the feature (below);
        # their doctests stay here because --all-targets feature runs omit them.
        single = boundary.get("single_run", {})
        defaults = tuple(arg for p in tested if p not in single and p not in module_filters for arg in ("-p", p))
        if defaults:
            steps.append(Step("affected-tests", ("cargo", "test", *defaults, "--locked")))
        for package in tested:
            if package in module_filters and package not in single:
                steps.append(Step(f"module-tests-{package}", scoped(("cargo", "test", "-p", package, "--locked"))))
        # The durable dense-take regression lives in the integration tier. A
        # scoped adoption change must still exercise that public boundary.
        adoption = "service::automation_take::adoption::"
        session_filters = module_filters.get("hex-session", ())
        if "hex-session" in tested and any(
            adoption.startswith(name) or name.startswith(adoption) for name in session_filters
        ):
            targets = [target for target in by_name["hex-session"]["targets"]
                       if target.get("name") == "automation_take_density"]
            if targets:
                if (len(targets) != 1 or targets[0].get("kind") != ["test"]
                        or targets[0].get("src_path") != "tests/automation_take_density.rs"
                        or targets[0].get("required-features")):
                    raise ValueError("automation take density integration target is malformed")
                steps.append(Step("session-automation-take-density",
                                  ("cargo", "test", "-p", "hex-session", "--test",
                                   "automation_take_density", "--locked"), requires_tests=True))
        if standalone_ui:
            if tested != ["hex-ui"] or single.get("hex-ui") != "ui-test-support" or module_filters:
                raise ValueError("standalone UI unit targets require an exclusively test-only hex-ui boundary")
            for target, filters in sorted(standalone_ui.items()):
                feature = _ci_plan().UI_UNIT_FEATURES.get(target)
                feature_args = ("--features", feature) if feature else ()
                steps.append(Step(f"ui-unit-{target}",
                                  ("cargo", "test", "-p", "hex-ui", *feature_args,
                                   "--test", target, "--locked", *(("--", *filters) if filters else ())),
                                  requires_tests=True))
        elif "hex-ui" in single and "hex-ui" not in module_filters:
            steps.append(Step("ui-default-standalone-tests",
                              ("cargo", "test", "-p", "hex-ui",
                               *(arg for target in _ci_plan().UI_DEFAULT_STANDALONE_TESTS for arg in ("--test", target)),
                               "--locked"), requires_tests=True))
        if "hex-ui" in single and not standalone_ui:
            unit_prefixes = {prefix for modules in _ci_plan().UI_DEFAULT_LIB_UNIT_MODULES.values()
                             for prefix in modules}
            if "hex-ui" in module_filters:
                unit_prefixes = {max(prefix, name, key=len)
                                 for prefix in unit_prefixes for name in module_filters["hex-ui"]
                                 if prefix.startswith(name) or name.startswith(prefix)}
            if unit_prefixes:
                steps.append(Step("ui-default-lib-unit-tests",
                                  ("cargo", "test", "-p", "hex-ui", "--lib", "--locked", "--",
                                   *sorted(unit_prefixes)), requires_tests=True))
        if single:
            for package in (p for p in tested if p in single and not (standalone_ui and p == "hex-ui")):
                # Module-scoped doctests run only when the changed files carry doc examples.
                if package in module_filters and package not in doc_examples:
                    continue
                steps.append(Step("single-run-doctests" if package not in module_filters else f"module-doctests-{package}",
                                  scoped(("cargo", "test", "--doc", "-p", package, "--locked"))))
    elif boundary["kind"] == "compressor":
        if not tests:
            raise ValueError("device boundary has no contract targets")
        for index, test in enumerate(tests):
            # Reuse the edit target validator, not a second Cargo selector.
            selected = edit_selection(inventory, package=test["package"],
                                      test_filter=test["filter"] or "target-validation",
                                      features=test.get("features", ""), lib=test.get("lib", False),
                                      test=test.get("test"))
            target = selected["target"]
            feature = ("--features", selected["features"]) if selected["features"] else ()
            selector = ("--lib",) if target["kind"] == "lib" else ("--test", target["name"])
            steps.append(Step(f"contract-{index}-{selected['package']}",
                              ("cargo", "test", "-p", selected["package"], *feature, *selector,
                               "--locked", *([test["filter"]] if test["filter"] else []))))
    else:
        raise ValueError("unknown ownership boundary")
    if boundary["kind"] == "packages":
        clippy_owners = sorted(set(tested) & set(affected))
    else:
        path_owners = {owner for path in plan.get("paths", [])
                       if (owner := _ci_plan().owner_package(path, inventory)) in set(affected)}
        clippy_owners = sorted(path_owners) or sorted({tests[0]["package"]} & set(affected))
    clippy_owner_set = set(clippy_owners)
    clippy_consumers = [p for p in affected if p not in clippy_owner_set]
    if clippy_owners:
        owner_packages = tuple(arg for p in clippy_owners for arg in ("-p", p))
        steps.append(Step("affected-clippy",
                          ("cargo", "clippy", *owner_packages, "--all-targets", "--locked", "--", "-D", "warnings")))
    if clippy_consumers:
        consumer_packages = tuple(arg for p in clippy_consumers for arg in ("-p", p))
        steps.append(Step("consumer-clippy" if clippy_owners else "affected-clippy",
                          ("cargo", "clippy", *consumer_packages, "--lib", "--bins", "--locked", "--", "-D", "warnings")))
    # Keep separate default/feature configurations, including feature-gated
    # examples and allocation probes. Do not deduplicate by overlapping names.
    covered_features = {"hex-plugin-host": {"allocation-probe", "vst3-sdk-tests"}, "hex-ui": {"ui-test-support", "ui-unit-tier"}, "hex-export": {"instrument-test-support"},
                        "hex-audio": {"allocation-probe", "vst3-sdk-tests"}, "hex-stream": {"allocation-probe"},
                        "hex-desktop": {"allocation-probe", "ui-test-support"}}
    # Every consumer's reviewed feature configurations lint in ONE invocation:
    # separate invocations recompiled the shared dependency chain per feature
    # (55-112 s against 38-42 s measured, 1 November 2026). The default-feature
    # affected-clippy above keeps cfg(not(feature)) branches compiling.
    lint_features: set[str] = set()
    for step in FULL_STEPS:
        if "--features" not in step.argv:
            continue
        if step.step_id in UI_UNIT_STEP_IDS | {"ui-unit-clippy"} and (
                "hex-ui" not in by_name or "ui-unit-tier" not in by_name["hex-ui"]["features"]):
            continue
        if step.step_id in {"desktop-ui-tests", "desktop-ui-clippy"} and (
                "hex-desktop" not in by_name or "ui-test-support" not in by_name["hex-desktop"]["features"]):
            continue
        owners = [step.argv[i + 1] for i, arg in enumerate(step.argv) if arg == "-p"]
        # Feature test suites run for tested owners; feature lints for every consumer.
        scope = tested if runs_rust_tests(step.argv) else affected
        selected = [p for p in owners if p in scope]
        if step.step_id == "vst3-sdk-clippy":
            selected = [p for p in selected if "vst3-sdk-tests" in by_name[p]["features"]]
        if not selected or boundary["kind"] == "compressor" and runs_rust_tests(step.argv):
            continue
        if standalone_ui and selected == ["hex-ui"] and runs_rust_tests(step.argv):
            continue
        # Scoped UI changes select mapped unit and standalone targets below.
        # Whole-package runs retain the explicit feature targets and doctests.
        if step.step_id in UI_UNIT_STEP_IDS | UI_FEATURE_TARGET_STEP_IDS and "hex-ui" in module_filters:
            continue
        # Example targets are separate crates: a src module filter cannot name
        # their tests. A module-scoped owner's own module tests cover the change.
        if "--example" in step.argv and runs_rust_tests(step.argv) and all(p in module_filters for p in selected):
            continue
        if not runs_rust_tests(step.argv):
            # Feature lints are folded into one invocation below.
            feature = step.argv[step.argv.index("--features") + 1]
            lint_features.update(f"{p}/{feature}" for p in selected)
            continue
        argv = list(step.argv)
        for owner in set(owners) - set(selected):
            index = argv.index(owner)
            del argv[index - 1:index + 1]
        if step.step_id == "desktop-ui-tests" and "hex-desktop" in module_filters:
            split = argv.index("--")
            ui_filters = argv[split + 1:]
            overlapping = sorted({
                max(ui_filter, name, key=len)
                for ui_filter in ui_filters
                for name in module_filters["hex-desktop"]
                if ui_filter.startswith(name) or name.startswith(ui_filter)
            })
            if not overlapping:
                continue
            steps.append(Step(step.step_id, (*argv[:split], "--", *overlapping)))
            continue
        if step.step_id == "sandbox-unit-tests" and "hex-sandbox" in module_filters:
            # Scoped changes use the owning module filters in place of the
            # full/health theme filter, not both filters together.
            argv.remove("theme::")
        sandbox_theme = (step.step_id == "sandbox-unit-tests" and
                         ("hex-sandbox" not in module_filters or
                          any(name.startswith("theme::") for name in module_filters["hex-sandbox"])))
        steps.append(Step(step.step_id, scoped(tuple(argv)), requires_tests=sandbox_theme))
    single = boundary.get("single_run", {}) if boundary["kind"] == "packages" else {}
    for package in inventory:
        name = package["name"]
        if name not in affected:
            continue
        extra = set(package["features"]) - {"default"} - covered_features.get(name, set())
        # Preserve each declared configuration; all-features alone can mask
        # mutually exclusive cfg branches. Feature interaction contracts still
        # need reviewed configuration rules rather than a guessed power set.
        # Compressor plans run reviewed contract tests, but still lint every
        # extra configuration so an unexercised cfg branch cannot stop compiling.
        lint_features.update(f"{name}/{feature}" for feature in extra)
        if boundary["kind"] == "compressor" or name not in tested or (standalone_ui and name == "hex-ui"):
            continue
        single_features = set(single[name].split(",")) if name in single else set()
        uncovered_single = sorted(single_features & extra)
        remaining_extra = sorted(extra - single_features)
        if uncovered_single:
            steps.append(Step(
                f"feature-test-{name}-0",
                scoped(("cargo", "test", "-p", name, "--features", ",".join(uncovered_single),
                        "--all-targets", "--locked")),
            ))
        for index, feature in enumerate(remaining_extra, start=1 if uncovered_single else 0):
            steps.append(Step(
                f"feature-test-{name}-{index}",
                scoped(("cargo", "test", "-p", name, "--features", feature,
                        "--all-targets", "--locked")),
            ))
    # The normal whole-package run already includes these targets. A lib-only
    # module selection must explicitly retain tests moved to a small unit binary.
    # Batch multiple targets sharing the same feature set (e.g. ui-unit-tier)
    # into one `cargo test` invocation to avoid sequential Cargo startup overhead.
    unit_targets: dict[str, set[str]] = {}
    if "hex-ui" in tested:
        for module, target in _ci_plan().UI_UNIT_TARGETS.items():
            names = {name for name in module_filters.get("hex-ui", [])
                     if module.startswith(name) or name.startswith(module)}
            if names:
                unit_targets.setdefault(target, set()).update(names)
    by_feature: dict[str | None, list[tuple[str, set[str]]]] = {}
    for target, names in sorted(unit_targets.items()):
        by_feature.setdefault(_ci_plan().UI_UNIT_FEATURES.get(target), []).append((target, names))
    for feature, group in sorted(by_feature.items(), key=lambda item: item[0] or ""):
        feature_args = ("--features", feature) if feature else ()
        if len(group) == 1:
            target, names = group[0]
            steps.append(Step(f"ui-unit-{target}",
                              ("cargo", "test", "-p", "hex-ui", *feature_args,
                               "--test", target, "--locked", "--", *sorted(names)),
                              requires_tests=True))
        else:
            step_id = f"ui-unit-{feature}" if feature else "ui-unit-default"
            test_args = tuple(arg for target, _ in group for arg in ("--test", target))
            all_names = sorted({name for _, names in group for name in names})
            steps.append(Step(step_id,
                              ("cargo", "test", "-p", "hex-ui", *feature_args,
                               *test_args, "--locked", "--", *all_names),
                              requires_tests=True))
    extra_targets = {target for module, target in _ci_plan().UI_EXTRA_TEST_TARGETS.items()
                     if "hex-ui" in tested and any(module.startswith(name) or name.startswith(module)
                                                    for name in module_filters.get("hex-ui", []))}
    for target in sorted(extra_targets):
        feature = _ci_plan().UI_EXTRA_TEST_FEATURES.get(target)
        feature_args = ("--features", feature) if feature else ()
        steps.append(Step(f"ui-consumer-{target}",
                          ("cargo", "test", "-p", "hex-ui", *feature_args, "--test", target, "--locked"),
                          requires_tests=True))
    if lint_features:
        owner_lint_features = sorted(f for f in lint_features if f.split("/")[0] in clippy_owner_set)
        consumer_lint_features = sorted(f for f in lint_features if f.split("/")[0] not in clippy_owner_set)
        if owner_lint_features:
            owner_feat_packages = sorted({feature.split("/")[0] for feature in owner_lint_features})
            steps.append(Step("affected-feature-clippy",
                              ("cargo", "clippy", *(a for p in owner_feat_packages for a in ("-p", p)), "--all-targets",
                               "--locked", "--features", ",".join(owner_lint_features), "--", "-D", "warnings")))
        if consumer_lint_features:
            consumer_feat_packages = sorted({feature.split("/")[0] for feature in consumer_lint_features})
            steps.append(Step("consumer-feature-clippy" if owner_lint_features else "affected-feature-clippy",
                              ("cargo", "clippy", *(a for p in consumer_feat_packages for a in ("-p", p)),
                               "--lib", "--bins", "--locked", "--features", ",".join(consumer_lint_features),
                               "--", "-D", "warnings")))
    for crate_key in boundary.get("excluded_ffi_crates", ()):
        info = _ci_plan().EXCLUDED_FFI_CRATES[crate_key]
        step_id = str(info["step_id"])
        check_crate = info.get("check_crate")
        if check_crate:
            steps.append(Step(
                step_id,
                ("python3", "scripts/check-third-party.py", "--crate", str(check_crate)),
                uses_cargo_target=True,
            ))
        else:
            steps.append(next(s for s in _full_steps() if s.step_id == step_id))
    desktop_compiled = any(
        runs_rust_tests(step.argv)
        and not ({"--doc", "--lib", "--test", "--example", "--bench"} & set(step.argv))
        and any(step.argv[i + 1] == "hex-desktop" for i, arg in enumerate(step.argv) if arg == "-p")
        for step in steps
    )
    desktop_linted = any(
        step.step_id in {"affected-clippy", "consumer-clippy"} and "hex-desktop" in step.argv
        for step in steps
    )
    if ("hex-desktop" in (tested if boundary["kind"] == "packages" else affected)
            and not (desktop_compiled and desktop_linted)):
        steps.append(next(s for s in _full_steps() if s.step_id == "desktop-build"))
    return tuple(steps)


def planned_steps(plan: dict) -> tuple[Step, ...]:
    """Select complete configurations, never deduplicate by test-name overlap."""
    scope = plan["scope"]
    if plan.get("edit"):
        edit = plan["edit"]
        feature = ("--features", edit["features"]) if edit["features"] else ()
        selected = edit.get("target")
        target = () if selected is None else (("--lib",) if selected["kind"] == "lib" else ("--test", selected["name"]))
        return (Step("edit-tests", ("cargo", "test", "-p", edit["package"], *feature, *target, "--locked", edit["filter"], "--", "--nocapture"),
                     requires_tests=True),
                Step("edit-clippy", ("cargo", "clippy", "-p", edit["package"], *feature, "--all-targets", "--locked", "--", "-D", "warnings")),
                next(s for s in QUICK_STEPS if s.step_id == "format"))
    if plan.get("health"):
        health = plan["health"]
        steps = [next(s for s in QUICK_STEPS if s.step_id == "format")]
        if health["python"]:
            steps.append(Step("health-runner-tests", _ci_plan().python_tests.argv(plan["python_tests"]), True, True))
        if health["workspace_inputs"]:
            steps.append(Step("health-tests", ("cargo", "test", "--workspace", "--locked"), requires_tests=True))
        elif health["packages"]:
            steps.append(Step("health-tests", ("cargo", "test", *(a for p in health["packages"] for a in ("-p", p)),
                                               "--locked"), requires_tests=True))
        if health["workspace_inputs"] or "hex-ui" in health["packages"]:
            steps.extend(Step("health-" + step.step_id.removesuffix("-tests"), step.argv, requires_tests=True)
                         for step in UI_UNIT_STEPS)
        if health["workspace_inputs"] or "hex-sandbox" in health["packages"]:
            step = next(s for s in _full_steps() if s.step_id == "sandbox-unit-tests")
            steps.append(Step("health-sandbox-unit", step.argv, requires_tests=True))
        if len(steps) == 1:
            steps.append(Step("metadata", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                           "--base", plan["base"], "--source", plan["source"])))
        return tuple(steps)
    if plan.get("reuse"):
        return (Step("metadata-continuation", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                             "--base", plan["reuse"]["source"], "--source", plan["source"]),
                     uses_cargo_target=True),)
    if scope == "full":
        steps = _full_steps()
    elif scope == "rust":
        steps = boundary_steps(plan)
    elif scope == "metadata":
        return (Step("metadata", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                  "--base", plan["base"], "--source", plan["source"])),)
    elif scope == "tooling":
        steps = (*QUICK_STEPS, next(s for s in _full_steps() if s.step_id == "runner-tests"))
    elif scope == "ui" and plan.get("boundary"):
        # UI owners follow the same owner/module boundary as Rust packages.
        steps = boundary_steps(plan)
    elif scope == "ui":
        steps = (*QUICK_STEPS, next(s for s in _full_steps() if s.step_id == "runner-tests"),
                 Step("ui-default-tests", ("cargo", "test", "-p", "hex-ui", "-p", "hex-widgets", "--locked")),
                 next(s for s in _full_steps() if s.step_id == "ui-feature-tests"),
                 *UI_FEATURE_TARGET_STEPS,
                 *UI_UNIT_STEPS,
                 next(s for s in _full_steps() if s.step_id == "device-gallery-tests"),
                 Step("ui-default-clippy", ("cargo", "clippy", "-p", "hex-ui", "-p", "hex-widgets", "-p", "hex-desktop", "--all-targets", "--locked", "--", "-D", "warnings")),
                 next(s for s in _full_steps() if s.step_id == "ui-feature-clippy"),
                 next(s for s in _full_steps() if s.step_id == "ui-unit-clippy"),
                 next(s for s in _full_steps() if s.step_id == "desktop-build"))
    else:
        raise ValueError("unsupported resolved scope")
    return tuple(Step(s.step_id,
                      _ci_plan().python_tests.argv(plan["python_tests"])
                      if s.step_id == "runner-tests" and "python_tests" in plan else s.argv,
                      s.uses_cargo_target,
                      s.requires_tests or (runs_rust_tests(s.argv) and "--doc" not in s.argv and not module_scoped(s.argv))
                      or s.step_id == "runner-tests") for s in steps)


def qualification_steps(mode: str | None, plan: dict | None, *,
                        native_acceptance_opt_in: bool | None,
                        sharded_full_python: bool = False) -> tuple[Step, ...]:
    """Bind the complete audit schedule to the recorded discovery mode."""
    if type(sharded_full_python) is not bool:
        raise ValueError("full Python discovery marker must be boolean")
    resolve_planned = _facade.planned_steps if _facade is not None and hasattr(_facade, "planned_steps") else planned_steps
    if sharded_full_python:
        if mode != "full" or plan is not None or native_acceptance_opt_in is not False:
            raise ValueError("sharded full Python discovery requires an unscoped full audit without native opt-in")
        return resolve_planned({"scope": "full", "python_tests": {
            "mode": "comprehensive", "sharded_discovery": True,
        }})
    if plan is not None:
        return resolve_planned(plan)
    return resolve_planned({"scope": "full"})


def module_scoped(argv: tuple[str, ...]) -> bool:
    """A test command restricted to changed modules by a libtest filter.

    One configuration may hold none of a module's tests (for example a
    feature-gated test module), so these steps are checked together instead:
    a merge whose module-scoped steps pass no test at all fails."""
    return "--filter" in argv or ("--" in argv and argv[:2] == ("cargo", "test")
                                   and any(a.endswith("::") for a in argv[argv.index("--") + 1:]))


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def validate_report_steps(evidence: dict, *, allow_carried: bool = False) -> None:
    """Require every ordered configuration; only known Python narrowing may differ."""
    if not isinstance(evidence, dict):
        raise ValueError("runtime report must be an object")
    old_plan = evidence.get("plan")
    if old_plan is not None and not isinstance(old_plan, dict):
        raise ValueError("historical report plan must be an object")
    try:
        expected = qualification_steps(
            evidence.get("mode"), old_plan,
            native_acceptance_opt_in=evidence.get("native_acceptance_opt_in"),
            sharded_full_python=evidence.get("sharded_full_python", False),
        )
    except (AttributeError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f"historical report selection is malformed: {error}") from error
    rows = evidence.get("steps", [])
    if not isinstance(rows, list) or any(not isinstance(row, dict) for row in rows):
        raise ValueError("runtime report steps must be objects")
    configurations = []
    for row in rows:
        argv = row.get("argv")
        carry = row.get("carry", {})
        if not isinstance(carry, dict):
            raise ValueError("runtime report has malformed carried configuration")
        if allow_carried and "planned_argv" in carry:
            selection = (old_plan or {}).get("python_tests")
            groups = selection.get("test_selectors") if isinstance(selection, dict) else None
            origin = carry.get("carried_remainder_from")
            if (row.get("step_id") != "runner-tests" or row.get("status") != "passed" or not isinstance(argv, list)
                    or argv[:3] != ["python3", "scripts/python_shards.py", "--"] or not argv[3:]
                    or not isinstance(origin, dict) or not origin.get("report") or not origin.get("commit")
                    or not isinstance(groups, list) or any(not isinstance(group, str) for group in groups)
                    or any(not isinstance(selector, str) or not any(
                        selector == group or selector.startswith(group + ".") for group in groups)
                           for selector in argv[3:])):
                raise ValueError("runtime report has unknown narrowed configuration")
            argv = carry["planned_argv"]
        configurations.append((row.get("step_id"), argv))
    if configurations != [
            (s.step_id, list(s.argv)) for s in expected]:
        raise ValueError("runtime report does not contain its complete required configurations")
    for required, actual in zip(expected, evidence["steps"]):
        results = actual.get("test_results", {})
        if (not isinstance(results, dict) or any(not isinstance(results.get(key, []), list)
                or any(type(count) is not int or count < 0 for count in results.get(key, []))
                for key in ("rust_passed_by_binary", "python_executions", "python_skipped"))):
            raise ValueError("runtime report has malformed test counts")
        if required.requires_tests and sum(results.get("rust_passed_by_binary", [])) + sum(
                results.get("python_executions", [])) - sum(results.get("python_skipped", [])) <= 0:
            raise ValueError("runtime report has a zero-match test configuration")


def reusable_plan(root: Path, plan: dict, report: Path, *, env=None) -> dict:
    report = report.resolve()
    raw = report.read_bytes()
    evidence = json.loads(raw)
    validate_report_steps(evidence)
    old_plan = evidence.get("plan")
    if old_plan and old_plan.get("reuse"):
        raise ValueError("reference the original runtime report, not a chain of metadata reports")
    return _ci_plan().reuse_checks_from_snapshot(root, plan, report, raw, env=env)


def carry_decisions(steps: tuple[Step, ...], evidence: dict, basis: dict,
                    inventory: list[dict]) -> list[dict]:
    """Per planned step: carry an identical passed result, narrow, or run.

    A Cargo step carries only when the dependency closure of every package it
    names excludes each package the base advance changed; workspace-wide steps
    carry only when no package changed. Cheap guards always rerun. The Python
    step reruns just the selection the changed paths require. Unknown shapes run.
    """
    previous = {}
    for entry in evidence.get("steps", []):
        planned = entry.get("carry", {}).get("planned_argv", entry.get("argv"))
        if entry.get("status") in {"passed", "carried"} and isinstance(planned, list):
            previous[(entry.get("step_id"), tuple(planned))] = entry
    owners = set(basis["delta_owners"])
    decisions = []
    for step in steps:
        entry = previous.get((step.step_id, step.argv))
        results = (entry or {}).get("test_results", {})
        counted = sum(results.get("rust_passed_by_binary", [])) + sum(
            results.get("python_executions", [])) - sum(results.get("python_skipped", []))
        if entry is None:
            decisions.append({"action": "run", "reason": "no identical passed step in the carried report"})
        elif step.requires_tests and counted <= 0:
            decisions.append({"action": "run", "reason": "carried step has no counted passing tests"})
        elif step.step_id == "runner-tests":
            selection = basis["python_tests"]
            if selection["mode"] == "none":
                decisions.append({"action": "carry", "entry": entry, "reason": "no executable change"})
            elif selection["mode"] == "shared":
                decisions.append({"action": "narrow", "entry": entry,
                                  "argv": _ci_plan().python_tests.argv(selection),
                                  "reason": "; ".join(selection["reasons"])})
            else:
                decisions.append({"action": "run", "reason": "; ".join(selection["reasons"])})
        elif (step.argv[:1] != ("cargo",) or step.argv[1:2] == ("fmt",)) and not runs_rust_tests(step.argv):
            decisions.append({"action": "run", "reason": "guard steps always rerun"})
        else:
            packages = [step.argv[i + 1] for i, arg in enumerate(step.argv[:-1]) if arg == "-p"]
            if "--workspace" in step.argv or not packages:
                hit = owners
            else:
                hit = _ci_plan().dependency_closure(packages, inventory) & owners
            if hit:
                decisions.append({"action": "run", "reason": "depends on changed " + ", ".join(sorted(hit))})
            else:
                decisions.append({"action": "carry", "entry": entry,
                                  "reason": "dependency closure excludes " + (", ".join(sorted(owners)) or "nothing")})
    return decisions


def command_output(argv: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True, check=False)

