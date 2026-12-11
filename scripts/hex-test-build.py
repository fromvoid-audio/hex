#!/usr/bin/env python3
"""Build, verify and safely activate the configured optimized native test app.

Thin CLI entry point and compatibility facade over `scripts/hex_ci/delivery_*.py`.
Uses standard explicit imports and deterministic `SourceProvenance` instead of
`exec(compile(...))` self-re-execution. Quit-time publication imports this module
under `hex_update_runtime` without loading CI or changelog tooling.
"""
from __future__ import annotations

from pathlib import Path
import shutil  # noqa: F401 (re-exported for test patch.object compatibility)
import signal  # noqa: F401
import subprocess  # noqa: F401
import sys

_SCRIPTS_DIR = Path(__file__).resolve().parent
ROOT = _SCRIPTS_DIR.parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from hex_ci import delivery_errors as _delivery_errors
from hex_ci.source_provenance import (
    DELIVERY_SOURCE_FILES,
    NamespaceFacade as _NamespaceFacade,
    SourceProvenance,
    load_sibling_module,
    read_regular_source as _read_regular_source,
)
from hex_ci.delivery_errors import (  # noqa: F401
    DeliveryError,
    IDENTITY,
    PublicationFollowupFailed,
    PublicationUncertain,
    assert_identity,
    assert_inactive,
    assert_plain_path,
    assert_recovery_inactive,
    run,
    sha,
    sync_directory,
    write_json,
)
from hex_ci.delivery_signing import (  # noqa: F401
    UPDATE_HELPER,
    UPDATE_HELPER_ID,
    UPDATE_RUNTIME_SCRIPTS,
    _python_runtime_identity,
    candidate_native_provenance,
    inventory,
    native_signature,
    sign_bundle,
    signing_configuration,
    stage_update_supervisor,
    verify,
    verify_distribution,
    verify_native_executable,
    verify_signed_bundle,
    verify_update_supervisor,
)
from hex_ci.delivery_staging import (  # noqa: F401
    DISCOVERY_APP,
    DISCOVERY_RECEIPT,
    DISCOVERY_ROOT,
    DISCOVERY_SCANNER,
    FACTORY_DEVICES_MANIFEST,
    FACTORY_DEVICES_RESOURCE_DIR,
    FACTORY_DEVICE_FILENAMES,
    INSTANCE_APP,
    INSTANCE_RECEIPT,
    changelog_payload,
    discovery_builder,
    optimized_artifact,
    prepare_discovery_input,
    sign_discovery,
    stage_app_icon,
    stage_discovery,
    stage_factory_devices,
    stage_instance,
    validate_discovery_input,
    validate_instance_input,
    verify_discovery_package,
    verify_instance_package,
)
from hex_ci.delivery_activation import (  # noqa: F401
    _apply_verified_pending,
    _build,
    _require_delivery_sources,
    activate,
    activation_lock,
    apply_after_approved_parent_exit,
    build,
    check_install_workspace,
    install_workspace,
    main,
    pending_candidate,
    pending_target_identity,
    recover,
    remove_install_workspace,
    validate_ci,
    validate_source,
)

# Canonical lowercase macOS bundle names enforced by scripts/check-ui-style.py.
BUNDLE_INFO_NAMES: dict[str, str] = {
    "CFBundleName": "hex",
    "CFBundleDisplayName": "hex",
}

# Deterministic provenance over delivery script + delivery package modules.
DELIVERY_PROVENANCE = SourceProvenance.capture(
    _SCRIPTS_DIR,
    DELIVERY_SOURCE_FILES,
    owner="delivery",
)


def require_delivery_source(root: Path) -> None:
    """Require the candidate's delivery source files to match captured provenance."""
    if not isinstance(DELIVERY_PROVENANCE, SourceProvenance):
        raise DeliveryError("executed delivery source provenance is unavailable")
    error = DELIVERY_PROVENANCE.verify(root)
    if error is not None:
        raise DeliveryError(f"delivery source mismatch: {error}")


# The sealed update helper imports this same verifier/publication owner under a
# fixed runtime-only name. Quit-time publication must not load the CI runner,
# changelog tooling, or a source checkout. Normal build callers retain them.
if __name__ != "hex_update_runtime":
    ci = load_sibling_module(
        "hex_local_ci",
        _SCRIPTS_DIR / "local-ci.py",
        owner="local CI",
    )
    changelog = load_sibling_module(
        "hex_changelog",
        _SCRIPTS_DIR / "changelog.py",
        owner="changelog validator",
    )

_THIS_FACADE = _NamespaceFacade(globals())


class _BoundContextManager:
    def __init__(self, inner, facade):
        self._inner = inner
        self._facade = facade
        self._prev = None

    def __enter__(self):
        self._prev = _delivery_errors._facade
        _delivery_errors.bind_facade(self._facade)
        try:
            return self._inner.__enter__()
        except BaseException:
            _delivery_errors.bind_facade(self._prev)
            raise

    def __exit__(self, exc_type, exc, tb):
        try:
            return self._inner.__exit__(exc_type, exc, tb)
        finally:
            _delivery_errors.bind_facade(self._prev)


def _bind_call(fn, *, context_manager: bool = False):
    def wrapped(*args, **kwargs):
        previous = _delivery_errors._facade
        _delivery_errors.bind_facade(_THIS_FACADE)
        try:
            result = fn(*args, **kwargs)
        finally:
            _delivery_errors.bind_facade(previous)
        if context_manager:
            return _BoundContextManager(result, _THIS_FACADE)
        return result
    wrapped.__name__ = getattr(fn, "__name__", "wrapped")
    wrapped.__doc__ = getattr(fn, "__doc__", None)
    return wrapped


_CONTEXT_MANAGER_EXPORTS = frozenset({"activation_lock", "optimized_artifact"})

for _export_name in (
    "run", "assert_identity", "assert_inactive", "assert_recovery_inactive",
    "inventory", "signing_configuration", "native_signature", "verify_signed_bundle",
    "_python_runtime_identity", "stage_update_supervisor", "candidate_native_provenance",
    "verify_update_supervisor", "sign_bundle", "verify_native_executable", "verify",
    "verify_distribution", "optimized_artifact", "stage_factory_devices",
    "discovery_builder", "validate_discovery_input", "prepare_discovery_input",
    "sign_discovery", "stage_discovery", "verify_discovery_package",
    "validate_instance_input", "stage_instance", "verify_instance_package",
    "changelog_payload", "activation_lock", "pending_candidate",
    "pending_target_identity", "check_install_workspace", "remove_install_workspace",
    "recover", "activate", "_apply_verified_pending", "apply_after_approved_parent_exit",
    "_require_delivery_sources", "validate_ci", "validate_source", "build", "_build", "main",
):
    globals()[_export_name] = _bind_call(
        globals()[_export_name],
        context_manager=_export_name in _CONTEXT_MANAGER_EXPORTS,
    )

_delivery_errors.bind_facade(_THIS_FACADE)

if __name__ == "__main__":
    raise SystemExit(main())
