"""LocalCiRunner scope validation, repository capture, carry/resume, and summary state."""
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


class _RunnerStateMixin:
    def _selection_error(self) -> str | None:
        """Authenticate supplied qualifying selection before target custody.

        Use the source-bound resolver and this runner's Cargo metadata, even
        for a declared metadata-only plan. Reconstruct reuse overlays through
        their existing report validation rather than trusting supplied fields.
        """
        if self.plan is None or self.plan.get("qualifies_merge") is not True:
            return None
        try:
            if self._plan_metadata is None:
                return "qualifying selection requires current Cargo metadata"
            expected = self._mod("ci_plan").resolve(self.root, profile=self.mode, base=self.plan["base"],
                                       source=self.plan["source"], metadata=self._plan_metadata, env=self.env)
            if self.plan.get("reuse"):
                expected = self._mod("reusable_plan")(self.root, expected, Path(self.plan["reuse"]["report"]), env=self.env)
            if self.plan != expected:
                return "qualifying selection differs from source-bound resolution with current Cargo metadata"
        except (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError) as error:
            return f"cannot authenticate qualifying selection: {error}"
        return None

    def _git_scope_error(self) -> str | None:
        """Check supplied qualifying Git scope independently of its own hash.

        Planner selection and Cargo metadata authentication are separate checks.
        """
        if self.plan is None or self.plan.get("qualifies_merge") is not True:
            return None
        try:
            base, source = self.plan.get("base"), self.plan.get("source")
            if any(not isinstance(sha, str) or re.fullmatch(r"[0-9a-f]{40}", sha) is None
                   for sha in (base, source)):
                return "qualifying Git scope requires canonical base and source commits"
            for sha in (base, source):
                if self._mod("ci_plan").git(self.root, "rev-parse", "--verify", sha + "^{commit}", env=self.env).decode().strip() != sha:
                    return "qualifying Git scope commit differs"
            if subprocess.run(["git", "merge-base", "--is-ancestor", base, source],
                              cwd=self.root, env=self.env, capture_output=True).returncode != 0:
                return "qualifying Git scope base is not an ancestor of source"
            tree = self._mod("ci_plan").git(self.root, "rev-parse", source + "^{tree}", env=self.env).decode().strip()
            paths = self._mod("ci_plan").changed_paths(self.root, base, source, env=self.env)
            if not paths or self.plan.get("tree") != tree or self.plan.get("paths") != paths:
                return "qualifying Git scope tree or changed paths differ from source"
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            return f"cannot authenticate qualifying Git scope: {error}"
        return None

    def delivery_source_error(self) -> str | None:
        """Check this runner module, even when another import shares its name."""
        return self._mod("delivery_source_error")(self.root)

    def _execution_policy_error(self) -> str | None:
        return self._mod("cli_policy_error")(self.root) if self._cli_policy_bound else self._mod("delivery_source_error")(self.root)

    def _step_sequence_error(self) -> str | None:
        """Reject incomplete qualifying execution before any target is prepared.

        This binds mode and execution to the submitted plan, not the plan to
        source; independent plan authentication is a separate requirement.
        """
        if self.mode not in {"full", "merge", "release"} or self.plan is not None and self.plan.get("qualifies_merge") is False:
            return None
        if self.plan is not None and self.plan.get("qualifies_merge") is not True:
            return "plan must explicitly declare its qualification status"
        if self.plan is not None and self.plan.get("profile") != self.mode:
            return "qualifying plan profile does not match runner mode"
        if self.plan is not None and any(key in self.plan for key in ("edit", "health")):
            return "qualifying plan cannot contain partial edit or health selections"
        try:
            expected = qualification_steps(
                self.mode, self.plan,
                native_acceptance_opt_in=bool(self._mod("ci_plan").python_tests.native_acceptance_inputs(self.env)),
                sharded_full_python=self.summary["sharded_full_python"],
            )
        except (KeyError, TypeError, ValueError) as error:
            return f"cannot select qualifying steps: {error}"
        if self.steps != expected:
            return "qualifying steps differ from the complete declared configuration"
        return None

    def _write_summary(self) -> None:
        temporary = self.summary_path.with_suffix(".json.tmp")
        phase = "writing temporary report"
        try:
            temporary.write_text(json.dumps(self.summary, indent=2, sort_keys=True) + "\n")
            phase = "publishing report"
            temporary.replace(self.summary_path)
        except OSError as error:
            # Preserve the last published bytes and the actual command result.
            # A later successful diagnostic write must still record this failure.
            self.summary["report_publication_error"] = f"{phase}: {error}"
            raise ReportPublicationError(error.errno, str(error)) from error

    def _fail_report_publication(self) -> None:
        self.summary["verification_status"] = "failed"
        if self.summary.get("exit_code") not in (None, 0):
            return  # Keep an existing command/refusal/interruption/stale result.
        if any(step["status"] == "failed" for step in self.summary["steps"]):
            self.summary.update(status="failed", exit_code=1)
        else:
            self.summary.update(status="incomplete", exit_code=2)

    def _capture_repository_state(self, key: str) -> bool:
        try:
            commit = self._mod("command_output")(["git", "rev-parse", "HEAD"], self.root, self.env)
            top_level = self._mod("command_output")(["git", "rev-parse", "--show-toplevel"], self.root, self.env)
            common_dir = self._mod("command_output")(["git", "rev-parse", "--git-common-dir"], self.root, self.env)
            status = self._mod("command_output")(["git", "status", "--porcelain=v1", "--untracked-files=all"], self.root, self.env)
            tracked = subprocess.run(
                ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
                cwd=self.root,
                env=self.env,
                capture_output=True,
                check=False,
            )
        except OSError as error:
            self.summary["repository_error"] = str(error)
            return False
        if (
            commit.returncode != 0
            or top_level.returncode != 0
            or common_dir.returncode != 0
            or status.returncode != 0
            or tracked.returncode != 0
        ):
            self.summary["repository_error"] = {
                "commit_exit_code": commit.returncode,
                "top_level_exit_code": top_level.returncode,
                "common_dir_exit_code": common_dir.returncode,
                "status_exit_code": status.returncode,
                "files_exit_code": tracked.returncode,
                "commit_stderr": commit.stderr.strip(),
                "top_level_stderr": top_level.stderr.strip(),
                "common_dir_stderr": common_dir.stderr.strip(),
                "status_stderr": status.stderr.strip(),
                "files_stderr": tracked.stderr.decode("utf-8", errors="replace").strip(),
            }
            return False
        dirty_files = [line for line in status.stdout.splitlines() if line]
        digest = hashlib.sha256()
        collect_runtime = key == "start_tree"
        runtime_digest = hashlib.sha256() if collect_runtime else None
        runtime_symlinks: list[str] = []
        runtime_exclusions: list[str] = []
        paths = sorted(set(path for path in tracked.stdout.split(b"\0") if path), key=os.fsdecode)
        try:
            for relative in paths:
                name = os.fsdecode(relative)
                digest.update(len(relative).to_bytes(8, "big"))
                digest.update(relative)
                path = self.root / name
                is_meta = collect_runtime and self._mod("ci_plan").metadata_path(name)
                if is_meta:
                    runtime_exclusions.append(name)
                try:
                    metadata = path.lstat()
                except FileNotFoundError:
                    digest.update(b"missing\0")
                    if runtime_digest is not None and not is_meta:
                        for value in (name.encode(), b"0", b"<missing>"):
                            runtime_digest.update(len(value).to_bytes(8, "big"))
                            runtime_digest.update(value)
                    continue
                if stat.S_ISLNK(metadata.st_mode):
                    target_bytes = os.fsencode(os.readlink(path))
                    digest.update(b"symlink\0")
                    digest.update(target_bytes)
                    if collect_runtime:
                        runtime_symlinks.append(name)
                        if not is_meta:
                            for value in (name.encode(), str(0o120000).encode(), target_bytes):
                                runtime_digest.update(len(value).to_bytes(8, "big"))
                                runtime_digest.update(value)
                elif stat.S_ISREG(metadata.st_mode):
                    digest.update(b"file\0")
                    if runtime_digest is not None and not is_meta:
                        data = path.read_bytes()
                        digest.update(data)
                        mode = 0o100755 if metadata.st_mode & 0o111 else 0o100644
                        for value in (name.encode(), str(mode).encode(), data):
                            runtime_digest.update(len(value).to_bytes(8, "big"))
                            runtime_digest.update(value)
                    else:
                        with path.open("rb") as source:
                            while chunk := source.read(1024 * 1024):
                                digest.update(chunk)
                    digest.update(str(metadata.st_mode & 0o111).encode("ascii"))
                else:
                    digest.update(f"other:{metadata.st_mode}\0".encode("ascii"))
                    if runtime_digest is not None and not is_meta:
                        for value in (name.encode(), b"0", b"<missing>"):
                            runtime_digest.update(len(value).to_bytes(8, "big"))
                            runtime_digest.update(value)
        except OSError as error:
            self.summary["repository_error"] = f"could not hash repository contents: {error}"
            return False
        snapshot = {
            "commit": commit.stdout.strip(),
            "dirty": bool(dirty_files),
            "dirty_files": dirty_files,
            "content_sha256": digest.hexdigest(),
        }
        self.summary[key] = snapshot
        if key == "start_tree":
            self.summary["runtime_inputs"] = {
                "version": self._mod("ci_plan").POLICY_VERSION,
                "sha256": runtime_digest.hexdigest(),
                "symlinks": runtime_symlinks,
                "metadata_exclusions": runtime_exclusions,
            }
            if self.mode in {"full", "merge", "release"}:
                try:
                    self._mod("ci_plan").require_qualifying_inputs(self.summary["runtime_inputs"])
                except ValueError as error:
                    self.summary["repository_error"] = str(error)
                    return False
            if re.fullmatch(r"[0-9a-f]{40}", snapshot["commit"]):
                self.env["HEX_GUARDED_BUILD_SOURCE"] = (
                    snapshot["commit"] + ":" + snapshot["content_sha256"] + ":"
                    + ("dirty" if snapshot["dirty"] else "clean"))
            self.env["HEX_GUARDED_UI_ASSETS_SHA256"] = self._ui_assets_digest()
            root_path = Path(top_level.stdout.strip()).resolve()
            common_path = Path(common_dir.stdout.strip())
            if not common_path.is_absolute():
                common_path = root_path / common_path
            self.git_identity = {
                "workspace_root": str(root_path),
                "git_common_dir": str(common_path.resolve()),
                "commit": snapshot["commit"],
                "dirty": snapshot["dirty"],
                "dirty_files": snapshot["dirty_files"],
                "content_sha256": snapshot["content_sha256"],
            }
            self.summary["source_identity"] = self.git_identity
            self.summary["commit"] = snapshot["commit"]
            self.summary["dirty"] = snapshot["dirty"]
            self.summary["dirty_files"] = snapshot["dirty_files"]
            self.summary["repository_commands"] = [
                ["git", "rev-parse", "HEAD"],
                ["git", "rev-parse", "--show-toplevel"],
                ["git", "rev-parse", "--git-common-dir"],
                ["git", "status", "--porcelain=v1", "--untracked-files=all"],
                ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
            ]
        return True

    def _ui_assets_digest(self) -> str:
        """Content digest of `hex-ui`'s repo-root embedded assets (changelog + fonts).

        Scoped strictly to `hex-ui`'s actual non-crate inputs so unrelated commits
        or edits in other crates never trigger a rebuild of `hex-ui`.
        """
        digest = hashlib.sha256()
        digest.update(b"hex-ui-assets-v1\0")
        release_notes = self.env.get("HEX_RELEASE_CHANGELOG")
        changelog = Path(release_notes) if release_notes else self.root / "changelog/generated.json"
        if not changelog.is_absolute():
            changelog = self.root / changelog
        try:
            data = changelog.read_bytes()
        except OSError:
            digest.update(b"changelog:missing\0")
        else:
            digest.update(b"changelog:file\0")
            digest.update(len(data).to_bytes(8, "big"))
            digest.update(data)
        fonts_dir = self.root / "assets/fonts"
        if fonts_dir.is_dir():
            for path in sorted(
                p for p in fonts_dir.rglob("*") if p.is_file() and p.name != ".DS_Store"
            ):
                rel = path.relative_to(self.root).as_posix().encode()
                data = path.read_bytes()
                digest.update(b"font\0")
                digest.update(len(rel).to_bytes(8, "big"))
                digest.update(rel)
                digest.update(len(data).to_bytes(8, "big"))
                digest.update(data)
        return digest.hexdigest()

    def _prepare_carry(self) -> None:
        """Decide per step from an earlier passed report; any refusal runs everything."""
        self._carry = None
        self._carry_dependency_inputs = None
        record: dict[str, object] = {"report": str(self.carry_report)}
        self.summary["carry"] = record
        try:
            raw = self.carry_report.read_bytes()
            evidence = json.loads(raw)
            record["sha256"] = hashlib.sha256(raw).hexdigest()
            if not self.plan:
                raise ValueError("base-advance carry requires a resolved merge plan")
            self._mod("validate_report_steps")(evidence, allow_carried=True)
            basis = self._mod("ci_plan").carry_basis(self.root, self.plan, evidence, env=self.env)
            decisions = carry_decisions(self.steps, evidence, basis, self.plan["cargo_inventory"])
            cache = evidence.get("target_cache")
            if not isinstance(cache, dict):
                raise ValueError("carried report lacks guarded target identity")
            dependency = cache.get("dependency_inputs")
            if not isinstance(dependency, dict):
                raise ValueError("carried report lacks guarded toolchain/dependency identity")
        except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError) as error:
            record["refused"] = f"{error}; every step runs fresh"
            print(f"carry refused: {record['refused']}", flush=True)
            return
        record.update(report_commit=basis["report_commit"], delta_paths=basis["delta_paths"],
                      delta_owners=basis["delta_owners"],
                      decisions=[{"step_id": step.step_id, "action": d["action"], "reason": d["reason"]}
                                 for step, d in zip(self.steps, decisions)])
        self._carry = decisions
        self._carry_dependency_inputs = dependency
        self._carry_report_path = str(self.carry_report.resolve())

    def _drop_carry(self, reason: str) -> None:
        self._carry = None
        self.summary["carry"]["refused"] = f"{reason}; remaining steps run fresh"
        print(f"carry refused: {self.summary['carry']['refused']}", flush=True)

    def _carry_origin(self, entry: dict) -> dict:
        """The run that actually executed a result, preserved through carry chains."""
        return entry.get("carried_from") or entry.get("carry", {}).get("carried_remainder_from") or {
            "report": self._carry_report_path, "commit": self.summary["carry"]["report_commit"],
            "log": entry.get("log")}

    def _record_carried(self, step: Step, index: int, decision: dict) -> None:
        entry = decision["entry"]
        self.summary["steps"].append({
            "step_id": step.step_id, "argv": list(step.argv), "status": "carried",
            "started_at": None, "ended_at": None, "start_offset_seconds": None,
            "duration_seconds": 0.0, "timing_estimates": None, "exit_code": 0,
            "log": None, "error": None, "execution": "carried",
            "test_results": entry.get("test_results", {}),
            "carried_from": self._carry_origin(entry), "carry_reason": decision["reason"],
        })
        self._write_summary()
        print(f"[{index}/{len(self.steps)}] {step.step_id}: carried ({decision['reason']})", flush=True)

