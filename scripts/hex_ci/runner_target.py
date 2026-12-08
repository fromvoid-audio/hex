"""Cargo identity, target cache ownership, guarded release builds, and disk headroom."""
from __future__ import annotations

from contextlib import contextmanager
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
import tempfile
import time
import uuid

from hex_ci import steps as _steps
from hex_ci import target_cache as _tc
from hex_ci.steps import GIB, Step, _is_unit_tier_step, nextest_argv, runs_rust_tests, sharded_fallback_argv
from hex_ci.target_cache import (
    CargoTargetLock,
    ExistingReleaseTargetReservation,
    FreshTargetReservation,
    InterruptedRun,
    ReportPublicationError,
    TargetCacheError,
    target_admission_pending_path,
)


from hex_ci.runner_release_guard import _RunnerReleaseGuardMixin
from hex_ci.runner_release_provenance import _RunnerReleaseProvenanceMixin


class _RunnerTargetMixin(_RunnerReleaseProvenanceMixin, _RunnerReleaseGuardMixin):
    def _resolve_cargo_identity(self, reservation: FreshTargetReservation | None = None) -> bool:
        """Resolve Cargo identity, optionally validating a pre-metadata reservation.

        A caller using the reservation must acquire it before its first Cargo
        operation and keep it alive until the eventual custody decision. This
        method resolves identity only; it does not admit or publish ownership.
        """
        self.cargo_identity = None
        self.target_owner_path = None
        self._lexical_cargo_target = None
        self.summary.pop("cargo_identity", None)
        self.summary.pop("cargo_metadata_error", None)
        self._cargo_reservation = None
        self._plan_metadata = None
        resolved = False
        try:
            resolved = self._resolve_cargo_identity_inner(reservation)
            if resolved:
                self._cargo_reservation = reservation
            return resolved
        finally:
            if not resolved:
                self.cargo_identity = None
                self.target_owner_path = None
                self._lexical_cargo_target = None
                self.summary.pop("cargo_identity", None)
                if reservation is not None:
                    if failure := reservation.close():
                        self.summary["reservation_close_error"] = failure

    def _resolve_cargo_identity_inner(self, reservation: FreshTargetReservation | None) -> bool:
        command = [
            "cargo",
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
            str(self.root / "Cargo.toml"),
        ]
        configured_target = self.env.get("CARGO_TARGET_DIR")
        if reservation is not None:
            try:
                if reservation._root != self.root or configured_target is None:
                    raise TargetCacheError("fresh target requires the same workspace and explicit target")
                reservation.revalidate(configured_target)
                expected_lock, _ = self._mod("target_state_paths")(Path(configured_target), self.target_state_dir)
                if expected_lock != reservation._lock.path:
                    raise TargetCacheError("fresh target lock namespace differs from runner")
            except TargetCacheError as error:
                reservation.close()
                self.summary["cargo_metadata_error"] = str(error)
                return False
        cached_metadata = self._preflight_metadata
        self._preflight_metadata = None
        if cached_metadata is not None:
            metadata = cached_metadata
        else:
            try:
                result = subprocess.run(
                    command,
                    cwd=self.root,
                    env=(self.env if reservation is None else dict(self.env, CARGO_CACHE_RUSTC_INFO="0")),
                    capture_output=True,
                    text=True,
                    check=False,
                )
            except OSError as error:
                if reservation is not None:
                    reservation.close()
                self.summary["cargo_metadata_error"] = f"could not resolve Cargo target: {error}"
                return False
            if result.returncode != 0:
                if reservation is not None:
                    reservation.close()
                self.summary["cargo_metadata_error"] = {
                    "exit_code": result.returncode,
                    "stderr": result.stderr.strip(),
                }
                return False
            try:
                metadata = json.loads(result.stdout)
            except json.JSONDecodeError as error:
                if reservation is not None:
                    reservation.close()
                self.summary["cargo_metadata_error"] = f"Cargo metadata was incomplete or invalid: {error}"
                return False
        try:
            raw_target = metadata["target_directory"]
            raw_workspace_root = metadata["workspace_root"]
            members = metadata["workspace_members"]
            packages = metadata["packages"]
            if (
                not isinstance(raw_target, str)
                or not isinstance(raw_workspace_root, str)
                or not isinstance(members, list)
                or not all(isinstance(member, str) for member in members)
                or not isinstance(packages, list)
            ):
                raise ValueError("Cargo metadata fields have invalid types")
            if reservation is not None:
                reservation.revalidate(raw_target)
            workspace_root = Path(raw_workspace_root).resolve()
            target = Path(raw_target)
            if not target.is_absolute():
                target = self.root / target
            self._lexical_cargo_target = target.absolute()
            if reservation is None:
                target = target.resolve()
            by_id = {
                package["id"]: package
                for package in packages
                if isinstance(package, dict)
                and isinstance(package.get("id"), str)
                and isinstance(package.get("name"), str)
                and isinstance(package.get("version"), str)
            }
            workspace_packages = []
            for member in members:
                package = by_id.get(member)
                if package is None:
                    raise ValueError("workspace package metadata is incomplete")
                workspace_packages.append(
                    {
                        "id": member,
                        "name": package["name"],
                        "version": package["version"],
                        "spec": member,
                    }
                )
            if not workspace_packages:
                raise ValueError("Cargo workspace has no members to clean safely")
        except (KeyError, TypeError, ValueError, json.JSONDecodeError, TargetCacheError) as error:
            if reservation is not None:
                reservation.close()
            self.summary["cargo_metadata_error"] = f"Cargo metadata was incomplete or invalid: {error}"
            return False

        if workspace_root != self.root:
            if reservation is not None:
                reservation.close()
            self.summary["cargo_metadata_error"] = (
                f"Cargo workspace root {workspace_root} does not match local CI root {self.root}"
            )
            return False
        if reservation is not None:
            try:
                reservation.revalidate(str(target))
            except TargetCacheError as error:
                self.summary["cargo_metadata_error"] = str(error)
                return False
        self.env["CARGO_TARGET_DIR"] = str(target)
        lock_path, owner_path = self._mod("target_state_paths")(target, self.target_state_dir)
        self.target_owner_path = owner_path
        self.cargo_identity = {
            "manifest_path": str(self.root / "Cargo.toml"),
            "workspace_root": str(workspace_root),
            "target_directory": str(target),
            "target_source": "environment" if configured_target is not None else "cargo metadata/config/default",
            "configured_target_value": configured_target,
            "metadata_command": command,
            "workspace_packages": workspace_packages,
            "lock_path": str(lock_path),
            "owner_path": str(owner_path),
        }
        self.summary["cargo_identity"] = self.cargo_identity
        self._plan_metadata = metadata
        return True

    @staticmethod
    def _uses_cargo_target(step: Step) -> bool:
        return step.uses_cargo_target or bool(
            len(step.argv) > 1
            and step.argv[0] == "cargo"
            and step.argv[1] in {"build", "check", "test", "nextest", "clippy", "run", "bench", "doc", "clean", "rustc"}
        ) or step.argv[:2] == ("python3", "scripts/test_shards.py")

    def _is_temp_cargo_stub(self) -> bool:
        path_env = self.env.get("PATH", "")
        cargo_bin = shutil.which("cargo", path=path_env)
        if not cargo_bin:
            return True
        tmp_root = Path(tempfile.gettempdir()).resolve()
        try:
            return Path(cargo_bin).resolve().is_relative_to(tmp_root)
        except OSError:
            return False

    def _nextest_available(self) -> bool:
        if self._is_temp_cargo_stub():
            return False
        return shutil.which("cargo-nextest", path=self.env.get("PATH", "")) is not None

    def _effective_step_argv(self, step: Step) -> tuple[str, ...]:
        """Select cargo-nextest (or sharded fallback) for eligible Rust test steps."""
        if not runs_rust_tests(step.argv) or step.argv[:3] == ("cargo", "nextest", "run"):
            return step.argv
        if self.test_runner == "cargo":
            return step.argv
        if self.test_runner == "nextest" or (self.test_runner == "auto" and self._nextest_available()):
            use_unit_profile = (
                _is_unit_tier_step(step.step_id, step.argv)
                and (self.root / ".config/nextest.toml").is_file()
            )
            translated = nextest_argv(
                step.argv,
                requires_tests=step.requires_tests,
                unit_tier=use_unit_profile,
            )
            return translated if translated is not None else step.argv
        if self.test_runner == "auto" and not self._is_temp_cargo_stub():
            sharded = sharded_fallback_argv(step.argv, requires_tests=step.requires_tests)
            if sharded is not None:
                return sharded
        return step.argv

    @staticmethod
    def _directory_identity(path: Path) -> dict[str, int] | None:
        try:
            status = path.stat()
        except FileNotFoundError:
            return None
        except OSError as error:
            raise TargetCacheError(f"could not inspect Cargo target identity: {error}") from error
        if not path.is_dir():
            raise TargetCacheError("resolved Cargo target path is not a directory")
        return {"device": status.st_dev, "inode": status.st_ino}

    def _load_target_owner(self, owner_path: Path, target: Path, *,
                           snapshot: bytes | None = None) -> dict[str, object] | None:
        if snapshot is None and not owner_path.exists() and not owner_path.is_symlink():
            return None
        try:
            if snapshot is None:
                if owner_path.is_symlink():
                    raise ValueError("owner marker is a symlink")
                snapshot = owner_path.read_bytes()
            value = json.loads(snapshot.decode("utf-8"))
            if not isinstance(value, dict):
                raise ValueError("owner marker is not an object")
            owner = value.get("workspace_owner")
            target_identity = value.get("target_identity")
            if (
                type(value.get("schema_version")) is not int or value["schema_version"] not in {1, 2}
                or value.get("target_directory") != str(target)
                or not isinstance(owner, dict)
                or not isinstance(owner.get("workspace_root"), str)
                or not isinstance(owner.get("git_common_dir"), str)
                or (
                    target_identity is not None
                    and (
                        not isinstance(target_identity, dict)
                        or set(target_identity) != {"device", "inode"}
                        or not all(isinstance(item, int) and not isinstance(item, bool) for item in target_identity.values())
                    )
                )
            ):
                raise ValueError("owner fields have invalid types")
            if value["schema_version"] == 2 and not isinstance(value.get("dependency_inputs"), dict):
                raise ValueError("dependency input identity is missing")
            if "dependency_inputs" in value:
                dependency = value["dependency_inputs"]
                if (not isinstance(dependency, dict) or set(dependency) != {"version", "sha256", "packages"}
                        or type(dependency["version"]) is not int or dependency["version"] != 1
                        or not isinstance(dependency["sha256"], str)
                        or not re.fullmatch(r"[0-9a-f]{64}", dependency["sha256"])
                        or not isinstance(dependency["packages"], list)
                        or any(not isinstance(p, dict) or set(p) != {"name", "version", "spec", "sha256"}
                               or not all(isinstance(v, str) and v for v in p.values())
                               or not re.fullmatch(r"[0-9a-f]{64}", p["sha256"])
                               for p in dependency["packages"])):
                    raise ValueError("malformed dependency input identity")
            return value
        except (OSError, json.JSONDecodeError, ValueError) as error:
            raise TargetCacheError(
                f"Cargo target ownership marker is malformed at {owner_path}; "
                "use a fresh target or explicitly adopt it after checking ownership"
            ) from error

    def _target_owner_record(self, owner: dict[str, object], *, checked=False) -> dict[str, object]:
        """Construct the existing dev owner schema for its writer and future admission."""
        return {
            "schema_version": 2,
            "dependency_inputs": self._dependency_inputs,
            "cache_inputs": self._cache_provenance(checked=checked),
            "target_directory": self.cargo_identity["target_directory"] if self.cargo_identity else None,
            "workspace_owner": {
                "workspace_root": owner["workspace_root"],
                "git_common_dir": owner["git_common_dir"],
            },
            "target_identity": self._directory_identity(
                Path(str(self.cargo_identity["target_directory"]))
            ) if self.cargo_identity else None,
            "recorded_at": self._mod("utc_now")(),
        }

    def _write_target_owner(self, path: Path, owner: dict[str, object], *, checked=False) -> None:
        temporary = path.with_name(f"{path.name}.{os.getpid()}.{self.run_id}.tmp")
        payload = self._target_owner_record(owner, checked=checked)
        temporary.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        temporary.replace(path)

    def _claim_fresh_dev_owner(self, reservation: FreshTargetReservation) -> dict[str, int]:
        """Publish existing dev schema and consume a pre-metadata reservation.

        The caller captures Git identity and dependency inputs before claiming.
        After success the runner must release its transferred lock. Any failure
        closes the reservation and preserves any marker that reached the disk.
        """
        transfer = None
        try:
            if (self.target_lock is not None or self._cargo_reservation is not reservation
                    or self.cargo_identity is None or self.git_identity is None):
                raise TargetCacheError("fresh dev ownership requires reserved Cargo and Git identity")
            selected = self.cargo_identity["target_directory"]
            reservation._verify(selected)
            if (reservation._root != self.root or self.env.get("CARGO_TARGET_DIR") != selected
                    or self.cargo_identity["workspace_root"] != str(self.root)
                    or self.git_identity["workspace_root"] != str(self.root)):
                raise TargetCacheError("fresh dev ownership workspace or target changed")
            target = Path(selected)
            lock_path, owner_path = self._mod("target_state_paths")(target, self.target_state_dir)
            if lock_path != reservation._lock.path or owner_path != self.target_owner_path:
                raise TargetCacheError("fresh dev ownership lock namespace differs from runner")
            self._check_target_filesystem(target)
            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed before fresh dev publication: " + error)
            record = self._target_owner_record(self.git_identity)
            pinned = os.fstat(reservation._handles[-1])
            if record["target_identity"] != {"device": pinned.st_dev, "inode": pinned.st_ino}:
                raise TargetCacheError("fresh dev owner target identity differs from reservation")
            payload = (json.dumps(record, indent=2, sort_keys=True, allow_nan=False) + "\n").encode("utf-8")
            if len(payload) > 1024 * 1024:
                raise TargetCacheError("fresh dev owner marker exceeds the bounded publication size")
            self._load_target_owner(owner_path, target, snapshot=payload)
            reservation._publish_owner(owner_path.name, payload)
            transfer = reservation._lock
            self.target_lock = transfer
            if failure := reservation._finish(transfer_lock=True):
                raise TargetCacheError(failure)
            self.target_owner_claimed = True
            return {"device": pinned.st_dev, "inode": pinned.st_ino}
        except BaseException:
            try:
                if failure := reservation.close():
                    self.summary["reservation_close_error"] = failure
            except BaseException as error:
                self.summary["reservation_close_error"] = f"cleanup interrupted: {type(error).__name__}"
            if transfer is not None and self.target_lock is transfer:
                try:
                    if failure := transfer.release():
                        self.summary["target_lock_release_error"] = failure
                except BaseException as error:
                    self.summary["target_lock_release_error"] = f"cleanup interrupted: {type(error).__name__}"
                finally:
                    self.target_lock = None
                    self.target_owner_claimed = False
            raise
        finally:
            if self._cargo_reservation is reservation:
                self._cargo_reservation = None

    def _check_target_filesystem(self, target: Path) -> None:
        try:
            observation = self._mod("ci_target_storage").inspect(target, self.env)
        except ValueError as error:
            raise TargetCacheError(str(error) + "; target preparation refused before cleanup") from error
        self.summary["target_filesystem"] = observation
        if observation.get("filesystem_type") == "exfat":
            raise TargetCacheError(
                "macOS ExFAT Cargo targets are unsupported: cleanup can fail on AppleDouble entries "
                "and test executables have exhibited launch stalls; choose a fresh APFS "
                "CARGO_TARGET_DIR and rerun normal local CI. The target and previous owner were preserved")

    def _prepare_fresh_target_cache(self, reservation: FreshTargetReservation) -> bool:
        """Capture normal dev provenance before publishing the reserved owner."""
        target = Path(reservation._target)
        try:
            reservation.revalidate(str(target))
            was_absent = reservation._absent
            self._check_target_filesystem(target)
            dependency_inputs = self._dependency_context()
            if (self._release_metadata.get("target_directory") != str(target)
                    or self._release_metadata.get("workspace_root") != str(self.root)):
                raise TargetCacheError("dependency metadata changed the reserved Cargo target or workspace")
            self._workspace_inputs = self._mod("build_inputs").workspace_snapshot(self.root, self.env, self._release_metadata)
            if (not self._capture_repository_state("fresh_locked_tree")
                    or self.summary["fresh_locked_tree"] != self.summary["start_tree"]):
                raise TargetCacheError("source changed before fresh target admission")
            self._dependency_inputs = dependency_inputs
            identity = self._claim_fresh_dev_owner(reservation)
            self.env["HEX_GUARDED_CARGO_CONFIG_FINGERPRINT"] = dependency_inputs["sha256"]
            self.summary["target_cache"] = {
                "action": "claim-fresh",
                "previous_workspace_owner": None,
                "current_workspace_owner": {key: self.git_identity[key]
                                            for key in ("workspace_root", "git_common_dir")},
                "target_identity_before": None if was_absent else identity,
                "target_identity": identity,
                "cleanup_argv": None,
                "cleanup_status": "not_needed",
                "lock_path": str(self.target_lock.path),
                "lock_acquired": True,
                "dependency_inputs": dependency_inputs,
            }
            return True
        except (TargetCacheError, OSError, ValueError) as error:
            self.summary["target_cache_error"] = str(error)
            return False

    def _prepare_target_cache(self) -> bool:
        if self._cargo_reservation is not None:
            if getattr(self._cargo_reservation, "_RESERVATION_KIND", None) == "existing_release":
                self.summary["target_cache_error"] = "existing release target reservation cannot be used for dev CI"
                return False
            return self._prepare_fresh_target_cache(self._cargo_reservation)
        if self.cargo_identity is None or self.git_identity is None:
            self.summary["target_cache_error"] = "Cargo or Git identity is unavailable"
            return False
        target = Path(str(self.cargo_identity["target_directory"]))
        lock_path, owner_path = self._mod("target_state_paths")(target, self.target_state_dir)
        holder = {
            "run_id": self.run_id,
            "workspace_root": self.git_identity["workspace_root"],
            "commit": self.git_identity["commit"],
            "target_directory": str(target),
        }
        lock = self._mod("CargoTargetLock")(lock_path, holder)
        try:
            lock.acquire()
        except TargetCacheError as error:
            self.summary["target_cache_error"] = str(error)
            return False
        self.target_lock = lock
        try:
            if (error := self._execution_policy_error()) is not None:
                prefix = ("CLI planner source changed before target lock: " if self._cli_policy_bound
                          else "runner policy source changed before target lock: ")
                raise TargetCacheError(prefix + error)
            self._check_target_filesystem(target)
            malformed_owner = False
            try:
                owner_record = self._load_target_owner(owner_path, target)
            except TargetCacheError:
                if not self.adopt_target:
                    raise
                owner_record = None
                malformed_owner = True
            current_workspace = {
                "workspace_root": self.git_identity["workspace_root"],
                "git_common_dir": self.git_identity["git_common_dir"],
            }
            target_identity = self._directory_identity(target)
            dependency_inputs = self._dependency_context()
            self._dependency_inputs = dependency_inputs
            self._path_inputs = dependency_inputs["packages"]
            self._workspace_inputs = self._mod("build_inputs").workspace_snapshot(self.root, self.env, self._release_metadata)
            self.env["HEX_GUARDED_CARGO_CONFIG_FINGERPRINT"] = dependency_inputs["sha256"]
            if self._resume_evidence is not None:
                expected = self._resume_evidence["checkpoint"]["target"]
                actual = {"owner_sha256": self._mod("ci_checkpoint").owner_digest(owner_path),
                          "target_identity": target_identity, "cargo_identity": self.cargo_identity,
                          "dependency_inputs": dependency_inputs}
                if self.adopt_target or actual != expected or owner_record["workspace_owner"] != current_workspace:
                    raise TargetCacheError("checkpoint target ownership or guarded inputs changed; start a fresh run")
                self._mod("ci_checkpoint").require_no_jobs()
                if (not self._capture_repository_state("resume_locked_tree")
                        or self.summary["resume_locked_tree"] != self.summary["start_tree"]):
                    raise TargetCacheError("checkpoint source changed before target lock")
            ownership_action = "reuse"
            cleanup_argv: list[str] | None = None
            previous_workspace = None
            if malformed_owner:
                ownership_action = "adopted"
                cleanup_argv = self._workspace_clean_argv(target)
            elif owner_record is None:
                nonempty = False
                if target.exists():
                    try:
                        nonempty = next(target.iterdir(), None) is not None
                    except OSError as error:
                        raise TargetCacheError(f"could not inspect unowned Cargo target: {error}") from error
                if nonempty and not self.adopt_target:
                    raise TargetCacheError(
                        f"Cargo target ownership is unknown at {target}; choose an empty target or pass --adopt-target"
                    )
                if nonempty:
                    ownership_action = "adopted"
                    cleanup_argv = self._workspace_clean_argv(target)
                else:
                    ownership_action = "claim-empty"
            else:
                previous_workspace = owner_record["workspace_owner"]
                prior_target_identity = owner_record.get("target_identity")
                same_workspace = previous_workspace == current_workspace
                if prior_target_identity != target_identity:
                    if not self.adopt_target:
                        raise TargetCacheError(
                            "Cargo target directory identity changed; choose a fresh target or pass --adopt-target"
                        )
                    ownership_action = "adopted"
                    cleanup_argv = self._workspace_clean_argv(target)
                elif not same_workspace and previous_workspace.get("git_common_dir") != current_workspace["git_common_dir"]:
                    if not self.adopt_target:
                        raise TargetCacheError(
                            "Cargo target is owned by a different repository; choose a fresh target or pass --adopt-target"
                        )
                    ownership_action = "adopted"
                    cleanup_argv = self._workspace_clean_argv(target)
                elif not same_workspace:
                    ownership_action = "worktree-handoff"
                    cleanup_argv = self._workspace_clean_argv(target)

            if owner_record and owner_record.get("dependency_inputs") != dependency_inputs:
                if ownership_action == "reuse":
                    ownership_action = "dependency-input-handoff"
                cleanup_argv = self._workspace_clean_argv(target)
            invalidated = self._provenance_cleanup(owner_record) if owner_record else []
            if self._invalidate_dependency_profile:
                ownership_action = "compiler-profile-handoff"
                cleanup_argv = self._workspace_clean_argv(target)[:8]
            if invalidated:
                if ownership_action == "reuse":
                    ownership_action = "source-or-compiler-handoff"
                if cleanup_argv is None:
                    cleanup_argv = self._workspace_clean_argv(target)[:8]
                for spec in invalidated:
                    name = self._clean_package_name(spec)
                    if name not in cleanup_argv:
                        cleanup_argv.extend(("--package", name))
            if cleanup_argv is not None:
                current = {p["name"]: p for p in dependency_inputs["packages"]}
                previous = owner_record.get("dependency_inputs", {}) if owner_record else {}
                for old in (previous or {}).get("packages", []):
                    if old["name"] not in current or current[old["name"]]["version"] != old["version"]:
                        raise TargetCacheError("removed/version-changed path dependency requires a fresh target")
                old_by_name = {p["name"]: p for p in (previous or {}).get("packages", [])}
                for package in dependency_inputs["packages"]:
                    if not self._invalidate_dependency_profile and old_by_name.get(package["name"]) != package:
                        cleanup_argv.extend(("--package", self._clean_package_name(package["spec"])))
                if self._has_external_build_helpers():
                    raise TargetCacheError(
                        "selective cleanup cannot account for external Cargo build scripts or proc macros; "
                        "use a fresh target with --fresh-target"
                    )

            self.summary["target_cache"] = {
                "action": ownership_action,
                "previous_workspace_owner": previous_workspace,
                "current_workspace_owner": current_workspace,
                "target_identity_before": target_identity,
                "cleanup_argv": cleanup_argv,
                "cleanup_status": "not_needed" if cleanup_argv is None else "pending",
                "lock_path": str(lock_path),
                "lock_acquired": True,
                "dependency_inputs": dependency_inputs,
            }
            if cleanup_argv is not None:
                if (error := self._execution_policy_error()) is not None:
                    raise TargetCacheError("runner policy source changed before target cleanup: " + error)
                result = self._run_target_cleanup(cleanup_argv)
                target_cache = self.summary["target_cache"]
                if not isinstance(target_cache, dict):
                    raise RuntimeError("summary['target_cache'] must be a dict")
                target_cache["cleanup_status"] = "passed" if result else "failed"
                if not result:
                    self.summary["target_cache_error"] = "workspace dev-artifact cleanup failed; previous owner was preserved"
                    return False

            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed before target publication: " + error)
            self._write_target_owner(owner_path, current_workspace)
            self.target_owner_claimed = True
            return True
        except (TargetCacheError, OSError, ValueError) as error:
            self.summary["target_cache_error"] = str(error)
            release_error = lock.release()
            if release_error is not None:
                self.summary["target_lock_release_error"] = release_error
            self.target_lock = None
            return False
        except BaseException:
            lock.release()
            self.target_lock = None
            raise

    def _workspace_clean_argv(self, target: Path) -> list[str]:
        if self.cargo_identity is None:
            raise TargetCacheError("workspace package metadata is unavailable")
        packages = self.cargo_identity["workspace_packages"]
        if not isinstance(packages, list) or not packages:
            raise TargetCacheError("workspace package list is unavailable")
        argv = [
            "cargo",
            "clean",
            "--profile",
            "dev",
            "--target-dir",
            str(target),
            "--manifest-path",
            str(self.root / "Cargo.toml"),
        ]
        for package in packages:
            if not isinstance(package, dict) or not isinstance(package.get("spec"), str):
                raise TargetCacheError("workspace package metadata is malformed")
            argv.extend(("--package", self._clean_package_name(package["spec"])))
        return argv

    def _clean_package_name(self, spec: str) -> str:
        """Cargo 1.94 clean matches names, ignoring ID URL/version qualifiers.

        Keep full IDs in provenance, but only clean a name when current complete
        metadata proves it identifies exactly one workspace or path package.
        Never use a qualifier to imply a narrower cleanup than Cargo performs.
        """
        if not isinstance(self._release_metadata, dict):
            raise TargetCacheError("complete cleanup package metadata is unavailable")
        packages = self._release_metadata["packages"]
        matches = [p for p in packages if p["id"] == spec]
        if len(matches) != 1:
            raise TargetCacheError("cleanup package is absent or ambiguous in current metadata")
        name = matches[0]["name"]
        if (not isinstance(name, str) or not name
                or sum(p["name"] == name for p in packages) != 1
                or matches[0].get("source") is not None):
            raise TargetCacheError("cleanup requires a unique workspace/path package name")
        return name

