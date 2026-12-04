# Hex Quality & Architecture Analysis Report (2026-12-04)

**Audited Revision:** `8d346fbe6` (`main`, 2026-12-04)  
**Scope:** All **34 workspace crates** (~939K production LOC / ~1.12M test LOC across 4,448 Rust files), **9 excluded `third_party/*` crates**, **34 build/CI Python scripts** (17.4K LOC), and repository rules/tooling.  
**Overall System Grade:** **B-** *(Extraordinary low-level safety discipline—zero workspace `unsafe`, virtually zero production panics, strong allocation-probe testing—increasingly strained by rapid feature velocity, god-object sprawl, critical unguarded edge bugs, and growing architectural/tooling debt.)*  
**Remediation Tracking:** Live Pulse Initiative #3 (**Hex**), Milestones `M37`–`M49` (`https://pulse.iocore.dev/`).

---

## 1. Executive Summary

Hex demonstrates unusually high engineering rigor in its foundations: across **939,000 lines of production Rust**, `unsafe_code = "forbid"` is enforced across all 34 workspace crates, there are **zero `TODO`/`FIXME`/`HACK` markers**, **virtually zero runtime `.unwrap()`/`panic!` paths** (only 2 minor `.expect()` calls across the entire production codebase), and over **1.12M lines of tests** (`1.19×` test-to-production ratio) including deterministic allocation probes.

However, at ~360+ commits/day velocity (733 commits in just the 2 days since the last `.engineering/` checkpoint), structural entropy and concrete high-severity defects have accumulated in several critical areas:

> [!CAUTION]
> **Five Immediate High-Severity Findings Verified on `main` (`8d346fbe6`):**
> 1. **Production Data Loss on macOS OS Quit / Dock Quit (`hex-ui`):** [close.rs](../crates/hex-ui/src/editor/close.rs#L222-L233) checks `window.root::<EditorView>()`, but production windows mount `EditorWindowRoot` ([mod.rs](../crates/hex-ui/src/editor/mod.rs#L604)). Every OS/Dock Quit silently skips unsaved-project prompts and terminates immediately.
> 2. **Real-Time Callback Contract Violation (`hex-devices`):** [effect.rs](../crates/hex-devices/src/installed_package/effect.rs#L443-L539) calls control-side (allocating) `get_state`/`set_state` on **every audio callback block** inside `begin_block`/`commit_block`/`rollback_block`/`reset`, and leaves dry unprocessed audio on multi-chunk faults.
> 3. **Multiple RT-Safety & Concurrency Bugs in MIDI Output (`hex-midi`):** `OutputProducer` is `Sync` while taking `&self` on an SPSC ring (slot corruption), calls OS `Thread::unpark()` inside the audio callback, suffers a TOCTOU cross-port bleed race, and has an ARM64 Store-Load lost-wake + 500 ms command stall ([queue.rs](../crates/hex-midi/src/output/queue.rs#L178-L267), [worker.rs](../crates/hex-midi/src/output/worker.rs#L444-L486)).
> 4. **Native C++ UB, IPC Security & Privacy Bugs:** C++ pointer UB in [macos_instance_worker.mm](../crates/hex-plugin-scan/native/macos_instance_worker.mm#L125); multi-`SCM_RIGHTS` toggle bypass in [hex-shm-ring/src/raw.rs](../third_party/hex-shm-ring/src/raw.rs#L465-L475); hash-then-stat TOCTOU in [fingerprint.rs](../crates/hex-plugin-catalog/src/fingerprint.rs#L207-L210); curl config injection surface & macOS hostname / mid-line `Authorization:` redaction gaps in `hex-report`.
> 5. **47–100 Track Performance Cliffs & Broken CI Guard on `main`:** `hex-engine` runs O(T × B) per-block automation scans and disqualifies parallel waves on any automated track, live drag, or `>128` tasks ([parallel_wave.rs](../crates/hex-engine/src/session_playback/render/compensated/block/parallel_wave.rs#L43-L160)); `hex-audio`'s `AudioWorkerPool` can permanently strip a track's DSP chain on transient stall; and `scripts/check-ui-style.py` is **currently failing (exit 1)** on `main` across 6 false positives from 4 merged PRs.

### Grade Distribution Across 37 Audited Components

| Tier | Grade | Components |
|---|---|---|
| **Exemplary** | **A+ / A** | `hex-text` (A+), `hex-dsp` (A), `hex-tuning` (A), `hex-plugin-state` (A), `hex-ui-model` (A) |
| **Strong** | **A- / B+** | `hex-media` (A-), `hex-diagnostics` (A-), `hex-mts` (A-), `hex-lattice-contract` (A-), `hex-widgets` (A-), `hex-preferences` (B+), `hex-stream` (B+), `hex-warp` (B+), `hex-export` (B+), `hex-lattice` (B+), `hex-plugin-host` (B+), `hex-cli` (B+), `third_party/hex-shm-ring` (B+) |
| **Solid w/ Notable Debt** | **B / B-** | `hex-project` (B), `hex-ui-kit` (B), `hex-sandbox` (B), `third_party/hex-device-abi` (B), `hex-storage` (B-), `hex-library` (B-), `hex-report` (B-), `hex-devices` (B-), `hex-scan-supervisor` (B-), `hex-plugin-catalog` (B-) |
| **Needs Focused Attention** | **C+ / C / C-** | `hex-session` (C+), `hex-midi` (C+), `hex-engine` (C+), `hex-plugin-scan` (C+), `hex-clap-scan` (C+), `hex-desktop` (C+), `hex-audio` (C), `scripts/` Build & CI Tooling (C), `third_party/gpui` & `cpal` Patch Layer (C), `hex-ui` (C-) |

---

## 2. Complete Graded Component Matrix

### A. Audio, DSP, Engine, Streaming & Export

| Component | Prod LOC | Grade | Key Strengths | Primary Issues Requiring Attention |
|---|---:|:-:|---|---|
| `hex-dsp` | 7,487 | **A** | Zero deps, zero panics/allocs, NEON-friendly SoA, ADAA 8×, subnormal flushing. | `SvfSection` ([svf.rs](../crates/hex-dsp/src/svf.rs#L76-L125)) & `Biquad` ([biquad.rs](../crates/hex-dsp/src/biquad.rs#L418-L445)) lack NaN state-poison guards; `KaiserSincBank::shared()` lazy ~0.5 MB `OnceLock`; vestigial `warm_ln_cosh_table()`. |
| `hex-tuning` | 1,472 | **A** | Pure zero-dep math, strict validation, bounded `.scl`/`.kbm`/Freqs codecs. | `Analysis::new` recomputes `powf(1.15)` up to 72k times ([analysis.rs](../crates/hex-tuning/src/analysis.rs#L135)); unbounded extreme upper-key Hz in `Scale::frequency`. |
| `hex-mts` | 612 | **A-** | Clean worker lifecycle, testable `Transport` trait, strict race checks. | `Handle::disable` omits `state.shutdown` check ([lib.rs](../crates/hex-mts/src/lib.rs#L319-L335)); `Handle::enable` mutates before fallible `checked_add` ([lib.rs](../crates/hex-mts/src/lib.rs#L243-L265)). |
| `hex-stream` | 12,444 | **B+** | Exemplary RT endpoint (O(1) intrusive LRU, open-addressed hash, 0 allocs/locks, adaptive condvar). | 1,402-LOC monolithic [readiness.rs](../crates/hex-stream/src/runtime/readiness.rs); 65+ exported types tightly coupled to `hex-audio`; `lookahead_depth` counts extents instead of distinct sources. |
| `hex-warp` | 12,466 | **B+** | Strict `try_reserve_exact` memory/work caps, cooperative cancel, zero unwraps. | Parallel resident vs sequential codebases across all 3 warp modes (`beats_sequential.rs` 1,126 LOC); duplicates `hex-dsp` Bessel/window/sinc math ([tables.rs](../crates/hex-warp/src/resample/tables.rs#L7-L130)). |
| `hex-export` | 9,791 | **B+** | Atomic staging, deterministic TPDF dither, LPT-affinity `OfflineWaveExecutor`. | Production `.expect()` + temp-file leak on metadata error ([stems.rs](../crates/hex-export/src/stems.rs#L207-L209)); silent task skip on uniform-clock overflow ([wave_pool.rs](../crates/hex-export/src/wave_pool.rs#L181-L220)); duplicates `hex-dsp` true-peak FIR. |
| `hex-midi` | 5,657 | **C+** | Priority note-off ring, `ActiveNoteLedger`, clean MPE framing. | **Multiple bugs:** SPSC `&self` race on `Sync` `OutputProducer`, `Thread::unpark()` syscall in RT callback, TOCTOU cross-port bleed, ARM64 lost-wake + 500 ms stall, CoreMIDI IPC on every burst, all-or-nothing discovery failure. |
| `hex-engine` | 137,721 | **C+** | Zero-alloc RT render loop, exact latency compensation math, 199K test LOC. | **92-field `SessionPlayback` god struct** (191 files, 122K LOC), 156 `#[allow]` (149 `too_many_arguments`); **47–100 track performance cliffs** in `parallel_wave.rs` & `playing.rs`; leaky UI metadata proxy (`lib.rs`, `computer_keyboard/` 8.9K LOC); dual legacy `linear_runtime`. |
| `hex-audio` | 70,025 | **C** | Allocation-probed core callback, `NativeCallbackOwner` teardown, out-of-band Stop. | **Triplicated publication lifecycles** (`Legacy`/`Candidate`/`Eligible`); 58-prod-field `Callback` god struct; **3,318 LOC of unwired boundary-violating device modules** with 6 callback drop hazards; fragile `AudioWorkerPool` (permanent DSP chain loss on stall, non-macOS mutex, MPMC cache bouncing); silent plugin MIDI note-off drops. |

### B. Project Model, Session, Persistence, Media & Support

| Component | Prod LOC | Grade | Key Strengths | Primary Issues Requiring Attention |
|---|---:|:-:|---|---|
| `hex-text` | 134 | **A+** | Zero deps, zero clones/panics/allows, exhaustive Unicode + protocol-char tests. | None critical (model leaf crate). |
| `hex-media` | 11,990 | **A-** | Defensive WAV/RF64/AIFF/FLAC parsing, `try_reserve_exact`, SHA-256 page-verified random access. | Depends on `hex-engine` only for PCM types (forcing `hex-library` to duplicate a 691-LOC header parser); `FloatFiniteScanner` skips IEEE-float AIFF; 7 `too_many_arguments`. |
| `hex-diagnostics` | 2,204 | **A-** | Bounded async log ring, pre-lock bounding, symlink-safe rotation, causal report slicer. | Buffers up to 32 MiB of raw segments before gzipping ([report.rs](../crates/hex-diagnostics/src/report.rs#L97-L115)); duplicates platform app-support path logic with `hex-preferences` & `hex-report`. |
| `hex-preferences` | 2,767 | **B+** | Zero hex deps, atomic temp+sync+rename, non-UTF-8 path preservation. | Monolithic 1,456-LOC [browser_places.rs](../crates/hex-preferences/src/browser_places.rs) with `pub vst3_scan_sources` bypassing validation; missing `O_NOFOLLOW` in `storage.rs`; `DOCUMENT_VERSION = 1` + `deny_unknown_fields` forward-compat hazard. |
| `hex-project` | 58,982 | **B** | Narrow 3-crate fan-out, zero prod panics, transactional `StagedProjectHistory`, CoW on tracks/session. | **~283-variant flat `Command` god enum** ([command.rs](../crates/hex-project/src/edit/command.rs#L58-L1644)); 2,886-LOC [automation.rs](../crates/hex-project/src/time_range/automation.rs); `returns` and `main_devices` lack CoW `Arc` sharing (deep-cloned on every edit/drag). |
| `hex-library` | 4,679 | **B-** | Zero hex deps, bounded scans, macOS `openat`/TCC exclusion, binary catalog. | Highest git churn in repo (1,609-LOC [catalog.rs](../crates/hex-library/src/catalog.rs)); duplicates 691-LOC WAV/AIFF/FLAC header parser (missing A-law/mu-law/ADPCM); O(N) tag scans; missing `O_NOFOLLOW` & stale v3 doc comment in `database.rs`. |
| `hex-report` | 1,345 | **B-** | Stdin curl config (no argv tokens), `0600` config check, clean `ReportTransport` trait. | **Security & privacy gaps:** curl config `\n`/`\r` injection surface (`pub url`, `$TMPDIR` `body_path_str`), unbounded curl stdout/stderr, zombie child on write error; macOS GUI hostname never redacted; mid-line `Authorization:` not scrubbed; unbounded outbox growth. |
| `hex-storage` | 38,442 | **B-** | Rock-solid atomic `.hex-recovery`, chained SHA-256 `automation_draft`, APFS clones, 0 prod panics. | **Triple full-document JSON parse on load**; `FileToken` pins up to 512 MiB raw bytes in RAM; **137 schema versions** with 20+ level stacked JSON-`Value` legacy encoder tower + copy-pasted 12-version lists; blocking `lock_exclusive` on read-only `device_packages::list()`. |
| `hex-session` | 76,816 | **C+** | 115K test LOC, strong prepare-before-commit discipline, consistent poison recovery. | **Confirmed bugs:** asymmetric pre-dispatch refusal receipts dropping `GestureAck`/reply channels ([dispatch.rs](../crates/hex-session/src/service/worker/dispatch.rs#L253-L354)); missing RAII guard on `PreviewSources.loading`; wrong `max_concurrency` on partial bounce spawn; swallowed `append_notice_durable` error. **Sprawl:** 9-crate fan-out, 41-field `WorkerState`, 1,366-LOC `GestureMachine`, 80 `#[allow]`s. |

### C. Built-In Devices, Lattice, Plugins & Sandbox

| Component | Prod LOC | Grade | Key Strengths | Primary Issues Requiring Attention |
|---|---:|:-:|---|---|
| `hex-plugin-state` | 1,441 | **A** | Pure codec, zero deps beyond contract, zero panics/allows, lossless unknown envelope preservation. | `.vstpreset` lacks pairwise chunk-overlap validation ([vstpreset.rs](../crates/hex-plugin-state/src/vstpreset.rs#L267-L297)); 100% VST3-specific despite generic name. |
| `hex-lattice-contract` | 3,263 | **A-** | Zero workspace deps, zero allows, strict validation and C ABI v1 spec. | `ParameterDescriptor::label: &'static str` forces dynamic packages to degrade unknown labels to `"param_N"`; `384_000` Hz limit conflicts with devices' `192_000`. |
| `hex-lattice` | 32,390 | **B+** | Strong transactional RT discipline, zero panics, sound foreign-automation retention. | Wide ~200-symbol root export surface; 1,000+ LOC modules (`modulation.rs`, `modulation_runtime.rs`, `instrument_outputs.rs`). |
| `hex-plugin-host` | 12,622 | **B+** | Formally sound 3-state lock-free worker wakeup, strict framing, strong custody model. | `source.rs:18` follows symlinks (drifting from `hex-plugin-catalog`); `lease.rs:102` drops RT `deadline::Permit` on reap timeout; 1 ms sleep-based `pause()`. |
| `hex-sandbox` | 6,095 | **B** | Cleanly isolated from audio/session, adheres to font/lowercase/titlebar rules. | Covers only 8 of 51+ built-in devices (`gallery.rs`); theme toggle skips `Gallery` ([sandbox.rs](../crates/hex-sandbox/src/sandbox.rs#L114-L132)); 701-LOC parallel EQ controller; 1,100-LOC `sample.rs`. |
| `hex-devices` | 105,350 | **B-** | Rich DSP catalog, `flush_quiet` hygiene, zero prod panics. | **CRITICAL RT bug:** `installed_package/effect.rs` calls allocating `get_state`/`set_state` every callback block + partial-chunk dry-audio leak; 97–101 `#[allow]`s; 5× duplicated twin-ring buffers; 15× duplicated `MAX_SAMPLE_RATE`; `dlopen` package host inside DSP crate. |
| `hex-scan-supervisor` | 1,554 | **B-** | Centralizes framing & `poll(2)` supervision, zero allows. | Empty-input no-EOF hang ([unix.rs](../crates/hex-scan-supervisor/src/unix.rs#L222-L240)); hardcoded `stdin_cancelled(true)`; `file_bytes` symlink TOCTOU; `into_bytes` skips overflow check; `thread::sleep` in reap/kill. |
| `hex-plugin-catalog` | 3,070 | **B-** | Atomic temp+fsync+rename publication, clean cancellation state machine. | **Hash-then-stat fingerprint TOCTOU** ([fingerprint.rs](../crates/hex-plugin-catalog/src/fingerprint.rs#L207-L210)); `pop_first()` eviction thrashing; misleading `fs2` error mapping; 10 ms sleep polling per VST3; dropped CLAP durability warning. |
| `hex-plugin-scan` | 3,685 (+~6K C++) | **C+** | Bounded offline scanning & crash isolation. | **Severely misnamed/overloaded** (hosts entire 2,062-LOC live VST3 instance/editor/SHM worker); **C++ UB** at [macos_instance_worker.mm](../crates/hex-plugin-scan/native/macos_instance_worker.mm#L125); SHM `POLLHUP` handshake bug & non-atomic `memcpy` in [macos_instance_shm.hpp](../crates/hex-plugin-scan/native/macos_instance_shm.hpp#L143). |
| `hex-clap-scan` | 3,352 (+C++) | **C+** | Clean bounded offline protocol. | Heavy duplication (**2 own Mach-O parsers**, copy-pasted folder traversal & `Receipt`); missing `EINTR` retry in [probe.cpp](../crates/hex-clap-scan/native/probe.cpp#L78); rejects macOS `/tmp`/`/var` symlink ancestors. |

### D. UI, Widgets, Desktop, CLI, Native Third-Party & Tooling

| Component | Prod LOC | Grade | Key Strengths | Primary Issues Requiring Attention |
|---|---:|:-:|---|---|
| `hex-ui-model` | 10,477 | **A** | Zero GPUI deps, only `hex-project`, 0 prod panics/allows, `<1s` pure unit tests. | Oversized `midi_group_drag.rs` (1,425 LOC) & `midi_scene.rs` (891 LOC); should absorb more pure state machines from `hex-ui`. |
| `hex-widgets` | 18,637 | **A-** | Zero hex deps, 0 prod panics, strong pointer-capture/IME/a11y contracts, bounded caches. | Large files (`numeric.rs` 1,320L, `text_input.rs` 1,302L, `spectrum_plot.rs` 1,270L); duplicated text-edit/IME core across `text_input` & `numeric_control`. |
| `hex-cli` | 1,606 | **B+** | Clean canonical streamed export & protected-path refusal, 0 prod panics. | Invalid `--tracks`/`--returns`/`--stems` IDs return exit 1 instead of usage exit 2; `SIGINT`/`SIGTERM` not installed during decode/prepare or `render-project`; legacy `render-wav` path. |
| `hex-ui-kit` | 2,834 | **B** | Compact shared theme/chrome seam between `hex-ui` and `hex-sandbox`. | Depends on `hex-devices` solely for 386-LOC GPUI-free `eq_panel/`; `thread_local! { ACTIVE_THEME }` instead of GPUI `Global`; 1,270-LOC `theme.rs`. |
| `hex-desktop` | 28,844 | **C+** | Clean `main.rs` startup/panic-hook/ordered teardown, 0 prod panics. | **Bloated 32.6K-LOC `native_audio/`** absorbing VST3/resident orchestration; **20+ `thread::sleep(1..5ms)` loops** blocking `hex-session` worker; **unbounded `Receipt::Applying` loop** in `confirm_tempo_cut`; string-matched `"native ... is busy"` retries. |
| `hex-ui` | 248,678 | **C-** | Strong 60 Hz `PlaybackOverlayView` isolation, `TrackHeaderCache`, `TrackLaneCanvas` LOD, bounded `WaveformDetailCache`, 0 prod panics. | **CRITICAL P0 data loss on macOS OS/Dock Quit** ([close.rs](../crates/hex-ui/src/editor/close.rs#L222-L233)); **98-field `EditorView` god object** + 16 hex deps; detached OS threads & `std::fs` I/O (`sample_recorder.rs`, `audio_recording/`); paint-time `cx.notify()` cascade (`device_automation/paint.rs`); 35+ manual pending-edit fields; 2 hardcoded `rgba(0x00000077)` colors. |
| `third_party/hex-shm-ring` | 1,223 | **B+** | Atomic-only anti-aliasing SHM, 128 B Apple Silicon cache-line alignment, immediate `shm_unlink`. | Multi-`SCM_RIGHTS` toggle bug ([raw.rs](../third_party/hex-shm-ring/src/raw.rs#L465-L475)); uncoalesced Mach semaphore wakeup storms; missing Linux `F_SEAL_SHRINK`. |
| `third_party/hex-device-abi` | 736 | **B** | Narrow `dlopen`/vtable isolation, zero-alloc process wrapper, NaN output silencing. | No post-entry `struct_size` re-check; `set_state`/`get_state` ignore `max_state_bytes`; unvalidated event offsets/input PCM; 7 manual `dlclose` branches; no RT-drop guard. |
| `third_party/gpui` & `cpal` patches | Vendored | **C** | Meticulous SHA-256 provenance tracking & automated patch guards. | `third_party/gpui` has grown into a **587-line, 35+ patch soft-fork of `gpui 0.2.2`** (severe upstream upgrade lock-in); `third_party/cpal` serves as an excluded macOS Mach/CoreAudio escape hatch outside workspace lints/tests. |
| `scripts/` Build & CI Tooling | 17,383 (Py) | **C** | `check-architecture.py`, `check-gpui-patch.py`, `check-device-layout.py` enforce valuable invariants; 0 bare `except:` clauses. | **`check-ui-style.py` failing on `main` (6 false positives)** + leaky 450-line variable-name allowlist; 8K LOC monolithic `local-ci.py`/`ci_plan.py`/`hex-test-build.py` using `exec(compile(...))` self-re-execution; `check-device-layout.py` blind to subdirectories; no hosted CI gate so red PRs merge to `main`. |

---

## 3. Critical & High-Severity Bugs (Verified)

### P0 — Data Loss, Real-Time Violations & Memory/Concurrency Safety

1. **macOS OS Quit / Dock Quit / Logout Silently Discards Unsaved Projects (`hex-ui`)**
   - **Location:** [close.rs:222-233](../crates/hex-ui/src/editor/close.rs#L222-L233) vs [mod.rs:601-605](../crates/hex-ui/src/editor/mod.rs#L601-L605)
   - **Root Cause:** Production windows wrap `EditorView` inside `EditorWindowRoot`. While [dialogs.rs:43-48](../crates/hex-ui/src/editor/dialogs.rs#L43-L48) handles both roots, `install_quit_gate` calls `window.root::<EditorView>().flatten()` only, which **always returns `None` in production**, immediately invoking `quit_confirmed(cx)` without saving, prompting, or running close preflight. Missed by `close/window_tests.rs` because tests mount bare `EditorView`.
   - **Fix:** Unwrap `EditorWindowRoot` via a shared helper matching `dialogs.rs`, and update `close/window_tests.rs` to mount `EditorWindowRoot`.

2. **Allocating `get_state`/`set_state` Called Every Audio Callback Block + Dry Audio Leak (`hex-devices`)**
   - **Location:** [effect.rs:443-539](../crates/hex-devices/src/installed_package/effect.rs#L443-L539)
   - **Root Cause:** `hex-lattice-contract` explicitly specifies `get_state`/`set_state` as control-thread operations permitted to allocate, yet `InstalledEffectRuntime` calls `sync_instance` inside `begin_block`, `commit_block`, `rollback_block`, and `reset` on every callback block. Additionally, if `frames.len() > 512` and chunk `k` faults ([effect.rs:494-498](../crates/hex-devices/src/installed_package/effect.rs#L494-L498)), `chunk.fill([0.0; 2]); return;` leaves chunks `k+1..` containing raw unprocessed input audio.
   - **Fix:** Remove `get_state`/`set_state` from RT callbacks (either require deterministic replay/snapshot ABI or opt packages out of speculative rollback), and zero the entire remaining buffer slice on fault.

3. **Four Concurrency & Real-Time Safety Bugs in MIDI Output Handoff (`hex-midi`)**
   - **SPSC Data Corruption:** [output/queue.rs:183-245](../crates/hex-midi/src/output/queue.rs#L183-L245) — `OutputProducer` is `Sync` and takes `&self` on `try_send`, permitting concurrent calls into an SPSC `OutputRing::push` (`tail.load`/`slots[tail].write`/`tail.store`).
   - **OS Syscall on Audio Callback:** `try_send` and `request_stop` call `OutputWake::unpark_if_parked()` → `Thread::unpark()` ([queue.rs:31-37, 226-264](../crates/hex-midi/src/output/queue.rs#L31-L37)) despite documenting wait-free, no-OS-I/O guarantees; final `Arc<SharedOutputHandoff>` drop can also deallocate both rings on the audio thread.
   - **TOCTOU Cross-Activation MIDI Bleed:** `try_send` validates `active_activation` before `normal.push`, racing with worker `discard_all()` + port reconnect ([worker.rs:318-337](../crates/hex-midi/src/output/worker.rs#L318-L337)).
   - **ARM64 Lost Wake & 500 ms Command Stall:** [worker.rs:478-486](../crates/hex-midi/src/output/worker.rs#L478-L486) uses `Release` store followed by `Acquire` load (Store-Load reorderable on ARM64) and fails to re-check the `requests` channel before `park_timeout(500ms)`.

4. **C++ Undefined Behavior & Shared-Memory Handshake Bugs (`hex-plugin-scan/native`, `hex-shm-ring`)**
   - **C++ UB:** [macos_instance_worker.mm:125](../crates/hex-plugin-scan/native/macos_instance_worker.mm#L125): `config.root.c_str() + config.root.find_last_of('/') + 1` computes out-of-bounds `c_str() + SIZE_MAX` if `config.root` lacks `'/'`.
   - **Multi-`SCM_RIGHTS` Validation Bypass:** [hex-shm-ring/src/raw.rs:465-475](../third_party/hex-shm-ring/src/raw.rs#L465-L475) resets `extracted = None; valid_cmsg = false` on a 2nd header, so a **3rd** 1-fd `SCM_RIGHTS` header flips `valid_cmsg` back to `true`.
   - **SHM Handshake & Non-Atomic Reads:** [macos_instance_shm.hpp:143, 199-223](../crates/hex-plugin-scan/native/macos_instance_shm.hpp#L143) rejects `POLLIN | POLLHUP` before draining the fd, reloads worker-owned sequence numbers from shared memory without overflow checks, and uses non-atomic `std::memcpy` on `MAP_SHARED` pages.

### P1 — Hang, State-Machine, Security & Privacy Defects

5. **Asymmetric Pre-Dispatch Refusal Receipts Can Wedge UI Gestures (`hex-session`)**
   - [dispatch.rs:253-354](../crates/hex-session/src/service/worker/dispatch.rs#L253-L354): `sampler_refusal` omits `gesture_ack`/`gesture_protocol_ack`, `tuning_library`, and drops `PreparePausedInputMonitor`'s reply channel; `barrier_failure` omits `computer_keyboard_complete`, `restore_complete`, and `stopped_playback_restore_complete`; `save_matches` drops `SaveCommittedParameterCopy`'s reply channel.
6. **Permanent DSP Chain Loss on Transient Worker Stall (`hex-audio`)**
   - [worker_pool/executor.rs:169-211](../crates/hex-audio/src/worker_pool/executor.rs#L169-L211): Breaking out on `stall_budget` while a worker holds a track's `Box<WaveTaskSlot>` replaces that track's runtime with `NativeRuntimeChain::empty()`, permanently stripping DSP and wedging `Arc::get_mut(&mut self.clock)`.
7. **Unbounded `Receipt::Applying` Loop in `confirm_tempo_cut` (`hex-desktop`)**
   - [resident/confirm.rs:157-193](../crates/hex-desktop/src/native_audio/resident/confirm.rs#L157-L193): Timeout only guards `Receipt::Pending`; `Receipt::Applying` spins forever if audio stalls without `OutputClosed`.
8. **Missing RAII Guard on `PreviewSources.loading` & Wrong Bounce `max_concurrency` (`hex-session`)**
   - [browser_preview.rs:271-319](../crates/hex-session/src/service/browser_preview.rs#L271-L319) can deadlock future previews for a path on unwind; [arrangement_bounce/parallel.rs:397](../crates/hex-session/src/arrangement_bounce/parallel.rs#L397) uses requested `workers` instead of `spawned_workers`.
9. **Security & Privacy Gaps in Bug Reporting (`hex-report`) & Plugin Fingerprinting (`hex-plugin-catalog`)**
   - [hex-report/src/transport.rs:94-146](../crates/hex-report/src/transport.rs#L94-L146) & [config.rs:19](../crates/hex-report/src/config.rs#L19): `escape_curl_config_value` omits `\n`/`\r`/`\0` (affecting `pub url` and `$TMPDIR` `body_path_str`), `wait_with_output()` buffers unbounded stdout/stderr, and early error leaks a zombie child.
   - [hex-report/src/redact.rs:58-63, 351-373](../crates/hex-report/src/redact.rs#L58-L63): Never queries `gethostname` (so macOS GUI LaunchServices hostname is never redacted), misses mid-line `Authorization: Basic/Token` headers, and leaves non-zero `log_line_count` when `log_gz_base64` drops to `None`.
   - [hex-plugin-catalog/src/fingerprint.rs:207-210](../crates/hex-plugin-catalog/src/fingerprint.rs#L207-L210): Hashes file first, then records `stat` metadata—a modification in between permanently caches the old SHA-256 against the new file's `stat`.
10. **Silent Callback Overflow Drops & Unwired Boundary-Violating Modules (`hex-audio`)**
    - [plugin_effects/segment.rs:324-328](../crates/hex-audio/src/plugin_effects/segment.rs#L324-L328) silently drops plugin MIDI output (including Note-Offs) on ring overflow; [foreign_parameter_delivery/editor.rs:351](../crates/hex-audio/src/foreign_parameter_delivery/editor.rs#L351) silently drops abort receipts; 6 `let _ = self.retire_tx.push(...)` sites in unwired `external_audio_effect.rs` / `external_instrument.rs` / `hardware_send_return.rs` drop heap structs on callback overflow.
11. **Scanner Supervisor & Offline Probe Edge Bugs (`hex-scan-supervisor`, `hex-clap-scan`)**
    - [hex-scan-supervisor/src/unix.rs:222, 240](../crates/hex-scan-supervisor/src/unix.rs#L222-L240) never closes write half when `input.is_empty()` (hanging EOF-waiting children); [probe.cpp:78](../crates/hex-clap-scan/native/probe.cpp#L78) lacks `EINTR` retry.

---

## 4. Systemic Architecture Issues & Performance Cliffs

```mermaid
flowchart TD
    UI["hex-ui (249K LOC, 16 deps, 98-field EditorView)"]
    DESK["hex-desktop (32.6K LOC native_audio, 20+ sleep loops)"]
    SESS["hex-session (77K LOC, 9 deps, 41-field WorkerState)"]
    AUD["hex-audio (70K LOC, 3 pub lifecycles, 58-field Callback)"]
    ENG["hex-engine (138K LOC, 92-field SessionPlayback)"]
    STOR["hex-storage (38K LOC, 137 schemas, 3x JSON parse)"]
    PROJ["hex-project (59K LOC, 283-variant Command)"]
    MED["hex-media (12K LOC)"]
    LIB["hex-library (4.7K LOC, dup 691L parser)"]
    DEV["hex-devices (105K LOC, 5x dup rings)"]
    PSCAN["hex-plugin-scan (scanner + live VST3 worker)"]

    UI --> SESS
    UI --> AUD
    UI --> ENG
    UI --> LIB
    DESK --> UI
    DESK --> SESS
    DESK --> AUD
    SESS --> STOR
    SESS --> ENG
    SESS --> MED
    SESS --> PROJ
    AUD --> ENG
    AUD --> PSCAN
    MED -->|"leaky PCM dep"| ENG
    ENG --> DEV
    ENG --> PROJ
```

### 4.1 Five Monolithic "God Hubs" Driving Cognitive Load & Compile Latency
1. **`EditorView` (`hex-ui`, 249K prod LOC, 16 `hex-*` deps):** 98 direct fields + ~160 fields in `domains.rs` + `DevicePanelState` (1,186 LOC) + `BrowserState`. Also directly spawns detached OS threads and performs `std::fs` I/O ([sample_recorder.rs:319,400,563](../crates/hex-ui/src/editor/sample_recorder.rs#L319), [audio_recording.rs:286](../crates/hex-ui/src/editor/audio_recording.rs#L286), [project_directory.rs:68](../crates/hex-ui/src/editor/project_directory.rs#L68)), bypassing `hex-desktop`'s ordered shutdown.
2. **`SessionPlayback` (`hex-engine`, 138K prod LOC):** 92 fields across 191 files (122K LOC), with 12 duplicated `*_scratch` rollback fields and 11 parallel detached-tail vectors, forcing `std::mem::take` borrow workarounds and **149 `#[allow(clippy::too_many_arguments)]`**.
3. **`prepared::Callback` & Triplicated Publication (`hex-audio`, 70K prod LOC):** 58 prod fields (+12 test fields) all `pub(in crate::prepared)`, maintaining **three simultaneous publication lifecycles** (`Legacy`, `Candidate`, `Eligible`) with dual deferred slots and asymmetric teardown.
4. **`hex-session` Service Worker (77K prod LOC, 9 `hex-*` deps):** 41-field `WorkerState`, 1,366-LOC 8-family `GestureMachine`, and 80 `#[allow]`s (69 `too_many_arguments`, 10 `result_large_err`).
5. **`hex-desktop/src/native_audio/` (32.6K prod LOC):** The binary composition root has absorbed VST3 lifecycle, resident publication, and streaming orchestration, with 20+ synchronous `thread::sleep(1..5ms)` loops stalling the single `hex-session` worker and string-matched `"native ... is busy"` retries.

### 4.2 Root Causes Behind 47–100 Track Playback Jitter & Latency
- **O(T × B) per-block scan & wave disqualification (`hex-engine`):** [parallel_wave.rs:59-160](../crates/hex-engine/src/session_playback/render/compensated/block/parallel_wave.rs#L59-L160) linearly scans all `scalar_automation` bindings per track every block, recomputes static revision properties every block, **disqualifies any track with scalar automation**, **disables parallelism for the entire wave if `wave_len > 128`** (`MAX_WAVE_TASKS = 128`), and disables waves during any live parameter drag ([compensated/block.rs:192-196](../crates/hex-engine/src/session_playback/render/compensated/block.rs#L192-L196)).
- **1-frame scalar fallback cliffs (`hex-engine`):** `playing.rs:233, 390-446` and `compensated/block.rs:57-79` fall back to 256 per-frame scalar calls per block during latency-horizon warmup, sampler keyboard input, or whenever an observer (e.g. EQ spectrum) or scalar automation is active.
- **RT `AudioWorkerPool` cache thrashing (`hex-audio`):** Uses a single global MPMC `ArrayQueue` with zero core affinity (migrating per-track DSP states across cores every block) and unbatched `Instant::elapsed()` spin checks—even though `hex-export/src/wave_pool.rs` already solved this with LPT core-affinity binning.
- **Triple JSON parse & 512 MiB RAM pinning (`hex-storage`):** Every project load parses the entire JSON document **3 times** ([lib.rs:967](../crates/hex-storage/src/lib.rs#L967), `manifest::decode`, [files.rs:177](../crates/hex-storage/src/files.rs#L177)), and `FileToken` pins the entire raw file bytes in memory for the session lifetime.
- **UI drag cache bypass & paint-time notify (`hex-ui`):** Any active drag disables `EditorWindowRoot`'s cached `EditorView` ([editor_sync.rs:8-19](../crates/hex-ui/src/editor/playback_subviews/editor_sync.rs#L8-L19)), and [device_automation/paint.rs:97-122](../crates/hex-ui/src/editor/device_automation/paint.rs#L97-L122) mutates view state + calls `cx.notify()` inside paint.
- **Asymmetric CoW in `hex-project`:** `returns: Vec<ReturnTrack>` and `main_devices: Vec<Device>` ([hex-project/src/lib.rs:923-927](../crates/hex-project/src/lib.rs#L923-L927)) are not wrapped in `Arc`/CoW, so every edit/drag deep-clones all return/main device states and automation curves.

### 4.3 Boundary Leaks & Cross-Crate Duplication
- **`hex-media -> hex-engine` forces `hex-library` duplication:** `hex-media` pulls the full engine only for PCM container types, forcing zero-dep `hex-library` to maintain a diverging 691-LOC WAV/AIFF/FLAC header parser ([header.rs](../crates/hex-library/src/catalog/header.rs)).
- **Scanner vs Live Host conflation:** `hex-plugin-scan` hosts the entire 2,062-LOC live macOS VST3 instance/editor/SHM worker (`macos_instance_worker.mm`), forcing `hex-plugin-host -> hex-plugin-scan`. Meanwhile **3 separate Mach-O parsers** exist across `hex-plugin-scan` and `hex-clap-scan`, and folder traversal / `Receipt` / `FileFingerprint` / `test_temp.rs` are copy-pasted across plugin crates.
- **Built-in DSP boilerplate & leaked C ABI host:** `hex-devices` duplicates twin-ring transactional buffers **5×**, `MAX_SAMPLE_RATE = 192_000` **15×**, and hosts `installed_package` (`dlopen` C ABI adapter) inside the built-in DSP crate.
- **UI façade leaks:** `hex-engine` re-exports 11+ `hex-devices` UI preview structs and owns 8.9K LOC of `computer_keyboard/`; `hex-ui-kit` depends on `hex-devices` solely for 386 LOC of GPUI-free `eq_panel/` math.
- **Duplicated math & OS paths:** `hex-warp` duplicates `hex-dsp` Bessel/sinc/window math; `hex-export` duplicates `hex-dsp` true-peak FIR; `hex-preferences`, `hex-diagnostics`, and `hex-report` triplicate platform App Support path resolution.

### 4.4 Excluded `third_party/` Fork Debt & Dependency Bloat
- **`third_party/gpui` soft-fork lock-in:** `HEX-PATCHES.md` is now **587 lines (~35+ cumulative patches)** touching core GPUI rendering (`scene.rs`, `bounds_tree.rs`, `window.rs`, `view.rs`), AppKit accessibility, pointer leases, modal mouse, Blade Metal layer ownership, and termination hooks—making future upstream GPUI upgrades a high-risk rebase.
- **Excluded crates sit outside workspace checks:** All 9 `third_party/*` crates (including 4 Hex-authored unsafe crates) are excluded from `[workspace]` members, so `cargo clippy --workspace` and `cargo test --workspace` skip them by default.
- **`Cargo.lock` bloat:** **76 duplicated crate versions** across 795 packages (e.g., `rand` 0.8/0.9/0.10, `hashbrown` 0.14/0.15/0.17, `syn` 1/2/3, `sha2` 0.10/0.11, `rustix` 0.38/1.1, `nix` 0.29/0.31, `thiserror` 1/2, dual `cocoa`/`core-graphics`/`core-foundation`).
- **137 schema versions in `hex-storage`:** Schemas `64..=125` form a 20+ level stacked JSON-`Value` legacy encoder tower alongside the unified capability-manifest codec (`126..=137`), with 12-version lists manually copy-pasted in 4 locations.

---

## 5. Conflicts, Drift & Rule/Doc Discrepancies

| Area | Documented Rule / Contract | Observed Reality on `main` (`8d346fbe6`) |
|---|---|---|
| **UI Style Guard** | `local-ci.py` runs `scripts/check-ui-style.py` as preflight | **FAILS (exit 1)** on `main` across 6 false positives from PRs `#6576`, `#6578`, `#6587`, `#6590` — proving unguarded merges bypass local-only CI. |
| **Device Layout Guard** | `AGENTS.md:630-639` Shared Lattice UI; `check-device-layout.py` | Guard ignores `device_panel/` subdirectories; `source_manager.rs:656` & `device_picker.rs:740` hardcode `rgba(0x00000077)`. |
| **`hex-ui` Boundary** | `hex-ui/src/lib.rs:12`: "Does not ... access files/audio devices" | Spawns detached OS threads and performs `std::fs` I/O in `sample_recorder.rs`, `audio_recording/`, `project_directory.rs`. |
| **`hex-audio` Boundary** | `hex-audio/src/lib.rs:17`: Does not "implement device DSP" | Contains 3,318 LOC of unwired device DSP & state codecs (`external_audio_effect.rs`, `external_instrument.rs`, `hardware_send_return.rs`). |
| **Max Sample Rate** | `hex-lattice-contract/src/package_abi.rs:398`: `8_000..=384_000` | 15 built-in devices hardcode `MAX_SAMPLE_RATE = 192_000`. |
| **GPUI Patch Scope** | `AGENTS.md:183`: "narrow input/cursor delta" | `third_party/gpui/HEX-PATCHES.md` is 587 lines / ~35+ deep engine, scene, accessibility, and AppKit patches. |
| **GitHub Repo Metadata** | `AGENTS.md:86, 549`: `PORTALSURFER/hex` | Actual `origin` remote & PR links use `fromvoid-audio/hex`. |
| **Sandbox Coverage** | `hex-sandbox` widget & device preview | `gallery.rs` covers only 8 of 51+ devices; theme toggle misses `Gallery`; `main.rs` doc contradicts its `hex-project` Cargo edge. |
| **Engineering Checkpoint** | `.engineering/state.json` & `health.md` (222 KB) | Paused at `83356d561` (2 Dec 2026) — **733 commits behind `HEAD`**. |

---

## 6. Code Quality & Static Hygiene Profile

### Genuine Strengths
- **Workspace `unsafe` discipline:** `unsafe_code = "forbid"` inherited cleanly by 34/34 workspace crates; all `unsafe` isolated behind narrow, well-documented FFI boundaries.
- **Panic-free production code:** Only **2** production `.expect()` calls across ~939K production LOC ([stems.rs:207](../crates/hex-export/src/stems.rs#L207) and [export_recovery.rs:233](../crates/hex-session/src/export_recovery.rs#L233)).
- **Zero comment debt:** `0` `TODO`/`FIXME`/`HACK`/`XXX` markers in production code; `0` bare `except:` clauses across 17.4K LOC of Python scripts.
- **Test investment & speed awareness:** 1.12M LOC of tests (`1.19×` prod), explicit `< 1s` unit budgets, and real `allocation-probe` tests in `hex-audio`, `hex-stream`, and `hex-plugin-host`.

### Quantitative Code Smells
- **599 production `#[allow(...)]` suppressions**, dominated by:
  - `clippy::too_many_arguments`: **442** (led by `hex-engine` 149, `hex-devices` 86, `hex-session` 69, `hex-ui` ~65, `hex-audio` 27)
  - `clippy::result_large_err`: **43** (led by `hex-audio` 34, `hex-session` 10)
  - `dead_code`: **43**
  - `clippy::large_enum_variant`: **26**
  - `unused_imports`: **23** (including 11 in `hex-devices`)
- **Large production files (>1,300 non-test LOC):** Top offenders include `hex-project/src/time_range/automation.rs` (2,252 prod / 2,886 total), `hex-ui/src/editor/device_automation/paint.rs` (2,027), `hex-project/src/edit/command.rs` (1,776), `hex-media/src/verified_stream.rs` (1,627), `hex-library/src/catalog.rs` (1,603), `hex-engine/src/session_playback/commands.rs` (1,598), plus 20+ more files between 1,300–1,470 LOC.
- **Busy-sleep polling across control planes:** 40+ production `std::thread::sleep(1..30ms)` polling loops concentrated in `hex-desktop/src/native_audio/` (20+), `hex-audio/`, `hex-plugin-scan/`, `hex-plugin-catalog/`, and `hex-scan-supervisor/`.
- **Monolithic Python CI scripts:** `local-ci.py` (4,450 LOC), `ci_plan.py` (2,199 LOC), and `hex-test-build.py` (1,402 LOC) rely on `exec(compile(...))` self-re-execution and hardcoded per-module filter tables.

---

## 7. Remediation Roadmap Reference

The boundary-scoped execution plan to bring every component/system to **A / A+** lives authoritatively in **Pulse** (`https://pulse.iocore.dev/`) under Initiative **#3 (Hex)**, Milestones **M37–M49** (ordered worst-grade / highest-risk first, 38 tickets `#15126`–`#15163`):

- **M37** (milestone #43): `hex-ui` (C- → A/A+) — `#15126`, `#15127`, `#15128`, `#15129`
- **M38** (milestone #44): `hex-audio` (C → A/A+) — `#15130`, `#15131`, `#15132`
- **M39** (milestone #45): `hex-midi` (C+ → A/A+) — `#15133`, `#15134`
- **M40** (milestone #46): `hex-engine` (C+ → A/A+) — `#15135`, `#15136`, `#15137`
- **M41** (milestone #47): `hex-session` (C+ → A/A+) — `#15138`, `#15139`
- **M42** (milestone #48): `hex-desktop` (C+ → A/A+) — `#15140`, `#15141`
- **M43** (milestone #49): Plugin Ecosystem (`hex-plugin-scan`, `hex-clap-scan`, `hex-scan-supervisor`, `hex-plugin-catalog`, `hex-plugin-host`, `hex-shm-ring`) (C+/B-/B+ → A/A+) — `#15142`, `#15143`, `#15144`, `#15145`
- **M44** (milestone #50): Built-In Devices & Lattice (`hex-devices`, `hex-lattice`, `hex-lattice-contract`, `hex-device-abi`) (B-/B/B+/A- → A/A+) — `#15146`, `#15147`, `#15148`
- **M45** (milestone #51): Persistence & Project Model (`hex-storage`, `hex-project`) (B-/B → A/A+) — `#15149`, `#15150`, `#15151`
- **M46** (milestone #52): Media, Library, Streaming, Warping & Export (`hex-media`, `hex-library`, `hex-stream`, `hex-warp`, `hex-export`) (B-/B+/A- → A/A+) — `#15152`, `#15153`, `#15154`, `#15155`
- **M47** (milestone #53): Support Services, UI Kit, Widgets, Sandbox & CLI (`hex-report`, `hex-diagnostics`, `hex-preferences`, `hex-ui-kit`, `hex-widgets`, `hex-sandbox`, `hex-cli`, `hex-mts`) (B-/B/B+/A- → A/A+) — `#15156`, `#15157`, `#15158`
- **M48** (milestone #54): Build/CI Tooling, Vendored Patches & Repo Hygiene (`scripts/`, `third_party/gpui`, `third_party/cpal`, `Cargo.lock`, `AGENTS.md`) (C → A/A+) — `#15159`, `#15160`, `#15161`
- **M49** (milestone #55): Core Leaf Crates Polish (`hex-dsp`, `hex-tuning`, `hex-plugin-state`, `hex-ui-model`) (A → A+) — `#15162`, `#15163`
