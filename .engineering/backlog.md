# ranked engineering index

Snapshot: 29 November 2026, upstream `e57cf23c0`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | remaining stock DSP & automation fast paths (`hex-devices`: `compressor`, `gate`, `filter`) | `compressor.rs`, `gate.rs` / `gate/automation.rs`, and `filter/runtime.rs` still call `resolve_block` without `is_constant_block()` / `single_varying_lane()` and have per-sample transcendental/coeff updates | small–medium / low with exact PCM & alloc probes | benchmark `--release` hotspots and ship bit-exact speedups one boundary slice at a time with `< 1s` tests and `hex-audio --features allocation-probe` |
| 2 | monolithic module decomposition (`hex-engine`, `hex-session`, `hex-ui`, `hex-devices`) | remaining largest production files on `e57cf23c0`: `chain_and_tail_plan.rs` (2,829 lines), `computer_keyboard.rs` (2,658 lines), `diagnostics/summary.rs` (2,595 lines), `audio_preparation.rs` (2,595 lines), `controller_input.rs` (2,592 lines), `installed_package.rs` (2,581 lines), `hex-session/src/lib.rs` (2,571 lines), `hex-project/src/midi.rs` (2,559 lines) | medium / low (zero behavior change) | extract cohesive sibling submodules one boundary per PR verified by owning module unit suites and allocation probes |
| 3 | `hex-engine` / `hex-storage` / `hex-ui` runtime hot paths & test budgets | profile arrangement/session playback & MIDI aggregate paths, check remaining slow module test subtrees (`hex-storage --lib` `2.04s`, `hex-devices --lib` `~1.1s`) | small–medium / low | profile before changing; keep pure unit suites `< 1s` and merge verification `<= 3m` |
| 4 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–53 (28–29 November 2026): `#13708`–`#13764` (`#5153`–`#5211`, through `e57cf23c0`); see [health](health.md) and [measurements](measurements.jsonl).
