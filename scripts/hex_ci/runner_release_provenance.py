"""Release build scope, cache provenance, and release target ownership."""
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


class _RunnerReleaseProvenanceMixin:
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
                if custody_error is None:
                    raise RuntimeError("custody_error must be populated on competing owner failure")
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

