# engineering health

Snapshot: 28 November 2026 (`main` `4135b8036`, macOS arm64). The runtime goal
remains active; no scheduled task was created. Reconcile [state](state.json),
Git and live Pulse on recovery.

## verified continuous-improvement merges (28 november 2026)

Thirty-four boundary-scoped PRs merged sequentially on `fromvoid-audio/hex` `main`
with strictly no new features, preserving bit-exact DSP/PCM contracts, callback
allocation probes, architecture policy (34 crates), and clean workspace-wide
`cargo fmt --all -- --check`:

| cycle | owner | pulse | PR | merge | measured impact |
| ---: | --- | --- | --- | --- | --- |
| 1 | `hex-widgets` | [#13708](https://pulse.iocore.dev/#/issues/13708) | [#5153](https://github.com/fromvoid-audio/hex/pull/5153) | `9867d63eb` | `hex-widgets --lib`: `1.60s` -> `0.28s` (5.7×) |
| 2 | `hex-audio` | [#13709](https://pulse.iocore.dev/#/issues/13709) | [#5154](https://github.com/fromvoid-audio/hex/pull/5154) | `9407d6c4b` | `hex-audio --lib`: `4.66s` -> `0.80s` (5.8×) |
| 3 | `scripts/` | [#13710](https://pulse.iocore.dev/#/issues/13710) | [#5155](https://github.com/fromvoid-audio/hex/pull/5155) | `ed679542f` | `build_factory_library.py`: `1.10s` -> `0.21s` (5.2×) |
| 4 | `hex-stream` | [#13711](https://pulse.iocore.dev/#/issues/13711) | [#5156](https://github.com/fromvoid-audio/hex/pull/5156) | `57cf496a5` | `hex-stream --lib`: `1.45s` -> `0.32s` (4.5×) |
| 5 | `hex-project` | [#13712](https://pulse.iocore.dev/#/issues/13712) | [#5157](https://github.com/fromvoid-audio/hex/pull/5157) | `95dca1752` | `profile_compile` canonical edits: `410µs` -> `120µs` (3.36×) |
| 6 | `hex-engine` | [#13713](https://pulse.iocore.dev/#/issues/13713) | [#5158](https://github.com/fromvoid-audio/hex/pull/5158) | `21383a371` | `profile_compile` control compile: `1,080µs` -> `720µs` (1.51×) |
| 7 | `hex-devices` | [#13714](https://pulse.iocore.dev/#/issues/13714) | [#5159](https://github.com/fromvoid-audio/hex/pull/5159) | `96f20a2c2` | fixed broken `profile_reverb` & `profile_eq` examples |
| 8 | `hex-devices` | [#13715](https://pulse.iocore.dev/#/issues/13715) | [#5160](https://github.com/fromvoid-audio/hex/pull/5160) | `677490327` | `profile_eq` steady block: `3.92–3.97×` faster (bit-exact, 0 callback allocs) |
| 9 | `hex-project` | [#13716](https://pulse.iocore.dev/#/issues/13716) | [#5161](https://github.com/fromvoid-audio/hex/pull/5161) | `759f337cc` | `profile_compile` canonical edits: `90.4µs` -> `27.9µs` (3.24×; 14.7× total) |
| 10 | `hex-devices` | [#13717](https://pulse.iocore.dev/#/issues/13717) | [#5162](https://github.com/fromvoid-audio/hex/pull/5162) | `7c4938c4a` | `reverb::` `1.24s`->`0.64s`, `compressor::` `1.12s`->`0.57s`, `profile_reverb` 192k -13.5% |
| 11 | `hex-lattice` + `hex-devices` | [#13718](https://pulse.iocore.dev/#/issues/13718) | [#5163](https://github.com/fromvoid-audio/hex/pull/5163) | `06c649d49` | `OnceLock` cached built-in registries; `device_comparison` -23% |
| 12 | `hex-engine` + `hex-session` | [#13719](https://pulse.iocore.dev/#/issues/13719) | [#5164](https://github.com/fromvoid-audio/hex/pull/5164) | `7e6a484b5` | `device_defaults` 14.3×, `preset` 6.6×, `device_comparison` 5.3× faster |
| 13 | `hex-devices` | [#13720](https://pulse.iocore.dev/#/issues/13720) | [#5165](https://github.com/fromvoid-audio/hex/pull/5165) | `a0d9719f0` | `profile_operator_waveforms` bank build: `64.7ms` -> `0.91ms` (71.3×) |
| 14 | `hex-warp` | [#13721](https://pulse.iocore.dev/#/issues/13721) | [#5166](https://github.com/fromvoid-audio/hex/pull/5166) | `9745e9ef1` | bit-exact `warp_profile`: RePitch 7.92×, Beats 3.35×, Complex/Pro 2.91–2.94×, Texture 1.65× |
| 15 | `hex-plugin-host` | [#13722](https://pulse.iocore.dev/#/issues/13722) | [#5167](https://github.com/fromvoid-audio/hex/pull/5167) | `66eff520a` | restored clean `cargo fmt --all -- --check` across all 34 crates |
| 16 | `hex-engine` | [#13723](https://pulse.iocore.dev/#/issues/13723) | [#5168](https://github.com/fromvoid-audio/hex/pull/5168) | `969a13832` | extracted 4 phase modules from `chain_and_tail_plan.rs` (3,561 -> 2,829 lines); 113 alloc probes pass |
| 17 | `.engineering/` | [#13724](https://pulse.iocore.dev/#/issues/13724) | [#5169](https://github.com/fromvoid-audio/hex/pull/5169) | `5d2acc93d` | refreshed `.engineering/` checkpoint with verified Cycles 1–16 evidence |
| 18 | `hex-media` | [#13725](https://pulse.iocore.dev/#/issues/13725) | [#5170](https://github.com/fromvoid-audio/hex/pull/5170) | `00fe38936` | bit-exact `profile_resample`: `44.1k->48k` 1.34×, `48k->44.1k` 1.27×, `48k->16k` 1.25×; quality V1 1.47× |
| 19 | `hex-engine` | [#13726](https://pulse.iocore.dev/#/issues/13726) | [#5171](https://github.com/fromvoid-audio/hex/pull/5171) | `258b2aaea` | decomposed `render/compensated.rs` (3,455 -> 16 lines) into `sources`, `frame`, `block`; bit-exact PCM + 113 alloc probes |
| 20 | `hex-devices` | [#13727](https://pulse.iocore.dev/#/issues/13727) | [#5172](https://github.com/fromvoid-audio/hex/pull/5172) | `d105fa419` | `profile_overdrive` 1.21–1.26×; `profile_realistic_device_export` (29 devices, 120s) -5.5% (`24.98x -> 26.45x`, bit-exact) |
| 21 | `hex-lattice-contract` | [#13728](https://pulse.iocore.dev/#/issues/13728) | [#5173](https://github.com/fromvoid-audio/hex/pull/5173) | `9c78096b5` | `profile_parameter_snapshots` (64 params): p50 `1,258.8 -> 981.0 µs` (1.28×), p95 -14.4% |
| 22 | `hex-devices` | [#13729](https://pulse.iocore.dev/#/issues/13729) | [#5174](https://github.com/fromvoid-audio/hex/pull/5174) | `464e8799e` | `OperatorMetadata::patch_parameters` single-decode batch: p50 `981.0 -> 103.7 µs` (9.46×; 12.14× combined) |
| 23 | `hex-lattice` + `hex-engine` | [#13730](https://pulse.iocore.dev/#/issues/13730) | [#5175](https://github.com/fromvoid-audio/hex/pull/5175) | `edeb72caf` | added `arrangement_beat_range` and `constant_block_values` automation fast paths; 0 callback allocs |
| 24 | `hex-devices` | [#13731](https://pulse.iocore.dev/#/issues/13731) | [#5176](https://github.com/fromvoid-audio/hex/pull/5176) | `6059c00c7` | `Controls::resolve_block` across 17 devices + `auto_pan`: `held_equivalent` 3.49× (-71.4%), `amount_curve` 1.17× |
| 25 | `hex-devices` | [#13732](https://pulse.iocore.dev/#/issues/13732) | [#5177](https://github.com/fromvoid-audio/hex/pull/5177) | `7f72f9b4a` | shrunk Operator `SubBlockSample` (~204 KiB stack/call) + hoisted invariants: filter -6.7%, harmonic runtime -4.5% to -8.6% (bit-exact) |
| 26 | `.engineering/` | [#13733](https://pulse.iocore.dev/#/issues/13733) | [#5178](https://github.com/fromvoid-audio/hex/pull/5178) | `c80022592` | refreshed `.engineering/` checkpoint with verified Cycles 17–25 evidence |
| 27 | `hex-engine` | [#13734](https://pulse.iocore.dev/#/issues/13734) | [#5179](https://github.com/fromvoid-audio/hex/pull/5179) | `c7ebfd9d1` | `audio_transform` unit suite `1.44s` -> `0.97s` median (1.48×, `< 1s` budget) + integral `copy_from_slice` fast path |
| 28 | `hex-stream` | [#13735](https://pulse.iocore.dev/#/issues/13735) | [#5180](https://github.com/fromvoid-audio/hex/pull/5180) | `996b0b2e9` | decomposed `worker.rs` (3,243 -> 701 lines) into `signal`, `reader_pool`, `catalog`, `render`, `tests`; alloc probes pass |
| 29 | `hex-dsp` | [#13736](https://pulse.iocore.dev/#/issues/13736) | [#5181](https://github.com/fromvoid-audio/hex/pull/5181) | `19f91f054` | bit-exact `Halfband2x` single-shift downsample, chunked `upsample`/`downsample_chunk_f64`, shared `OnceLock` kernel (`profile_rattle` -2.4% scalar) |
| 30 | `hex-devices` | [#13737](https://pulse.iocore.dev/#/issues/13737) | [#5182](https://github.com/fromvoid-audio/hex/pull/5182) | `12bd509cf` | `rattle` shared kernel + chunked halfband (`RattleRuntime` `1,504 -> 1,136 B` -24.5%, `profile_rattle` 1.20–1.23×, `rattle_2x` -15.2%) + 100% `Controls::resolve_block` rollout |
| 31 | `hex-dsp` | [#13738](https://pulse.iocore.dev/#/issues/13738) | [#5183](https://github.com/fromvoid-audio/hex/pull/5183) | `c772b0e95` | `BlackmanSincBank<32, 32>` fused `dot3`/`dot4`, `u32` deduplication bitmask, fine local-max pruning: `limiter_true_peak` `127.88 -> 87.74 ms` (-31.4% / 1.46×) |
| 32 | `hex-devices` | [#13739](https://pulse.iocore.dev/#/issues/13739) | [#5184](https://github.com/fromvoid-audio/hex/pull/5184) | `e8e2803b8` | `limiter` stage below-ceiling skip + O(1) lazy-rescan argmax + 4-acc `bs1770_window_peak`: `limiter_true_peak` `87.74 -> 76.90 ms` (-12.4%; -39.9% / 1.66× combined) |
| 33 | `hex-engine` | [#13740](https://pulse.iocore.dev/#/issues/13740) | [#5185](https://github.com/fromvoid-audio/hex/pull/5185) | `f91c6a25b` | decomposed `signal_graph.rs` (3,157 -> 228 lines, -92.8%) into `prepare`, `compatibility`, `runtime`; `signal_graph::` 87 passed (`0.16s`) + alloc probes |
| 34 | `hex-devices` | [#13741](https://pulse.iocore.dev/#/issues/13741) | [#5186](https://github.com/fromvoid-audio/hex/pull/5186) | `4135b8036` | FM4/Operator row-major sparse `Routing` + uniform envelope cache (`PreparedFm4` `328->312 B`, `PreparedOperatorConfiguration` `784->776 B`): `profile_fm4` p50 `217.5->143.3 µs` (1.52×), `profile_operator_waveforms` `sine` 1.54× / `mixed` 1.19× (exact) |

## current measured unit-suite health (macOS arm64)

- Under `< 1s` budget: `hex-lattice-contract` (`0.00s`), `hex-lattice` (`0.01s`), `hex-dsp` (`0.03s`, 50 tests), `hex-plugin-host` (`0.04s`), `hex-warp` (`0.05s`), `hex-media` (`0.08s`), `hex-project` (`0.13s`), `hex-widgets` (`0.28s`), `hex-stream` (`0.34s`, 77 tests), `hex-audio` (`0.80s`), `hex-devices` all module subtrees (`fm4::` `0.01s`, `rattle::` `0.04s`, `operator_state::` `0.12s`, `delay::` `0.21s`, `limiter::` `0.27s`, `overdrive::` `0.33s`, `saturator::` `0.41s`, `compressor::` `0.57s`, `reverb::` `0.64s`), `hex-engine` `signal_graph::` (`0.16s`), `audio_transform` (`0.97s` median, 215 tests), `session_playback::{handoff, compensation_tests, harmonic_accounting, tests}` (`0.09s`, `0.36s`, `0.69s`, `0.89s`), `hex-session` `service::{device_defaults, preset, device_comparison}` (`0.18s`, `0.27s`, `0.25s`), `hex-storage` individual module subtrees (`files` `0.16s`, `replacement` `0.23s`, `schema` `0.29s`, `journal` `0.34s`, `tuning_library` `0.57s`, `automation_draft` `0.60s`).
- Remaining over-budget / hot targets: full `hex-storage --lib` (`2.43s`: APFS `F_FULLFSYNC` serialization across 330 durability tests; `tuning_library::tests::repeated_slot_saves_keep_working` alone takes `0.44s` across 34 redundant save/rename loops), full `hex-devices --lib` (`~1.1s`, all individual module subtrees `< 1s`).

Historical November 5 Linux verification records remain preserved in [measurements](measurements.jsonl).
