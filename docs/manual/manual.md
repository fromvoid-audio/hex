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

## what's new in 0.1.4

### highlights

- carry clips and browser samples between arrangement and console by pressing `tab` during a drag. supported transfers copy clips while retaining their originals.
- copy whole console scenes into arrangement. use `shift+option`-drag to copy representable arrangement scenes into console; unsupported layouts are refused.
- drag an arrangement time selection through `tab` to empty console cells. supported multitrack selections copy across adjacent tracks.
- drag arrangement audio clips onto browser folders or places to collect independent bounced wav files without changing the arrangement.

### instruments and effects

- new native effects: `declick` repairs isolated short clicks, `transient shaper` adjusts attack and sustain, and `clipper` offers oversampled hard clipping with drive and ceiling controls.
- adjust parametric eq node q with the mouse wheel and cut slope with `shift`-wheel. the `grab peak` toggle controls spectrum peak grabbing.
- press backtick (`` ` ``) to open the selected track's device chain. console mixer strips now show device slots and bypass state beside their meters.

### arrangement, editing and mixing

- blank projects start with one console scene. double-click an empty console cell to create a midi clip, and drag scene names to reorder rows.
- arrangement sections are now called scenes throughout the editor.
- press `u` to lock arrangement play start at the cursor or selection start. press again at the same position to unlock, or at another position to move the lock.
- use `y` to toggle object and time selections. with an arrangement clip focused, `command+a` selects all clips on its track.
- press `q` in the focused piano roll to quantize selected note starts, or all note starts when none are selected, to the current grid while retaining note lengths.
- configure automatic split fades and a default fade length in settings. use `option+f` on unfaded arrangement clips and `command+option+f` for selection fades or crossfades.
- resize the audio clip inspector and use its grouped sample and timing controls. new audio clips inherit sample names, and stacked stem tracks take their imported clip names.
- delivered track-volume and native-device automation now appears in arrangement lanes while recording.
- toggle the spectrum and waveform pane from the toolbar. export filenames default to the project name, and newly generated track names avoid duplicates.
- unmuting or soloing a track also unmutes its enclosing groups.

### fixes and stability

- recover moved media using saved folder paths and find renamed samples by exact content where fingerprints are available. audition ambiguous matches before choosing.
- project saves bound optional media preparation so slow reads cannot stall publication indefinitely. macos save panels attach to hex.
- preserve authored track and return names on project open, and retain local media access when an open project folder is renamed.
- merged bounces become active at the confirmed playback cut. rendered range replacements preserve exterior fades, and bounce previews do less waveform work.
- mid-clip arrangement auditions use de-clicking without softening clip onsets. waveform detail remains stable during horizontal pans.
- restored `tab` switching after mixer adjustments and toolbar view changes. background imports no longer interrupt track drags, and outside releases retire sample drags.
- fixed repeated macos vst3 dropdown ordering that caused flicker, preserved plug-in reopening when stop cancels pending play, and restricted window dragging to empty top-toolbar space.

## what's new in 0.1.3

### highlights

- save the current project as your default template for new projects, or reset the template to start blank again.
- tap `l` to place a temporary review bookmark at the play point. click to jump to it, or hold `l` and click to remove it. use `w` to loop the selection and hold `w` while clicking a section's play button to loop that section.
- press `shift+v` to paste the arrangement clipboard as bounced audio. hold `shift+b` while dragging clips or a time range to merge the bounce into the destination track, including its source track.
- use `fx` to bypass processing on a track or on main while keeping instruments audible. use `mono` on main to sum its output to mono. both controls save with the project.

### instruments and effects

- hover over the parametric eq's spectrum to slow and freeze it, then pull down on a peak to make a focused bell cut. drag near the graph sides for shelves, double-click there for cuts, or press `/` to toggle selected bands in either eq.
- adjust controls directly in the compressor and gate live displays. the compressor also offers configurable attack and release curves.
- press `'` to switch device a/b slots and `;` to copy the active slot. the trailing device `+` stays visible, and a collapsible, resizable `out` section gives output devices their own space.

### arrangement, editing and mixing

- drag selected clips between tracks or drag a time selection between tracks to create new tracks. use `y` to turn a selection into a time selection and drag vertically with `e` to split across the tracks you cross.
- use `command+g` or `option+g` to consolidate audio or midi in place. audio and midi clip editors now have separate loop, play-start, and clip-end controls. fade edits can apply across selected audio clips.
- use `s` for isolated solo, `shift+s` for additive solo, `option+s` to clear regular solos, `shift+option+s` for locked solo, and `\` to mute tracks. locked solos are violet and save with the project.
- resize and pan across console columns, search track routing menus by typing, and double-click a group count badge to set a visual track-count warning.
- restore overridden automation from its inline re-enable controls. hover over the collections heading to reveal its edit toggle.
- choose input and monitoring in settings. open output recovery from the toolbar's sample-rate pill and find the installed version in the changelog.

### fixes and stability

- opening a project now shows verification progress and lets you cancel. file-backed media checks run in parallel, and audio imports preserve track and group rename focus.
- active bounces show progress and lock the affected clips or ranges. hex runs one bounce at a time, avoids unnecessary vst3 tail waits, and keeps grouped tracks together when adopting rendered audio.
- fixed clicks, dropouts, and timing drift on quantized section jumps. starting from a stopped position uses a short fade-in, and muting playing clips releases held notes.
- vst3 popups stay above the floating editor, plug-in settings survive device moves, and lane-only automation edits keep effect editors open. soloed destinations retain their sidechain keys, and the metronome keeps its enabled state across playback starts.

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
- **core workspaces**: hybrid audio/midi tracks, arrangement view, console (session) clip/scene launcher, first-class arrangement sections, linked clip aliases (`command+d`), non-destructive event-container clip grouping (`g`), and 6 audio warp modes (`beats`, `re-pitch`, `tones`, `texture`, `complex`, `complex+`).
- **fluid bouncing and capture**: per-track, muted-source, mixed-range, group-submix, in-place, and hold-`b` drag-drop bouncing with up to 30 seconds of automatic release-tail detection; always-on rolling audio recorder and retrospective **capture midi** (`command+option+c`).
- **built-in sound engine**: 14 native audio effects (`mix`, `eq`, `eq8`, `compressor`, `limiter`, `gate`, `filter`, `saturator`, `overdrive`, `rattle`, `reverb`, `delay`, `chorus`, `pan`), 5 native instruments (`vector`, `sampler`, `fm4`, `subtractive`, `sine`), 16 device-local modulators, live pre/post fft spectra, universal a/b compare, and out-of-process vst3 plug-in hosting.
- **microtonal tuning**: built-in repeating-scale tuning editor (`command+option+t`) with ji lattice snapping, harmonic analysis, audition synth, and live mts-esp master broadcasting.
- **project safety**: versioned schema persistence and migration, verified file-backed audio streaming, missing-media relinking, multi-tier explicit recovery, and in-app diagnostic log viewer.

# standout features

hex is its own workstation with its own features, architecture, and interpretation of what a daw can be. while it draws inspiration from proven ideas across many daws, it is built from the ground up in native rust and gpu-accelerated gpui around original workflows designed for speed, musical structure, and non-destructive sound design.

## what makes hex stand out

1. **hybrid tracks** hold audio and midi clips under one track identity, mixer strip, and device chain.
2. **arrangement scenes** move, copy, and replace musical passages together with their tracks, tempo, meter, gain, locators, focal points, and device automation. use `q` to focus on the tracks in a scene or launch scenes at quantized boundaries.
3. **track focal points (`8`)** mark which tracks carry the arrangement at a given moment and spotlight their headers as the playhead passes through.
4. **peer linked clip copies (`command+d`)** share edits across siblings. use `shift+i` to detach one copy for a variation or `d` to make an independent copy.
5. **non-destructive event grouping (`g`)** keeps audio sources editable inside a single clip. use `command+g` or `option+g` when you want to consolidate the selection into rendered audio with track effects left live.
6. **bounce workflows** render clips, time ranges, or a group submix. hold `shift+b` while dragging to merge into the destination track, or use `shift+v` to paste the arrangement clipboard as bounced audio.
7. **integrated microtonal tuning** lets you edit and audition a scale with `command+option+t` and broadcast it live to compatible vst3 plug-ins via mts-esp.
8. **retrospective capture** gives you a rolling audio recorder for tracks, returns, and main (`command+shift+k`), alongside capture midi (`command+option+c`) and capture automation (`command+option+a`).
9. **device a/b compare and live spectra** let you switch between two settings with `'`, copy the active slot with `;`, and pull a narrow bell cut directly from a frozen peak in the parametric `eq` spectrum.
10. **temporary review bookmarks** let you mark the audible playhead with `l`, revisit a spot by clicking its marker, and remove it with hold `l` + click. bookmarks stay out of project history.
11. **live re-patching and recovery** combine short de-click fades on routing changes, verified file-backed playback, atomic project saves, and explicit recovery checkpoints.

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
- in arrangement, press `u` with the computer midi keyboard off to lock play start at the current edit position or selection start. press it again at the same position to unlock. press it at a different position to move the lock there.
- normal pause and stop apply a brief de-click fade. seeking during playback crossfades smoothly from the old position to the new one. pausing releases held arrangement and session instrument notes so resuming plays subsequent note starts cleanly without retriggering old held notes.
- right-click the **play** button to configure playback options:
  - **note chase** (on by default, remembered across launches): when on, normal arrangement starts, live seeks, and scene launches retrigger midi notes whose gates cross the destination while preserving their original note-off times. when off, only note starts at or after the destination play. normal session clip and scene launches apply the same choice to a clip's initial source window; later loop passes always play. changing note chase applies to subsequent launches without interrupting active notes.
  - **play with history**: in arrangement view, prepares earlier song history before the cursor and ignores note chase. session midi source cueing retains its own no-chase behavior, and offline export is unaffected.

- starting playback from a stopped position away from the beginning uses a short fade-in to prevent mid-sample clicks. the metronome keeps its enabled state when playback starts and when settings are restored.

# hex concepts

## hybrid tracks

every ordinary track in hex owns a single stable identity, one mixer channel strip, one device chain, and both audio and midi clips. clip and source kind determine how an item edits and plays—never an artificial track type restriction. you can place audio recordings, warped loops, and midi sequences on the same track in arrangement view or in separate scene cells in console view.

## arrangement view and console view

press `tab` (or click the top header switcher) to switch between **arrangement view** (linear timeline) and **console view** (clip/scene matrix and vertical mixer). both views operate on the same live project document; switching views does not duplicate tracks or interrupt audio.

- keep holding a clip or browser sample drag while pressing `tab` to switch workspaces and continue to a supported drop target.

## scope bar vs. transport loop

the **scope bar** at the top of the arranger and in each clip editor defines a time span called the **scope**. the bar highlights when you hover over it.

- with the computer midi keyboard off, press `w` in arrangement to frame selected clips, a time selection, or selected scenes and enable looping. press `w` again on identical bounds to toggle looping while keeping the scope in place.
- press `command+l` or `command+w` to toggle the existing transport loop while keeping its bounds.
- `space` starts at the time-selection start or edit cursor. starting before the scope plays into it and loops, while starting after its end plays on. moving or resizing the scope during playback follows the same rule.
- in the audio and midi clip editors, the clip's loop brace, play start, and clip end have separate controls.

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

- opening a project shows verification progress and lets you cancel while the project is being checked.
- choose **file → save as default template** to use the current project as the starting point for new projects. choose **file → reset default template** to start future projects blank again.

## quitting with work in progress

quitting from the dock or **hex → quit hex** (`command+q`) prompts if there are unsaved changes, an export in progress, or an unresolved retained recording take. choose **cancel** to return and save, or **discard** to close.

## missing media and relinking

if audio files moved since a project was saved, hex opens the **missing files** panel (also available anytime via **file → open and relink media…**):

- **locate…**: pick one moved file; siblings from the same original folder at matching relative paths resolve automatically.
- **locate project folder…**: choose a moved project folder to match saved paths beneath it, including older bounces kept in separate subfolders.
- **search folders…**: recursively scan chosen folders. where saved, an exact audio-file fingerprint can find a renamed copy. older files use the saved name, length, and sample rate. use **audition** to compare candidates before choosing. save as adds fingerprints for readable sources within the save’s fingerprint budget.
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

- **collect bounced samples**: drag selected arrangement audio clips onto a browser folder or named place to render independent wav files there. the arrangement clips remain unchanged. existing destination files are not overwritten.

## collections

hex provides editable color-coded **collections** in the browser sidebar (up to 8 active customizable color/name collections in edit mode). drag samples, native devices, or vst3 plug-ins onto any collection to organize favorites across folders and categories.

hover over the **collections** heading to reveal the edit toggle.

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

- click a track's colored name block to select it. `shift`-click selects a contiguous range, `command`-click toggles individual tracks, and `command+r` renames the focused track.
- drag a selected track name vertically to reorder the selected block in one undo step.
- with a track header focused, `command+c` copies, `command+x` cuts, `command+v` pastes after the selection, and `command+d` duplicates selected tracks with mixer settings, automation, devices, and clips. duplicates and pasted tracks receive unique numbered names when names collide. use **duplicate tracks without clips** in the header menu to start with an empty timeline.
- drag the header's right edge to widen names or its bottom edge to resize the row. drag the top edge of main to resize main. hold `option` while dragging to resize all visible ordinary tracks and main together, or hold `option` and scroll over a header to step its height.
- press `command+h` to toggle compact overview and restore custom heights. press `h` with the computer midi keyboard off to reset heights.
- press `s` to isolate the selected tracks or release their existing isolated solo. use `shift+s` for additive solo, `option+s` to clear regular solos, `shift+option+s` to toggle locked solo, and `\` to toggle mute. violet locked solos persist alongside regular solos and save with the project.
- a group header's count badge reflects scene focus. double-click it to set a visual track-count warning limit. you can still add tracks above that limit, and new tracks inherit the group color when automatic group coloring is enabled.

## clips, dragging, snap-back, and splitting

- drag a clip header to move it. drag its edges to trim, hold `shift` to stretch, or hold `option` on the right edge to repeat the clip. the first-repeat seam handle is in the top third of a looped clip.
- select a clip in arrangement and press `command+a` to select all audio and midi clips on its track.
- select multiple clips and drag them between tracks together. near the original song position, clips snap back to their exact original time. hold `command` to bypass snap-back and grid snapping.
- hold `'` and choose the red **mute** brush. paint across a track or group to silence that span during playback. hiding marks keeps mutes active. click the mark with the same brush to erase it.
- select a track and click **×** beside a brush in the picker or mark editor to clear all its marks on that track. **delete type** removes a custom type and its marks across the project.
- press `e` to split at the edit cursor or both time-selection edges. a vertical cursor drag with `e` splits clips on every track it crosses.
- drag a time selection and press `r` to reverse the pattern in place. hex splits clips at the selection edges and mirrors the clips and gaps within those edges on each selected track. undo once to restore the original clips.
- without a time selection, press `r` to toggle reverse playback for selected audio or midi clips. fades retain their timeline positions. frame-based audio reverses in frames, and warped audio and midi reverse in the clip's beat clock.
- use `c` or `/` to toggle activation for the focused selection. muted clips dim their names and note previews. right-click a clip to choose its accent or muted visual flavor.

## time selection, momentary tool, paste, and zoom

- **momentary time-selection tool (`2`)**: hold `2` anywhere over arrange clips, audio events, piano-roll notes, or velocity bars (even with draw mode on) to force an i-beam time selection; release `2` to return to normal editing.
- **power-of-two indicator**: a dark dot follows a time selection's dragged corner whenever its musical length is a power of two (such as 2 or 4 beats).
- **clipboard and quantized paste (`v`)**: `command+c`/`x`/`v` copy, cut, and paste clip/time selections (pasting into a time selection fills the selection). press `v` for **quantized paste in place**.
- **zooming and navigation**:
  - `z` toggles **zoom to fit** (fitting the active selection or content in time and selected tracks vertically) and restores your exact previous viewport, track heights, and scroll position on the second press.
  - `command+0` fits the full arrangement extent; `command+=` / `command+-` zoom horizontally; `option+left` / `option+right` pan horizontally; `+` / `-` make the grid coarser/finer; `command+4` toggles grid snapping.
  - `command+option+=` / `command+option+-` / `command+option+0` adjust or reset global vertical waveform zoom across the arranger.

- press `y` to switch between an arrangement time range and the whole clips it overlaps on the tracks it covers. in the piano roll, `y` switches between a time range and the whole notes it overlaps. drag an arrangement time selection between tracks to create new tracks for the selected material.
- press `shift+v` to render the arrangement clipboard as audio at the paste destination. see [fluid bounce workflows](#fluid-bounce-workflows).

## fades and crossfades

- hold `f` (with computer midi keyboard off) to reveal momentary fade handles on audio clips; edited fades stay visible.
- drag upper corner squares to adjust fade length, drag the curve diamond to reshape (double-click to straighten an s-curve), `option`-drag fade endpoints to adjust floor gain, hold `shift` for fine drag, and double-click an endpoint to reset fades.
- **create fades from time selection (`command+option+f`)**: select a range at the start or end of an audio clip to create an s-curve fade-in or fade-out. select across a join between two eligible ordinary audio clips to extend source handles and create a complementary crossfade in one undo step.
- select multiple audio clips before editing a fade to apply the edit across the selected clip instances.
- **default edge fades (`option+f`)**: select arrangement audio clips without a time selection to add default-length fades to clips with neutral fades. clips with existing authored fades are left unchanged.
- in settings, choose **auto fade on split** and a **default fade length** from 1 to 100 ms. automatic split fades are off by default; the initial default length is 5 ms. split fades apply at newly cut edges while preserving exterior fades.

## arrangement locators and temporary review markers

- **arrangement locators (`i`)** are saved with the project. press `i` at the edit cursor or time-selection start, click a locator to play from it, or drag to move it (`command` inverts snapping). double-click or press `command+r` to rename it, and press `backspace` to delete it. use `command+option+left` and `command+option+right` to navigate. locators inside a scene inherit its color and automatic names such as `verse.1`.
- **temporary review bookmarks (`l`)** capture the audible playhead during playback or the play-start position while stopped. click a bookmark to jump to it. hold `l` and click its line or a handle to remove it. bookmarks clear when you close or reopen the project and stay out of undo history.

## track focal points

select a time range across one or more tracks (or clips, or a scene with tracks selected) and press `8` to toggle a **track focal point**.

- focal spans highlight clips and empty track time with a translucent secondary-color overlay and border rail.
- during playback (or at the stopped play mark), track headers spotlight in real time whenever the playhead sits inside a focal point on that track.
- hold `8` and hover any focal mark to illuminate it, then click it to delete that mark directly.
- focal points save with the project and follow all song-wide scene and time edits.

# arrangement scenes and song structure

the scene lane at the top of the arranger turns musical form (intro, verse, chorus, bridge) into editable structural blocks.

## automatic scene 1

in a new project, adding the first arrangement audio or midi clip automatically creates **scene 1** spanning bar 1 through the latest clip end (rounded to full bars). while automatic, scene 1 grows and shrinks as you edit clips and disappears if all clips are removed. renaming or recoloring keeps auto-sizing active; manually resizing, moving, splitting, adding, duplicating, pasting, or deleting scenes locks the lane to manual control.

## moving, copying, replacing, splitting, and marker-only edits

- **selection**: click a scene header to select; `shift`-click selects a contiguous range; `command+shift`-click toggles individual scenes.
- **move or copy**: drag a scene header to move its full musical content across all tracks, tempo, meter, gain, locators, focal points, and device automation (closing the old gap atomically). hold `option` to copy instead of moving. dropping onto a highlighted scene body **replaces** that scene's content and ripples later music by the length difference.
- **splitting**: with the scene lane focused, press `e` to split a scene; the new right-hand scene automatically receives a fresh random semantic color.
- **marker-only edits**: hold `option+command` before or during a drag (or press `option+command+backspace`) to resize, move, or remove scene markers without moving any music.
- **scene clipboard**: click the scene lane to place the scene cursor; `command+c`, `command+x`, and `command+v` cut, copy, and ripple-paste whole scenes across all tracks, advancing the cursor for repeated pastes.
- **song-wide time commands**: from any arrangement time selection or selected scene, use `command+shift+c` (copy time), `command+shift+x` (cut time and close gap), `command+shift+v` (ripple-paste time), `command+shift+d` (duplicate time), and `command+shift+backspace` (delete time and close gap).

## scene focus and live scene launch

- **scene focus (`q`)** hides tracks with no unmuted clips in the focused scenes and keeps parent groups and selected empty tracks visible. the border distinguishes a scene ready to filter, a changed filter, and a current filter. press `q` again to restore all tracks.
- **live quantized launch** starts playback from a scene at the toolbar's launch quantization boundary. click the scene's play button or press `return` with the scene focused. hold `w` while clicking the scene's play button to launch it in a loop, or use the toolbar's scene autoplay and loop controls.

# console (session) view

press `tab` to switch to **console view**, which presents one scene/clip grid cell per track/scene alongside vertical mixer strips and return buses.

- blank projects start with one scene. double-click an empty track cell to create a midi clip and open its editor, or drop a sample into the cell. use the toolbar’s **add scene** button for more rows.
- drag a scene name onto another scene name to move the whole row. the line shows where it will land. you can also select a scene and press `command+option+up` or `command+option+down`.
- drag a console scene by its header, press `tab` while holding it, and drop it onto the arranger's main lane. the arranger gets an independent scene and one pass of each audio and midi clip on its original track. use free timeline space for the scene.
- shift-option-drag an arranger scene header, press `tab` while holding it, and drop on a console scene name or in the space just below the last name. the console inserts an independent copy when every occupied track has one clip starting with the scene and the scene length can be retained. it refuses offsets, multiple clips on one track, and processed audio that the console slot cannot represent.
- drag a console clip, press `tab` while holding it, and drop onto a track lane in the arranger to copy it. the console slot keeps its original clip.
- drag a forward arranger midi clip or a plain audio clip, press `tab` while holding it, and drop onto any empty console track cell. the arranger keeps its original clip.
- select a clip cell or scene and press `return` to launch it quantized to the toolbar's launch dropdown. outgoing audio clips fade briefly when replaced by a new launch.
- duplicating a clip in console places the copy in the next empty cell on the same track and adds a scene when needed.
- the lower clip editor follows the launched cell's live playhead position and loop wrap while that cell owns its track.
- **current scope**: arrangement view is currently the primary deep-editing surface; some directed-clip transfers (such as reversed midi clips) and live audio recording remain arrangement-only.

- each mixer strip lists devices in chain order below the peak readout. scroll over the list to see more devices, or hover over a slot to read its full name. dimmed slots indicate bypassed devices.
- scroll or pan horizontally to reach offscreen console tracks. drag a column edge to resize the track column.

- drag an arrangement time selection, press `tab` while holding it, and release over an empty console track cell to copy the selected material. multitrack ranges map across adjacent tracks. each populated destination cell must be empty and receive one representable clip without a leading gap; unsupported transfers are refused. the arrangement originals remain in place.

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

- to consolidate arrangement clips in place, select audio or midi clips or an arrangement time range and press `command+g` or `option+g`. audio consolidation renders clip processing into a flat clip before the track's device chain, leaving track effects live. use plain `g` to keep audio sources editable inside an event container.
- new audio clips take the sample filename without its extension. select a clip and press `command+r` to rename it. the audio inspector shows the clip name. hover over it to see the source filename.
- drag the divider beside the waveform to resize the audio inspector. narrow it to stack the controls or widen it to see sample and clip settings side by side. press `escape` during a drag to restore the previous width.
- hover over a time field to see its frame count. enter seconds with an `s` suffix, such as `7.5s`, or type a whole number for frames.
- use the audio editor's loop brace, play-start marker, and clip-end handle to edit those bounds independently.

## event fades and clip gain

- inside the audio event editor, hold `f` to display fade controls on an event, drag upper squares for fade length, diamonds for curve shape, lower squares for trimming (`command` opts into grid), or `option`-drag endpoints for floor gain. select an edge range and press `command+option+f` to fit a fade to the selection.
- **clip and event gain**: hold `option` and drag vertically on an arrangement audio clip's top edge (between trim corners) or an event's top edge to adjust gain in db; hold `shift` for fine precision. when multiple audio clips are selected, gain changes apply relatively across the selection.

## warping, warp pins, and audio clip pitch

hex provides six warp modes: **`beats`**, **`re-pitch`**, **`tones`**, **`texture`**, **`complex`**, and **`complex+`**.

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
- **quantize notes**: press `q` in the focused piano roll to snap note starts to the nearest line of the current grid. if notes are selected, only those notes move. with an empty selection, the shortcut quantizes all notes in the clip. note lengths stay fixed. if the grid is off or snapping would overlap notes on the same pitch, the notes stay in place.
- **time stretching**: in arrangement, hold `shift` and drag either edge of a midi clip to scale note positions, lengths, source offsets, loop markers, and retained clip-volume points proportionally while keeping pitch and velocity intact.
- **per-note expression (mpe)**: hex stores per-note pitch, timbre, and pressure on authored notes. when routed to a hosted vst3 instrument declaring per-note tuning or brightness on that midi channel, notes transmit initial expression and live mpe pitch bend / slide (`cc74`) per member channel.
- **computer midi keyboard (`m`)**: press `m` to toggle qwerty note playback on the selected track's instrument. while enabled, letter keys play notes instead of triggering single-letter editing shortcuts.

- in the piano roll, adjust the loop brace, play-start marker, and clip-end handle independently. moving play start slips where the clip begins playing within its source.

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

1. open **hex → settings…** and choose your interface or **system default** under **audio input**. grant macos microphone access if prompted.
2. choose **software** under **monitoring** to hear the armed input through hex, or choose **hardware** and monitor directly through your interface. arm the destination track.
3. start playback and use the audio record button in the transport. click it again to finish and commit the take as one undoable edit. keep recorded media in place for project reopen.

> [early / underdeveloped] **comping and take lanes**: recorded takes commit directly to clips. arrangement take lanes and multi-pass loop comping are still unavailable.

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

- use the inline re-enable button on an overridden lane to restore that lane in one click. a device's automation indicator shows when its automation is overridden, and a device-level re-enable control restores its overridden automation.

- while recording automation, delivered track-volume and native-device parameter changes appear in the arrangement lanes.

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

- **merge bounce into a track** — hold `shift+b` before or during a clip or time-selection drag and drop onto the destination track. the destination can be the source track. when merging across tracks, hex renders each track’s gain, pan, mute and their automation before adding the audio. the destination fader returns to unity, pan to center and mute to off because those settings are in the audio. same-track copies keep their live mixer. dropping material back at the same time counts the destination only once.
- **paste bounce** — press `shift+v` to render the arrangement clipboard to audio on the destination track at the active time-selection target or snapped edit cursor.
- hex runs one bounce at a time. the active bounce displays progress and locks the affected clips, ranges, or tracks until it finishes or is cancelled. whole-track bounce in place also works on group children, and merged range bounces stay inside their enclosing group where applicable.

## track freeze and flatten

> [early / underdeveloped] **track freeze ui**: project commands (`FreezeTrack`, `UnfreezeTrack`) and persistence support exist in hex's engine and storage layers, but **no menu, context menu, or shortcut exposes track freeze in the ui yet**. use the bounce workflows (`b` / `command+b` / **bounce in place**) today for freezing heavy device chains.

## groups, return buses, multi-output, and sidechain routing

- right-click a track header or empty track area for **insert track** or **insert return track**. return buses stay pinned above **main** in arrangement.
- tracks can be grouped into hierarchical submix buses with shared group devices, mixer controls, and sends.
- **multi-output routing**: multi-output instruments and drum racks can expose distinct output buses to separate mixer paths.
- **sidechain**: `compressor`, `gate`, `filter`, and compatible vst3 effects accept external stereo sidechain keys with dedicated sidechain gain, mix, and eq filtering.

- type in a track input or output dropdown to filter routing choices by fuzzy search. soloed destinations keep their external sidechain keys active, and sidechain routing can be edited while a vst3 instrument plays.
- use **fx** on a track or on main to bypass its processing while keeping instruments audible and individual device bypass settings intact. use **mono** on main to sum its output to mono. these controls are available in arrangement and console and save with the project.

- unmuting a member track or enabling its solo also unmutes its enclosing groups. solo remains assigned to the member track.

## latency and performance indicators

- **view → track latency indicators**: displays a `lat` badge in track headers; hover to inspect local device latency, post-fader arrival, default route compensation, send alignment, and main output arrival in samples and milliseconds (applied graph delay, excluding hardware interface round-trip).
- **view → track performance indicators**: displays six compact cpu-share segments per track and return header; hover for sampled audio-thread share. dim segments indicate no fresh sample (not zero load). external worker cpu is excluded; indicators are diagnostic and do not by themselves prove dropout causality.

# working with devices, presets and a/b compare

select a track and press backtick (`` ` ``) to open its device chain in the lower detail strip.

## inserting, organizing, and bypassing devices

- click the trailing `+` to open the device picker. the last insertion slot stays visible, and intermediate slots reveal `+` on hover. you can also drag instruments and audio effects from the browser onto a track header or chain. an instrument drop onto a header requires an empty instrument slot.
- on tracks, groups, returns, and main, use the far-right **out** section to organize output devices separately. collapse or resize it as needed, or pan inside it with the middle mouse button.
- `left` and `right` move between devices, `command+a` selects the chain, `command+c` / `command+x` / `command+v` copy, cut, and paste, `d` duplicates selected effects, and `x` or `backspace` removes them.
- drag a device header onto another track to move it, or hold `option` while dropping to copy it.
- press `/` with device headers selected to toggle bypass together in one edit. latency-bearing native effects keep dry audio aligned when bypassed.
- double-click a title or press `-` or `+` with the device focused to collapse or expand it while processing stays active.

## universal a/b compare

every native device and hosted vst3 card supports instant two-slot a/b comparison:

- press **`'`** to toggle between **slot a** and **slot b**.
- press **`;`** to copy the active slot to the inactive slot (a → b when a is active, b → a when b is active; keeps the current slot active and is undoable with `command+z`).
- a/b shortcuts stay active even while focusing or dragging non-text controls and graph handles on the device card.

click the a/b control to switch slots, or right-click it to copy the active slot. with the device in focus, `'` toggles slots and `;` copies the active slot to the other slot.

## user presets and `.hexdevice` packages

- every native device supports saving/loading **user presets** (`.hex-device-preset.json`) and **save as default**, preserving both a/b comparison slots and nested device units.
- **factory library note**: hex does not yet ship a bundled factory preset library in the app bundle.
- **`.hexdevice` packages**: hex includes an internal native device package abi, validator, and installer architecture, though all currently shipped devices run from the built-in rust registries.

# modulation and modulators `[early / underdeveloped]`

> [early / underdeveloped] hex's modulation framework is actively under construction. a device-local modulator strip with 16 built-in modulators is functional today on supported devices, but broad daw-wide modulation is not yet implemented. read the exact current scope and limitations below before relying on it in complex patches.

## what works today

use the **dial** button for macros and the **wave** button for modulators. each open strip has a thin left border in its button’s color. click either empty `+` slot to add a macro or choose a modulator. once a source is in place, use the remaining `+` to add another.

select a device, then open **project → modulators** in the browser to see its sources and destinations. drag a signed percentage up or down to preview the depth. use **map** on a free output or **remap** on an existing route, then choose a destination. **back** leaves the route unchanged. remapping keeps the depth, range and on/off state. undo restores the previous destination.

eligible devices support up to **32 modulators** and **256 modulation routes per device** (including acyclic modulator-to-modulator routing, host input/output gain modulation, click-to-arm mapping overlays, and drag-depth adjustment).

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
- **modulating envelopes** — activate **map** on a modulator and select attack, decay, sustain or release on an oscillator, filter, pitch or lfo envelope. for the filter, turn it on and set **env st** above or below zero to hear the envelope. release time is taken at note-off, so later changes leave the ringing note alone.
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

hex provides native audio effects through the left browser and the device panel `+` picker. effects support live automation, a/b compare, and user presets; supported device panels also expose device-local modulators.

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

- editor popups stay above the floating plug-in window. automation lane edits keep vst3 effect editors open, and moving a vst3 device between chains preserves its live settings.

## clap and audio units (au) `[early / underdeveloped]`

> [early / underdeveloped] on macos apple silicon, clap bundles can be scanned and their descriptors appear in the plug-ins browser. the release includes work on clap processing and editor support behind the scenes. browser insertion remains limited to vst3.
>
> audio units plug-in hosting is not implemented. hex uses coreaudio and auhal for macos hardware audio i/o.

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

- the export filename defaults to the project name.

## verification, overwrite custody, and limitations

- file-backed audio clips undergo offline integrity verification before reading and before publishing; missing or altered source media leaves existing destination files untouched. choose an export path separate from your source media.
- when overwriting an existing file, hex retains a backup copy of the previous file and displays its path after export (remove retained backups manually when no longer needed).
- an interrupted or cancelled export may leave hidden `.hex-export-<pid>-<number>.tmp` staging files beside the destination; inspect before deleting.
- **unsupported export formats**: mp3, aac, ogg, aiff, and standard midi file (`.mid`) export are not currently supported.

# audio, midi and application settings

open **hex → settings…** or press `command+,`. choose **audio** for devices and project audio, **playback** for live mode and recording, **editing** for clip and track defaults, **midi & plug-ins** for controllers and plug-in editors, or **appearance** for colors and waveform display.

under **editing → remove silence**, drag **sensitivity** or click the value to enter a threshold in dbfs. raising it from `-60` to `-40` treats more quiet audio as silence. lower it to preserve softer sounds. **min silence** sets how long the audio must stay below the threshold. **lead pad** and **trail pad** keep a margin before and after each sound. changes are saved automatically and apply the next time you run **remove silence**. **reset** restores all four defaults.

- **audio output** — choose the macos output device, preferred sample rate (`44.1`, `48`, `88.2`, `96`, `176.4`, or `192 khz`), and hardware buffer size (`64`, `128`, `256`, `512`, or `1024` frames). for output recovery, open the toolbar's sample-rate or **offline** pill and choose **restart audio engine**.
- **audio input and monitoring** — select an input device or **system default** under **audio input**, refresh the device list if needed, and choose **hardware** or **software** monitoring. finish recording before changing these settings.
- **midi input and mpe** — select a port and channel in settings or from the status-bar midi control. choose **refresh** to rediscover ports or **off** to disconnect. match the mpe zone, member channels, and pitch-bend range to your controller.
- **vst3 and recording preferences** — configure **space controls transport in vst3 editors** and automation recording with transport record. restart hex after changing the vst3 editor preference.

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
| quit hex | `command+q` outside the midi editor |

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
| toggle scene focus | `q` |

## tracks, clips, scenes, and markers

| action | shortcut |
| --- | --- |
| add track / add midi track / add midi clip | `t` / `command+shift+t` / `command+shift+m` |
| rename selected clip, track or locator | `command+r` |
| isolate selected tracks / toggle additive solo | `s` / `shift+s` |
| clear regular solos / toggle locked solo | `option+s` / `shift+option+s` |
| mute or unmute selected tracks | `\` |
| split at selection edges or cursor / split across touched tracks | `e` / vertical cursor drag with `e` |
| select all clips on the focused arrangement clip's track | `command+a` |
| group clips or extract an audio event / consolidate in arrangement | `g` / `command+g` or `option+g` |
| independent duplicate / linked alias duplicate | `d` / `command+d` |
| make linked alias unique | `shift+i` |
| reverse clips or a time selection | `r` |
| toggle activation for the focused selection | `c` or `/` |
| delete selected clips, tracks, or devices | `x` or `backspace` |
| toggle object and time selection / momentary time-selection tool | `y` / hold `2` |
| quantized paste in place | `v` |
| copy / cut / paste selection | `command+c` / `command+x` / `command+v` |
| copy / cut / ripple-paste / duplicate / delete song-wide time | `command+shift+c` / `command+shift+x` / `command+shift+v` / `command+shift+d` / `command+shift+backspace` |
| show fade handles / create selection fades or crossfade | hold `f` / `command+option+f` |
| apply default fades to selected unfaded audio clips | `option+f` |
| lock, move, or unlock arrangement play start | `u` |
| set scope and loop / toggle existing transport loop | `w` / `command+l` or `command+w` |
| launch a scene in a loop | hold `w` and click the scene's play button |
| add locator / navigate to previous or next locator | `i` / `command+option+left` or `command+option+right` |
| place or remove a temporary review bookmark | tap `l` / hold `l` and click the bookmark |
| toggle track focal point / delete focal mark | `8` / hold `8` and click |
| delete scene marker only | `option+command+backspace` |

## bouncing, devices, browser, and midi editor

| action | shortcut |
| --- | --- |
| bounce and deactivate sources / keep originals | `b` / `command+b` |
| mixed-range bounce and deactivate sources / keep originals | `shift+b` / `command+shift+b` |
| drag-drop bounce / merge bounce into destination track | hold `b` / hold `shift+b` while dropping |
| paste arrangement clipboard as bounced audio | `shift+v` |
| open the selected track's device chain | backtick (`` ` ``) |
| previous / next device / select all devices | `left` / `right` / `command+a` |
| bypass selected devices / collapse or expand device | `/` / `-` or `+` |
| toggle device a/b / copy active slot to other slot | `'` / `;` |
| toggle selected eq nodes / adjust bell q in parametric eq | `/` / `command`-drag a bell vertically |
| browser navigate / preview / collapse / random / activate | `up` and `down` / `right` / `left` / `r` / `return` |
| quantize selected midi note starts, or all note starts with an empty selection | `q` |
| midi editor draw mode / select all / octave up or down | `b` / `command+a` / `shift+up` or `shift+down` |

| adjust parametric eq node q / cut slope | wheel over node / `shift`-wheel over cut node |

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

clap remains `[early / underdeveloped]`. scanned descriptors are visible in the plug-ins browser, and the hosting foundations in this release are still behind the scenes. see [third-party plug-ins](#third-party-plug-ins-vst3-clap-au).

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

click the changelog icon or press `command+shift+l` to see the installed hex version and its offline release notes. for repository-built test packages, `TESTING.md` lists the human verification checklist for that build.
