"""Atomic app activation, recovery, pending quit-time updates, CI validation, and build CLI."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import errno
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import stat
import subprocess
import sys

from hex_ci.delivery_errors import (
    DeliveryError,
    IDENTITY,
    PublicationFollowupFailed,
    PublicationUncertain,
    _api,
    assert_identity,
    assert_recovery_inactive,
    is_update_runtime,
    sha,
    sync_directory,
)
from hex_ci.delivery_signing import (
    UPDATE_HELPER,
    UPDATE_HELPER_ID,
    signing_configuration,
    stage_update_supervisor,
    verify_distribution,
    verify_update_supervisor,
)
from hex_ci.delivery_staging import (
    DISCOVERY_APP,
    DISCOVERY_RECEIPT,
    DISCOVERY_ROOT,
    DISCOVERY_SCANNER,
    FACTORY_DEVICES_MANIFEST,
    FACTORY_DEVICES_RESOURCE_DIR,
    FACTORY_DEVICE_FILENAMES,
    INSTANCE_APP,
    INSTANCE_RECEIPT,
    stage_app_icon,
    stage_discovery,
    stage_factory_devices,
    stage_instance,
    validate_instance_input,
    verify_discovery_package,
    verify_instance_package,
)

@contextmanager
def activation_lock(app: Path):
    lock_path = app.parent / ".hex-test-build.lock"
    _api("assert_plain_path")(lock_path)
    with lock_path.open("a+") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise DeliveryError("another test-build activation owns this location") from error
        yield


def install_workspace(app: Path) -> Path:
    return app.parent / ".hex-install"


def pending_candidate(target: Path) -> Path:
    """Reserve a fixed private candidate store without touching the installed app.

    A pre-existing directory must carry our exact target-bound marker. Unknown
    contents are preserved, including incomplete initialization after a crash.
    """
    root = target.parent / ".hex-pending-update"
    marker = root / "owner.json"
    _api("assert_plain_path")(root)
    owner = {"schema": 1, "target": str(target)}
    try:
        root.mkdir(mode=0o700)
    except FileExistsError:
        if not root.is_dir():
            raise DeliveryError("pending update location is not a directory")
        _api("assert_plain_path")(marker)
        try:
            matches = marker.is_file() and json.loads(marker.read_text()) == owner
        except (OSError, ValueError) as error:
            raise DeliveryError("pending update owner is unreadable; preserved for inspection") from error
        if not matches:
            raise DeliveryError("pending update location is not owned by this target; preserved for inspection")
    else:
        _api("write_json")(marker, owner)
        sync_directory(root.parent)
    allowed = {"owner.json", ".hex-test-build.lock", ".hex-install", "hex.app",
               "hex-test-build-receipt.json", ".DS_Store"}
    for member in root.iterdir():
        if member.name not in allowed:
            raise DeliveryError("unexpected pending update contents; preserved for inspection")
        _api("assert_plain_path")(member)
        if member.name in {".hex-install", "hex.app"}:
            valid = member.is_dir()
        else:
            valid = stat.S_ISREG(member.lstat().st_mode)
        if not valid:
            raise DeliveryError("invalid pending update member; preserved for inspection")
    return root / "hex.app"


def pending_target_identity(target: Path) -> dict:
    """Observe the installed bundle for later comparison, without modifying it."""
    assert_identity(target)
    binary = target / "Contents/MacOS/hex"
    info = target / "Contents/Info.plist"
    _api("assert_plain_path")(binary)
    _api("assert_plain_path")(info)
    _api("verify_native_executable")(binary)
    metadata = target.stat()
    return {"device": metadata.st_dev, "inode": metadata.st_ino,
            "executable_sha256": sha(binary), "info_sha256": sha(info),
            "signature": _api("native_signature")(binary)}


def check_install_workspace(workspace: Path, *, apps: bool = True) -> None:
    """Allow only fixed installer members and Finder's regular metadata file."""
    _api("assert_plain_path")(workspace)
    if not workspace.is_dir():
        raise DeliveryError("unexpected temporary installation contents; preserved for inspection")
    for path in workspace.iterdir():
        if apps and path.name in ("stage.app", "previous.app"):
            _api("assert_plain_path")(path)
        elif path.name == ".DS_Store" and stat.S_ISREG(path.lstat().st_mode):
            continue
        else:
            raise DeliveryError("unexpected temporary installation contents; preserved for inspection")


def remove_install_workspace(workspace: Path) -> None:
    # Never recursively remove this directory: it can acquire Finder metadata
    # after publication. Inspect every member before unlinking that one file.
    for attempt in range(2):
        check_install_workspace(workspace, apps=False)
        metadata = workspace / ".DS_Store"
        if metadata.exists():
            metadata.unlink()
        try:
            workspace.rmdir()
            break
        except OSError as error:
            if error.errno != errno.ENOTEMPTY:
                raise
            # Finder can recreate metadata immediately before rmdir. Reinspect
            # every member, refuse foreign data, and retry only once. Continued
            # interference remains an honest incomplete installation.
            check_install_workspace(workspace, apps=False)
            if attempt == 1:
                raise
    sync_directory(workspace.parent)


def recover(app: Path) -> None:
    # Older installers own this history. Never guess which app their journal owns.
    legacy = app.parent / ".hex-test-build-transaction.json"
    if os.path.lexists(legacy):
        raise DeliveryError("legacy installation journal requires inspection; preserved unchanged")
    workspace = install_workspace(app)
    _api("assert_plain_path")(workspace)
    if not workspace.exists():
        return
    check_install_workspace(workspace)
    stage, previous = workspace / "stage.app", workspace / "previous.app"
    for path in (app, stage, previous):
        _api("assert_plain_path")(path)
        _api("assert_inactive")(path)
    if previous.exists():
        if app.exists():
            if stage.exists():
                raise DeliveryError("ambiguous interrupted installation; temporary apps preserved")
            try:
                _api("verify")(app)
            except (DeliveryError, OSError, ValueError, subprocess.SubprocessError):
                assert_identity(previous)
                app.rename(stage)
                previous.rename(app)
                sync_directory(workspace)
                sync_directory(app.parent)
        else:
            assert_identity(previous)
            previous.rename(app)
            sync_directory(workspace)
            sync_directory(app.parent)
    elif app.exists():
        # A partial stage never displaced this existing app. After publication,
        # stage is absent and only a verified new bundle permits cleanup.
        if stage.exists():
            assert_identity(app)
        else:
            _api("verify")(app)
    # Only these fixed temporary paths belong to this installer. Historical
    # review/rollback apps and legacy journals are never collected.
    for path in (stage, previous):
        if path.exists():
            shutil.rmtree(path)
    remove_install_workspace(workspace)


def activate(app: Path, stage: Path) -> None:
    workspace = install_workspace(app)
    if stage != workspace / "stage.app":
        raise DeliveryError("candidate must use the fixed temporary installation workspace")
    previous = workspace / "previous.app"
    _api("assert_plain_path")(workspace)
    check_install_workspace(workspace)
    _api("assert_plain_path")(previous)
    _api("assert_plain_path")(app)
    if previous.exists():
        raise DeliveryError("unfinished installation; retry before publishing another candidate")
    _api("verify")(stage)
    for path in stage.rglob("*"):
        if path.is_file():
            with path.open("rb") as source:
                os.fsync(source.fileno())
    for path in sorted((p for p in stage.rglob("*") if p.is_dir()), reverse=True):
        sync_directory(path)
    sync_directory(stage)
    sync_directory(workspace)
    sync_directory(app.parent)
    _api("assert_inactive")(app)
    if app.exists():
        assert_identity(app)
    try:
        # Recheck immediately before publication; never terminate a process.
        _api("assert_inactive")(app)
        if app.exists():
            app.rename(previous)
            sync_directory(workspace)
            sync_directory(app.parent)
        stage.rename(app)
        sync_directory(workspace)
        sync_directory(app.parent)
        _api("verify")(app)
    except (OSError, DeliveryError, ValueError, subprocess.SubprocessError):
        if previous.exists():
            _api("assert_inactive")(app)
            _api("assert_inactive")(previous)
            if app.exists():
                app.rename(stage)
            previous.rename(app)
            sync_directory(workspace)
            sync_directory(app.parent)
        raise
    # previous.app is publication custody only, never a retained version backup.
    check_install_workspace(workspace)
    if previous.exists():
        shutil.rmtree(previous)
    remove_install_workspace(workspace)



def _apply_verified_pending(target: Path, selected_receipt_sha256: str) -> dict:
    """Publish one selected pending candidate after an independently approved exit.

    The caller must first establish the exact parent session's approved normal
    exit. This operation is intentionally not exposed as an automatic launcher
    action. Both publication and pending selection are locked through the final
    verification and the existing recoverable activation transaction.
    """
    if (not isinstance(selected_receipt_sha256, str)
            or re.fullmatch(r"[0-9a-f]{64}", selected_receipt_sha256) is None):
        raise DeliveryError("invalid selected pending receipt")
    if not target.is_absolute() or target.name.casefold() != "hex.app":
        raise DeliveryError("pending update target must be an absolute hex.app path")
    _api("assert_plain_path")(target)
    root = target.parent / ".hex-pending-update"
    if not root.exists():
        raise DeliveryError("selected pending update is unavailable")
    with _api("activation_lock")(target):
        pending = pending_candidate(target)
        with _api("activation_lock")(pending):
            receipt_path = pending / "Contents/Resources/test-build.json"
            _api("assert_plain_path")(receipt_path)
            if not receipt_path.is_file() or sha(receipt_path) != selected_receipt_sha256:
                raise DeliveryError("pending update selection changed")
            receipt = _api("verify")(pending)
            if (receipt.get("schema") != 2 or receipt.get("app_path") != str(target)
                    or receipt.get("verification") != {"mode": "full-ci", "tests": "passed"}
                    or receipt.get("profile") != "release"
                    or not isinstance(receipt.get("pending_target_identity"), dict)):
                raise DeliveryError("pending update is not qualified for this target")
            _api("assert_inactive")(target)
            if pending_target_identity(target) != receipt["pending_target_identity"]:
                raise DeliveryError("installed app changed since preparation")
            old_signing = receipt["pending_target_identity"].get("signature")
            new_signing = _api("native_signature")(pending / "Contents/MacOS/hex")
            if not isinstance(old_signing, dict):
                raise DeliveryError("installed app signing identity is unavailable")
            if old_signing.get("team_identifier") not in (None, "not set") and (
                    not old_signing.get("designated_requirement")
                    or old_signing.get("team_identifier") != new_signing.get("team_identifier")
                    or old_signing.get("designated_requirement") != new_signing.get("designated_requirement")):
                raise DeliveryError("pending update changes the installed signing requirement")
            _api("recover")(target)
            if pending_target_identity(target) != receipt["pending_target_identity"]:
                raise DeliveryError("installed app changed during recovery")
            workspace = install_workspace(target)
            workspace.mkdir()
            stage = workspace / "stage.app"
            shutil.copytree(pending, stage, symlinks=True)
            if sha(receipt_path) != selected_receipt_sha256 or sha(stage / "Contents/Resources/test-build.json") != selected_receipt_sha256:
                raise DeliveryError("pending update changed during publication")
            if _api("verify")(stage) != receipt:
                raise DeliveryError("pending update changed during publication")
            _api("assert_inactive")(target)
            if pending_target_identity(target) != receipt["pending_target_identity"]:
                raise DeliveryError("installed app changed during publication")
            try:
                _api("activate")(target, stage)
            except Exception as error:
                # Activation normally rolls back on verification failure, but
                # cleanup can fail after the new app has already been verified.
                # Inspect only the selected receipt; do not assert success.
                try:
                    installed_receipt = target / "Contents/Resources/test-build.json"
                    _api("assert_plain_path")(installed_receipt)
                    may_have_published = installed_receipt.is_file() and sha(installed_receipt) == selected_receipt_sha256
                except (OSError, DeliveryError):
                    may_have_published = True
                if may_have_published:
                    raise PublicationUncertain("update publication may have completed; inspect the installed app before retry") from error
                raise
            try:
                installed = _api("verify")(target)
                if installed != receipt:
                    raise DeliveryError("installed update does not match selected receipt")
            except Exception as error:
                raise PublicationUncertain("update was published but its final verification failed; inspect before retry") from error
            try:
                result = {**receipt, "artifact_files": _api("inventory")(target, include_receipt=True),
                          "native_signature": _api("native_signature")(target / "Contents/MacOS/hex"),
                          "activation": "installed on disk; not launched by delivery"}
                _api("write_json")(target.parent / "hex-test-build-receipt.json", result)
            except Exception as error:
                raise PublicationFollowupFailed("update installed but its final receipt could not be written") from error
            return result



def apply_after_approved_parent_exit(parent_pid: int, approval_fd: int, ready_fd: int,
                                     target: Path, selected_receipt_sha256: str,
                                     *, observer_timeout: float = 60.0) -> dict:
    """Authorize publication only after the inherited parent handshake and clean exit."""
    spec = importlib.util.spec_from_file_location(
        "hex_pending_update_exit", _api("_SCRIPTS_DIR") / "pending_update_exit.py")
    if spec is None or spec.loader is None:
        raise DeliveryError("approved shutdown observer unavailable")
    observer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(observer)
    try:
        observer.observe_parent_exit(parent_pid, approval_fd, ready_fd,
                                     target / "Contents/MacOS/hex", timeout=observer_timeout)
    except observer.ExitObservationError as error:
        raise DeliveryError(str(error)) from error
    return _api("_apply_verified_pending")(target, selected_receipt_sha256)


def _require_delivery_sources(runner) -> None:
    """Check both policy consumers without looking up mutable module names."""
    _api("require_delivery_source")(runner.root)
    error = _api("ci").delivery_source_error(runner.root)
    if error is not None:
        raise DeliveryError("delivery CI source mismatch: " + error)
    verify = getattr(type(runner), "delivery_source_error", None)
    if not callable(verify):
        raise DeliveryError("runner source witness is unavailable")
    error = verify(runner)
    if error is not None:
        raise DeliveryError("runner CI source mismatch: " + error)


def validate_ci(report: Path, runner, candidate: str, *, allow_dev_profile: bool = False,
                reservation=None) -> dict:
    _require_delivery_sources(runner)
    evidence = json.loads(report.read_text())
    if not isinstance(evidence, dict):
        raise DeliveryError("CI certificate must be an object")
    if type(evidence.get("schema_version")) is not int or evidence["schema_version"] != 2:
        raise DeliveryError("CI certificate requires schema 2 with executed test counts")
    if (not isinstance(evidence.get("steps"), list)
            or any(not isinstance(step, dict) for step in evidence["steps"])
            or any(not isinstance(evidence.get(key), dict) for key in ("start_tree", "end_tree"))
            or "target_cache" in evidence and not isinstance(evidence["target_cache"], dict)):
        raise DeliveryError("CI certificate has malformed steps/source/input records")
    for step in evidence["steps"]:
        counts = step.get("test_results", {})
        if (not isinstance(counts, dict) or any(not isinstance(counts.get(key, []), list)
                or any(type(n) is not int or n < 0 for n in counts.get(key, []))
                for key in ("rust_passed_by_binary", "python_executions", "python_skipped"))):
            raise DeliveryError("CI certificate has malformed executed test counts")
    if not runner._capture_repository_state("start_tree"):
        raise DeliveryError("cannot identify current source")
    current = runner.summary["start_tree"]
    plan = evidence.get("plan")
    if plan is not None and not isinstance(plan, dict):
        raise DeliveryError("invalid scoped verification plan")
    allowed_mode = evidence.get("mode") == "full"
    if plan is not None:
        if not allow_dev_profile and (plan.get("scope") != "full" or plan.get("reuse")):
            raise DeliveryError("beta/stable/native qualified delivery requires the full audit, not scoped dev checks")
        if (plan.get("profile") not in {"merge", "full", "release"}
                or not plan.get("qualifies_merge") or plan.get("source") != candidate):
            raise DeliveryError("invalid scoped verification plan")
        if reservation is not None:
            reservation.revalidate(runner.env.get("CARGO_TARGET_DIR"))
        metadata_env = (
            runner.env if reservation is None else dict(runner.env, CARGO_CACHE_RUSTC_INFO="0")
        )
        metadata = json.loads(_api("run")(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
                                  runner.root, env=metadata_env))
        if reservation is not None:
            reservation.revalidate(metadata.get("target_directory"))
            if metadata.get("workspace_root") != str(runner.root):
                raise DeliveryError("CI metadata changed the reserved workspace")
        _require_delivery_sources(runner)
        resolved = _api("ci").ci_plan.resolve(runner.root, profile=plan["profile"], base=plan["base"], source=candidate,
                                      metadata=metadata, allow_same_tree_merge=True, env=runner.env)
        if plan.get("reuse"):
            resolved = _api("ci").reusable_plan(runner.root, resolved, Path(plan["reuse"]["report"]), env=runner.env)
        _require_delivery_sources(runner)
        if resolved != plan:
            raise DeliveryError("recorded scope differs from the current source/dependency plan")
        allowed_mode = evidence.get("mode") == plan["profile"]
    try:
        required = _api("ci").qualification_steps(
            evidence.get("mode"), plan, native_acceptance_opt_in=evidence.get("native_acceptance_opt_in"),
            sharded_full_python=evidence.get("sharded_full_python", False),
        )
    except (KeyError, TypeError, ValueError) as error:
        raise DeliveryError(f"invalid verification configuration: {error}") from error
    # Full Rust scope can use reduced Python coverage for ordinary merges.
    # Qualified delivery still requires the complete freshly resolved audit.
    if plan is not None and not allow_dev_profile and required != _api("ci").planned_steps({"scope": "full"}):
        raise DeliveryError("beta/stable/native qualified delivery requires the full audit, not scoped dev checks")
    if evidence.get("schema_version") == 2:
        for step, recorded in zip(required, evidence.get("steps", [])):
            counts = recorded.get("test_results", {})
            if step.requires_tests and (sum(counts.get("rust_passed_by_binary", []))
                    + sum(counts.get("python_executions", [])) - sum(counts.get("python_skipped", []))) <= 0:
                raise DeliveryError("requested test configuration has no executed positive cases")
    actual_steps = [(step.get("step_id"), step.get("argv")) for step in evidence.get("steps", [])]
    expected_steps = [(step.step_id, list(step.argv)) for step in required]
    if (not allowed_mode or evidence.get("status") != "passed"
            or evidence.get("stale") is not False or evidence.get("exit_code") != 0
            or actual_steps != expected_steps
            or any(step.get("status") != "passed" for step in evidence["steps"])
            or evidence.get("start_tree") != evidence.get("end_tree")
            or current["dirty"] or evidence.get("dirty") is not False
            or evidence.get("commit") != candidate
            or evidence["start_tree"].get("content_sha256") != current["content_sha256"]):
        raise DeliveryError("full exact-source local CI evidence is missing, failed, dirty or stale")
    try:
        _api("ci").ci_checkpoint.validate_inheritance(runner.root, evidence)
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise DeliveryError(f"CI inherited stage evidence is invalid: {error}") from error
    head = current["commit"]
    if head != candidate:
        # A merge commit is eligible only with identical complete Git tree and ancestry.
        if _api("run")(["git", "rev-parse", f"{head}^{{tree}}"], runner.root) != _api("run")(
                ["git", "rev-parse", f"{candidate}^{{tree}}"], runner.root):
            raise DeliveryError("merged source differs from locally verified candidate")
        _api("run")(["git", "merge-base", "--is-ancestor", candidate, head], runner.root)
    if runner.target_lock is not None:
        # The release driver calls this under the SAME target lock before
        # pending/cleanup/build, again before consumption, and before publish.
        try:
            expected = evidence.get("target_cache", {}).get("dependency_inputs")
            if not isinstance(expected, dict) or runner._dependency_context() != expected:
                raise DeliveryError("CI toolchain/configuration inputs differ from the guarded delivery")
        except (OSError, ValueError, RuntimeError, _api("ci").TargetCacheError) as error:
            raise DeliveryError(f"cannot revalidate CI toolchain/configuration inputs: {error}") from error
    _require_delivery_sources(runner)
    return evidence


def validate_source(runner, candidate: str, expected: dict | None = None) -> dict:
    """Freeze clean exact source for build-only launch; this is not CI evidence."""
    _require_delivery_sources(runner)
    if not runner._capture_repository_state("start_tree"):
        raise DeliveryError("cannot identify current source")
    current = runner.summary["start_tree"]
    if (len(candidate) != 40 or any(char not in "0123456789abcdef" for char in candidate)
            or current["dirty"] or current["commit"] != candidate
            or (expected is not None and current != expected)):
        raise DeliveryError("build-only source is dirty, changed or differs from the exact candidate")
    _require_delivery_sources(runner)
    return dict(current)



def build(args) -> dict:
    _api("require_delivery_source")(_api("ROOT"))
    fresh = getattr(args, "fresh_release_target", False)
    existing = getattr(args, "existing_release_target", False)
    if fresh and existing:
        raise DeliveryError("cannot combine fresh and existing release target custody")
    if fresh:
        if (getattr(args, "adopt_release_target", False)
                or getattr(args, "expected_release_owner_sha256", None) is not None
                or getattr(args, "expected_recreated_target_device", None) is not None
                or getattr(args, "expected_recreated_target_inode", None) is not None):
            raise DeliveryError("fresh release target cannot adopt or recover an owner")
        target = os.environ.get("CARGO_TARGET_DIR")
        if not target or os.environ.get("CARGO_CACHE_RUSTC_INFO") != "0":
            raise DeliveryError("fresh release target requires explicit CARGO_TARGET_DIR and CARGO_CACHE_RUSTC_INFO=0")
        with _api("ci").FreshTargetReservation.acquire(_api("ROOT"), target, {"operation": "fresh-release-delivery"}) as reservation:
            return _api("_build")(args, reservation=reservation)
    if existing:
        if (getattr(args, "expected_recreated_target_device", None) is not None
                or getattr(args, "expected_recreated_target_inode", None) is not None):
            raise DeliveryError("existing release target custody cannot use recreated-target recovery")
        target = os.environ.get("CARGO_TARGET_DIR")
        if not target:
            raise DeliveryError("existing release target requires an explicit CARGO_TARGET_DIR")
        with _api("ci").ExistingReleaseTargetReservation.acquire(
            _api("ROOT"),
            target,
            {"operation": "existing-release-delivery"},
            expected_owner_sha256=getattr(args, "expected_release_owner_sha256", None),
        ) as reservation:
            return _api("_build")(args, reservation=reservation)
    return _api("_build")(args)


def _build(args, *, reservation=None) -> dict:
    _api("require_delivery_source")(_api("ROOT"))
    if sys.platform != "darwin":
        raise DeliveryError("native test delivery requires macOS")
    common = Path(_api("run")(["git", "rev-parse", "--git-common-dir"]))
    if not common.is_absolute():
        common = _api("ROOT") / common
    configuration = json.loads((_api("ROOT") / "scripts/hex-test-build.json").read_text())
    signing = signing_configuration(configuration)
    configured = Path(os.environ.get("HEX_DEV_APP_PATH", configuration["app_path"]))
    app = configured if configured.is_absolute() else common.resolve().parent / configured
    app = app.absolute()
    if app.name.casefold() != "hex.app":
        raise DeliveryError("stable development target must be named hex.app")
    _api("assert_plain_path")(app)
    app.parent.mkdir(parents=True, exist_ok=True)
    target = app
    prepare_only = getattr(args, "prepare_only", False)
    target_identity = None
    if prepare_only:
        if getattr(args, "build_only", False) or getattr(args, "dev_profile", False):
            raise DeliveryError("pending updates require full exact-source CI evidence")
        if not target.exists():
            raise DeliveryError("pending update requires an existing installed hex app")
        if getattr(args, "adopt_release_target", False):
            # Recovery can clean an unknown release target and retains the
            # ordinary installer's stronger running-process refusal.
            assert_recovery_inactive(target)
        target_identity = pending_target_identity(target)
        app = pending_candidate(target)
    with _api("activation_lock")(app):
        _api("recover")(app)
        _api("assert_inactive")(app)
        if app.exists():
            assert_identity(app)
            if prepare_only and _api("verify")(app).get("app_path") != str(target):
                raise DeliveryError("pending candidate targets a different application")
        runner = _api("ci").LocalCiRunner(_api("ROOT"), adopt_target=False)
        build_only = getattr(args, "build_only", False)
        source_evidence = validate_source(runner, args.candidate) if build_only else None
        release_ownership = None

        def admitted(ownership) -> None:
            nonlocal release_ownership
            release_ownership = ownership

        def revalidate() -> None:
            is_existing = getattr(reservation, "_RESERVATION_KIND", None) == "existing_release"
            if build_only:
                validate_source(runner, args.candidate, expected=source_evidence)
            else:
                _api("validate_ci")(args.ci_report, runner, args.candidate,
                            **({"allow_dev_profile": True} if getattr(args, "dev_profile", False) else {}),
                            **({"reservation": reservation} if reservation is not None and (release_ownership is None or is_existing) else {}))
            if release_ownership is not None:
                runner.validate_release_inputs(release_ownership)
                if is_existing:
                    reservation.revalidate(reservation._target)

        revalidate()
        changelog_bytes, changelog_identity = _api("changelog_payload")(_api("ROOT"))
        revalidate()
        included = json.loads(args.included.read_text())
        if not isinstance(included, list) or not included:
            raise DeliveryError("include PR head revisions")
        for item in included:
            if (not isinstance(item, dict) or not isinstance(item.get("pr"), str)
                    or not item["pr"].startswith("https://github.com/fromvoid-audio/hex/pull/")
                    or not isinstance(item.get("head"), str) or len(item["head"]) != 40
                    or any(char not in "0123456789abcdef" for char in item["head"])):
                raise DeliveryError("invalid included PR revision")
        checklist = args.checklist.read_text()
        if not checklist.strip():
            raise DeliveryError("finite user checklist required")
        runner.output_dir.mkdir(parents=True)
        resolved = (runner._resolve_cargo_identity() if reservation is None
                    else runner._resolve_cargo_identity(reservation))
        if not resolved or not runner._check_disk_headroom():
            raise DeliveryError(str(runner.summary))
        replacement = None
        device = getattr(args, "expected_recreated_target_device", None)
        inode = getattr(args, "expected_recreated_target_inode", None)
        if device is not None or inode is not None:
            if (type(device) is not int or device < 0 or type(inode) is not int or inode <= 0
                    or not getattr(args, "adopt_release_target", False)
                    or not getattr(args, "expected_release_owner_sha256", None)):
                raise DeliveryError("explicit recreated target requires both identity integers and owner CAS")
            replacement = {"device": device, "inode": inode}
        recovery = {}
        if replacement is not None:
            recovery = {"expected_recreated_target_identity": replacement,
                        "recovery_inactive_check": lambda: assert_recovery_inactive(target)}
        instance_receipt = getattr(args, "vst3_instance_receipt", None)
        if instance_receipt is not None:
            _api("validate_instance_input")(instance_receipt, args.candidate)
        discovery_receipt = _api("prepare_discovery_input")(args, runner.output_dir)
        with _api("optimized_artifact")(runner, **({"discovery": True} if discovery_receipt else {}), adopt=getattr(args, "adopt_release_target", False),
                                expected_owner_sha256=getattr(args, "expected_release_owner_sha256", None),
                                verification_check=revalidate,
                                **({"reservation": reservation, "on_admission": admitted} if reservation is not None else {}),
                                **recovery) as (binary, release_ownership):
            metadata = json.loads(_api("run")(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
                                      runner.root, env=runner.env))
            version = next(package["version"] for package in metadata["packages"] if package["name"] == "hex-desktop")
            argv = release_ownership["build_argv"]
            revalidate()
            workspace = install_workspace(app)
            workspace.mkdir()
            stage = workspace / "stage.app"
            stage.mkdir()
            contents = stage / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            (contents / "Resources/licenses").mkdir(parents=True)
            shutil.copy2(binary, contents / "MacOS/hex")
            instance_evidence = None
            if instance_receipt is not None:
                instance_evidence = _api("stage_instance")(stage, instance_receipt, args.candidate, signing)
            discovery_evidence = None
            if discovery_receipt is not None:
                discovery_evidence = _api("stage_discovery")(
                    stage, discovery_receipt, args.candidate, release_ownership["discovery_scanner"], signing)
            factory_devices_evidence = None
            factory_devices_dir = getattr(args, "factory_devices_dir", None)
            if factory_devices_dir is not None:
                factory_devices_evidence = _api("stage_factory_devices")(stage, factory_devices_dir)
            for source, name in ((_api("ROOT") / "assets/fonts/ioskeley-mono/OFL.txt", "ioskeley-mono-OFL.txt"),
                                 (_api("ROOT") / "third_party/gpui/LICENSE-APACHE", "gpui-LICENSE-APACHE")):
                shutil.copy2(source, contents / "Resources/licenses" / name)
            update_supervisor = _api("stage_update_supervisor")(stage, signing)
            source = runner.summary["start_tree"]["commit"]
            info = {"CFBundleExecutable": "hex", "CFBundleIdentifier": IDENTITY,
                    "CFBundleName": "hex", "CFBundleDisplayName": "hex", "CFBundlePackageType": "APPL",
                    "CFBundleIconFile": stage_app_icon(_api("ROOT"), contents / "Resources"),
                    "CFBundleShortVersionString": version, "CFBundleVersion": str(int(source[:8], 16)),
                    "NSHighResolutionCapable": True, "HexSourceRevision": source}
            with (contents / "Info.plist").open("wb") as output:
                plistlib.dump(info, output)
            (contents / "Resources/USER-TEST.md").write_text(checklist)
            if changelog_bytes is not None:
                (contents / "Resources/changelog.json").write_bytes(changelog_bytes)
            if build_only:
                _api("write_json")(contents / "Resources/source-verification.json", {
                    "mode": "source-only", "tests": "not_run", "source": source_evidence,
                })
            else:
                shutil.copy2(args.ci_report, contents / "Resources/local-ci-summary.json")
            _api("verify_native_executable")(contents / "MacOS/hex")
            receipt = {"schema": 2, "version": version, "source": source, "candidate": args.candidate,
                       "diagnostic_capabilities": ["actions-v1", "audio-v1"],
                       "source_sha256": runner.summary["start_tree"]["content_sha256"],
                       "profile": "release", "build_argv": argv, "target_directory": str(runner.cargo_identity["target_directory"]),
                       "release_target_ownership": {key: release_ownership[key] for key in
                           ("profile", "source", "packages", "target_directory", "owner_path",
                            "lock_path", "action", "cleanup_status", "artifact")},
                       "ci_report": None if build_only else str(args.ci_report.resolve()),
                       "ci_report_sha256": None if build_only else sha(args.ci_report),
                       "verification": {"mode": "source-only" if build_only else "scoped-dev-ci" if getattr(args, "dev_profile", False) else "full-ci",
                                        "tests": "not_run" if build_only else "passed"},
                       "update_supervisor": update_supervisor,
                       "vst3_discovery": discovery_evidence,
                       "vst3_instance": instance_evidence,
                       "factory_devices": factory_devices_evidence,
                       "included": included, "changelog": changelog_identity, "app_path": str(target), "created_at": _api("ci").utc_now(),
                       "activation": ("prepared pending update; not installed or launched" if prepare_only else
                                      "installed on disk; launch or relaunch required; not launched by delivery"),
                       "signature": "Developer ID sealed local test bundle; not notarized",
                       "signing": signing,
                       "input_executable_sha256": sha(contents / "MacOS/hex"),
                       "files": _api("inventory")(stage, signed_payload=True)}
            if prepare_only:
                receipt["pending_target_identity"] = target_identity
            _api("write_json")(contents / "Resources/test-build.json", receipt)
            _api("sign_bundle")(stage, signing)
            _api("verify")(stage)
            _api("verify_native_executable")(contents / "MacOS/hex")
            revalidate()
            if prepare_only and pending_target_identity(target) != target_identity:
                raise DeliveryError("installed app changed during preparation; pending candidate was not replaced")
            _api("activate")(app, stage)
            _api("verify_native_executable")(app / "Contents/MacOS/hex")
            receipt = {**receipt, "artifact_files": _api("inventory")(app, include_receipt=True),
                       "native_signature": _api("native_signature")(app / "Contents/MacOS/hex")}
            _api("write_json")(app.parent / "hex-test-build-receipt.json", receipt)
            return receipt


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    verification = parser.add_mutually_exclusive_group(required=True)
    verification.add_argument("--ci-report", type=Path, help="full exact-source local CI report")
    parser.add_argument("--dev-profile", action="store_true",
                        help="explicit development delivery only; allow a resolved scoped merge report, never beta/stable full qualification")
    parser.add_argument("--prepare-only", action="store_true",
                        help="prepare a fully verified pending update without replacing the installed app")
    verification.add_argument("--build-only", action="store_true",
                              help="verify clean exact source and build without running or requiring tests")
    parser.add_argument("--candidate", required=True, help="full exact candidate commit")
    parser.add_argument("--included", type=Path, required=True, help="JSON list of pr/head objects (ticket references optional)")
    parser.add_argument("--checklist", type=Path, required=True)
    parser.add_argument("--adopt-release-target", action="store_true",
                        help="recover a pending release target with verified empty origin and identical inputs")
    target_custody = parser.add_mutually_exclusive_group()
    target_custody.add_argument("--fresh-release-target", action="store_true",
                                help="reserve the explicit existing empty CARGO_TARGET_DIR before metadata")
    target_custody.add_argument("--existing-release-target", action="store_true",
                                help="reserve the explicit existing owned CARGO_TARGET_DIR and release owner before metadata")
    parser.add_argument("--vst3-instance-receipt", type=Path,
                        help="include exact-source minimal native instance helper")
    parser.add_argument("--factory-devices-dir", type=Path,
                        help="include verified offline 11-device factory .hexdevice library under Contents/Resources/factory-devices")
    discovery = parser.add_mutually_exclusive_group()
    discovery.add_argument("--vst3-discovery-receipt", type=Path,
                           help="use a prebuilt exact-source discovery helper instead of building with HEX_VST3_SDK")
    discovery.add_argument("--vst3-sdk", type=Path,
                           help="use this pinned clean SDK checkout to build the default discovery helper")
    discovery.add_argument("--without-vst3-discovery", action="store_true",
                           help="explicitly build a development app without VST3 discovery")
    parser.add_argument("--expected-release-owner-sha256",
                        help="require this exact previously inspected owner under the release mutation lock")
    parser.add_argument("--expected-recreated-target-device", type=int,
                        help="explicit recovery: require this inspected replacement target device")
    parser.add_argument("--expected-recreated-target-inode", type=int,
                        help="explicit recovery: require this inspected replacement target inode")
    args = parser.parse_args()
    if args.dev_profile and args.build_only:
        parser.error("--dev-profile requires --ci-report, not --build-only")
    if args.expected_recreated_target_device is not None or args.expected_recreated_target_inode is not None:
        if (args.expected_recreated_target_device is None or args.expected_recreated_target_device < 0
                or args.expected_recreated_target_inode is None or args.expected_recreated_target_inode <= 0
                or not args.expected_release_owner_sha256 or not args.adopt_release_target):
            parser.error("recreated-target recovery requires device/inode, owner SHA256 and explicit adoption")
    if args.expected_release_owner_sha256 and not args.adopt_release_target:
        parser.error("--expected-release-owner-sha256 requires --adopt-release-target")
    def interrupted(_signum, _frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupted)
    try:
        receipt = _api("build")(args)
        print(json.dumps(receipt, indent=2, sort_keys=True))
        return 0
    except (DeliveryError, _api("ci").TargetCacheError, _api("ci").InterruptedRun, OSError, ValueError,
            KeyError, TypeError, StopIteration, subprocess.SubprocessError, KeyboardInterrupt) as error:
        operation = "pending update preparation" if args.prepare_only else "test installation"
        print(f"{operation} incomplete: {error}; temporary publication files preserved for retry. "
              "inspect the reported process/ownership refusal before retrying; no process was terminated", file=sys.stderr)
        return 1

