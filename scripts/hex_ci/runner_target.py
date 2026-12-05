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


class _RunnerTargetMixin:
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
                assert isinstance(target_cache, dict)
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

    def _release_scope(self) -> list[dict[str, str]]:
        """Cargo clean ignores URL/version qualifiers: reject external name collisions."""
        metadata_env = (self.env if self._cargo_reservation is None
                        else dict(self.env, CARGO_CACHE_RUSTC_INFO="0"))
        result = self._mod("command_output")(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--all-features"], self.root, metadata_env
        )
        if result.returncode != 0:
            raise TargetCacheError(f"release package metadata failed: {result.stderr.strip()}")
        try:
            metadata = json.loads(result.stdout)
            self._release_metadata = metadata
            members = set(metadata["workspace_members"])
            packages = metadata["packages"]
            scope = sorted(
                ({"name": p["name"], "version": p["version"], "spec": p["id"]}
                 for p in packages if p["id"] in members), key=lambda p: p["name"]
            )
            names = {p["name"] for p in scope}
            if not scope or len(names) != len(scope) or any(
                p["id"] not in members and p["name"] in names for p in packages
            ):
                raise ValueError("workspace package names overlap other packages")
            if any(not all(isinstance(v, str) and v for v in p.values()) for p in scope):
                raise ValueError("invalid package fields")
            if self.cargo_identity is None or {p["spec"] for p in scope} != {
                p["spec"] for p in self.cargo_identity["workspace_packages"]
            }:
                raise ValueError("workspace package metadata changed")
            return scope
        except (KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
            raise TargetCacheError(f"unsafe release package selection: {error}") from error

    def _release_build_inputs(self, argv: list[str]) -> str:
        tools = {}
        search = os.pathsep.join(str((self.root / entry).resolve()) if not Path(entry).is_absolute() else entry
                                 for entry in self.env.get("PATH", os.defpath).split(os.pathsep))
        for tool in ("cargo", "rustc"):
            result = self._mod("command_output")([tool, "-Vv"], self.root, self.env)
            resolved = shutil.which(tool, path=search)
            if result.returncode != 0 or not result.stdout.strip() or resolved is None:
                raise TargetCacheError("cannot identify release toolchain: " + tool)
            path = Path(resolved).resolve(strict=True)
            info = path.stat()
            digest = hashlib.sha256()
            with path.open("rb") as source:
                while chunk := source.read(1024 * 1024):
                    digest.update(chunk)
            tools[tool] = {"path": str(path), "version": result.stdout,
                           "sha256": digest.hexdigest(), "mode": info.st_mode}
        key = self._mod("build_inputs").fingerprint(self.root, self.env, self._release_metadata, tools)
        self.summary["toolchain"] = tools
        self._compiler_inputs = self._mod("build_inputs").fingerprint(self.root, self.env, self._release_metadata, tools, compiler_only=True)
        return hashlib.sha256((key + json.dumps(argv)).encode()).hexdigest()

    def _dependency_context(self) -> dict:
        # Full feature metadata includes optional/dev path dependencies. Read it
        # inside the target lock, before even Python's private Cargo fixtures.
        # Teardown validation sets `_reuse_release_metadata` to reuse the
        # captured metadata while still re-hashing manifests, lockfile,
        # toolchain binaries, and path deps.
        if not self._reuse_release_metadata or self._release_metadata is None:
            self._release_scope()
        self._path_inputs = self._path_dependency_inputs()
        return {"version": 1, "sha256": self._release_build_inputs(["guarded-dev-inputs-v1"]),
                "packages": self._path_inputs}

    def _path_dependency_inputs(self) -> list[dict]:
        metadata = self._release_metadata
        members = set(metadata["workspace_members"])
        packages = [{"name": p["name"], "version": p["version"], "spec": p["id"],
                     "sha256": self._mod("build_inputs").fingerprint(self.root, {}, metadata, {},
                                                         paths=(Path(p["manifest_path"]).parent,))}
                    for p in metadata["packages"] if p["id"] not in members and p.get("source") is None]
        for package in packages:
            if sum(p["name"] == package["name"] for p in metadata["packages"]) != 1:
                raise TargetCacheError("path dependency cleanup has an ambiguous package name")
        return sorted(packages, key=lambda p: p["name"])

    def _has_external_build_helpers(self) -> bool:
        # A non-member helper can read changed workspace inputs without a
        # Cargo watch. Package fingerprints cannot bound its actual reads.
        metadata = self._release_metadata
        members = set(metadata["workspace_members"])
        return any(
            package["id"] not in members and (
                not package.get("targets") or any(
                    {"custom-build", "proc-macro"}.intersection(target.get("kind", ()))
                    for target in package["targets"]
                )
            )
            for package in metadata["packages"]
        )

    def _cache_provenance(self, *, checked=False) -> dict | None:
        if self._compiler_inputs is None:
            return None
        witness = dict(self._workspace_inputs)
        source = self.summary.get("start_tree", {})
        witness.update(commit=source.get("commit"), dirty=source.get("dirty"), checked=checked)
        return {"compiler_sha256": self._compiler_inputs, "workspace": witness, "dependencies": self._path_inputs}

    def _provenance_cleanup(self, owner: dict) -> list[str]:
        self._invalidate_dependency_profile = False
        previous = owner.get("cache_inputs")
        # Existing bounded ownership records without cache witnesses get a
        # one-time conservative invalidation; ownership/adoption is independent.
        if previous is not None:
            if (not isinstance(previous, dict) or set(previous) not in ({"compiler_sha256", "workspace"}, {"compiler_sha256", "workspace", "dependencies"})
                    or not isinstance(previous["compiler_sha256"], str)
                    or not re.fullmatch(r"[0-9a-f]{64}", previous["compiler_sha256"])
                    or not isinstance(previous["workspace"], dict)):
                raise TargetCacheError("malformed cache input provenance")
            witness = previous["workspace"]
            if (set(witness) != {"packages", "observed_ns", "commit", "dirty", "checked"}
                    or type(witness["observed_ns"]) is not int or witness["observed_ns"] <= 0
                    or type(witness["checked"]) is not bool or type(witness["dirty"]) is not bool
                    or not isinstance(witness["commit"], str) or not isinstance(witness["packages"], list)
                    or any(not isinstance(p, dict) or set(p) != {"spec", "path", "sha256", "timestamps"}
                           or not all(isinstance(v, str) and v for v in p.values())
                           or any(not re.fullmatch(r"[0-9a-f]{64}", p[k]) for k in ("sha256", "timestamps"))
                           for p in witness["packages"])):
                raise TargetCacheError("malformed workspace cache provenance")
        dependencies = previous.get("dependencies", []) if previous else []
        if (not isinstance(dependencies, list) or any(not isinstance(p, dict)
                or set(p) != {"name", "version", "spec", "sha256"}
                or not all(isinstance(v, str) and v for v in p.values())
                or not re.fullmatch(r"[0-9a-f]{64}", p["sha256"]) for p in dependencies)):
            raise TargetCacheError("malformed path dependency cache provenance")
        current = {p["name"]: p for p in self._path_inputs}
        for old in dependencies:
            if old["name"] not in current or current[old["name"]]["version"] != old["version"]:
                raise TargetCacheError("removed/version-changed path dependency requires a fresh target")
        if previous is None or previous["compiler_sha256"] != self._compiler_inputs:
            # Toolchain changes invalidate this owned profile's dependencies,
            # including registry/previously selected versions, not just members.
            # Cargo owns the profile cleanup; dev and release remain separate.
            self._invalidate_dependency_profile = True
            return []
        changed = [p["spec"] for p in self._path_inputs if p not in dependencies]
        return changed + self._mod("build_inputs").stale_workspace_packages(self.root, self.env, previous["workspace"], self._workspace_inputs)

    def _completed_workspace_inputs(self) -> None:
        current = self._mod("build_inputs").workspace_snapshot(self.root, self.env, self._release_metadata)
        if current["packages"] != self._workspace_inputs["packages"]:
            raise TargetCacheError("workspace source content/timestamps changed during guarded build")
        self._workspace_inputs = current

    def validate_release_inputs(self, report: dict) -> None:
        """Refuse drift before handing an executable to a staging consumer."""
        if (getattr(self._cargo_reservation, "_RESERVATION_KIND", None) == "existing_release"
                and self.cargo_identity is not None):
            self._cargo_reservation.revalidate(str(self.cargo_identity["target_directory"]))
        if report.get("build_cache_key") is not None and self._release_build_inputs(report["build_argv"]) != report["build_cache_key"]:
            raise TargetCacheError("release toolchain/config/dependency inputs changed during build")

    @staticmethod
    def _write_release_owner(
        path: Path,
        payload: dict[str, object],
        *,
        before_replace=None,
        reserved_exchange: tuple[FreshTargetReservation, os.stat_result, bytes, str] | None = None,
    ) -> os.stat_result | None:
        if path.is_symlink():
            raise TargetCacheError("release ownership marker is a symlink")
        if reserved_exchange is None:
            temporary = path.with_name(f"{path.name}.{os.getpid()}.{uuid.uuid4().hex}.tmp")
            with temporary.open("x", encoding="utf-8") as stream:
                json.dump(payload, stream, indent=2, sort_keys=True)
                stream.write("\n")
                stream.flush()
                os.fsync(stream.fileno())
                if before_replace is not None:
                    before_replace()
                    if not FreshTargetReservation._same_regular_file(
                            temporary.lstat(), os.fstat(stream.fileno())):
                        raise TargetCacheError("ready release staging marker identity changed")
            temporary.replace(path)
            descriptor = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
            return

        reservation, expected_owner, expected_pending_bytes, selected_target = reserved_exchange
        directory = reservation._state_fd
        owner_name = path.name
        temporary_name = f"{owner_name}.{os.getpid()}.{uuid.uuid4().hex}.tmp"
        ready_bytes = (json.dumps(payload, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()
        ready_stat: os.stat_result | None = None
        exchanged = False

        def open_new(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW, 0o600, dir_fd=directory)

        def open_readonly(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)

        def unlink_if_matches(name: str, expected_stat: os.stat_result) -> None:
            try:
                current = os.stat(name, dir_fd=directory, follow_symlinks=False)
            except FileNotFoundError:
                return
            if FreshTargetReservation._same_regular_file(current, expected_stat):
                try:
                    os.unlink(name, dir_fd=directory)
                except FileNotFoundError:
                    pass

        try:
            with open(temporary_name, "xb", opener=open_new) as stream:
                ready_stat = os.fstat(stream.fileno())
                stream.write(ready_bytes)
                stream.flush()
                os.fsync(stream.fileno())
                if before_replace is not None:
                    before_replace()
                current_stage = os.stat(temporary_name, dir_fd=directory, follow_symlinks=False)
                if not FreshTargetReservation._same_regular_file(current_stage, ready_stat):
                    raise TargetCacheError("ready release staging marker identity changed")

            # Atomically exchange temporary_name <-> owner_name without overwriting
            # either inode. If a noncooperating same-user process substituted
            # owner_name after before_replace(), its competing inode is moved intact
            # into temporary_name and restored below without losing any bytes.
            try:
                _tc._api("FreshTargetReservation", FreshTargetReservation, type(reservation)._facade_module)._exchange_entries(directory, temporary_name, owner_name)
                exchanged = True
            except OSError as error:
                raise TargetCacheError(
                    f"atomic release owner exchange failed (pending owner preserved): {error}"
                ) from error

            # Authenticate the swapped-out entry at temporary_name against our exact
            # expected pending inode and bytes.
            swapped_out_matches = False
            try:
                with open(temporary_name, "rb", opener=open_readonly) as swapped:
                    swapped_stat = os.fstat(swapped.fileno())
                    swapped_bytes = swapped.read(len(expected_pending_bytes) + 1)
                    swapped_out_matches = (
                        FreshTargetReservation._same_regular_file(swapped_stat, expected_owner)
                        and swapped_bytes == expected_pending_bytes
                    )
            except OSError:
                swapped_out_matches = False

            custody_error: BaseException | None = None
            if swapped_out_matches:
                try:
                    reservation._verify(selected_target, release_owner=ready_stat, require_empty=False)
                    reservation._require_owner_payload(owner_name, ready_stat, ready_bytes)
                    reservation._verify(selected_target, release_owner=ready_stat, require_empty=False)
                except BaseException as error:
                    custody_error = error

            if not swapped_out_matches or custody_error is not None:
                # Roll back the atomic exchange if owner_name is still our ready inode,
                # restoring the competing (or pending) inode intact at owner_name.
                try:
                    current_owner = os.stat(owner_name, dir_fd=directory, follow_symlinks=False)
                    if FreshTargetReservation._same_regular_file(current_owner, ready_stat):
                        _tc._api("FreshTargetReservation", FreshTargetReservation, type(reservation)._facade_module)._exchange_entries(directory, temporary_name, owner_name)
                        os.fsync(directory)
                        unlink_if_matches(temporary_name, ready_stat)
                        os.fsync(directory)
                except OSError:
                    # Preserve both entries on disk if rollback cannot complete safely.
                    pass
                if not swapped_out_matches:
                    raise TargetCacheError(
                        "competing release owner replaced pending marker during final publication; "
                        "preserved competing owner bytes"
                    )
                assert custody_error is not None
                raise custody_error

            os.fsync(directory)
            unlink_if_matches(temporary_name, expected_owner)
            os.fsync(directory)
            return ready_stat
        except BaseException:
            if not exchanged and ready_stat is not None:
                unlink_if_matches(temporary_name, ready_stat)
            raise

    def inspect_recreated_release_target(self) -> dict[str, object]:
        """Read-only explicit recovery authority, while the target lock is held.

        This never adopts an unknown/foreign owner or certifies its old artifact.
        The caller must revalidate the returned hash and replacement identity at
        the guarded mutation boundary; ordinary automatic restart stays stricter.
        """
        if self.target_lock is None or self.cargo_identity is None:
            raise TargetCacheError("recreated-target inspection requires target ownership")
        target = Path(str(self.cargo_identity["target_directory"]))
        lexical = self._lexical_cargo_target
        if lexical is None:
            raise TargetCacheError("recreated target has no lexical path evidence")
        for path in (lexical, *lexical.parents):
            if path.is_symlink():
                raise TargetCacheError("recreated target path contains a symlink")
        identity = self._directory_identity(target)
        if identity is None:
            raise TargetCacheError("recreated target must exist")
        _, dev_owner = self._mod("target_state_paths")(target, self.target_state_dir)
        owner = dev_owner.with_name(dev_owner.name.replace(".owner.json", ".release-owner.json"))
        try:
            descriptor = os.open(owner, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(descriptor, "rb") as stream:
                if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                    raise ValueError("owner is not regular")
                raw = stream.read(128 * 1024 + 1)
            if len(raw) > 128 * 1024:
                raise ValueError("owner exceeds bounded metadata size")
            record = json.loads(raw)
            workspace = {k: self.git_identity[k] for k in ("workspace_root", "git_common_dir")}
            previous = record["source"]
            old_identity = record["target_identity"]
            def hex_string(value, size):
                return (isinstance(value, str) and len(value) == size
                        and all(c in "0123456789abcdef" for c in value))
            if (type(record.get("schema_version")) is not int or record["schema_version"] != 1
                    or record.get("profile") != "release"
                    or record.get("state") not in {"pending", "ready"}
                    or record.get("target_directory") != str(target)
                    or record.get("workspace_owner") != workspace
                    or not isinstance(old_identity, dict) or set(old_identity) != {"device", "inode"}
                    or any(type(old_identity[k]) is not int or old_identity[k] < (1 if k == "inode" else 0)
                           for k in ("device", "inode"))
                    or (old_identity == identity and record["state"] != "pending")
                    or not isinstance(previous, dict)
                    or set(previous) != {"commit", "dirty", "dirty_files", "content_sha256"}
                    or previous["dirty"] is not False or previous["dirty_files"] != []
                    or not hex_string(previous["commit"], 40)
                    or not hex_string(previous["content_sha256"], 64)):
                raise ValueError("owner is not this repository's prior target")
            scope = self._release_scope()
            packages = record["packages"]
            if (not isinstance(packages, list) or not packages
                    or any(not isinstance(p, dict) or set(p) != {"name", "version", "spec"}
                           or not all(isinstance(v, str) and v for v in p.values()) for p in packages)):
                raise ValueError("invalid prior package scope")
            names = {p["name"] for p in packages}
            if len(names) != len(packages) or packages != [p for p in scope if p["name"] in names]:
                raise ValueError("prior package ownership changed")
            source = self.summary["start_tree"]
            if not hex_string(source["commit"], 40):
                raise ValueError("current source has no exact commit")
            ancestry = subprocess.run(["git", "merge-base", "--is-ancestor", previous["commit"],
                                      source["commit"]], cwd=self.root, env=self.env,
                                     capture_output=True, check=False)
            if ancestry.returncode != 0:
                raise ValueError("prior owner source is not an ancestor of current source")
            if record["state"] == "ready":
                artifact = record["artifact"]
                argv = record["build_argv"]
                if (not isinstance(artifact, dict) or set(artifact) != {"path", "sha256"}
                        or not isinstance(artifact["path"], str)
                        or not Path(artifact["path"]).is_absolute()
                        or ".." in Path(artifact["path"]).parts
                        or target / "release" not in Path(artifact["path"]).parents
                        or not hex_string(artifact["sha256"], 64)
                        or not isinstance(argv, list) or not all(isinstance(a, str) for a in argv)
                        or argv[:2] != ["cargo", "build"] or "--release" not in argv):
                    raise ValueError("malformed historical release artifact")
            if (not self._capture_repository_state("recovery_inspected_tree")
                    or self.summary["recovery_inspected_tree"] != source
                    or self._directory_identity(target) != identity):
                raise ValueError("source or replacement changed during inspection")
            return {"owner_sha256": hashlib.sha256(raw).hexdigest(), "target_identity": identity}
        except (OSError, KeyError, TypeError, ValueError) as error:
            raise TargetCacheError(f"recreated release target inspection refused: {error}") from error

    def _prepare_release_target(self, reservation: FreshTargetReservation | None) -> tuple[Path, Path, CargoTargetLock]:
        if (error := self._execution_policy_error()) is not None:
            raise TargetCacheError("runner policy source mismatch at release admission: " + error)
        self.output_dir.mkdir(parents=True, exist_ok=True)
        if not self._capture_repository_state("start_tree") or self.summary["start_tree"]["dirty"]:
            raise TargetCacheError("release preparation requires exact clean source")
        try:
            self._mod("ci_plan").require_qualifying_inputs(self.summary["runtime_inputs"])
        except ValueError as error:
            raise TargetCacheError(str(error)) from error
        resolved = (self._resolve_cargo_identity() if reservation is None
                    else self._resolve_cargo_identity(reservation))
        if not resolved or not self._check_disk_headroom():
            raise TargetCacheError(f"release preparation failed: {self.summary}")
        target = Path(str(self.cargo_identity["target_directory"]))
        lock_path, dev_owner_path = self._mod("target_state_paths")(target, self.target_state_dir)
        owner_path = dev_owner_path.with_name(FreshTargetReservation._release_marker_name(dev_owner_path.name))
        if reservation is not None:
            return target, owner_path, reservation._lock
        lock = self._mod("CargoTargetLock")(lock_path, {
            "run_id": self.run_id, "profile": "release", "target_directory": str(target),
            "workspace_root": str(self.root), "commit": self.git_identity["commit"],
        })
        lock.acquire()
        return target, owner_path, lock

    @contextmanager
    def guarded_release(self, *, adopt: bool = False, expected_owner_sha256: str | None = None,
                        expected_recreated_target_identity: dict[str, int] | None = None,
                        recovery_inactive_check=None, requested_build_argv: list[str] | None = None,
                        verification_check=None, reservation: FreshTargetReservation | None = None):
        """Explicit release handoff; caller must identify its artifact before exit.

        An opt-in FreshTargetReservation holds the original lock and empty target
        inode through build completion and publishes its first pending owner
        create-only. An opt-in ExistingReleaseTargetReservation acquires an
        explicit existing owned target and its release owner before Cargo
        metadata, retains their pinned identities and bytes through pending
        publication, optional recovery (`adopt=True`) and artifact consumption,
        and exchanges owner markers atomically without losing competing owners.
        A release build with locked arguments may reuse only a target verified
        empty at first admission under the same exact source and input witness.
        Ordinary callers acquire the same target-wide lock as before. Exceptions
        leave any published pending ownership for explicit recovery.
        """
        lock = None
        cache_key_name = "CARGO_CACHE_RUSTC_INFO"
        prior_cache_setting = self.env.get(cache_key_name)
        existing_reservation = (
            reservation
            if getattr(reservation, "_RESERVATION_KIND", None) == "existing_release"
            else None
        )
        fresh_reservation = (
            reservation if reservation is not None and existing_reservation is None else None
        )
        try:
            if self.target_lock is not None:
                raise TargetCacheError("release preparation requires an unheld runner")
            if fresh_reservation is not None:
                if adopt or expected_owner_sha256 is not None or expected_recreated_target_identity is not None:
                    raise TargetCacheError("fresh release reservation cannot adopt or recover an owner")
                # Full metadata must leave the reserved target empty. Verify
                # that property again before admitting the release owner.
                self.env[cache_key_name] = "0"
            elif existing_reservation is not None:
                if expected_recreated_target_identity is not None:
                    raise TargetCacheError(
                        "existing release reservation cannot use recreated-target recovery"
                    )
                self.env[cache_key_name] = "0"
            target, owner_path, lock = self._prepare_release_target(reservation)
            self.target_lock = lock
            lock_path = lock.path
            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed before release lock: " + error)
            self._check_target_filesystem(target)
            # Full Cargo metadata can create .rustc_info.json. Record the target
            # before that command while holding the same lock used for handoff.
            initial_identity = self._directory_identity(target)
            initially_empty = initial_identity is None or not any(target.iterdir())
            if not initially_empty and not adopt and not os.path.lexists(owner_path):
                raise TargetCacheError("release ownership is unknown; explicit adoption or an empty target required")
            replacement = expected_recreated_target_identity
            if replacement is not None:
                if (not adopt or expected_owner_sha256 is None
                        or not isinstance(replacement, dict) or set(replacement) != {"device", "inode"}
                        or any(type(replacement[k]) is not int or replacement[k] < (1 if k == "inode" else 0)
                               for k in ("device", "inode"))
                        or not callable(recovery_inactive_check)):
                    raise TargetCacheError("explicit recreated-target recovery requires identity, owner hash and inactivity check")
                inspected = self.inspect_recreated_release_target()
                if inspected != {"owner_sha256": expected_owner_sha256, "target_identity": replacement}:
                    raise TargetCacheError("recreated target or owner changed since inspection")
            expected_owner_bytes = None
            if expected_owner_sha256 is not None:
                if (not adopt or len(expected_owner_sha256) != 64
                        or any(c not in "0123456789abcdef" for c in expected_owner_sha256)):
                    raise TargetCacheError("expected release owner requires explicit adoption and its SHA256")
                if existing_reservation is not None:
                    existing_reservation.revalidate(str(target))
                    expected_owner_bytes = existing_reservation.owner_bytes
                    if hashlib.sha256(expected_owner_bytes).hexdigest() != expected_owner_sha256:
                        raise TargetCacheError("release owner changed since restart inspection; preserved unchanged")
                else:
                    try:
                        descriptor = os.open(owner_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                        with os.fdopen(descriptor, "rb") as stream:
                            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                                raise TargetCacheError("expected release owner is not a regular file")
                            expected_owner_bytes = stream.read(128 * 1024 + 1)
                        if (len(expected_owner_bytes) > 128 * 1024
                                or hashlib.sha256(expected_owner_bytes).hexdigest() != expected_owner_sha256):
                            raise TargetCacheError("release owner changed since restart inspection; preserved unchanged")
                    except OSError as error:
                        raise TargetCacheError("expected release owner is unavailable; preserved unchanged") from error
            # Recheck source after acquiring ownership; a changed checkout refuses.
            if not self._capture_repository_state("release_locked_tree") or self.summary["release_locked_tree"] != self.summary["start_tree"]:
                raise TargetCacheError("release source changed before lock acquisition")
            scope = self._release_scope()
            if reservation is not None and (self._release_metadata.get("target_directory") != str(target)
                    or self._release_metadata.get("workspace_root") != str(self.root)):
                raise TargetCacheError("release metadata changed the reserved Cargo target or workspace")
            if existing_reservation is not None:
                existing_reservation.revalidate(str(target))
            if verification_check is not None:
                verification_check()
            if existing_reservation is not None:
                existing_reservation.revalidate(str(target))
            cache_key = None
            if requested_build_argv is not None:
                try:
                    cache_key = self._release_build_inputs(requested_build_argv)
                except (KeyError, ValueError, TypeError, OSError) as error:
                    raise TargetCacheError(f"cannot identify incremental release inputs: {error}") from error
            self._workspace_inputs = self._mod("build_inputs").workspace_snapshot(self.root, self.env, self._release_metadata)
            self._path_inputs = self._path_dependency_inputs()
            workspace = {k: self.git_identity[k] for k in ("workspace_root", "git_common_dir")}
            source = self.summary["start_tree"]
            if reservation is not None:
                if (not self._capture_repository_state("release_admission_tree")
                        or self.summary["release_admission_tree"] != source):
                    raise TargetCacheError("release source changed before reserved publication")
                reservation.revalidate(str(target))
                pinned = os.fstat(reservation._handles[-1])
                identity = {"device": pinned.st_dev, "inode": pinned.st_ino}
            else:
                identity = self._directory_identity(target)
            record = None
            malformed = False
            if existing_reservation is not None:
                try:
                    record = ExistingReleaseTargetReservation._validate_release_owner_record(
                        json.loads(existing_reservation.owner_bytes.decode("utf-8")), str(target)
                    )
                except (UnicodeDecodeError, ValueError, TypeError) as error:
                    raise TargetCacheError(f"malformed release ownership: {error}") from error
            elif owner_path.exists() or owner_path.is_symlink():
                try:
                    if owner_path.is_symlink():
                        raise ValueError("symlink marker")
                    record = ExistingReleaseTargetReservation._validate_release_owner_record(
                        json.loads(expected_owner_bytes if expected_owner_bytes is not None else owner_path.read_text()),
                        str(target),
                    )
                except (ValueError, TypeError, OSError) as error:
                    if not adopt or expected_owner_sha256 is not None:
                        raise TargetCacheError(f"malformed release ownership: {error}") from error
                    record = None
                    malformed = True
            if record is not None:
                # Automatic restart recovery retains the inspected owner, not
                # manual adoption's permission to take over another target.
                if expected_owner_sha256 is not None and (
                        (replacement is None and record["target_identity"] != identity)
                        or record["workspace_owner"] != workspace):
                    raise TargetCacheError("release target identity/workspace changed since restart inspection; preserved unchanged")
                old_scope = [(p["name"], p["version"]) for p in record["packages"]]
                old_names = {name for name, _version in old_scope}
                retained_scope = [(p["name"], p["version"]) for p in scope if p["name"] in old_names]
                # New members are cleanable through the current workspace; every
                # old member must still be present with its original name/version.
                if old_scope != retained_scope:
                    raise TargetCacheError("removed, renamed or version-changed workspace packages require a fresh release target")
                if record["state"] == "pending" and not adopt:
                    raise TargetCacheError("release handoff is pending; explicit adoption/recovery required")
                if (record.get("target_identity") != identity or record["workspace_owner"].get("git_common_dir") != workspace["git_common_dir"]) and not adopt:
                    raise TargetCacheError("release target identity/repository changed; explicit adoption required")
            # An existing dev marker is NOT evidence of release ownership.
            populated = target.exists() and any(target.iterdir())
            if record is None and not adopt:
                if not initially_empty:
                    raise TargetCacheError("release ownership is unknown; explicit adoption or an empty target required")
                if target.is_symlink() or (initial_identity is not None and identity != initial_identity):
                    raise TargetCacheError("fresh release target identity changed during preflight")
                # Only Cargo's metadata cache may have appeared since the
                # locked empty-target observation; never accept a symlink or
                # an unrelated file as evidence of an empty target.
                entries = list(target.iterdir()) if target.exists() else []
                if any(p.name != ".rustc_info.json" or not stat.S_ISREG(p.lstat().st_mode)
                       for p in entries):
                    raise TargetCacheError("fresh release target changed during preflight")
                populated = False
            same_owner = bool(record and record.get("target_identity") == identity
                              and record["workspace_owner"] == workspace and record["source"] == source)
            if cache_key is not None:
                # Build scripts and proc macros can read tracked files from
                # outside their package without declaring Cargo watches.
                # Package cleanup cannot establish a new dependency lineage.
                reuse = (same_owner and record.get("build_cache_origin") == "empty-target-v1"
                         and record.get("build_cache_key") == cache_key)
                if not reuse and (record is not None or populated or adopt):
                    raise TargetCacheError(
                        "release cache does not prove an empty origin for these inputs; "
                        "choose a fresh release target with --fresh-release-target"
                    )
            else:
                reuse = same_owner and record["state"] == "ready" and not adopt
            invalidated = self._provenance_cleanup(record) if record else []
            pending = {"schema_version": 1, "profile": "release", "state": "pending",
                       "target_directory": str(target), "target_identity": identity,
                       "workspace_owner": workspace, "source": source, "packages": scope,
                       "recorded_at": self._mod("utc_now")(), "cache_inputs": self._cache_provenance()}
            if cache_key is not None:
                pending["build_cache_key"] = cache_key
                pending["build_cache_origin"] = "empty-target-v1"
                self.env["HEX_GUARDED_CARGO_CONFIG_FINGERPRINT"] = cache_key
            report = {**pending, "owner_path": str(owner_path), "lock_path": str(lock_path),
                      "action": ("compiler-profile-handoff" if self._invalidate_dependency_profile else
                                 "source-or-dependency-handoff" if invalidated and reuse else
                                 "reuse" if reuse else ("adopted" if adopt else "handoff")),
                      "cleanup_status": "not_needed", "previous_owner": record,
                      "malformed_previous_owner": malformed}
            if replacement is not None:
                # Last check before pending ownership/cleanup, under the SAME
                # target lock. No process control is permitted by this callback.
                recovery_inactive_check()
                if self.inspect_recreated_release_target() != inspected:
                    raise TargetCacheError("recreated target or owner changed before mutation")
                report["explicit_recreated_target"] = inspected
            self.summary["release_target_cache"] = report
            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed before release publication: " + error)
            if fresh_reservation is not None:
                pending_bytes = (json.dumps(pending, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()
                if len(pending_bytes) > 128 * 1024:
                    raise TargetCacheError("fresh release owner marker exceeds the bounded publication size")
                fresh_owner = fresh_reservation._publish_owner(owner_path.name, pending_bytes, release=True)
            elif existing_reservation is not None:
                pending_bytes = (json.dumps(pending, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()
                if len(pending_bytes) > ExistingReleaseTargetReservation.MAX_OWNER_BYTES:
                    raise TargetCacheError("existing release owner marker exceeds the bounded publication size")
                initial_owner_stat = existing_reservation._owner_stat
                initial_owner_bytes = existing_reservation._owner_bytes

                def verify_initial_owner():
                    existing_reservation._verify(str(target))

                published_pending = self._write_release_owner(
                    owner_path,
                    pending,
                    before_replace=verify_initial_owner,
                    reserved_exchange=(existing_reservation, initial_owner_stat, initial_owner_bytes, str(target)),
                )
                assert published_pending is not None
                existing_reservation._adopt_published_owner(published_pending, pending_bytes)
                fresh_owner = published_pending
            else:
                self._write_release_owner(owner_path, pending)
            if (not reuse or invalidated or self._invalidate_dependency_profile) and populated:
                argv = self._workspace_clean_argv(target) if not reuse and not self._invalidate_dependency_profile else self._workspace_clean_argv(target)[:8]
                argv[3] = "release"
                for spec in invalidated:
                    name = self._clean_package_name(spec)
                    if name not in argv:
                        argv.extend(("--package", name))
                report["cleanup_argv"] = argv
                report["cleanup_status"] = "pending"
                if (error := self._execution_policy_error()) is not None:
                    raise TargetCacheError("runner policy source changed before release cleanup: " + error)
                if existing_reservation is not None:
                    existing_reservation.revalidate(str(target))
                # Keep release and dev cleanup evidence independent.
                log_path = self.output_dir / "release-handoff-clean.log"
                with log_path.open("w") as log:
                    result = subprocess.run(argv, cwd=self.root, env=self.env, stdout=log,
                                            stderr=subprocess.STDOUT, check=False)
                report.update(cleanup_exit_code=result.returncode, cleanup_log=str(log_path))
                if result.returncode != 0:
                    report["cleanup_status"] = "failed"
                    raise TargetCacheError("release cleanup failed; pending owner retained")
                report["cleanup_status"] = "passed"
            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed during release preparation: " + error)
            if existing_reservation is not None:
                existing_reservation.revalidate(str(target))
            yield report
            if requested_build_argv is not None and report.get("build_argv") != requested_build_argv:
                raise TargetCacheError("release build arguments differ from locked cache identity")
            if requested_build_argv is not None and self._release_build_inputs(requested_build_argv) != cache_key:
                raise TargetCacheError("release toolchain/config/dependency inputs changed during build")
            if not isinstance(report.get("artifact"), dict) or report.get("build_exit_code") != 0:
                raise TargetCacheError("release artifact identification is required")
            artifact = report["artifact"]
            if self.identify_release_artifact(Path(artifact["path"]), report["build_argv"]) != artifact:
                raise TargetCacheError("release artifact changed before ownership completion")
            if not self._capture_repository_state("release_end_tree") or self.summary["release_end_tree"] != source:
                raise TargetCacheError("release source changed during build")
            self._completed_workspace_inputs()
            pending["cache_inputs"] = self._cache_provenance(checked=True)
            pending.update(state="ready", target_identity=(identity if reservation is not None
                           else self._directory_identity(target)),
                           artifact=report["artifact"], build_argv=report.get("build_argv"), recorded_at=self._mod("utc_now")())
            if (error := self._execution_policy_error()) is not None:
                raise TargetCacheError("runner policy source changed during release: " + error)
            if reservation is not None:
                def verify_pending_owner():
                    reservation._verify(str(target), release_owner=fresh_owner, require_empty=False)
                    reservation._require_owner_payload(owner_path.name, fresh_owner, pending_bytes)
                    reservation._verify(str(target), release_owner=fresh_owner, require_empty=False)

                published_ready = self._write_release_owner(
                    owner_path,
                    pending,
                    before_replace=verify_pending_owner,
                    reserved_exchange=(reservation, fresh_owner, pending_bytes, str(target)),
                )
                if existing_reservation is not None and published_ready is not None:
                    ready_bytes = (
                        json.dumps(pending, indent=2, sort_keys=True, allow_nan=False) + "\n"
                    ).encode()
                    existing_reservation._adopt_published_owner(published_ready, ready_bytes)
            else:
                self._write_release_owner(owner_path, pending)
            report["state"] = "ready"
        except BaseException as error:
            if lock is not None:
                self.summary["release_target_error"] = {"type": type(error).__name__, "message": str(error)}
            raise
        finally:
            try:
                if lock is not None:
                    self._write_summary()
            finally:
                if lock is not None:
                    self.target_lock = None
                if reservation is not None:
                    self._cargo_reservation = None
                    if prior_cache_setting is None:
                        self.env.pop(cache_key_name, None)
                    else:
                        self.env[cache_key_name] = prior_cache_setting
                    error = reservation.close()
                else:
                    error = lock.release() if lock is not None else None
            if error:
                raise TargetCacheError(error)

    def identify_release_artifact(self, path: Path, argv: list[str]) -> dict[str, str]:
        """Identify the Cargo-reported optimized executable while still locked."""
        if self.target_lock is None or self.cargo_identity is None:
            raise TargetCacheError("release artifact identification requires target ownership")
        if argv[:2] != ["cargo", "build"] or "--release" not in argv or "--target-dir" in argv:
            raise TargetCacheError("unsupported release build arguments")
        target = Path(str(self.cargo_identity["target_directory"]))
        if getattr(self._cargo_reservation, "_RESERVATION_KIND", None) == "existing_release":
            self._cargo_reservation.revalidate(str(target))
        lexical = path.absolute()
        resolved = lexical.resolve()
        # Cargo's owned target is canonical. System aliases above it (macOS
        # /var -> /private/var, for example) are not artifact symlinks. Locate
        # the outermost lexical spelling of that same root, then inspect every
        # component below it without resolving away an in-target symlink.
        roots = [p for p in reversed(lexical.parents) if p.resolve() == target]
        root = roots[0] if roots else None
        if (target.resolve() != target or root is None or root.is_symlink()
                or self._directory_identity(root) != self._directory_identity(target)
                or not resolved.is_relative_to(target) or not lexical.is_file()):
            raise TargetCacheError("release artifact is not a plain file inside the owned target")
        relative = lexical.relative_to(root)
        component = root
        for part in relative.parts:
            if part == "..":
                raise TargetCacheError("release artifact traverses outside its target-relative path")
            component = component / part
            if component.is_symlink():
                raise TargetCacheError("release artifact is not a plain file inside the owned target")
        digest = hashlib.sha256()
        with path.open("rb") as stream:
            while chunk := stream.read(1024 * 1024):
                digest.update(chunk)
        if getattr(self._cargo_reservation, "_RESERVATION_KIND", None) == "existing_release":
            self._cargo_reservation.revalidate(str(target))
        return {"path": str(resolved), "sha256": digest.hexdigest()}

    def _run_target_cleanup(self, argv: list[str]) -> bool:
        started = time.monotonic()
        log_path = self.output_dir / "target-handoff-clean.log"
        try:
            with log_path.open("w", encoding="utf-8") as log:
                result = subprocess.run(
                    argv,
                    cwd=self.root,
                    env=self.env,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=False,
                )
        except OSError as error:
            log_path.write_text(f"workspace dev cleanup could not run: {error}\n", encoding="utf-8")
            self.summary["target_cache"]["cleanup_error"] = str(error)  # type: ignore[index]
            self.summary["target_cache"]["cleanup_log"] = str(log_path.relative_to(self.root))  # type: ignore[index]
            return False
        finally:
            self.summary["target_cache"]["cleanup_duration_seconds"] = round(time.monotonic() - started, 6)
        target_cache = self.summary["target_cache"]
        assert isinstance(target_cache, dict)
        target_cache["cleanup_exit_code"] = result.returncode
        target_cache["cleanup_log"] = str(log_path.relative_to(self.root))
        return result.returncode == 0

    def _check_disk_headroom(self) -> bool:
        """Read-only floor check; never remove caches, logs, source or artifacts."""
        configured = self.env.get("CARGO_TARGET_DIR")
        target = Path(configured) if configured else self.root / "target"
        if not target.is_absolute():
            target = self.root / target
        probes = []
        self.summary["disk_headroom"] = {
            "checked_at": self._mod("utc_now")(),
            "minimum_free_bytes": self.min_free_bytes,
            "target_source": "CARGO_TARGET_DIR" if configured else "workspace default",
            "probes": probes,
        }
        self.summary.setdefault("disk_history", []).append(self.summary["disk_headroom"])
        for label, requested in (("workspace", self.root), ("target", target)):
            probe = requested.absolute()
            while not probe.exists() and probe != probe.parent:
                probe = probe.parent
            entry = {"role": label, "requested_path": str(requested), "probed_path": str(probe)}
            probes.append(entry)
            try:
                usage = shutil.disk_usage(probe)
            except OSError as error:
                entry["error"] = str(error)
                self.summary["disk_error"] = f"could not inspect disk headroom for {label}: {error}"
                return False
            entry.update({"total_bytes": usage.total, "free_bytes": usage.free})
            if usage.free < self.min_free_bytes:
                self.summary["disk_error"] = (
                    f"{label} has {usage.free / GIB:.2f} GiB free; "
                    f"checks require the configured floor of {self.min_free_bytes / GIB:.2f} GiB. "
                    "Inspect inactive generated caches manually; preserve active/shared builds, "
                    "source/media and accepted artifacts. No files were removed. See docs/local-ci.md."
                )
                return False
        return True
