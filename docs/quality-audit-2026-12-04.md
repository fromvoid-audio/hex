# Hex Quality & Architecture Analysis Report (2026-12-04 · Post-M49 Re-Audit)

**Baseline Audited Revision:** `8d346fbe6` (`main`, 2026-12-04)  
**Re-Audited Revision (Post-M49):** `093050273` (`main`, 2026-12-05 — **63 commits**, **38 Pulse tickets `#15126`–`#15163`**, **Milestones M37–M49** completed & merged)  
**Scope:** All **37 workspace crates** (~927K production LOC / ~910K test LOC across 3,837 Rust files; 3 new leaf/boundary crates extracted: `hex-pcm`, `hex-device-packages`, `hex-plugin-worker`), **excluded `third_party/*` crates** (`hex-shm-ring`, `hex-device-abi`, `mts-esp-master`, `cpal`, `gpui`), **49 non-test Python build/CI scripts** (18.7K LOC, including the modular `scripts/hex_ci/` package), `.github/workflows/preflight.yml`, and repository rules/tooling.  
**Overall System Grade:** **B- → B+** *(All 11 baseline P0/P1 critical defects resolved; zero `C`/`C-` components remain; 25 of 41 components now grade **A- to A+**; all 7 automated guards and hosted PR preflight pass; production `#[allow]` suppressions dropped 32% from 599 → 406. Held short of overall **A-** by 3 newly surfaced/residual P1 issues, remaining structural weight in the 5 large hub crates, and unretired `third_party/gpui` 0.2.2 soft-fork lock-in.)*  
**Remediation Tracking:** Live Pulse Initiative #3 (**Hex**), Wave 1 `M37`–`M49` (complete) and Wave 2 `M51`–`M60` (`https://pulse.iocore.dev/`).

---

## 1. Executive Summary (Before vs. After M37–M49)

| Metric | Baseline (`8d346fbe6`) | Post-M49 (`093050273`) | Delta |
|---|---:|---:|---|
| **Overall System Grade** | **B-** | **B+** | **+2 steps** |
| **Workspace Crates** | 34 | **37** | +3 (`hex-pcm`, `hex-device-packages`, `hex-plugin-worker`) |
| **Components at A+ / A** | 5 / 38 (13.2%) | **15 / 41 (36.6%)** | **+10** (4 A+, 11 A) |
| **Components at A- or Better** | 10 / 38 (26.3%) | **25 / 41 (61.0%)** | **+15** |
| **Components at C / C-** | 4 / 38 (10.5%) | **0 / 41 (0.0%)** | **Eliminated** |
| **Components at C+ or Worse** | 10 / 38 (26.3%) | **1 / 41 (2.4%)** | **-9** (only `hex-device-packages`) |
| **Workspace `unsafe_code = "forbid"`** | 34 / 34 | **37 / 37** | Maintained (0 workspace `unsafe`) |
| **Runtime Production `.expect()` / `.unwrap()`** | 2 | **1** | `-1` (`stems.rs` fixed; only `export_recovery.rs:233` infallible `String` format remains) |
| **Production `TODO`/`FIXME`/`HACK`** | 0 | **0** | Maintained |
| **Production `#[allow(...)]` Suppressions** | 599 | **406** | **-193 (-32.2%)** (`too_many_arguments` 442 → 272; `hex-devices` 97–101 → 4) |
| **Automated Preflight Guards on `main`** | 1 failing (`check-ui-style.py`) | **7 / 7 passing + hosted PR CI** | All guards green + `check-third-party.py` + `.github/workflows/preflight.yml` |
| **Baseline P0 / P1 Critical Bugs Open** | 11 verified | **0 baseline open** *(3 newly surfaced / residual P1s identified below)* | All 11 baseline defects verified fixed |

> [!IMPORTANT]
> **All 11 Baseline P0/P1 Findings Verified Fixed on `093050273`:**
> 1. **macOS OS/Dock Quit data loss (`hex-ui`)** — Fixed via `window_editor_entity` unwrapping `EditorWindowRoot` ([close.rs:223-229](../crates/hex-ui/src/editor/close.rs#L223-L229)) + `EditorWindowRoot` regression test.
> 2. **RT `get_state`/`set_state` + multi-chunk dry leak (`hex-device-packages/src/effect.rs`)** — Relocated out of `hex-devices` and fixed in [effect.rs:395, 444-523](../crates/hex-device-packages/src/effect.rs#L444-L523). *(Residual gap in `instrument.rs` noted below.)*
> 3. **All 6 `hex-midi` RT & concurrency bugs** — Fixed: `!Sync` `&mut self` `OutputProducer`, zero `Thread::unpark()` on audio output producer, activation-stamped `OutputSlot`, `SeqCst` `WorkerWake` + pre-park `try_recv`, batched CoreMIDI sends, per-port discovery tolerance.
> 4. **Native C++ UB, SHM handshake & multi-`SCM_RIGHTS` toggle bypass** — Fixed in [macos_instance_worker.mm:125-126](../crates/hex-plugin-worker/native/macos_instance_worker.mm#L125-L126), [macos_instance_shm.hpp:100-260](../crates/hex-plugin-worker/native/macos_instance_shm.hpp#L100-L260), and [hex-shm-ring/src/raw.rs:499-549](../third_party/hex-shm-ring/src/raw.rs#L499-L549).
> 5. **47–100 track performance cliffs & `AudioWorkerPool` DSP loss** — Fixed via precomputed bitmasks & >128 chunked sub-waves ([parallel_wave.rs](../crates/hex-engine/src/session_playback/render/compensated/block/parallel_wave.rs)), LPT core-affinity `AudioWorkerPool` preserving live chains on stall ([executor.rs:242-259, 536-575](../crates/hex-audio/src/worker_pool/executor.rs#L242-L259)), and deletion of 3,318 LOC of unwired device DSP in `hex-audio`.
> 6. **All P1 control-plane, security, privacy, scanner & export bugs** — Fixed across `hex-session` (`dispatch.rs`, `browser_preview.rs`, `arrangement_bounce/parallel.rs`, `export_recovery.rs`), `hex-desktop` (`confirm_tempo_cut_with_deadlines`), `hex-report` (curl injection, `uname()` hostname, mid-line `Authorization:`, bounded outbox), `hex-plugin-catalog` (`verify_*` TOCTOU + `LruCache`), `hex-scan-supervisor` (empty-input EOF + `O_NOFOLLOW` + `poll(2)`), `hex-clap-scan` (`EINTR` + deduplication), and `hex-export` (`.expect()` + temp leak + uniform clock validation).

> [!WARNING]
> **Three Newly Surfaced / Residual P1 Findings Verified on `093050273`:**
> 1. **C ABI Expressive & Reset Event Regression (`third_party/hex-device-abi` ↔ `hex-device-packages`):** [hex-device-abi/src/raw.rs:183-184](../third_party/hex-device-abi/src/raw.rs#L183-L184) unconditionally rejects `event.note > 127 || event.channel > 15`, breaking valid C ABI v1 `note = 0xFF` channel-wide sentinels (`PitchBend`, `ChannelPressure`, `AllNotesOff`) and `NoteTimbre` CC74 pitch-in-channel encoding ([instrument.rs:485-534, 940-960](../crates/hex-device-packages/src/instrument.rs#L485-L534)), faulting installed instruments and dropping `reset()` note-offs.
> 2. **Residual RT `get_state`/`set_state` Calls in Installed Instruments (`hex-device-packages`):** While `effect.rs` was fixed, `InstalledInstrumentRuntime::reset()` still calls allocating control-side `inst.set_state(...)` ([instrument.rs:961-963](../crates/hex-device-packages/src/instrument.rs#L961-L963)) and `copy_history_from()` invokes `get_state`/`set_state` ([instrument.rs:983-988](../crates/hex-device-packages/src/instrument.rs#L983-L988)).
> 3. **New Parallel-Wave Bypass Cliff on Routed MIDI Processors (`hex-engine`, introduced in PR `#6646`):** [compensated/block.rs:197-238](../crates/hex-engine/src/session_playback/render/compensated/block.rs#L197-L238) and [playing.rs:300, 402](../crates/hex-engine/src/session_playback/render/playing.rs#L300) bypass `try_execute_parallel_wave`, pipelined compensated blocks, and resident sources mix-wide whenever `self.processor_midi_router.is_some()`.

### Post-M49 Grade Distribution Across 41 Audited Components

| Tier | Grade | Count | Components |
|---|---|---:|---|
| **Exemplary** | **A+** | **4** | `hex-text` (A+ → A+), `hex-tuning` (A → A+), `hex-plugin-state` (A → A+), `hex-ui-model` (A → A+) |
| **Excellent** | **A** | **11** | `hex-dsp` (A → A), `hex-mts` (A- → A), `hex-export` (B+ → A), `hex-diagnostics` (A- → A), `hex-preferences` (B+ → A), `hex-report` (B- → A), `hex-media` (A- → A), `hex-lattice-contract` (A- → A), `third_party/hex-shm-ring` (B+ → A), `hex-widgets` (A- → A), `hex-cli` (B+ → A) |
| **Strong** | **A-** | **10** | `hex-pcm` *(new)*, `hex-stream` (B+ → A-), `hex-midi` (C+ → A-), `hex-library` (B- → A-), `hex-project` (B → A-), `hex-lattice` (B+ → A-), `hex-scan-supervisor` (B- → A-), `hex-plugin-catalog` (B- → A-), `hex-ui-kit` (B → A-), `scripts/` Build & CI Tooling (C → A-) |
| **Solid w/ Targeted Debt** | **B+** | **8** | `hex-warp` (B+ → B+), `hex-storage` (B- → B+), `hex-devices` (B- → B+), `hex-plugin-host` (B+ → B+), `hex-plugin-worker` *(new)*, `hex-plugin-scan` (C+ → B+), `hex-clap-scan` (C+ → B+), `hex-sandbox` (B → B+) |
| **Improved, Structural Debt** | **B** | **5** | `hex-engine` (C+ → B), `hex-audio` (C → B), `hex-session` (C+ → B), `hex-desktop` (C+ → B), `third_party/hex-device-abi` (B → B) |
| **Needs Follow-Up Wave** | **B- / C+** | **3** | `hex-ui` (C- → B-), `third_party/gpui` & `cpal` Patch Layer (C → B-), `hex-device-packages` *(new, C+ due to P1 instrument/ABI issues)* |
| **Critical / Failing** | **C / C-** | **0** | *(None — down from 4 at baseline)* |

---

## 2. Complete Graded Component Matrix (Before → After M49)

### A. Audio, DSP, Engine, Streaming, Warping, Export, MIDI & PCM (10 Crates)

| Component | Prod LOC | Before → After | Verified Improvements | Residual Issues Requiring Attention |
|---|---:|:---:|---|---|
| `hex-tuning` | 1,499 | A → **A+** | Precomputed 64 partial weight divisors via `OnceLock` ([analysis.rs:127-137](../crates/hex-tuning/src/analysis.rs#L127-L137)); bounded `Scale::frequency` by `MAX_KEY_FREQUENCY_HZ` ([scale.rs:380-403](../crates/hex-tuning/src/scale.rs#L380-L403)); 0 deps, 0 allows, 0 panics. | None notable. |
| `hex-dsp` | 8,158 | A → **A** | Added NaN/Inf state-poisoning guards on `SvfSection` ([svf.rs:78-160](../crates/hex-dsp/src/svf.rs#L78-L160)) & `Biquad` ([biquad.rs:419-482](../crates/hex-dsp/src/biquad.rs#L419-L482)); split `KaiserSincBank` into control `warm()` + RT `try_shared()` ([kaiser.rs:39-48](../crates/hex-dsp/src/sinc_interpolator/kaiser.rs#L39-L48)); removed vestigial `warm_ln_cosh_table()`; absorbed shared Bessel/sinc/true-peak FIR math. | 5 `too_many_arguments` allows; `KaiserOversample8xKernel::shared()` ([oversampling.rs:171-173](../crates/hex-dsp/src/oversampling.rs#L171-L173)) still uses lazy `OnceLock`; `window.rs` grew to 1,058 prod LOC. |
| `hex-mts` | 631 | A- → **A** | `Handle::disable` checks `state.shutdown` ([lib.rs:331-333](../crates/hex-mts/src/lib.rs#L331-L333)); `Handle::enable` checks overflow before mutating state ([lib.rs:252-298](../crates/hex-mts/src/lib.rs#L252-L298)); 0 allows, 0 panics. | Minor error-code asymmetry after shutdown (`publish`/`request_attempt` return `Stale` vs `Unavailable`; `new_client` omits `state.shutdown`). |
| `hex-export` | 9,016 | B+ → **A** | Removed prod `.expect()` & temp-file leak ([stems.rs:209-234](../crates/hex-export/src/stems.rs#L209-L234)); `wave_pool.rs` validates uniform clock advance and runs unfinished tasks inline ([wave_pool.rs:722-726, 801-818](../crates/hex-export/src/wave_pool.rs#L722-L726)); delegates true-peak FIR to `hex-dsp`. | 5 allows (4 justified NaN-preserving `manual_clamp`, 1 `too_many_arguments` at `staging.rs:106`); `wave_pool.rs` (906L) & `publication.rs` (812L) remain large. |
| `hex-pcm` | 1,036 | *New* → **A-** | Zero-dep PCM & header-parsing leaf crate decoupling `hex-media` from `hex-engine` and unifying WAV/RF64/BW64/AIFF/AIFC/FLAC header scanning incl. A-law/mu-law/ADPCM ([header.rs:208-238](../crates/hex-pcm/src/header.rs#L208-L238)); 0 allows, 0 panics. | `pub` constructors `Audio::from_arc_with_receipt`, `AudioData::from_retained_vec`, and `SparseFrameMap::from_parts` trust caller invariants without re-validation. |
| `hex-stream` | 12,085 | B+ → **A-** | Split 1,402L `readiness.rs` into 4 submodules (`extents`/`machine`/`promotion`/`protected_pages`); `lookahead_depth` counts `distinct_source_count` ([protected_pages.rs:31, 92, 155](../crates/hex-stream/src/runtime/readiness/protected_pages.rs#L31)); demoted 25 internal types from `pub`. | Demoting re-exports left 10 `#[allow(unused_imports)]` in [lib.rs:86-111](../crates/hex-stream/src/lib.rs#L86-L111); root still exports ~65 symbols (20+ test helpers); 17 total allows; `endpoint.rs` is 993 prod LOC. |
| `hex-midi` | 5,929 | C+ → **A-** | All 6 baseline RT/concurrency bugs fixed: `!Sync` `&mut self` `OutputProducer`, zero `Thread::unpark()` on output producer, `OutputWorker` owns `Arc` teardown, activation-stamped `OutputSlot`, `SeqCst` `WorkerWake` + pre-park `try_recv`, batched CoreMIDI `PacketBuffer` sends, per-port discovery resilience. | `output/worker.rs:19, 563` wakes every `500 µs` while an output port is open; CoreMIDI input callback still calls `wake.unpark_if_parked()` ([native.rs:285](../crates/hex-midi/src/native.rs#L285)); 4 allows remain. |
| `hex-warp` | 12,394 | B+ → **B+** | Deduplicated Bessel/window/sinc tables into `hex-dsp` (`resample/tables.rs` 48L); split `beats_sequential.rs` into `beats_sequential`/`checkpoint`/`state`. | Parallel resident vs. sequential engines still coexist across all 3 warp modes (`beats/` 2.4K vs `beats_sequential/` 4.5K, `granular` 1.2K vs `granular_sequential` 361L, `spectral` 677L vs `spectral_sequential` 474L); 5 allows remain. |
| `hex-engine` | 141,962 | C+ → **B** | Fixed 47–100 track cliffs via precomputed static wave bitmasks (`wave_precompute.rs`), >128 chunked sub-waves ([compensated/block.rs:248-260](../crates/hex-engine/src/session_playback/render/compensated/block.rs#L248-L260)), parallelized scalar automation, single-owner drag disqualification, and narrowed warmup; cut allows 156 → 100; grouped 49 fields into 4 sub-structs; isolated `PlaybackRuntime::LegacyLinear`. | **New P1 perf regression (PR `#6646`):** `processor_midi_router.is_some()` bypasses parallel waves/pipelining/resident sources ([block.rs:197-238](../crates/hex-engine/src/session_playback/render/compensated/block.rs#L197-L238)). `SessionPlayback` still holds 55 direct fields; **100 prod allows** (93 `too_many_arguments`); `commands.rs` (1,760L) & `foreign_arrangement.rs` (1,414L) monoliths; `computer_keyboard/` (9.2K total LOC) & 21 `hex-devices` re-exports remain. |
| `hex-audio` | 69,434 | C → **B** | Preserved live DSP chains on transient pool stall + `CLOCK_POOL_SIZE` rotation ([executor.rs:242-259, 536-575](../crates/hex-audio/src/worker_pool/executor.rs#L242-L259)); added 128B-aligned per-worker LPT queues & lock-free `PortableWakeup`; priority Note-Off preservation & atomic abort receipts; deleted 3,318L of unwired external device DSP; retired `Candidate` lifecycle; split `Callback` into 4 sub-owners. | **59–64 prod allows** (20 `too_many_arguments`, 19 `result_large_err`, 12 `large_enum_variant`); **14–15 prod `thread::sleep` calls** across `input_capture/`, `plugin_worker/capture/`, `sample_recording/`, `lifecycle.rs`, `spectrum_worker/`; dual `Legacy` (`legacy_advance.rs` 1,328L) + `Eligible` lifecycles coexist; unbounded `yield_now()` spin in stall recovery if a live worker genuinely hung ([executor.rs:552-565](../crates/hex-audio/src/worker_pool/executor.rs#L552-L565)). |

### B. Project Model, Session, Persistence, Media, Library & Support (9 Crates)

| Component | Prod LOC | Before → After | Verified Improvements | Residual Issues Requiring Attention |
|---|---:|:---:|---|---|
| `hex-text` | 134 | A+ → **A+** | Unchanged exemplary zero-dep leaf crate (0 panics, 0 allows, exhaustive Unicode/protocol coverage). | None. |
| `hex-diagnostics` | 2,472 | A- → **A** | Streaming gzip via `GzEncoder<BoundedVec>` eliminates 32 MiB raw pre-buffer ([report.rs:329-480](../crates/hex-diagnostics/src/report.rs#L329-L480)); centralized platform paths in [paths.rs](../crates/hex-diagnostics/src/paths.rs) shared with `hex-preferences` & `hex-report`; 0 hex deps, 0 allows. | Cold-path single-segment gzip overflow re-streams via binary search (`report.rs:453-474`). |
| `hex-preferences` | 2,914 | B+ → **A** | Split 1,456L `browser_places.rs` into 5 submodules; privatized `vst3_scan_sources` behind validated setters; added `O_NOFOLLOW` + `ELOOP` handling ([storage.rs:182, 209-271](../crates/hex-preferences/src/storage.rs#L182)); added `VersionHeader` pre-probe before `deny_unknown_fields`; delegates paths to `hex-diagnostics`; 0 allows. | Narrow TOCTOU window between `symlink_metadata` and `fs::rename` (`storage.rs:262-270`). |
| `hex-report` | 1,590 | B- → **A** | All P1 security/privacy bugs fixed: `IntakeConfig.url` privatized & validated, `escape_curl_config_value` rejects control chars, bounded 256/16 KiB pipe readers, `ChildReapGuard`, `uname()` macOS hostname redaction ([redact.rs:62, 72-83](../crates/hex-report/src/redact.rs#L62)), mid-line `Authorization:` scrubbing, zeroed counts on dropped logs, bounded 64-item / 64 MiB `O_NOFOLLOW` outbox; 0 allows. | `outbox.rs:306-320` `atomic_write` omits target symlink check & parent dir `sync_all`; `default_config_path` still reads `$HOME` directly. |
| `hex-media` | 11,964 | A- → **A** | Decoupled from `hex-engine` via `hex-pcm` (now `hex-pcm` + `hex-project` only); `FloatFiniteScanner` validates IEEE-float AIFF `fl32`/`fl64` ([verified_stream.rs:354-356](../crates/hex-media/src/verified_stream.rs#L354-L356)); eliminated all 7 `too_many_arguments` allows. | `verified_stream.rs` remains monolithic at **1,678 prod LOC**; AIFF sample-rate cap still hardcoded at `192_000` Hz. |
| `hex-library` | 4,283 | B- → **A-** | Split 1,609L `catalog.rs` into 9 modules; deleted duplicated 691L parser in favor of `hex_pcm::header::parse_audio_header`; added `tag_counts` & `taxonomy_children` inverted indexes fixing O(N) tag scans; added `O_NOFOLLOW` load & updated `hexsmp4` doc; 0 allows, 0 panics. | `SampleCatalog::save()` ([database.rs:282-309](../crates/hex-library/src/catalog/database.rs#L282-L309)) ignores `ELOOP` and falls through to `fs::rename` without refusing a symlink destination, and omits `O_NOFOLLOW` on parent sync. |
| `hex-project` | 59,516 | B → **A-** | Decomposed ~283-variant flat `Command` into 7 boxed domain sub-enums (16B `Command`, [command.rs:76-85](../crates/hex-project/src/edit/command.rs#L76-L85)); split 2,886L `time_range/automation.rs` into 6 modules; wrapped `returns` & `main_devices` in `CowContent<Vec<...>>` ([lib.rs:931-935](../crates/hex-project/src/lib.rs#L931-L935)); 0 panics. | 2 prod `too_many_arguments` allows remain; 3 prod files >1,000 LOC (`midi_history.rs` 1,306L, `session.rs` 1,116L, `clipboard.rs` 1,050L); `native_sources`/routing `Vec`s remain non-CoW. |
| `hex-storage` | 37,617 | B- → **B+** | Eliminated triple JSON parse via zero-alloc `inspect_document_header` + single-pass `decode_with_metadata` + `FileToken::from_decoded`; capped `FileToken` inline RAM at 256 KiB w/ streaming SHA-256 compare; `lock_shared()` on read-only `device_packages::list()`; unified post-63 capabilities in `SCHEMA_FEATURES` ([features.rs:58-535](../crates/hex-storage/src/schema/manifest/features.rs#L58-L535)). | **139 schema versions** (~36K LOC across 72 legacy files) retaining `63..=112` JSON-`Value` encoder tower; ~140L of manual `document.version < X` gates in `manifest/codec.rs:213-350+` & duplicated `SUPPORTED_CAPABILITIES`; `lock_exclusive()` busy-spins `yield_now()` up to 100 ms ([catalog.rs:759-771](../crates/hex-storage/src/device_packages/catalog.rs#L759-L771)); `automation_draft.rs` (1,417L) & `lib.rs` (1,420L) remain large. |
| `hex-session` | 78,444 | C+ → **B** | Fixed all 4 P1 bugs: unified pre-dispatch `refuse_request` replying to all gesture/oneshot channels ([dispatch.rs:253-370](../crates/hex-session/src/service/worker/dispatch.rs#L253-L370)), RAII `LoadingGuard` on `PreviewSources`, `effective_max_concurrency(spawned_workers)`, surfaced `append_notice_durable` error; split 1,366L `GestureMachine` into 6 modules; grouped `WorkerState` into 4 sub-structs; cut allows 80 → 53–56. | Last remaining prod `.expect()` ([export_recovery.rs:233](../crates/hex-session/src/export_recovery.rs#L233)); **53–56 prod allows** (43 `too_many_arguments`, 9 `result_large_err`); 9-crate fan-out unchanged; **3–5 prod `thread::sleep` loops** (`stopped_arrangement.rs:328`, `publication_wait.rs:53`, `plugin_parameter.rs:87` up to 3s); 55-field `RequestOutcome` pack/unpack churn; 6 prod files >1,100 LOC. |

### C. Built-In Devices, Packages, Lattice, Plugin Ecosystem, Sandbox & Native ABI (14 Components)

| Component | Prod LOC | Before → After | Verified Improvements | Residual Issues Requiring Attention |
|---|---:|:---:|---|---|
| `hex-plugin-state` | 1,721 | A → **A+** | Added zero-alloc pairwise chunk-overlap & strict EOF trailing-byte validation + documented unknown-chunk policy ([vstpreset.rs:234-315](../crates/hex-plugin-state/src/vstpreset.rs#L234-L315)); added CLAP `HXCL` v1 envelope codec ([clap.rs](../crates/hex-plugin-state/src/clap.rs)); 0 allows, 0 panics. | Minor: `lib.rs:1-28` doc header still describes only VST3 and omits `clap`. |
| `hex-lattice-contract` | 3,428 | A- → **A** | Replaced `&'static str` labels with inline/static `ParameterLabel` ([lib.rs:350-438](../crates/hex-lattice-contract/src/lib.rs#L350-L438)); explicitly distinguished `MAX_DEVICE_SAMPLE_RATE = 192_000` vs `MAX_PACKAGE_ABI_SAMPLE_RATE = 384_000`; 0 deps/allows/panics. | `lib.rs` is 972 prod LOC; `AbiNoteEvent` ([package_abi.rs:347-356](../crates/hex-lattice-contract/src/package_abi.rs#L347-L356)) does not codify `0xFF` channel-wide sentinels or CC74 `NoteTimbre` encoding (contributing to the `hex-device-abi` regression). |
| `third_party/hex-shm-ring` | 1,361 | B+ → **A** | Fixed P0 multi-`SCM_RIGHTS` toggle bypass + 3-header regression test ([raw.rs:499-556](../third_party/hex-shm-ring/src/raw.rs#L499-L556)); added Linux `F_SEAL_SHRINK`; coalesced Mach semaphore wakeups via `pending: AtomicBool` ([wakeup.rs:51, 77-100](../third_party/hex-shm-ring/src/wakeup.rs#L51)); verified in `check-third-party.py`. | Minor stale doc comment at `raw.rs:34` referencing pre-split `hex-plugin-scan` path. |
| `hex-lattice` | 32,622 | B+ → **A-** | Split `modulation`, `instrument_outputs`, and `modulation_sources` monoliths; grouped `foreign`/`analytic`/`multi_output`/`ports` modules narrowing root exports (~200 → 146); 0 panics, 0 sleeps. | Root still exports 146 symbols; 8–9 `too_many_arguments` allows remain; `instrument_rack/runtime.rs` is 1,038 prod LOC. |
| `hex-scan-supervisor` | 3,680 | B- → **A-** | Fixed P1 empty-input hang ([unix.rs:283, 302-307](../crates/hex-scan-supervisor/src/unix.rs#L283)), configurable `cancel_on_disconnect`, `O_NOFOLLOW`+`fstat` `file_bytes`, `into_bytes` overflow check, and `poll(2)` reap; consolidated shared Mach-O/plist/folder/receipt helpers. | 1 `too_many_arguments` (`unix.rs:217`); 1 `thread::sleep(20ms)` in CLI retained-lease loop (`cli.rs:158`). |
| `hex-plugin-catalog` | 3,132 | B- → **A-** | Fixed P1 fingerprint TOCTOU on `verify_*` ([fingerprint.rs:233-243, 319-330](../crates/hex-plugin-catalog/src/fingerprint.rs#L233-L243)); replaced `pop_first()` with `LruCache`; fixed `fs2` error classification; Unix `poll(2)` replaces 10 ms VST3 sleep; CLAP durability warning preserved. | 2 `too_many_arguments` in `worker/vst3_worker.rs`; `record_vst3_verified` (`fingerprint.rs:179-183`) still lacks pre-scan stat bracketing; 2 bounded backoff/non-Unix sleeps. |
| `hex-devices` | 107,356 | B- → **B+** | Extracted `dlopen` package host into `hex-device-packages`; unified 5× duplicated twin-ring buffers into `TransactionalRing`/`UndoTransactionalRing` ([transactional_ring.rs](../crates/hex-devices/src/transactional_ring.rs)); slashed allows **97–101 → 3–4** (0 `too_many_arguments`, 0 `unused_imports`). | 14 files still hardcode `(8_000..=192_000)` instead of `is_supported_device_sample_rate`; 13 prod files >1,000 LOC (incl. `multiband_dynamics.rs` 1,387L, `filter_delay.rs` 1,333L); `eq_panel/` still hosted here. |
| `hex-plugin-host` | 14,421 | B+ → **B+** | Decoupled from `hex-plugin-scan` via `hex-plugin-worker`; fixed symlink drift/TOCTOU in `native/source.rs`; forgets RT `deadline::Permit` on reap timeout + `poll(2)` reap in `native/lease.rs`. | `channel.rs:358-364` 1 ms sleep `pause()` still called by `parameter_page/automation.rs:109, 170`; **15–16 allows** remain (14 `too_many_arguments`); new `clap.rs` is a **1,411 prod LOC** monolith. |
| `hex-plugin-worker` | 780 (+C++) | *New* → **B+** | Cleanly extracted live macOS VST3 worker out of `hex-plugin-scan`; fixed P0 C++ `find_last_of('/')` UB ([macos_instance_worker.mm:125-126](../crates/hex-plugin-worker/native/macos_instance_worker.mm#L125-L126)) & all P0 SHM `POLLHUP`/atomic/seq/multi-`SCM_RIGHTS` bugs; 0 Rust allows. | `native/macos_instance_worker.mm` remains a 2,078-LOC C++ monolith with 3 bounded `std::this_thread::sleep_for` loops (`211, 1669, 1724`). |
| `hex-plugin-scan` | 2,096 | C+ → **B+** | Slimmed to discovery/offline scan (`hex-plugin-worker` extracted); deduplicated Mach-O/plist/folder/receipt helpers into `hex-scan-supervisor`; 0 allows. | **5 prod `thread::sleep` loops remain** (`macos_owner.rs:129, 378, 400` 2–5 ms loops instead of `poll(2)` + 2 CLI 20 ms retained-lease loops). |
| `hex-clap-scan` | 2,723 (+C++) | C+ → **B+** | Fixed P1 `probe.cpp:80` `EINTR` retry; deduplicated Mach-O/plist/folder/receipt into `hex-scan-supervisor`; allows macOS `/tmp`+`/var` aliases; added macOS Seatbelt policy; 0 allows. | **3 prod `thread::sleep` loops remain** (new `containment_macos.rs:223` 5 ms `try_wait` poll + 2 CLI 20 ms retained-lease loops). |
| `hex-sandbox` | 5,726 | B → **B+** | Theme toggle now restyles `Gallery` ([sandbox.rs:134-135](../crates/hex-sandbox/src/sandbox.rs#L134-L135)); synced `main.rs` doc; expanded gallery from 8 → 16 concrete built-in devices; 0 allows, 0 sleeps. | Gallery still covers 16 of 39+ native devices; `eq.rs` (623 prod LOC) remains a parallel EQ controller; `sample.rs` is 710 prod / 1,100 total LOC. |
| `third_party/hex-device-abi` | 868 | B → **B** | Added `DlopenGuard` RAII, post-entry `struct_size` checks, `max_state_bytes` enforcement, and PCM/event validation; verified in `check-third-party.py`. | **New P1 regression** at [raw.rs:183-184](../third_party/hex-device-abi/src/raw.rs#L183-L184) rejecting `0xFF` channel-wide events & `NoteTimbre` pitch-in-channel; still lacks RT-drop guard on `RawPackageInstance`; `process_with_resources` leaves `output` unzeroed on resource-descriptor `Err`. |
| `hex-device-packages` | 2,346 | *New* → **C+** | Clean extraction out of `hex-devices` (0 `unsafe`, 0 allows, 0 sleeps); **P0 `effect.rs` RT `get_state`/`set_state` & dry-audio leak fixed**; dynamic `ParameterLabel` support. | **P1 RT violation:** `instrument.rs:961-963` (`reset`) calls allocating `set_state` and `983-988` (`copy_history_from`) calls `get_state`/`set_state`. **P1 regression:** `instrument.rs:485-534, 940-960` broken by `hex-device-abi/src/raw.rs:183-184`. `instrument.rs` is 999 prod LOC. |

### D. UI, Widgets, Desktop, CLI, GPUI/CPAL Patches & Build/CI Tooling (8 Components)

| Component | Prod LOC | Before → After | Verified Improvements | Residual Issues Requiring Attention |
|---|---:|:---:|---|---|
| `hex-ui-model` | 10,773 | A → **A+** | Split 1,425L `midi_group_drag.rs` (`mod`/`batch`/`gesture`) & 891L `midi_scene.rs` (`mod`/`viewport`/`geometry`/`scene`); absorbed `PendingReceiptRegistry`; max prod file 454 LOC; 0 GPUI deps, 0 prod panics, 0 prod allows. | None critical (clean leaf target for future pure state extracted from `hex-ui`). |
| `hex-widgets` | 19,454 | A- → **A** | Split all 4 monoliths (`numeric/`, `numeric_control/state/`, `spectrum_plot/`, `text_input/`); unified IME/text-edit core in [text_edit_core.rs](../crates/hex-widgets/src/text_edit_core.rs); extracted `modal_backdrop.rs`; 0 hex deps, 0 prod panics. | `discrete/selector.rs` (987L) & `numeric_control/render.rs` (890L) remain large; 5 prod allows (incl. unused `paint_peak_ribbon` `dead_code`). |
| `hex-cli` | 1,788 | B+ → **A** | Typed `UsageError` (exit 2) & `SignalAbortError` (`128 + sig`) ([main.rs:22-62](../crates/hex-cli/src/main.rs#L22-L62)); invalid `--tracks`/`--returns`/`--stems` return exit 2; `ExportSignalGuard` installed before prepare in `export-project` & `render-project`; `import.rs` uses `VerifiedWavReader`; 0 allows, 0 panics. | `render-wav` (`import.rs:53`) & `demo` still use legacy resident `render_new` path and `render-wav` omits `ExportSignalGuard`. |
| `hex-ui-kit` | 2,800 | B → **A-** | Dropped `hex-devices` dep; split 1,285L `theme.rs` into 5 submodules (max 366L); added GPUI `Global` `ActiveTheme` + `color_in`/`apply_preferences_in` ([theme/mod.rs:54-92](../crates/hex-ui-kit/src/theme/mod.rs#L54-L92)). | `thread_local! { LEGACY_THEME_MIRROR }` ([theme/mod.rs:94-104](../crates/hex-ui-kit/src/theme/mod.rs#L94-L104)) remains live because **1,065** legacy zero-arg `theme::color()` call sites remain across `hex-ui`/`hex-sandbox` (vs. 17 `ActiveTheme`/`color_in` refs). |
| `scripts/` Build & CI Tooling | 18,732 (Py) | C → **A-** | **All 7 preflight guards pass on `main`.** Token-aware `check-ui-style.py` replaced 450L allowlist; `check-device-layout.py` scans `device_panel/**`; added `check-third-party.py` & hosted `.github/workflows/preflight.yml`; modularized 8K-LOC `local-ci.py`/`ci_plan.py`/`hex-test-build.py` into 14-module `scripts/hex_ci/` with `SourceProvenance` & **0 prod `exec(compile)`**; synced `AGENTS.md` to `fromvoid-audio/hex`. | `.github/workflows/preflight.yml` runs Python guards on `ubuntu-latest` only (no hosted Rust build/test or `check-third-party.py`); `check-device-layout.py` scans only `device_panel/`; `runner_target.py` (1,495L) & `steps.py` (1,100L) remain large; `.engineering/` lags `HEAD` by 3 commits (`ceb7dc99e`); 2 stale `PORTALSURFER/hex` URLs in `docs/cloud-environment.md:3` & `docs/test-builds.md:39`. |
| `hex-desktop` | 27,755 | C+ → **B** | Fixed P1 `confirm_tempo_cut` unbounded `Receipt::Applying` hang ([confirm.rs:144-230](../crates/hex-desktop/src/native_audio/resident/confirm.rs#L144-L230)); replaced `native_audio/` sleep-polling with condvar wakeups; added thin `lib.rs` host-adapter doc. | **90 string-matched `"native .* is busy"` retries** remain across `native_audio/plugins/` (`preparation.rs`, `parameter_gesture.rs`, `retiring_replay.rs`, `editor.rs`, `edits/`); `native_audio/` (18.6K prod LOC) still lives inside `hex-desktop` with 25 prod allows; 1 prod `thread::sleep(20ms)` at `update_supervisor.rs:675`. |
| `hex-ui` | 223,698 | C- → **B-** | Fixed **P0 OS/Dock Quit data loss** (`window_editor_entity` + `EditorWindowRoot` test); fixed paint-time `cx.notify()` via `cx.defer` ([paint.rs:184-197](../crates/hex-ui/src/editor/device_automation/paint.rs#L184-L197)); moved recording/overrange/project-dir detached threads & `std::fs` out of `hex-ui`; unified 36 pending-edit categories under `PendingEditCustody`; unified modal backdrop; isolated sibling overlay during drags. | `EditorView` still carries **71 prod fields** ([editor/mod.rs:659-736](../crates/hex-ui/src/editor/mod.rs#L659-L736)) + 618L `domains.rs`, and the 5 new surface entities (`surface_views.rs`) are zero-state `WeakEntity<EditorView>` proxies; **remaining `std::fs` leaks** in [vst3_parameters/cache.rs:36-189](../crates/hex-ui/src/editor/device_panel/vst3_parameters/cache.rs#L36-L189) & [log_viewer.rs:483](../crates/hex-ui/src/log_viewer.rs#L483); crate fan-out grew to **17 `hex-*` deps**; `device_automation/paint.rs` is **2,103 prod LOC**; 63–81 prod allows; 2 hardcoded `rgba(0x000000e0)` strokes ([track_lane_canvas.rs:390](../crates/hex-ui/src/editor/track_lane_canvas.rs#L390), [clip_paint.rs:111](../crates/hex-ui/src/editor/tracks/clip_paint.rs#L111)). |
| `third_party/gpui` & `cpal` patches | Vendored | C → **B-** | Added [docs/third-party-alignment.md](./third-party-alignment.md) bucketing all 35+ GPUI patches, CPAL 0.18 retirement path, and `Cargo.lock` duplication root causes; added `scripts/check-third-party.py`; wired provenance guards into `.github/workflows/preflight.yml`; synced `AGENTS.md`. | **Zero actual upstream patch debt retired:** `third_party/gpui` remains a **589-line, 35+ patch soft-fork of `gpui 0.2.2`**, `third_party/cpal` stays on **`0.17.3`**, and `Cargo.lock` still holds **76 duplicated crate names across 798 packages**; `plan_policy.py`'s `EXCLUDED_FFI_CRATES` does not auto-schedule `cpal`/`gpui` checks on change. |

---

## 3. Resolution Ledger for Baseline P0/P1 Bugs & New Findings

### 3.1 Baseline P0/P1 Bugs (`8d346fbe6`) — All 11 Resolved

| # | Baseline Finding | Status on `093050273` | Evidence |
|---:|---|---|---|
| 1 | macOS OS/Dock Quit skips unsaved prompts (`hex-ui`) | **Fixed** | `window_editor_entity` unwraps `EditorWindowRoot` ([close.rs:223-229](../crates/hex-ui/src/editor/close.rs#L223-L229)); tested in `close/window_tests.rs:738-790`. |
| 2 | Allocating `get_state`/`set_state` on RT callback + dry leak (`effect.rs`) | **Fixed** *(for effects)* | Extracted to `hex-device-packages`; [effect.rs:395, 444-523](../crates/hex-device-packages/src/effect.rs#L444-L523) removes RT state calls and zeros remaining buffer on fault. *(See New P1 #2 for `instrument.rs`.)* |
| 3 | 4 RT & concurrency bugs in `hex-midi` output handoff | **Fixed** | `!Sync` `&mut self` `OutputProducer`, zero RT `Thread::unpark()`, activation-stamped `OutputSlot`, `SeqCst` `WorkerWake` + pre-park `try_recv`. |
| 4 | C++ `find_last_of('/')` UB, SHM `POLLHUP`/memcpy, multi-`SCM_RIGHTS` toggle | **Fixed** | [macos_instance_worker.mm:125-126](../crates/hex-plugin-worker/native/macos_instance_worker.mm#L125-L126), [macos_instance_shm.hpp:100-260](../crates/hex-plugin-worker/native/macos_instance_shm.hpp#L100-L260), [hex-shm-ring/src/raw.rs:499-556](../third_party/hex-shm-ring/src/raw.rs#L499-L556). |
| 5 | Asymmetric pre-dispatch refusal receipts (`hex-session`) | **Fixed** | Unified `refuse_request` emits all typed acks & replies to oneshot channels ([dispatch.rs:253-370, 882-986](../crates/hex-session/src/service/worker/dispatch.rs#L253-L370)). |
| 6 | Permanent DSP chain loss on transient worker stall (`hex-audio`) | **Fixed** | [worker_pool/executor.rs:242-259, 536-575](../crates/hex-audio/src/worker_pool/executor.rs#L242-L259) preserves live chains & rotates `CLOCK_POOL_SIZE` `Arc`s. |
| 7 | Unbounded `Receipt::Applying` loop in `confirm_tempo_cut` (`hex-desktop`) | **Fixed** | `confirm_tempo_cut_with_deadlines` bounds `Applying` with `applying_timeout` + condvar wakeups ([confirm.rs:144-230](../crates/hex-desktop/src/native_audio/resident/confirm.rs#L144-L230)). |
| 8 | Missing `PreviewSources.loading` RAII guard & bounce `max_concurrency` | **Fixed** | `LoadingGuard` ([browser_preview.rs:170-195](../crates/hex-session/src/service/browser_preview.rs#L170-L195)); `effective_max_concurrency(spawned_workers)` ([parallel.rs:399](../crates/hex-session/src/arrangement_bounce/parallel.rs#L399)). |
| 9 | `hex-report` security/privacy & `hex-plugin-catalog` fingerprint TOCTOU | **Fixed** | Curl validation + `ChildReapGuard` + `uname()` + bounded outbox (`hex-report`); `verify_*` TOCTOU + `LruCache` (`hex-plugin-catalog`). |
| 10 | Silent callback overflow drops & 3,318L unwired DSP (`hex-audio`) | **Fixed** | Priority Note-Off ring, atomic abort latch, unwired modules deleted (`b9a304ea9`). |
| 11 | `hex-scan-supervisor` empty-input hang & `hex-clap-scan` `EINTR` | **Fixed** | [unix.rs:283, 302-307](../crates/hex-scan-supervisor/src/unix.rs#L283); [probe.cpp:80](../crates/hex-clap-scan/native/probe.cpp#L80). |

### 3.2 Newly Surfaced & Residual P1 Issues on `093050273`

1. **[P1 Regression] C ABI Expressive & Reset Event Validation Mismatch (`third_party/hex-device-abi` ↔ `hex-device-packages`)**
   - **Location:** [third_party/hex-device-abi/src/raw.rs:183-184](../third_party/hex-device-abi/src/raw.rs#L183-L184) ↔ [crates/hex-device-packages/src/instrument.rs:485-534, 940-960](../crates/hex-device-packages/src/instrument.rs#L485-L534)
   - **Root Cause:** `validate_process_inputs` unconditionally rejects `event.note > 127 || event.channel > 15`. C ABI v1 uses `note = 0xFF` for channel-wide `PitchBend`, `ChannelPressure`, and `AllNotesOff`, and encodes MIDI `pitch` (`0..=127`) in `channel` for `NoteTimbre` CC74. Valid channel expression or `NoteTimbre` (pitch > 15) returns `AbiStatus::InvalidArg`, latching `self.faulted = true`, and `reset()` silently fails at `instrument.rs:954`, dropping queued note-offs.
   - **Recommended Fix:** Codify per-`kind` `note`/`channel` invariants in `hex-lattice-contract/src/package_abi.rs`, validate per `event.kind` in `hex-device-abi/src/raw.rs:183-184`, and add cross-boundary regression tests.

2. **[P1 Residual RT Contract Violation] `get_state`/`set_state` Still Invoked by `InstalledInstrumentRuntime` (`hex-device-packages`)**
   - **Location:** [crates/hex-device-packages/src/instrument.rs:961-963, 983-988](../crates/hex-device-packages/src/instrument.rs#L961-L963)
   - **Root Cause:** M44 removed control-side allocating `get_state`/`set_state` from `effect.rs`, but `InstalledInstrumentRuntime::reset()` still invokes `inst.set_state(...)` and `copy_history_from()` still invokes `get_state` + `set_state`.
   - **Recommended Fix:** Apply the same RT-safe reset/history contract to `InstalledInstrumentRuntime` as `InstalledEffectRuntime`.

3. **[P1 New Perf Cliff] Mix-Wide Parallel-Wave Bypass on Routed MIDI Processors (`hex-engine`)**
   - **Location:** [crates/hex-engine/src/session_playback/render/compensated/block.rs:197-238](../crates/hex-engine/src/session_playback/render/compensated/block.rs#L197-L238), [playing.rs:300, 402](../crates/hex-engine/src/session_playback/render/playing.rs#L300)
   - **Root Cause:** Introduced in PR `#6646`: whenever any track uses a routed MIDI processor (`self.processor_midi_router.is_some()`), the entire mix skips `try_execute_parallel_wave`, pipelined compensated blocks, and `use_resident_sources`.
   - **Recommended Fix:** Scope serial execution strictly to the MIDI-routed dependency subgraph (or pre-stage routed MIDI events per wave) rather than disabling parallelism mix-wide.

---

## 4. Residual Architectural & Systemic Debt (Next Wave to True A / A+)

While M37–M49 resolved every P0/P1 baseline defect and elevated 25 of 41 components to **A- / A / A+**, a clear second-wave set of structural improvements separates the remaining **B- / B / B+** systems from universal **A / A+**:

1. **Finish Decomposing the Five Hub Crates (`hex-ui`, `hex-engine`, `hex-audio`, `hex-session`, `hex-desktop`):**
   - `hex-ui`: Move actual domain state (not just zero-state `WeakEntity<EditorView>` proxies) out of 71-field `EditorView`; relocate remaining synchronous `std::fs` in [vst3_parameters/cache.rs](../crates/hex-ui/src/editor/device_panel/vst3_parameters/cache.rs) and [log_viewer.rs:483](../crates/hex-ui/src/log_viewer.rs#L483); split 2,103L `device_automation/paint.rs`; replace the last 2 raw `rgba(0x000000e0)` literals and migrate the 1,065 legacy `theme::color()` calls to GPUI `Global` `ActiveTheme` so `LEGACY_THEME_MIRROR` can be deleted.
   - `hex-desktop`: Type `hex-audio`'s plugin/mailbox busy errors to eliminate the remaining **90** string-matched `"native .* is busy"` retries across `native_audio/plugins/`, and extract `native_audio/` into a dedicated host-adapter crate.
   - `hex-engine` & `hex-audio`: Retire `LegacyLinear` (`hex-engine`) and `ActivePublication::Legacy` (`hex-audio`), finish parameter-struct consolidation to clear the remaining 100 (`hex-engine`) + 64 (`hex-audio`) + 53 (`hex-session`) `#[allow]`s, and replace the remaining `thread::sleep` loops (`hex-audio` 14–15, `hex-session` 3–5, `hex-plugin-scan` 5, `hex-clap-scan` 3) with condvar/`poll(2)` wakeups.
   - `hex-session`: Remove the final production `.expect()` at [export_recovery.rs:233](../crates/hex-session/src/export_recovery.rs#L233) and collapse the 55-field `RequestOutcome` pack/unpack boilerplate in `service/worker/dispatch.rs`.
2. **Retire Upstream Fork Debt (`third_party/gpui`, `third_party/cpal`, `Cargo.lock`):**
   - Execute the 4-bucket plan documented in [docs/third-party-alignment.md](./third-party-alignment.md): upgrade `cpal` 0.17.3 → 0.18.x (retiring the upstreamed route-probe patch), upstream or rebase `third_party/gpui` off `0.2.2` (collapsing the 589-line soft-fork and the 76 transitive `Cargo.lock` duplicates), and auto-schedule `cpal`/`gpui` checks in `scripts/hex_ci/plan_policy.py` plus macOS hosted CI.
3. **Deduplicate `hex-warp` & Trim `hex-storage` Legacy Overhead:**
   - Unify the parallel resident vs. sequential warp cores in `hex-warp` (~10K LOC across `beats`/`granular`/`spectral`).
   - Replace `hex-storage`'s 140-line manual `document.version < X` gates in `schema/manifest/codec.rs` with `SCHEMA_FEATURES`-driven checks and replace `device_packages/catalog.rs`'s 100 ms `yield_now()` spin with bounded backoff.

---

## 5. Conflicts, Drift & Rule/Doc Discrepancies (Before → After)

| Area | Baseline (`8d346fbe6`) | Post-M49 (`093050273`) |
|---|---|---|
| **UI Style Guard** | **FAILING (exit 1)** across 6 false positives | **PASSING (exit 0)** with token-aware scanner + `.github/workflows/preflight.yml`. |
| **Device Layout Guard** | Blind to `device_panel/` subdirs; 2 hardcoded colors | **PASSING (exit 0)** recursively scanning `device_panel/**`; *2 raw `rgba(0x000000e0)` remain outside `device_panel/` (`track_lane_canvas.rs:390`, `clip_paint.rs:111`).* |
| **`hex-ui` Boundary** | Detached threads & `std::fs` in recording/project-dir | Recording/overrange/project-dir relocated; *residual `std::fs` remains in `vst3_parameters/cache.rs` & `log_viewer.rs:483`.* |
| **`hex-audio` Boundary** | 3,318 LOC of unwired external device DSP | **RESOLVED** (deleted cleanly). |
| **Max Sample Rate** | Undocumented 384 kHz vs 192 kHz conflict | **Explicitly codified** in `hex-lattice-contract`; *14 `hex-devices` files still write raw `(8_000..=192_000)` literals.* |
| **GPUI Patch Scope** | `AGENTS.md` understated 587-line fork | **RESOLVED** (`AGENTS.md` & [docs/third-party-alignment.md](./third-party-alignment.md) accurately reflect scope). |
| **GitHub Repo Metadata** | `AGENTS.md` listed `PORTALSURFER/hex` | **RESOLVED** in `AGENTS.md`; *2 minor stale URLs remain in `docs/cloud-environment.md:3` & `docs/test-builds.md:39`.* |
| **Excluded `third_party/` Checks** | Skipped by workspace lints/tests | **RESOLVED** (`scripts/check-third-party.py` passes all 5 excluded crates). |
| **Engineering Checkpoint** | 733 commits stale | **Caught up to M48** (`ceb7dc99e`, 3 commits behind `093050273`). |

---

## 6. Code Quality & Static Hygiene Profile (`093050273`)

### Verified Strengths
- **Zero workspace `unsafe`:** `unsafe_code = "forbid"` enforced across **37 / 37** workspace crates (`scripts/check-architecture.py` passes).
- **Near-zero production panics:** Down to **1** runtime production `.expect()` across **927,377 production LOC** ([export_recovery.rs:233](../crates/hex-session/src/export_recovery.rs#L233), formatting into a `String`).
- **Zero comment debt:** `0` `TODO`/`FIXME`/`HACK`/`XXX` markers in production Rust; `0` bare `except:` clauses across 18.7K LOC of Python scripts; `0` production `exec(compile(...))` in `scripts/`.
- **High test investment & fast leaf boundaries:** **910,422 test LOC** (`0.98×` prod ratio across 3,837 files) with sub-second leaf unit suites (`hex-dsp` 0.04s, `hex-tuning` 0.01s, `hex-plugin-state` 0.08s, `hex-ui-model` 0.16s) and passing `allocation-probe` & `check-third-party.py` suites.

### Remaining Quantitative Code Smells (`093050273`)
- **406 production `#[allow(...)]` suppressions** (down from 599, **-32.2%**):
  - `clippy::too_many_arguments`: **272** (down from 442; concentrated in `hex-engine` 93, `hex-ui` 43, `hex-session` 43, `hex-audio` 20, `hex-desktop` 15, `hex-plugin-host` 14)
  - `dead_code`: **40** (down from 43)
  - `clippy::result_large_err`: **35** (down from 43; `hex-audio` 19, `hex-session` 9)
  - `clippy::large_enum_variant`: **28** (`hex-audio` 12, `hex-session` 4, `hex-engine` 3)
  - `unused_imports`: **22** (`hex-ui` 12, `hex-stream` 10 newly left after `pub(crate)` narrowing)
- **20 production files > 1,300 non-test LOC:** Led by `hex-ui/src/editor/device_automation/paint.rs` (2,103), `hex-engine/src/session_playback/commands.rs` (1,760), `hex-media/src/verified_stream.rs` (1,678), `hex-ui/src/editor/audio_event_editor/mod.rs` (1,456), `hex-ui/src/editor/recovery.rs` (1,422), `hex-storage/src/lib.rs` (1,420), `hex-storage/src/automation_draft.rs` (1,417), `hex-engine/src/session_playback/foreign_arrangement.rs` (1,414), `hex-plugin-host/src/clap.rs` (1,411), and `hex-session/src/service/diagnostics/summary/command.rs` (1,404).
- **36 production `std::thread::sleep` calls** across 9 crates (`hex-audio` 15, `hex-plugin-scan` 5, `hex-session` 5, `hex-clap-scan` 3, `hex-ui` 3, `hex-plugin-catalog` 2, `hex-desktop` 1, `hex-plugin-host` 1, `hex-scan-supervisor` 1) — down sharply in `hex-desktop` (`20+ → 1`).

---

## 7. Completed Remediation Roadmap Record (M37–M49)

All 13 milestones (**38 Pulse tickets `#15126`–`#15163`**) under Pulse Initiative **#3 (Hex)** were implemented, boundary-verified, and squash-merged to `main` (`8d346fbe6..093050273`):

- **M37** (`#43`): `hex-ui` (`#15126`–`#15129`) — **C- → B-**
- **M38** (`#44`): `hex-audio` (`#15130`–`#15132`) — **C → B**
- **M39** (`#45`): `hex-midi` (`#15133`–`#15134`) — **C+ → A-**
- **M40** (`#46`): `hex-engine` (`#15135`–`#15137`) — **C+ → B**
- **M41** (`#47`): `hex-session` (`#15138`–`#15139`) — **C+ → B**
- **M42** (`#48`): `hex-desktop` (`#15140`–`#15141`) — **C+ → B**
- **M43** (`#49`): Plugin Ecosystem (`#15142`–`#15145`) — `hex-shm-ring` **A**, `hex-scan-supervisor`/`hex-plugin-catalog` **A-**, `hex-plugin-host`/`hex-plugin-worker`/`hex-plugin-scan`/`hex-clap-scan` **B+**
- **M44** (`#50`): Built-In Devices & Lattice (`#15146`–`#15148`) — `hex-lattice-contract` **A**, `hex-lattice` **A-**, `hex-devices` **B+**, `hex-device-abi` **B**, `hex-device-packages` **C+** *(new P1 follow-up)*
- **M45** (`#51`): Persistence & Project Model (`#15149`–`#15151`) — `hex-project` **A-**, `hex-storage` **B+**
- **M46** (`#52`): Media, Library, Streaming, Warping & Export (`#15152`–`#15155`) — `hex-media`/`hex-export` **A**, `hex-pcm`/`hex-library`/`hex-stream` **A-**, `hex-warp` **B+**
- **M47** (`#53`): Support Services, UI Kit, Widgets, Sandbox & CLI (`#15156`–`#15158`) — `hex-diagnostics`/`hex-preferences`/`hex-report`/`hex-widgets`/`hex-cli`/`hex-mts` **A**, `hex-ui-kit` **A-**, `hex-sandbox` **B+**
- **M48** (`#54`): Build/CI Tooling, Vendored Patches & Repo Hygiene (`#15159`–`#15161`) — `scripts/` **A-**, `third_party/gpui` & `cpal` **B-**
- **M49** (`#55`): Core Leaf Crates Polish (`#15162`–`#15163`) — `hex-tuning`/`hex-plugin-state`/`hex-ui-model` **A+**, `hex-dsp` **A**

### Wave 2 Remediation Roadmap (`M51`–`M60`, 25 Boundary-Scoped Tickets `#15170`–`#15194`)

Scheduled in Pulse Initiative **#3 (Hex)** (numbered from `M51` since `M50` tracks Native Multiband Dynamics) to bring every remaining and newly extracted component below **A** cleanly to **A / A+**:

- **M51** (`#57`): Device Packages & C ABI P1 Fixes (`hex-device-packages`, `hex-device-abi`, `hex-lattice-contract`) (C+/B → A/A+) — `#15170`, `#15171`
- **M52** (`#58`): `hex-ui` True State Decomposition & Boundary Hygiene (B- → A/A+) — `#15172`, `#15173`, `#15174`
- **M53** (`#59`): `hex-engine` Parallel MIDI Routing, Modularity & Legacy Cleanup (B → A/A+) — `#15175`, `#15176`, `#15177`
- **M54** (`#60`): `hex-audio` Legacy Lifecycle Retirement, Sleep Removal & Stall Guard (B → A/A+) — `#15178`, `#15179`, `#15180`
- **M55** (`#61`): `hex-session` Dispatch Simplification, Sleep Removal & Hygiene (B → A/A+) — `#15181`, `#15182`
- **M56** (`#62`): `hex-desktop` Typed Plugin Busy Errors & Thin Host Adapter (B → A/A+) — `#15183`, `#15184`
- **M57** (`#63`): `third_party/gpui`, `third_party/cpal` & `Cargo.lock` Upstream Alignment (B- → A/A+) — `#15185`, `#15186`
- **M58** (`#64`): Devices, Plugin Ecosystem & Sandbox Polish (`hex-devices`, `hex-plugin-host/worker/scan`, `hex-clap-scan`, `hex-sandbox`) (B+ → A/A+) — `#15187`, `#15188`, `#15189`
- **M59** (`#65`): Warp Core Unification & Storage Schema/Lock Polish (`hex-warp`, `hex-storage`) (B+ → A/A+) — `#15190`, `#15191`
- **M60** (`#66`): Final A- to A/A+ Polish Across Theme, Leaf Crates, Lattice, Library & CI Tooling (`hex-ui-kit`, `hex-stream`, `hex-midi`, `hex-pcm`, `hex-library`, `hex-project`, `hex-lattice`, `hex-plugin-catalog`, `hex-media`, `scripts/`) (A- → A/A+) — `#15192`, `#15193`, `#15194`
