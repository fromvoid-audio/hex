# ranked engineering index

Snapshot: 28 November 2026, upstream `4135b8036`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | `hex-storage` `tuning_library` redundant fsync cleanup | `repeated_slot_saves_keep_working` takes `0.44s` (`77%` of `tuning_library::` `0.57s`) looping `0..34` (136 `F_FULLFSYNC` barriers) left over from a removed 32-file recovery cap | small / low | trim redundant iteration count to `0..4` while preserving all 32 recovery-preservation and atomic-publication invariants |
| 2 | monolithic module decomposition (`hex-engine`, `hex-stream`) | `hex-engine/src/session_playback.rs` (3,287 lines), remaining `chain_and_tail_plan.rs` (2,829 lines), and `hex-stream/src/endpoint.rs` (2,650 lines: 1,570 prod + 1,080 inline tests) are the largest remaining production modules | medium / low (zero behavior change) | extract cohesive sibling submodules verified by owning unit suites and `hex-audio`/`hex-stream` allocation probes |
| 3 | remaining DSP & engine hot paths (`hex-devices`, `hex-engine`) | `profile_sampler_runtime` (`p50=26.5µs`, `p99=122.4µs`), `auto_pan` `all_curves` (per-lane constancy when 1 of 4 lanes moves), `hex-engine` arrangement/session playback & MIDI aggregate profiles | small–medium / low with exact PCM hashes & alloc probes | profile `--release` hotspots and ship bit-exact speedups one crate boundary at a time |
| 4 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–34 (28 November 2026): `#13708`–`#13741` (`#5153`–`#5186`, through `4135b8036`); see [health](health.md) and [measurements](measurements.jsonl).
