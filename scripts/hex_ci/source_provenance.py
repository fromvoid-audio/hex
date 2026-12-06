"""Deterministic regular-file source reading and provenance verification.

Replaces `exec(compile(...))` self-re-execution and hidden global hash
witnesses with explicit `SourceProvenance` snapshots bound to the actual
regular source files on disk (refusing symlinks, FIFOs, and directories without
blocking).
"""
from __future__ import annotations

from dataclasses import dataclass
import hashlib
import importlib.util
import os
from pathlib import Path
import stat
import sys
from types import ModuleType

PACKAGE_MODULES: tuple[str, ...] = (
    "hex_ci/__init__.py",
    "hex_ci/source_provenance.py",
    "hex_ci/plan_policy.py",
    "hex_ci/plan_ui_policy.py",
    "hex_ci/plan_modules.py",
    "hex_ci/plan_module_filters.py",
    "hex_ci/plan_resolve.py",
    "hex_ci/steps.py",
    "hex_ci/steps_plan.py",
    "hex_ci/target_cache.py",
    "hex_ci/runner_target.py",
    "hex_ci/runner_release_provenance.py",
    "hex_ci/runner_release_guard.py",
    "hex_ci/runner_state.py",
    "hex_ci/runner_exec.py",
    "hex_ci/runner_cli.py",
    "hex_ci/delivery_errors.py",
    "hex_ci/delivery_signing.py",
    "hex_ci/delivery_staging.py",
    "hex_ci/delivery_activation.py",
)

POLICY_SOURCE_FILES: tuple[str, ...] = (
    "ci_plan.py",
    "python_test_plan.py",
    "build_inputs.py",
    "ci_checkpoint.py",
    "ci_target_storage.py",
    "hex_ci/__init__.py",
    "hex_ci/source_provenance.py",
    "hex_ci/plan_policy.py",
    "hex_ci/plan_ui_policy.py",
    "hex_ci/plan_modules.py",
    "hex_ci/plan_module_filters.py",
    "hex_ci/plan_resolve.py",
)

RUNNER_SOURCE_FILES: tuple[str, ...] = (
    "local-ci.py",
    "hex_ci/steps.py",
    "hex_ci/steps_plan.py",
    "hex_ci/target_cache.py",
    "hex_ci/runner_target.py",
    "hex_ci/runner_release_provenance.py",
    "hex_ci/runner_release_guard.py",
    "hex_ci/runner_state.py",
    "hex_ci/runner_exec.py",
    "hex_ci/runner_cli.py",
)

DELIVERY_SOURCE_FILES: tuple[str, ...] = (
    "hex-test-build.py",
    "hex_ci/delivery_errors.py",
    "hex_ci/delivery_signing.py",
    "hex_ci/delivery_staging.py",
    "hex_ci/delivery_activation.py",
)


def read_regular_source(path: Path, owner: str = "CI policy") -> bytes:
    """Read exact regular file bytes without following symlinks or blocking on FIFOs."""
    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        descriptor = os.open(
            path.name,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
            dir_fd=directory,
        )
        try:
            if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                raise RuntimeError(f"{owner} source is not a regular file: {path.name}")
            with os.fdopen(descriptor, "rb", closefd=False) as source:
                return source.read()
        finally:
            os.close(descriptor)
    finally:
        os.close(directory)


def _read_relative_regular(base_fd: int, relative: str, owner: str) -> bytes:
    """Read a relative path beneath an opened directory fd without symlinks or FIFOs."""
    parts = Path(relative).parts
    dir_fds: list[int] = []
    current_fd = base_fd
    try:
        for segment in parts[:-1]:
            next_fd = os.open(
                segment,
                os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                dir_fd=current_fd,
            )
            dir_fds.append(next_fd)
            current_fd = next_fd
        descriptor = os.open(
            parts[-1],
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
            dir_fd=current_fd,
        )
        try:
            if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                raise ValueError(f"{owner} source is not a regular file: {relative}")
            with os.fdopen(descriptor, "rb", closefd=False) as source:
                return source.read()
        finally:
            os.close(descriptor)
    finally:
        for fd in reversed(dir_fds):
            os.close(fd)


@dataclass(frozen=True)
class SourceProvenance:
    """Deterministic SHA-256 snapshot of a set of regular script files."""

    scripts_dir: Path
    digests: tuple[tuple[str, str], ...]
    owner: str = "planner"

    @classmethod
    def capture(
        cls,
        scripts_dir: Path,
        relative_paths: tuple[str, ...],
        *,
        owner: str = "planner",
    ) -> SourceProvenance:
        resolved = scripts_dir.resolve()
        directory = os.open(resolved, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        entries: list[tuple[str, str]] = []
        try:
            for rel in relative_paths:
                data = _read_relative_regular(directory, rel, owner)
                entries.append((rel, hashlib.sha256(data).hexdigest()))
        finally:
            os.close(directory)
        return cls(scripts_dir=resolved, digests=tuple(entries), owner=owner)

    def digest_map(self) -> dict[str, str]:
        return dict(self.digests)

    def combined_sha256(self) -> str:
        digest = hashlib.sha256()
        for rel, sha_hex in self.digests:
            digest.update(f"{rel}:{sha_hex}\n".encode())
        return digest.hexdigest()

    def verify(self, root: Path) -> str | None:
        """Verify regular files under `root / 'scripts'` match the captured digests."""
        try:
            directory = os.open(root / "scripts", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            try:
                for rel, expected in self.digests:
                    data = _read_relative_regular(directory, rel, self.owner)
                    if hashlib.sha256(data).hexdigest() != expected:
                        raise ValueError(f"executed {self.owner} differs from current source: {rel}")
            finally:
                os.close(directory)
        except (OSError, RuntimeError, ValueError) as error:
            return str(error)
        return None


def load_sibling_module(module_name: str, path: Path, *, owner: str = "CI helper") -> ModuleType:
    """Load a regular sibling Python module via importlib after verifying it is a regular file."""
    # Verify regular file first (refuses symlinks, FIFOs, and directories without blocking).
    read_regular_source(path, owner)
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"{owner} module unavailable: {path.name}")
    module = importlib.util.module_from_spec(spec)
    previous = sys.modules.get(module_name)
    sys.modules[module_name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        if previous is None:
            sys.modules.pop(module_name, None)
        else:
            sys.modules[module_name] = previous
        raise
    return module


class NamespaceFacade:
    """Live view over a module's globals dict (works even when module is absent from sys.modules)."""

    def __init__(self, namespace: dict[str, object]) -> None:
        self._namespace = namespace

    def __getattr__(self, name: str):
        try:
            return self._namespace[name]
        except KeyError as error:
            raise AttributeError(name) from error


def ensure_scripts_on_path(scripts_dir: Path) -> None:
    """Ensure `scripts_dir` is importable so `import hex_ci.*` resolves cleanly."""
    resolved = str(scripts_dir.resolve())
    if resolved not in sys.path:
        sys.path.insert(0, resolved)
