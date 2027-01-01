# local checks

CI runs locally only. The full audit includes the policy, style and boundary
guards, all Python guard tests and the excluded third-party checks. The watcher
smoke test requires `bacon` on PATH.

Run from the repository root:

```sh
python3 scripts/local-ci.py
python3 scripts/local-ci.py --profile merge --base BASE_SHA --source HEAD_SHA
python3 scripts/local-ci.py --quick
python3 scripts/local-ci.py --help
```

No flags runs the complete audit. Merge resolves the runner's plan from actual
Git inputs and Cargo dependencies. Quick runs guards/formatting only and records
partial feedback. Runner certification and reviewed change-based verification
are distinct evidence routes under AGENTS.md; neither implies native acceptance.
See [development-workflow.md](development-workflow.md).

The full audit runs workspace test executables and workspace doctests as
separate required steps. Nextest runs the executables when available.
Cargo always runs the doctests, including compile-fail examples that
guard API boundaries. To reproduce just the latter, run
`cargo test --workspace --doc --locked`.

## Portable source checks

From a clean checkout on Windows, run `py -3 scripts/portable-preflight.py`
with Git, Cargo and rustfmt on PATH. On macOS use `python3` in place of
`py -3`. This runs the quick guards, including the Hex language check and formatting,
with a per-worktree lock and reports the commit after checking for drift.
A fresh checkout respects the pinned byte rules for vendored files.

The command produces source feedback only. It does not reserve a build
target, issue a merge report or run Rust tests. Use the existing POSIX
runner for build and release custody. Measure Windows UI compilation and
execution separately in a target dedicated to the checkout.

## Default sequence for an issue

Use the cheapest check that can fail first; do not use the merge runner as
first feedback.

1. **Focused tests** for the changed boundary and its named consumers, for
   example `cargo test -p OWNER --lib FILTER` (target under ten seconds; see
   [focused commands](#focused-commands)).
2. **Preflight**: `python3 scripts/local-ci.py --quick` plus
   `cargo clippy -p OWNER --all-targets [--features …] --locked -- -D warnings`
   for each touched package and its relevant feature configurations. This
   catches style, guard and lint failures in about a minute.
3. **Merge qualification**: run the merge profile (below). Where the selector
   has no narrower supported boundary and would widen far beyond the change's
   actual impact, a reviewed change-based check set may qualify instead under
   AGENTS.md, recorded in the PR as shown in the template below. Allocation-probe,
   persistence and Undo/Redo requirements of the touched boundaries still apply.

Complete verification before merging. When the base moves during step 3,
[carry](#continue-after-the-base-advances) eligible evidence instead of
rerunning everything. Do not run a routine post-merge check.

When several sessions share the machine, run one Cargo-heavy command (test,
clippy, build or runner) at a time. A session's own worktree target may need
`--adopt-target` on its first runner use; never adopt another session's target.
Do not edit a checkout while a runner is using it: a changed tree marks the
run stale, and Python self-tests that start scripts would test the edit.

The `--quick` profile runs guards and `cargo fmt --all --check`. It can run in
an unchanged checkout during another executor's build.

For Cargo-heavy verification, wrap the entire command (including scripts that
may spawn Cargo) in the shared slot:

```sh
python3 scripts/cargo-slot.py cargo test -p OWNER --locked
python3 scripts/cargo-slot.py --wait-seconds 60 cargo test -p OWNER --locked FILTER
python3 scripts/cargo-slot.py python3 scripts/local-ci.py --profile merge --base BASE_SHA --source HEAD_SHA
```

All participating Hex and Yield worktrees on the same user account must use the
same `~/.cache/hex/cargo-slot.lock`. From a Yield worktree, invoke this wrapper
by its absolute path in a Hex checkout. An upgraded wrapper first reserves the
next turn using the sibling `cargo-slot.lock.admission` lock, then waits for
the execution lock. Once it reports `next cargo slot reserved`, later upgraded
wrappers wait behind it. Order among waiters for the reservation is unspecified.
Legacy wrappers still share the execution lock and can contend for the next turn.

Set `--wait-seconds` to the remaining time available for admission. It covers
both locks, accepts zero for an immediate attempt, and exits 75 with a timeout
message before starting the command when the budget expires. Without it, the
wrapper waits until it acquires both locks. `cargo slot acquired` confirms
admission; the child exit status reports the command result. Record admission
wait separately from build and test execution. The active command keeps its
slot until it finishes or releases its inherited descriptor.

The wrapper passes only the execution lock to the child, so killing the
wrapper does not free the slot while the child retains that descriptor. Leave
both lock files in place. These advisory locks are separate from the runner's
target-custody lock and cover cooperating commands. Check for nonparticipants and
coordinate with their owners before starting; do not kill their work.
`HEX_CARGO_SLOT_FILE` is for isolated tests: different values do not coordinate
with each other.

Reviewed check set template for a PR description:

```text
## Verification (reviewed change-based check set)
Base BASE_SHA, source SOURCE_SHA.
Owners: crate::module (responsibility); contracts: …; consumers: …
- cargo test -p OWNER --locked [--features …]: passed (N tests)
- cargo test -p CONSUMER --test NAME --locked: passed (N tests)
- cargo clippy -p OWNER -p CONSUMER --all-targets --locked -- -D warnings: passed
- python3 scripts/local-ci.py --quick: passed
Omitted, with reasons: …
Not a runner-certified plan; native acceptance remains in Pulse.
```

The runner executes sequentially and stops on failure. Read the numbered log for
the failing step; later `not_run` steps did not pass. Results are in
`artifacts/local-ci/<run-id>/summary.json` and adjacent raw logs. A runner-certified run
must pass on the exact final commit with an unchanged source digest and no stale
flag. Preserve failed/interrupted logs; do not weaken assertions to obtain green.

A Nextest summary reporting flaky or leaky tests fails local qualification
even when the process exits successfully. The step retains the exit code,
passing count and raw log. Inspect the first failure or leaked handle before
rerunning the affected tests. A required workload must run at least one test.
An unavailable host prerequisite needs a run on a capable host.

Failed, interrupted, stale and incomplete runs print a final diagnostic after
cleanup and source checks: profile, owning step, command, workspace, summary and
direct numbered-log path. Recognized compiler/test failures get at most 20 lines
and 4000 characters from the last 64 KiB of the log. Earlier or unrecognized
diagnostics remain in the complete log; unreadable logs have a controlled fallback.
Console text removes terminal controls and redacts known sensitive environment
values and credential-like assignments/options; retained logs and argv stay intact.

If report publication fails, stderr identifies the failed write/publication phase
and retains the actual command result and raw log path when work already ran.
The last summary may remain incomplete; even successful commands cannot qualify
without the report. Keep those original bytes and logs, restore storage, and run
fresh checks. A publication failure does not authorize checkpoint continuation.
Commands over 2000 characters are explicitly truncated and refer to the summary.

The printed rerun is diagnostic only and partial, even when its original step was
part of a merge plan. It does not acquire the runner's target lock or reproduce
the complete verification context. Use the same toolchain/configuration/target
and normal repository runner for guarded checks. A stale result requires freezing
the intended candidate and rerunning its required plan. Diagnostic presentation
does not change exit codes, qualification, skipped steps or ownership cleanup.

The copied plugin transport probes live in `hex-plugin-host`; run
`cargo test -p hex-plugin-host --features allocation-probe --locked` alongside
the audio allocation checks when changing that boundary. The local runner
includes both owners; enabling a dependency feature alone does not execute its
unit tests. The counter stays dev-only and native worker I/O stays off callback.

## Merge selection

The pure audio-admission, navigation-profile selection, pending-edit receipt,
play-intent, recovery-state, viewport, MIDI-thumbnail geometry, CPU-meter,
track-meter scale and disk-overload tests run in the small `hex-ui` target
`unit_editor_state`; the selector includes it for each owner and its enclosing
modules. Recovery-state changes also select its real prepared-audio integration
test. Run the unit target with
`cargo test -p hex-ui --test unit_editor_state --locked`.
The source-local piano-roll geometry tests use the separate `ui-unit-tier`
feature and `unit_piano_roll` target:

```sh
cargo test -p hex-ui --features ui-unit-tier --test unit_piano_roll --locked
```

They are intentionally absent from the default and `ui-test-support` library
runs; the full and merge
plans explicitly select the unit target when required. The existing ignored
dense-scene benchmark can be selected on that target with `--release -- --ignored`.
Timeline geometry and signed viewport tests use the same feature in the
`unit_timeline` target. Run it with:

```sh
cargo test -p hex-ui --features ui-unit-tier --test unit_timeline --locked
```

The merge selector also runs this target for changes to its viewport dependency.
Automation plot tests use:

```sh
cargo test -p hex-ui --features ui-unit-tier --test unit_automation --locked
```

Device display tests use:

```sh
cargo test -p hex-ui --features ui-unit-tier --test unit_device --locked
```

Run section geometry and edge hit tests at their owners. Keep the standalone
kit run because workspace feature unification enables GPUI and model test support.

```sh
cargo test -p hex-ui-model --locked --lib section_geometry::
cargo test -p hex-ui-kit --locked --lib section_hit::
```

Editor logic tests, including Session route view state, EQ response sampling,
overview-waveform, loop and stretch projections, waveform-grid, peak and fade paint geometry,
clip-drag geometry,
arrangement-map and group-overview projections, browser tree and sample state, recent-project labels, session-receipt reconciliation,
output-meter logic, project tempo value conversion, and passive time-move interval splitting, use:

```sh
cargo test -p hex-ui --features ui-unit-tier --test unit_editor_logic --locked
```

The seven default standalone targets run with the default package tests.
Whole-package plans that elide the default package run select those standalone
targets directly. A change confined to reviewed standalone unit test targets and
harnesses runs the owning unit targets and keeps the reviewed feature Clippy
checks. Changes to product source still select its unit and rendered support
coverage.

The windowed library and the standalone MIDI pressure, recorder layout and
Vector focus tests use `ui-test-support` in separate invocations:

```sh
cargo test -p hex-ui --features ui-test-support --lib --locked
cargo test -p hex-ui --features ui-test-support --test midi_pressure_boundary --locked
cargo test -p hex-ui --features ui-test-support --test sample_recorder_layout --locked
cargo test -p hex-ui --features ui-test-support --test operator_focus --locked
```

For a timing audit, save three independent successful Nextest JUnit reports
from the same prebuilt selection. Run
`python3 scripts/suite_timing.py first.xml second.xml third.xml > cases.csv`.
It rejects duplicate runs, changed case sets and failed or retried cases.
The nearest-rank p95 of three samples equals the worst sample. Check the
inventory and exit codes separately and time setup and discovery with a wall
clock. Summed case durations double-count concurrent work.

For first-process Vector timing, build just the optimized test executable:

```sh
mkdir -p artifacts
cargo test -p hex-ui --features ui-test-support --test operator_focus \
  --release --locked --no-run --message-format=json > artifacts/operator-focus-build.jsonl
```

Set `operator_test` to the absolute `executable` path in the `operator_focus`
Cargo artifact record. On macOS, prepare a stripped, ad hoc signed copy on the
internal APFS volume, then launch a fresh copy of that file:

```sh
measurement_dir=$(mktemp -d "$PWD/artifacts/operator-focus.XXXXXX")
prepared="$measurement_dir/operator-focus"
cp -c "$operator_test" "$prepared"
xcrun strip -S -x "$prepared"
codesign --force --sign - "$prepared"
codesign --verify --strict "$prepared"
cp -c "$prepared" "$measurement_dir/operator-focus-run"
/usr/bin/time -p "$measurement_dir/operator-focus-run" \
  operator_tab_cycles_rendered_controls_in_both_directions_without_project_edits \
  --exact --test-threads=1
```

Use a new copy for each first-process measurement and confirm one test passed.
Record preparation and compilation separately from the test-process wall time.
The default debug and optimized executions should be reported separately.

Run `cargo test -p hex-ui --tests --locked` for the default library and
default standalone unit targets. The five `ui-unit-tier` targets and both section owners above
complete the unit tier. These `ui-test-support` invocations form the integration tier,
including rendered focus and shortcuts, pending-edit receipts, delayed
acknowledgement repaint, and open/save flows. For each tier, time the combined setup and test execution with compilation measured separately. The unit-tier execution budget is under 1 second (`< 1s`) and the total merge verification budget (including preflight, compilation, Clippy, and tests) is 3 minutes (`<= 180s`).

To time the tiers independently, add `--no-run --message-format=json` to each
Cargo command and collect the test-profile `compiler-artifact` executables.
Measure wall time for running all distinct executables in each tier, including
process startup and fixture setup. Run them from the package directory, as Cargo
does, and keep the default harness arguments so the same tests run. Record the
source, toolchain, test counts, build times and the two tier totals. Timing the
feature-enabled library executable measures the windowed integration suite.

For a focused first-launch comparison, time the first exact test invocation on
the newly linked executable, then repeat it on the same file. Run `--list` on
separate fresh APFS copies to sample launch and discovery without executing the
test. Keep the executable format, signing preparation, toolchain and system
settings consistent between comparisons. Record the process wall time and
harness time separately. This establishes the launch cost on that configuration.

For focused recorder layout timing on macOS arm64, build
`sample_recorder_layout` with `--release --no-run --message-format=json`.
Copy Cargo's reported test executable to a local artifact directory and prepare
that copy with `xcrun strip -S -x`, `codesign --force --sign -`, and
`codesign --verify --strict`. Time a fresh APFS copy of the prepared executable
and run `recorder_header_fits_the_button_labels_and_hit_targets` with
`--exact --test-threads=1`. Repeat on the same executable for warm timing and
report compilation and one-time signature preparation separately.

Plans containing self-tests run the existing changelog, architecture, dependency,
UI/layout and formatting checks first, once each, before Python self-tests and
slower Cargo checks. A failure stops the plan and records later steps as `not_run`.
Ordering changes no required commands, configurations or qualification rules;
quick/edit/custom probes remain partial. Preflight source/target checks still apply.

`scripts/ci_plan.py` selects checks from both sides of changed Git paths, Cargo
ownership and transitive normal/dev/build/optional/target dependencies.

**Owner boundaries (policy since 1 November 2026).** A merge runs the test suites
of the packages that own the changed source, in every configuration, plus reviewed
runtime consumers with no Cargo edge (opaque device state in hex-storage). Every
transitive Cargo consumer still compiles and lints, default and feature
configurations, so an API break cannot reach main, but consumer suites are not
rerun. The owner's boundary tests are what guarantee behaviour downstream. If a
consumer later breaks, the defect is a missing owner boundary test: add it at the
owner. Package manifests and build scripts can change how consumers build, so they
keep the whole affected closure's suites.

**Profile-only root manifest changes.** A root `Cargo.toml` change whose
every changed table is `[profile.NAME.package.MEMBER]` (a workspace member, never
`"*"`) using only `opt-level`, `debug`, `codegen-units`, `incremental`,
`split-debuginfo` or `strip` selects those members as if their crate roots
changed: their whole suites test, consumers lint. These keys change codegen, not
program meaning. Any other root-manifest change, including `debug-assertions`,
`overflow-checks`, `panic`, `lto`, dependencies or workspace members, keeps the
comprehensive audit.

**Module scope.** Inside an owner, a changed `src/` file runs only the tests of
its own Rust module subtree. The planner resolves `mod`/`#[path]` from the crate
root and runs `cargo test … -- module::path::` in each of the owner's test
configurations, including sharded ones via `test_shards.py --filter`. A module
with no tests of its own selects its nearest ancestor module that has tests.
The crate root, `include!`, non-`src/` inputs and manifests keep whole-crate
tests. One configuration may hold none of a module's tests, so module-scoped
steps are checked together: a merge whose changed modules pass no test fails
with "changed modules ran no tests". Example targets (the device gallery) are
skipped for module-scoped owners. Smaller, self-tested modules therefore mean
faster merges; an untested module inherits its parent's often-large suite.

Scoped changes to the `hex-audio` prepared callback, ordinary publication
(`ordinary_advance`) or eligible publication also run `allocation_probes` and
`allocation_probe_calibration` with the `allocation-probe` feature. These
integration binaries exercise live edits, playback continuity and allocation
accounting through the callback. Whole-package feature runs already include both.

Standalone `scripts/test_shards.py` refuses an empty combined selection, including
filter typos and skips removing every case. The runner passes `--allow-empty` only
for module-scoped configurations whose coverage it checks together. That option
reports an empty selection without claiming tests passed; callers must verify
aggregate coverage themselves. An empty target alongside selected tests is allowed.

A changed module root (for example `editor/mod.rs`) runs its complete test
subtree, including tests in child modules, regardless of which child names
appear in the diff. Module-scoped doctest steps run only when a changed file
carries a doc example (a fenced block in `///` or `//!` comments). A reviewed runtime
consumer that is itself the changed owner (for example hex-storage) is
module-scoped like any owner.

For a module-scoped `hex-session` automation-take adoption change, the
planner also runs the `automation_take_density` integration target when it is
present. It exercises the real durable overflow boundary and must run at least
one test. Whole-package checks already include it; unrelated modules stay scoped.

Python tooling follows the same rule. A changed `scripts/NAME.py` (or
`scripts/NAME`) runs its own `test_NAME` module, and a changed
`scripts/tests/test_X.py` runs itself. Both add the shared planner invariants.
Scripts without their own test module, config files and unknown inputs keep
comprehensive discovery. Ordinary unscoped full audits and comprehensive merge
checks without explicit native acceptance inputs
run that inventory through `scripts/python_shards.py --discover` with up to
eight workers and batches of up to eight ordinary cases from the same
module or package. When Git on the
original PATH is Apple's `/usr/bin/git` launcher, sharded runs resolve the
selected Git once with `xcrun` and put only that executable ahead of the
original PATH for its child processes. Full audits with explicit native
acceptance inputs, scoped full plans, and the release and health profiles
retain serial comprehensive discovery. Unscoped full reports record sharded
discovery explicitly. Reports predating that marker retain their serial
configuration for certificate validation. Owner selections run through `scripts/python_shards.py`:
ordinary cases from the same module are batched up to eight per process in a
shared work queue with a default cap of 12 workers.
Subprocess-heavy test methods explicitly marked `__hex_shard_bounded__ = True`
use at most two workers. Owner selections and discovery queue them after the
first ordinary wave and share the same worker limit. Real Cargo fixture
classes marked `__hex_shard_early__ = True` are queued as isolated cases
ahead of other ordinary batches. Both modes report every case and include
its execution time.

Module-scoped test steps build only the library (or, for a binary-only crate,
the binaries): a `module::path::` filter can never match an integration test,
example or bench, so building and linking those targets was pure overhead
(hex-session has 28 test and 7 example targets, hex-storage 34). Explicit
source-by-path targets are exceptions. Arrangement focus, track indentation and
track-reorder subtree changes also select the standalone `hex-ui`
`track_group_focus` unit target. It owns the in-memory visibility and indentation
assertions. Changes to those sources also select the rendered consumers in the
`ui-test-support` library.

**Merge and unit budgets.** Merge runs aim to complete total wall-clock
verification (preflight, compilation, Clippy, and tests) within 3 minutes
(`<= 180s`), keep test setup and execution (excluding Cargo's build phase)
under 60 s, and keep pure unit-tier test steps under 1 second (`< 1.0s`).
local-ci records `total_seconds`, phase breakdown (`preflight`, `build`,
`clippy`, `test`, `other`), `test_seconds`, and `unit_budget` (carried steps
excluded) in `test_budget` in the summary. Exceeding a budget prints a warning
naming the phases or slowest/offending steps; it does not fail the run, and a
run that is otherwise green qualifies (user decision, 1 November 2026; overruns
are tracked in Pulse). Record a recurring slow owner suite in Pulse, and
optionally pass `--over-budget-reason "Pulse #N …"` to keep the reason in the
summary.
`scripts/local-ci.py --quick` scopes `cargo fmt --check` to changed workspace
packages when dirty paths or `--base`/`--source` are available, falling back
to `--all` when no scoped packages exist or root formatting/manifest inputs
changed.
Mixed tooling/Rust changes combine comprehensive Python checks with affected Rust
configurations. Contributor prose, including AGENTS.md, gets link/path checks;
executable selector/runner policy gets comprehensive tooling tests and guards.

The first narrower device boundary is compressor implementation and owning tests.
With host interfaces, registration and build inputs unchanged, it selects real
compressor DSP, session revision, generic device-chain, callback/allocation,
storage round-trip and UI source tests. All affected Cargo/runtime consumers still
compile through default and relevant feature Clippy checks. Whole unrelated
instrument/export and UI/audio behavior suites are omitted with reasons in the
plan. A new consumer or macro/include input widens to complete affected-package
tests; missing required consumers/targets refuse. Other device modules currently
retain affected-package coverage until their runtime relationships are reviewed.

Changes that only touch code other packages cannot observe test the owning
packages only: integration tests, benches and examples, and `src/` files whose
every `mod` declaration (resolving `#[path]`) is `#[cfg(test)]` or
`#[cfg(all(test, …))]`, directly or through a parent test module. `any(`/`not(`
conditions, inline-module nesting, `include!(` in the package, deleted files and
any production path in the same change keep the consumer closure.

hex-desktop's allocation-probe tests run through `scripts/test_shards.py` as four
disjoint processes: its native fixtures serialize on a process-wide output lease,
so one process ran them back to back (109 s). Each shard owns its own lease and
prints its own `test result`; every listed test runs exactly once (70 s).

Packages whose only extra feature is reviewed as additive for tests (see
`ADDITIVE_TEST_FEATURES` in `scripts/ci_plan.py`) run their tests once with the
feature and keep a separate doctest run; default-feature Clippy still applies.
The hex-ui gesture barrier and waveform geometry unit tests use the default
library. Merge plans select the relevant modules,
`editor::device_gesture::unit_tests::` and `editor::waveform_geometry::tests::`.
Run either directly with `cargo test -p hex-ui --lib --locked MODULE`.

Package plans run the owners' default tests and applicable allocation/UI/export
feature tests. Consumers lint in two invocations: default features
(`affected-clippy`, which keeps `cfg(not(feature))` branches compiling) and every
reviewed feature configuration together (`affected-feature-clippy`). Separate
per-feature lints recompiled the shared dependency chain each time (55–112 s
against 38–42 s, measured 1 November 2026). Formatting checks only the changed
owners' packages. The
desktop build runs when hex-desktop owns the change. Feature combinations need reviewed contract rules; individual
feature runs do not prove all combinations. Global manifests/lockfiles, toolchain,
vendor, unowned resources and unknown inputs conservatively select the comprehensive
audit with explicit input reasons. Review unknown effects rather than assuming
an omitted domain is covered. A merge or core path alone does not require full.
Full/release profiles and native delivery keep their comprehensive configurations.

The existing summary retains changed inputs, exact selected argv, boundary and
Python exclusions/rationale, source digest, counts, logs and cache identity. Empty
named targets, zero passing tests, stale source or mismatched reuse evidence cannot
qualify. Quick/edit/custom probes remain partial. For an unsupported boundary a
reviewed change-based command set remains available under AGENTS.md; record its
source/base, contracts/consumers, configurations, results and limitations in the PR.

Reviewed evidence reuse must identify the original tested inputs and assumptions.
The runner's `--reuse-report SUMMARY.json` is narrower: it accepts an original
complete runtime report for a prose-only continuation with matching executable
inputs and guarded dependencies. It does not compose arbitrary per-owner reports.
Each report records `native_acceptance_opt_in` from the actual runner environment,
without publishing fixture paths or signing credentials. Reuse requires an
explicit `false` in the original report and its reuse receipt. Missing historical
flags are unknown: retain the old report and run fresh checks. Any current
`HEX_VST3_*` or `HEX_TEST_SIGNING_IDENTITY` opt-in refuses reuse before target
preparation or stage execution, including when the environment changed after
plan resolution. External fixture/receipt/SDK bytes and Keychain state can change
at the same path; those checks require fresh observations. Ordinary fresh runs
and direct qualification of complete full audits retain their existing workflow.
Neither reviewed merge evidence nor a merge certificate replaces the full audit
required by [qualified native delivery](test-builds.md).

For ordinary app-only Rust merge inputs, reviewed Python shared invariants run
alongside affected Rust checks and repository guards. Tooling, executable policy,
build/configuration, mixed UI/core or unknown inputs, and new/missing/nested test
modules retain comprehensive discovery. Full/release profiles always discover all
modules. The summary records selected and excluded groups and exact selectors.

Explicit native acceptance inputs (any nonempty `HEX_VST3_*`, including partial
SDK/fixture/receipt setup, or `HEX_TEST_SIGNING_IDENTITY`) keep comprehensive
Python discovery for app-only merges too. Native suites retain their own opt-in
requirements; a skipped fixture is not native acceptance.

## Continue after the base advances

When `main` moves while a merge run is in progress, or right after it passes,
merge the new base into the candidate and rerun with the earlier passed report:

```sh
git fetch origin main && git merge --no-edit origin/main
python3 scripts/local-ci.py --profile merge --base "$(git rev-parse origin/main)" \
  --source "$(git rev-parse HEAD)" --carry-report artifacts/local-ci/PASSED/summary.json
```

A passed merge run prints this hint with its own summary path. The carry is
accepted only when every executable path changed since the earlier candidate
came verbatim from the base advance, touches none of the candidate's own paths,
and is ordinary package source. A changed manifest, lockfile, build script,
toolchain, tooling or unknown input refuses the carry, and so do a different
Cargo inventory, guarded toolchain/dependency identity or native opt-in. A
refused carry is recorded and every step runs fresh; it never fails the run.

Per step, guards and formatting always rerun. A Cargo step is carried only when
the dependency closure of every package it names excludes all packages the base
advance changed; a workspace-wide step carries only when no package changed.
The Python step reruns just the selection the changed paths require. Carried
steps keep `status: carried`, `execution: carried` and `carried_from` (the report,
commit and log that actually executed them, preserved through chained carries);
the summary's `carry` lists each decision and its reason. A carried report is
not a fresh full run and cannot feed `--reuse-report`.

## Investigate main on request

The health profile remains available when a specific investigation calls for
checking a merge commit on an up-to-date main checkout:

```sh
git switch main && git pull --ff-only
python3 scripts/local-ci.py --profile health --base HEAD^1 --source HEAD
```

`health` compares the merge commit with its first parent and runs formatting
plus the tests of the merged change's own packages, not every consumer (tooling
paths add the Python self-tests; unknown or high-risk inputs test the
workspace). It is a fast red-main signal, never merge qualification, so a pass
reports `partial`. A failure prints the merge that turned main red: fix forward
in a focused PR before merging anything else, and tell other active sessions.

When health runs Python checks for exclusively reviewed tooling paths, it selects
each changed owner's test module and the shared planner invariants. Mixed,
unowned, unknown, or native-acceptance inputs retain comprehensive discovery.

## macOS target storage

Use a persistent Cargo target on APFS. Set `CARGO_TARGET_DIR` to a fresh directory
on that volume before the normal local-CI command. For an existing populated
target, retain the ordinary ownership checks; do not adopt or delete another
executor's cache merely to bypass a refusal.

Before allocating another target on the Mac, check internal SSD headroom.
Run these read-only commands in the checkout that owns the build, with the
same environment as the build. Cargo metadata resolves target overrides.
Repeat for other executors only when their checkout and target are on the
internal SSD.

```sh
git worktree list
git status --short --branch
target_dir="$(cargo metadata --offline --locked --no-deps --format-version 1 |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')" &&
  df -h "$target_dir" &&
  du -sh "$target_dir"/debug/incremental "$target_dir"/debug/deps "$target_dir"/release
```

A missing profile directory can be skipped. Count each resolved target once.
Use `df` for available space. Sizes from `du` can include shared APFS blocks,
so the space recovered may be smaller than the reported cache size.

- Reuse the executor's existing target for sequential work. If space is tight,
  defer a second concurrent build and leave room for project saves and recovery.
- For an idle executor, consider its generated `debug/incremental` cache first.
  Confirm the owner has finished, stop its watcher, and check for active builds
  and open files. A clean checkout or an idle lock alone cannot establish that
  a target is unused. Preserve uncertain or shared targets.
- If cleanup is authorized, verify the cache is a real directory inside the
  owned target with no symlink redirects, tracked files or user data. Remove
  only that verified compiler cache while the executor is offline. Expect a
  slower next build. Recheck free space before considering another cache.
  Keep target ownership records, release outputs, signing and test evidence,
  worktrees, project files, media and recovery data intact. Never sweep
  `artifacts/` for space, even when it contains a Cargo target.

The dev and release guards identify the nearest existing target ancestor's local
device with `df -P`, then read `diskutil info -plist`. Each subprocess has a
five-second timeout. Missing, failed or malformed macOS volume metadata refuses
preparation before cleanup or owner publication. macOS ExFAT targets refuse
explicitly: observed AppleDouble cleanup failures and test-executable launch
stalls make that storage unsuitable for these checks. The launch-stall cause
is unproven; the guard does not change OS security or relocate executables.
Other platforms retain their existing storage behavior without a new filesystem
qualification claim.

If a test executable stalls before the harness starts on an APFS target, try a
separate fresh APFS target outside the existing target directory, for example:

```sh
export CARGO_TARGET_DIR="$PWD/artifacts/cargo-ci-target"
```

Keep that target for the same executor and run the normal checks again. Preserve
the previous target and failed report; changing the location is not evidence that
every test meets its time limit. Measure test setup and execution, including any
copying or other setup, and investigate any remaining slow test separately.

For a one-time dev target admission, first create an empty target directory,
set its explicit absolute path as `CARGO_TARGET_DIR`, and pass `--fresh-target`
to a full or scoped run.

```sh
mkdir -p artifacts/cargo-ci-target
CARGO_TARGET_DIR="$PWD/artifacts/cargo-ci-target" \
  python3 scripts/cargo-slot.py python3 scripts/local-ci.py --profile full --fresh-target
```

The target must already exist, be empty and have no existing owner. An absent
target is refused before Cargo metadata: the runner cannot yet prove the identity
of a directory it creates before opening it. Create an empty directory yourself
and retry; existing target contents are never removed. The reservation
pins directory ancestry and holds the same lock across planner metadata, runner
metadata, create-only owner publication and guarded checks. Metadata temporarily
disables the rustc information cache, then must report the selected workspace
and target and leave the directory fresh. The report records `claim-fresh` and
the admitted target identity. Use the ordinary command to reuse that owned cache
later. Resume and adoption have their own ownership contracts. Config-inferred
targets use the ordinary path.

The programmatic dev and release guards can also accept a live
`FreshTargetReservation` acquired before the caller starts Cargo. The reservation
invalidates authority when closed. Raw Cargo and other processes which ignore the
cooperative target lock remain outside this observation.
A target-wide `.admission-pending` sentinel beside its lock makes cooperating
lock users refuse before cleanup or build, including explicit adoption and
release recovery. Its contents are not trusted: any entry, including a dangling
symlink, requires preserving it and choosing a fresh target. The standalone dev
publisher syncs this sentinel before creating the existing dev owner record,
verifies and syncs that record, then removes the sentinel before transferring the
same lock to the runner. A failed publication before removal preserves the
sentinel. A failed final directory sync denies handoff after the verified owner
has been made durable. After a crash the sentinel can still be present, in which
case the target remains unavailable to cooperating consumers.
The refusal relies on the same intact lock-state directory; a replaced state
directory can hide the sentinel. Use a target dedicated to current cooperating
runners. The ordinary guarded path may run initial Cargo metadata before locking.
For the opt-in identity-resolution API, the caller must acquire a reservation
before its first Cargo operation and retain it through the later custody
decision. Metadata must report exactly the explicit target and leave it fresh;
resolution alone neither admits the target nor publishes ownership. A target
inferred only from Cargo configuration does not meet this API's proof contract.
The dev publisher uses the existing owner schema for pre-existing empty targets.
Identity-bound creation for absent targets remains unsupported.

For an explicit existing populated release target that already has a valid
release owner marker (ready or pending recovery), callers can opt into
`ExistingReleaseTargetReservation` (`--existing-release-target` in
`scripts/hex-test-build.py` and `scripts/hex-release.py`). It acquires the
cooperative target lock before probing the target or running Cargo metadata,
pins every ancestor directory descriptor, the target directory descriptor, the
state directory descriptor, the lock inode, and the release owner inode and
exact bytes, and retains that custody through Cargo metadata, atomic pending
publication, optional recovery (`--adopt-release-target`), artifact
identification/consumption, and atomic ready publication. Absent targets,
symlinked targets or ancestors, unowned/malformed targets, replaced target,
ancestor, lock or owner entries, metadata target mismatches, and concurrent lock
holders are refused before cleanup or ownership mutation, preserving unknown
data. This custody boundary does not certify that previously built dependency
outputs are fresh; cache-lineage validation and absent target creation remain
separate contracts, and ordinary non-opt-in and empty-target paths retain their
existing behavior.

The summary records the identified filesystem, probe duration and dev cleanup
duration (including failed cleanup). A target
preparation failure names that phase and the next unstarted stage; a failed
cleanup links `target-handoff-clean.log`. It does not blame the preceding passing
format or test stage. Preserve the failed report and original target contents,
choose an APFS target, and rerun with normal provenance and deadlines.

## Continue after a disk refusal

A run that stops **between stages solely because free space fell below the
operational floor** can retain a `checkpoint` in its failed summary. After
recovering space through supported cleanup of your own inactive generated
development outputs, repeat the exact profile/base/source with:

```sh
python3 scripts/local-ci.py --resume-report artifacts/local-ci/ORIGINAL/summary.json
# For a scoped plan, also repeat its original --profile, --base and --source.
```

The original report stays failed and unchanged. A new report identifies each
inherited stage, its original report/log hashes and the remaining executed
stages. Inherited timing is null in the new run; original timings remain in the
original report. `disk_history` retains each headroom probe. Compare original
versus new command counts, cache cleanup, elapsed time and minimum free space;
inheriting observations does not imply that Cargo artifacts are reusable.

Continuation requires a nonempty passing prefix, an unexecuted suffix, the same
clean exact source, complete plan/argv/configurations, check/build environment, command
binaries, toolchain, dependencies, target directory identity and unchanged owner
record. The normal exclusive target lock and conservative cache invalidation
still apply. A conservative macOS/Linux process snapshot refuses any visible
Cargo/compiler job, including jobs whose target is unknown; wait for them to
finish. An unavailable/unrecognized process inventory refuses too. Preserve the
original summary and raw logs at their recorded paths.
Shell bookkeeping and the per-invocation `CODEX_TOOL_CALL_ID` are excluded from
the environment identity; actual build/check configuration remains bound.
Missing/changed evidence, test failures, zero passing tests, interruptions, stale
source, changed/foreign/recreated ownership or a lower/changed disk floor refuse.
No automatic deletion or adoption occurs; the minimum remains at least 2 GiB.
Explicit `HEX_VST3_*` or `HEX_TEST_SIGNING_IDENTITY` inputs disable checkpointing:
external fixture/receipt trees and Keychain state can change at unchanged paths.
Those runs still execute their complete ordinary validation; use a fresh run.

Only original runs can continue; continued runs never emit another checkpoint.
A refusal before a guarded Cargo target was established has no checkpoint. A
refused attempt that has not changed the target owner can retry the original
checkpoint after its blocker is removed. Once the owner advances, a failed
continuation requires a fresh run. Do not run raw Cargo writers against the
target concurrently; the cooperative lock cannot control unrelated commands.
Local hashes detect accidental evidence changes, not coordinated forgery. A
complete resumed full audit can qualify native packaging only when all required
stages pass and the packaging consumer revalidates the inherited lineage; a
partial/scoped plan cannot replace that audit. `--reuse-report` keeps its separate
prose-only complete-certificate contract.

## Measure feedback time

Each executed step records monotonic `start_offset_seconds` and `duration_seconds`;
the run records `time_to_first_result_seconds` and total `duration_seconds`.
Offsets start at runner construction, after CLI plan resolution. Measure invocation
wall time separately when that preparation matters. Durations survive command
failure and interruption; `not_run` steps have null timing. UTC timestamps remain
for correlation, not precise elapsed measurements.

Per-step `timing_estimates` contains log-derived Cargo build-phase, Rust harness
and Python harness seconds plus the unclassified residual. Cargo's build phase
includes more than compiler CPU. Harness output is rounded and may be nested;
missing values and negative/overlapping residuals are null, not zero. Residual
time can include setup, I/O, process overhead and other work; do not label all of
it setup. These diagnostic fields never change qualification or test counts.

For a comparison, retain each summary and raw log with exact source/base,
toolchain, hardware, features, command and target/cache conditions. Start with a
warm quick run and one named owning edit regression. Use three paired runs for
cheap workloads, alternate order, and compare medians; retain warm-up/compilation
samples separately. Reuse justified full and representative UI merge reports
instead of adding repeated full audits. Label historical/different-source reports
and unavailable maintenance/diagnostic measures explicitly. Do not delete caches
to manufacture a saving or infer reduced detection from fewer executables.

Inspect a retained report without rerunning checks:

```sh
python3 - SUMMARY.json <<'PY'
import json, sys
s = json.load(open(sys.argv[1]))
print(s['commit'], s['status'], s.get('time_to_first_result_seconds'), s['duration_seconds'])
for step in s['steps']:
    print(step['step_id'], step['status'], step.get('duration_seconds'), step.get('timing_estimates'))
PY
```

## Target ownership

Use one persistent Cargo target per executor, with no concurrent raw Cargo writer.
Repository tools acquire an advisory target lock. Unknown/foreign/pending cache
ownership refuses before normal checks. Read the diagnostic before recovery.
The lock file is opened without following a final symlink and its existing bytes
are left unchanged. Contention reports that the target is in use without reading
or displaying the untrusted lock-file contents as a holder identity. Older
runner versions may still display stale holder information from that file.
`--adopt-target` explicitly invalidates supported workspace development outputs
and establishes the checkout's development owner; it is not permission to remove
another executor's active cache, release artifacts or user data.

If a development cache handoff needs cleanup and any dependency outside the
workspace runs a Cargo build script or procedural macro, the runner requires an
empty target. Use a separate existing empty directory with `--fresh-target`.
The first build recompiles dependencies. The old cache and its owner remain
available for their original inputs. Cargo can only track declared inputs and
the runner's recorded witnesses, so arbitrary reads outside them remain
nonhermetic.

Development and release ownership use separate markers. Packaging needs an empty
target or a release owner that records an empty origin and matches the current
checkout, exact source and build inputs. Explicit recovery can resume a matching
pending owner. Set separate Cargo target paths for local CI and release packaging.
See [native macOS builds](test-builds.md).

### Selector changes

Keep `scripts/ci_plan.py` in the guarded Cargo input fingerprint. A build
script can read it without a Cargo watch and leave old generated output in the
cache after a selector-only edit. Procedural macros also run with the compiler's
filesystem access. Cargo watch declarations and a source scan do not restrict
which files these programs can read. The current runner executes Cargo directly
in the checkout. A narrower fingerprint requires a build boundary that can
enforce or account for those reads. See [Cargo build-script change detection](https://doc.rust-lang.org/cargo/reference/build-scripts.html#change-detection)
and [Rust procedural macros](https://doc.rust-lang.org/reference/procedural-macros.html).

Use the existing target when its guard admits it. If the guard refuses the
changed selector, follow the [fresh-target workflow](#macos-target-storage)
and keep the previous target intact. This preserves the old cache at the cost
of compiling dependencies in the new target.

Package-scoped handoffs use Cargo-supported plain package names only after
complete metadata proves each selected workspace/path name is unique across
sources and versions. Provenance retains full package IDs. Ambiguous names or
removed/version-changed path dependencies require a fresh target; qualifiers
cannot make Cargo cleanup narrower. Ordinary package handoffs preserve unrelated
dependencies and the other profile. Existing compiler-profile changes retain their
separate profile invalidation rule.

The runner may refuse insufficient disk headroom. Inspect and remove only known
reproducible, inactive generated outputs. Do not delete projects, source, accepted
artifacts or another worktree's target merely to get a run started. Do not edit
ownership markers to claim a successful check.

## Controlled macOS VST3 fixtures

The opt-in native instance tests use a clean, pinned VST3 SDK checkout and
original fixture bundles, not installed plug-ins. `build.py` owns the exact SDK
and submodule pins; `macos_bootstrap.py` checks those revisions, tracked changes
and MIT license files before building. Keep the checkout outside the repository
and choose fresh output directories. Set `HEX_VST3_SDK` locally to its path.

```sh
test ! -e artifacts/vst3-local-controlled
test ! -e artifacts/vst3-local-instance
python3 crates/hex-plugin-scan/native/macos_bootstrap.py build \
  --sdk "$HEX_VST3_SDK" --output artifacts/vst3-local-controlled
python3 crates/hex-plugin-scan/native/macos_bootstrap.py build --instance-only \
  --sdk "$HEX_VST3_SDK" --output artifacts/vst3-local-instance
python3 crates/hex-plugin-scan/native/macos_bootstrap.py verify \
  --receipt artifacts/vst3-local-controlled/controlled-macos.json
python3 crates/hex-plugin-scan/native/macos_bootstrap.py verify \
  --receipt artifacts/vst3-local-instance/controlled-macos.json
HEX_VST3_MACOS_RECEIPT="$PWD/artifacts/vst3-local-controlled/controlled-macos.json" \
HEX_VST3_INSTANCE_RECEIPT="$PWD/artifacts/vst3-local-instance/controlled-macos.json" \
  cargo test -p hex-plugin-host --features vst3-sdk-tests --test native_vst3_sdk --locked \
  native::native_vst3_sdk::epoch::actual_current_capture_uses_same_quiescent_instance_and_keeps_startup_historical \
  -- --ignored --exact
```

Opt-in `hex-audio` controlled VST3 SDK tests live in their own integration
target (`--features vst3-sdk-tests --test native_vst3_sdk -- --ignored <filter>`)
so default `hex-audio --lib` and `allocation-probe` builds omit the ignored SDK
suites.

Receipts are bound to the native sources and SDK pins. Rebuild them after those
inputs change. This controlled helper test does not establish installed plug-in,
native UI, listening, device deadline or release acceptance. Keep SDK paths and
local receipts out of Git; record the exact receipt hashes and result with the
issue or PR being verified.

### Installed instrument automation cases

For the optional installed instrument edit tests, set
`HEX_TEST_VST3_INSTRUMENT_CATALOG` to the catalog path and
`HEX_TEST_VST3_INSTRUMENT_BUNDLE` to the exact bundle filename in that catalog.
The fourth-lane regression needs automatable parameter IDs 148, 86, 91 and 97.
The stopped history regressions use ID 97. Use the same instrument build when
comparing runs and check the recorded class ID and executable digest.

### Controlled desktop VST3 cases

Use the two verified original receipts above. List the exact test names with
`cargo nextest list --locked -p hex-desktop --features ui-test-support --test native_vst3_plugins --run-ignored only`.
Select the original cases explicitly. This binary also contains installed
third-party plug-in cases, timing profiles and embedded native audio tests.
For example, from the checkout root run

```sh
export HEX_VST3_MACOS_RECEIPT="$PWD/artifacts/vst3-local-controlled/controlled-macos.json"
export HEX_VST3_INSTANCE_RECEIPT="$PWD/artifacts/vst3-local-instance/controlled-macos.json"
HEX_ORIGINAL_INSTANCE_VARIANT=115 cargo nextest run --locked -p hex-desktop \
  --features ui-test-support --test native_vst3_plugins --run-ignored only \
  --retries 0 -E 'test(=plugins::ui::rendered_vst3_instrument_drop_targets_the_instrument_slot_and_shows_editor_toggle)'
HEX_DESKTOP_INSTRUMENT_TAKEOVER_CASE=session_record cargo nextest run --locked \
  -p hex-desktop --features ui-test-support,recording-fault-test-support \
  --test native_vst3_plugins --run-ignored only --retries 0 \
  -E 'test(=plugins::instruments::recorded_session_gesture_commits_one_take_and_reopens)'
```

Keep each variant scoped to its own command. Require one executed test for each
example and inspect the summary for failures, leaks or retries. Use the separate
`--instance-only --original-slice-clock-observation` build only for the original
clock observation cases. Never package that diagnostic worker.

### Signed VST3 editor regression timing

Use the optimized desktop test target to time the signed regression that
checks whether a late editor value reaches the original worker across graph
publication. Use the verified fixture receipts from the commands above.

```sh
HEX_VST3_MACOS_RECEIPT="$PWD/artifacts/vst3-local-controlled/controlled-macos.json" \
HEX_VST3_INSTANCE_RECEIPT="$PWD/artifacts/vst3-local-instance/controlled-macos.json" \
  cargo test --locked --release -p hex-desktop --features ui-test-support --test native_vst3_plugins \
  -- --ignored --exact --test-threads=1 \
  plugins::capture_source_guard::late_editor_value_remains_on_original_worker_after_unlaned_publication
```

Measure first and repeated invocations separately and record both process wall
time and the test harness duration. Report compilation separately. A fresh
copy of the desktop executable can spend measurable time before libtest
produces its first output, including on a listing-only run.

### Long Re-Pitch regression timing

The verified-worker Re-Pitch regression imports a file past the resident limit,
applies history, seeks to audio beyond that limit, and saves and reopens the
project. Use the compact macOS arm64 test build for focused first-launch timing.

```sh
cargo --config 'profile.release.package.hex-desktop.opt-level="z"' \
  --config 'profile.release.package.hex-desktop.strip="symbols"' \
  --config 'profile.release.package.hex-ui.opt-level="z"' \
  --config 'profile.release.package.gpui.opt-level="z"' \
  --config 'profile.release.package.hex-engine.opt-level="z"' \
  --config 'profile.release.package.hex-audio.opt-level="z"' \
  test --release --locked -p hex-desktop --features allocation-probe \
  --bin hex-desktop --no-run --message-format=json
```

Use the executable from Cargo's `hex-desktop` test artifact. Prepare a local
APFS copy, sign that copy with `codesign --force --sign -` and verify it with
`codesign --verify --strict`. Run the following exact test with
`--exact --test-threads=1` on a fresh APFS copy of the signed executable, then
repeat on the same executable for warm timing.

`native_audio::tests::resident_lifecycle::ordinary_long_repitch_plays_and_reopens_through_verified_workers`

Record executable copy setup, process wall time and harness time. Report the
compilation and one-time signature preparation separately. The fresh copy tests
a new executable identity on the current filesystem cache.

### Mixed Console recording

Run the headless qualification on an idle Mac from a clean checkout. Prepare
both controlled instrument receipts as described above. Keep the default
receipt directories or set `HEX_VST3_MACOS_RECEIPT` and
`HEX_VST3_INSTANCE_RECEIPT` to the verified files. Use the same release
profile and the same machine when comparing revisions.

```sh
python3 scripts/cargo-slot.py python3 scripts/live_set.py
```

The runner prints its directory under `artifacts/live-set/`. Keep
`report.json` and the individual logs together. The report identifies the
revision, compiler, host, verified fixture inputs, build time, commands,
per-process wall times and measurement fields. Missing cases, missing
measurements and callback deadline misses fail the run. Review the failing
log even when the remaining scenarios pass.

The first run and repeat each start a new process. They share the operating
system's file cache. Neither receives external read-ahead. Native stream
setup includes the same best-effort first read as a device open when the
desktop worker has not completed one. The report includes that setup in
the process wall time. Each renders 1,000 scene changes at 44.1 kHz with
128 frames and at 48 kHz with 64 frames. The 24 tracks include a live
instrument, its print, a simulated interface and streamed and resident
backing. The callback timer includes the allocation probe. Queue peaks count
pending MIDI receipts and output packets before the writer drain. Stream
storage figures describe reservations. The separate process high-water mark
and minor and major page faults include setup and worker activity.

The hosted mix runs the same 1,000 changes per rate with a controlled
instrument in a separate process. The test records the time waiting for
worker completion outside each callback. The peak and each late callback
include the performance frame, elapsed time for setup, rendering and
completion, thread CPU time and the worker wait for that block. Page-ins are
process-wide changes measured outside the callback. Their presence does not
prove that the rendering thread waited for a page. Every deadline uses the
whole callback’s elapsed time, including time away from the CPU.

The opt-in extended tests also fail when invoked directly if any block
misses its deadline. Both rates finish and all workers retire before that
check. On Apple silicon the test thread requests the same user-initiated
scheduling class as the plug-in transport worker. The headless loop runs
as fast as possible and has no physical callback scheduling guarantee.
The report includes system load averages before and after each process
and its context switch counts. These describe the run as a whole. Do not
attribute a particular late block to a context switch from these totals.

Two additional runs repeat the native and hosted mix on separate APFS
copies of their test executables. Before starting each child, read the first
128 MiB or the whole file if smaller, in 1 MiB chunks. This mirrors one
startup pass of the desktop executable cache. The test does not repeat the
desktop worker’s periodic reads or clear the system cache. The report
separates copy time, bytes read and read time from callback timing. These
runs use the original deadlines and cannot replace a failing first run.
Use a local APFS volume for the checkout and build target.

Rapid recording checks 64 batches of 16 adjacent cells at 48 kHz. Separate
cases cover playback, injected faults, controlled hosted processing, history
and editor commands. The hosted tests wait for worker publication and check
the audio samples. They cannot establish a hardware deadline. Reserve
loopback measurements, interface disconnects and listening for the physical
rehearsal.

### Large-project performance

Compare release builds on the same hardware with matching workload, sample
rate, block size, warm-up and timing method. Exercise 100-track projects,
dense clip edits and large device chains before making scalability claims.
Measure sustained deadlines and UI response during preparation. Keep decoding,
plug-in loading and graph compilation off the interaction and Play paths.
Evaluate SIMD, layout or parallel work against portable fallbacks. Preserve
serial dependencies and include synchronization costs in callback timing.

For prepared playback, check for unnecessary startup waits, silent bypasses
and lost initial transients. Verify cumulative device delay and event alignment
at reconverging paths against the [compensation contract](../crates/hex-engine/src/compensation.rs).
Report first audible output and physical monitoring latency separately.

### Dense playback baseline

The opt-in macOS arm64 profile uses the resident Session and prepared callback
with generated audio. The native and mixed runs use the same 48 tracks and 96
native effects. The mixed run also admits four instances of the controlled VST3
processing fixture. Export both verified receipt paths above before the mixed
run. The fixture uses a fixed 256-frame VST3 transport quantum. Select 64, 128,
or 256 frames per measured callback and keep that size fixed when comparing
revisions. Smaller callbacks feed fragments into the fixed transport quantum.

```sh
HEX_PLAYBACK_PROFILE_BLOCK=256 cargo test --release --locked -p hex-desktop \
  --features ui-test-support --test native_vst3_plugins \
  -- plugins::performance_profile \
  --ignored --nocapture --test-threads=1
```

The native-only test can run without the VST3 receipts. Each profile prints the
warm-up and measured block counts, elapsed-time percentiles, blocks that exceeded
their nominal budget, first nonzero audio, observed presentation lag, and PCM
fingerprint. Run alternating candidates on the same machine and compare
fingerprints only within the same workload and block size. Measure aggregate
process CPU and physical output/monitoring latency separately. The paced
headless callback does not verify device deadlines or listening quality.

## Agent development loop

Use the executable `./dev` on macOS or Linux with Python 3.9+, Cargo, Bacon 3
and cargo-nextest. Run from the worktree root. The same file can be installed
as `rust-dev` on the user PATH. No shell aliases or global Cargo changes are
needed. The launcher supplies its own Bacon job even outside Hex.

### Fast feedback

```sh
./dev doctor
./dev start hex-engine
./dev status
./dev errors
./dev test hex-engine session_playback::midi_processor_tests::
./dev stop
./dev start hex-native-audio --job test --features allocation-probe --filter utility_width::
./dev diagnostics
./dev stop
```

Start reuses a matching watcher. A bare start reuses any active selection or
picks the current package, Hex desktop at the workspace root, or the first
member of another virtual workspace. Prefer an explicit owner. Jobs are
`check` (default), `tests` (compile tests), `clippy`, `unit` (run library tests),
`test` (run Nextest) and `workspace` (opt-in compilation). Keep one selection
per worktree. Coordinate before stopping another agent's job. The watcher
uses two build jobs, at most two test workers and reduced priority. It exits
after six idle hours. Start it again after a crash or a configuration change.

Status prints JSON with the active selection, state, last completion and log
paths. Only `errors` or `diagnostics` returning zero indicates a completed,
current background pass. Read the log for non-compiler errors. Bacon exports
native locations alongside the log. The wrapper also writes structured
compiler diagnostics. Freshness uses Rust and TOML file sizes and modification
times plus Cargo.lock and rust-toolchain. Changes outside this set, including
external inputs or environment changes, need foreground verification.
On macOS, `./dev` and local CI set `TOKIO_WORKER_THREADS=1` for Nextest.
This keeps simultaneous process launches from leaking output pipes between
siblings on the tested runner (0.9.140). Test processes still run in parallel.
The variable also reaches child processes, so account for it in tests that
construct a Tokio runtime. For direct use, run
`TOKIO_WORKER_THREADS=1 cargo nextest run` with the desired selection or
`TOKIO_WORKER_THREADS=1 bacon`.
Keep leak failures enabled.

Interactive Bacon jobs in `bacon.toml` export to ignored `.bacon-locations`.
Do not run a separate interactive watcher alongside a managed one.

### Standard and full verification

```sh
./dev check hex-dsp
./dev lint hex-dsp
./dev fmt-check
./dev test-crate hex-dsp
./dev test-affected --base origin/main
./dev verify --base origin/main
./dev benchmark-build hex-desktop
./dev test-all
./dev verify-all
```

Use a package and substring for a single test or module. A lone argument
to `test` is a filter. Use `-p PACKAGE` to specify a package. Pass `--features`
for feature-gated targets and `--cargo` for standard libtest instead of
Nextest. Cargo runs doctests separately for crate and broader checks.
A zero-match test filter fails. The fast profile uses two workers. The ci
profile runs the full default selection without fail-fast. Signed native
plug-in binaries share a serial Nextest group. Keep physical devices, signed
fixtures and manual acceptance separate. Use the existing allocation and
UI feature selections below when those consumers are affected.

`verify PACKAGE` runs formatting, all-target checks, Clippy, tests and applicable
doctests for the named package. Without a package, Git changes relative to
the base (default HEAD) and untracked files select owners and transitive Cargo
consumers. Unowned files select the workspace. Check the printed plan for
runtime consumers and missing feature combinations. Empty changes require a
base or explicit package. Use the existing merge policy for final qualification.
`test-all` covers the default workspace plus doctests. `verify-all` delegates
to Hex's full local CI below with its existing target admission requirements.
Other projects use workspace formatting, checks, Clippy, tests and doctests.

For timing runs on the 15-core Apple Silicon development
host, keep a dedicated internal APFS target for qualification. Set these
options before the first build and reuse them for subsequent measurements.

```sh
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=off
export TOKIO_WORKER_THREADS=1
cargo nextest run --locked -p hex-ui -p hex-desktop -p hex-sandbox \
  --features ui-test-support -E 'not package(=hex-desktop)' \
  --test-threads 12 --retries 0 --no-tests fail
```

This measures the rendered UI and gallery with the desktop feature set
unified across the build. Keep the desktop workflows,
unit binaries and doctests separate. For a prebuilt comparison, use
`cargo nextest list --list-type binaries-only --message-format json` with
the same package and feature arguments, then pass the saved list and
Cargo metadata to `cargo nextest run`. Include discovery and setup. Use
six concurrent cases for the other groups on this host. These settings
trade incremental build reuse for a smaller executable directory. Keep
normal edit builds in their own target.

If native font tests slow down, inspect the number of files alongside
the executable. CoreFoundation can enumerate that directory while
registering bundled fonts. A large shared target can add seconds per
process. Preserve real font registration, the first failure log and all
leak checks. Never clean a target while another process is using it.

Use separate worktrees for independent edits. Pick one integration owner.
Runtime files are keyed by absolute worktree path under the user temporary
directory or XDG_CACHE_HOME. Commands sharing an explicit CARGO_TARGET_DIR
coordinate with a lock. Stop a costly watcher before foreground testing.
Avoid copying large targets. Use separate internal SSD targets when disk
space permits and parallel builds justify the cost. Cargo still controls
its own locks. A completed watcher never substitutes for final verification.

### Audio regression examples

Use fixed input and compare against an independent expectation. For filter
response see `hex-dsp/src/biquad.rs` under `crates/` and its impulse DFT.
Verify silence, finite output, gain, phase and latency. Reject nonfinite
parameters. For smoothing, reuse `hex-devices/src/utility/width_ramp_tests.rs`
and check the largest adjacent step and final target at multiple rates and
block partitions. Justify tolerances in sample, frame or dB units.
Use the prepared callback probes below with sensitivity calibration for
allocations and frees. Review synchronization and bounded work separately.
Check MIDI offset, transport cuts and delay compensation across block edges.
For routing, automation and editing, assert canonical state, Undo/Redo and
save/reopen with prior-schema fixtures. Test commands without GPUI first,
then cover focus, pointer and repaint behavior with deterministic UI fixtures.
Keep visual and listening acceptance distinct from automated evidence.

### Cold graph replacement on macOS

Match the desktop startup path before interpreting an optimized headless
profile. The desktop starts `executable_cache` before opening audio. It reads
the executable, up to 128 MiB, every two seconds until quit so that its pages
stay in memory. A single request does not last: during a large build, macOS
dropped the pages within six seconds. Native audio setup also attempts a
bounded first read on control if the desktop has not completed one yet.
The periodic worker is desktop-only. To measure its effect on a standalone
example, read the executable the same way from another process and report a
control without those external reads separately. Use a fresh
APFS clone of the same executable for each cold run. Relaunching the same
file can reuse cached pages.

A fresh clone alone may not be cold by the time it plays. Check residency
with `mincore` just before Play. To reproduce memory pressure, invalidate the
clone's pages while it is stopped, using `msync` with `MS_INVALIDATE`. Never
do this to an installed or running copy of Hex.

Measure initial Play separately from the first and subsequent replacements.
Compare republishing an unchanged graph with pasting at the playback cursor
and a reference with the same placements authored in advance. Verify the
applied revision, identical PCM and callback allocation and retirement
invariants. Report wall and callback-thread CPU time for `begin_block` and
render separately. Worker collection is included in render. A wall versus
CPU gap alone cannot identify scheduling or page faults.

For example, on Apple Silicon at 44.1 kHz and 128 frames, a 47-track
headless run with 32 initial buffers and replacements 112 buffers apart
gave these median times in milliseconds across four fresh processes per
condition. Each replacement includes both installation and render.
They predate the repeated reads and used one request at startup.

| Graph | Executable read-ahead | First Play | First replacement | Second replacement |
| --- | --- | ---: | ---: | ---: |
| Paste | Off | 4.58 | 2.76 | 1.64 |
| Paste | Desktop | 2.15 | 1.95 | 1.64 |
| Unchanged | Off | 4.43 | 2.79 | 1.61 |
| Unchanged | Desktop | 2.19 | 1.88 | 1.60 |

These measurements illustrate the effect of startup conditions. They do
not establish physical device deadlines or explain misses many buffers
after an edit.

## Audit retained sessions

Run `python3 scripts/session_logs.py ~/Library/Logs/hex` on the Mac that
produced the logs. The command groups rotated segments by session and reads
the active header and up to 64 KiB of the tail. It prints only session IDs and
status. A finish marker confirms the logger reached shutdown. A present PID
may have been reused. Check the process identity before calling a session live.
For an unfinished session, look for a matching OS termination or crash report
before assigning a cause. A missing active segment can occur during rotation.
Refresh after rotation before investigating a missing file.

## Focused commands

For partial edit feedback, optionally select the owning library or named
integration test from the package's Cargo metadata:

```sh
python3 scripts/local-ci.py --profile edit --base BASE_SHA --source HEAD_SHA \
  --package hex-storage --test-filter injected_precommit_failure --lib
python3 scripts/local-ci.py --profile edit --base BASE_SHA --source HEAD_SHA \
  --package hex-storage --test-filter TEST_NAME --test INTEGRATION_TARGET
```

Omit `--lib`/`--test` to retain package-wide test selection. They are mutually
exclusive and require an explicit edit package/filter; unknown targets, disabled
required features and zero passing matches refuse qualification. Edit still runs
package Clippy and formatting and remains partial. These options do not change
runner merge/full/release plans.

```sh
python3 scripts/check-architecture.py
python3 scripts/check-gpui-patch.py
python3 scripts/check-dependency-patches.py
python3 scripts/check-ui-style.py
python3 scripts/check-device-layout.py
python3 scripts/product_language.py
cargo fmt --all --check
cargo test -p PACKAGE --locked TEST_NAME
cargo test -p hex-audio --features allocation-probe --locked
cargo test -p hex-stream --features allocation-probe --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

### Allocation probes

Use the `hex-audio` and `hex-stream` commands above for their affected paths.
Keep the pinned counter dev-only and run the sensitivity calibration. Require
zero total allocations and zero signed net changes in both counts and bytes.
Measure only prepared rendering, command consumption and graph retirement on
the callback thread. For borrowed stream endpoints, measure requests, page
handoff, pumping, pinning and cache turnover on the caller thread. Keep setup,
admission, worker activity, oracle checks, shutdown and reclamation outside
measured scopes. Inspect synchronization and ownership separately.

The headless callback probes share the `allocation_probes` integration target.
Use the former target name as a module filter to run one fixture family, for
example:

```sh
cargo test -p hex-audio --locked --features allocation-probe \
  --test allocation_probes -- track_gain_allocations::
```

The calibration, stage-clock and device-comparison targets still support
isolated runs. The stream-pressure target requires both `allocation-probe` and
`stream-test-support`.

For the focused Limiter stage-clock allocation check, a smaller test binary
can reduce cold-start time while retaining debug assertions and the same test
coverage. This opt-in command optimizes only `hex-engine`; it does not change
the workspace's default test profile or the application build:

```sh
CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_TEST_STRIP=symbols \
  cargo --config 'profile.test.package.hex-engine.opt-level=1' test \
  -p hex-audio --locked --features allocation-probe --test callback_stage_clocks \
  stage_clocks::limiter_output_gain_uses_delayed_content_clock_without_callback_allocations \
  -- --exact
```

Measure the selected check's wall time, including test-process startup, and
report compilation separately. This targeted profile is not a substitute for
the other affected owner and consumer checks, or for an unoptimized debugging
run when one is needed.

For a focused streamed-readiness or ordinary audio publication regression whose
library test startup exceeds the unit limit, an optimized test harness can retain
debug assertions and overflow checks:

```sh
mkdir -p artifacts
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true \
  CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
  CARGO_PROFILE_RELEASE_STRIP=symbols cargo \
  --config 'profile.release.package.hex-engine.opt-level="z"' \
  --config 'profile.release.package.hex-stream.opt-level="z"' \
  --config 'profile.release.package.hex-audio.opt-level="z"' \
  --config 'profile.release.package.allocation-counter.opt-level=0' \
  test -p hex-audio --features allocation-probe --lib --release --locked \
  --no-run --message-format=json > artifacts/audio-test-build.jsonl
```

For the stream owner, use `-p hex-stream --features allocation-probe` with the
same profile settings. The Cargo JSON `compiler-artifact` with target `hex_audio`
or `hex_stream` and `profile.test` true identifies the executable. Invoke it
with the full test name and `--exact`;
confirm exactly one test ran and include process launch in the timing. Use the
corresponding `--test` target for separately linked consumer and calibration
checks. Do not set global `RUSTFLAGS` for symbol stripping: the PCM constructor
layout gate deliberately rejects that unsupported compiler configuration. The
profile does not guarantee every launch meets the limit or replace the other
affected owner, consumer, and configuration checks.

For allocator-probe sensitivity checks, the original two tests can also be
compiled as an optimized, separately linked executable while retaining the
test target's debug assertions and overflow checks. The pinned counter is
compiled with the same opt-level, debug-assertion and overflow settings as the
ordinary debug test profile:

```sh
mkdir -p artifacts
cargo --config 'profile.release.package.allocation-counter.opt-level=0' \
  --config 'profile.release.package.allocation-counter.debug-assertions=true' \
  --config 'profile.release.package.allocation-counter.overflow-checks=true' \
  rustc -p hex-audio --features allocation-probe \
  --test allocation_probe_calibration --release --locked --message-format=json \
  -- -C debug-assertions=yes -C overflow-checks=yes -C strip=symbols \
  > artifacts/allocation-calibration-build.jsonl
```

Use the JSON test artifact's `executable` path to run each calibration test
with its full name and `--exact`. Include process startup in each wall time;
report compilation separately. The normal test target and discovery remain
unchanged. This is an optional measurement profile, not proof that every cold
launch fits the limit or that the affected audio/stream tests are covered.

Focused tests can form part of a reviewed change-based merge check set when its
affected contracts, consumers and configurations are covered; an isolated passing
test alone does not establish that scope.
Allocation probes cover their named headless fixtures, not all callback faults,
native allocations, physical device deadlines or audible quality. Report those
limits. User native interaction and listening checks remain separate.

Use local checks only. The runner neither installs tools, starts the app, packages
an app nor contacts a hosted CI service. For the configured cloud prerequisites
see [cloud-environment.md](cloud-environment.md); Linux results do not establish
macOS native behavior.
