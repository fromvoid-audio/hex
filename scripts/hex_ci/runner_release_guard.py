"""Guarded release builds, artifact identification, target cleanup, and headroom."""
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


class _RunnerReleaseGuardMixin:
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
                if published_pending is None:
                    raise RuntimeError("published_pending must not be None after reserved exchange")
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
        if not isinstance(target_cache, dict):
            raise RuntimeError("summary['target_cache'] must be a dict")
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
