"""Cargo target directory locking and fresh/existing target reservation custody."""
from __future__ import annotations

import ctypes
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import uuid

from hex_ci import steps as _steps

_facade = None


def bind_facade(module) -> None:
    global _facade
    _facade = module


def _api(name: str, fallback, facade=None):
    target = _facade if facade is None else facade
    if target is not None and hasattr(target, name):
        return getattr(target, name)
    return fallback


class InterruptedRun(Exception):
    """Raised when a user or supervisor interrupts the pipeline."""


class ReportPublicationError(OSError):
    """The durable report is unavailable; never a successful qualification."""


class TargetCacheError(Exception):
    """Raised when Cargo target ownership is unknown or already in use."""


def target_state_paths(target_directory: Path, state_dir: Path | None = None) -> tuple[Path, Path]:
    """Return persistent cooperative-lock and owner-marker paths for a target."""
    identity = hashlib.sha256(os.fsencode(str(target_directory))).hexdigest()
    location = state_dir or (Path(tempfile.gettempdir()) / "hex-local-ci-targets")
    return location / f"{identity}.lock", location / f"{identity}.owner.json"


def target_admission_pending_path(lock_path: Path) -> Path:
    """Name the target-wide incomplete-admission sentinel next to its lock."""
    return lock_path.with_suffix(".admission-pending")


class CargoTargetLock:
    """Nonblocking cooperative lock; its existing file contents are never changed.

    Direct Cargo commands do not participate. Lock-file bytes are untrusted and
    are neither rewritten nor disclosed as holder information.
    """

    _facade_module = None

    def __init__(self, path: Path, holder: dict[str, object]) -> None:
        self.path = path
        self.holder = holder
        self.file = None

    def acquire(self) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            descriptor = os.open(self.path, os.O_RDONLY | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
            try:
                if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                    raise TargetCacheError("Cargo target lock is not a regular file")
                self.file = os.fdopen(descriptor, "r", encoding="utf-8")
            except BaseException:
                os.close(descriptor)
                raise
            fcntl.flock(self.file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            detail = ""
            if self.file is not None:
                try:
                    self.file.close()
                except OSError as close_error:
                    detail = f"; closing lock file failed: {close_error}"
                self.file = None
            raise TargetCacheError(
                f"Cargo target is already in use by another local CI run{detail}"
            ) from error
        except OSError as error:
            detail = str(error)
            if self.file is not None:
                try:
                    self.file.close()
                except OSError as close_error:
                    detail = f"{detail}; closing lock file also failed: {close_error}"
                self.file = None
            if error.errno in (errno.EACCES, errno.EAGAIN):
                raise TargetCacheError("Cargo target is already in use by another local CI run") from error
            raise TargetCacheError(f"could not open or lock Cargo target: {detail}") from error
        except BaseException:
            if self.file is not None:
                try:
                    self.file.close()
                except OSError:
                    pass  # Preserve the original interruption.
                finally:
                    self.file = None
            raise
        try:
            # A pending admission is target-wide and must survive a crash. Do
            # not let either profile or an adoption path consume its owner.
            directory = os.open(self.path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                def verify_lock_identity() -> None:
                    parent = os.stat(self.path.parent)
                    pinned = os.fstat(directory)
                    entry = os.stat(self.path.name, dir_fd=directory, follow_symlinks=False)
                    locked = os.fstat(self.file.fileno())
                    if ((parent.st_dev, parent.st_ino) != (pinned.st_dev, pinned.st_ino)
                            or not stat.S_ISREG(entry.st_mode)
                            or (entry.st_dev, entry.st_ino) != (locked.st_dev, locked.st_ino)):
                        raise TargetCacheError("Cargo target lock or state directory identity changed")

                verify_lock_identity()
                pending = target_admission_pending_path(self.path).name
                try:
                    os.stat(pending, dir_fd=directory, follow_symlinks=False)
                except FileNotFoundError:
                    pass
                else:
                    raise TargetCacheError("Cargo target admission is incomplete; preserve the pending marker and use a fresh target")
                verify_lock_identity()
            finally:
                os.close(directory)
        except BaseException as error:
            detail = str(error)
            if self.file is not None:
                try:
                    fcntl.flock(self.file.fileno(), fcntl.LOCK_UN)
                except OSError as unlock_error:
                    detail = f"{detail}; unlocking also failed: {unlock_error}"
                finally:
                    try:
                        self.file.close()
                    except OSError as close_error:
                        detail = f"{detail}; closing lock file also failed: {close_error}"
                    self.file = None
            if not isinstance(error, (OSError, TargetCacheError)):
                raise
            raise TargetCacheError(f"could not admit Cargo target lock: {detail}") from error

    def release(self) -> str | None:
        if self.file is None:
            return None
        failure = None
        try:
            try:
                fcntl.flock(self.file.fileno(), fcntl.LOCK_UN)
            except OSError as error:
                if failure is None:
                    failure = f"could not explicitly unlock Cargo target: {error}"
        finally:
            try:
                self.file.close()
            except OSError as error:
                if failure is None:
                    failure = f"could not close Cargo target lock file: {error}"
            self.file = None
        return failure


class FreshTargetReservation:
    _facade_module = None
    """Reserve an explicit existing empty target under the cooperative lock.

    An absent directory cannot be created and acquired as one identity-bound
    operation here; callers must create the empty directory before reservation.
    This standalone primitive performs no Cargo command and does not authorize
    existing entrypoints. Callers acquire before their first Cargo operation,
    revalidate after it and immediately before consuming the reservation, and
    hold this object through admission. Raw Cargo and other non-cooperating
    processes can mutate the target; this is not a filesystem sandbox.
    """

    MAX_COMPONENTS = 128
    MAX_PATH_BYTES = 4096
    _RESERVATION_KIND = "fresh"

    def __init__(self, root: Path, target: str, lock: CargoTargetLock, handles: list[int], absent: bool, state_fd: int) -> None:
        self._root = root
        self._target = target
        self._lock = lock
        self._handles = handles
        self._absent = absent
        self._lock_file = lock.file
        self._state_fd = state_fd
        self._active = True
        self._close_failure: str | None = None

    @staticmethod
    def _target_path(target: str) -> str:
        if (not isinstance(target, str) or not os.path.isabs(target)
                or target == "/" or target.startswith("//") or "\0" in target
                or os.path.normpath(target) != target
                or len(os.fsencode(target)) > FreshTargetReservation.MAX_PATH_BYTES
                or len(Path(target).parts) > FreshTargetReservation.MAX_COMPONENTS):
            raise TargetCacheError("fresh target requires a bounded canonical absolute path")
        return target

    @staticmethod
    def _empty(descriptor: int) -> bool:
        # Stop at the first entry; never allocate an unbounded directory list.
        with os.scandir(descriptor) as entries:
            return next(entries, None) is None

    @classmethod
    def _open_chain(cls, target: str, *, require_empty=True) -> tuple[list[int], bool]:
        handles: list[int] = []
        try:
            flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            handles.append(os.open("/", flags))
            parts = Path(target).parts[1:]
            absent = False
            for index, part in enumerate(parts):
                try:
                    handles.append(os.open(part, flags, dir_fd=handles[-1]))
                except FileNotFoundError:
                    if index != len(parts) - 1:
                        raise
                    absent = True
                    break
            if require_empty and not absent and not cls._empty(handles[-1]):
                raise TargetCacheError("fresh target is not empty")
            return handles, absent
        except BaseException:
            for descriptor in reversed(handles):
                os.close(descriptor)
            raise

    @classmethod
    def acquire(cls, root: Path, target: str, holder: dict[str, object], *,
                state_dir: Path | None = None) -> "FreshTargetReservation":
        root = root.resolve()
        if (error := _api("delivery_source_error", lambda _r: None, cls._facade_module)(root)) is not None:
            raise TargetCacheError("fresh target source mismatch: " + error)
        selected = cls._target_path(target)
        lock_path, owner_path = _api("target_state_paths", target_state_paths, cls._facade_module)(Path(selected), state_dir)
        lock = _api("CargoTargetLock", CargoTargetLock, cls._facade_module)(lock_path, holder)
        lock.acquire()  # Before target probing and before any caller Cargo command.
        state_fd = None
        try:
            state_fd = os.open(lock_path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            cls._require_state_entry(state_fd, owner_path.name, None)
            cls._require_state_entry(state_fd, cls._release_marker_name(owner_path.name), None)
            handles, absent = cls._open_chain(selected)
            result = cls(root, selected, lock, handles, absent, state_fd)
            state_fd = None  # The reservation owns it now.
            try:
                result.revalidate(selected)
            except BaseException:
                result.close()
                raise
            return result
        except OSError as error:
            if state_fd is not None:
                os.close(state_fd)
            lock.release()
            raise TargetCacheError(f"cannot reserve fresh target: {error}") from error
        except BaseException:
            if state_fd is not None:
                os.close(state_fd)
            lock.release()
            raise

    def revalidate(self, selected_target: str) -> None:
        """Fail closed and revoke authority on any failed validation."""
        try:
            self._verify(selected_target)
        except BaseException:
            self.close()
            raise

    @staticmethod
    def _release_marker_name(dev_name: str) -> str:
        return dev_name.removesuffix(".owner.json") + ".release-owner.json"

    @staticmethod
    def _same_regular_file(actual: os.stat_result, expected: os.stat_result) -> bool:
        return (stat.S_ISREG(actual.st_mode)
                and (actual.st_dev, actual.st_ino) == (expected.st_dev, expected.st_ino))

    @classmethod
    def _require_state_entry(cls, directory: int, name: str, expected: os.stat_result | None) -> None:
        try:
            actual = os.stat(name, dir_fd=directory, follow_symlinks=False)
        except FileNotFoundError:
            if expected is None:
                return
            raise TargetCacheError(f"fresh target state entry disappeared: {name}") from None
        if expected is None:
            raise TargetCacheError(f"fresh target already has an owner marker or pending admission: {name}")
        if not cls._same_regular_file(actual, expected):
            raise TargetCacheError(f"fresh target state entry identity changed: {name}")

    def _verify_lock_identity(self) -> None:
        state = os.stat(self._lock.path.parent, follow_symlinks=False)
        pinned_state = os.fstat(self._state_fd)
        lock_path = os.stat(self._lock.path.name, dir_fd=self._state_fd, follow_symlinks=False)
        locked = os.fstat(self._lock.file.fileno())
        if (not stat.S_ISDIR(state.st_mode)
                or (state.st_dev, state.st_ino) != (pinned_state.st_dev, pinned_state.st_ino)
                or not self._same_regular_file(lock_path, locked)):
            raise TargetCacheError("fresh target lock identity changed")

    def _verify(self, selected_target: str, *, pending: os.stat_result | None = None,
                dev_owner: os.stat_result | None = None,
                release_owner: os.stat_result | None = None, require_empty=True,
                check_dev_owner: bool = True) -> None:
        """Refuse if the source, target, lock, ancestry, emptiness or state changed."""
        if (error := _api("delivery_source_error", lambda _r: None, type(self)._facade_module)(self._root)) is not None:
            raise TargetCacheError("fresh target source mismatch: " + error)
        if (not self._active or self._lock.file is None or self._lock.file is not self._lock_file
                or self._lock.file.closed or not self._handles):
            raise TargetCacheError("fresh target reservation is no longer live")
        if self._target_path(selected_target) != self._target:
            raise TargetCacheError("selected Cargo target differs from reservation")
        if self._absent:
            raise TargetCacheError("fresh target is absent; create an empty directory and retry")
        try:
            self._verify_lock_identity()
            current, absent = self._open_chain(self._target, require_empty=require_empty)
            try:
                if absent != self._absent or len(current) != len(self._handles):
                    raise TargetCacheError("fresh target presence or ancestry changed")
                for pinned, observed in zip(self._handles, current):
                    old, new = os.fstat(pinned), os.fstat(observed)
                    if (old.st_dev, old.st_ino) != (new.st_dev, new.st_ino):
                        raise TargetCacheError("fresh target identity or ancestry changed")
                if require_empty and not absent and not self._empty(self._handles[-1]):
                    raise TargetCacheError("fresh target is no longer empty")
            finally:
                for descriptor in reversed(current):
                    os.close(descriptor)
            _, owner_path = _api("target_state_paths", target_state_paths)(Path(self._target), self._lock.path.parent)
            if check_dev_owner:
                self._require_state_entry(self._state_fd, owner_path.name, dev_owner)
            self._require_state_entry(self._state_fd, self._release_marker_name(owner_path.name), release_owner)
            self._require_state_entry(
                self._state_fd, target_admission_pending_path(self._lock.path).name, pending)
            self._verify_lock_identity()
        except OSError as error:
            raise TargetCacheError(f"cannot revalidate fresh target or lock identity: {error}") from error

    def _require_owner_payload(self, name: str, owner: os.stat_result, payload: bytes) -> None:
        def open_owner(entry, flags):
            return os.open(entry, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=self._state_fd)

        with open(name, "rb", opener=open_owner) as stream:
            if (not self._same_regular_file(os.fstat(stream.fileno()), owner)
                    or stream.read(len(payload) + 1) != payload):
                raise TargetCacheError("published owner marker identity or bytes changed")

    @staticmethod
    def _exchange_entries(directory: int, first: str, second: str) -> None:
        """Atomically exchange two directory entries without overwriting either inode.

        Uses macOS ``renameatx_np(..., RENAME_SWAP)`` or Linux ``renameat2(..., RENAME_EXCHANGE)``.
        Raises OSError(ENOTSUP) on platforms or filesystems without atomic exchange; callers
        must fail closed rather than falling back to destructive rename(2).
        """
        libc = ctypes.CDLL(None, use_errno=True)
        first_bytes = os.fsencode(first)
        second_bytes = os.fsencode(second)
        if sys.platform == "darwin" and hasattr(libc, "renameatx_np"):
            renameatx = libc.renameatx_np
            renameatx.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
            renameatx.restype = ctypes.c_int
            rename_swap = 0x00000002
            if renameatx(directory, first_bytes, directory, second_bytes, rename_swap) != 0:
                code = ctypes.get_errno()
                raise OSError(code, os.strerror(code), first, None, second)
            return
        if sys.platform.startswith("linux") and hasattr(libc, "renameat2"):
            renameat2 = libc.renameat2
            renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
            renameat2.restype = ctypes.c_int
            rename_exchange = 2
            if renameat2(directory, first_bytes, directory, second_bytes, rename_exchange) != 0:
                code = ctypes.get_errno()
                raise OSError(code, os.strerror(code), first, None, second)
            return
        raise OSError(errno.ENOTSUP, "atomic entry exchange is unsupported on this platform")

    def _publish_owner(self, owner_name: str, payload: bytes, *, release=False) -> os.stat_result:
        """Publish a verified owner while retaining the same cooperative lock."""
        directory = self._state_fd
        pending_name = target_admission_pending_path(self._lock.path).name
        temporary = f".{owner_name}.{uuid.uuid4().hex}.tmp"

        def open_new(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW, 0o600, dir_fd=directory)

        try:
            # Guarded consumers must see a durable refusal before an owner
            # can appear. This sentinel stays on every precommit failure.
            with open(pending_name, "xb", opener=open_new) as stream:
                pending = os.fstat(stream.fileno())
                os.fsync(stream.fileno())
            os.fsync(directory)
            owner = None
            try:
                with open(temporary, "xb", opener=open_new) as stream:
                    owner = os.fstat(stream.fileno())
                    stream.write(payload)
                    stream.flush()
                    os.fsync(stream.fileno())
                    self._verify(self._target, pending=pending)
                    self._require_state_entry(directory, temporary, owner)
                    os.link(temporary, owner_name, src_dir_fd=directory, dst_dir_fd=directory,
                            follow_symlinks=False)
            finally:
                original_error = sys.exc_info()[1]
                try:
                    if owner is not None:
                        # Never remove a competing entry or the published owner.
                        self._require_state_entry(directory, temporary, owner)
                        os.unlink(temporary, dir_fd=directory)
                except BaseException as cleanup_error:
                    if original_error is not None:
                        raise original_error from cleanup_error
                    raise
            os.fsync(directory)
            owners = {"release_owner" if release else "dev_owner": owner}
            self._verify(self._target, pending=pending, **owners)
            self._require_owner_payload(owner_name, owner, payload)
            self._verify(self._target, pending=pending, **owners)
            # Commit point. The verified owner is already durable. If removal
            # or its sync is interrupted, a crash may restore the sentinel or
            # leave a usable verified owner. The current caller still fails.
            os.unlink(pending_name, dir_fd=directory)
            os.fsync(directory)
            return owner
        except OSError as error:
            profile = "release" if release else "dev"
            raise TargetCacheError(f"fresh {profile} owner publication failed: {error}") from error

    def close(self) -> str | None:
        """Invalidate authority before closing pinned handles and releasing lock."""
        return self._finish(transfer_lock=False)

    def _finish(self, *, transfer_lock: bool) -> str | None:
        if not self._active:
            return self._close_failure
        self._active = False
        failure = None
        interruption = None
        descriptors = [*reversed(self._handles), self._state_fd]
        self._handles.clear()
        for descriptor in descriptors:
            try:
                os.close(descriptor)
            except OSError as error:
                failure = failure or f"cannot close fresh target descriptor: {error}"
            except BaseException as error:
                interruption = interruption or error
        if not transfer_lock:
            try:
                failure = self._lock.release() or failure
            except BaseException as error:
                interruption = interruption or error
        self._close_failure = failure
        if interruption is not None:
            raise interruption
        return failure

    def __enter__(self) -> "FreshTargetReservation":
        self.revalidate(self._target)
        return self

    def __exit__(self, kind, value, traceback) -> None:
        failure = self.close()
        if failure and kind is None:
            raise TargetCacheError(failure)


class ExistingReleaseTargetReservation(FreshTargetReservation):
    """Hold custody of an explicit existing release target and its owner before Cargo metadata.

    Supported scope:
    - An explicit canonical absolute path to an existing directory whose release
      ownership marker already exists in the cooperative lock-state directory and
      authenticates that exact directory identity (`device`, `inode`).
    - Acquires the cooperative target lock before probing the target or reading
      the release owner, pins every ancestor directory descriptor, the target
      directory descriptor, the state directory descriptor, the lock inode, and
      the release owner inode and exact bytes.
    - Retains custody across Cargo metadata, pending owner publication, optional
      recovery (`adopt=True`), artifact identification/consumption, and final
      ready owner publication via atomic non-destructive directory entry exchange.

    Out of scope (explicitly refused or deferred to separate contracts):
    - Absent target creation (requires an identity-bound creation primitive).
    - Certifying previously built dependency cache lineage beyond the guarded
      release owner's existing input/origin checks.
    - Non-cooperating processes that bypass the cooperative target lock.
    """

    MAX_OWNER_BYTES = 128 * 1024
    _RESERVATION_KIND = "existing_release"

    def __init__(
        self,
        root: Path,
        target: str,
        lock: CargoTargetLock,
        handles: list[int],
        state_fd: int,
        owner_name: str,
        owner_stat: os.stat_result,
        owner_bytes: bytes,
    ) -> None:
        super().__init__(root, target, lock, handles, False, state_fd)
        self._owner_name = owner_name
        self._owner_stat = owner_stat
        self._owner_bytes = owner_bytes

    @property
    def owner_bytes(self) -> bytes:
        return self._owner_bytes

    @property
    def owner_sha256(self) -> str:
        return hashlib.sha256(self._owner_bytes).hexdigest()

    @property
    def target_identity(self) -> dict[str, int]:
        if not self._active or not self._handles:
            raise TargetCacheError("existing release target reservation is no longer live")
        pinned = os.fstat(self._handles[-1])
        return {"device": pinned.st_dev, "inode": pinned.st_ino}

    @staticmethod
    def _validate_release_owner_record(record: object, target: str) -> dict[str, object]:
        if (not isinstance(record, dict) or record.get("schema_version") != 1
                or not {"target_identity", "source", "workspace_owner", "packages"}.issubset(record)
                or record.get("profile") != "release" or record.get("target_directory") != target
                or record.get("state") not in {"pending", "ready"}
                or not isinstance(record.get("workspace_owner"), dict)
                or set(record["workspace_owner"]) != {"workspace_root", "git_common_dir"}
                or not all(isinstance(v, str) and v for v in record["workspace_owner"].values())
                or not isinstance(record.get("source"), dict)
                or set(record["source"]) != {"commit", "dirty", "dirty_files", "content_sha256"}
                or record["source"].get("dirty") is not False
                or record["source"].get("dirty_files") != []
                or not isinstance(record["source"].get("commit"), str)
                or not isinstance(record["source"].get("content_sha256"), str)
                or len(record["source"]["content_sha256"]) != 64
                or any(c not in "0123456789abcdef" for c in record["source"]["content_sha256"])
                or not isinstance(record.get("target_identity"), (dict, type(None)))
                or (record["target_identity"] is not None and
                    (set(record["target_identity"]) != {"device", "inode"} or
                     not all(type(v) is int and v >= 0 for v in record["target_identity"].values())))
                or not isinstance(record.get("packages"), list)
                or not record["packages"]
                or any(not isinstance(p, dict) or set(p) != {"name", "version", "spec"}
                       or not all(isinstance(v, str) and v for v in p.values()) for p in record["packages"])):
            raise ValueError("invalid release owner fields")
        if record["state"] == "ready":
            artifact = record.get("artifact")
            if (not isinstance(artifact, dict) or set(artifact) != {"path", "sha256"}
                    or not all(isinstance(v, str) for v in artifact.values())
                    or len(artifact["sha256"]) != 64
                    or any(c not in "0123456789abcdef" for c in artifact["sha256"])
                    or not isinstance(record.get("build_argv"), list)):
                raise ValueError("invalid release artifact fields")
        return record

    @classmethod
    def acquire(
        cls,
        root: Path,
        target: str,
        holder: dict[str, object],
        *,
        state_dir: Path | None = None,
        expected_owner_sha256: str | None = None,
    ) -> "ExistingReleaseTargetReservation":
        root = root.resolve()
        if (error := _api("delivery_source_error", lambda _r: None, cls._facade_module)(root)) is not None:
            raise TargetCacheError("existing release target source mismatch: " + error)
        if expected_owner_sha256 is not None and (
                not isinstance(expected_owner_sha256, str)
                or len(expected_owner_sha256) != 64
                or any(c not in "0123456789abcdef" for c in expected_owner_sha256)):
            raise TargetCacheError("expected release owner SHA256 must be 64 lowercase hex characters")
        selected = cls._target_path(target)
        lock_path, owner_path = _api("target_state_paths", target_state_paths, cls._facade_module)(Path(selected), state_dir)
        owner_name = cls._release_marker_name(owner_path.name)
        lock = _api("CargoTargetLock", CargoTargetLock, cls._facade_module)(lock_path, holder)
        lock.acquire()  # Before target probing, owner inspection, or any Cargo command.
        state_fd = None
        handles: list[int] = []
        try:
            state_fd = os.open(lock_path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            cls._require_state_entry(state_fd, target_admission_pending_path(lock_path).name, None)
            handles, absent = cls._open_chain(selected, require_empty=False)
            if absent:
                raise TargetCacheError(
                    "existing release target is absent; choose an existing owned target or --fresh-release-target"
                )
            pinned_target = os.fstat(handles[-1])
            pinned_identity = {"device": pinned_target.st_dev, "inode": pinned_target.st_ino}
            try:
                owner_fd = os.open(owner_name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=state_fd)
            except FileNotFoundError:
                raise TargetCacheError(
                    "existing release target has no release owner; refusing before metadata to preserve unknown data"
                ) from None
            with os.fdopen(owner_fd, "rb") as stream:
                owner_stat = os.fstat(stream.fileno())
                if not stat.S_ISREG(owner_stat.st_mode):
                    raise TargetCacheError("existing release owner is not a regular file")
                owner_bytes = stream.read(cls.MAX_OWNER_BYTES + 1)
            if len(owner_bytes) > cls.MAX_OWNER_BYTES:
                raise TargetCacheError("existing release owner exceeds bounded metadata size")
            if expected_owner_sha256 is not None and hashlib.sha256(owner_bytes).hexdigest() != expected_owner_sha256:
                raise TargetCacheError("existing release owner bytes differ from expected SHA256; preserved unchanged")
            try:
                parsed = json.loads(owner_bytes.decode("utf-8"))
                record = cls._validate_release_owner_record(parsed, selected)
            except (UnicodeDecodeError, json.JSONDecodeError, ValueError, TypeError) as error:
                raise TargetCacheError(
                    f"existing release owner is malformed; refusing before metadata to preserve unknown data: {error}"
                ) from error
            if record.get("target_identity") != pinned_identity:
                raise TargetCacheError(
                    "existing release target identity differs from its release owner; refusing before metadata"
                )
            result = cls(root, selected, lock, handles, state_fd, owner_name, owner_stat, owner_bytes)
            handles = []
            state_fd = None
            try:
                result.revalidate(selected)
            except BaseException:
                result.close()
                raise
            return result
        except OSError as error:
            for descriptor in reversed(handles):
                os.close(descriptor)
            if state_fd is not None:
                os.close(state_fd)
            lock.release()
            raise TargetCacheError(f"cannot reserve existing release target: {error}") from error
        except BaseException:
            for descriptor in reversed(handles):
                os.close(descriptor)
            if state_fd is not None:
                os.close(state_fd)
            lock.release()
            raise

    def _adopt_published_owner(self, owner_stat: os.stat_result, owner_bytes: bytes) -> None:
        self._owner_stat = owner_stat
        self._owner_bytes = owner_bytes

    def _verify(self, selected_target: str, *, pending: os.stat_result | None = None,
                dev_owner: os.stat_result | None = None,
                release_owner: os.stat_result | None = None, require_empty=False,
                check_dev_owner: bool = False) -> None:
        expected_stat = self._owner_stat if release_owner is None else release_owner
        super()._verify(
            selected_target,
            pending=pending,
            dev_owner=dev_owner,
            release_owner=expected_stat,
            require_empty=False,
            check_dev_owner=False,
        )
        if release_owner is None:
            try:
                self._require_owner_payload(self._owner_name, self._owner_stat, self._owner_bytes)
                self._verify_lock_identity()
            except OSError as error:
                raise TargetCacheError(
                    f"cannot revalidate existing release owner payload: {error}"
                ) from error

