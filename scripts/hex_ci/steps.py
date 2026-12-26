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
    Step("product-language", ("python3", "scripts/product_language.py")),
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
    # Nextest cannot run rustdoc. Split the selection so Cargo also runs each tier once.
    Step("workspace-tests", ("cargo", "test", "--workspace", "--tests", "--locked"), requires_tests=True),
    Step("workspace-doctests", ("cargo", "test", "--workspace", "--doc", "--locked"), requires_tests=True),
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
    # Three writer-fault cases and the injected branch of the native take
    # workflow supplement the normal workspace without replaying all of Session.
    Step("session-recording-faults", ("cargo", "test", "-p", "hex-session", "--lib",
                                      "--features", "recording-fault-test-support", "--locked", "--",
                                      "injected_append_failure", "writer_failure", "successive_native_takes"),
         requires_tests=True),
    Step("native-audio-allocation-probe", ("cargo", "test", "-p", "hex-native-audio", "--lib",
                                            "--features", "allocation-probe", "--locked"), requires_tests=True),
    Step("audio-allocation-probe", ("cargo", "test", "-p", "hex-audio", "-p", "hex-plugin-host", "--features", "allocation-probe", "--locked")),
    # Native fixtures serialize on hex-desktop's process-wide output lease;
    # disjoint test processes each own one, so their chains run concurrently.
    Step("desktop-allocation-probe", ("python3", "scripts/test_shards.py", "--shards", "4", "--",
                                      "cargo", "test", "-p", "hex-desktop", "--features", "allocation-probe", "--locked")),
    # The integration binary includes the native harness by path. Libtest's
    # substring filters would otherwise replay its sampler and preview cases.
    Step("desktop-ui-tests", ("cargo", "test", "-p", "hex-desktop", "--test", "rendered_audio_ui",
                              "--features", "ui-test-support", "--locked", "--",
                              "resident_preview::", "sampler::", "--skip", "native_audio::"), requires_tests=True),
    Step("audio-stream-pressure", ("cargo", "test", "-p", "hex-audio", "--features",
                                    "allocation-probe,stream-test-support", "--test",
                                    "stream_pressure_boundary", "--locked"), requires_tests=True),
    Step("stream-read-fault", ("cargo", "test", "-p", "hex-stream", "--features",
                               "allocation-probe,test-support", "--test",
                               "read_fault_gate", "--locked"), requires_tests=True),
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
    # The native output lease serializes the library. Keep plain package
    # runs on Cargo so the fallback cannot accidentally omit doctests.
    native_lib = pkgs == ["hex-native-audio"] and "--lib" in cargo_args
    if not native_lib and (len(pkgs) != 1 or pkgs[0] not in MUTEX_SHARDED_PACKAGES):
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


from hex_ci.steps_plan import (  # noqa: E402, F401
    boundary_steps,
    carry_decisions,
    command_output,
    module_scoped,
    planned_steps,
    qualification_steps,
    reusable_plan,
    utc_now,
    validate_report_steps,
)
