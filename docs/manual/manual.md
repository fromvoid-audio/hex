# welcome to hex

hex is a native digital audio workstation written in rust and rendered on the gpu with gpui for macos on apple silicon. it is designed around compact visual density, hybrid audio/midi tracks, first-class arrangement song structure, non-destructive clip editing, and low-latency native audio processing.

hex is active alpha software. a packaged release identifies a frozen, signed build; it does not imply that every workflow, device, or subsystem has reached feature parity or completed native listening and interaction acceptance.

## how to use this manual

this reference manual is organized into numbered chapters covering concepts, views, editing, recording, mixing, built-in instruments and effects, third-party plug-ins, microtonal tuning, export, settings, shortcuts, and diagnostics.

- use the contents sidebar (html) or outline (pdf) to jump directly to a chapter or section.
- every release adds a versioned subsection under [what's new in hex](#whats-new-in-hex) while keeping earlier version notes intact.
- if you are coming from another daw, start with [standout features](#standout-features).

## maturity callouts in this guide

because hex is under active development, features that are incomplete, backend-only, or substantially underdeveloped are called out explicitly throughout this manual using a standardized notice:

> [early / underdeveloped] marks a subsystem whose foundation exists in hex today, but whose user interface, scope, or workflow is still incomplete and expected to evolve significantly.

see [development maturity, known limitations and roadmap gaps](#development-maturity-known-limitations-and-roadmap-gaps) for a single consolidated summary of every underdeveloped and not-yet-implemented area.

## typographical conventions

- **bold text** names menus, buttons, panels, and modes as shown in the interface (for example, **file → save as…**).
- `code spans` indicate keyboard shortcuts, exact file paths, file extensions, and diagnostic search terms.
- all app-owned labels and prose in hex use lowercase typography rendered in bundled ioskeley mono; your saved project names, file paths, and third-party plug-in names retain their original casing.

# what's new in hex

every tagged hex release records its user-visible additions, improvements, and fixes below, newest version first. this chapter is maintained automatically during every `ship` release via `scripts/sync-manual.py`.

## what's new in 0.1.2

released 2026-12-06.

### highlights

- **project target gain headroom indicator**: set a project target headroom level and view the reference marker across all track, return, group, and main meters.
- **multitrack and time-range silence removal**: remove silence directly from audio clips, whole tracks, multitrack selections, or active time ranges with configurable threshold and padding settings.
- **sticky section focus and track-mark brush mode**: section focus (`q`) adds smart `q` sweep, armed matching, and peek-and-grab editing; toggle track-mark brush mode with `'`, hold `'` to pick a brush, and right-click the toolbar to edit mark types.
- **automatable device bypass and unarmed live automation**: device bypass is now an automatable parameter across all devices, and native device and mixer parameters support unarmed live automation and concurrent recording.
- **console mixer and device picker polish**: resizable console mixer faders, global recently used devices list (top 10), empty device chain `+` insertion section with left-edge hover reveal, and automatic scroll-to-head when creating group tracks.

### instruments and effects

- **new native audio effects**: `filter delay` (3-tap filtered feedback delay) and `multiband dynamics` (3-band upward/downward dynamics processor), plus `gate` sidechain input selection.
- **external hardware devices**: `external audio effect` and `external instrument` with bounded hardware loopback bridging, impulse latency calibration, and offline export safety guards.
- **operator, modulation, and factory packages**: `operator` feedback polyphony expanded from 16 to 64 voices, live keyboard note-snapshots modulation mapping, and an offline 11-device factory `.hexdevice` package library.
- **plug-in hosting and routing**: discrete vst3 auxiliary stereo output bus transport with cycle-safe multi-output routing in live playback and offline bounce, processor midi output routing, and sandboxed macos arm64 clap hosting foundations (persistent helper, native editor lifecycle, realtime bridge, and project persistence).

### arrangement, editing and mixing

- **group and track actions**: move tracks to groups from the track context menu, apply group color to member tracks, clear muted clips from the track header menu, and collapse grouped tracks into a single bounced track in place.
- **midi, looping, and shortcuts**: grid-aligned midi note resize/move with smooth latching, `§` mapped to toggle the metronome, `command+r` random browser selection auto-expands and focuses the file, and pasting into a time selection extends looped audio clips cleanly.

### fixes and stability

- **audio engine, streaming, and export**: completed mixed verified-streaming ordinary-publication parity across replay, automation, live input, and cross-track moves; tightened live parameter preview drains, note-off/occurrence isolation, filter delay finite tail bounds, hermite ring wrapping, and startup file-descriptor limits for large exports.
- **plug-in workers and midi**: hardened vst3 editor-frame and host reference custody with single-word atomic cas, guaranteed all-notes-off and sustain-off fallback on stale-release overflow, isolated mpe member `cc 121` resets, and fixed clap scan visibility and stop-processing reporting.
- **ui, modals, and waveforms**: isolated modal focus, backdrop mouse handling, and update-preparing overlays; prevented audio clip and event waveforms from degrading to coarse peak bins; anchored leading-silence fade previews at the preview start; and hardened storage lock, staging, and temp-file opens.

## what's new in 0.1.1

released 2026-12-03.

### highlights

- **track focal points (`8`)**: mark primary arrangement elements across time on any track, delete focal marks with hold-`8` + click, and watch track headers spotlight in real time as the playhead passes through active focal ranges.
- **capture automation (`command+option+a`)**: retrospective automation capture records recent live parameter gestures after the fact and commits them to the arrangement on demand, alongside a new **lock automation** toggle and automation transforms on time-range edits.
- **recording overhaul**: unified track arming, two-mode transport record controls, midi overdub vs. replace mode, real-time midi note painting in arrangement and piano roll while recording, and vst3 instrument midi capture.
- **zoom, paste, and fade ergonomics**: `z` now toggles zoom-to-fit and restores your prior viewport, `v` performs quantized paste in place, `/` mutes or unmutes active time selections in the audio clip editor, global vertical waveform zoom (`command+option+=`/`-`/`0`) scales waveforms across the arranger, and `option`-dragging clip or event fade endpoints adjusts floor gains.
- **deep-zoom and live-filling waveforms**: audio imports draw waveforms progressively while loading, and zooming deep switches to on-demand exact pcm, sample-trace, and rms rendering (up to 65,536 bins), including warped previews.
- **file-backed event and transform editing**: audio event and transform editing now works on file-backed clips through bounded source windows.

### instruments and effects

- **6 new native audio effects**: `shifter` (pitch/frequency/ring-mod shifter with delay, lfo, and envelope follower), `eq three` (linkwitz-riley 3-band dj isolator), `channel eq` (3-band musical channel strip), `redux` (sample-rate reducer and bitcrusher), `erosion` (audio-rate phase-modulation degradation), and `phaser-flanger` (multi-mode phaser/flanger/doubler).
- **3 new native instruments**: `multisample`, `wavetable`, and `drum rack` (note: their custom uis are still early; see [hex instrument reference](#hex-instrument-reference)).
- **9 new native midi effects**: `pitch`, `chord`, `velocity`, `scale`, `random`, `cc control`, `note length`, `arpeggiator`, and `midi rack` (insertable from the device panel picker).
- **major upgrades to existing devices**: `vector` gained a bipolar pitch envelope, filter envelope/shaper/nonlinear drive, oscillator envelope slopes/end-level/loop-sync, extended lfo, and oscillator-to-pitch fm; `filter` gained circuit models, beat-synced lfo, and envelope hold/key; `eq` supports `command`-drag in empty space to create and position a band in one gesture; device a/b shortcuts (`,`, `.`, `option+,`, `option+.`) now work even while focusing or adjusting parameters.

### arrangement, browser, routing, and platform

- **arrangement sections**: section 1 auto-creates and auto-sizes on new projects until manually edited; splitting a section assigns a fresh random semantic color to the right section; section focus (`q`) keeps selected empty tracks visible during editing.
- **collections and protected folders**: editable color-coded browser collections (up to 8 active collections supporting drag-and-drop for samples, native devices, and vst3 plug-ins), plus skipping protected apple media containers with folder access recovery ux.
- **routing and export**: multi-output routing, vst3 processor midi output routing, offline vst3 export with captured mix/stems and real-time fallback, flac (16-bit and 24-bit) export alongside wav, and held-drag clip audition in verified-streaming mode.
- **diagnostics and updates**: in-app redacted issue reporter (`command+shift+r`) with offline outbox and smart log slicing, plus next-launch local update installation.

## what's new in 0.1.0

released 2026-11-26.

### highlights

- **initial signed and notarized macos apple silicon release**: native rust + gpui desktop architecture with compact lowercase interface and bundled ioskeley mono typography.
- **core workspaces**: hybrid audio/midi tracks, arrangement view, console (session) clip/scene launcher, first-class arrangement sections, linked clip aliases (`command+d`), non-destructive event-container clip grouping (`g`), and 6 audio warp modes (`beats`, `re-pitch`, `tones`, `texture`, `complex`, `complex pro`).
- **fluid bouncing and capture**: per-track, muted-source, mixed-range, group-submix, in-place, and hold-`b` drag-drop bouncing with up to 30 seconds of automatic release-tail detection; always-on rolling audio recorder and retrospective **capture midi** (`command+option+c`).
- **built-in sound engine**: 14 native audio effects (`mix`, `eq`, `eq8`, `compressor`, `limiter`, `gate`, `filter`, `saturator`, `overdrive`, `rattle`, `reverb`, `delay`, `chorus`, `pan`), 5 native instruments (`vector`, `sampler`, `fm4`, `subtractive`, `sine`), 16 device-local modulators, live pre/post fft spectra, universal a/b compare, and out-of-process vst3 plug-in hosting.
- **microtonal tuning**: built-in repeating-scale tuning editor (`command+option+t`) with ji lattice snapping, harmonic analysis, audition synth, and live mts-esp master broadcasting.
- **project safety**: versioned schema persistence and migration, verified file-backed audio streaming, missing-media relinking, multi-tier explicit recovery, and in-app diagnostic log viewer.

# standout features

hex is its own workstation with its own features, architecture, and interpretation of what a daw can be. while it draws inspiration from proven ideas across many daws, it is built from the ground up in native rust and gpu-accelerated gpui around original workflows designed for speed, musical structure, and non-destructive sound design.

## what makes hex stand out

1. **hybrid tracks everywhere**: every track holds both audio clips and midi clips under one identity, mixer strip, and effect chain—never separate audio vs. midi track types.
2. **arrangement sections as first-class musical objects**: instead of passive timeline markers, hex treats verse/chorus/bridge sections as movable, copyable, replaceable blocks. dragging a section ripples all tracks, tempo, meter, gain, locators, focal points, and device automation atomically. **section focus (`q`)** temporarily hides tracks without active clips in the selected sections so large arrangements collapse to just the parts that matter right now, and sections can be launched or looped live at quantized boundaries.
3. **track focal points (`8`)**: mark which tracks carry the listener's ear in each bar. focal ranges paint subtle accent rails across clips or empty time and spotlight the active track headers in real time as the playhead passes through.
4. **peer linked clip copies (`command+d` vs. `d`)**: hex's linked aliases are peers with no privileged original. edit notes, events, pitch, or warp in any alias and every sibling updates; delete the first copy and the rest stay intact; press `shift+i` to detach any single alias whenever you want a variation, or use `d` for independent copies.
5. **non-destructive event-container grouping (`g`)**: pressing `g` groups audio clips into an editable event container without rendering a flat wav. dive into nested sources (`src`), adjust per-event fades, mute spans with `/`, and tweak warp pins while original files and track effects stay live.
6. **frictionless bouncing (`b`, `command+b`, `shift+b`, drag-drop bounce)**: turn any clip, track range, group submix, or dragged clip (hold `b` while dropping) into rendered float audio in a single gesture, with automatic release-tail detection up to 30 seconds (`-80 dbfs` silence floor with echo lookahead) and single-step undo.
7. **integrated microtonal tuning & live mts-esp master**: open the tuning editor (`command+option+t`) to drag scale degrees on a pitch line, snap to a just-intonation lattice, inspect harmonic intervals, audition immediately, and broadcast your tuning live as an mts-esp master to compatible vst3 plug-ins.
8. **always-on rolling audio recorder & dual retrospective capture**: hex keeps a rolling audio capture buffer beside the global spectrum so you can grab happy accidents from any track, return, or main output (`command+shift+k`) without arming first, paired with retrospective **capture midi** (`command+option+c`) and **capture automation** (`command+option+a`).
9. **universal device a/b compare & live fft spectra**: every native device and vst3 card supports instant a/b compare (`,`, `.`, `option+,`, `option+.`) even mid-parameter-drag, alongside calibrated live pre/post fft spectra in every eq and the global project spectrum.
10. **momentary tools and listening speed**: hold `2` to force time selection anywhere, hold `f` to reveal fade handles, press `command+i` while listening to drop session-only review markers without polluting undo history, drag clips across tracks with automatic snap-back to their original song time, paste quantized in place with `v`, and toggle zoom-to-fit with `z`.
11. **strict memory safety, live de-clicked re-patching, and explicit recovery custody**: the workspace enforces `unsafe_code = "forbid"` in rust, separates verified file-backed streaming from zero-allocation audio callbacks, swaps live routing edits with short de-click fades, writes project saves atomically, and preserves explicit multi-tier recovery checkpoints without ever silently overwriting your work.

## where established daws are still ahead today

hex is transparent about what it does **not** yet match compared to long-established workstations:

- **project-wide and cross-device modulation**: hex's modulator system is currently device-local and still `[early / underdeveloped]`.
- **mature long-tail studio workflows**: comping take lanes, groove pools, hardware control-surface scripting, large bundled factory sound libraries, au/clap hosting, and cross-platform builds (windows/linux/intel macs) are not yet implemented (see [development maturity, known limitations and roadmap gaps](#development-maturity-known-limitations-and-roadmap-gaps)).

# first steps and installation

## installing and updating hex

the macos distribution package ships `hex.app` (signed and notarized for macos on apple silicon) alongside this offline reference manual in pdf (`hex-manual.pdf`) and html (`hex-manual.html`). local `./release` builds also include `RELEASE-NOTES.md` and `TESTING.md`.

1. quit hex normally before replacing `hex.app`. replacing the bundle on disk never reloads an already running process.
2. keep one installation at a permanent location (for example `/Applications/hex.app` or your configured development-app path). projects, sample libraries, caches, and preferences live outside the app bundle and are preserved across updates.
3. never delete user data to troubleshoot an install. if macos rejects a package signature, preserve the error and obtain a verified signed package rather than disabling system security protections.
4. when a local update has been staged, the **hex** menu exposes **install update on quit**, **save and restart for update**, and **cancel update**.

## your first five minutes

1. launch hex and choose **file → new project** (`command+n`). use a new project or a copy when evaluating a new alpha build.
2. open **hex → settings…** (`command+,`) to confirm your audio output device, sample rate, and hardware buffer size, and optionally select a midi input port.
3. open the browser with `command+option+b`, or choose **file → import audio…** (or drag `.wav` files from finder directly onto the arranger).
4. press `space` to play or stop. press `escape` to stop playback or cancel an active drag. keep monitor levels modest when auditioning unfamiliar material or devices.
5. press `command+shift+s` (**file → save as…**), save the project, quit normally (`command+q`), and reopen it to verify round-trip playback.

## transport playback, fades, and note chase

shortcuts apply when the relevant workspace has focus. text fields, browser search, dialogs, and third-party plug-in windows can handle keys differently.

- `space` starts playback from the beginning of the active time selection, or from the arrange edit cursor when no time selection exists. effects start with fresh tails.
- normal pause and stop apply a brief de-click fade. seeking during playback crossfades smoothly from the old position to the new one. pausing releases held arrangement and session instrument notes so resuming plays subsequent note starts cleanly without retriggering old held notes.
- right-click the **play** button to configure playback options:
  - **note chase** (on by default, remembered across launches): when on, normal arrangement starts, live seeks, and section launches retrigger midi notes whose gates cross the destination while preserving their original note-off times. when off, only note starts at or after the destination play. normal session clip and scene launches apply the same choice to a clip's initial source window; later loop passes always play. changing note chase applies to subsequent launches without interrupting active notes.
  - **play with history**: in arrangement view, prepares earlier song history before the cursor and ignores note chase. session midi source cueing retains its own no-chase behavior, and offline export is unaffected.

# hex concepts

## hybrid tracks

every ordinary track in hex owns a single stable identity, one mixer channel strip, one device chain, and both audio and midi clips. clip and source kind determine how an item edits and plays—never an artificial track type restriction. you can place audio recordings, warped loops, and midi sequences on the same track in arrangement view or in separate scene cells in console view.

## arrangement view and console view

press `tab` (or click the top header switcher) to switch between **arrangement view** (linear timeline) and **console view** (clip/scene matrix and vertical mixer). both views operate on the same live project document; switching views does not duplicate tracks or interrupt audio.

## scope bar vs. transport loop

the **scope bar** at the top of the arranger (and at the top of each clip editor) defines a time span called the **scope**.

- in arrangement, pressing `l` or `w` (with computer midi keyboard off) frames the scope around selected clips, a time selection, or selected sections and enables looping. pressing again on identical bounds toggles looping without moving the scope. `command+l` or `command+w` toggles transport looping directly.
- starting playback with `space` always starts at the time-selection start or edit cursor even when looping is enabled elsewhere: starting before the scope plays into it and loops; starting after its end plays on without looping. moving or resizing the scope during playback updates immediately using the same rule.

## resident vs. verified-streaming audio

hex supports both in-memory resident audio and **verified file-backed streaming** so large projects can play directly from original audio files on disk while verifying source integrity.

- the **disk** indicator in the toolbar lights if streamed audio arrives too late for a playback callback; hover it for callback counts. it clears three seconds after the last increase, and short fades soften missing-audio transitions.
- file-backed clips support placement, playback, clip gain, ordinary device chains, and (via bounded source windows) audio event and transform editing. transforms that exceed bounded materialization limits refuse cleanly before altering the project or undo history.

## lattice device host and de-clicked live re-patching

all native instruments, effects, and midi processors run through hex's unified lattice host architecture.

- when you reorder tracks visually, audio routing and live sound remain untouched.
- when you change routing, insert/move devices across tracks, or undo/redo a structural audio edit during playback, hex prepares the new graph off the audio thread and swaps at a clean boundary with a brief de-click fade. if an insertion could interrupt continuous playback, hex prompts you to **cancel** or **proceed**.
- an edit becomes active in the editor only after the audio engine confirms installation of its exact graph; pending state is shown visually so controls never snap back to stale positions on mouse release.

# managing projects, files and recovery

## creating, opening, and saving projects

- **file → new project** (`command+n`), **file → open project…** (`command+o`), and **file → recent projects** manage project documents.
- **file → save** (`command+s`) writes atomically so interrupted writes never corrupt a good project. **file → save as…** (`command+shift+s`) writes to a new path.
- **schema migrations**: opening an older supported hex project migrates it in memory without touching the original file on disk. before overwriting an older-format file with a newer schema that older hex versions cannot read, hex warns you and offers **save as…** (recommended), **cancel**, or explicit overwrite.
- on macos, overwriting a file in place can clear custom file access permissions; use **save as…** when you want to preserve the original file's permissions.

## quitting with work in progress

quitting from the dock or **hex → quit hex** (`command+q`) prompts if there are unsaved changes, an export in progress, or an unresolved retained recording take. choose **cancel** to return and save, or **discard** to close.

## missing media and relinking

if audio files moved since a project was saved, hex opens the **missing files** panel (also available anytime via **file → open and relink media…**):

- **locate…**: pick one moved file; siblings from the same original folder at matching relative paths resolve automatically.
- **search folders…**: recursively scan chosen folders for matching file name, sample length, and sample rate (cancellable anytime). mismatched files are flagged and never substituted silently.
- **relink all found**: matches missing files against folders already indexed in the browser's sample library when a unique match exists (ambiguous multi-matches let you choose).
- **open with missing offline**: opens the project immediately with missing arrangement clips playing silence and a **missing files: n** status pill. click the pill later to relink in a single undoable edit. note: missing sampler/device samples or session-clip files must still be located before opening.
- hex only reads your media files; it never renames, moves, or deletes them during relinking.

## explicit multi-tier recovery

hex writes recovery checkpoints automatically, but never silently overwrites your open document. the **file** menu provides five explicit recovery commands:

- **recover latest untitled project…**: restores recoverable work that was never saved to a named path.
- **recover saved project edits…**: restores edits recorded after the last manual save of a project.
- **recover previous save…**: opens an earlier retained saved revision.
- **recover kept session…**: restores a kept session snapshot.
- **open automation recovery file…**: inspects or restores saved automation recovery data.

always inspect a recovered project and save it under a new name with **file → save as…** before continuing work.

# the browser, collections and tagging

press `command+option+b` to toggle the left-hand browser. press `command+f` to focus browser search (outside a focused audio time-selection fade context; clicking the search bar always works without dropping your arrangement selection). click `×` inside the search field to clear the query while keeping your active category or location.

## browsing places, folders, and samples

- **keyboard navigation**: `up`/`down` moves through results, `right` previews the selected audio item, `left` collapses a folder, `r` jumps to a random sample in the visible folder listing, `cmd+r` automatically expands subfolders to focus and play a random sample in the active place and filter context, `return` activates or inserts the selection, and `escape` clears or cancels.
- **bookmarking folders**: drag any folder from the results list onto **places** to bookmark it without moving it on disk. right-click a custom place to assign a persistent icon. if a bookmarked folder moves or is renamed, it shows **missing**—right-click and choose **relocate…** to point it at the new folder while preserving its position and icon.
- **protected apple folders**: hex skips protected apple media containers cleanly and provides folder-access recovery prompts when macos privacy permissions are needed.
- **moving files on disk**: drag a file result onto a named place or folder row on the same volume to move it on disk (collisions leave both files untouched).
- **background indexing and analysis**: adding a folder scans sizes, audio metadata, and content fingerprints in the background (read-only). hex may write small `.hex-analysis` sidecars beside imported `.wav` files and keep prepared audio in its local cache; both are safe to delete and regenerate automatically.
- **previewing vs. inserting**: audition samples with the preview bar and waveform scrubber before inserting. dragging `.wav` files from finder onto the arranger places them sequentially on one track, or hold `option` during the drop to place each file on its own track.
- **device catalog note**: the left browser currently lists **instruments** and **audio effects** (plus scanned vst3 plug-ins). native **midi effects** are currently insertable via the device panel `+` picker rather than the left browser.

## collections

hex provides editable color-coded **collections** in the browser sidebar (up to 8 active customizable color/name collections in edit mode). drag samples, native devices, or vst3 plug-ins onto any collection to organize favorites across folders and categories.

## browser tagging

> [early / underdeveloped] the browser tagging subsystem is still in an early stage. while a persistent sample catalog (up to 50,000 samples, 32 tags per sample, hierarchical tag taxonomy, multi-selection bulk tagging, right-hand tag editor drawer, collapsible top tag selector, and resizable bottom mini-tags strip) exists, several key capabilities are not yet built:
>
> - **samples only**: tagging currently applies only to `.wav` audio files. native devices, vst3 plug-ins, presets, midi files, and folders cannot be tagged yet (use **collections** for those), even though group headings such as `preset`, `instrument`, `audio effect`, and `midi effect` appear in the tag panel.
> - **no taxonomy management ui**: creating, renaming, deleting, and re-parenting hierarchical tags exist in the `hex-library` backend, but no ui controls expose taxonomy editing yet.
> - **custom tags omitted from top selector**: custom tags appear in the right-hand tag editor drawer and bottom mini-tags strip, but the top tag selector filter bar currently displays only the 6 static built-in tag groups.
> - **catalog metadata filters and sorting hidden**: filtering by codec, sample rate, channel count, or duration—and sorting by duration, sample rate, bit depth, or size—are not yet exposed in the browser ui.

# arrangement view

the arrangement view displays hybrid tracks vertically and musical time horizontally.

## track headers, resizing, and overview mode

- click a track's colored name block to select and focus it; `shift`-click selects a contiguous range, `command`-click toggles individual tracks, and `command+r` renames the focused track.
- drag any selected track name vertically to reorder the entire selected block in one undo step.
- with a track header focused, `command+c` copies, `command+x` cuts, `command+v` pastes after the selection, and `command+d` duplicates selected tracks (including mixer, gain automation, device chains with a/b state, and both arrange/console clips). right-click a header for **duplicate tracks without clips** (preserves mixer, automation, and devices while starting empty).
- drag a header's right edge to widen track names. drag a track header's bottom edge (or main's top edge) to resize row height; hold `option` while dragging to resize all visible ordinary tracks and main together. hold `option` and scroll vertically over a track header to step its height.
- press `command+h` to toggle **compact track overview** and press `command+h` again to restore custom heights. press `h` (with computer midi keyboard off) to reset track heights.
- solo (`s` or `shift+s` for additive solo) takes precedence over track mute/deactivation and restores prior mute states when turned off.

## clips, dragging, snap-back, and splitting

- drag a clip header to move it; drag left/right edges within the header to trim, hold `shift` to stretch, or hold `option` on the right header edge to loop/repeat (`option` wins if both are held; looped clips show rounded bottom corners and a first-repeat seam handle).
- **snap-back to original time**: dragging a clip near its original song position snaps it back to that exact time—even across tracks or with grid snap off. move farther away to follow the grid, or hold `command` to bypass both snap-back and the grid.
- **splitting (`e`)**: with a time selection, `e` splits clips at both selection edges across selected tracks; without a time selection, `e` splits at the edit cursor.
- **reversing (`r`)**: select audio or midi clips and press `r` to toggle reverse playback non-destructively (press `r` again to restore). fades retain timeline positions; frame-based audio reverses in frames while warped audio and midi reverse in the clip's beat clock.
- **contextual activation (`c` or `/`)**: mutes/unmutes selected clips, time spans (splitting clips at span edges), tracks, devices, or events.
- **visual flavors**: right-click a clip to switch between **accent flavor** and **muted flavor**.

## time selection, momentary tool, paste, and zoom

- **momentary time-selection tool (`2`)**: hold `2` anywhere over arrange clips, audio events, piano-roll notes, or velocity bars (even with draw mode on) to force an i-beam time selection; release `2` to return to normal editing.
- **power-of-two indicator**: a dark dot follows a time selection's dragged corner whenever its musical length is a power of two (such as 2 or 4 beats).
- **clipboard and quantized paste (`v`)**: `command+c`/`x`/`v` copy, cut, and paste clip/time selections (pasting into a time selection fills the selection). press `v` for **quantized paste in place**.
- **zooming and navigation**:
  - `z` toggles **zoom to fit** (fitting the active selection or content in time and selected tracks vertically) and restores your exact previous viewport, track heights, and scroll position on the second press.
  - `command+0` fits the full arrangement extent; `command+=` / `command+-` zoom horizontally; `option+left` / `option+right` pan horizontally; `+` / `-` make the grid coarser/finer; `command+4` toggles grid snapping.
  - `command+option+=` / `command+option+-` / `command+option+0` adjust or reset global vertical waveform zoom across the arranger.

## fades and crossfades

- hold `f` (with computer midi keyboard off) to reveal momentary fade handles on audio clips; edited fades stay visible.
- drag upper corner squares to adjust fade length, drag the curve diamond to reshape (double-click to straighten an s-curve), `option`-drag fade endpoints to adjust floor gain, hold `shift` for fine drag, and double-click an endpoint to reset fades.
- **create fades from time selection (`command+f`)**: select a range at the start or end of an audio clip and press `command+f` to create an s-curve fade-in or fade-out. select across a join between two eligible ordinary audio clips and press `command+f` to extend source handles and create a complementary crossfade in one undo step.

## arrangement locators and temporary review markers

- **arrangement locators (`i`)**: press `i` at the edit cursor or time selection start to add a persistent locator. click a locator triangle to play from it, drag to move (`command` inverts snapping), double-click or press `command+r` to rename, or press `backspace` to delete. navigate with `command+option+left` and `command+option+right` (seeks live while playing). inside a section, locators inherit the section color and automatic names like `verse.1` and `verse.2`.
- **temporary review markers (`command+i`)**: while listening in arrangement, press `command+i` to drop a warm review line at the live audible playhead without modifying project history or undo. click either hollow handle at the top or bottom of the timeline to dismiss it once fixed. review markers clear automatically when you close or reopen the project.

## track focal points

select a time range across one or more tracks (or clips, or a section with tracks selected) and press `8` to toggle a **track focal point**.

- focal spans highlight clips and empty track time with a translucent secondary-color overlay and border rail.
- during playback (or at the stopped play mark), track headers spotlight in real time whenever the playhead sits inside a focal point on that track.
- hold `8` and hover any focal mark to illuminate it, then click it to delete that mark directly.
- focal points save with the project and follow all song-wide section and time edits.

# arrangement sections and song structure

the section lane at the top of the arranger turns musical form (intro, verse, chorus, bridge) into editable structural blocks.

## automatic section 1

in a new project, adding the first arrangement audio or midi clip automatically creates **section 1** spanning bar 1 through the latest clip end (rounded to full bars). while automatic, section 1 grows and shrinks as you edit clips and disappears if all clips are removed. renaming or recoloring keeps auto-sizing active; manually resizing, moving, splitting, adding, duplicating, pasting, or deleting sections locks the lane to manual control.

## moving, copying, replacing, splitting, and marker-only edits

- **selection**: click a section header to select; `shift`-click selects a contiguous range; `command+shift`-click toggles individual sections.
- **move or copy**: drag a section header to move its full musical content across all tracks, tempo, meter, gain, locators, focal points, and device automation (closing the old gap atomically). hold `option` to copy instead of moving. dropping onto a highlighted section body **replaces** that section's content and ripples later music by the length difference.
- **splitting**: with the section lane focused, press `e` to split a section; the new right-hand section automatically receives a fresh random semantic color.
- **marker-only edits**: hold `option+command` before or during a drag (or press `option+command+backspace`) to resize, move, or remove section markers without moving any music.
- **section clipboard**: click the section lane to place the section cursor; `command+c`, `command+x`, and `command+v` cut, copy, and ripple-paste whole sections across all tracks, advancing the cursor for repeated pastes.
- **song-wide time commands**: from any arrangement time selection or selected section, use `command+shift+c` (copy time), `command+shift+x` (cut time and close gap), `command+shift+v` (ripple-paste time), `command+shift+d` (duplicate time), and `command+shift+backspace` (delete time and close gap).

## section focus and live section launch

- **section focus (`q`)**: press `q` (or set a scope from selected sections with `l`/`w`) to hide tracks that have no unmuted clips inside the selected sections, while keeping parent groups and currently selected empty tracks visible. press `q` again to restore all tracks.
- **live quantized launch**: click a section's play button (or press `return` when focused) to prepare and launch from that section at the toolbar's launch quantization boundary (`none`, `8 bars` down to `1/32` including triplets; default `1 bar`). hold `l` while clicking a section's play button—or enable **section autoplay and loop** in the toolbar—to launch and loop that section continuously.

# console (session) view

press `tab` to switch to **console view**, which presents one scene/clip grid cell per track/scene alongside vertical mixer strips and return buses.

- select a clip cell or scene and press `return` to launch it quantized to the toolbar's launch dropdown. outgoing audio clips fade briefly when replaced by a new launch.
- duplicating a clip in console places the copy in the next empty cell on the same track and adds a scene when needed.
- the lower clip editor follows the launched cell's live playhead position and loop wrap while that cell owns its track.
- **current scope**: arrangement view is currently the primary deep-editing surface; some directed-clip transfers (such as reversed midi clips) and live audio recording remain arrangement-only.

# audio clips, events, warping and pitch

selecting an audio clip opens the lower audio clip editor with **events** and **source** tabs (each maintaining independent zoom and scroll, extending up to 4× content length or at least 16 beats; `z` fits the selection/source range).

## non-destructive clip grouping and event editing (`g`)

with the computer midi keyboard off, select one or more clips of one media kind on a track (or make a positive time selection across tracks) and press `g`:

- **audio grouping** builds a non-destructive event container retaining original files, source processing, repeats, and inactive events while leaving track effects and routing live.
- **midi grouping** consolidates selected clips into one finite midi clip preserving notes, inactive notes, and retained volume curves.
- in the lower audio event editor, press `g` on a selected event or non-repeating time span to extract it as its own clip while preserving material on both sides.
- press `/` in the audio clip editor to mute or unmute the selected event or active time selection.
- for nested grouped events, click **`src`** to step into retained source events, use the adjacent left/right arrows to switch source events, up/down arrows to traverse nested levels, and `c` or `/` to toggle activation.
- drag the vertical **play-start marker** (arrow at top of the ruler) to slip where playback begins inside the clip without moving its arrangement bounds.

## event fades and clip gain

- inside the audio event editor, hold `f` to display fade controls on an event, drag upper squares for fade length, diamonds for curve shape, lower squares for trimming (`command` opts into grid), `option`-drag endpoints for floor gain, or select an edge and press `command+f` to fit a fade to the selection.
- **clip and event gain**: hold `option` and drag vertically on an arrangement audio clip's top edge (between trim corners) or an event's top edge to adjust gain in db; hold `shift` for fine precision. when multiple audio clips are selected, gain changes apply relatively across the selection.

## warping, warp pins, and audio clip pitch

hex provides six warp modes: **`beats`**, **`re-pitch`**, **`tones`**, **`texture`**, **`complex`**, and **`complex pro`**.

- hold `shift` and drag a clip's header edge in arrangement to time-stretch it (a freshly imported unwarped clip switches to `tones` when stretched; warped clips keep their mode).
- in the **events** tab, muted ticks mark detected transients. double-click a tick (or the top edge) to pin a warp marker and enable warp; drag a pin—or drag a tick directly when warp is active—to move that source frame to a new beat while adjacent pins stay locked. double-click an interior pin to remove it.
- **pitch**: drag the **pitch** dial beside the warp controls (`-4800` to `+4800` cents; click to type; `up`/`down` steps 100 cents; `shift+up`/`down` steps 1 cent; double-click resets to 0). in `re-pitch` mode, tempo controls pitch directly. new material uses the current anti-aliased resampling version, while older projects preserve their saved version.
- **file-backed clips**: audio event and transform editing works on file-backed clips via bounded source windows; edits that exceed bounded source-window limits refuse cleanly before modifying the project.

# linked clip copies (aliases)

with whole clips selected in arrangement:

- press **`d`** to create **independent copies**.
- press **`command+d`** to create **linked clip copies (aliases)**, marked with a small link icon in the clip header.

linked audio aliases share their events, pitch, and warp edits; linked midi aliases share their note content. each alias retains its own arrangement position, trims, loop window, and fades.

- there is **no privileged original**: deleting the first clip leaves all remaining aliases linked and intact.
- press **`shift+i`** (or choose **make unique** from the clip menu) to detach selected aliases into independent clips without changing their current sound.
- choose **apply settings to aliases** from the clip menu to propagate the picked clip's local settings across every member of its alias group while preserving each clip's timeline position.

# editing midi clips and notes

press `command+shift+t` to add a track and `command+shift+m` to create a midi clip, then select the clip to open the lower piano roll.

- **draw and select**: press `b` inside the focused midi editor to toggle draw mode; `command+a` selects all notes; `shift+up`/`down` transposes selected notes by an octave; `c` or `/` toggles selected note activation (muted notes remain editable and silent).
- **time stretching**: in arrangement, hold `shift` and drag either edge of a midi clip to scale note positions, lengths, source offsets, loop markers, and retained clip-volume points proportionally while keeping pitch and velocity intact.
- **per-note expression (mpe)**: hex stores per-note pitch, timbre, and pressure on authored notes. when routed to a hosted vst3 instrument declaring per-note tuning or brightness on that midi channel, notes transmit initial expression and live mpe pitch bend / slide (`cc74`) per member channel.
- **computer midi keyboard (`m`)**: press `m` to toggle qwerty note playback on the selected track's instrument. while enabled, letter keys play notes instead of triggering single-letter editing shortcuts.

# recording and retrospective capture

## input quantization

use **`in 1/16 ▾`** in the transport to select `off`, `1/4`, `1/8`, `1/16` (default), or `adaptive`. this setting governs both recorded midi note starts and browser sample insertion with `return`.

- fixed subdivisions act independently of the arrangement snap grid; `adaptive` follows the arrangement's visible grid density.
- recording locks the chosen grid when you click record so later zoom changes cannot alter the in-flight take. monitoring remains immediate at audio-block boundaries, and quantization applies on commit while preserving musical note lengths.

## recording midi notes

1. arm the target track (`○`), select a track with an enabled instrument (native or vst3), and choose **overdub** or **replace** mode on the transport record controls.
2. configure a hardware midi controller in settings (or status bar midi control) or enable the computer midi keyboard (`m`).
3. click **`●`** in the transport to start recording. live notes paint in real time on both the arrangement clip and the piano roll while recording, accounting for the prepared graph's playback latency.
4. click **`●`** again to finish while playback continues, or press `escape` to stop. the finished take commits as one undoable edit. an interrupted take is retained explicitly (`●` retries commit; `×` discards) and is never lost silently.

## recording an audio input

1. click **`in`** in the transport to choose your audio interface or **system default** (matching the project sample rate; grant macos microphone access when prompted).
2. arm one destination track (`○`). use direct hardware monitoring on your interface or click **`mon`** for software monitoring (not both).
3. start playback and click **`●a`** to begin recording; click **`●a`** again to finish and commit the new audio clip as one undoable edit. keep recorded media in place for project reopen.

> [early / underdeveloped] **comping and take lanes**: hex does not yet provide arrangement take lanes or multi-pass loop comping. recorded audio and midi takes commit directly to clips (or overdub existing midi clips), and the rolling audio recorder stores recent excerpts in its own capture drawer rather than on track comp lanes.

## always-on rolling audio recorder

hex runs a continuous rolling audio capture buffer beside the global project spectrum panel so you never miss live improvisations or sound-design accidents.

- press **`command+shift+i`** to toggle rolling recorder isolation on the monitored source (track, return, or main output).
- press **`command+shift+k`** to keep the current rolling audio capture so you can audition and drag excerpts directly into your arrangement.

## retrospective capture midi and capture automation

- **capture midi (`command+option+c`)**: captures notes you played live without clicking record and inserts them into the arrangement as a midi clip.
- **capture automation (`command+option+a`)**: captures recent live parameter tweaks performed without recording armed and writes them directly onto the corresponding automation lanes.

# automation

press **`a`** (or click the toolbar **`a`** button) to toggle **arrangement automation view** across all tracks. clips fade into the background while automation curves own editing. press **`shift+a`** to reveal all active and previously shown automation lanes across the arranger at once.

## editing automation lanes

- click empty lane space to insert a point; drag points to move (`command` gives free beat placement); drag a marquee rectangle to select multiple points (`shift` adds, `command` toggles); drag any selected point to move the selection together; press `backspace` to delete selected points; press `escape` to cancel a held drag.
- right-click a supported device parameter and choose **show automation** (main track automation row) or **add new automation lane** (dedicated lane). track, return, and main headers also provide **automatable parameters…**.
- **show used automation lanes** displays lanes with authored points; **show all automation lanes** restores shown empty lanes and the active parameter preview.
- right-click a lane for **clear automation** (returns to base value) or **hide lane** (keeps the curve active while hiding its lane). parameters with authored curves display a red indicator on the device control and graph handle.

## automation override, lock, and recording

- manually editing an automated parameter overrides its curve without deleting points. right-click the control/lane and choose **re-enable automation**, or click the transport's global re-enable control to restore all overridden lanes.
- **lock automation**: toggles whether automation envelopes move along with clip and time-range edits.
- **live automation recording**: supports touch-style gesture recording (optionally linked to transport record via preferences) and retrospective **capture automation** (`command+option+a`).

> [early / underdeveloped] **automation modes**: classic console **latch** and **write** automation modes are not yet implemented; live automation authoring currently uses touch-style gestures and retrospective capture. host **input gain** and **output gain** lanes are available on native effects across tracks, returns, and main; a few complex internal controls and source-prefix parameters remain non-automatable.

# bouncing, mixing and routing

## fluid bounce workflows

with the arrangement timeline focused (and computer midi keyboard off):

| action | shortcut | behavior |
| --- | --- | --- |
| bounce and deactivate sources | `b` | renders selected clips or time range to a new track below each source track and deactivates the bounced source clips/span in one undo step |
| bounce to new track (keep originals) | `command+b` | renders selected clips or time range to a new track below each source track while keeping originals active |
| mixed-range bounce and deactivate | `shift+b` | renders a time selection across multiple selected tracks (including track devices, gain, pan, and selected group submixes once) to one new mixed audio track and deactivates source clips inside the interval |
| mixed-range bounce (keep originals) | `command+shift+b` | same as `shift+b` while keeping source clips inside the interval active |
| drag-drop bounce | hold `b` while releasing a clip drag | drops a rendered bounce at the destination while leaving the original clips untouched in place |
| bounce in place | track-header menu | replaces the entire track's material in place and removes its printed devices (on a group, collapses the group and its descendants into a single ordinary track containing the fully bounced group output while keeping the group's mixer, sends, and automation live) |

- **automatic release-tail detection**: clip and whole-track bounces retain up to **30 seconds** of instrument/effect release tail (`-80 dbfs` stereo silence threshold with echo lookahead and 50 ms post-tail margin). bounced clips keep the original clip length on the timeline—drag the right edge out to reveal the rendered tail.
- per-track bounces render 32-bit float audio pre-mixer so mixer automation, sends, returns, and main processing stay live. press `escape` to cancel an in-progress bounce; one undo restores the full operation.

## track freeze and flatten

> [early / underdeveloped] **track freeze ui**: project commands (`FreezeTrack`, `UnfreezeTrack`) and persistence support exist in hex's engine and storage layers, but **no menu, context menu, or shortcut exposes track freeze in the ui yet**. use the bounce workflows (`b` / `command+b` / **bounce in place**) today for freezing heavy device chains.

## groups, return buses, multi-output, and sidechain routing

- right-click a track header or empty track area for **insert track** or **insert return track**. return buses stay pinned above **main** in arrangement.
- tracks can be grouped into hierarchical submix buses with shared group devices, mixer controls, and sends.
- **multi-output routing**: multi-output instruments and drum racks can expose distinct output buses to separate mixer paths.
- **sidechain**: `compressor`, `gate`, `filter`, and compatible vst3 effects accept external stereo sidechain keys with dedicated sidechain gain, mix, and eq filtering.

## latency and performance indicators

- **view → track latency indicators**: displays a `lat` badge in track headers; hover to inspect local device latency, post-fader arrival, default route compensation, send alignment, and main output arrival in samples and milliseconds (applied graph delay, excluding hardware interface round-trip).
- **view → track performance indicators**: displays six compact cpu-share segments per track and return header; hover for sampled audio-thread share. dim segments indicate no fresh sample (not zero load). external worker cpu is excluded; indicators are diagnostic and do not by themselves prove dropout causality.

# working with devices, presets and a/b compare

select any track to inspect its device chain in the lower detail strip.

## inserting, organizing, and bypassing devices

- open the device panel **`+`** picker to insert any of the 8 native instruments, 20 native audio effects, 9 native midi effects, or scanned vst3 plug-ins. you can also drag instruments and audio effects from the left browser onto a track header or chain (header drops accept an instrument only when the instrument slot is empty).
- **keyboard navigation**: `left`/`right` moves between devices, `command+a` selects the whole chain, `command+c`/`x`/`v` copies/cuts/pastes devices, `d` duplicates selected effects after the selection, and `x` or `backspace` removes them.
- **drag across tracks**: drag a device header onto another track's arrangement lane or header to move it; hold `option` while dropping to copy it.
- **bypass (`/`)**: click a device header and press `/` to toggle bypass (even mid-parameter-drag—commits the current value and toggles bypass for instant comparison). latency-bearing native effects keep dry audio aligned when bypassed.
- **collapse (`-` / `+`)**: double-click a device title—or press `-` / `+` when focused—to collapse or expand selected devices while keeping header controls and audio processing active.

## universal a/b compare

every native device and hosted vst3 card supports instant two-slot a/b comparison:

- press **`'`** to toggle between **slot a** and **slot b**.
- press **`;`** to copy the active slot to the inactive slot (a → b when a is active, b → a when b is active; keeps the current slot active and is undoable with `command+z`).
- a/b shortcuts stay active even while focusing or dragging non-text controls and graph handles on the device card.

## user presets and `.hexdevice` packages

- every native device supports saving/loading **user presets** (`.hex-device-preset.json`) and **save as default**, preserving both a/b comparison slots and nested device units.
- **factory library note**: hex does not yet ship a bundled factory preset library in the app bundle.
- **`.hexdevice` packages**: hex includes an internal native device package abi, validator, and installer architecture, though all currently shipped devices run from the built-in rust registries.

# modulation and modulators `[early / underdeveloped]`

> [early / underdeveloped] hex's modulation framework is actively under construction. a device-local modulator strip with 16 built-in modulators is functional today on supported devices, but broad daw-wide modulation is not yet implemented. read the exact current scope and limitations below before relying on it in complex patches.

## what works today

eligible device cards expose a **`+ modulator`** strip and shared macro bar supporting up to **32 modulators** and **256 modulation routes per device** (including acyclic modulator-to-modulator routing, host input/output gain modulation, click-to-arm mapping overlays, and drag-depth adjustment).

hex ships **16 built-in modulators**:

- **periodic & random**: `lfo`, `random`, `audio rate`, `steps`, `ramp`
- **envelopes & followers**: `follower` (envelope follower), `adsr`, `ahd on release`
- **performance & macros**: `macro`, `macro-4`, `button`, `buttons`, `note pressure`, `note counter`
- **utility & combiners**: `math`, `mix`

on hosted **vst3 audio effects**, device-local modulators can target up to **16 continuous plug-in parameters**.

## what is not implemented yet

- **strictly device-local**: there is no track-level, project-level, or cross-device modulation. a modulator on one device cannot target a parameter on another device or on the track mixer.
- **limited instrument support**: only `vector` (when running in global voice runtime), `sampler` (loaded resident state), and `fm4` (when bound as a receiving source) currently expose modulator banks. `subtractive`, `wavetable`, `multisample`, `sine`, `drum rack`, and **vst3 instruments** do **not** have modulator panels yet.
- **no midi-processor modulation**: native midi effects do not support modulator banks.
- **narrow per-note expression**: `note pressure` is currently available only on `fm4` source receivers targeting `fm4` carrier weights 1–4.
- **no per-band parametric eq modulation**: on `eq` (`hex.eq`), individual band frequency/gain/q parameters cannot be modulated yet (only `output gain` is modulatable).
- **no source-prefix modulation**: source-owned effect prefix modulation is unsupported.

# hex instrument reference

hex registers **8 native instruments** in the device panel picker. all support user presets, a/b compare, and undo/redo.

## vector (4-operator fm / additive synthesizer)

hex's flagship four-operator fm and additive synthesizer with a complete custom interface:

- **operators & routing**: classic fm routing algorithms plus free oscillator-to-oscillator and oscillator-to-pitch fm modulation matrix; per-operator adsr envelopes with adjustable slopes, end levels, and loop-sync.
- **filter & shaper**: resonant multimode filter with nonlinear circuit drive, waveshaper, dedicated filter envelope, and velocity/key tracking.
- **pitch & modulation**: bipolar pitch envelope, extended lfo with envelope, global voice count, time scaling, tone, transpose, and volume, plus full automation and device-local modulator bank support.
- *note*: the custom harmonic-drawing toolbar inside `vector` is currently disabled in the ui while its interaction contract is finalized.

## sampler

single-sample polyphonic/classic sampler with a custom interactive waveform overview and draggable start/end/loop boundary handles:

- controls for gain, pan, transpose (`±48` semitones), fine detune, sample start/end, loop enable/start/end/crossfade (classic mode), and adsr amplitude envelope.
- supports automation, user presets, and device-local modulators in loaded resident state.
- *limitation*: replacing the currently loaded sample via the instrument panel currently requires classic mode.

## fm4

standalone 4-operator phase-modulation synthesizer kernel exposing `op1`–`op4` ratio, level, and phase, full 4×4 modulation matrix, carrier weights, and adsr envelope. renders using generic parameter rows; supports automation, user presets, and device-local modulators (including `note pressure` on carrier weights when bound as a source receiver).

## subtractive

bounded 2-oscillator band-limited subtractive synthesizer (mipmapped waveforms, semitones/detune/level per oscillator, 24 db/oct dual tpt svf low-pass filter with cutoff and resonance, adsr envelope, up to 64 voices). renders using generic parameter rows; supports automation and presets, but does not yet expose a modulator bank.

## sine

minimal zero-parameter analytic sine-wave instrument, tuning-aware for quick testing and microtonal reference auditioning.

## wavetable `[early / underdeveloped]`

> [early / underdeveloped] `wavetable` has a complete borrowed-pcm dsp oscillator kernel (`table position`, `gain`, `attack`, `release`, `interpolation`, `voice limit`), but currently exposes only a generic 6-row parameter panel and **has no ui workflow yet to load or import custom wavetable pcm files**.

## multisample `[early / underdeveloped]`

> [early / underdeveloped] `multisample` implements resident key-zone and velocity-layer playback in the engine (`gain`, `overlap policy`, `voice limit`), but currently exposes only a generic 3-row parameter panel and **has no key-zone, velocity-layer editor, or sample-mapping ui yet**.

## drum rack `[early / underdeveloped]`

> [early / underdeveloped] `drum rack` routes midi notes to per-pad instruments and multi-output ports in the engine (with backend pad-drop support), but currently renders via generic parameter rows and **does not yet have a dedicated visual pad-grid ui**.

## unregistered rack and hardware devices `[early / underdeveloped]`

> [early / underdeveloped] `audio rack` and `instrument rack` exist in `hex-lattice` (with depth-2 nesting, macro variations, and key/velocity zones), and `external instrument`, `external audio effect`, and `hardware send/return` prototypes exist in `hex-audio`, but **none of these are registered in the device catalog or insertable from the ui yet**.

# hex audio effect reference

hex ships **20 native audio effects**, all available in both the left browser and the device panel `+` picker. all support live automation (with host input/output gain lanes across tracks, returns, and main), device-local modulators, a/b compare, and user presets.

## eq and utility

- **`mix`** (custom ui): gain, stereo balance, stereo width, channel selector, left/right phase invert, mono, mute, mid/side toggle and balance, dc removal, and bass mono (cutoff + audition).
- **`eq`** (custom ui — sparse dynamic parametric eq, `hex.eq`): up to 64 authored nodes across stereo, l/r, or m/s banks (bell, low/high shelf, low/high cut 12–48 db/oct, notch) plus output gain and live pre/post fft spectrum.
  - grab and drag the response curve (or hold `command` and drag empty graph space) to create and position a band in one audible gesture — grabbing the left/right sides always creates low/high shelves, the bottom interior creates a notch, and the interior creates a bell. double-click empty graph space on the left/right sides to create low/high cuts (bottom interior creates a notch; elsewhere creates a bell).
  - drag a marquee rectangle to select multiple nodes (`shift+command` toggles), drag any selected node to move the group, `command`-drag a bell node vertically to adjust its q factor, `command`-click an existing node to delete it, or press `backspace` to delete selected nodes with their automation.
- **`eq` (fixed 8-band)** (custom ui — `hex.eq8`, zero-latency rbj parametric eq): stereo, l/r, and m/s modes, 8 filter shapes, band audition solo, output gain, live fft spectrum. hold `shift` to draw a marquee, drag to move selected bands together, or press `backspace` to disable selected bands while keeping their fixed slots. *(note: currently shares the display label `eq` with sparse parametric `hex.eq`.)*
- **`eq three`** (generic parameter rows): 3-band dj isolator eq with flat-sum linkwitz-riley crossovers (`24 db/oct` lr4 / `48 db/oct` lr8), low/mid/high gains (`-60` to `+6 db`), kill switches, and crossover frequencies.
- **`channel eq`** (generic parameter rows): 3-band musical channel strip with 80 hz high-pass filter, 100 hz low shelf, proportional-q mid bell (`120–7500 hz`), 3.5 khz high shelf, and output trim.

### live fft spectrum analyzer

every visible `eq` and `eq8` panel (including on returns and main) and the global project spectrum share one calibrated analyzer:

- a full-scale `1 khz` sine touches `0 dbfs`.
- curves apply a `4.5 db/octave` tilt around `1 khz` with `1/12`-octave smoothing, immediate attack, and ~250 ms release.
- a fainter peak-hold line holds recent peaks for 1 second before decaying slowly (main output only on the project spectrum). toggle **spectrum** on any eq card to pause its analyzer; hidden panels automatically pause analysis.

## dynamics

- **`compressor`** (custom ui): peak, rms, expand, feed-forward, and feed-back modes; threshold, ratio, attack, release, knee, makeup, auto release/makeup, lookahead, dry/wet, live gain-reduction meter, and external stereo sidechain with gain, mix, and eq filtering.
- **`limiter`** (custom ui): lookahead brickwall limiter/maximizer with gain, ceiling, release, auto release, stereo/m-s link, lookahead, routing, mode, maximize, threshold, output, and live gain-reduction meter.
  - *true-peak note*: true-peak mode keeps every sample at or below the ceiling, though an external itu-r bs.1770 meter can read up to ~`0.3 db` higher on heavily gated transients. placing a limiter on a track or return is currently significantly heavier than placing one on main.
- **`gate`** (custom ui): noise gate and ducker (`flip`) with threshold, return (hysteresis), floor, attack, hold, release, lookahead, live meter, and external stereo sidechain with eq filtering.

## filter, distortion and lo-fi

- **`filter`** (custom ui — auto filter): multimode filter with 12/24 db slopes, nonlinear circuit models + drive, beat-synced stereo lfo (shape, sync, phase, spin), and envelope follower with hold and external key/sidechain.
- **`saturator`** (custom ui): 2× oversampled waveshaper with 8 transfer curves (including custom waveshaper shaping controls), drive, output, dry/wet, base, color eq (`freq`/`width`/`depth`), soft clip, and dc filter.
- **`overdrive`** (custom ui): band-pass pre-filtered distortion with frequency/bandwidth response graph, drive, tone, dynamics preservation, and dry/wet.
- **`rattle`** (custom ui): 2× oversampled one-knob stereo grit/drive shaper (`0–100%` drive with 11 visual diamonds that tighten with drive and turn red when automated; 11-sample linear-phase halfband fir latency, automatically compensated). loudness-compensated so raising drive adds progressive grit, slew limiting, and high-band re-saturation rather than raw volume jump.
- **`erosion`** (generic parameter rows): audio-rate phase-modulation degradation (`noise`, `wide noise`, `sine`) with frequency, width, and amount.
- **`redux`** (generic parameter rows): sample-rate reducer and bitcrusher with rate, jitter, bits, shape, pre-filter, post-filter, and dry/wet.

## time, space, modulation and pitch

- **`reverb`** (custom ui): resonant input filters (`20 hz–20 khz`, `q 0.1–10`), predelay, early reflections (`spin`, `shape`), diffusion network (`size`, `decay`, `diffusion`, `scale`, `density`, low/high shelf damping, stereo `chorus`), `smooth` transition mode, `freeze` (`flat`/`cut`), `reflect`, `diffuse`, `stereo` width, and `dry/wet`. stop and seek clear the tail; loop wraps preserve it; bypass keeps internal history warm.
- **`delay`** (custom ui): independent left/right delay times (`1–5000 ms` or tempo-synced up to `16 s` with percentage offsets and `link`), `repitch`/`fade`/`jump` time-change modes, `ping pong`, `freeze`, interactive bandpass filter graph, expandable `lfo` modulating delay and filter, `hi quality` interpolation, `eq loudness` mix law, `feedback` (`0–95%`), and `dry/wet`.
- **`chorus`** (custom ui): stereo chorus with rate, amount, delay, feedback, width, high-pass filter, warmth, and dry/wet.
- **`phaser-flanger`** (generic parameter rows): multi-mode phaser, flanger, and doubler with notch count, center frequency, delay, feedback, lfo (shape, rate, amount, phase), and dry/wet.
- **`shifter`** (custom ui): pitch shifter, frequency shifter, and ring modulator with tempo-synced delay, stereo lfo (wave, sync, rate, duty, stereo, spin), envelope follower, drive, tone, wide/window modes, and output.
- **`pan`** (custom ui — auto pan): stereo auto-panner and tremolo with amount, rate/sync, right phase, waveform, mode, offset, shape, invert, stereo, and spin.

# hex midi effect reference

hex registers **9 native midi effects** (all bounded, real-time safe, bypass-safe with proper note-off tracking, and supporting user presets and a/b compare):

> [early / underdeveloped] **midi effect ui and browser exposure**: all 9 midi effects currently render with generic parameter rows, do not support modulator banks, and are insertable only from the device panel `+` picker (they do not yet appear in the left browser).

| device | what it does & key controls |
| --- | --- |
| **`pitch`** | transposes incoming notes by semitones (`pitch`, `lowest`, `range`, `overflow`: `clamp`/`drop`/`fold`). |
| **`chord`** | builds up to 6 harmonic voices per note (`shift 1..6` intervals + `velocity 1..6` scalers). |
| **`velocity`** | shapes note velocity dynamics (`mode`, `out low`, `out high`, `lowest`, `range`, `drive`). |
| **`scale`** | constrains incoming notes to a musical scale (`base`, `transpose`, `lowest`, `range`, `overflow`). |
| **`random`** | deterministic splitmix64 note pitch randomization (`chance`, `choices`, `scale`, `sign`, `seed`, `overflow`). |
| **`cc control`** | generates and smooths two midi cc lanes (`a`/`b` enable, cc number, value, min, max, `channel`, `conflict`, `slew`). |
| **`note length`** | reshapes gate durations (`trigger`, `mode`, `length` `1–10000 ms`, `sync`, `gate` `1–200%`, `retrigger`). |
| **`arpeggiator`** | rhythmically steps held chords (`style`, `rate`, `gate`, `steps`, `distance`, `retrigger`). |
| **`midi rack`** | bounded 2-branch midi rack (depth-2 nesting); generic ui only. |

# third-party plug-ins (vst3, clap, au)

## vst3 plug-in hosting

hex hosts vst3 instruments and audio effects out-of-process via a native helper bridge on macos apple silicon, protecting the host process from plug-in crashes.

- **scanning**: in the browser's vst3 section, click **scan vst3** to discover new or changed plug-ins in enabled folders. hold `option` while clicking **scan vst3** to force a full rescan and retry previously failed bundles.
- **capabilities**: supports audio effects, instruments, stereo sidechain, vst3 processor midi output routing, parameter automation and touch recording, universal a/b compare, mpe per-note tuning/brightness (when declared by the plug-in), up to 16 modulated targets on vst3 audio effects, and offline export (including real-time fallback where required).
- **spacebar transport focus**: **space controls transport in vst3 editors** is enabled by default in settings so plain `space` plays/pauses even when a plug-in window has focus (turn off and restart hex to pass plain `space` to plug-ins).
- *packaging note*: local `./release` beta builds exclude optional external vst3 helper profiles unless configured; check your package's release notes if vst3 hosting is unavailable in a given build.

## clap and audio units (au) `[early / underdeveloped]`

> [early / underdeveloped] **clap and au plug-in hosting**:
>
> - **clap**: hex includes an offline/controlled clap bundle scanner (`hex-clap-scan`) for discovery and static metadata inspection only. **clap audio and midi plug-in hosting is not yet implemented.**
> - **audio units (au)**: au plug-in hosting is **not implemented** (coreaudio/auhal is used strictly for macos hardware audio i/o).
> - **vst3 limitations**: vst3 hosting is macos arm64 only, and vst3 instruments do not yet expose a device-local modulator panel.

# microtonal tuning and mts-esp

press **`command+option+t`** to open hex's built-in microtonal tuning editor and live mts-esp master.

- **repeating-scale editor**: drag scale degrees directly along an interactive pitch line, snap degrees to a just-intonation (ji) lattice, inspect harmonic analysis and interval plots, and explore the generative variation palette.
- **built-in auditioning**: audition scales immediately with the integrated tuning synth via qwerty keyboard or hardware midi input before applying them to your tracks.
- **presets**: save and load portable tuning presets alongside your projects.
- **live mts-esp master**: hex broadcasts the active project tuning live as an **mts-esp master**, allowing compatible external microtonal vst3 plug-ins to follow hex's scale in real time alongside tuning-aware native instruments.

# exporting audio and stems

select the time range to render and press **`command+shift+e`** (or choose **file → export wav…**).

## output targets and formats

- **export outputs**: **main mix**, **selected tracks**, **shared returns**, or **selected stems and shared returns**.
- **formats**:
  - **wav**: `16-bit pcm` (tpdf-dithered), `24-bit pcm` (rounded), or `32-bit float` (preserves levels above `0 dbfs` without clipping). for 16-bit and 24-bit outputs, the status line reports any clipped samples.
  - **flac**: `16-bit` or `24-bit` lossless compression.
- export format is chosen per export and is not stored in the project file. offline rendering remains available even when live audio output is unavailable.

## verification, overwrite custody, and limitations

- file-backed audio clips undergo offline integrity verification before reading and before publishing; missing or altered source media leaves existing destination files untouched. choose an export path separate from your source media.
- when overwriting an existing file, hex retains a backup copy of the previous file and displays its path after export (remove retained backups manually when no longer needed).
- an interrupted or cancelled export may leave hidden `.hex-export-<pid>-<number>.tmp` staging files beside the destination; inspect before deleting.
- **unsupported export formats**: mp3, aac, ogg, aiff, and standard midi file (`.mid`) export are not currently supported.

# audio, midi and application settings

open settings via **hex → settings…** or **`command+,`**.

- **audio output settings**: choose your macos output device, preferred sample rate (`44.1`, `48`, `88.2`, `96`, `176.4`, or `192 khz`), and hardware buffer size (`64`, `128`, `256`, `512`, or `1024` frames). if the toolbar reports unavailable output, check macos device connections, click the sample-rate / `offline` pill in the toolbar, and choose **restart audio engine**.
- **audio input selection**: choose your physical recording input device via **`in`** in the transport (multi-channel arbitrary i/o pair routing beyond stereo is not yet generally configurable).
- **midi input & mpe**: select a midi input port and channel (also accessible from the status bar midi pill), use **refresh** to rediscover devices, or choose **off** to disconnect. unavailable saved ports never silently switch to another device. for mpe controllers, match lower/upper zone, member channels, and pitch-bend range to your hardware.
- **vst3 & workflow preferences**: toggle **space controls transport in vst3 editors** (restart required) and automation-with-record preferences.

# keyboard shortcut reference

shortcuts apply when the corresponding workspace or panel has focus and no text/numeric input is active. when the computer midi keyboard (`m`) is active, single-letter note keys play your instrument instead of editing shortcuts.

## global, file, and transport

| action | shortcut |
| --- | --- |
| new project / open project | `command+n` / `command+o` |
| save / save as | `command+s` / `command+shift+s` |
| export audio / stems | `command+shift+e` |
| undo / redo | `command+z` / `command+shift+z` |
| play or pause / stop or cancel | `space` / `escape` |
| toggle metronome | `§` |
| switch workspace (arrangement ↔ console) | `tab` / `shift+tab` |
| toggle computer midi keyboard | `m` |
| toggle browser | `command+option+b` |
| open microtonal tuning / mts-esp editor | `command+option+t` |
| capture midi / capture automation | `command+option+c` / `command+option+a` |
| rolling recorder isolate / keep capture | `command+shift+i` / `command+shift+k` |
| settings | `command+,` |
| open changelog | `command+shift+l` |
| report issue / request | `command+shift+r` |
| quit hex | `command+q` |

## navigation, zoom, and view

| action | shortcut |
| --- | --- |
| toggle zoom to fit / restore previous view | `z` |
| fit entire arrangement extent | `command+0` |
| horizontal zoom in / out | `command+=` / `command+-` |
| pan left / right | `option+left` / `option+right` |
| global vertical waveform zoom in / out / reset | `command+option+=` / `command+option+-` / `command+option+0` |
| coarser / finer grid | `+` / `-` |
| toggle grid snap | `command+4` |
| toggle arrangement automation view / reveal all lanes | `a` / `shift+a` |
| toggle compact track overview / reset track heights | `command+h` / `h` |
| toggle section focus | `q` |

## tracks, clips, sections, and markers

| action | shortcut |
| --- | --- |
| add track / add midi track / add midi clip | `t` / `command+shift+t` / `command+shift+m` |
| rename selected track or locator | `command+r` |
| solo / additive solo selected track(s) (primary global hotkey) | `s` / `shift+s` |
| mute / unmute selected track(s) (primary global hotkey) | `\` |
| split clip or section at selection edges / cursor | `e` |
| group selected clips (or extract event) | `g` |
| independent duplicate / linked alias duplicate | `d` / `command+d` |
| make linked alias unique | `shift+i` |
| reverse selected clips | `r` |
| toggle active (mute/unmute clips, tracks, events, audio selection) | `c` or `/` |
| delete selected clips / tracks / devices | `x` or `backspace` |
| quantized paste in place | `v` |
| copy / cut / paste selection | `command+c` / `command+x` / `command+v` |
| copy / cut / paste / duplicate / delete song-wide time | `command+shift+c` / `x` / `v` / `d` / `backspace` |
| momentary time-selection tool | hold `2` |
| momentary fade handles / create fades or crossfade | hold `f` / `command+f` |
| set scope from selection & loop / toggle transport loop | `l` or `w` / `command+l` or `command+w` |
| add arrangement locator / previous & next locator | `i` / `command+option+left` & `right` |
| drop temporary review marker at live playhead | `command+i` |
| toggle track focal point / delete focal mark | `8` / hold `8` + click |
| delete section marker only | `option+command+backspace` |

## bouncing, devices, browser, and midi editor

| action | shortcut |
| --- | --- |
| bounce and deactivate sources / bounce keeping originals | `b` / `command+b` |
| mixed-range bounce and deactivate / keep originals | `shift+b` / `command+shift+b` |
| drag-drop bounce at destination | hold `b` while releasing clip drag |
| previous / next device / select all devices in chain | `left` / `right` / `command+a` |
| bypass device / collapse or expand device | `/` / `-` or `+` |
| device a/b compare (`a` / `b` / copy active / copy `a→b` / copy `b→a`) | `,` / `.` / `;` / `option+,` / `option+.` |
| browser navigate / preview / collapse / random / activate | `up` & `down` / `right` / `left` / `r` / `return` |
| midi editor: toggle draw mode / select all / octave up & down | `b` / `command+a` / `shift+up` & `shift+down` |

# development maturity, known limitations and roadmap gaps

hex is active alpha software on macos apple silicon. the table below summarizes every subsystem that is currently `[early / underdeveloped]`, backend-only, or not yet implemented, so you know exactly what to expect today.

| subsystem | current status | concrete gaps & limitations |
| --- | --- | --- |
| **modulation & modulators** | `[early / underdeveloped]` | 16 device-local modulators work on supported devices + vst3 effects, but no cross-device/track modulation, no modulator panel on `subtractive`/`wavetable`/`multisample`/`drum rack`/vst3 instruments/midi effects, narrow per-note expression (`fm4` only), no per-band `eq` modulation. |
| **browser tagging** | `[early / underdeveloped]` | persistent sample catalog + tag editor exist, but tagging works on `.wav` samples only (not devices/vst3/presets/midi/folders), no ui for creating/renaming/deleting/re-parenting tag hierarchy, custom tags omitted from top tag selector, codec/rate/duration filters & catalog sorting not exposed in ui. |
| **wavetable, multisample & drum rack ui** | `[early / underdeveloped]` | dsp/engine kernels work, but all three render with generic parameter rows only—no wavetable pcm importer ui, no multisample key/velocity zone editor, and no drum-rack pad grid yet. |
| **audio/instrument racks & hardware i/o devices** | `[early / underdeveloped]` | `audio rack` and `instrument rack` (in `hex-lattice`) and `external instrument`/`external audio effect`/`hardware send-return` (in `hex-audio`) are not registered or insertable in the ui. |
| **midi effects browser & ui** | `[early / underdeveloped]` | all 9 native midi processors work in dsp and device picker, but use generic parameter rows, have no modulator banks, and are not listed in the left browser. |
| **clap & au plug-in hosting** | `[early / underdeveloped]` | clap supports offline bundle scanning only (no hosting); audio units (au) hosting is not implemented; vst3 hosting is macos arm64 only. |
| **track freeze / flatten** | `[early / underdeveloped]` | engine commands and storage persistence exist, but zero ui menus or shortcuts are wired yet (use bounce workflows instead). |
| **comping & take lanes** | not implemented | no multi-pass arrangement take lanes or comping tools yet. |
| **groove pool / swing** | not implemented | no global groove extraction or swing quantization engine yet. |
| **midi learn & control surface scripts** | not implemented | hardware midi input/recording and mpe work, but there is no daw-wide midi cc learn table or hardware controller scripting framework. |
| **automation latch / write modes** | not implemented | touch-style gesture recording and retrospective capture work; latch and write modes are not implemented. |
| **video track** | not implemented | no video import or synchronized video playback. |
| **factory preset library** | not implemented | user presets and save-as-default work on every native device, but no factory preset library is bundled yet. |
| **export formats** | partial | wav (`16/24/32f`) and flac (`16/24`) supported; no mp3, aac, ogg, aiff, or `.mid` export. |
| **platforms** | macos arm64 only | windows, linux, and intel macs are not supported. |

## additional operational notes

- **streamed media modified during playback**: if a file-backed sample is moved or deleted while playing, hex continues playing already-verified pages until stop or reopen (which prompts to relink). if the file's bytes change on disk, hex refuses playback rather than playing corrupted audio.
- **performance claims**: headless benchmark measurements on one apple silicon machine do not guarantee physical device deadlines on your hardware; long 100-track live sessions have not yet completed soak qualification.
- **native testing**: automated unit and headless checks do not substitute for human interaction, listening, and physical hardware testing.

# diagnostics, logs and reporting issues

## in-app issue reporter (`command+shift+r`)

choose **hex → report issue / request...** (`command+shift+r`) to submit a bug report or feature request directly from hex.

- reports redact sensitive paths/tokens automatically, slice relevant diagnostic logs within bounded size limits, and queue safely in an offline outbox if you are disconnected.
- always include the exact hex version and source revision, macos version, audio interface, concrete reproduction steps, expected vs. actual result, and whether the issue survives quitting and reopening. keep original projects and media untouched.

## inspecting diagnostic logs

click the **log** button beside the version label to open the diagnostic log viewer:

- the current session opens first; use **previous session**, **next session**, and **refresh** to browse retained sessions (timestamps are in utc).
- narrow entries using category, time window, and search (for example, search `level=error`). use **older lines** and **newer lines** to page through large sessions.
- click a row to inspect details below; click a first row, `shift`-click a last row, and choose **copy selection** to copy a redacted excerpt (capped at 1 mib). review excerpts for private paths or project names before sharing externally.

## in-app changelog (`command+shift+l`)

press **`command+shift+l`** inside hex to open the offline, build-embedded changelog for your installed version. for repository-built test packages, `TESTING.md` lists the finite human verification checklist for that build.
