#!/usr/bin/env python3
"""Run Hex's local validation pipeline and retain a machine-readable report.

Thin CLI entry point and compatibility facade over `scripts/hex_ci/`.
Replaces `exec(compile(...))` self-re-execution and hidden global hash
witnesses with standard explicit imports and deterministic `SourceProvenance`.
"""
from __future__ import annotations

import fcntl  # noqa: F401 (re-exported for test patch.object compatibility)
import os  # noqa: F401
from pathlib import Path
import shutil  # noqa: F401
import signal  # noqa: F401
import subprocess  # noqa: F401
import sys
import threading  # noqa: F401

_SCRIPTS_DIR = Path(__file__).resolve().parent
ROOT = _SCRIPTS_DIR.parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from hex_ci import runner_cli as _runner_cli
from hex_ci import steps as _steps
from hex_ci import target_cache as _target_cache
from hex_ci.runner_exec import LocalCiRunner as _BaseLocalCiRunner
from hex_ci.source_provenance import (
    NamespaceFacade as _NamespaceFacade,
    POLICY_SOURCE_FILES,
    RUNNER_SOURCE_FILES,
    SourceProvenance,
    load_sibling_module,
    read_regular_source as _read_policy_source,
)
from hex_ci.steps import (  # noqa: F401
    DEFAULT_FULL_MIN_FREE_BYTES,
    FULL_STEPS,
    GIB,
    PURE_UNIT_CRATES,
    QUICK_STEPS,
    Step,
    _is_unit_tier_step,
    _parse_rust_passed_counts,
    _workspace_crate_dirs,
    boundary_steps,
    carry_decisions,
    command_output,
    edit_selection,
    log_timing_estimates,
    merge_test_budget,
    module_scoped,
    nextest_argv,
    planned_steps,
    qualification_steps,
    quick_steps,
    reusable_plan,
    runs_rust_tests,
    sharded_fallback_argv,
    terminal_progress,
    ui_unit_label,
    utc_now,
    validate_report_steps,
)
from hex_ci.target_cache import (  # noqa: F401
    CargoTargetLock as _BaseCargoTargetLock,
    ExistingReleaseTargetReservation as _BaseExistingReleaseTargetReservation,
    FreshTargetReservation as _BaseFreshTargetReservation,
    InterruptedRun,
    ReportPublicationError,
    TargetCacheError,
    target_admission_pending_path,
    target_state_paths,
)

# Load sibling policy/helper modules via standard importlib after verifying
# each is a regular file (refusing symlinks, FIFOs, and directories).
ci_plan = load_sibling_module(
    "hex_ci_plan",
    _SCRIPTS_DIR / "ci_plan.py",
    owner="local CI planner",
)
build_inputs = load_sibling_module(
    "hex_build_inputs",
    _SCRIPTS_DIR / "build_inputs.py",
    owner="Cargo input identity helper",
)
ci_checkpoint = load_sibling_module(
    "hex_ci_checkpoint",
    _SCRIPTS_DIR / "ci_checkpoint.py",
    owner="CI checkpoint helper",
)
ci_target_storage = load_sibling_module(
    "hex_ci_target_storage",
    _SCRIPTS_DIR / "ci_target_storage.py",
    owner="Cargo target storage helper",
)

# Deterministic source provenance over actual regular script & package files.
POLICY_PROVENANCE = SourceProvenance.capture(
    _SCRIPTS_DIR,
    POLICY_SOURCE_FILES,
    owner="planner",
)
RUNNER_PROVENANCE = SourceProvenance.capture(
    _SCRIPTS_DIR,
    RUNNER_SOURCE_FILES + POLICY_SOURCE_FILES,
    owner="runner",
)


def cli_policy_error(root: Path) -> str | None:
    """Compare the CLI's captured policy/helper provenance with regular source files."""
    if not isinstance(POLICY_PROVENANCE, SourceProvenance):
        return "policy source provenance is unavailable"
    return POLICY_PROVENANCE.verify(root)


def delivery_source_error(root: Path) -> str | None:
    """Compare the runner and its policy helpers with regular candidate source files."""
    if not isinstance(RUNNER_PROVENANCE, SourceProvenance):
        return "runner source provenance is unavailable"
    return RUNNER_PROVENANCE.verify(root)


_THIS_FACADE = _NamespaceFacade(globals())


class CargoTargetLock(_BaseCargoTargetLock):
    _facade_module = _THIS_FACADE


class FreshTargetReservation(_BaseFreshTargetReservation):
    _facade_module = _THIS_FACADE


class ExistingReleaseTargetReservation(_BaseExistingReleaseTargetReservation):
    _facade_module = _THIS_FACADE


class LocalCiRunner(_BaseLocalCiRunner):
    """Module-bound LocalCiRunner so independent runner loads retain isolated provenance."""

    _facade_module = _THIS_FACADE


def _bind_ci_call(fn):
    def wrapped(*args, **kwargs):
        prev_steps = _steps._facade
        prev_tc = _target_cache._facade
        prev_cli = _runner_cli._facade
        _steps.bind_facade(_THIS_FACADE)
        _target_cache.bind_facade(_THIS_FACADE)
        _runner_cli.bind_facade(_THIS_FACADE)
        try:
            return fn(*args, **kwargs)
        finally:
            _steps.bind_facade(prev_steps)
            _target_cache.bind_facade(prev_tc)
            _runner_cli.bind_facade(prev_cli)
    wrapped.__name__ = getattr(fn, "__name__", "wrapped")
    wrapped.__doc__ = getattr(fn, "__doc__", None)
    return wrapped


for _export_name in (
    "boundary_steps", "planned_steps", "qualification_steps", "reusable_plan",
    "carry_decisions", "quick_steps", "edit_selection", "validate_report_steps",
):
    globals()[_export_name] = _bind_ci_call(globals()[_export_name])

_steps.bind_facade(_THIS_FACADE)
_target_cache.bind_facade(_THIS_FACADE)
_runner_cli.bind_facade(_THIS_FACADE)


def main(argv: list[str] | None = None) -> int:
    return _bind_ci_call(_runner_cli.main)(argv)


def _run_cli(arguments, parser, reservation: FreshTargetReservation | None) -> int:
    return _bind_ci_call(_runner_cli._run_cli)(arguments, parser, reservation)


if __name__ == "__main__":
    raise SystemExit(main())
