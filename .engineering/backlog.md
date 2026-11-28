# ranked engineering index

Snapshot: 28 November 2026, upstream `7f72f9b4a`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | `hex-storage --lib` (`2.47s`) `< 1s` unit test budget | `tuning_library` (`0.774s`, 1 test doing 136 APFS `F_FULLFSYNC` barriers across 34 slot saves) and `automation_draft` (`0.743s`) dominate wall time | small / low | audit slow test fixtures without weakening production durability/atomic-publication contracts |
| 2 | `hex-engine --lib -- audio_transform` (`1.44s`) `< 1s` unit test budget | `view_placement` repeat-op tests (`0.40–0.58s` each) and `musical_sharing` tests (`0.43–0.48s` each) breach the 1s unit budget | small / low | reduce redundant render/fixture work while preserving exact parity & isolation assertions |
| 3 | `hex-devices` / `hex-dsp` / `hex-lattice` DSP & automation hot paths | `auto_pan` `all_curves` still evaluates constant lanes per-frame when 1 lane moves; `rattle`/`Halfband2x`, `Operator` voice/filter loop, `sampler`, and `fm4` profiles remain unoptimized | small–medium / low with exact PCM hashes & alloc probes | inspect `--release` profiles and ship bit-exact speedups one crate boundary at a time |
| 4 | monolithic module decomposition (`hex-stream`, `hex-engine`) | `hex-stream/src/worker.rs` (3,243 lines), `hex-engine/src/session_playback.rs` (3,287), `signal_graph.rs` (3,157), and remaining `chain_and_tail_plan.rs` (2,829) remain large | medium / low (zero behavior change) | extract cohesive submodules verified by owning unit suites and `hex-audio --features allocation-probe` |
| 5 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–25 (28 November 2026): `#13708`–`#13732` (`#5153`–`#5177`, through `7f72f9b4a`); see [health](health.md) and [measurements](measurements.jsonl).
