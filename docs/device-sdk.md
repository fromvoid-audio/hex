# Hex device SDK v1

The SDK directory runs independently of the Hex checkout. Use the SDK built
for your OS and CPU. The native loader supports Unix and Windows. Apple Silicon is the
tested host. Windows x64 support is experimental. You need Python 3.10+, Clang, OpenSSL 3+ and, for Rust DSP,
Rust 1.85+ with the 2024 edition. Use a private working directory. Keep your
signing key outside every device project and never distribute it.

On Windows 11 x64, run from a Visual Studio x64 developer prompt with
Clang targeting MSVC, the Windows SDK, OpenSSL 3 and Python on PATH. Use
the MSVC Rust toolchain for Rust DSP. Run `python hex-device` in place of
`./hex-device`. The Windows SDK includes `hex-device-check.exe`. Create
a private key directory and use `openssl genpkey -algorithm ED25519 -out keys/publisher.pem`.
The loader resolves DLL dependencies from the admitted module directory
and System32. Build a separate release for each platform before bundling.

## Build a first device

Run from the extracted SDK directory. Set OPENSSL to your OpenSSL 3 executable
if the system provides LibreSSL. Generate a key once, with a new filename.

```sh
export OPENSSL="$(brew --prefix openssl@3)/bin/openssl"
mkdir -m 700 keys && "$OPENSSL" genpkey -algorithm ED25519 -out keys/publisher.pem
./hex-device new warmth --publisher example.audio --type-id example.warmth --effect --rust
./hex-device build warmth --key keys/publisher.pem
./hex-device validate warmth/dist/warmth.hexdevice
./hex-device new tone --publisher example.audio --type-id example.tone --instrument
./hex-device build tone --key keys/publisher.pem
./hex-device new touch --publisher example.audio --type-id example.touch --midi --rust
./hex-device build touch --key keys/publisher.pem
```

Choose your own distinct publisher and device IDs. The generated effect
implements drive, mix and trim. The instrument implements polyphonic sine
voices. The MIDI starter scales note velocity and tracks up to 16 simultaneous
notes by occurrence ID. Drop `touch/dist/touch.hexdevice` into Hex, check the
publisher key and approve installation. Insert it before an instrument.
Edit device.c for the ABI, parameter descriptors, events, state and
processing. With --rust the C adapter delegates the sample shaper, oscillator
or velocity function to dsp.rs. The Rust object is linked into the same native module. The example
uses scalar C-compatible arguments and no runtime allocation. For a full
custom implementation follow third_party/hex-device-abi-qual/include/hex_device_abi_v1.h.

Keep device.json and the descriptor in agreement, including versions and
capability flags. Preserve parameter IDs across releases. Use a new package
version for changed content. The build pins the SDK header digest, compiles
the source, signs the manifest and probes the local module through the Hex
host in a child process before publishing dist. **Build runs your native
code with your permissions.** Only build projects you trust. Validation of an
existing package checks structure, host, digests and signature without executing
code. Compare the printed public key to an independently trusted publisher key.

The host passes interleaved stereo blocks of at most 512 frames. The default
limits are 64 note and 64 parameter events per block. Apply events at their sample
offsets. Effects with `HEX_CAP_PARAMETER_EVENTS` accept arrangement automation
and sample-rate modulation on linear float controls. The host can split a
block to deliver dense changes. Keep DSP history across those calls.
For beat-synced instruments, `HEX_CAP_INSTRUMENT_CLOCK` requires two
realtime-safe exports. Use `hex_device_abi_v1_check_clock` to validate
timing without changing the instance. Return `HEX_ABI_OK` when usable.
The host may subdivide a checked interval for automation. It sends
`hex_device_abi_v1_instrument_clock` immediately before each render segment.
Copy the Q32.32 performance beats through the end boundary, including
`beats[frames]`. A beat of `UINT64_MAX` is unavailable. Transport is
0 for unknown, 1 for stopped and 2 for running.

To prepare voices in project tuning, declare `HEX_CAP_INSTRUMENT_TUNING`
with note events and export
`int32_t hex_device_abi_v1_tuning(void *instance, const double *hz)`.
On control, before state, parameters and samples, copy the 128 positive
frequencies in MIDI key order. The pointer expires on return. Return
`HEX_ABI_OK` on success. Note-on detune is zero with this capability.
Other instruments continue to receive per-note detune in cents.

To receive a mapped per-note pressure source, opt into
`HEX_CAP_INSTRUMENT_PRESSURE` (bit 30) with note slots, parameter events and
instrument preparation. Export `hex_device_abi_v1_prepare_pressure`. Hex
sends the source identity and optional live target once after tuning and
before the bank. Parameter zero keeps an unassigned source active. Preserve
the authored amount and both endpoints, each in [-1, 1]. Return an error for
unsupported targets. The current host offers this mapping on validated FM4
carrier controls. Ordinary pressure expression is independent of this route.

If smoothing differs between automation and sample-rate modulation, declare
`HEX_CAP_INSTRUMENT_MODULATION` (bit 29) with parameter events. Export
`hex_device_abi_v1_instrument_modulation` as shown in the header. Copy the
ten-word mask before returning. Hex replaces it before every nonempty render,
including a zero mask when modulation ends. Keep it across internal block
splits. Bit zero denotes the first live parameter in ascending ID order,
excluding setup-only controls. Parameter events still carry the values.

For seamless graph changes, opt into `HEX_CAP_INSTRUMENT_HISTORY` (bit 28).
Export `hex_device_abi_v1_can_copy_history` and `hex_device_abi_v1_copy_history`
with the signatures in the header. Hex checks module identity, rate and resource
bindings first. Compare immutable configuration in the read-only predicate.
On success copy the complete future sound into the preallocated destination,
including released voices, expression, parameter targets and DSP history.
Keep the source independent for rollback. Both calls must be bounded and
allocation-free on audio. Legacy instruments continue to process in place and
cannot preserve active voices across a graph replacement.

For dense instrument blocks, add `HEX_CAP_DENSE_NOTES` (bit 33) with
`HEX_CAP_OCCURRENCE_GAINS`. Report a fixed limit of 1–259 events from
`hex_device_abi_v1_event_limit` after preparation. Hex sends up to 64 IDs
and 128 ramps through the original calls, then calls
`hex_device_abi_v1_dense_notes` before each process call. Append the two
counted prefixes to their respective arrays. Zero counts clear the extra
entries. The event array still arrives in one ordered process call, even
when all events target the same frame.

For MIDI clip volume, add `HEX_CAP_OCCURRENCE_GAINS` (bit 32) to a device
with full note identity. Before each process call, copy the ordered prefix
from `hex_device_abi_v1_occurrence_gains` (up to 128 ramps). An empty prefix
clears prior gains. The `automated` field distinguishes parameter automation
(1) from plain playback using the prepared parameter bank (0). Apply each ramp and its optional independent attenuation
to the matching voice before summing, including release tails. Missing IDs
keep unity gain. The chunk offset advances both ramps from their supplied
coordinates. Preserve those coordinates across internal splits, and leave
voice history and velocity unchanged. A zero attenuation span means all
attenuation fields are zero and the multiplier is one.

For full note identity, declare `HEX_CAP_VOICE_IDENTITIES` (bit 31) with
`HEX_CAP_NOTE_SLOTS` and `HEX_CAP_INSTRUMENT_RESET`. Before each nonempty
note event batch, copy the corresponding 64-bit IDs from
`hex_device_abi_v1_note_identities`. Only the first `note_event_count` entries
apply. Use the ID instead of the channel slot, with zero for channel events.
Per-note CC74 uses channel 16. In `hex_device_abi_v1_voice_status`, report
the prepared voice limit (1–64), whether new voices can steal release tails,
and all sounding IDs in ascending order, including tails. Neither call may
allocate or block.

For legacy overlapping pitches, declare `HEX_CAP_NOTE_SLOTS` with note events and
either instrument reset or channel expression. Note-on and note-off share a
`channel` slot from 0 to 15. With `HEX_CAP_NOTE_EXPRESSION`, per-note bend
and pressure use that slot too. Use `HEX_CAP_NOTE_PITCH_TIMBRE` for bend
and timbre without pressure. For per-note timbre, subtract 16 from CC74
channels 16 to 31. Ordinary CC74 uses channels 0 to 15. Give each new note
its own voice identity since a slot can be reused during a release tail.
Clear all slots on reset or all-notes-off.

Never allocate, lock, open files or panic in process. Keep state
within the host envelope budget. Assets and presets in the corresponding
lowercase project directories are packaged with relative paths. Edit the generated `panel.json` to lay out native controls. Each control
binds to a numeric parameter ID from the device descriptor. The local build
probe checks those bindings. The starter meter uses `meter_id` 1 for the
host's post-device output. Set `stereo` to false for the louder channel.
Only meter 1 has a live host binding in this version. Omit the file for generic parameter rows.
Hex falls back to those rows with a warning for incompatible layouts.

## Share a modulation source

```sh
./hex-device new motion --publisher example.audio --type-id example.motion --modulator lfo
./hex-device build motion --key keys/publisher.pem
./hex-device validate motion/dist/motion.hexdevice
```

Run `./hex-device new --help` for the 17 supported source names. Edit
`modulator.json` before building. For example, use the following settings
for a triangle wave that repeats every two quarter-note beats.

```json
{
  "device": "modulator",
  "source": {
    "kind": "lfo",
    "rate": {"beats_per_cycle": 2},
    "phase": 0.25,
    "waveform": "triangle"
  }
}
```

Use `{"hertz": 1.5}` for a free-running rate. LFO shapes are `sine`,
`triangle`, `rising_ramp` and `square`. Phase is a fraction of a cycle
from zero up to, but excluding, one. Keep the file within 4096 bytes.

Drop the signed file into Hex and verify the publisher key. Choose
`motion` in the modulation menu on a compatible device. Hex checks available
outputs, audio inputs and note support. Each insertion copies the settings
into the project. Routes and source identities belong to the project.
The package supplies a preset for a host modulation engine. It contains
no executable code.

## Share a rack

Start with one of these examples and edit `rack.json` before building.

```sh
./hex-device new kit --publisher example.audio --type-id example.kit --drum-rack
./hex-device new split --publisher example.audio --type-id example.split --midi-rack
./hex-device build kit --key keys/publisher.pem
./hex-device build split --key keys/publisher.pem
```

The drum starter leaves note 36 empty and sends note 37 to an FM4 playing
note 48 through Utility. Each pad advances the receive note by one. Use
`null` to leave a slot empty. Keep receive and play notes within 0–127.
A template holds up to 16 populated pads and 16 effects overall, with at
most eight effects per pad. The MIDI starter uses two parallel branches.
Set `processor` to a built-in MIDI processor ID or `null` and set
`bypassed` for each branch.

Keep the file within 4096 bytes. Templates start with built-in device
defaults. Nested racks, external hardware and separately installed devices
cannot be referenced in this file. After dropping and approving the signed
`.hexdevice`, choose the rack by name in the device picker. Edit it like a
normal rack, including adding compatible installed devices. Save the project
to keep these edits.

## Share an external hardware setup

These starters package settings only. They use the same signing key and
host target as other devices and need no compiler. Run the following from
the SDK directory after creating your key.

```sh
./hex-device new loopback --publisher example.audio --type-id example.loopback --external-audio
./hex-device new keysynth --publisher example.audio --type-id example.keysynth --external-instrument
./hex-device build loopback --key keys/publisher.pem
./hex-device build keysynth --key keys/publisher.pem
```

Edit `hardware.json` before building to supply your defaults. Keep it
within 4096 bytes. Empty ports mean unassigned. Use stable host port IDs,
stereo pair indices 0–31, gains from −60 to +12 dB and hardware latency
from 0 to 1000 ms. Audio profiles support a dry/wet fraction from 0 to 1
and always start with feedback protection on. Instrument profiles take
a MIDI channel from 1 to 16. Use 0–127 or `null` for program and bank bytes.

Drop the single file in `dist` into Hex, verify the publisher key and
approve installation. Inserting a profile creates an editable external
audio effect or external instrument. Check port assignments on each
machine before playback. Saved projects keep their own settings even
if the profile is later removed or updated.

## Add a switch

Include `HEX_CAP_TYPED_PARAMETERS` (bit 10) in the module capabilities and
add 1024 to the starter's `device.json` capabilities. For each switch, set
the parameter descriptor's `flags` to `HEX_PARAM_BOOLEAN`, minimum to 0
and maximum to 1. Use exactly 0 or 1 for the default, events and preset values.
Add `"toggle"` to the panel capabilities
and use `"toggle_switch"` or `"toggle_button"` for the widget. Earlier
hosts reject packages requesting this capability.

## Add channel and display controls

With typed parameters, use zero for a linear float, `HEX_PARAM_AMPLITUDE`
for linear gain shown in dB, or `HEX_PARAM_HZ` for frequency. Use
`HEX_PARAM_CHANNEL_MODE` for one selector ranging from 0 to 3 (stereo,
left, right, swap). Use whole values and the `selector_menu` widget with
the `selector` panel capability. Combine `HEX_PARAM_STEREO_ONLY` with
a float or toggle to disable it in left and right modes.

## Preserve effect history

Stateful effects can opt into `HEX_CAP_PROCESS_HISTORY` (bit 11).
Implement the copy and quiet callbacks declared in the header. Check
`ctx->flags` before applying events. Clear DSP history on reset or
restore the previous snapshot on rollback, then save a snapshot if
requested. Keep current parameter values across rollback. A transaction
can span many process calls. The host can copy the instance between
matching revisions of the graph and can reset it after a power-off
fade. Preallocate all storage during creation.

From a Hex checkout, run `python3 scripts/cargo-slot.py python3 scripts/build_utility_candidate.py /tmp/utility-build --key /path/to/private.pem --verify`
with an Ed25519 key and OpenSSL 3. This builds and executes a local
comparison package in a temporary library. Only run it on trusted source.
The candidate has a separate identity from both built-in Utility and the
older five-control example. Existing projects keep their original devices.

## Package other native effects

The checkout also includes `scripts/build_effect_candidates.py`. Use the
same arguments as the Utility builder, adding `--effect chorus` to build
one device. Build the matching validator first with
`cargo build --locked -p hex-session --example hex-device-check`.
Each archive links a standalone copy of the processor. Hex shares native
panels with recognized candidates whose entire typed control bank matches.
Other packages use their declared UI or the generic parameter panel. These comparison builds have independent IDs. They
do not replace built-in devices in existing projects.

Effects and instruments with more than 64 controls must declare `HEX_CAP_WIDE_PARAMETERS`.
This allows up to 640 controls and 640 simultaneous parameter events. Keep
descriptor order stable within a release. Hex saves wide banks in that order
and requires the same signed release to restore them. The 4096-byte project
state budget includes the package identity, controls and private state.

Use `HEX_PARAM_CHOICE` for a selector with 2–64 labels. Implement the
indexed label queries in the C header. For positive logarithmic controls
use `HEX_PARAM_LOG`. The optional unit index is independent of the scale.

Effects with their own transaction buffers may combine
`HEX_CAP_PROCESS_HISTORY` with `HEX_CAP_FINISH_BLOCK`. Begin on
`HEX_PROCESS_SNAPSHOT`, then commit or roll back when the host calls
`hex_device_abi_v1_finish_block`. For synchronized effects, opt into
`HEX_CAP_EFFECT_CLOCK` and export `hex_device_abi_v1_clock` with the
`HexClockFn` signature. Copy the borrowed beat positions (Q32.32 quarter
notes) and micro-BPM values for the next chunk only. A zero count means
the host has no clock for that chunk.

For transient band audition, declare `HEX_CAP_AUDITION` with process history
and finish-block support. Export `hex_device_abi_v1_audition` using
`HexAuditionFn`. The two queries are read-only. Report only valid selectors
for the current configuration. Return zero for no request or encode the
current request as `1 + index + ((uint64_t)lane << 32)`. Selection after
successful preflight must be infallible. Release smoothly, cancel immediately,
and update both histories so rollback cannot resurrect an old selection.
For these processors the host sends `HEX_AUDITION_RESET` for a synchronous
full processor reset in place of a deferred reset flag. Subsequent queries
must immediately reflect the reset configuration.
All operations run synchronously without allocation or blocking.

For dynamics meters, declare `HEX_CAP_DYNAMICS_METER` with
`HEX_CAP_FINISH_BLOCK` and `HEX_CAP_PROCESS_HISTORY`. Export
`hex_device_abi_v1_take_dynamics_meter` using `HexTakeDynamicsMeterFn`.
Drain committed peaks only. Return 1 with nonnegative finite left and right
gain reduction in dB, a nonnegative finite linear detector peak and a 0 or 1
clip flag. Return 0 for no reading. Never retain the pointer, allocate or
block. A rollback must discard speculative peaks.

## Use an effect on a Drum Rack pad

The standard effect starter supports pad inserts. Hex requires zero latency,
a finite tail and `HEX_CAP_PROCESS_HISTORY`. Implement both history copy and
quiet reporting. The two rack instances must be able to copy their entire
processing history without allocating. The host can discard the scratch
instance's progress after rendering a block. Sidechains and borrowed sample
resources are unavailable to pad effects. Use the track chain for those
effects or for effects with unbounded tails.

## Package MIDI processors

Run `python3 scripts/build_midi_candidates.py OUT --key KEY --verify`
with the same checker and signing tools as the effects. This builds Pitch,
Chord, Velocity, Scale, Random, CC Control, Note Length and Arpeggiator under
separate `hex.pkg.midi.*` identities. Each signed file contains its processor
and uses the standard parameter panel. Insert it before an instrument.
Verification loads only these local builds and compares their event streams
and transactional state against the stock processors.

For a small C example see `third_party/hex-device-abi-qual/fixtures/midi_velocity_v1.c`.
Export `hex_device_abi_v1_midi` and declare `HEX_MIDI_CAPABILITIES`.
Keep occurrence IDs intact across overlapping notes. Preflight must leave
history unchanged. Bound event counts and work, support twin history copies,
and flush held notes when requested. Use the query callback only within the call.

## Package Sine, FM4, Operator, Subtractive and Wavetable

Run `scripts/build_synth_candidates.py` with the same output, signing key
and `--verify` arguments as the effects builder. These comparison packages keep separate
identities. Use a scratch project with the corresponding host build. They
use project tuning, full note identities and clip volume. Each prepared
instrument reports its own voice limit and up to 259 events per block.
Check overlapping notes, release tails and per-note expression against the
matching built-in. Compatible graph replacements can copy voice history.

The signed Wavetable comparison package starts silent. The built-in instrument
uses its factory bank on insertion. Load a mono or stereo WAV through the browser as
described under “Play a project sample”. Use 1 to 256 consecutive cycles of
256 frames each by default. To preserve another supported cycle size, pass
the little-endian four-byte Wavetable state version followed by the encoded
Wavetable payload through `with_preparation_state`. The module reads cycle
size from that payload. The current parameter bank and project binding
supply the controls and PCM. Adjust table position to morph between cycles.
Voice limit is a setup control.

Sampler modes candidate starts empty in Classic mode. Load a project sample
the same way as for Wavetable. The 18 live controls include normalized
playback and loop regions. The 38 setup controls include reverse, loop
enable, filter mode and playback mode. For One-Shot and Slice, turn trigger
off to release on note-off. Slice divides the trimmed region equally, one
note per slice starting at slice base note. The count must fit both the
region in frames and the remaining notes through 127. Note numbers, slice
count, voice count and pitch bend range round to whole numbers. The signed
Sampler also supports the waveform editor and custom slice markers.

This comparison has its own identity, separate from the earlier Classic-only
build. Keep that build installed for projects using it. The new build needs
a host supporting resource-dependent release timing. Hex refuses a setup
if playback at any mapped pitch exceeds the declared 23,040,000-frame bound.

Multisample starts with one zone spanning the keyboard. Loading a WAV
from the browser binds slot 1. Set another zone's slot to 1 to reuse
that sample with a different key range, velocity range, root, tuning,
gain or release. Slot 0 disables a zone. Keep at least one zone assigned
to each loaded source. The module accepts up to 64 zones and 64 distinct
slots. Additional sources currently require host API bindings. The
generic panel has no multi-file picker or graphical zone editor. Only
master gain is live.

Operator starts from the actual default patch, including the three
nonzero FM routes. It exposes 518 values, with 33 live controls. Its
comparison module applies differences from the default in descriptor
order when preparing a voice bank. Use this for new patches. The shared editor uses the Operator control
model and the LFO receives transport timing. Existing built-in patches keep
their original provider.

Sine handles `HEX_CAP_INSTRUMENT_RESET`. With this capability, check
`HEX_PROCESS_RESET` before applying events on the next process call.
Clear held notes and tails, even if the new block starts with a note.
Hex sends current control values again. There is no synthetic reset frame.
The comparison Sine bank reserves 64 voices including releases. When
full, it retires the oldest released note before admitting a new one.

## Prepare instrument parameters

For structural settings, declare `HEX_CAP_INSTRUMENT_PREPARE` together
with `HEX_CAP_TYPED_PARAMETERS`. Use `HEX_PARAM_SETUP` on each control
that requires new voices. A setup choice can have a single fixed label.
Export `hex_device_abi_v1_prepare` with the
`HexPrepareFn` signature. Hex passes all values in descriptor order on
the control thread, including settings that accept automation. Return
the declared latency in frames and reject unsupported combinations.
Hex tests the configuration before publishing and repeats it when
creating each instance. Setup controls remain editable and saved, and
only live controls receive parameter events. To save additional setup such as
slice markers, declare `HEX_CAP_STATE_PERSISTENCE` and a nonzero
`max_state_bytes`. Each new instance receives nonempty saved bytes via
`set_state` before the full bank and any resource binding. Empty state
uses the instance defaults. Parameter edits preserve those bytes and
update the bank. The combined state must fit the package envelope.

If the release depends on sample rate or settings, also declare
`HEX_CAP_PREPARED_TAIL`. The last argument of `hex_device_abi_v1_prepare`
then points to two writable 32-bit unsigned integers. Write latency to
index 0 and the maximum release in frames at the current rate to index 1.
Keep `tail_frames` in the descriptor as an upper bound across all rates
and patches. Older modules continue to use that fixed frame count.

## Prepare latency and lookahead

For an effect whose latency depends on the sample rate or a selector,
set `HEX_CAP_EFFECT_PREPARE`, clear the fixed and zero latency declarations,
and export `hex_device_abi_v1_prepare` with the `HexPrepareFn` signature.
Return the same latency (up to 4,096 frames) every time the host prepares
that rate and configuration. This call runs on control and may allocate.
Use the host parameter table for persistence. Mark one setup-only choice
with `HEX_PARAM_CHOICE | HEX_PARAM_SETUP`. The host sends this value
during preparation and excludes it from live events and automation.

## Ship presets

Add up to 32 files named `presets/*.hexpreset.json` (8 KiB each).
For example, the effect starter includes this preset.

```json
{"name":"warm","values":[[1,4.0],[2,0.65],[3,0.8]]}
```

Choose a unique, nonempty name (48 bytes after lowercasing). Each pair
contains a parameter ID and its plain value within the declared range.
List each ID once. Unspecified parameters use the release defaults.
The build rejects unknown controls and invalid values. To recall a preset,
open the device's preset menu in Hex. Host trims stay in place. Undo
restores the previous state. Sample bindings stay with the device.

## Play a project sample

The v1 host passes at most 128 borrowed PCM views per call
(`HEX_PACKAGE_ABI_MAX_RESOURCES`). A device may impose a smaller limit.
The sample player handles one slot and Multisample handles up to 64.

Run `./hex-device new player --publisher example.audio --type-id example.player --instrument --sample-player --rust`.
Build and install it, insert it on a track in a resident project, then
drag a WAV from the browser or Finder onto the device card. You can also
click the sample display to choose a file, or select the track and choose
**load sample into device** from a WAV’s browser menu. Hex shows the
bound file name and cached original waveform. Play a note to loop the sample at its original speed. Repeat
with another WAV to replace it. Release is in frames.

The instrument declares `HEX_CAP_BORROWED_RESOURCES`. The browser binds
one project original to slot 1. Read the supplied mono or stereo view only
during the current process call. Handle an empty slot with silence. Never
retain a pointer to audio or reopen a file on the audio thread. The user
sample belongs to the project and must travel with its media. Files in the
package's assets folder are not automatically bound as project samples.

To derive sample-dependent settings before playback, also declare
`HEX_CAP_RESOURCE_PREPARE`. Hex calls `process_with_resources` on control
after restoring state or preparing parameters, once for a validation instance
and once for each new runtime. Handle `HEX_PROCESS_PREPARE_RESOURCES` before
normal rendering. The call carries one silent stereo frame and no events.
Return success without advancing voices, clocks or envelopes. Returning an
error rejects preparation. The sample player uses this call to calculate its
playback step and supports an empty slot.

Store only bounded derived values. Every audio pointer expires when its call
returns. Hex checks the ordered sample identities, rates, lengths and layouts
before using a prepared runtime. Replacing a sample requires fresh preparation.
This is a contract for trusted native code. Hex cannot prevent a native module
from copying or retaining a pointer in violation of that contract.

## Add a stereo sidechain

Use `./hex-device new duck --publisher example.audio --type-id example.duck --effect --sidechain`
to generate an effect that attenuates the wet signal independently on each
channel. Build and sign it as above. Insert it on a track, return or main
chain and choose the key track with the sidechain selector. Disconnect
the key to hear the unattenuated signal. The example declares
`HEX_CAP_STEREO_SIDECHAIN` in the C descriptor and the corresponding bit
in device.json. Both processing entries receive a `HexAbiSidechainContext`.
Check its size before reading the key. Treat a null key as silence and use
the samples only during the call. Older hosts reject this capability.

## Combine builds for multiple targets

Build the same release independently on each target, using the same publisher
key, device ID, versions, capabilities and shared resources. On one of those
hosts combine the signed releases into one file. For example, run

```sh
./hex-device bundle arm64.hexdevice intel.hexdevice --key keys/publisher.pem --output warmth.hexdevice
./hex-device validate warmth.hexdevice
```

The bundle carries two to eight distinct targets within the 32 MiB package
limit. Hex checks every member and the outer signature before installing the
matching module. Each machine pins the same bundle digest in saved state.
Distribute the identical bundle to every machine. Standalone member archives
have different identities. A native binary is still needed for each target.

## Install

Share only the .hexdevice file in dist. Keep receipt.json for your own build
records. Communicate the public key separately. Drop the file onto Hex's
arrangement, verify the key and choose install. Look for the display name in the
browser. Installing selects that exact release for future launches, even when
it is older. Restart Hex to switch an active device. If a project needs a
different release, match its reported archive SHA-256 with `shasum -a 256
file.hexdevice`, verify the key, drop that file, then restart and reopen.
Keep the original archives. Rebuilding can change their identity.
The app preserves system quarantine. Native code runs in the host process.

## Build the SDK from the repository

```sh
python3 scripts/cargo-slot.py cargo build --locked -p hex-session --example hex-device-check
python3 scripts/package_device_sdk.py /path/to/new-sdk-directory
```

## Build all comparison devices from a Hex checkout

On macOS arm64, use a trusted checkout, a local Ed25519 signing key, OpenSSL 3
and a new destination directory. This command builds and executes native
code from the checkout in a temporary test library.

```sh
python3 scripts/cargo-slot.py python3 scripts/build_device_kit.py "/path/to/new kit" --key /path/to/private.pem --openssl /opt/homebrew/opt/openssl@3/bin/openssl
```

The output contains the standalone SDK ZIP and three numbered folders.
The first contains 26 effects. The second contains seven instruments and
eight MIDI processors. The third contains two rack templates, two hardware
profiles and 17 modulation presets. Hex supplies the processing and routing
for those templates, profiles and presets.

The builder checks that the signed files share a public key, activates them
in a fresh library and checks that every device ID is discoverable before
publishing the directory. It leaves out signing keys and build receipts.
To check the files, run `shasum -a 256 -c SHA256SUMS` inside the kit.

Drag the files from **one numbered folder at a time** into Hex. Review the
publisher key against a trusted copy of `Publisher fingerprints.txt` before
approval. Hex accepts at most 32 files per drop. Keep the original kit for
projects that use it. These comparison devices have their own identities
and leave built-in providers in place.
