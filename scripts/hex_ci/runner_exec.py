"""LocalCiRunner orchestration: source capture, step execution, carry/resume, and reporting."""
from __future__ import annotations

import ctypes
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import time
import uuid

from hex_ci import steps as _steps
from hex_ci import target_cache as _tc
from hex_ci.runner_target import _RunnerTargetMixin
from hex_ci.steps import (
    DEFAULT_FULL_MIN_FREE_BYTES,
    FULL_STEPS,
    GIB,
    QUICK_STEPS,
    Step,
    _parse_rust_passed_counts,
    carry_decisions,
    log_timing_estimates,
    merge_test_budget,
    module_scoped,
    qualification_steps,
    quick_steps,
)
from hex_ci.target_cache import (
    CargoTargetLock,
    FreshTargetReservation,
    InterruptedRun,
    ReportPublicationError,
    TargetCacheError,
)

ROOT = Path(__file__).resolve().parent.parent.parent


from hex_ci.runner_state import _RunnerStateMixin


class LocalCiRunner(_RunnerStateMixin, _RunnerTargetMixin):
    _facade_module = None

    def _mod(self, name: str):
        if self._facade_module is not None and hasattr(self._facade_module, name):
            return getattr(self._facade_module, name)
        return globals()[name]

    def __init__(
        self,
        root: Path | None = None,
        *,
        mode: str = "full",
        run_id: str | None = None,
        env: dict[str, str] | None = None,
        steps: tuple[Step, ...] | None = None,
        min_free_bytes: int | None = None,
        adopt_target: bool = False,
        target_state_dir: Path | None = None,
        plan: dict | None = None,
        resume_report: Path | None = None,
        carry_report: Path | None = None,
        over_budget_reason: str | None = None,
        preflight_metadata: dict | None = None,
        quick_base: str | None = None,
        quick_source: str | None = None,
        test_runner: str | None = None,
    ) -> None:
        resolved_root = self._mod("ROOT") if root is None else root
        self.root = resolved_root.resolve()
        # The CLI retains its existing policy path; imported runners require a source witness.
        self._cli_policy_bound = False
        self.over_budget_reason = over_budget_reason
        self._preflight_metadata = preflight_metadata
        self.env = dict(os.environ if env is None else env)
        resolved_runner = test_runner if test_runner is not None else self.env.get("HEX_TEST_RUNNER", "auto")
        if resolved_runner not in {"auto", "nextest", "cargo"}:
            raise ValueError(f"unsupported test runner: {resolved_runner!r}")
        self.test_runner = resolved_runner
        default_floor = DEFAULT_FULL_MIN_FREE_BYTES if mode in {"full", "merge", "release"} else 0
        self.min_free_bytes = default_floor if min_free_bytes is None else min_free_bytes
        if (
            isinstance(self.min_free_bytes, bool)
            or not isinstance(self.min_free_bytes, int)
            or not 0 <= self.min_free_bytes <= sys.maxsize
        ):
            raise ValueError("minimum free space must be a bounded nonnegative integer byte count")
        self.mode = mode
        self.plan = plan
        self.resume_report = resume_report
        self.carry_report = carry_report
        self._carry: list[dict] | None = None
        self._carry_dependency_inputs: object = None
        self._resume_evidence = None
        self._checkpoint_inputs = None
        self._checkpoint_target = None
        self.adopt_target = adopt_target
        self.target_state_dir = target_state_dir
        self.run_id = run_id or f"{datetime.now(timezone.utc):%Y%m%dT%H%M%SZ}-{uuid.uuid4().hex[:8]}"
        native_acceptance_opt_in = bool(self._mod("ci_plan").python_tests.native_acceptance_inputs(self.env))
        sharded_full_python = mode == "full" and plan is None and not native_acceptance_opt_in
        self.steps = steps if steps is not None else (
            quick_steps(self.root, self.env, base=quick_base, source=quick_source)
            if mode == "quick" and plan is None else
            qualification_steps(mode, plan, native_acceptance_opt_in=native_acceptance_opt_in,
                                sharded_full_python=sharded_full_python)
        )
        self.output_dir = self.root / "artifacts" / "local-ci" / self.run_id
        self.summary_path = self.output_dir / "summary.json"
        self.started_monotonic = time.monotonic()
        self.summary: dict[str, object] = {
            "schema_version": 2,
            "run_id": self.run_id,
            "mode": self.mode,
            "platform": sys.platform,
            # Paths alone cannot bind mutable external native fixtures/receipts
            # or Keychain state. Historical absence is unknown for reuse.
            "native_acceptance_opt_in": native_acceptance_opt_in,
            "sharded_full_python": sharded_full_python,
            "python_version": sys.version,
            "status": "incomplete",
            "repo_root": str(self.root),
            "commit": None,
            "dirty": None,
            "dirty_files": None,
            "started_at": self._mod("utc_now")(),
            "ended_at": None,
            "exit_code": None,
            "invocation_argv": list(sys.argv),
            "steps": [],
            "plan": plan,
            "minimum_free_bytes": self.min_free_bytes,
            "time_to_first_result_seconds": None,
        }
        self.git_identity: dict[str, object] | None = None
        self.cargo_identity: dict[str, object] | None = None
        self._lexical_cargo_target: Path | None = None
        self._cargo_reservation: FreshTargetReservation | None = None
        self.target_lock: CargoTargetLock | None = None
        self.target_owner_path: Path | None = None
        self.target_owner_claimed = False
        self._release_metadata = None
        self._reuse_release_metadata = False
        self._plan_metadata = None
        self._dependency_inputs = None
        self._compiler_inputs = None
        self._workspace_inputs = None
        self._path_inputs = []
        self._invalidate_dependency_profile = False

    def _run_step(self, step: Step, index: int) -> dict[str, object]:
        started = time.monotonic()
        text = None
        phase = "opening step log"
        log_path = self.output_dir / f"{index:02d}-{step.step_id}.log"
        entry: dict[str, object] = {
            "step_id": step.step_id,
            "argv": list(step.argv),
            "status": "running",
            "started_at": self._mod("utc_now")(),
            "ended_at": None,
            "start_offset_seconds": round(started - self.started_monotonic, 6),
            "duration_seconds": None,
            "timing_estimates": None,
            "exit_code": None,
            "log": str(log_path.relative_to(self.root)),
            "error": None,
            "execution": "executed",
        }
        steps = self.summary["steps"]
        if not isinstance(steps, list):
            raise RuntimeError("summary['steps'] must be a list")
        steps.append(entry)
        try:
            self._write_summary()
        except ReportPublicationError:
            entry.update(status="not_run", started_at=None, start_offset_seconds=None,
                         log=None, error="report publication failed before command admission")
            raise
        print(f"[{index}/{len(self.steps)}] {step.step_id}: running", flush=True)
        if step.step_id == "runner-tests" and self.summary.get("plan") and "python_tests" in self.summary["plan"]:
            selection = self.summary["plan"]["python_tests"]
            print("python self-tests: " + json.dumps(selection, sort_keys=True), flush=True)
        effective_argv = self._effective_step_argv(step)
        if effective_argv != step.argv:
            entry["executed_argv"] = list(effective_argv)
        try:
            with log_path.open("w", encoding="utf-8") as log, \
                    self._mod("terminal_progress")(f"checking {step.step_id}", announce=False):
                phase = "running command"
                env = self.env
                if sys.platform == "darwin" and effective_argv[:3] == ("cargo", "nextest", "run"):
                    # Keep parallel tests while preventing sibling pipe inheritance during launch.
                    env = dict(env, TOKIO_WORKER_THREADS="1")
                result = subprocess.run(
                    list(effective_argv),
                    cwd=self.root,
                    env=env,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=False,
                )
            entry["exit_code"] = result.returncode
            entry["status"] = "passed" if result.returncode == 0 else "failed"
            phase = "reading step log"
            text = log_path.read_text(errors="replace")
            rust_counts = _parse_rust_passed_counts(text)
            python_counts = [int(n) for n in re.findall(r"^Ran (\d+) tests? in ", text, re.MULTILINE)]
            skipped = [int(n) for n in re.findall(r"^OK \(skipped=(\d+)\)", text, re.MULTILINE)]
            entry["test_results"] = {"rust_passed_by_binary": rust_counts,
                                     "python_executions": python_counts, "python_skipped": skipped}
            # Nextest can exit successfully after a retry or with leaked handles.
            # Keep its exit code and counts for diagnosis, but refuse qualification.
            if effective_argv[:3] == ("cargo", "nextest", "run"):
                summaries = re.findall(
                    r"^\s*Summary \[[^\n]+?\] \d+ tests? run: ([^\n]+)", text, re.MULTILINE,
                )
                warnings = re.findall(r"\b[1-9]\d* (?:flaky|leaky)\b", " ".join(summaries))
                if warnings:
                    entry["status"] = "failed"
                    entry["error"] = "unclean nextest result: " + ", ".join(warnings)
            if step.requires_tests and (
                (result.returncode == 0 and sum(rust_counts) + sum(python_counts) - sum(skipped) <= 0)
                or (effective_argv[:3] == ("cargo", "nextest", "run") and result.returncode == 4 and sum(rust_counts) <= 0)
            ):
                entry["status"] = "failed"
                entry["error"] = "requested test scope executed no passing tests; zero-match/all-skipped is not qualification"
        except FileNotFoundError as error:
            entry["status"] = "failed"
            entry["error"] = (f"required executable not found: {error.filename}"
                              if phase == "running command" else f"log I/O failure while {phase}: {error}")
            self._retain_step_error(log_path, entry)
        except InterruptedRun:
            entry["status"] = "interrupted"
            entry["error"] = "pipeline interrupted"
            entry["exit_code"] = 130
            entry["ended_at"] = self._mod("utc_now")()
            self._retain_step_error(log_path, entry)
            raise
        except OSError as error:
            entry["status"] = "failed"
            entry["error"] = (f"command could not run: {error}" if phase == "running command"
                              else f"log I/O failure while {phase}: {error}")
            self._retain_step_error(log_path, entry)
        finally:
            ended = time.monotonic()
            duration = ended - started
            entry["ended_at"] = self._mod("utc_now")()
            entry["duration_seconds"] = round(duration, 6)
            if self.summary["time_to_first_result_seconds"] is None:
                self.summary["time_to_first_result_seconds"] = round(ended - self.started_monotonic, 6)
            if text is None:
                try:
                    text = log_path.read_text(errors="replace")
                except OSError:
                    pass  # Missing diagnostics do not change the step's result.
            if text is not None:
                entry["timing_estimates"] = log_timing_estimates(text, duration)
        self._write_summary()
        print(f"[{index}/{len(self.steps)}] {step.step_id}: {entry['status']}", flush=True)
        return entry

    @staticmethod
    def _retain_step_error(log_path: Path, entry: dict[str, object]) -> None:
        # Never replace captured output or let a second log error hide the actual failure.
        try:
            with log_path.open("a", encoding="utf-8") as log:
                log.write(f"\n{entry['error']}\n")
        except OSError as error:
            entry["log_error"] = str(error)

    def _diagnostic_text(self, text: str) -> str:
        # Console excerpts are not raw logs. Remove terminal controls and known sensitive
        # environment values without printing the environment or altering retained evidence.
        text = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)
        text = re.sub(r"[\x00-\x08\x0b-\x1f\x7f]", "", text)
        sensitive = r"token|password|passwd|secret|credential|authorization|(?:api|access|private)[_-]?key"
        for key, value in sorted(self.env.items(), key=lambda item: len(item[1]), reverse=True):
            if value and re.search(sensitive, key, re.IGNORECASE):
                text = text.replace(value, "[redacted]")
        text = re.sub(r"(?im)(\b[\w-]*(?:" + sensitive + r")[\w-]*\s*[:=]\s*)[^\n]+",
                      r"\1[redacted]", text)
        text = re.sub(r"(?i)(--[\w-]*(?:" + sensitive + r")[\w-]*\s+)(?:'[^']*'|\"[^\"]*\"|\S+)",
                      r"\1[redacted]", text)
        return text

    def _print_failure_details(self) -> None:
        """Present the settled result; diagnostics never confer qualification or execute retries."""
        status = self.summary.get("status")
        if status not in {"failed", "interrupted", "stale", "incomplete"}:
            return
        publication = self.summary.get("report_publication_error")
        stream = sys.stderr if publication else sys.stdout
        report_note = (["report publication failed: " + self._diagnostic_text(str(publication))[:2000],
                        "durable summary is unavailable or incomplete; this run does not qualify"]
                       if publication else [])
        preparation = self.summary.get("target_preparation_failure")
        if preparation:
            cache = self.summary.get("target_cache", {})
            log = cache.get("cleanup_log")
            details = [f"local ci diagnostic: {status}", f"profile: {self.mode}",
                       "step: cargo-target-preparation (preflight refusal)",
                       f"before step: {preparation['before_step']}",
                       f"summary: {self.summary_path}",
                       f"log: {self.root / log if log else 'no cleanup started; see summary'}",
                       str(self.summary.get("target_cache_error", "target preparation refused"))]
            if cache.get("cleanup_argv"):
                details.append("cleanup command: " + shlex.join(cache["cleanup_argv"])[:2000])
            details.append("rerun the original local CI invocation after resolving the refusal; prior passing stages are not a complete check set")
            print(self._diagnostic_text("\n".join(details + report_note)), file=stream, flush=True)
            return
        executed = [s for s in self.summary["steps"] if s["status"] != "not_run"]
        step = next((s for s in executed if s["status"] in {"failed", "interrupted"}),
                    executed[-1] if executed else None)
        category = "preflight refusal"
        excerpt = ""
        log_note = "log unavailable; see summary"
        if step:
            if step["log"]:
                path = self.root / step["log"]
                log_note = str(path)
                try:
                    with path.open("rb") as log:
                        log.seek(0, os.SEEK_END)
                        log.seek(max(0, log.tell() - 65536))
                        tail = log.read(65536).decode("utf-8", errors="replace")
                    lines = self._diagnostic_text(tail).splitlines()
                    marker = r"^\s*(?:error(?:\[|:)|thread .*panicked at|---- .* stdout ----|FAIL:|FAIL \[|--- STD(?:ERR|OUT):|ERROR:|Traceback \()"
                    start = next((i for i, line in enumerate(lines) if re.search(marker, line)), None)
                    if start is not None:
                        excerpt = "\n".join(line[:240] for line in lines[start:start + 20])[:4000]
                except OSError:
                    log_note += " (unreadable; failure retained in summary)"
            error = str(step.get("error") or "")
            category = ("interrupted" if step["status"] == "interrupted" else
                        "no passing tests" if "no passing tests" in error else
                        "missing executable" if "required executable not found" in error else
                        "log I/O failure" if "log I/O failure" in error else
                        "compiler failure" if re.search(r"error\[E\d+\]|error:.*could not compile|--> .*:\d+:\d+", excerpt) else
                        "test failure" if re.search(r"panicked at|stdout ----|FAIL:|FAIL \[|--- STD(?:ERR|OUT):|ERROR:|Traceback", excerpt) else
                        "command failure")
        if publication and (step is None or step["status"] not in {"failed", "interrupted"}):
            category = "report publication failure"
        result = "stale (source changed; prior results do not qualify)" if status == "stale" else status
        details = [f"local ci diagnostic: {result}", f"profile: {self.mode}",
                   f"step: {step['step_id'] if step else 'not started'} ({category})",
                   f"summary: {self.summary_path}", f"log: {log_note}"]
        if step:
            command = self._diagnostic_text(shlex.join(step["argv"]))
            truncated = len(command) > 2000
            if truncated:
                command = command[:2000] + " ... [truncated; exact argv retained in summary]"
            details.extend((f"command: {command}", f"cwd: {self.root}"))
            if publication:
                details.append(f"command result: {step['status']}; exit code: {step['exit_code']}")
            if step.get("error"):
                details.append(self._diagnostic_text(str(step["error"]))[:2000])
            if excerpt:
                details.extend(("failure excerpt (at most 20 lines / 4000 characters from last 64 KiB):", excerpt))
            else:
                details.append("no recognized compiler/test excerpt; inspect the retained log")
            rerun = "use the exact argv retained in the summary" if truncated else command
            details.append(f"rerun (diagnostic only; partial, not merge qualification): {rerun}")
        else:
            details.extend(self._diagnostic_text(str(value))[:2000]
                           for key, value in self.summary.items() if key.endswith("_error"))
        if status == "stale":
            details.append("freeze the intended candidate and rerun its required plan before qualification")
        print(self._diagnostic_text("\n".join(details + report_note)), file=stream, flush=True)

    def run(self, *, reservation: FreshTargetReservation | None = None) -> int:
        if reservation is None:
            return self._run(None)
        with reservation:
            if self.target_lock is not None or self.adopt_target or self.resume_report is not None:
                raise TargetCacheError("fresh target cannot adopt, resume, or replace held custody")
            try:
                return self._run(reservation)
            finally:
                self._cargo_reservation = None

    def _run(self, reservation: FreshTargetReservation | None) -> int:
        self.summary["native_acceptance_opt_in"] = bool(
            self._mod("ci_plan").python_tests.native_acceptance_inputs(self.env))
        self.output_dir.mkdir(parents=True, exist_ok=False)
        try:
            self._write_summary()
        except ReportPublicationError:
            self._fail_report_publication()
            try:
                self._print_failure_details()
            except (OSError, ValueError):
                pass  # An unavailable console cannot turn missing evidence into success.
            return int(self.summary["exit_code"])
        previous_handlers: dict[int, object] = {}

        def interrupt_handler(_signum: int, _frame: object) -> None:
            raise InterruptedRun

        for signum in (signal.SIGINT, signal.SIGTERM):
            previous_handlers[signum] = signal.signal(signum, interrupt_handler)

        failed = False
        try:
            invalid_ids = [step.step_id for step in self.steps
                           if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,99}", step.step_id) is None]
            if invalid_ids:
                self.summary.update(status="failed", verification_status="failed", exit_code=2,
                                    step_id_error=f"invalid step IDs: {invalid_ids!r}; expected 1–100 ASCII characters: "
                                                  "alphanumeric first, then alphanumeric, underscore or hyphen")
                print(self.summary["step_id_error"], file=sys.stderr, flush=True)
            elif (error := self._execution_policy_error()) is not None:
                key = "cli_policy_error" if self._cli_policy_bound else "runner_policy_error"
                self.summary.update(status="failed", exit_code=2, **{key: error})
            elif (error := self._step_sequence_error()) is not None:
                self.summary.update(status="failed", verification_status="failed", exit_code=2,
                                    step_sequence_error=error)
            elif not self._capture_repository_state("start_tree"):
                self.summary["status"] = "failed"
                self.summary["exit_code"] = 2
                self.summary["metadata_error"] = "could not capture exact commit and dirty state"
            elif (error := self._git_scope_error()) is not None:
                self.summary.update(status="failed", verification_status="failed", exit_code=2,
                                    git_scope_error=error)
            elif self.plan and self.plan.get("reuse") and (
                    self.summary["native_acceptance_opt_in"]
                    or self.plan["reuse"].get("native_acceptance_opt_in") is not False):
                # Recheck the actual runner environment, not only the earlier
                # resolver process, before Cargo identity/target preparation.
                self.summary.update(status="failed", exit_code=2,
                                    reuse_error="native/external acceptance opt-in is present or unknown; fresh checks required")
            elif self.plan and self.plan["qualifies_merge"] and (
                    self.summary["start_tree"]["dirty"]
                    or self.summary["start_tree"]["commit"] != self.plan["source"]
                    or self.summary["runtime_inputs"] != self.plan["runtime_inputs"]):
                self.summary.update(status="failed", exit_code=2,
                                    metadata_error="resolved plan source/inputs changed or are dirty")
            elif (any(self._uses_cargo_target(step) for step in self.steps)
                  or self.plan is not None and self.plan.get("qualifies_merge") is True) and not (
                    self._resolve_cargo_identity() if reservation is None
                    else self._resolve_cargo_identity(reservation)):
                self.summary["status"] = "failed"
                self.summary["exit_code"] = 2
                self.summary["metadata_error"] = "could not resolve exact Cargo workspace and target identity"
                print(self.summary["cargo_metadata_error"], file=sys.stderr, flush=True)
            elif (error := self._selection_error()) is not None:
                self.summary.update(status="failed", verification_status="failed", exit_code=2,
                                    selection_error=error)
            elif not self._check_disk_headroom():
                self.summary["status"] = "failed"
                self.summary["exit_code"] = 2
                print(self.summary["disk_error"], file=sys.stderr, flush=True)
            else:
                if self.mode in {"full", "merge", "release"}:
                    try:
                        self._checkpoint_inputs = self._mod("ci_checkpoint").execution_inputs(self.root, self.env, self.steps)
                    except (ValueError, OSError) as error:
                        # Ordinary validation remains available when a checkpoint
                        # cannot identify every command. No inheritance is allowed.
                        self.summary["checkpoint_unavailable"] = str(error)
                if self.resume_report is not None:
                    try:
                        if self._checkpoint_inputs is None:
                            raise ValueError("continuation executable inputs are unavailable")
                        self._resume_evidence, lineage = self._mod("ci_checkpoint").load(
                            self.root, self.resume_report, self.summary, self.steps, self._checkpoint_inputs)
                        if not self._prepare_target_cache():
                            raise ValueError(self.summary.get("target_cache_error", "target guard refused"))
                        self.summary["resume"] = lineage
                        self.summary["steps"] = self._mod("ci_checkpoint").inherited_steps(self._resume_evidence, lineage)
                    except (ValueError, OSError, KeyError, TypeError) as error:
                        self.summary["resume_error"] = str(error)
                        failed = True
                if self.carry_report is not None:
                    self._prepare_carry()
                self._write_summary()
                for index, step in enumerate(self.steps, start=1):
                    if failed:
                        break
                    if index <= len(self.summary["steps"]):
                        continue
                    if self.mode in {"full", "merge", "release"} and self._uses_cargo_target(step) and not self._check_disk_headroom():
                        print(self.summary["disk_error"], file=sys.stderr, flush=True)
                        if all("free_bytes" in p for p in self.summary["disk_headroom"]["probes"]):
                            self.summary["disk_refusal"] = {"before_step": index - 1}
                        failed = True
                        break
                    if self._uses_cargo_target(step) and self.target_lock is None:
                        if not self._prepare_target_cache():
                            self.summary["target_preparation_failure"] = {"before_step": step.step_id}
                            print(
                                self.summary.get("target_cache_error", "could not prepare Cargo target ownership"),
                                file=sys.stderr,
                                flush=True,
                            )
                            failed = True
                            break
                        if self.plan and self.plan.get("reuse") and self.plan["reuse"]["dependency_inputs"] != self._dependency_inputs:
                            self.summary["reuse_error"] = "runtime report toolchain/config/dependency inputs differ"
                            failed = True
                            break
                        if self._carry is not None and self._carry_dependency_inputs != self._dependency_inputs:
                            self._drop_carry("carried report toolchain/config/dependency inputs differ")
                    decision = self._carry[index - 1] if self._carry is not None else {"action": "run"}
                    if decision["action"] == "carry" and self.target_lock is not None:
                        self._record_carried(step, index, decision)
                        continue
                    if decision["action"] == "narrow" and self.target_lock is not None:
                        result = self._run_step(Step(step.step_id, tuple(decision["argv"]),
                                                     step.uses_cargo_target, step.requires_tests), index)
                        result["carry"] = {"planned_argv": list(step.argv),
                                           "carried_remainder_from": self._carry_origin(decision["entry"]),
                                           "reason": decision["reason"]}
                        self._write_summary()
                    else:
                        result = self._run_step(step, index)
                    if result["status"] != "passed":
                        failed = True
                        break
                if self.summary.get("resume") and not failed:
                    try:
                        self._mod("ci_checkpoint").validate_inheritance(self.root, self.summary)
                        if self._checkpoint_inputs != self._mod("ci_checkpoint").execution_inputs(self.root, self.env, self.steps):
                            raise ValueError("continuation execution inputs changed during checks")
                    except (ValueError, OSError, KeyError, TypeError) as error:
                        self.summary["resume_error"] = str(error)
                        failed = True
                if self.mode == "merge" and not failed:
                    scoped_passed = [sum(entry.get("test_results", {}).get("rust_passed_by_binary", []))
                                     for entry in self.summary["steps"]
                                     if isinstance(entry, dict) and module_scoped(tuple(entry.get("argv") or ()))
                                     and "--doc" not in (entry.get("argv") or ())]
                    if scoped_passed and sum(scoped_passed) <= 0:
                        self.summary["module_scope_error"] = (
                            "changed modules ran no tests: add boundary tests to the changed module")
                        failed = True
                if self.mode == "merge" and not failed:
                    self.summary["test_budget"] = merge_test_budget(
                        self.summary["steps"],
                        self.over_budget_reason,
                        total_wall_seconds=time.monotonic() - self.started_monotonic,
                    )
                partial = self.mode not in {"full", "merge", "release"} or self.plan is not None and not self.plan["qualifies_merge"]
                self.summary["verification_status"] = "failed" if failed else ("partial" if partial else "passed")
                self.summary["status"] = self.summary["verification_status"]
                self.summary["exit_code"] = (2 if "disk_error" in self.summary else 1) if failed else 0
        except ReportPublicationError:
            self._fail_report_publication()
        except InterruptedRun:
            self.summary["status"] = "interrupted"
            self.summary["exit_code"] = 130
            steps = self.summary["steps"]
            if isinstance(steps, list):
                for entry in steps:
                    if isinstance(entry, dict) and entry["status"] == "running":
                        entry["status"] = "interrupted"
                        entry["ended_at"] = self._mod("utc_now")()
                        entry["error"] = "pipeline interrupted"
        finally:
            try:
                if self.target_lock is not None:
                    try:
                        if self.target_owner_claimed and self.target_owner_path is not None and self.git_identity is not None:
                            try:
                                if (error := self._execution_policy_error()) is not None:
                                    raise TargetCacheError("runner policy changed during checks: " + error)
                                self._reuse_release_metadata = True
                                try:
                                    teardown_deps = self._dependency_context()
                                finally:
                                    self._reuse_release_metadata = False
                                if teardown_deps != self._dependency_inputs:
                                    raise TargetCacheError("dependency inputs changed during guarded checks")
                                self._completed_workspace_inputs()
                                self._write_target_owner(self.target_owner_path, self.git_identity, checked=self.summary.get("exit_code") == 0)
                                if self.summary.get("disk_refusal"):
                                    self._checkpoint_target = {
                                        "owner_sha256": self._mod("ci_checkpoint").owner_digest(self.target_owner_path),
                                        "target_identity": self._directory_identity(Path(self.cargo_identity["target_directory"])),
                                        "cargo_identity": self.cargo_identity,
                                        "dependency_inputs": self._dependency_inputs,
                                    }
                            except InterruptedRun:
                                self.summary.update(status="interrupted", exit_code=130,
                                                    target_owner_update_error="dependency identity interrupted; owner not advanced")
                            except Exception as error:
                                # Fingerprinting can refuse malformed paths, cycles or
                                # unsupported file types. None may bypass cleanup.
                                self.summary.update(status="incomplete", exit_code=2,
                                                    target_owner_update_error=f"{type(error).__name__}: {error}")
                    finally:
                        try:
                            release_error = self.target_lock.release()
                            if release_error is not None:
                                self.summary["target_lock_release_error"] = release_error
                        except InterruptedRun:
                            self.summary.update(status="interrupted", exit_code=130,
                                                target_lock_release_error="lock release interrupted")
                        except Exception as error:
                            self.summary.update(status="incomplete", exit_code=2,
                                                target_lock_release_error=f"{type(error).__name__}: {error}")
                        finally:
                            self.target_lock = None
                if (error := self._execution_policy_error()) is not None:
                    key = "cli_policy_error" if self._cli_policy_bound else "runner_policy_error"
                    self.summary.update(status="incomplete", exit_code=2, **{key: error})
                self.summary["ended_at"] = self._mod("utc_now")()
                if self.summary.get("start_tree") is not None:
                    if self._capture_repository_state("end_tree"):
                        start_tree = self.summary["start_tree"]
                        end_tree = self.summary["end_tree"]
                        stale = start_tree != end_tree
                        self.summary["stale"] = stale
                        if stale:
                            self.summary["verification_status"] = self.summary.get("status")
                            self.summary["status"] = "stale"
                            self.summary["exit_code"] = 3
                    else:
                        self.summary["stale"] = None
                        self.summary["status"] = "incomplete"
                        self.summary["exit_code"] = 2
                steps = self.summary["steps"]
                if isinstance(steps, list):
                    next_index = len(steps) + 1
                    for index, step in enumerate(self.steps[next_index - 1 :], start=next_index):
                        steps.append(
                            {
                                "step_id": step.step_id,
                                "argv": list(step.argv),
                                "status": "not_run",
                                "started_at": None,
                                "ended_at": None,
                                "start_offset_seconds": None,
                                "duration_seconds": None,
                                "timing_estimates": None,
                                "exit_code": None,
                                "log": None,
                                "error": "pipeline stopped before this step",
                            }
                        )
                self.summary["duration_seconds"] = round(time.monotonic() - self.started_monotonic, 6)
                if self._checkpoint_inputs is not None and self.summary.get("disk_refusal"):
                    try:
                        if self._checkpoint_inputs != self._mod("ci_checkpoint").execution_inputs(self.root, self.env, self.steps):
                            raise ValueError("execution inputs changed during original checks")
                        self.summary["checkpoint"] = self._mod("ci_checkpoint").seal(
                            self.root, self.summary, self.steps, self._checkpoint_inputs, self._checkpoint_target)
                    except (ValueError, OSError, KeyError, TypeError) as error:
                        if self.summary.get("disk_refusal"):
                            self.summary["checkpoint_unavailable"] = str(error)
                if (error := self._execution_policy_error()) is not None:
                    key = "cli_policy_error" if self._cli_policy_bound else "runner_policy_error"
                    self.summary.update(status="incomplete", exit_code=2, **{key: error})
                if self.summary.get("report_publication_error"):
                    self._fail_report_publication()
                try:
                    self._write_summary()
                except ReportPublicationError:
                    self._fail_report_publication()
            finally:
                # Even an end-snapshot or summary-write exception must restore
                # the caller's process-wide signal handlers.
                for signum, handler in previous_handlers.items():
                    signal.signal(signum, handler)
        try:
            self._print_failure_details()
        except (OSError, ValueError):
            pass  # Console failure must not replace the recorded result or cleanup.
        return int(self.summary["exit_code"] if self.summary["exit_code"] is not None else 2)

