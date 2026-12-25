"""Boundary/planned step construction, report validation, and carry decisions."""
from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import shlex
import subprocess

from hex_ci import steps as _st
from hex_ci.plan_policy import UI_EXTRA_TEST_FEATURES, UI_UNIT_FEATURES
from hex_ci.steps import (
    FULL_STEPS,
    QUICK_STEPS,
    Step,
    _ci_plan,
    _full_steps,
    _workspace_crate_dirs,
    quick_steps,
    UI_FEATURE_TARGET_STEPS,
    UI_FEATURE_TARGET_STEP_IDS,
    UI_UNIT_STEPS,
    UI_UNIT_STEP_IDS,
    edit_selection,
    runs_rust_tests,
    ui_unit_label,
)

def boundary_steps(plan: dict) -> tuple[Step, ...]:
    """Compile consumers even when reviewed device behavior tests are narrower."""
    boundary = plan["boundary"]
    inventory = plan["cargo_inventory"]
    names = {p["name"] for p in inventory}
    affected = boundary["lint_packages"]
    if not affected or len(set(affected)) != len(affected) or set(affected) - names:
        raise ValueError("boundary plan requires nonempty known affected packages")
    if sorted(affected) != sorted(plan["affected_packages"]):
        raise ValueError("boundary consumers do not match resolved Cargo closure")
    # Main is formatted; only the changed owners' sources can need it.
    owners = boundary.get("test_packages") or affected
    steps = [*(Step("format", ("cargo", "fmt", *(a for p in owners for a in ("-p", p)), "--check"))
               if s.step_id == "format" else s for s in QUICK_STEPS),
             next(s for s in _full_steps() if s.step_id == "runner-tests")]
    if any(path.endswith(("Cargo.toml", "/build.rs")) for path in plan.get("paths", [])):
        steps.append(next(s for s in _full_steps() if s.step_id == "dependency-future-lints"))
    tests = boundary["tests"]
    # Owners test; every affected consumer still compiles and lints below.
    tested = boundary.get("test_packages", [])
    module_filters = boundary.get("module_filters", {})
    standalone_ui = boundary.get("ui_standalone_unit_targets", {})
    by_name = {p["name"]: p for p in inventory}
    doc_examples = set(boundary.get("doc_example_owners", []))

    def scoped(argv: tuple[str, ...]) -> tuple[str, ...]:
        """Restrict a test command to the changed modules when every owner it tests is module-scoped."""
        owners = [argv[i + 1] for i, arg in enumerate(argv) if arg == "-p"]
        if not owners or any(owner not in module_filters for owner in owners):
            return argv
        names = sorted({name for owner in owners for name in module_filters[owner]})
        # Module paths name only unit tests in the library or binary; integration
        # tests, examples and benches would build and link only to match nothing.
        if "--doc" not in argv and not {"--test", "--example", "--bench", "--lib", "--bins"} & set(argv):
            kinds = {kind for owner in owners for target in by_name[owner]["targets"] for kind in target["kind"]}
            selector = ("--lib", "--bins") if {"lib", "bin"} <= kinds else ("--lib",) if "lib" in kinds else ("--bins",)
            argv = (*(a for a in argv if a != "--all-targets"), *selector)
        if argv[:2] == ("python3", "scripts/test_shards.py"):
            split = argv.index("--")
            # Coverage is verified across module-scoped configurations together.
            return (*argv[:split], "--allow-empty",
                    *(a for name in names for a in ("--filter", name)), *argv[split:])
        return (*argv, "--", *names)
    if boundary["kind"] == "packages":
        if not tested or set(tested) - set(affected) or tests:
            raise ValueError("package boundary must test its owners within the affected closure")
        # Reviewed additive test features run once, with the feature (below);
        # their doctests stay here because --all-targets feature runs omit them.
        single = boundary.get("single_run", {})
        defaults = tuple(arg for p in tested if p not in single and p not in module_filters for arg in ("-p", p))
        if defaults:
            steps.append(Step("affected-tests", ("cargo", "test", *defaults, "--locked")))
        for package in tested:
            if package in module_filters and package not in single:
                steps.append(Step(f"module-tests-{package}", scoped(("cargo", "test", "-p", package, "--locked"))))
        # The durable dense-take regression lives in the integration tier. A
        # scoped adoption change must still exercise that public boundary.
        adoption = "service::automation_take::adoption::"
        session_filters = module_filters.get("hex-session", ())
        if "hex-session" in tested and any(
            adoption.startswith(name) or name.startswith(adoption) for name in session_filters
        ):
            targets = [target for target in by_name["hex-session"]["targets"]
                       if target.get("name") == "automation_take_density"]
            if targets:
                if (len(targets) != 1 or targets[0].get("kind") != ["test"]
                        or targets[0].get("src_path") != "tests/automation_take_density.rs"
                        or targets[0].get("required-features")):
                    raise ValueError("automation take density integration target is malformed")
                steps.append(Step("session-automation-take-density",
                                  ("cargo", "test", "-p", "hex-session", "--test",
                                   "automation_take_density", "--locked"), requires_tests=True))
        if standalone_ui:
            if tested != ["hex-ui"] or single.get("hex-ui") != "ui-test-support" or module_filters:
                raise ValueError("standalone UI unit targets require an exclusively test-only hex-ui boundary")
            for target, filters in sorted(standalone_ui.items()):
                feature = _ci_plan().UI_UNIT_FEATURES.get(target)
                feature_args = ("--features", feature) if feature else ()
                steps.append(Step(f"ui-unit-{target}",
                                  ("cargo", "test", "-p", "hex-ui", *feature_args,
                                   "--test", target, "--locked", *(("--", *filters) if filters else ())),
                                  requires_tests=True))
        elif "hex-ui" in single and "hex-ui" not in module_filters:
            steps.append(Step("ui-default-standalone-tests",
                              ("cargo", "test", "-p", "hex-ui",
                               *(arg for target in _ci_plan().UI_DEFAULT_STANDALONE_TESTS for arg in ("--test", target)),
                               "--locked"), requires_tests=True))
        if "hex-ui" in single and not standalone_ui:
            unit_prefixes = {prefix for modules in _ci_plan().UI_DEFAULT_LIB_UNIT_MODULES.values()
                             for prefix in modules}
            if "hex-ui" in module_filters:
                unit_prefixes = {max(prefix, name, key=len)
                                 for prefix in unit_prefixes for name in module_filters["hex-ui"]
                                 if prefix.startswith(name) or name.startswith(prefix)}
            if unit_prefixes:
                steps.append(Step("ui-default-lib-unit-tests",
                                  ("cargo", "test", "-p", "hex-ui", "--lib", "--locked", "--",
                                   *sorted(unit_prefixes)), requires_tests=True))
        if single:
            for package in (p for p in tested if p in single and not (standalone_ui and p == "hex-ui")):
                # Module-scoped doctests run only when the changed files carry doc examples.
                if package in module_filters and package not in doc_examples:
                    continue
                steps.append(Step("single-run-doctests" if package not in module_filters else f"module-doctests-{package}",
                                  scoped(("cargo", "test", "--doc", "-p", package, "--locked"))))
    elif boundary["kind"] == "compressor":
        if not tests:
            raise ValueError("device boundary has no contract targets")
        for index, test in enumerate(tests):
            # Reuse the edit target validator, not a second Cargo selector.
            selected = edit_selection(inventory, package=test["package"],
                                      test_filter=test["filter"] or "target-validation",
                                      features=test.get("features", ""), lib=test.get("lib", False),
                                      test=test.get("test"))
            target = selected["target"]
            feature = ("--features", selected["features"]) if selected["features"] else ()
            selector = ("--lib",) if target["kind"] == "lib" else ("--test", target["name"])
            steps.append(Step(f"contract-{index}-{selected['package']}",
                              ("cargo", "test", "-p", selected["package"], *feature, *selector,
                               "--locked", *([test["filter"]] if test["filter"] else []))))
    else:
        raise ValueError("unknown ownership boundary")
    if boundary["kind"] == "packages":
        clippy_owners = sorted(set(tested) & set(affected))
    else:
        path_owners = {owner for path in plan.get("paths", [])
                       if (owner := _ci_plan().owner_package(path, inventory)) in set(affected)}
        clippy_owners = sorted(path_owners) or sorted({tests[0]["package"]} & set(affected))
    clippy_owner_set = set(clippy_owners)
    clippy_consumers = [p for p in affected if p not in clippy_owner_set]
    if clippy_owners:
        owner_packages = tuple(arg for p in clippy_owners for arg in ("-p", p))
        steps.append(Step("affected-clippy",
                          ("cargo", "clippy", *owner_packages, "--all-targets", "--locked", "--", "-D", "warnings")))
    if clippy_consumers:
        consumer_packages = tuple(arg for p in clippy_consumers for arg in ("-p", p))
        steps.append(Step("consumer-clippy" if clippy_owners else "affected-clippy",
                          ("cargo", "clippy", *consumer_packages, "--lib", "--bins", "--locked", "--", "-D", "warnings")))
    # Keep separate default/feature configurations, including feature-gated
    # examples and allocation probes. Do not deduplicate by overlapping names.
    # `asio` changes code only on Windows and needs an SDK, so it has no step.
    covered_features = {"hex-native-audio": {"allocation-probe"},
                        "hex-plugin-host": {"allocation-probe", "vst3-sdk-tests"}, "hex-ui": {"ui-test-support", "ui-unit-tier"}, "hex-export": {"instrument-test-support"},
                        "hex-audio": {"allocation-probe", "asio", "vst3-sdk-tests"}, "hex-stream": {"allocation-probe"},
                        "hex-desktop": {"allocation-probe", "asio", "ui-test-support"}}
    # Every consumer's reviewed feature configurations lint in ONE invocation:
    # separate invocations recompiled the shared dependency chain per feature
    # (55-112 s against 38-42 s measured, 1 November 2026). The default-feature
    # affected-clippy above keeps cfg(not(feature)) branches compiling.
    lint_features: set[str] = set()
    for step in FULL_STEPS:
        # Scoped Session plans already enable writer faults through the additive
        # feature set and include affected consumers in the module selection.
        if step.step_id == "session-recording-faults":
            continue
        if "--features" not in step.argv:
            continue
        if step.step_id in UI_UNIT_STEP_IDS | {"ui-unit-clippy"} and (
                "hex-ui" not in by_name or "ui-unit-tier" not in by_name["hex-ui"]["features"]):
            continue
        if step.step_id in {"desktop-ui-tests", "desktop-ui-clippy"} and (
                "hex-desktop" not in by_name or "ui-test-support" not in by_name["hex-desktop"]["features"]):
            continue
        owners = [step.argv[i + 1] for i, arg in enumerate(step.argv) if arg == "-p"]
        # Feature test suites run for tested owners; feature lints for every consumer.
        scope = tested if runs_rust_tests(step.argv) else affected
        selected = [p for p in owners if p in scope]
        if step.step_id == "vst3-sdk-clippy":
            selected = [p for p in selected if "vst3-sdk-tests" in by_name[p]["features"]]
        if not selected or boundary["kind"] == "compressor" and runs_rust_tests(step.argv):
            continue
        if standalone_ui and selected == ["hex-ui"] and runs_rust_tests(step.argv):
            continue
        # Scoped UI changes select mapped unit and standalone targets below.
        # Whole-package runs retain the explicit feature targets and doctests.
        if step.step_id in UI_UNIT_STEP_IDS | UI_FEATURE_TARGET_STEP_IDS and "hex-ui" in module_filters:
            continue
        # Example targets are separate crates: a src module filter cannot name
        # their tests. A module-scoped owner's own module tests cover the change.
        if "--example" in step.argv and runs_rust_tests(step.argv) and all(p in module_filters for p in selected):
            continue
        if not runs_rust_tests(step.argv):
            # Feature lints are folded into one invocation below.
            feature = step.argv[step.argv.index("--features") + 1]
            lint_features.update(f"{p}/{feature}" for p in selected)
            continue
        # These integration binaries need two features together. Library
        # filters select their owners but cannot match the external test names.
        if step.step_id in {"audio-stream-pressure", "stream-read-fault"}:
            modules = module_filters.get(selected[0], ())
            related = (("prepared::callback::", "prepared::ordinary_advance::", "prepared::streaming::",
                        "prepared::ordinary_streaming::", "prepared::eligible_publication::")
                       if step.step_id == "audio-stream-pressure" else
                       ("worker::", "runtime::", "endpoint::", "test_support::", "types::"))
            if not modules or any(name.startswith(prefix) or prefix.startswith(name)
                                  for name in modules for prefix in related):
                steps.append(step)
            continue
        argv = list(step.argv)
        for owner in set(owners) - set(selected):
            index = argv.index(owner)
            del argv[index - 1:index + 1]
        if step.step_id == "desktop-ui-tests":
            # Integration modules are separate from desktop's src/lib.rs.
            # Their paths already select a whole-package plan.
            if "hex-desktop" not in module_filters:
                steps.append(step)
            continue
        if step.step_id == "sandbox-unit-tests" and "hex-sandbox" in module_filters:
            # Scoped changes use the owning module filters in place of the
            # full/health theme filter, not both filters together.
            argv.remove("theme::")
        sandbox_theme = (step.step_id == "sandbox-unit-tests" and
                         ("hex-sandbox" not in module_filters or
                          any(name.startswith("theme::") for name in module_filters["hex-sandbox"])))
        command = scoped(tuple(argv))
        steps.append(Step(step.step_id, command,
                          requires_tests=sandbox_theme or step.step_id == "native-audio-allocation-probe"))
        # Module filters build only the library. Callback integration probes
        # and their calibration live in separate binaries with no such paths.
        if (step.step_id == "audio-allocation-probe" and "hex-audio" in selected
                and module_scoped(command)):
            callbacks = ("prepared::callback::", "prepared::ordinary_advance::",
                         "prepared::eligible_publication::")
            if any(name.startswith(prefix) or prefix.startswith(name)
                   for name in module_filters["hex-audio"] for prefix in callbacks):
                for target in ("allocation_probes", "allocation_probe_calibration"):
                    steps.append(Step(f"audio-{target.replace('_', '-')}",
                                      ("cargo", "test", "-p", "hex-audio", "--features",
                                       "allocation-probe", "--test", target, "--locked"),
                                      requires_tests=True))
    single = boundary.get("single_run", {}) if boundary["kind"] == "packages" else {}
    for package in inventory:
        name = package["name"]
        if name not in affected:
            continue
        extra = set(package["features"]) - {"default"} - covered_features.get(name, set())
        # Preserve each declared configuration; all-features alone can mask
        # mutually exclusive cfg branches. Feature interaction contracts still
        # need reviewed configuration rules rather than a guessed power set.
        # Compressor plans run reviewed contract tests, but still lint every
        # extra configuration so an unexercised cfg branch cannot stop compiling.
        lint_features.update(f"{name}/{feature}" for feature in extra)
        if boundary["kind"] == "compressor" or name not in tested or (standalone_ui and name == "hex-ui"):
            continue
        single_features = set(single[name].split(",")) if name in single else set()
        uncovered_single = sorted(single_features & extra)
        remaining_extra = sorted(extra - single_features)
        if uncovered_single:
            steps.append(Step(
                f"feature-test-{name}-0",
                scoped(("cargo", "test", "-p", name, "--features", ",".join(uncovered_single),
                        "--all-targets", "--locked")),
            ))
        for index, feature in enumerate(remaining_extra, start=1 if uncovered_single else 0):
            steps.append(Step(
                f"feature-test-{name}-{index}",
                scoped(("cargo", "test", "-p", name, "--features", feature,
                        "--all-targets", "--locked")),
            ))
    # The normal whole-package run already includes these targets. A lib-only
    # module selection must explicitly retain tests moved to a small unit binary.
    # Batch multiple targets sharing the same feature set (e.g. ui-unit-tier)
    # into one `cargo test` invocation to avoid sequential Cargo startup overhead.
    unit_targets: dict[str, set[str]] = {}
    if "hex-ui" in tested:
        for module, target in _ci_plan().UI_UNIT_TARGETS.items():
            names = {name for name in module_filters.get("hex-ui", [])
                     if module.startswith(name) or name.startswith(module)}
            if names:
                unit_targets.setdefault(target, set()).update(names)
    by_feature: dict[str | None, list[tuple[str, set[str]]]] = {}
    for target, names in sorted(unit_targets.items()):
        by_feature.setdefault(_ci_plan().UI_UNIT_FEATURES.get(target), []).append((target, names))
    for feature, group in sorted(by_feature.items(), key=lambda item: item[0] or ""):
        feature_args = ("--features", feature) if feature else ()
        if len(group) == 1:
            target, names = group[0]
            steps.append(Step(f"ui-unit-{target}",
                              ("cargo", "test", "-p", "hex-ui", *feature_args,
                               "--test", target, "--locked", "--", *sorted(names)),
                              requires_tests=True))
        else:
            step_id = f"ui-unit-{feature}" if feature else "ui-unit-default"
            test_args = tuple(arg for target, _ in group for arg in ("--test", target))
            all_names = sorted({name for _, names in group for name in names})
            steps.append(Step(step_id,
                              ("cargo", "test", "-p", "hex-ui", *feature_args,
                               *test_args, "--locked", "--", *all_names),
                              requires_tests=True))
    extra_targets = {target for module, target in _ci_plan().UI_EXTRA_TEST_TARGETS.items()
                     if "hex-ui" in tested and any(module.startswith(name) or name.startswith(module)
                                                    for name in module_filters.get("hex-ui", []))}
    for target in sorted(extra_targets):
        feature = _ci_plan().UI_EXTRA_TEST_FEATURES.get(target)
        feature_args = ("--features", feature) if feature else ()
        steps.append(Step(f"ui-consumer-{target}",
                          ("cargo", "test", "-p", "hex-ui", *feature_args, "--test", target, "--locked"),
                          requires_tests=True))
    if lint_features:
        owner_lint_features = sorted(f for f in lint_features if f.split("/")[0] in clippy_owner_set)
        consumer_lint_features = sorted(f for f in lint_features if f.split("/")[0] not in clippy_owner_set)
        if owner_lint_features:
            owner_feat_packages = sorted({feature.split("/")[0] for feature in owner_lint_features})
            steps.append(Step("affected-feature-clippy",
                              ("cargo", "clippy", *(a for p in owner_feat_packages for a in ("-p", p)), "--all-targets",
                               "--locked", "--features", ",".join(owner_lint_features), "--", "-D", "warnings")))
        if consumer_lint_features:
            consumer_feat_packages = sorted({feature.split("/")[0] for feature in consumer_lint_features})
            steps.append(Step("consumer-feature-clippy" if owner_lint_features else "affected-feature-clippy",
                              ("cargo", "clippy", *(a for p in consumer_feat_packages for a in ("-p", p)),
                               "--lib", "--bins", "--locked", "--features", ",".join(consumer_lint_features),
                               "--", "-D", "warnings")))
    for crate_key in boundary.get("excluded_ffi_crates", ()):
        info = _ci_plan().EXCLUDED_FFI_CRATES[crate_key]
        step_id = str(info["step_id"])
        check_crate = info.get("check_crate")
        if check_crate:
            steps.append(Step(
                step_id,
                ("python3", "scripts/check-third-party.py", "--crate", str(check_crate)),
                uses_cargo_target=True,
            ))
        else:
            steps.append(next(s for s in _full_steps() if s.step_id == step_id))
    desktop_compiled = any(
        runs_rust_tests(step.argv)
        and not ({"--doc", "--lib", "--test", "--example", "--bench"} & set(step.argv))
        and any(step.argv[i + 1] == "hex-desktop" for i, arg in enumerate(step.argv) if arg == "-p")
        for step in steps
    )
    desktop_linted = any(
        step.step_id in {"affected-clippy", "consumer-clippy"} and "hex-desktop" in step.argv
        for step in steps
    )
    if ("hex-desktop" in (tested if boundary["kind"] == "packages" else affected)
            and not (desktop_compiled and desktop_linted)):
        steps.append(next(s for s in _full_steps() if s.step_id == "desktop-build"))
    return tuple(steps)


def planned_steps(plan: dict) -> tuple[Step, ...]:
    """Select complete configurations, never deduplicate by test-name overlap."""
    scope = plan["scope"]
    if plan.get("edit"):
        edit = plan["edit"]
        feature = ("--features", edit["features"]) if edit["features"] else ()
        selected = edit.get("target")
        target = () if selected is None else (("--lib",) if selected["kind"] == "lib" else ("--test", selected["name"]))
        return (Step("edit-tests", ("cargo", "test", "-p", edit["package"], *feature, *target, "--locked", edit["filter"], "--", "--nocapture"),
                     requires_tests=True),
                Step("edit-clippy", ("cargo", "clippy", "-p", edit["package"], *feature, "--all-targets", "--locked", "--", "-D", "warnings")),
                next(s for s in QUICK_STEPS if s.step_id == "format"))
    if plan.get("health"):
        health = plan["health"]
        steps = [next(s for s in QUICK_STEPS if s.step_id == "format")]
        if health["python"]:
            steps.append(Step("health-runner-tests", _ci_plan().python_tests.argv(plan["python_tests"]), True, True))
        if health["workspace_inputs"]:
            steps.append(Step("health-tests", ("cargo", "test", "--workspace", "--locked"), requires_tests=True))
        elif health["packages"]:
            steps.append(Step("health-tests", ("cargo", "test", *(a for p in health["packages"] for a in ("-p", p)),
                                               "--locked"), requires_tests=True))
        if health["workspace_inputs"] or "hex-ui" in health["packages"]:
            steps.extend(Step("health-" + step.step_id.removesuffix("-tests"), step.argv, requires_tests=True)
                         for step in UI_UNIT_STEPS)
        if health["workspace_inputs"] or "hex-sandbox" in health["packages"]:
            step = next(s for s in _full_steps() if s.step_id == "sandbox-unit-tests")
            steps.append(Step("health-sandbox-unit", step.argv, requires_tests=True))
        if len(steps) == 1:
            steps.append(Step("metadata", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                           "--base", plan["base"], "--source", plan["source"])))
        return tuple(steps)
    if plan.get("reuse"):
        return (Step("metadata-continuation", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                             "--base", plan["reuse"]["source"], "--source", plan["source"]),
                     uses_cargo_target=True),)
    if scope == "full":
        steps = _full_steps()
    elif scope == "rust":
        steps = boundary_steps(plan)
    elif scope == "metadata":
        return (Step("metadata", ("python3", "scripts/ci_plan.py", "--check-metadata",
                                  "--base", plan["base"], "--source", plan["source"])),)
    elif scope == "tooling":
        steps = (*QUICK_STEPS, next(s for s in _full_steps() if s.step_id == "runner-tests"))
    else:
        raise ValueError("unsupported resolved scope")
    return tuple(Step(s.step_id,
                      _ci_plan().python_tests.argv(plan["python_tests"])
                      if s.step_id == "runner-tests" and "python_tests" in plan else s.argv,
                      s.uses_cargo_target,
                      s.requires_tests or (runs_rust_tests(s.argv) and "--doc" not in s.argv and not module_scoped(s.argv))
                      or s.step_id == "runner-tests") for s in steps)


def qualification_steps(mode: str | None, plan: dict | None, *,
                        native_acceptance_opt_in: bool | None,
                        sharded_full_python: bool = False) -> tuple[Step, ...]:
    """Bind the complete audit schedule to the recorded discovery mode."""
    if type(sharded_full_python) is not bool:
        raise ValueError("full Python discovery marker must be boolean")
    resolve_planned = _st._facade.planned_steps if _st._facade is not None and hasattr(_st._facade, "planned_steps") else planned_steps
    if sharded_full_python:
        if mode != "full" or plan is not None or native_acceptance_opt_in is not False:
            raise ValueError("sharded full Python discovery requires an unscoped full audit without native opt-in")
        return resolve_planned({"scope": "full", "python_tests": {
            "mode": "comprehensive", "sharded_discovery": True,
        }})
    if plan is not None:
        return resolve_planned(plan)
    return resolve_planned({"scope": "full"})


def module_scoped(argv: tuple[str, ...]) -> bool:
    """A test command restricted to changed modules by a libtest filter.

    One configuration may hold none of a module's tests (for example a
    feature-gated test module), so these steps are checked together instead:
    a merge whose module-scoped steps pass no test at all fails."""
    return "--filter" in argv or ("--" in argv and argv[:2] == ("cargo", "test")
                                   and any(a.endswith("::") for a in argv[argv.index("--") + 1:]))


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def validate_report_steps(evidence: dict, *, allow_carried: bool = False) -> None:
    """Require every ordered configuration; only known Python narrowing may differ."""
    if not isinstance(evidence, dict):
        raise ValueError("runtime report must be an object")
    old_plan = evidence.get("plan")
    if old_plan is not None and not isinstance(old_plan, dict):
        raise ValueError("historical report plan must be an object")
    try:
        expected = qualification_steps(
            evidence.get("mode"), old_plan,
            native_acceptance_opt_in=evidence.get("native_acceptance_opt_in"),
            sharded_full_python=evidence.get("sharded_full_python", False),
        )
    except (AttributeError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f"historical report selection is malformed: {error}") from error
    rows = evidence.get("steps", [])
    if not isinstance(rows, list) or any(not isinstance(row, dict) for row in rows):
        raise ValueError("runtime report steps must be objects")
    configurations = []
    for row in rows:
        argv = row.get("argv")
        carry = row.get("carry", {})
        if not isinstance(carry, dict):
            raise ValueError("runtime report has malformed carried configuration")
        if allow_carried and "planned_argv" in carry:
            selection = (old_plan or {}).get("python_tests")
            groups = selection.get("test_selectors") if isinstance(selection, dict) else None
            origin = carry.get("carried_remainder_from")
            if (row.get("step_id") != "runner-tests" or row.get("status") != "passed" or not isinstance(argv, list)
                    or argv[:3] != ["python3", "scripts/python_shards.py", "--"] or not argv[3:]
                    or not isinstance(origin, dict) or not origin.get("report") or not origin.get("commit")
                    or not isinstance(groups, list) or any(not isinstance(group, str) for group in groups)
                    or any(not isinstance(selector, str) or not any(
                        selector == group or selector.startswith(group + ".") for group in groups)
                           for selector in argv[3:])):
                raise ValueError("runtime report has unknown narrowed configuration")
            argv = carry["planned_argv"]
        configurations.append((row.get("step_id"), argv))
    if configurations != [
            (s.step_id, list(s.argv)) for s in expected]:
        raise ValueError("runtime report does not contain its complete required configurations")
    for required, actual in zip(expected, evidence["steps"]):
        results = actual.get("test_results", {})
        if (not isinstance(results, dict) or any(not isinstance(results.get(key, []), list)
                or any(type(count) is not int or count < 0 for count in results.get(key, []))
                for key in ("rust_passed_by_binary", "python_executions", "python_skipped"))):
            raise ValueError("runtime report has malformed test counts")
        if required.requires_tests and sum(results.get("rust_passed_by_binary", [])) + sum(
                results.get("python_executions", [])) - sum(results.get("python_skipped", [])) <= 0:
            raise ValueError("runtime report has a zero-match test configuration")


def reusable_plan(root: Path, plan: dict, report: Path, *, env=None) -> dict:
    report = report.resolve()
    raw = report.read_bytes()
    evidence = json.loads(raw)
    validate_report_steps(evidence)
    old_plan = evidence.get("plan")
    if old_plan and old_plan.get("reuse"):
        raise ValueError("reference the original runtime report, not a chain of metadata reports")
    return _ci_plan().reuse_checks_from_snapshot(root, plan, report, raw, env=env)


def carry_decisions(steps: tuple[Step, ...], evidence: dict, basis: dict,
                    inventory: list[dict]) -> list[dict]:
    """Per planned step: carry an identical passed result, narrow, or run.

    A Cargo step carries only when the dependency closure of every package it
    names excludes each package the base advance changed; workspace-wide steps
    carry only when no package changed. Cheap guards always rerun. The Python
    step reruns just the selection the changed paths require. Unknown shapes run.
    """
    previous = {}
    for entry in evidence.get("steps", []):
        planned = entry.get("carry", {}).get("planned_argv", entry.get("argv"))
        if entry.get("status") in {"passed", "carried"} and isinstance(planned, list):
            previous[(entry.get("step_id"), tuple(planned))] = entry
    owners = set(basis["delta_owners"])
    decisions = []
    for step in steps:
        entry = previous.get((step.step_id, step.argv))
        results = (entry or {}).get("test_results", {})
        counted = sum(results.get("rust_passed_by_binary", [])) + sum(
            results.get("python_executions", [])) - sum(results.get("python_skipped", []))
        if entry is None:
            decisions.append({"action": "run", "reason": "no identical passed step in the carried report"})
        elif step.requires_tests and counted <= 0:
            decisions.append({"action": "run", "reason": "carried step has no counted passing tests"})
        elif step.step_id == "runner-tests":
            selection = basis["python_tests"]
            if selection["mode"] == "none":
                decisions.append({"action": "carry", "entry": entry, "reason": "no executable change"})
            elif selection["mode"] == "shared":
                decisions.append({"action": "narrow", "entry": entry,
                                  "argv": _ci_plan().python_tests.argv(selection),
                                  "reason": "; ".join(selection["reasons"])})
            else:
                decisions.append({"action": "run", "reason": "; ".join(selection["reasons"])})
        elif (step.argv[:1] != ("cargo",) or step.argv[1:2] == ("fmt",)) and not runs_rust_tests(step.argv):
            decisions.append({"action": "run", "reason": "guard steps always rerun"})
        else:
            packages = [step.argv[i + 1] for i, arg in enumerate(step.argv[:-1]) if arg == "-p"]
            if "--workspace" in step.argv or not packages:
                hit = owners
            else:
                hit = _ci_plan().dependency_closure(packages, inventory) & owners
            if hit:
                decisions.append({"action": "run", "reason": "depends on changed " + ", ".join(sorted(hit))})
            else:
                decisions.append({"action": "carry", "entry": entry,
                                  "reason": "dependency closure excludes " + (", ".join(sorted(owners)) or "nothing")})
    return decisions


def command_output(argv: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True, check=False)

