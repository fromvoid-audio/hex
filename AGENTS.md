# Hex engineering guidelines

## Hard rule for Hex identity

Describe Hex on its own terms. Keep inspiration in development conversation.
Translate it into a musical goal, a Hex interaction and an observable result.
Never name, link to or depict outside software, plug-ins or devices, even in
passing. Never present Hex or any device as a clone, copy, imitation or
parity target.

**The only exception for design references is dedicated comparative research**
like the [device design study](docs/Hex-device-design-language.pdf). A study
may name, cite and show several third parties together to examine a shared
design question. Credit the sources. A single-product study or a list of names
in ordinary documentation does not qualify. Keep comparisons inside the study.
Put new Markdown studies in `docs/design/research/`.

The rule covers identifiers, comments, UI text, diagnostics, tests, fixtures,
paths, examples, documentation, briefs, manuals, release notes, design files,
screenshots, generated content, commit messages, issues and PRs. Use invented
fixtures and local configuration for installed plug-ins. Preserve required
license notices, attribution and exact technical identifiers needed for builds,
interoperability and saved data. Never use these as design examples. Record
necessary edits to pinned upstream examples as reversible patches with
verified provenance.

Before committing and merging, run `python3 scripts/product_language.py` and
review the entire diff, including images and PDFs. Check that each study
actually compares multiple third parties. The scan recognizes known names
in text and paths only. Remove violations before proceeding.

## Feature lock

`FEATURE_LOCK = OFF`

Check this switch before choosing work, starting a task and merging. Treat a
missing, duplicate or invalid setting as locked. Change it by PR only at the
user's explicit request. Lifting the lock requires explicit approval to do so.

While locked, allow fixes, stability, reliability, performance and supporting
work only. Separate these from any new capability. For each feature, reuse or
create a Pulse backlog issue with acceptance criteria. **Report the lock and
link the confirmed issue in bold**, saying whether it already existed. If
Pulse is unavailable, report that in bold. Never start, implement or merge a
feature while locked, even with approval for that feature.

## Development workflow

1. Inspect checkout status, worktrees, relevant source, tests and existing
   [Pulse](https://pulse.iocore.dev/) work. Preserve unrelated changes.
2. Scope one change per PR. Record acceptance criteria and prerequisites for
   substantial work in Pulse or the PR. Identify each owner's responsibility,
   allowed dependencies, typed contracts, consumers and smallest complete checks.
3. Use a dedicated branch and isolated worktree per PR. For tracked work,
   assign the issue if needed and call `start_task` when implementation begins.
   Use its activated branch and draft PR. Never push before activation or create
   a duplicate. Use `adopt_task_pr` for an existing merged PR without a workflow.
4. Work directly by default. If delegating, use at most two subagents, one
   writer per area and one integration owner. Serialize shared Cargo targets.
   Preserve other sessions' worktrees, builds and artifacts.

## Verification

Run CI locally only. Follow the [development workflow](docs/development-workflow.md)
and [local CI guide](docs/local-ci.md). Use `./dev` for focused feedback.

- Reproduce bugs before fixing them. For behavior changes, confirm the intended
  test failure, implement, then verify the pass. Characterize refactors first.
  If automation is impractical, record why, the reproducer and follow-up in Pulse.
- After green checks, clean up the touched code and inspect the diff. Verify the
  exact final candidate against the current base. Run every affected module's
  full test subtree (nearest tested ancestor if needed), contract, integration
  and doc tests, including interactions and runtime consumers the selector misses.
  Check formatting. Build and lint affected crates and all Cargo consumers.
  Unchanged consumers of verified, unchanged contracts need no additional suite.
- Use the merge profile where supported. Otherwise document a reviewed set of
  checks covering the change. Quick checks alone never qualify. Broaden for
  actual impact or uncertainty. Never weaken, skip or retry away a failure.
  Reuse evidence only for unchanged inputs with explicit provenance.
- Stop and adjust if combined issue-boundary test setup and execution exceed
  30 seconds, excluding builds. Preserve coverage. Separate qualification runs
  use their own budgets. The local CI runner's 60-second test and 180-second
  total merge targets are advisory. Record recurring overruns in Pulse.
- For prose alone, check links, paths, examples and policy consistency. No
  native rebuild is required.

## Pull requests and merge

- Never commit or push directly to `main` or weaken branch protection. Attach
  the PR to the Codex task. Record behavior, base and head, red/green evidence,
  commands, results, log links, omissions and remaining limits in the PR.
- Open the PR or mark the existing draft ready once verified. Review the
  final diff and resolve known correctness issues even if checks pass. Merge
  dependencies first. Recheck affected inputs after base changes, conflict
  resolution or repairs. Stop your watcher before switching or merging.
- **Never merge while any detected test failure is red.** This includes failures
  in unrelated tests and failures that already exist on `main`. There is no
  accepted list of known failures: fix the cause first, in this PR or in one
  merged before it. Never skip, ignore or loosen a test to get there. To keep
  this fast, run only the tests of affected boundaries and their consumers;
  the rule covers every failure you find, not a duty to run every suite.
- **Automatically merge** once all required checks are green on the final
  candidate and the lock permits the change. No further approval or native
  acceptance is required for merge. Stale, interrupted or incomplete checks
  do not qualify. Merge authorization excludes release and deployment.
- Confirm the merge, update the local checkout safely and reconcile tracked work
  with `reconcile_task`. Remove only the task's clean worktree and merged branch.
  Keep primary and persistent integration checkouts. Prune stale entries as needed.
- When authorized to publish a stable release, include the
  [online manual deployment](docs/releases.md#deploy-the-online-manual).
  Record the matching archive ID even when publishing outside `ship`.

## Pulse and user acceptance

Pulse owns planning, dependencies, progress and review. Reuse matching tickets.
Read the current ticket before each edit, pass its revision as
`expected_revision` and preserve concurrent changes. If Pulse is unavailable,
report it and keep a temporary plan in chat. Never create a parallel backlog
or migrate other trackers implicitly.

- Keep active work `in_progress` until merge unless blocked.
  Link actual prerequisites. After confirmed merge, ensure the issue has
  observable review items and is `ready_for_review`. Respect later user
  decisions and active review.
- Use the issue's acceptance checklist. Add independent checks one at a time with
  fresh revisions, separately from status updates. Record build, prerequisites
  and limits in a note. For internal changes, request review of the PR and evidence.
- Agents run automated checks. The user performs native UI and listening checks,
  ticks their items and alone marks issues `done`. Never alter user items or run
  computer-use tests alongside the user. Report unverified behavior explicitly.
- For user testing, follow [native test builds](docs/test-builds.md). Use the
  supported optimized bundle, exact-source full local CI, included revisions
  and a finite checklist. Unoptimized builds require a stated debugging need.
  Never force-quit. Distinguish installation, launch and acceptance.

## Engineering safeguards

For UI work, read the [Hex UI style guide](docs/design/ui-style-guide.md)
before sketching, implementing or reviewing controls. Use plain filled
rectangles for sliders in mockups and in the app.

Hex is a native Rust DAW using GPUI and CPAL. No JavaScript, TypeScript or web
shell in the application. Changes to frameworks, platforms or native dependency
boundaries require an explicit decision. Follow the
[third-party checks](docs/third-party-alignment.md) for excluded dependencies.

- Keep validated edits and history in `hex-project`, preparation and commit in
  `hex-session`, and rendering in `hex-engine`. UI and devices use public commands,
  queries and host APIs. Follow the [theme](crates/hex-ui-kit/src/theme/mod.rs)
  and [pending edit](crates/hex-ui-model/src/pending_edit.rs) contracts.
- Forbid unsafe workspace code and new runtime panic paths. Validate external
  values, units, bounds and allocation sizes. Provide recoverable errors.
  Protect user data, credentials, licenses and attribution. Keep private assets
  out of source distribution. Spending or billing changes require approval.
- Keep audio callbacks bounded and nonblocking. No locks, allocation, final
  drops, I/O, scheduling or logging. Prepare and reclaim on control. Define queue
  limits, overflow, ordering and ownership. Keep Stop effective and never lose
  transport, note-off or recording commands under pressure. Test DSP/MIDI
  discontinuities across block sizes.
- Run [allocation probes](docs/local-ci.md#allocation-probes) for affected
  callback rendering, command consumption, graph retirement and stream endpoints.
  [Benchmark hot paths](docs/local-ci.md#large-project-performance) before
  and after changes under equivalent release workloads.
  Distinguish headless results from physical deadlines and listening evidence.

## Saved projects

- Give changed saved formats a fresh schema ID and migrate supported older
  versions explicitly in memory. Document support beside the codec. Reject
  malformed or unsupported data with recovery guidance. Never guess layouts,
  silently discard data or modify originals on open.
- Before an incompatible overwrite, warn the user and recommend Save As.
  Offer Save As, cancel and explicit overwrite. Use atomic, recoverable writes.
  Protect projects and media. Never reset, delete or bulk-convert implicitly.
- Verify historical fixtures, complete save/reopen state, Undo/Redo, missing
  media and interrupted writes in the same change. Treat external imports
  separately and disclose fidelity limits.

## Where to look

[README](README.md) covers setup. Source doc comments own technical contracts.
Read the relevant [design briefs](docs/design/README.md) for product decisions,
including [live routing](docs/design/live-repatching-brief.md). Keep procedures in
`docs/`, measurements in `research/` and local evidence in ignored `artifacts/`.
For the manual [engineering mission](.engineering/README.md), follow its
continuation rules and never schedule it. Keep this file focused on development
and within 250 lines.
