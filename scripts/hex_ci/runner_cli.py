"""CLI entry point for scripts/local-ci.py."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from hex_ci.steps import GIB, edit_selection
from hex_ci.target_cache import FreshTargetReservation, TargetCacheError

_facade = None


def bind_facade(module) -> None:
    global _facade
    _facade = module


def _m(name: str):
    return getattr(_facade, name)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--quick",
        action="store_true",
        help="run architecture/UI/GPUI guards and formatting only; this is not full CI",
    )
    parser.add_argument("--profile", choices=("edit", "merge", "full", "release", "health"),
                        help="explicit deterministic scope; default remains full audit")
    parser.add_argument("--base", help="immutable integrated comparison base for scoped checks")
    parser.add_argument("--source", help="exact current candidate commit for scoped checks")
    parser.add_argument("--reuse-report", type=Path,
                        help="explicit prior runtime certificate for a prose-only continuation")
    parser.add_argument("--over-budget-reason",
                        help="record why a merge run exceeds the one-minute test budget (cite the Pulse issue)")
    parser.add_argument("--carry-report", type=Path,
                        help="after merging a newer base, reuse unaffected steps of this passed merge summary")
    parser.add_argument("--resume-report", type=Path,
                        help="continue an exact-source plan stopped solely by a pre-step disk refusal")
    parser.add_argument("--package", help="explicit workspace package for partial edit feedback")
    parser.add_argument("--test-filter", help="explicit nonempty Rust test filter for partial edit feedback")
    parser.add_argument("--features", default="", help="explicit package features for partial edit feedback")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--lib", action="store_true", help="test only the package library in an explicit edit plan")
    target.add_argument("--test", metavar="NAME", help="test only this named integration target in an explicit edit plan")
    parser.add_argument(
        "--min-free-gib", type=int,
        help="read-only free-space floor in GiB; default 2 for full and 0 for quick; never deletes files",
    )
    parser.add_argument(
        "--adopt-target",
        action="store_true",
        help="assert sole ownership of an unowned Cargo target and clean only this workspace's dev artifacts",
    )
    parser.add_argument("--fresh-target", action="store_true",
                        help="reserve an explicit existing empty CARGO_TARGET_DIR before Cargo metadata")
    parser.add_argument("--prepare-changelog", action="store_true",
                        help="generate notes before freezing source, then exit without running sealed checks")
    parser.add_argument("--changelog-base", help="explicit first-generation Git baseline")
    parser.add_argument("--changelog-through", default="HEAD", help="immutable generation range end")
    parser.add_argument("--test-runner", choices=("auto", "nextest", "cargo"), default=None,
                        help="Rust test execution backend: auto (nextest when installed, else sharded cargo), nextest, or cargo")
    arguments = parser.parse_args(argv)
    if arguments.fresh_target and (arguments.quick or arguments.adopt_target
                                   or arguments.resume_report or arguments.prepare_changelog):
        parser.error("--fresh-target cannot combine with quick, adoption, resume or changelog preparation")
    if arguments.resume_report and (arguments.reuse_report or arguments.adopt_target
                                    or arguments.quick or arguments.profile == "edit"
                                    or arguments.prepare_changelog):
        parser.error("--resume-report cannot combine reuse/adoption/quick/edit/changelog preparation")
    if arguments.carry_report and (arguments.reuse_report or arguments.resume_report or arguments.quick
                                   or arguments.profile != "merge"):
        parser.error("--carry-report requires --profile merge and cannot combine reuse/resume/quick")
    if arguments.prepare_changelog:
        command = [sys.executable, str(_m("ROOT") / "scripts/changelog.py"), "prepare",
                   "--source", arguments.changelog_through]
        if arguments.changelog_base:
            command.extend(["--base", arguments.changelog_base])
        return subprocess.run(command, cwd=_m("ROOT")).returncode
    if arguments.changelog_base or arguments.changelog_through != "HEAD":
        parser.error("changelog range arguments require --prepare-changelog")
    if arguments.min_free_gib is not None and not 0 <= arguments.min_free_gib <= sys.maxsize // GIB:
        parser.error("--min-free-gib must be a bounded nonnegative integer")
    if (error := _m("cli_policy_error")(_m("ROOT"))) is not None:
        parser.error("cannot bind CLI planner source: " + error)
    if not arguments.fresh_target:
        return _run_cli(arguments, parser, None)
    target = os.environ.get("CARGO_TARGET_DIR")
    if not target:
        parser.error("--fresh-target requires an explicit absolute CARGO_TARGET_DIR")
    try:
        with _m("FreshTargetReservation").acquire(_m("ROOT"), target, {"operation": "fresh-dev-cli"}) as reservation:
            return _run_cli(arguments, parser, reservation)
    except TargetCacheError as error:
        parser.error(str(error))


def _run_cli(arguments, parser, reservation: FreshTargetReservation | None) -> int:
    mode = "quick" if arguments.quick else "full"
    plan = None
    preflight_metadata = None
    quick_base = None
    quick_source = None
    if arguments.quick:
        if arguments.profile:
            parser.error("--profile cannot be combined with --quick")
        if arguments.reuse_report:
            parser.error("--reuse-report requires an explicit merge plan")
        if arguments.package or arguments.test_filter or arguments.features or arguments.lib or arguments.test is not None:
            parser.error("package/filter/features require an explicit edit plan")
        quick_base = arguments.base
        quick_source = arguments.source
    elif arguments.profile in {"merge", "edit", "health"} or arguments.base or arguments.source:
        if not arguments.profile or not arguments.base or not arguments.source:
            parser.error("scoped profiles require --profile, --base and --source; cannot combine --quick")
        try:
            metadata_env = dict(os.environ)
            if reservation is not None:
                reservation.revalidate(reservation._target)
                metadata_env["CARGO_CACHE_RUSTC_INFO"] = "0"
            metadata_result = _m("command_output")(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"], _m("ROOT"), metadata_env)
            if reservation is not None:
                if metadata_result.returncode != 0:
                    raise TargetCacheError(f"reserved planner metadata failed: {metadata_result.stderr.strip()}")
            metadata = json.loads(metadata_result.stdout)
            if reservation is not None:
                reservation.revalidate(metadata["target_directory"])
                if metadata["workspace_root"] != str(_m("ROOT")):
                    raise TargetCacheError("planner metadata changed the reserved Cargo workspace")
            if (error := _m("cli_policy_error")(_m("ROOT"))) is not None:
                raise ValueError("CLI planner changed before resolution: " + error)
            plan = _m("ci_plan").resolve(_m("ROOT"), profile=arguments.profile, base=arguments.base,
                                   source=arguments.source, metadata=metadata, env=metadata_env)
            preflight_metadata = metadata
            if arguments.reuse_report:
                plan = _m("reusable_plan")(_m("ROOT"), plan, arguments.reuse_report, env=metadata_env)
            if arguments.package or arguments.test_filter or arguments.features or arguments.lib or arguments.test is not None:
                if arguments.profile != "edit" or not arguments.package or not arguments.test_filter:
                    raise ValueError("package/filter/features require --profile edit with a nonempty package and test filter")
                plan["edit"] = edit_selection(plan["cargo_inventory"], package=arguments.package,
                                              test_filter=arguments.test_filter, features=arguments.features,
                                              lib=arguments.lib, test=arguments.test)
                plan.pop("plan_sha256")
                plan["plan_sha256"] = hashlib.sha256(json.dumps(plan, sort_keys=True).encode()).hexdigest()
        except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError, TargetCacheError) as error:
            parser.error(f"cannot resolve conservative check plan: {error}")
        mode = arguments.profile
    elif arguments.reuse_report:
        parser.error("--reuse-report requires an explicit merge plan")
    elif arguments.package or arguments.test_filter or arguments.features or arguments.lib or arguments.test is not None:
        parser.error("package/filter/features require an explicit edit plan")
    if (error := _m("cli_policy_error")(_m("ROOT"))) is not None:
        parser.error("CLI planner changed during resolution: " + error)
    runner = _m("LocalCiRunner")(
        mode=mode,
        min_free_bytes=None if arguments.min_free_gib is None else arguments.min_free_gib * GIB,
        adopt_target=arguments.adopt_target,
        plan=plan,
        resume_report=arguments.resume_report,
        carry_report=arguments.carry_report,
        over_budget_reason=arguments.over_budget_reason,
        preflight_metadata=preflight_metadata,
        quick_base=quick_base,
        quick_source=quick_source,
        test_runner=arguments.test_runner,
    )
    runner._cli_policy_bound = reservation is None
    try:
        exit_code = runner.run() if reservation is None else runner.run(reservation=reservation)
    except FileExistsError:
        print(f"run output already exists: {runner.output_dir}", file=sys.stderr)
        return 2
    except OSError as error:
        print(f"local ci could not retain its complete report at {runner.summary_path}: {error}", file=sys.stderr)
        return 2
    carried = [s for s in runner.summary.get("steps", []) if isinstance(s, dict) and s.get("execution") == "carried"]
    if carried:
        print(f"{len(carried)} step(s) carried from {runner.summary['carry']['report']}, not re-executed")
    budget = runner.summary.get("test_budget")
    if isinstance(budget, dict):
        verdict = (f"reason: {budget['over_budget_reason']}" if budget.get("over_budget_reason") else
                   "not a merge failure; record a recurring slow suite in Pulse")
        if budget.get("total_exceeded"):
            phases = budget.get("phases") or {}
            phase_text = ", ".join(
                f"{name} {phases.get(name, 0.0):.1f}s"
                for name in ("preflight", "build", "clippy", "test", "other")
            )
            print(f"warning: total merge wall time {budget['total_seconds']:.1f}s exceeds the "
                  f"{budget['total_limit_seconds']:.0f}s budget ({phase_text}); {verdict}", file=sys.stderr)
        if budget.get("test_exceeded"):
            slowest = ", ".join(f"{s['step_id']} {s['seconds']:.0f}s" for s in budget["slowest"])
            print(f"warning: merge test time {budget['test_seconds']:.0f}s exceeds the "
                  f"{budget['limit_seconds']:.0f}s budget ({slowest}); {verdict}", file=sys.stderr)
        unit_budget = budget.get("unit_budget")
        if isinstance(unit_budget, dict) and unit_budget.get("exceeded"):
            offenders = ", ".join(f"{v['step_id']} {v['seconds']:.2f}s" for v in unit_budget["violations"])
            print(f"warning: unit-tier execution exceeded {unit_budget['limit_seconds']:.1f}s "
                  f"({offenders}); {verdict}", file=sys.stderr)
    print(f"local ci {runner.summary['status']}: {runner.summary_path}")
    if mode == "health" and runner.summary["status"] == "failed":
        print(f"main is red after merge {plan['source']}: owning checks did not pass; "
              "fix forward before further merges", file=sys.stderr)
    if runner.summary["status"] == "passed" and mode == "merge":
        print(f"if the base advances: merge it, then rerun with --carry-report {runner.summary_path}")
    return exit_code

