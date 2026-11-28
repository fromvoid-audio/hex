# ranked engineering index

Snapshot: 28 November 2026, upstream `d330aeaad`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | `hex-devices` Reverb settled tank & ring hot path | `ReverbRuntime::tank` recomputes `size.sqrt()`, predelay, tap scales/weights, delay bases, and allpass delays on every tank sample even when settled and unautomated; `profile_reverb` `16 instances, density=2` is `288.7 µs` p50 | small–medium / low with exact PCM & alloc probes | hoist settled tank geometry into `TankDesign` and optimize mature `RingPair` reads/pushes; verify paired A/B `profile_reverb` + `reverb::` + `hex-audio --features allocation-probe` |
| 2 | monolithic module decomposition (`hex-engine`, `hex-devices`, `hex-ui`) | remaining largest production files: `chain_and_tail_plan.rs` (2,829 lines), `computer_keyboard.rs` (2,658 lines), `audio_preparation.rs` (2,595 lines), `controller_input.rs` (2,592 lines), `installed_package.rs` (2,581 lines) | medium / low (zero behavior change) | extract cohesive sibling submodules one boundary per PR verified by owning module unit suites and allocation probes |
| 3 | remaining DSP & automation hot paths (`hex-devices`, `hex-engine`) | propagate `single_varying_lane` / fast paths to other stock devices (`compressor`, `delay`, `chorus`, `utility`, `saturator`, `filter`), profile `hex-engine` arrangement/session playback & MIDI aggregate paths | small–medium / low with exact PCM & alloc probes | benchmark `--release` hotspots and ship bit-exact speedups one crate boundary at a time |
| 4 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–43 (28 November 2026): `#13708`–`#13750` (`#5153`–`#5195`, through `d330aeaad`); see [health](health.md) and [measurements](measurements.jsonl).
