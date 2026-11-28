# engineering health

Snapshot: 28 November 2026 (`main` `969a13832`, macOS arm64). The runtime goal
remains active; no scheduled task was created. Reconcile [state](state.json),
Git and live Pulse on recovery.

## verified continuous-improvement merges (28 november 2026)

Sixteen boundary-scoped PRs merged sequentially on `fromvoid-audio/hex` `main`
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

## current measured unit-suite health (macOS arm64)

- Under `< 1s` budget: `hex-dsp` (`0.03s`), `hex-plugin-host` (`0.04s`), `hex-warp` (`0.05s`), `hex-project` (`0.13s`), `hex-widgets` (`0.28s`), `hex-stream` (`0.32s`), `hex-audio` (`0.80s`), `hex-devices` all 14 module subtrees (`<= 0.64s`), `hex-engine` `session_playback::{handoff, compensation_tests, harmonic_accounting, tests}` (`0.09s`, `0.36s`, `0.69s`, `0.89s`), `hex-session` `service::{device_defaults, preset, device_comparison}` (`0.18s`, `0.27s`, `0.25s`).
- Remaining over-budget targets: `hex-storage --lib` (`2.45s`), `hex-engine --lib -- audio_transform` (`1.44s`), full `hex-devices --lib` (`1.33s`, all individual module subtrees `< 1s`).

Historical November 5 Linux verification records remain preserved in [measurements](measurements.jsonl).
