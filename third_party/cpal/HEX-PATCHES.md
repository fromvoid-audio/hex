# cpal 0.18.2 Core Audio bounded output, timing, and RT-safety hooks

Baseline: the published crates.io `cpal` 0.18.2 archive, SHA-256
`6f02e8d0327b42d3e2e4ab2119af397344eb9fc54a34bf0ddeaa1277af8681f1`,
with upstream VCS revision `e1612d5d98152f8dc2a62e1b51ef7cbf4f7f26b7`.
The published archive and Apache-2.0 license are retained. Core Audio logic changes are
confined to `src/host/coreaudio/macos/device.rs` and its three public re-export
and companion files (`src/host/coreaudio/macos/mod.rs`, `src/host/coreaudio/mod.rs`,
`src/platform/mod.rs`).

## Documentation patches

The ASIO changelog entry describes the driver behavior without a product example.
The example in `src/host/coreaudio/macos/loopback.rs` uses the caller's
`agg_name` and `agg_uid` arguments. Neither edit changes executable code.
On upgrades, review these two files and regenerate their sections of
`hex-patches.diff` with `git diff --binary` in a scratch checkout with
`-diff -text` attributes for those paths. This keeps the original example
names out of the patch text while allowing exact reversal. Keep the upstream
hashes in `hex-provenance.json` and refresh the current file and patch hashes.

In `src/host/mod.rs`, Windows builds compile `frames_to_duration` only for
ASIO or JACK. The default WASAPI backend has no caller for this helper.

In `src/host/asio/device.rs`, keep walking the finite driver list when a
different driver is busy. This lets discovery find the already open driver
for input or refresh even when it is listed after another interface.
Remove this change when upstream handles that enumeration order.

## Retired upstream patches (0.17.3 -> 0.18.2)

- **Direct Core Audio device-property route probe:** upstream `cpal 0.18.2`
  queries `kAudioDevicePropertyBufferFrameSizeRange` directly via
  `AudioObjectGetPropertyData` in `get_io_buffer_frame_size_range(device_id)`
  for both input and output config queries, without constructing temporary
  Audio Units. Hex's `0.17.3` backport and `route_probe_regression` test are
  retired.
- **Default-input disconnect no-op bypass:** upstream `cpal 0.18.2` always
  installs `DisconnectManager` on every macOS input stream (including the
  system default input) and always pins `AudioUnitMode::Output` on explicit
  non-default output streams.

## Surviving macOS Core Audio hooks

### Bounded AUHAL output setup and non-mutating output rate conversion

The macOS-only `Device::build_bounded_output_stream` entry point pins the
negotiated device to an `AudioUnitMode::Output` AUHAL stream, sets the hardware
buffer, and asks the initialized Audio Unit for its `kAudioUnitProperty_MaximumFramesPerSlice`
client-frame ceiling. It refuses before stream return if the configured rate or
buffer no longer matches, or if the ceiling exceeds the caller's quantum. Failed
startup attempts restore the prior hardware buffer if it still equals the
requested value.

macOS output streams (`build_output_stream_with_limit`) omit upstream 0.18.2's
hardware `set_physical_format`/`set_sample_rate` mutation so AUHAL continues to
convert the client stream format to the device's current nominal rate without
mutating the user's system audio rate or failing on fixed-rate devices. Output
callbacks pack the device's hardware latency frames and nominal hardware sample
rate into a single `AtomicU64` (refreshed atomically by `DefaultOutputMonitor`
on default-device reroutes) so `playback` timestamp conversion divides hardware
frames by the hardware rate on both bounded and unbounded streams. Input
streams retain upstream `set_physical_format`/`set_sample_rate`.

### Default-output `kAudioDevicePropertyDeviceIsAlive` disconnect forwarding

`DefaultOutputMonitor` adds a `kAudioDevicePropertyDeviceIsAlive` listener
alongside `kAudioDeviceProcessorOverload` on the active default output device's
existing listener thread (re-registered on default-device changes), forwarding
`ErrorKind::DeviceNotAvailable` via `forward_device_disconnect` once the stream
is ready and still alive. Input streams and pinned output streams continue to
forward `kAudioDevicePropertyDeviceIsAlive` through upstream `DisconnectManager`.
As elsewhere in this backend, a contended error callback may be skipped.

This excluded dependency preserves the existing CPAL/Core Audio native boundary;
Hex workspace code does not add unsafe code or a second device owner:

```sh
cargo test --manifest-path third_party/cpal/Cargo.toml --lib --offline input_disconnect_regression
cargo test --manifest-path third_party/cpal/Cargo.toml --lib --offline host_timebase_regression
```

The disconnect test exercises shared callback forwarding without a physical
device; it does not prove native unplug behavior or device deadlines. The
isolated vendored manifest uses its published lockfile; workspace consumers use
the root `Cargo.lock`. `hex-patches.diff` records the exact source delta. Do
not edit the Cargo registry cache. Run `python3 scripts/check-cpal-patch.py`
and `python3 scripts/check-third-party.py --crate cpal` to verify provenance,
clippy, and hardware-free unit regressions. See `docs/third-party-alignment.md`
for the upstream-alignment plan.

## macOS callback host timebase

Both macOS stream constructors acquire and validate the Mach timebase before
configuring the device or registering callbacks. Apple caches the ratio after
its first successful native lookup. Initialization can invoke a kernel trap.
Each callback converts Core Audio's supplied host ticks and its device-buffer
plus extra-latency offset with the retained ratio and widened integer
arithmetic. Malformed ratios fail stream setup. Pre-boot or unrepresentable
timestamp pairs return an Audio Unit callback error before delivering data to
CPAL's caller. The conversion path does not query the OS, lock, or allocate.

The supplied timestamp identifies the device callback's time domain. The
conversion measures neither later VST queue publication nor elapsed host
callback work. The separate Hex CPU meter keeps its existing clock. Non-macOS
Apple targets retain their original timestamp path. The focused
`host_timebase_regression` tests use the native ratio and independent normal,
overflow, and invalid-input oracles. Physical device timestamp accuracy remains
a separate check. See
[Apple's timebase implementation](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.1.9/libsyscall/wrappers/mach_timebase_info.c).

## Control-side declared output timing

The safe macOS-only `Stream::output_timing_on_control` query uses the actual
AudioUnit and its pinned device. `platform::CoreAudioOutputTiming` reports the
buffer, safety offset, device latency, uniform output-stream latency (hardware
frames), device/client rates, and the separate AudioUnit latency (seconds).
It locks and calls native properties on control, never on an audio callback.
Enumeration is capped at 16 streams. Two equal snapshots detect observed changes;
missing, malformed, nonuniform, or changed observations refuse. This bounds query
work, not OS call latency, and does not make multiple property reads atomic.

The checked `hardware_path_client_frames` conversion includes only the declared
buffer/safety/device/stream path and rounds up once with exact integer arithmetic.
Fractional nominal rates refuse instead of introducing floating-point rounding. It
deliberately excludes the AudioUnit value: its overlap with device latency is not
established by this query. Do not add that value blindly or treat the record as
complete physical latency.

```sh
cargo test --manifest-path third_party/cpal/Cargo.toml --lib --offline -- output_timing_regression input_disconnect_regression host_timebase_regression worker_time_constraint_regression --nocapture --test-threads=1
```

The optional `watch_output_timing_on_control` API binds a receipt to the
existing Stream. Device, default route, stream, and AudioUnit listeners latch
invalidation for the original observation. Control also rereads the original
properties before returning timing. A new watch replaces the previous one;
play/pause transitions and stream destruction retire the watch.

Each of sixteen process slots supports one native watch. Listener userdata is
an opaque serial and slot index, never a Rust pointer to storage. Notifications
use one matching atomic compare-exchange with no lock, allocation, or property
read. Retirement invalidates before unregistering. Dead-device Core Audio status
codes (`kAudioHardwareBadObjectError`, `kAudioHardwareBadDeviceError`,
`kAudioHardwareBadStreamError`) are treated as cleanly retired so hot-unplugging
USB/Bluetooth audio devices never leaks or quarantines `WATCH_SLOTS`; other
unexpected unregister failures still quarantine their already-invalid slot.

The ignored `pinned_auhal_callback_clock_includes_one_device_buffer` test
pins a silent output to the selected device while keeping its current buffer
and nominal rate. It exercises the full timing watch on a running stream and
compares the callback/playback pair to the declared buffer, safety offset, and
device latency duration.

## Auxiliary macOS worker time constraint

The safe `platform::CoreAudioWorkerTimeConstraint` handle uses the existing
Mach dependency and stays on the dedicated calling thread. It validates the
Mach timebase and arithmetic, owns one thread send right, and refuses to
replace an existing time constraint. Enter applies the bounded policy and leave
restores ordinary scheduling. Drop retries restoration and deallocates the
right. Device callback code and stream ownership are outside this API.

## Auxiliary macOS worker workgroup

`Device::worker_workgroup` reads `kAudioDevicePropertyIOThreadOSWorkgroup` on
control and owns the returned reference. `platform::CoreAudioWorkerWorkgroupMembership`
joins and leaves it on one dedicated worker thread, using direct bindings to
`os_workgroup_join`, `os_workgroup_leave` and `os_release` (macOS 11 and later).
A worker joins after it enters its time constraint and leaves before it gives it
up. The boxed join token keeps one address while joined. macOS then schedules
the worker together with the device's I/O thread. A removed device cancels its
group: joining refuses, and leaving stays valid.

```sh
cargo test --manifest-path third_party/cpal/Cargo.toml --lib --offline -- --ignored constrained_workers_join_and_leave_the_device_workgroup
```

The test needs an output device but opens no stream.

`platform::process_page_ins` reads the process's `TASK_EVENTS_INFO` on control,
so a late callback can be told apart from one that waited for swapped memory.
`platform::thread_cpu_time_ns` reads the calling thread's CPU clock, so time spent
waiting for a core is not mistaken for work.

## Auxiliary macOS worker semaphore

`platform::CoreAudioWorkerSemaphore` wraps Apple's `<mach/semaphore.h>` FIFO
kernel semaphore (`semaphore_create`, `semaphore_signal`, `semaphore_signal_all`,
`semaphore_wait`, `semaphore_timedwait`, `semaphore_destroy`) using direct
by-value `semaphore_t` FFI bindings. `signal` and `signal_all` are single
non-blocking Mach traps with zero allocation and zero user-space mutexes so
audio callbacks can wake idle DSP wave workers in microseconds without busy
spinning across Mach time-constraint computation budgets.

## Control-side default output route HAL listener

`platform::CoreAudioOutputRouteListener` subscribes on control to
`kAudioHardwarePropertyDefaultOutputDevice` on `kAudioObjectSystemObject` and
to `kAudioDevicePropertyNominalSampleRate` and `kAudioDevicePropertyDeviceIsAlive`
on the current default output device. Its HAL callback updates only a `'static`
generation counter and signals a `'static` `WorkerSemaphore` via a coalescing
`AtomicBool` gate (draining at most one coalesced token in `wait_for_change` so
repeated HAL notifications and watch teardowns never leak Mach semaphore tokens),
avoiding raw pointer userdata and eliminating 500 ms route-polling lag while
remaining safe across hot-unplugs and repeated retire/re-register cycles.

## Core Audio stream-configuration bounds and `is_aggregate_device` mutability

- `Device::supported_configs` returns empty early when
  `kAudioDevicePropertyStreamConfiguration` reports `data_size == 0` (avoiding a
  dangling `0x1` read on an empty `Vec`) and validates `mNumberBuffers` and
  `offset_of!(AudioBufferList, mBuffers) + n_buffers * size_of::<AudioBuffer>()`
  against the returned byte length before reading `mBuffers[i]`.
- `Device::is_aggregate_device` passes a mutable `ioDataSize` (`&mut data_size`)
  to `AudioObjectGetPropertyData`, eliminating shared-reference mutation UB.
