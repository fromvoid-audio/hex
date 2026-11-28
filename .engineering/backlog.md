# ranked engineering index

Snapshot: 28 November 2026, upstream `969a13832`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | `hex-devices` / `hex-media` / `hex-session` hot-path profiling | benchmark examples (`profile_resample`, `profile_saturator`, `profile_delay`, `profile_device_gestures`, `profile_compensated_routing`) expose real DSP & control hot paths | small–medium / low with exact PCM hashes & alloc probes | inspect `--release` profiles and ship bit-exact speedups one crate boundary at a time |
| 2 | `hex-lattice-contract` + `hex-lattice` descriptor re-validation | `validated_state_descriptors` clones static `descriptors()` and re-validates 200+ descriptors up to 3× per `patch_parameter` call | small / low | eliminate redundant static descriptor clone & re-validation on registered definitions while keeping dynamic overrides 100% checked |
| 3 | `hex-engine` monolithic module decomposition | `render/compensated.rs` (3,455 lines) and remaining `chain_and_tail_plan.rs` (2,829 lines) remain very large | medium / low (zero behavior change) | extract cohesive sub-phases verified by `session_playback` suites and `hex-audio --features allocation-probe` |
| 4 | `hex-storage --lib` (`2.45s`) and `hex-engine audio_transform` (`1.44s`) `< 1s` unit budgets | `hex-storage` hits APFS `sync_all()` contention across 330 tests (`repeated_slot_saves_keep_working` alone is `0.535s`) | small / low | audit slow fixtures & IO paths without weakening durability/contract coverage |
| 5 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–16 (28 November 2026): `#13708`–`#13723` (`#5153`–`#5168`, through `969a13832`); see [health](health.md) and [measurements](measurements.jsonl).
