# ranked engineering index

Snapshot: 29 November 2026, upstream `0ed482275`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | remaining realtime & engine hot paths (`hex-devices` `ShifterRuntime` & `FilterRuntime` silent/steady paths; `hex-engine` compensated routing, session playback & compile) | `profile_bypass_defaults` + `profile_shifter` show `ShifterRuntime` takes `1,743 ns` on silent bypassed blocks (vs `114 ns` for `reverb`/`limiter`) and `12.1–15.4 µs` active due to advancing 14 settled ramps + LFO `floor`/`rem_euclid` per sample; `FilterRuntime` silent bypassed is `704 ns`; `hex-engine` `profile_compensated_routing` (`mixed_latency` `201.5 µs`, `metered_notes` `633.5 µs`), `profile_session_playback` (`280.5 µs`), and `profile_compile` (`719.9 µs`) offer next engine-level gains | small–medium / low with exact PCM & alloc probes | profile `--release` first; ship measured, bit-exact speedups one boundary slice at a time with `< 1s` unit tests and `hex-audio --features allocation-probe` |
| 2 | monolithic module decomposition (`hex-engine`, `hex-lattice`, `hex-ui`, `hex-desktop`, `hex-audio`, `hex-storage`) | remaining largest production files on `0ed482275`: `chain_and_tail_plan.rs` (2,829 lines), `editor/mod.rs` (2,424 lines), `native_audio.rs` (2,413 lines), `time_selection.rs` (2,325 lines), `mutable_instrument.rs` (2,316 lines), `prepared_revision.rs` (2,306 lines), `context_menu.rs` (2,274 lines), `native_sources.rs` (2,269 lines), `audio_rack.rs` (2,237 lines), `instrument_rack.rs` (2,209 lines), `device_packages.rs` (2,199 lines), `lifecycle.rs` (2,195 lines) | medium / low (zero behavior change) | extract cohesive sibling submodules one boundary per PR verified by owning module unit suites (`< 1s`) and allocation probes where applicable |
| 3 | workspace reliability & test-isolation audit (`hex-engine`, `hex-storage`, `hex-project`, `hex-session`) | `hex-audio` `AlreadyExists` and `hex-session` `ENOTEMPTY` races fixed in Cycles 84–85; verify remaining crate `--lib` suites and any remaining `SystemTime::now()` test temp-dir sites lacking monotonic counters | small / low | audit remaining crates under parallel runs and fix any flakes at their owning boundary |
| 4 | test-budget cleanup (`hex-storage --lib` `2.04s`, `hex-devices --lib` `~1.1s`) and `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) / broader budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | all individual module subtrees already run `< 1s`; full `hex-storage --lib` spends time in APFS `F_FULLFSYNC` durability tests; `hex-ui` pure and real-Service/GPUI tests share a large binary | small–large / low–moderate | keep pure unit suites `< 1s` and merge verification `<= 3m` without weakening durability coverage |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–91 (28–29 November 2026): `#13708`–`#13802` (`#5153`–`#5250`, through `0ed482275`); see [health](health.md) and [measurements](measurements.jsonl).
