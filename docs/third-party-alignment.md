# third-party patch alignment and dependency hygiene

This guide records the current patch inventory, upstream-alignment plan,
excluded-crate CI coverage, and `Cargo.lock` duplication audit for Hex's
excluded `third_party/*` crates (snapshot: 8 December 2026).

## 1. Excluded `third_party/*` CI coverage

Root `Cargo.toml` excludes `third_party/*` from workspace membership so Hex's
40 workspace crates retain `unsafe_code = "forbid"`. Because `cargo test --workspace`
and `cargo clippy --workspace` skip excluded crates, Hex verifies them explicitly:

- Run `python3 scripts/check-third-party.py` (or `--crate <name>`) to execute
  clippy, unit tests, and provenance checks across all five Hex-authored and
  patched crates:
  - `third_party/hex-shm-ring` (`cargo test --manifest-path ... --locked -- --test-threads=1` + `cargo clippy --all-targets -- -D warnings`)
  - `third_party/hex-device-abi` (`cargo test -p hex-device-abi --locked` + `cargo clippy -p hex-device-abi --all-targets -- -D warnings`)
  - `third_party/mts-esp-master` (`cargo test --manifest-path ... --locked` + `cargo clippy --all-targets -- -D warnings`)
  - `third_party/cpal` (`scripts/check-cpal-patch.py`, `cargo clippy -p cpal --lib --locked`, and hardware-free macOS regressions `input_disconnect_regression` & `host_timebase_regression`)
  - `third_party/gpui` (`scripts/check-gpui-patch.py` and `cargo clippy -p gpui --lib --locked`)
- `scripts/hex_ci/plan_policy.py` (`EXCLUDED_FFI_CRATES`) automatically triggers
  excluded-crate tests whenever `third_party/mts-esp-master/`,
  `third_party/hex-shm-ring/`, `third_party/hex-device-abi/`, or their owning
  adapter crates (`hex-mts`, `hex-plugin-host`, `hex-device-packages`) change,
  and automatically schedules `check-third-party.py --crate cpal` (plus
  `check-cpal-patch.py`) on any `third_party/cpal/**` change and
  `check-third-party.py --crate gpui` (plus `check-gpui-patch.py`) on any
  `third_party/gpui/**` change.
- The local preflight and full audit run all provenance guards
  (`check-gpui-patch.py`, `check-cpal-patch.py`, `check-dependency-patches.py`,
  `check-xattr-compat.py --provenance-only`).

## 2. `third_party/gpui` (0.2.2) upstream-alignment & patch-reduction plan

`third_party/gpui` is pinned to published `gpui 0.2.2` (Apache-2.0) and currently
carries 35+ incremental deltas documented in `third_party/gpui/HEX-PATCHES.md`
(587 lines). Before taking another GPUI release, classify every patch in
`third_party/gpui/hex-patches.diff` into four buckets:

1. **Upstream-mergeable platform, input, cursor & titlebar fixes (target: upstream PRs & drop on bump):**
   - macOS right/other mouse-drag forwarding and per-event scroll `physical_delta()`.
   - `TitlebarOptions::hide_native_window_controls` and custom bracket `CursorStyle` variants.
   - `Div::modal_mouse` capture/bubble occlusion and file-drop modifier sampling.
   - macOS Blade layer ownership and bounded accessibility fixes.
2. **Scene-replay, bounds-tree & layout-cache optimizations (target: benchmark-backed upstream PRs; retain narrow delta only where Hex 60/120 Hz DAW paint budgets require it):**
   - `AnyView::cached_with_epoch(style, u64)` and `Frame` generation validation (`painted_frame`).
   - Ordered `Scene::replay` bounds-tree interval reservation, ordered paint groups, and `BoundsTree` consecutive identical-leaf fast path (`#8784`).
   - Passive `Div::prepaint` extent fold skip (`#8838`) and read-only paint opacity query.
   - Text decoration storage and rotated-glyph transformed-bounds preservation.
3. **Test-support inspection hooks (target: keep strictly under `#[cfg(any(test, feature = "test-support"))]`, zero production surface):**
   - `Frame::debug_bounds` frame clearing, cached selector insertion replay, `Window::record_debug_bounds`, completed path triangles, cursor state readout, and synthetic file-drop payloads.
4. **Refresh procedure (when rebasing onto a newer published GPUI crate):**
   - Fetch the verified crates.io archive and record its SHA-256 in `hex-provenance.json`.
   - Drop every Bucket 1/2 patch already superseded upstream.
   - Reapply only surviving minimal deltas, regenerate `hex-patches.diff` and `hex-provenance.json`, and verify `python3 scripts/check-gpui-patch.py`, `python3 scripts/check-third-party.py --crate gpui`, and `cargo test -p hex-ui --features ui-test-support`.
   - Do not add new unrelated features to `third_party/gpui` without recording which bucket owns them.

## 3. `third_party/cpal` (0.18.2) upstream-alignment status

`third_party/cpal` is pinned to published `cpal 0.18.2`. The two checks
`scripts/check-cpal-patch.py` and `scripts/check-third-party.py --crate cpal`
cover six implementation files and two documentation changes.

- The changelog and loopback example use generic descriptions. Follow the
  [documentation patch procedure](../third_party/cpal/HEX-PATCHES.md#documentation-patches)
  when refreshing the pin.
- **Retired on upgrade to `cpal 0.18.2`:** direct Core Audio device-property route
  probe (eliminating temporary Audio Unit construction during default-output queries)
  and default-input no-op disconnect callback bypass.
- **Windows:** Compile the frame duration helper only for ASIO or JACK. WASAPI does not use it.
- **Surviving Hex-specific macOS real-time safety hooks to upstream or retain cleanly:**
  - Bounded AUHAL output setup (pre-start client-frame max verification + buffer restore on failure) and non-mutating AUHAL output rate conversion.
  - `kAudioDevicePropertyDeviceIsAlive` disconnect forwarding (`ErrorKind::DeviceNotAvailable`) on `DefaultOutputMonitor` alongside `DisconnectManager`.
  - Lock-free Mach host timebase callback timestamp conversion.
  - Control-side `Stream::output_timing_on_control` / `watch_output_timing_on_control`, `OutputRouteListener`, `WorkerTimeConstraint`, and `WorkerSemaphore`.

## 4. `Cargo.lock` dependency duplication audit

Measured on `main` (`793` packages, `76` duplicated crate names via `cargo tree -d --depth 2`):

- **Hex workspace crates have zero internal version splits:** every direct Hex
  dependency is uniformly pinned (`sha2 = "=0.11.0"`, `rustix = "=1.1.5"`,
  `nix = "=0.31.3"`, `fastrand = "=2.5.0"`). The sole older direct pin is
  `hex-media`'s dev-only `sha2_legacy = "=0.10.9"` byte-compatibility oracle,
  which does not add a lockfile node because `gpui_http_client 0.2.2` and `oo7 0.5.0`
  already require `sha2 0.10.9`.
- **Root cause of all 76 duplicates:** transitive dependency trees anchored by
  vendored `gpui 0.2.2` and its ecosystem crates:
  - `gpui_util 0.2.2` -> `nix 0.29.0` (vs Hex `nix 0.31.3`)
  - `gpui_http_client 0.2.2` / `oo7 0.5.0` -> `sha2 0.10.9` (vs Hex `sha2 0.11.0`)
  - `calloop 0.13.0` / `which 6.0.3` -> `rustix 0.38.44` (vs Hex `rustix 1.1.5`)
  - `blade-graphics 0.7.1` -> `hidden-trait 0.1.2` -> `syn 1.0.109` (alongside `syn 2.0.119` & `3.0.6`)
  - `naga 25.0.1` -> `hashbrown 0.15.5` (alongside `0.14.5` & `0.17.1`)
  - `zed-scap` / `gpui 0.2.2` / `quinn-proto` -> `rand 0.8.8` / `0.9.5` / `0.10.3`
  - `async-std 1.13.2` -> `async-channel 1.9.0` (vs `2.5.0`), and 5 versions of `windows-sys` via cross-platform transitive deps.
- **Actionable rule:** do not attempt destructive `Cargo.lock` surgery against
  pinned `gpui 0.2.2` transitive edges; re-run `cargo tree -d --depth 2` after
  each GPUI or CPAL baseline upgrade and keep all Hex workspace crates aligned
  on single pinned versions.
