# ranked engineering index

Snapshot: 29 November 2026, upstream `dc3ceb741`. Live linked Pulse issues own
requirements, status, priority and acceptance. Refresh them before choosing work.

| rank | opportunity | evidence and benefit | effort / risk | next action |
| --- | --- | --- | --- | --- |
| 1 | monolithic module decomposition (`hex-engine`, `hex-session`, `hex-ui`, `hex-desktop`, `hex-project`, `hex-export`, `hex-lattice`) | remaining largest production files on `dc3ceb741`: `chain_and_tail_plan.rs` (2,829 lines), `hex-session/src/lib.rs` (2,571 lines), `session_inventory.rs` (2,518 lines), `editor/mod.rs` (2,424 lines), `native_audio.rs` (2,413 lines), `history.rs` (2,389 lines), `hex-export/src/lib.rs` (2,368 lines), `time_selection.rs` (2,325 lines), `mutable_instrument.rs` (2,316 lines), `prepared_revision.rs` (2,306 lines), `context_menu.rs` (2,274 lines), `native_sources.rs` (2,269 lines), `drum_rack.rs` (2,241 lines), `device_packages.rs` (2,199 lines) | medium / low (zero behavior change) | extract cohesive sibling submodules one boundary per PR verified by owning module unit suites (`< 1s`) and allocation probes where applicable |
| 2 | remaining realtime & engine hot paths (`hex-lattice` `drum_rack` / rack routing, `hex-engine` arrangement/session playback & export render, `hex-devices` remaining instruments/racks) | all 19 stock audio effects, all 8 native MIDI devices + MIDI queue/rack, Wavetable + Subtractive + Multisample + FM4, FLAC + WAV/AIFF PCM decoding + waveform summaries/repeated clips are now optimized; audit `hex-lattice` `drum_rack` / audio/instrument racks, `hex-engine` callback mixing/rendering & compile hot paths, and `hex-export` streaming render hot paths | small–medium / low with exact PCM & alloc probes | profile `--release` first; ship only measured, bit-exact speedups one boundary slice at a time with `< 1s` unit tests and `hex-audio --features allocation-probe` |
| 3 | test-budget cleanup (`hex-storage --lib` `2.04s`, `hex-devices --lib` `~1.1s`) | all individual module subtrees already run `< 1s`; full `hex-storage --lib` spends time in APFS `F_FULLFSYNC` durability tests | small–medium / low | keep pure unit suites `< 1s` and merge verification `<= 3m` without weakening durability coverage |
| 4 | `hex-ui` test tiers ([#3828](https://pulse.iocore.dev/#/issues/3828)) and broader test budgets ([#3850](https://pulse.iocore.dev/#/issues/3850)) | pure and real-Service/GPUI tests share a large binary | large / moderate | defer broad restructuring; take bounded owner slices only after profiling |

## preserved holds & external drafts

- Do not touch open draft PRs owned by other tracks: `#5067`, `#5041`, `#5006`, `#5001`, `#4994`, `#4555`.
- Preserve user status decisions, unchecked native hardware/listening acceptance, and existing holds (`#4001`, `#4100`, retired `#3851`).
- Completed in Cycles 1–73 (28–29 November 2026): `#13708`–`#13784` (`#5153`–`#5232`, through `dc3ceb741`); see [health](health.md) and [measurements](measurements.jsonl).
