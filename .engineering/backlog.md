# ranked engineering index

Snapshot: 29 November 2026, upstream `bb7f6dec4`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | remaining `hex-engine` hot paths (`profile_compile` remaining `465 µs`, `profile_session_playback` `280.5 µs`, `profile_compensated_routing` `mixed_latency` `201.5 µs` / `metered_notes` `633.5 µs`) | Cycle 99 cut `profile_compile` from `723.2 -> 464.9 µs` (`1.55×`); remaining compile time sits in 10,000-clip validation/construction/Arc-cloning & redundant `audible_end_frame` scans (`compile.rs`, `track.rs`, `project.rs`); `profile_session_playback` (`280.5 µs`) and `profile_compensated_routing` (`201.5–633.5 µs`) measure multi-track compensated & session playback render paths | small–medium / low with exact PCM & alloc probes | profile `--release` first; ship measured, bit-exact speedups one boundary slice at a time with `< 1s` unit tests and `hex-audio --features allocation-probe` |
| 2 | monolithic module decomposition (`hex-engine`, `hex-ui`, `hex-desktop`, `hex-audio`, `hex-storage`) | remaining largest production files on `bb7f6dec4`: `chain_and_tail_plan.rs` (2,829 lines), `editor/mod.rs` (2,424 lines), `native_audio.rs` (2,413 lines), `time_selection.rs` (2,325 lines), `mutable_instrument.rs` (2,316 lines), `prepared_revision.rs` (2,306 lines), `context_menu.rs` (2,274 lines), `native_sources.rs` (2,269 lines), `plugin_worker.rs` (2,154 lines), `schema/manifest/devices.rs` (2,151 lines), `editor/render.rs` (2,140 lines), `clip_paint.rs` (2,130 lines), `chain_render.rs` (2,127 lines), `compile.rs` (2,122 lines) | medium / low (zero behavior change) | extract cohesive sibling submodules one boundary per PR verified by owning module unit suites (`< 1s`) and allocation probes where applicable |
| 3 | workspace reliability & test-isolation audit (`hex-engine`, `hex-storage`, `hex-project`, `hex-session`) | `hex-audio` `AlreadyExists` and `hex-session` `ENOTEMPTY` races fixed in Cycles 84–85; verify remaining crate `--lib` suites and any remaining `SystemTime::now()` test temp-dir sites lacking monotonic counters | small / low | audit remaining crates under parallel runs and fix any flakes at their owning boundary |
| 4 | test-budget cleanup (`hex-storage --lib` `2.04s`, `hex-devices --lib` `~1.1s`) and `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) / broader budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | all individual module subtrees already run `< 1s`; full `hex-storage --lib` spends time in APFS `F_FULLFSYNC` durability tests; `hex-ui` pure and real-Service/GPUI tests share a large binary | small–large / low–moderate | keep pure unit suites `< 1s` and merge verification `<= 3m` without weakening durability coverage |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–100 (28–29 November 2026): `#13708`–`#13811` (`#5153`–`#5259`, through `bb7f6dec4`); see [health](health.md) and [measurements](measurements.jsonl).
