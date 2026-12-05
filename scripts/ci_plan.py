"""Deterministic local check selection; this module never builds or mutates Git.

Thin public facade over `scripts/hex_ci/{plan_policy, plan_modules, plan_resolve}.py`.
"""
from __future__ import annotations

import json
from pathlib import Path
import sys

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from hex_ci.source_provenance import load_sibling_module
from hex_ci.plan_policy import *  # noqa: F401, F403
from hex_ci.plan_modules import *  # noqa: F401, F403
from hex_ci import plan_modules as _plan_modules
from hex_ci import plan_resolve as _plan_resolve
from hex_ci.plan_resolve import (  # noqa: F401
    carry_basis,
    cargo_inventory,
    changed_paths,
    check_metadata,
    classify,
    committed_runtime_inputs,
    crate_root_path,
    git,
    health_selection,
    manifest_sections,
    profile_only_packages,
    require_qualifying_inputs,
    resolve,
    reuse_checks,
    reuse_checks_from_snapshot,
    runtime_inputs,
    strip_toml_comment,
    _check_reuse_context,
    _committed_runtime_inputs,
    _resolve_selection,
)

# Load sibling python_test_plan.py via standard importlib after regular-file verification.
python_tests = load_sibling_module(
    "hex_python_test_plan",
    _SCRIPTS_DIR / "python_test_plan.py",
    owner="Python test policy",
)
_plan_resolve.python_tests = python_tests


def _bind_plan_call(fn):
    def wrapped(*args, **kwargs):
        previous = _plan_resolve.python_tests
        _plan_resolve.python_tests = python_tests
        try:
            return fn(*args, **kwargs)
        finally:
            _plan_resolve.python_tests = previous
    wrapped.__name__ = getattr(fn, "__name__", "wrapped")
    wrapped.__doc__ = getattr(fn, "__doc__", None)
    return wrapped


for _export_name in (
    "resolve",
    "_resolve_selection",
    "reuse_checks",
    "reuse_checks_from_snapshot",
    "carry_basis",
):
    globals()[_export_name] = _bind_plan_call(globals()[_export_name])


def __getattr__(name: str):
    if name in ("_MODULE_SCAN_CACHE", "_MODULE_SCAN_CACHE_ROOT"):
        return getattr(_plan_modules, name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-metadata", action="store_true", required=True)
    parser.add_argument("--base", required=True)
    parser.add_argument("--source", required=True)
    args = parser.parse_args()
    print(
        json.dumps(
            {
                "metadata_checked": check_metadata(Path.cwd(), args.base, args.source),
                "claim_review": "editorial claims require final diff review",
            },
            indent=2,
        )
    )
