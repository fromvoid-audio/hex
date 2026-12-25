::: {.cover}
![d03_ti_porozumet_b1 · 143 bpm. track 28 is selected. the eq and utility controls below the arrangement belong to that track.](images/song.png){width=100%}

**read the song from left to right.** the purple bass part continues while the peach parts enter and drop out. follow the vertical lines down to the colored scene strip to see where each phrase sits in the song.

**read the sound from top to bottom.** the upper display compares the main output with track 28. the lower graph shows what the eq does to that track. the narrow meters at the right edge of each row show which tracks are sounding.

[start a project](#your-first-five-minutes) · [try the workflows](#standout-features) · [find a shortcut](#keyboard-shortcut-reference) · [release notes](#whats-new-in-hex)
:::

```{=typst}
#contents()
```

# welcome to hex

open a project and press `space`. the **arrangement** shows when each part plays. press `tab` for the **console**, where you can trigger clips and mix the same tracks. press `tab` again to return to the timeline.

## how to use this manual

the cover shows a working project during playback. zoom in on the pdf or open a figure in its own browser tab to read small controls. the examples with **kick & hat**, **sub bass** and **lead synth** use hex’s demo so you can follow the same parts from the arrangement to the console. use your own sounds for the exercises. save a copy before trying changes to a song you want to keep.

- **new to hex?** [make a first loop](#your-first-five-minutes), then [turn a console row into a passage](#console-session-view).
- **playing in a part?** [tap in browser samples](#play-samples-from-the-browser-with-enter), [play the clipboard](#play-the-clipboard-with-v) or [repeat a loop across a range](#fill-a-time-selection-with-a-pattern).
- **editing a song?** [reorder scenes](#arrangement-scenes-and-song-structure), [keep repeated parts linked](#linked-clip-copies-aliases) or [print a submix](#fluid-bounce-workflows).
- **troubleshooting?** start with [missing media](#missing-media-and-relinking), [recovery](#explicit-multi-tier-recovery) or [diagnostics](#diagnostics-logs-and-reporting-issues).

## before you use a shortcut

**bold** names controls. `keys` refer to the focused panel. if a letter plays a note, switch off the computer midi keyboard with `m`. if it appears in search, leave the text field and click the panel you want to edit.

| key | in arrangement | with another panel focused |
| --- | --- | --- |
| `q` | focus a scene’s tracks | quantize note starts in the piano roll |
| `b` | bounce a selection | toggle draw mode in the piano roll |
| `'` | toggle the mark brush | switch a/b on a device |
| `command+d` | link whole clips | duplicate tracks when a track header has focus |

hex is in active alpha. **[early / underdeveloped]** identifies a partial workflow. check [known limitations](#development-maturity-known-limitations-and-roadmap-gaps) before planning a session around one.

# standout features

play a rhythm into the arrangement, turn it into a pattern, then build a song around it. try the first three exercises on an empty track alongside a beat you already like. leave the computer midi keyboard (`m`) and automation view (`a`) off.

| what you want to play | what to press | where it lands |
| --- | --- | --- |
| [a browser sample](#play-samples-from-the-browser-with-enter) | `enter` on a sample row | at the playhead on the selected track |
| [a cut or copied hit or phrase](#play-the-clipboard-with-v) | `command+c` or `command+x`, then tap `v` | at the playhead on each tap |
| [a repeating pattern](#fill-a-time-selection-with-a-pattern) | `command+c`, select a range, then `command+v` | across the selected time |

## play samples from the browser with enter

![the demo browser. project → samples lists sounds already in the song. select a sample row to play it into the arrangement.](images/sample-list.png){width=78%}

1. select an empty arrangement track. set **in** in the top toolbar to **1/8** and press `space` to start the beat. leave playback running.
2. open the browser with `command+option+b` if it is hidden. click a short wav file in a folder under **places**, or choose **project → samples** and click a sound. use `right` to preview a file.
3. count **one and two and three and four and**. tap `enter` (the `return` key on a mac) on each **and**. four clips appear on the selected track. each tap places the start on the nearest eighth note.
4. use `up` or `down` to choose another short sound. tap it on beats two and four in the next bar. play both bars back to hear the change.

these are edits you can keep without arming a track. use short sounds and clear space because a new placement can replace audio underneath it. if `return` does nothing, check that a sample row has focus and the cursor is out of the search field.

**keep a sample ready while changing tracks.** focus a sample in the browser and press `c` to mark it. select a destination track and tap `v` during playback. switch tracks and tap `v` again to place the same sound there. the mark stays with the sample when you browse elsewhere. press `c` on the marked sample to clear it. cutting or copying an arrangement clip returns `v` to clipboard placement.

## play the clipboard with v

![a selected bass phrase in the demo. click the clip header to copy the whole phrase, or hold 2 and drag across a shorter passage.](images/clipboard-source.png){width=100%}

1. pick a short arrangement clip, or hold `2` and drag over a hit and the silence that follows it. release `2`. press `command+c` to copy or `command+x` to cut and leave a gap. **let go of command.**
2. choose the destination track by clicking its header. for midi, choose a track with an instrument. start playback if it is stopped.
3. tap plain `v` in rhythm. try a hit on beat one, another on the **and** of two, then two close together at the end of the bar. each tap places the same material again. use `command+z` once to take back the last tap.
4. try the same gesture with a longer phrase. leave room for it to finish between taps. change tracks between phrases to hear the same notes through another instrument.

**choose the feel.** `v` and browser `enter` share the [input grid](#input-quantization). try **1/16** for tighter subdivisions or **off** to keep your timing. the neighboring launch setting controls scenes. even with a time range highlighted, plain `v` follows the playhead. use `command+v` for the range.

**check the sample mark first.** when a browser sample is marked, `v` places that sample. cut or copy an arrangement clip or time range to clear the mark and play the clipboard.

**keep the attack of a hit.** when you tap `v` during playback, hex preserves the start of the sound. try marking a short percussion sample with `c` and tapping `v` repeatedly to build a rhythm.

**change tracks without missing a beat.** click a destination track and tap `v` while the mouse button is still down. when a browser sample is marked, hex plays it through the destination track while preparing the placement.

## fill a time selection with a pattern

![the demo’s sub bass row. the highlighted space before bass a spans the four bars of the intro. the two-bar phrase fits twice.](images/fill-range.png){width=88%}

1. click the **bass a** clip header and press `command+c`. for a pattern made of several clips, hold `2` and drag over the exact cycle before copying. include any rest at the end so the next repeat starts on time.
2. on the destination row, hold `2` and drag from the start of bar 1 to the start of bar 5. release `2`. check the selection edges before pasting, especially over existing music.
3. press `command+v` once. listen from bar 1. the phrase starts at bars 1 and 3, then the original **bass a** starts at bar 5.

a continuous loop can extend as one clip. separate hits keep their gaps.

**try an uneven length.** paste a two-bar phrase into five empty bars. you get two complete passes and the first bar of a third. hex trims the last pass at the selection edge. click once to leave just an edit cursor and `command+v` places a single copy there.

## focus on a scene with q

![intro focused. kick & hat, lead synth, chords and texture have parts here. follow the visible rows to the right to see their later clips.](images/intro-focus.png){width=100%}

1. click **intro** in the colored lane beside **main**. press `q` with the arrangement focused. tracks with active clips in the intro stay in view, together with their parent groups and any armed tracks.
2. click **verse** in the same lane. watch the track list change as the bass enters. `shift`-click the neighboring **chorus** to see the tracks used across both passages. focus changes what you see. it leaves the mix and loop alone.

![verse focused. percussion and sub bass appear, while texture drops out of view. the highlighted scene below the tracks has moved to verse.](images/verse-focus.png){width=100%}

**borrow a track from another scene.** press `q` until the full list returns. select a previously hidden track without changing the scene selection, then press `q` again. the extra row stays available so you can write a new part there.

**watch the status line.** if a track becomes empty during an edit, hex keeps it visible. when the status offers a refresh, press `q` to hide unneeded rows, then `q` again to leave focus. in the piano roll, `q` quantizes notes. click the scene lane first.

## build a song by rearranging scenes

![the demo starts with four equal passages. read the bottom strip from intro through outro. the verse starts at bar 5 and the chorus at bar 9.](images/scenes.png){width=100%}

1. **divide the song.** with sixteen bars of music in one automatic scene, click inside the bottom scene lane at bar 5 and press `e`. repeat at bars 9 and 13. select each header and use `command+r` to name the four passages **intro**, **verse**, **chorus** and **outro**. skip this step if your scenes are already in place.
2. **make a second verse.** hold `option` and drag the **verse** header to the boundary just before **outro**. release at the insertion line. the outro moves later and the first verse stays in place. if the whole outro lights up, move to its edge before releasing to avoid replacing it.
3. **bring the hook back.** repeat with **chorus**, again inserting just before **outro**. the order is **intro → verse → chorus → verse → chorus → outro**. six four-bar scenes now make a 24-bar song.
4. **try another order.** drag the first chorus header without a modifier to the boundary before the first verse. the drums, bass, lead and automation move together. play through the new transition, then press `command+z` to compare with the previous order.

hold `w` and click a scene’s play triangle to loop it while refining the part. use [marker-only edits](#moving-copying-replacing-splitting-and-marker-only-edits) when the music already lands correctly and only the boundaries need to move.

## put a recording and an instrument on one track

![the demo console. follow lead synth down from its clip slot through the hall send to vector, eq and the channel fader.](images/mixer.png){width=57%}

1. add a track with `command+shift+t`. drop **vector** from the browser onto its header and create a midi clip with `command+shift+m`.
2. draw a short phrase in the piano roll. return to arrangement and drop a wav into empty space just after the phrase on the same row.
3. play across the join. select the two clips in turn. the lower editor switches between notes and audio while the track keeps one mixer strip. move the fader to hear both change level.

use [hybrid tracks](#hybrid-tracks) for a synth line that answers a recorded phrase. use separate tracks when the two parts need independent faders.

## show who carries the melody

![the mark picker over the demo. choose a visual mark for the handoff. mute changes what plays.](images/marks.png){width=40%}

1. click the arrangement, hold `'` and use the arrow keys to highlight a visual mark. release the key to choose the brush.
2. drag over the last two bars of the verse on the lead track, then over the first two bars of the chorus on the answering track. tap `'` to leave brush mode.
3. start just before the transition. watch the track highlight change as the playhead passes from one part to the other. the marks follow the music if you move the scene.

[track focal points](#track-focal-points) also covers erasing a stroke and clearing a single mark type.

## write one hook and give the last repeat a different ending

![the demo has four adjacent phrases on each row. use the clip header to select a whole phrase. matching colors alone do not tell you whether copies are linked.](images/phrases.png){width=100%}

1. select a whole midi clip with space after it. press `command+d` twice. look for the link symbols in the headers.
2. edit a note in the middle copy. play the first and last copies to hear the same change. any member can supply the edit.
3. select the last clip header, press `shift+i` and change its last note. only that ending changes. the first two still share edits.

use `d` for an independent copy from the start. see [which edits travel](#linked-clip-copies-aliases) before changing fades or trimming a repeat.

## turn several hits into one editable phrase

![the cover project. a row of closely spaced hits sits between two longer recordings. staying on one row keeps the other layers out of the edit.](images/rhythm.png){width=100%}

1. select several audio clips on one track and press `g`. drag the resulting clip by its header. the hits and the gaps between them move together.
2. open **events**, select one hit and press `/`. loop the phrase to hear the gap. press `/` again to bring the hit back.
3. to pull a hit back onto the arrangement as a separate clip, select the event in the lower editor and press `g` there.

choose `command+g` when you want [one flat audio clip](#clip-grouping-and-event-editing-g) with the track effects still available to adjust.

## print a drum loop and keep the sources

![demo mixer. drums is the group on the left. kick & hat and percussion feed it and send different amounts to hall.](images/sends.png){width=82%}

1. hold `2` and drag a two-bar time selection across the drum parts. release `2` and press `w` to hear the range.
2. press `command+shift+b` for one mixed track with the sources still active. solo the result before judging its level. playing both versions together can make the loop sound louder.
3. extend the right edge of the print to check for a release tail. if you want to silence the originals inside the range automatically, undo the bounce and use `shift+b`.

for a reusable sample, drag the rendered audio clip onto a browser folder. for a different destination inside the song, see [drag and paste bounces](#fluid-bounce-workflows).

## compare a scale against a familiar interval

![the tuning editor. use the pitch line to change a degree and the audition controls to check the interval by ear.](images/tuning.png){width=100%}

1. press `command+option+t`. choose **enable tuning** if needed. play a root and a second pitch on the audition synth. listen to them separately, then together.
2. move just the second degree along the pitch line. repeat the same two notes and listen for changes in the pulsing between them. choose **snap ratios** to try a nearby ratio.
3. save the scale as a preset. check the same passage on a tuning-aware instrument before adding other parts. a plug-in must support [mts-esp](#microtonal-tuning-and-mts-esp) to follow the broadcast.

## rescue a sound you played before pressing record

![the recorder sits at the right of the spectrum. check the source before the next pass.](images/recorder.png){width=100%}

1. if the sound is still in the rolling buffer, press `command+shift+k` now. audition the kept audio and drag the useful part to an empty arrangement lane.
2. for a different performance, decide what you want to keep. a return captures the effect path. main captures the mix. use `command+shift+i` to toggle isolation for the monitored source.
3. if the notes matter more than the sound, try `command+option+c` instead. inspect the new midi clip. for recent parameter moves use `command+option+a` and inspect the automation lane.

[retrospective capture](#recording-and-retrospective-capture) has a limited history. start a regular recording when you need the whole take.

## compare an eq cut at the same point in the song

![track 28 during playback. the pale eq curve shows the filter shape. the finer traces show the signal. the selected high shelf reads 566.21 hz.](images/peak.png){width=100%}

1. loop a short passage, select the track and choose **open / focus device chain** from the command palette (`command+shift+p`). select **eq**. check that the other comparison slot is safe to overwrite.
2. press `;` to copy the active setting to the other slot. press `'` to switch to that copy. enable **grab peak**, hover over the spectrum until it settles and pull a peak down for a bell cut.
3. scroll over the node to adjust its width. press `'` on successive passes to compare. listen for the ringing to recede without losing the attack.

the picture shows a broad shelf. try the narrower bell when a single frequency stands out.

**check the level.** if one slot sounds better just because it is louder, adjust its output gain and compare again. listen once in solo to find the resonance, then with the whole mix to decide how much to cut. see [a/b compare](#universal-ab-compare) for the mouse controls.

## leave a listening note without interrupting playback

![drop and hook are saved locators above the demo. use bookmarks for spots you still need to investigate.](images/locators.png){width=100%}

1. play through the song and tap `l` when you hear a rough join. let the rest of the passage play.
2. click the bookmark to return. place the edit cursor a little earlier and press `u` to lock that start while you adjust the join. repeat playback from the same lead-in.
3. unlock with `u` at the locked position. hold `l` until the bookmarks light up, then click the bookmark to clear it. for a cue you want to keep, place the cursor, press `i` and rename the locator with `command+r`.

## move an effect while the song plays

![the motion group and three child tracks. a track name moves a row. a device header moves a processor.](images/headers.png){width=56%}

1. save a copy of the project. select a track, open its chain and drag an effect header onto another track. hold `option` on drop to copy it instead.
2. if hex asks about interrupting playback, choose **cancel** to keep the chain as it was. if you proceed, wait for the pending change to finish before comparing the tracks.
3. check the destination chain and settings. a moved device starts fresh, so a held note or delay tail can end at the switch. undo restores the placement. it cannot replay a tail that already ended.

for a layout change, drag the track name vertically. if you need to go back to an earlier saved mix, use [recovery](#explicit-multi-tier-recovery) and save the recovered project under a new name.

## record a filter sweep and simplify the curve

1. select a track with a filter and start playback. leave the track unarmed if you only want automation.
2. enable **record** and **automation record** in the transport. drag the filter handle through the sweep you want to hear. the changing parameters appear as live white traces.
3. turn off **automation record** and play the passage again. the recorded movement is now an editable curve.
4. select a time range in a continuous device automation lane and press `0`. listen again. repeat to reduce the number of points further, or press `command+z` to undo the last pass.

select individual nodes and press `h` to switch between step and curve behavior. see [editing automation lanes](#editing-automation-lanes).

## compare the low end of two mixes

1. click **reference** in the top waveform view and drop a reference track onto the player. start playback and click **match** to bring the listening levels closer together.
2. in the spectrum, click **sub** and `command`-click **low**. listen to the kick and bass together. drag the filter edges to narrow the range if necessary.
3. press `shift+r` to switch between your mix and the reference while keeping the same listening bands. compare the length of each kick and the space before the next one.
4. click **full** to hear the complete mix again.

the listening bands leave recordings and exports at full range. the separate **mono** control also affects the main mix export.

**compare the fundamental and its harmonics.** click **spectrum** to reach **harmonics** and enable **cmp** to see separate mix and reference rows. switch to **sub** to follow the fundamental and upper partials across four beats. align the reference cue by ear before comparing the rhythm. see [reference track player and spectrum comparison](#reference-track-player-and-spectrum-comparison).

## control a device with a midi knob

1. choose your midi input and channel in settings. **auto map** starts on with no target selected.
2. click a numeric control on a native device or in the vst3 parameter panel. turn a midi cc knob to adjust it from its current value.
3. click another parameter and turn the same knob. try switching between filter cutoff and resonance while a phrase loops.
4. enable **record** and **automation record** to record your moves. choose **latch** to hold each value while you move on to another control.

turn off **auto map** to clear the target. see [audio, midi and application settings](#audio-midi-and-application-settings) for knob formats and absolute position mapping.

# first steps and installation

## installing and updating hex

the macos distribution package ships `hex.app` (signed and notarized for macos on apple silicon) alongside this offline reference manual in pdf (`hex-manual.pdf`) and html (`hex-manual.html`). local `./release` builds also include `RELEASE-NOTES.md` and `TESTING.md`.

1. quit hex normally before replacing `hex.app`. replacing the bundle on disk never reloads an already running process.
2. keep one installation at a permanent location (for example `/Applications/hex.app` or your configured development-app path). projects, sample libraries, caches, and preferences live outside the app bundle and are preserved across updates.
3. never delete user data to troubleshoot an install. if macos rejects a package signature, preserve the error and obtain a verified signed package rather than disabling system security protections.
4. when a local update has been staged, the **hex** menu exposes **install update on quit**, **save and restart for update**, and **cancel update**.

## your first five minutes

![the audio tab in the offline demo. the output and buffer are at the top. choose the input and monitoring path below them.](images/settings.png){width=88%}

1. launch hex and choose **file → new project** (`command+n`). use a new project or a copy when evaluating a new alpha build.
2. open **hex → settings…** (`command+,`) to confirm your audio output device, sample rate, and hardware buffer size, and optionally select a midi input port.
3. open the browser with `command+option+b`, or choose **file → import audio…** (or drag `.wav` files from finder directly onto the arranger).
4. click the imported clip header and press `w` to loop it. press `space` to play or stop. press `escape` to stop playback or cancel an active drag. keep monitor levels modest when auditioning unfamiliar material or devices.
5. press `w` again with the same selection to turn looping off. press `command+shift+s` (**file → save as…**), save the project, quit normally (`command+q`), and reopen it to verify round-trip playback.

## transport playback, fades, and note chase

shortcuts apply when the relevant workspace has focus. text fields, browser search, dialogs, and third-party plug-in windows can handle keys differently.

- `space` starts playback from the beginning of the active time selection, or from the arrange edit cursor when no time selection exists. if a delay or reverb is still ringing, new audio joins the tail.
- in arrangement, press `u` with the computer midi keyboard off to lock play start at the current edit position or selection start. press it again at the same position to unlock. press it at a different position to move the lock there. press `command+u` to unlock from any edit position, even with the computer midi keyboard on.
- press `space`, click **stop**, or press `escape` during playback to stop feeding clips into effects. held notes release and effects keep ringing. a frozen reverb or a delay with infinite feedback can keep sounding indefinitely. click **stop** again or press `escape` again to clear the buffers. double-click **stop** or press `escape` twice to return the play start to the beginning.
- right-click the **play** button to configure playback options:
  - **note chase** (on by default, remembered across launches): when on, normal arrangement starts, live seeks, and scene launches retrigger midi notes whose gates cross the destination while preserving their original note-off times. when off, only note starts at or after the destination play. normal session clip and scene launches apply the same choice to a clip's initial source window; later loop passes always play. changing note chase applies to subsequent launches without interrupting active notes.
  - **play with history**: in arrangement view, prepares earlier song history before the cursor and ignores note chase. session midi source cueing retains its own no-chase behavior, and offline export is unaffected.

- starting playback from a stopped position away from the beginning uses a short fade-in to prevent mid-sample clicks. the metronome keeps its enabled state when playback starts and when settings are restored.

**record across playback stops.** press backtick (`` ` ``) to toggle **record** from the editor, including when a device or clip editor has focus. stopping or pausing playback leaves record armed. check the transport before starting again. a failed audio take switches record off.

- when an edit to a sounding midi note requires playback to restart at the cursor, hex smooths the transition over one millisecond to reduce clicks.

# hex concepts

## hybrid tracks

every ordinary track in hex owns a single stable identity, one mixer channel strip, one device chain, and both audio and midi clips. clip and source kind determine how an item edits and plays—never an artificial track type restriction. you can place audio recordings, warped loops, and midi sequences on the same track in arrangement view or in separate scene cells in console view.

## arrangement view and console view

press `tab` (or click the top header switcher) to switch between **arrangement view** (linear timeline) and **console view** (clip/scene matrix and vertical mixer). both views operate on the same live project document; switching views does not duplicate tracks or interrupt audio.

- keep holding a clip or browser sample drag while pressing `tab` to switch workspaces and continue to a supported drop target.

## scope bar vs. transport loop

the **scope bar** at the top of the arranger and in each clip editor defines a time span called the **scope**. the bar highlights when you hover over it.

in the arrangement audio editor, click `seam` to repeat up to 200 ms on either side of the scope join, with a short pause between listens. move either edge or the whole scope to hear the new join. click `stop` in the same toolbar to finish. this uses the sample preview output and its volume, leaving the transport untouched. it requires a forward resident source at the output rate and replaces any browser preview.

- with the computer midi keyboard off, press `w` in arrangement to frame selected clips, a time selection, or selected scenes and enable looping. press `w` again on identical bounds to toggle looping while keeping the scope in place.
- press `command+l` or `command+w` to toggle the existing transport loop while keeping its bounds.
- `space` starts at the time-selection start or edit cursor. starting before the scope plays into it and loops, while starting after its end plays on. moving or resizing the scope during playback follows the same rule.
- in the audio and midi clip editors, the two ends of the scope bar mark the loop range. drag the play-start flag to choose where playback begins. the waveform or notes, grid, scope and end marker stay in place.

## resident vs. verified-streaming audio

hex supports both in-memory resident audio and **verified file-backed streaming** so large projects can play directly from original audio files on disk while verifying source integrity.

- the **disk** indicator in the toolbar lights if streamed audio arrives too late for a playback callback; hover it for callback counts. it clears three seconds after the last increase, and short fades soften missing-audio transitions.
- file-backed clips support placement, playback, clip gain, ordinary device chains, and (via bounded source windows) audio event and transform editing. transforms that exceed bounded materialization limits refuse cleanly before altering the project or undo history.

**edit long recordings.** hex can stream unchanged audio directly after sliding or splitting events, including splits with automatic fades. unmodified loop introductions and repeating cycles can also play directly from disk. switching off a long loop leaves any remaining silence without storing a full-length silent recording.

## lattice device host and de-clicked live re-patching

all native instruments, effects, and midi processors run through hex's unified lattice host architecture.

- when you reorder tracks visually, audio routing and live sound remain untouched.
- after a successful undo or redo, the status bar briefly names the edit. for example, moving three clips together gives `undo · move 3 clips`.
- when you change routing, insert/move devices across tracks, or undo/redo a structural audio edit during playback, hex prepares the new graph off the audio thread and swaps at a clean boundary with a brief de-click fade. if an insertion could interrupt continuous playback, hex prompts you to **cancel** or **proceed**.
- an edit becomes active in the editor only after the audio engine confirms installation of its exact graph; pending state is shown visually so controls never snap back to stale positions on mouse release.

# managing projects, files and recovery

## creating, opening, and saving projects

![the project name and save confirmation appear together at the bottom left.](images/saved.png){width=54%}

- start with **file → new project** (`command+n`), **open project…** (`command+o`) or **recent projects**. recent projects shows one entry per project in each folder, keeping the highest build number in your history. to open an older build, use **open project…**. you can cancel while hex verifies a project.
- choose a **projects folder** in **settings → editing**. select **library → projects** to browse it. clearing the setting returns to the current browser folder and leaves your files in place. double-click a project folder to open the highest numbered build inside it (for example, `song_b10.hex` opens before `song_b9.hex`). use the folder arrow to browse versions and the arrow beside a version to see its tracks. double-click the filename to open that version.
- on macos or linux, select a closed hex project folder in **library → projects**, press `command+r`, type the new folder name and press `enter`. if the active project uses that folder, open a blank project first. all versions keep their filenames and share a hidden folder history file, `.hex-project-roots-v1.json`. keep it with the folder so older versions can find local samples by their original subfolder paths. external samples stay where they are.
- in **library → projects**, right-click a project folder and choose **idea**, **production**, **mixing**, **mastering**, **complete** or **archived**. one colored badge marks the whole folder, including all saved versions. choose **clear stage** to remove it. archiving leaves the file visible and playable. stages stay on this computer and follow folders renamed in the hex browser. moving a folder outside hex breaks that link.
- drag a track onto an arrangement row to insert a copy above it, or below the last row to append. groups bring their children. clips, devices and automation come with the track. session clips line up by scene position. routes outside the copied tracks and return sends are disconnected. keep the original media available. undo removes the import in one step.
- use `command+s` to save. choose a name like `song` for the first save. at 138 bpm, hex updates `song_138/song_138_b1.hex` for one hour from that first save. the next save at or after one hour starts a new build using the project’s starting tempo. if you change it to 138.5 bpm, hex writes `song_138_5_b2.hex` in the same folder. turn off **include bpm in project names** in **settings → editing** to omit the tempo on new builds and folders. if the file system cannot retain the start time, reopening and saving starts a new build. opening an earlier version and saving continues after the highest matching number in that folder. **save as…** (`command+shift+s`) writes to a new path and keeps the original and its permissions intact. choosing a numbered name such as `song_b42.hex` starts a fresh hour. choose a number above the existing builds to keep saving to that file.
- choose **file → collect samples** to save a new numbered build with the samples used by clips and hex devices. choose a name first if the project is untitled. hex copies external audio into the project’s `samples` folder and keeps the originals. move the whole project folder and open the new build. older builds can still refer to the originals. third-party plug-ins manage their own libraries.
- hex opens supported older projects in memory. if saving would prevent an older version from reading the file, choose **save as…** and add a version to the name. cancel to wait or confirm overwrite to replace the older format.
- turn on **open most recent project on startup** in **settings → editing** to reopen the first project in **file → recent projects** the next time you launch hex. with no recent projects, hex starts as usual. **file → new project** still uses your default template.
- choose **file → save as default template** to start future projects from this one. **reset default template** restores a blank start.

to organize several projects together, select their folders in **library → projects** and choose a stage from the context menu. the stage applies to every selected project folder. use **clear stage** to remove the badges.

**watch the opening progress.** hex displays progress and blocks editor input while loading a project. wait until the editor becomes available before making changes.

## quitting with work in progress

when you close a project or quit hex (`command+q`) with unsaved changes, choose **save** to save and finish closing, **cancel** to keep working, or **discard** to close without saving. for a new project, choose where to save it. if you cancel the picker or the save fails, the project stays open.

hex may also warn about an export in progress. resolve any retained recording take before closing.

## missing media and relinking

if audio files moved since a project was saved, hex opens the **missing files** panel (also available anytime via **file → open and relink media…**):

- **locate…**: pick one moved file; siblings from the same original folder at matching relative paths resolve automatically.
- **locate project folder…**: choose a moved project folder to match saved paths beneath it, including older bounces kept in separate subfolders.
- **search folders…**: recursively scan chosen folders. where saved, an exact audio-file fingerprint can find a renamed copy. older files use the saved name, length, and sample rate. use **audition** to compare candidates before choosing. save as adds fingerprints for readable sources within the save’s fingerprint budget.
- **relink all found**: matches missing files against folders already indexed in the browser's sample library when a unique match exists (ambiguous multi-matches let you choose).
- **open with missing offline**: opens the project immediately with missing arrangement clips and missing sampler/device samples playing silence and a **missing files: n** status pill. click the pill later to relink clips or sampler assets in place in a single undoable edit. note: missing session-clip files must still be located before opening.
- hex only reads your media files; it never renames, moves, or deletes them during relinking.

hex ignores missing files that the project or recovery journal no longer references. files still needed by clips and devices remain subject to the usual relinking checks.

## explicit multi-tier recovery

open **file** and choose the recovery command that matches the work you need. inspect the result and use **save as…** under a fresh name before continuing.

- **recover latest untitled project…** for a song you never named.
- **recover saved project edits…** for changes since your last save.
- **recover previous save…** for an earlier saved version.
- **recover kept session…** for a snapshot you chose to keep.
- **open automation recovery file…** to inspect or restore automation.

# the browser, collections and tagging

![the cover project’s browser. all searches across categories. choose devices to narrow the results before typing.](images/browser.png){width=78%}

to find a compressor, select **devices**, type `compressor` in search and drag the result onto a track. to find a sound instead, choose a folder under **places**, select a sample and press `right` to listen. check the destination before dragging. dropping onto a track adds music to your project. dropping a file onto another folder can move it on disk.

press `command+shift+f` to search the current project. combine words in any order, such as `clip bass`, `scene intro`, `sample kick` or `parameter output gain`. use the arrows and enter, or click a match. escape restores the previous focus. a jump can unfold a group or clear a tag filter that hides the track. parameter results open the corresponding automation lane for supported native and host controls. sample results select the file in project samples without inserting it. if the project changes, reopen search to update its results.

press `command+option+b` to toggle the left-hand browser. press `command+f` to focus browser search. clicking the search bar keeps your arrangement selection. click `×` inside the search field to clear the query while keeping your active category or location.

## browsing places, folders, and samples

**play a sample into the song.** select a destination track and tap `return` on a sample result during arrangement playback to insert it on the [input grid](#input-quantization). press `c` on a sample to mark it for repeated placement with `v`, even after changing tracks. press `c` again on the same sample to clear the mark.

- **navigate** with `up` and `down`. `right` previews audio, `left` collapses a folder, `return` activates or inserts the selection, and `escape` clears or cancels. use `r` for a random sample in the visible folder or `command+option+r` to search through subfolders in the active place and filter context.
- **rate samples** with `+` and `-` or use the row menu. browse **loved** to revisit favorites. **trash** hides items from ordinary results without deleting the files. choose **restore** to bring an item back. use **undo rating** to reverse a rating change. hex also keeps sample audition history.
- **manage files** with `command+r` to rename a selected file or project folder. use the clicked row's menu to reveal a file or folder in finder. drag a file onto a named place or folder on the same volume to move it. if the name collides, both files stay untouched.
- **normalize a sample on disk** by choosing **normalize** from its context menu. check the displayed path before confirming. **this replaces the original file at full peak, affects other projects using it and cannot be undone.** for a reversible level change, normalize an arrangement clip or event instead. silent files and files already at full peak stay unchanged.
- **bookmark folders** by dragging a folder from the results onto **places**. right-click a place to choose an icon. use the arrow keys and press enter, or click a design. choose **default icon** to reset it. if it shows **missing**, choose **relocate…** to reconnect it while keeping its position and icon.
- **folder access and analysis** — hex skips protected apple media containers and offers access recovery when macos requires permission. adding a folder scans sizes, audio metadata and fingerprints in the background. hex may write `.hex-analysis` sidecars beside imported `.wav` files and keep prepared audio in its local cache. both can be regenerated.
- **try another sample on one event** — in the clip editor's **events** tab, click the upper part of an event and turn on **↻**. play the pattern and select browser samples to hear them in place. double-click a sample to keep it or press `escape` to restore the original. longer samples stop at the event boundary. shorter ones leave a gap. this works on top-level, frame-based events in unlinked arrangement clips using resident audio.
- **replace a clip sample** — select one unlinked, ungrouped arrangement audio clip in a project using resident audio. click **r** in the sample browser and use the arrow keys to audition files or project samples through the track. choose a sample long enough for the edit. press `enter` to replace or `escape` to cancel. keep external files unchanged while comparing because hex reads them again on confirmation.
- **sync a loop** with **s** in the sample preview bar. while the project plays, audition a file or project sample named like `drums_124bpm.wav`. hex repeats it at the song position and follows tempo changes by changing speed and pitch. stop playback to end the synced preview. sync starts off. it recognizes integer labels from 30 to 300 bpm and lengths within 0.01 beats of 2 to 256 whole quarter notes. other samples and waveform scrubs away from the start play normally.
- **preview and insert** using the preview bar and waveform scrubber. dragging `.wav` files from finder onto the arranger places them sequentially on one track. hold `option` during the drop for one track per file.
- **sample track names** — dropping one file per new track turns `003 - Kick_Drum_01.wav` into `Kick Drum` on the track. the clip keeps the full filename stem. an existing track keeps its name, and a sequence of files on one new arrangement track gets a numbered track name.
- **find devices** under **instruments**, **audio effects** and **midi effects** in the left browser. scanned vst3 plug-ins are also available. the device panel `+` picker provides another way to insert devices.
- **collect bounced samples** by dragging selected arrangement audio clips onto a browser folder or named place. hex renders independent wav files there, leaves the arrangement intact and avoids overwriting existing files.

**bring in several samples.** select multiple audio files in the browser and drag one of the selected rows into arrangement. hex moves the selection together as an ordered batch. select only audio files for this gesture.

**recognize browser items.** the icon picker offers 96 designs. classified plug-ins share the instrument and effect icons used by native devices. the label beside a plug-in result identifies its format.

**preview a long recording.** select a seekable audio file and use the preview waveform to audition different passages. hex reads the portions it needs without loading the entire recording into memory.

**check the preview level.** sample auditions start at −12 db. when you sync a preview to the song, hex compensates for playback latency to keep it aligned even at small buffer sizes.

## collections

![the cover project’s collections include mixing, kicks and recent finds.](images/collections.png){width=24%}

try one collection for sounds you are still auditioning and another for a shortlist. drag a result to the collection name, then click that name to check the list. the file stays in its original folder.

hex provides editable color-coded **collections** in the browser sidebar (up to 8 active customizable color/name collections in edit mode). drag samples, native devices, or vst3 plug-ins onto any collection to organize favorites across folders and categories.

hover over the **collections** heading to reveal the edit toggle.

## browser tagging

hex stores browser tags, hierarchical tag taxonomies, and audio header metadata in a persistent library catalog (`hexsmp5`, up to 50,000 indexed samples, 16,384 tagged non-path items, and 32 tags per item).

- **universal item tagging**: tag audio samples, native instruments and audio effects, vst3 and clap plug-ins, presets and chains (`.hexpreset` / `.hexchain`), device packages, projects (`.hexproj`), folders, and project samples from either the right-hand **tag editor** drawer or the resizable bottom mini-tags strip. standalone `.mid` / `.midi` file browsing is not supported yet.
- **multi-selection bulk tagging**: `shift`-click to select a contiguous range or `command`-click to toggle individual browser rows. the tag editor drawer and mini-tags strip show tri-state checkboxes (`☑` all selected, `⊟` some selected, `☐` none) and apply tag changes atomically across the entire selection.
- **automatic content tags** — hex identifies samples, presets, native devices, vst3 and clap plug-ins, projects, device packages and folders without changing your files. choose a place or collection, then select **content → sample** to see its audio. the current folder can show new files while nested samples are being indexed. audio clip and midi clip remain manual labels.
- **top tag selector & cross-category filtering**: expand the collapsible tag groups in the top tag selector—including built-in groups and the dynamic **custom** group showing user and hierarchical tags (`parent › child`). chips combine with `or` inside each group (automatically including descendant tags) and `and` across groups, filtering samples, native devices, vst3/clap plug-ins, folders, presets, projects, and collections. the active count and **clear** button stay pinned above the scrollable groups.
- **taxonomy management**: open the right-hand tag editor drawer to create root or nested `parent/child` tags (`+ new tag…`), add child tags (`+`), rename inline (pencil), re-parent (bent arrow), merge (`⑂`), or delete (`×`) tags with immediate catalog persistence.
- **audio metadata filters & catalog sorting**: expand **audio & sort** in the top tag selector to filter indexed audio samples by codec (`wav`, `wav-f`, `aiff`, `flac`), sample rate (`44.1k`, `48k`, `88.2k`, `96k`), channel layout (`mono`, `stereo`), and duration (`< 1s`, `1-5s`, `5-30s`, `> 30s`), or sort by name, duration, sample rate, bit depth, or file size. these controls combine with search text, inline tokens (`tag:`, `col:`, `codec:`, `rate:`, `ch:`), tag chips, collections, and random sample selection (`command+option+r`), and reset via **clear**.

# arrangement view

the arrangement view displays hybrid tracks vertically and musical time horizontally.

## track headers, resizing, and overview mode

click the triangle at the top right of a track name in arrangement or the console. type a tag, choose a color and press `enter` or click **+ add**. each track can have one tag. click a different tag to replace it, or click the checked tag to clear it. `escape` closes the picker. the triangle shows the tag color. the project keeps colors for reuse, even after you remove the last assignment.

- click a track's colored name block to select it. `shift`-click selects a contiguous range, `command`-click toggles individual tracks, and `command+r` renames the focused track.
- press `t` to add a track below the selected track in the same group. select a group header and press `t` to add a track after the entire group at the header’s level.
- drag a selected track name vertically to reorder the selected block in one undo step.
- with a track header focused, `command+c` copies, `command+x` cuts, `command+v` pastes after the selection, and `command+d` duplicates selected tracks with mixer settings, automation, devices, and clips. duplicates and pasted tracks receive unique numbered names when names collide. press `shift+d` or choose **duplicate tracks without clips** in the header menu to keep the track setup and leave both arrangement and session clips behind.
- drag the header's right edge to widen names or its bottom edge to resize the row. drag the top edge of main to resize main. hold `option` while dragging to resize all visible ordinary tracks and main together, or hold `option` and scroll over a header to step its height.
- press `command+h` to toggle compact overview and restore custom heights. press `h` with the computer midi keyboard off to reset heights.
- press `s` to isolate the selected tracks or release their existing isolated solo. use `shift+s` for additive solo, `option+s` to clear regular solos, `shift+option+s` to toggle locked solo, and `\` to toggle mute. violet locked solos persist alongside regular solos and save with the project.
- a group header's count badge reflects scene focus. double-click it to set a visual track-count warning limit. you can still add tracks above that limit, and new tracks inherit the group color when automatic group coloring is enabled.

press `option+x` to remove the active track lanes. use `command+z` to restore them. check which tracks are active before using this shortcut, especially when working with a selection across several lanes.

**rename the track from arrangement.** with no clip selected, press `command+r` to rename the focused track. selected tracks have brighter headers and dimmer arrangement lanes, making the selection visible across the timeline.

**start new tracks with your own devices.** set up an unfrozen regular track, right-click its header and choose **save as default track**. hex keeps the device chain and the separate out effects for new tracks. choose **clear default track** to stop applying the saved setup.

**remove unused tracks.** choose **track → remove empty and muted-only tracks…** and review the counts before confirming. hex checks arrangement and console clips, including hidden tracks. a muted mixer channel alone does not qualify. groups, returns, main and source paths needed by surviving tracks stay in place. undo once to restore the removed tracks, devices and automation.

after deleting a track from its header, focus moves to the next visible track.

## clips, dragging, snapping, and splitting

- select one audio or midi clip and press `shift+d` to double its length in place. keep holding `shift` and press `d` again to add the original length each time. a two-bar clip grows to four, six, then eight bars. release `shift`, change selection or leave the arrangement to reset the increment. existing loops keep their cycle.
- select time and press `shift+d` to turn that range into a new loop, even inside another loop. the first press makes a clip containing two passes of the selection, including gaps. keep holding `shift` and press `d` to add one more pass at a time. release `shift` and press `shift+d` again to double the resulting clip. an entirely empty range creates a blank midi loop. as with option-drag, extensions can replace material to the right. `command+z` undoes one press.
- drag a clip header to move it. drag its edges to trim, hold `shift` to stretch, or hold `option` on either header edge to repeat the clip. dragging the left edge earlier keeps the right edge and existing material in time. the first-repeat seam handle is in the top third of a looped clip.
- with multiple clips selected, hold `option` and drag a selected header edge to resize all their loops by the same amount of time. each clip keeps its own cycle. undo restores the whole selection in one step. to copy the group, option-drag from the middle of a header.
- select a clip in arrangement and press `command+a` to select all audio and midi clips on its track.
- drag one or more clips horizontally to snap the grabbed edge to the grid. drag straight up or down to change tracks while keeping the exact timing.
- with the grid on, hold `shift` during a move to align with nearby clip starts, clip ends or locators. a labeled line marks the target. release `shift` to return to the grid, or hold `command` to move freely.
- hold `command+option` and drag an audio or forward midi clip to slide its contents left or right. both clip edges stay fixed. one-shots leave silence beyond the source. looping clips wrap within the loop markers. press `escape` to cancel.
- press `e` to split at the edit cursor or both time-selection edges. a vertical cursor drag with `e` splits clips on every track it crosses.
- drag a time selection and press `r` to reverse the pattern in place. hex splits clips at the selection edges and mirrors the clips and gaps within those edges on each selected track. undo once to restore the original clips.
- without a time selection, press `r` to toggle reverse playback for selected audio or midi clips. fades retain their timeline positions. frame-based audio reverses in frames, and warped audio and midi reverse in the clip's beat clock.
- use `c` or `/` to toggle activation for the focused selection. muted clips dim their names and note previews. clips follow their track color by default. right-click a clip and choose **clip color…**. drag the hue strip and the color field, then choose **apply color**. press `escape` to cancel or choose **use track color** to follow the track again.

**edit one repeat.** the audio and midi editors fit a looped clip to one source cycle. the arrangement still shows the repeated passage through its final cycle. moving play start leaves the underlying audio events intact.

**move clips during playback.** the clips you are dragging fall silent until you drop them or cancel the gesture. press `escape` to cancel.

**check very short edits.** arrangement clips have a minimum length of `1/128` of a whole note when you draw, resize or cut them. splitting or overwriting discards shorter remnants in the same edit. undo restores the original material.

**cut quickly with the mouse.** hold `e` and click clips in the arrangement. each click cuts the clip under the pointer. tapping `e` still splits at the edit cursor.

**split a repeating midi phrase.** press `e` at the desired division. both sides retain their repeating structure and can be edited independently. try changing the notes in the second half while keeping the first half intact.

**keep the lead-in.** select a passage inside an existing loop and press `shift+d`. the material before the selection stays attached to the clip and plays once. only the selected passage repeats.

## time selection, momentary tool, paste, and zoom

drag inside an arrangement clip to select the same time in its audio editor or piano roll. the clip editor follows the drag and zooms to the range on release. if a loop wraps across two separate source ranges, the editor shows the whole source without selecting the gap.

- **edit a group.** click a group block’s top bar to select it, or drag below the bar to select part of it. press `e` to split at the cursor or both selection edges. duplicate, copy, cut, paste, and delete work across the group’s child tracks, including folded subgroups. drag the top of the selection to move it in time or hold `option` while dragging to copy it. each part stays on its own track. `/` still mutes the group output.
- **momentary time-selection tool (`2`)**: hold `2` anywhere over arrange clips, audio events, piano-roll notes, or velocity bars (even with draw mode on) to force an i-beam time selection; release `2` to return to normal editing.
- **paint gain or velocity.** in arrangement, hold `3` and drag a straight ramp or hold `4` and draw freehand. start just before the first snare hit and finish past the last one. drag up for louder hits. the brush stays on the starting track and crosses clip boundaries. release the mouse to apply, press `escape` during the drag to cancel, or use `command+z` to undo the whole stroke.
  - audio uses source gain, from silence at the bottom through unity at the center to +6 db at the top. refine the points in **automation**. the clip’s overall gain stays separate.
  - midi changes the velocity of notes that start under the stroke, from 1 to 127. loops share their source, so edits repeat. paint one linked instance at a time. consolidate event or directed audio first.
- **momentary mute brush (`5`)**: in arrangement, hold `5` and drag a time selection across one or more tracks (even starting over clip headers or handles) to split and mute—or unmute when already muted—the painted range on release, matching `c` in one undo step. press `escape` during the drag to cancel without editing.
- **power-of-two indicator**: a dark dot follows a time selection's dragged corner whenever its musical length is a power of two (such as 2 or 4 beats).
- **paste while playing.** copy clips or a time range with `command+c` or cut them with `command+x`. tap [plain `v`](#play-the-clipboard-with-v) to place each copy as the playhead moves.
- **paste into a destination.** press `command+v` at an edit cursor for one copy, or [fill a time selection](#fill-a-time-selection-with-a-pattern) with repeats up to its right edge.
- **zooming and navigation**:
  - small arrows at the edges of the arrangement and piano roll point toward selected clips or notes outside the visible area. pan or zoom to bring them back into view.
  - hold `shift+z` over the arrangement ruler or lanes for a closer look around the pointer. release to return to the previous view.
  - `z` toggles **zoom to fit** (fitting the active selection or content in time and selected tracks vertically) and restores your exact previous viewport, track heights, and scroll position on the second press.
  - `command+0` fits the full arrangement extent; `command+=` / `command+-` zoom horizontally; `option+left` / `option+right` pan horizontally; `+` / `-` make the grid coarser/finer; `command+4` toggles grid snapping.
  - `command+option+=` / `command+option+-` / `command+option+0` adjust or reset global vertical waveform zoom across the arranger.

- press `y` to switch between an arrangement time range and the whole clips it overlaps on the tracks it covers. in the piano roll, `y` switches between a time range and the whole notes it overlaps. drag an arrangement time selection between tracks to create new tracks for the selected material.
- press `shift+v` to render the arrangement clipboard as audio at the paste destination. see [fluid bounce workflows](#fluid-bounce-workflows).

**what gets replaced?** a single track can fill any one destination track. for a multitrack pattern, select the original tracks at the new time. only rows shared by the copy and the destination change. the paste replaces the selected span on those rows, including rests.

while dragging arrangement clip or audio event gain, the audio editor’s play start or clip end, or piano roll notes, a label beside the pointer shows the signed change in db, samples or beats. the value follows the snapped or limited preview and disappears on release or cancellation.

press `d` to duplicate an arrangement time selection. the duplicate appears immediately and retains its musical position on the beat. placing an arrangement cursor leaves an open device panel in view.

**replace the selected span.** copy the material you want to use, select the destination clips or time range in arrangement and press `command+y`. the destination covers the selection from its first edge to its last, including gaps between selected clips.

## fades and crossfades

- hold `f` (with computer midi keyboard off) to reveal momentary fade handles on audio clips; edited fades stay visible.
- during playback, listen as you drag a fade handle in the arrangement or audio event editor. release to keep the change in one undo step. press `escape` to cancel.
- drag upper corner squares to adjust fade length, drag the curve diamond to reshape (double-click to straighten an s-curve), `option`-drag fade endpoints to adjust floor gain, hold `shift` for fine drag, and double-click an endpoint to reset fades.
- **fades from a time selection** — press `option+f` across a clip’s start or end to fit a fade-in or fade-out to the selected audio. span the join between two adjacent audio clips to create a crossfade in one undo step. both clips need enough source audio to cover the range. `command+option+f` still works for time selections.
- **cutting through a fade** — when you drop a clip over part of a fade, or split a clip inside one, the rest of the fade keeps its shape. its lower handle rises to the level the fade had at the cut. a piece from the middle of a fade uses both fades, with both lower handles raised.
- select multiple audio clips before editing a fade to apply the edit across the selected clip instances.
- **default edge fades (`option+f`)**: select arrangement audio clips without a time selection to add default-length fades to clips with neutral fades. clips with existing authored fades are left unchanged.
- in settings, choose **auto fade on split** and a **default fade length** from 1 to 100 ms. automatic split fades are off by default; the initial default length is 5 ms. split fades apply at newly cut edges while preserving exterior fades. a cut inside an existing fade keeps that fade instead. dragging a time selection also fades the cut edges of the moved or copied audio and any clip fragments left behind or cut by the drop.

## arrangement locators and review markers

- **arrangement locators (`i`)** are saved with the project. press `i` at the edit cursor or time-selection start, click a locator to select it. double-click its top triangle to play, or drag the triangle to move it (`command` inverts snapping). double-click its name or press `command+r` to rename it. `backspace` deletes the selected locator and cancels its queued jump while playback continues. use `command+option+left` and `command+option+right` to navigate. locators inside a scene inherit its color and automatic names such as `verse.1`.
- **review bookmarks (`l`)** capture the audible playhead during playback or the play-start position while stopped. click a bookmark to jump to it. hold `l` briefly to light up the bookmarks. the bookmark under the pointer turns red. click its line or either handle to remove it, or drag horizontally to snap it to the grid. while dragging, hold `command` to move freely or `shift` to align with nearby clip edges and locators. press `escape` to cancel a drag. bookmarks are saved with the project. use undo or redo to restore an earlier position or recover a deleted bookmark.
- **saved review notes** attach to a locator. right-click a bookmark handle, type a single line and press enter to keep it. escape cancels. leaving the field also commits the text. hex keeps the name of any locator already at that position. right-click its label or play triangle to edit the note, toggle **resolved** or clear the text. clearing the note leaves the locator in place. save the project to keep reviews across sessions. use save as to keep a copy for older readers.

## track focal points

![the identity mark spans empty time on the percussion track. the waveform starts later, at perc loop a.](images/events.png){width=88%}

use marks to show where a part matters, even across a gap in its clips. the demo uses **foundation** for the drum group and **identity** on the percussion row. marks save with the song and follow scene moves.

- tap `'` in the arrangement to switch the brush on or off. hold it to open the picker, hover over a type and release. [see the brush picker](#show-who-carries-the-melody).
- click for one grid cell or drag across time and tracks. hold `command` for free placement. click a mark with the same brush to erase it, or use a different brush to change its type. `option`-drag erases a span.
- hold `'` and choose the red **mute** brush. paint across a track or group to silence that span during playback. hiding marks keeps mutes active. click the mark with the same brush to erase it.
- select a track and click **×** beside a brush in the picker or mark editor to clear all its marks on that track. **delete type** removes a custom type and its marks across the project.

# arrangement scenes and song structure

## section alternatives

right-click an unlinked arrangement scene and choose **store alternative**.
edit the arrangement, then choose **swap with alt 1**. the current clips
move into that slot and its previous clips become the arrangement. swap
again to return, or undo. you can keep up to eight slots, numbered in
creation order among the remaining alternatives.

each stored version is a separate console scene. you can edit its clips
there. deleting the console scene removes the slot. deleting the arrangement
marker leaves the console material intact. audio versions share original
media. track devices, routing, tempo and arrangement automation stay in place.
return launched console tracks to arrangement playback to hear the switch.

start each clip on the section boundary and use one per track. at least
one clip must span the section when storing. use independent clips on
unfrozen tracks. consolidate offsets, repeated or windowed midi, processed
audio and fades first. stop cells and looped console audio cannot be swapped.


![intro, verse, chorus and outro in the demo. each play triangle starts its passage. the colored header beside it is the drag target.](images/structure.png){width=100%}

look beside **main** at the bottom of the arranger. each scene header spans a passage across all tracks. the [demo arrangement](#build-a-song-by-rearranging-scenes) shows four passages. the flags above the tracks are locators. each locator inside a scene also has a play triangle near the bottom of **main**, aligned with its vertical line. click it to start there, or to jump on the next launch quantization boundary during playback. if the row is collapsed, make it taller to show the triangles. queued scene and locator triangles pulse until launch or cancellation. a line in the scene color below the ruler marks the active scene filter. the scene outline indicates selection.

to check a join, stop playback and right-click the first of two touching scene headers. choose **audition transition to next scene**. hex zooms in and repeats up to one second on each side through the browser preview output. edit the seam or clips as usual. the excerpt refreshes after each committed edit. press escape or click **end transition** to restore your previous view. your edits stay in place and the audition leaves the saved loop alone.

transition audition needs fully resident audio, native devices and an output at the project rate. it starts with fresh device history. starting transport or another preview ends the audition.

## automatic scene 1

in a new project, adding the first arrangement audio or midi clip automatically creates **scene 1** spanning bar 1 through the latest clip end (rounded to full bars). while automatic, scene 1 grows and shrinks as you edit clips and disappears if all clips are removed. renaming or recoloring keeps auto-sizing active; manually resizing, moving, splitting, adding, duplicating, pasting, or deleting scenes locks the lane to manual control.

## moving, copying, replacing, splitting, and marker-only edits

- **selection**: click a scene header to select; `shift`-click selects a contiguous range; `command+shift`-click toggles individual scenes.
- **move or copy**: drag a scene header to move its full musical content across all tracks, tempo, meter, gain, locators, focal points, and device automation (closing the old gap atomically). hold `option` to copy instead of moving. dropping onto a highlighted scene body **replaces** that scene's content and ripples later music by the length difference.
- **splitting**: with the scene lane focused, press `e` to split a scene; the new right-hand scene automatically receives a fresh random semantic color.
- **marker-only edits**: hold `option+command` before or during a drag (or press `option+command+backspace`) to resize, move, or remove scene markers without moving any music.
- **scene clipboard** — select one scene and press `command+c` to copy or `command+x` to cut. click the scene lane to set the destination. `command+v` inserts the scene across all tracks and moves later music along. the cursor advances for the next paste.
- **song-wide time commands**: from any arrangement time selection or selected scene, use `command+shift+c` (copy time), `command+shift+x` (cut time and close gap), `command+shift+v` (ripple-paste time), `command+shift+d` (duplicate time), and `command+shift+backspace` (delete time and close gap).

**duplicate a passage as one scene.** select the arrangement scenes that make up the passage and press `command+d`. hex copies the selected pattern into one new scene. use this when you want to repeat a sequence of shorter scenes and work with the repeat as a single passage.

## scene focus and live scene launch

- [**scene focus**](#focus-on-a-scene-with-q) filters the track list by the selected passages. `q` can apply the scene under a newly placed cursor, refresh retained rows or clear a current filter. watch the status line for the next action.
- **live quantized launch** starts playback from a scene at the toolbar's launch quantization boundary. click the scene's play button or press `return` with the scene focused. hold `w` while clicking the scene's play button to launch it in a loop, or use the toolbar's scene autoplay and loop controls.

# console (session) view

![the demo console. the verse row has a kick and percussion. the chorus lead starts one row lower. the triangles at far right launch whole rows.](images/cells.png){width=100%}

press `tab` for the console. each column is a track with a mixer strip. put a loop and a midi phrase next to each other in one row. select the scene name and press `return` to hear both together.

## launch and transfer clips

- blank projects start with one scene. double-click an empty track cell to create a midi clip and open its editor, or drop a sample into the cell. use **add scene** in the toolbar for more rows.
- drag a scene name onto another scene name to move the whole row. the line shows where it will land. you can also select a scene and press `command+option+up` or `command+option+down`.
- drag a console scene by its header, press `tab` while holding it and drop it onto the arranger's main lane. the arranger gets an independent scene and one pass of its material on the original tracks. use free timeline space for the scene.
- right-click an arrangement scene header and choose **add to console** to append an independent copy. hex can preserve the timing of later entrances, multiple clips and gaps within a scene, including audio and midi on the same track. it prepares playback audio where needed. unfreeze affected tracks before capturing the scene.
- to choose the insertion point, `shift+option`-drag an arrangement scene header, press `tab` while holding it and drop on a console scene name or just below the last name.
- for a linked copy, hold `command` when choosing **add to console**. supported scenes share their name and midi notes between views. audio cells use the same recording. playback settings and later changes to the clip layout stay local. a linked scene can still be copied independently.
- drag a console clip, press `tab` while holding it and drop onto an arrangement track lane to copy it. the console slot keeps its original clip.
- drag a forward arrangement midi clip or a plain audio clip, press `tab` while holding it and drop onto an empty console track cell. the arranger keeps its original clip.
- select a clip cell or scene and press `return` to launch it according to the toolbar's launch setting. outgoing audio clips fade briefly when replaced by a new launch.
- duplicating a clip in console places the copy in the next empty cell on the same track and adds a scene when needed.
- the lower clip editor follows the launched cell's live playhead position and loop wrap while that cell owns its track.
- use arrangement for reversed midi clips and live audio recording.

- each mixer strip lists devices in chain order below the peak readout. scroll over the list to see more devices, or hover over a slot to read its full name. dimmed slots indicate bypassed devices.
- click a device slot to select it and reveal its controls. use `shift`-click for a range or `command`-click to toggle individual devices. use `command+c`, `command+x`, `command+v`, `d` and `backspace` to copy, cut, paste, duplicate and remove. click the blank space below the list to paste at the end.
- drag to the upper or lower half of a slot to place a device before or after it. `option`-drag to copy. to move several devices to another track, drop at the end of its chain.
- scroll or pan horizontally to reach offscreen console tracks. drag a column edge to resize the track column.

- drag an arrangement range through `tab` to copy onto adjacent tracks. each receiving cell must be empty and get one supported clip with no leading gap.

# audio clips, events, warping and pitch

![kick intro in the demo. each tall attack on the right is a beat. the inspector on the left describes the sample, clip and source window.](images/audio.png){width=100%}

**find a late hit.** loop the clip and listen against a steady part. zoom in on the attack in **events**. if only that attack needs to move, pin the neighboring beats first, then move the late attack toward its grid line. listen again across both pins. stretching a clip edge changes the timing of the whole phrase.

selecting an audio clip opens the lower audio clip editor with **events** and **source** tabs (each maintaining independent zoom and scroll, extending up to 4× content length or at least 16 beats; `z` fits the selection/source range).

## clip grouping and event editing (`g`)

with the computer midi keyboard off, select one or more clips of one media kind on a track (or make a positive time selection across tracks) and press `g`:

- **audio grouping** keeps the original files, processing, repeats and inactive events editable whenever possible. if an editable group cannot represent the selection, for example when two clips crossfade, `g` automatically consolidates the selection into flat audio on each affected track. track effects and routing stay live. undo restores the originals.
- **regroup an audio loop** by selecting one edited cycle on a single arrangement lane and pressing `shift+g`. end the selection inside the continuing loop. the selected cuts and gaps repeat up to the original clip end. undo restores the separate pieces.
- **midi grouping** keeps adjacent repeats of the same pattern as one loop when their timing, notes, controllers and volume match. edit the pattern once to change all repeats. clips with gaps or different material keep their separate notes and timing in one clip.
- drag the left or right edge of an audio event’s header to trim it. drag along the same edge below the header to select time.
- in the lower audio event editor, press `g` to group the selection into one event. if grouping is unsupported, hex can render the selected span as a separate arrangement clip, preserving the audio on both sides. the selection must map to a single placed span.
- press `/` in the audio clip editor to mute or unmute the selected event or active time selection.
- for nested grouped events, click **`src`** to step into retained source events, use the adjacent left/right arrows to switch source events, up/down arrows to traverse nested levels, and `c` or `/` to toggle activation.
- drag the vertical **play-start marker** (arrow at top of the ruler) to choose the first sound. the arrangement start stays fixed. with looping off, starting later shortens playback to the remaining material before the end marker.

- to consolidate arrangement clips in place, select audio or midi clips or an arrangement time range and press `command+g` or `option+g`. adjacent copies of the same audio loop can share one source in a single looping clip. when identical fades restart on each copy, hex can render one cycle and repeat it. copies with different fades or timing across tempo changes can share their original audio as separate events inside one clip. each event keeps its own fade and timing. gaps and unrelated sources still render the full span. track effects stay live.
- new audio clips take the sample filename without its extension. select a clip and press `command+r` to rename it. the audio inspector shows the clip name. hover over it to see the source filename.
- drag the divider beside the waveform to resize the audio inspector. narrow it to stack the controls or widen it to see sample and clip settings side by side. press `escape` during a drag to restore the previous width.
- hover over a time field to see its frame count. enter seconds with an `s` suffix, such as `7.5s`, or type a whole number for frames.
- use the audio editor's loop brace, play-start marker, and clip-end handle to edit those bounds independently.

**keep long repeats manageable.** consolidating matching midi repeats can produce one looping clip. matching audio repeats can also keep a shared source when you consolidate them again or save the project. the arrangement shows the repeating waveform or notes across the timeline, including tempo changes.

**resize an edited phrase.** grouped audio can span several source files. drag the group’s clip edge to resize it. inside the audio editor, start an event trim at a header edge. hover over the event to reveal its fade handles.

## event fades and clip gain

- enable **auto fade on split** in editing settings to fade both sides of each new audio event cut. press `e` at the cursor or with a time selection, or drag a selected range to a new position. short events limit the fade length to leave room for the opposite fade.
- inside the audio event editor, hover over an event’s waveform to show its fade controls or hold `f` to show them across events, drag upper squares for fade length, diamonds for curve shape, lower squares for trimming (`command` opts into grid), or `option`-drag endpoints for floor gain. select an edge range and press `option+f` or `command+option+f` to fit a fade to the selection.
- right-click a browser file or folder, audio clip or audio event and choose **open in finder** on macos or **show in folder** on other platforms. the file manager selects the item on disk. for a group with several source files, right-click the event you want in the audio editor.
- right-click an audio clip or an event in the audio editor and choose **normalize**. hex adjusts the clicked item's gain toward a sample peak of 0 dbfs, within the gain range of −60 to +24 db. event normalization leaves neighboring events and clip gain alone. the original file stays unchanged. use undo to restore the previous gain.
- **clip and event gain**: hold `option` and drag vertically on an arrangement audio clip's top edge (between trim corners) or an event's top edge to adjust gain in db; hold `shift` for fine precision. when multiple audio clips are selected, gain changes apply relatively across the selection.
- select an audio event or drag a time range, then click **random gain**. use **−** and **+** to set the range from 0 to ±24 db in 0.5 db steps. each click adjusts each touched event independently from its current gain, including the parts outside the selection. the default is ±3 db. undo restores the entire selection in one step and redo recalls the same gains.

**listen while editing.** during playback, drag a clip or event fade to hear the change. the two upper handles remain independently draggable when they meet. trimming with a lower handle keeps the top of the fade anchored. sliding clip contents leaves the clip fades in place.

**move linked audio events.** when you drag or nudge events in linked clips, hex limits the move so the events stay within the shared start boundary. hold `shift` before starting an event gain drag for fine adjustment from the first movement.

## clip automation

open an arrangement clip and click **automation** in the audio editor or piano roll. the line controls audio source gain or midi clip volume. in audio, the line sits over the current waveform. use the same ruler, loop controls and zoom. drag the event header to move audio. switch to **source** to edit beyond the trim. in midi, the lane shows notes across the full source. a loop repeats the same source curve. for grouped audio, one gain curve spans the event timeline, including gaps. select an event to edit its pitch or warp. each source keeps its own processing.

- click to add a point or drag one to change its time and level. release to commit one edit. press **escape** while dragging to cancel.
- turn on **snap** for 10 ms audio steps or sixteenth notes in midi. the readout shows the selected time and level in db.
- use the left and right arrows to select points and up or down to adjust the level by 1 db. double-click a point or press **delete** to remove it.
- **fade in** and **fade out** replace the curve with a full-source ramp. **reset** clears the curve to unity and preserves the separate clip gain. use **command+z** to undo.
- click **automation** again to hide the audio overlay, or **notes** to return to the piano roll.

## warping, warp pins, and audio clip pitch

![kick intro uses a four-second source inside an eight-second clip. loop is on. the source ends at 4.000s while the clip continues to 8.000s.](images/inspector.png){width=61%}

when the second half repeats unexpectedly, compare **length** with **in** and **out** first. **play from** sets where reading begins. moving it changes the sound at the left edge without moving the clip on the timeline.

to tune just one sound, click its header in **events**. check the event number beside **pitch**, then turn the dial or enable **warp** and choose a mode. other events keep their own settings. turning warp off keeps the pins for later. changing event pitch in **re-pitch** switches that event to **beats** so the dial can control pitch independently.

the first independent processing change on a split clip groups its sources at the current tempo. the events keep their positions in frames when the project tempo changes. use **command+z** to undo the change and restore the original timing.

hex provides six warp modes: **`beats`**, **`re-pitch`**, **`tones`**, **`texture`**, **`complex`**, and **`complex+`**.

- hold `shift` and drag a clip's header edge in arrangement to time-stretch it (a freshly imported unwarped clip switches to `tones` when stretched; warped clips keep their mode).
- in the **events** tab, muted ticks mark detected transients. double-click a tick (or the top edge) to pin a warp marker and enable warp; drag a pin—or drag a tick directly when warp is active—to move that source frame to a new beat while adjacent pins stay locked. double-click an interior pin to remove it.
- **pitch**: drag the **pitch** dial beside the warp controls (`-4800` to `+4800` cents; click to type; `up`/`down` steps 100 cents; `shift+up`/`down` steps 1 cent; double-click resets to 0). in `re-pitch` mode, tempo controls pitch directly. new material uses the current anti-aliased resampling version, while older projects preserve their saved version.
- **file-backed clips**: audio event and transform editing works on file-backed clips via bounded source windows; edits that exceed bounded source-window limits refuse cleanly before modifying the project.

while the arrangement plays, drag the clip pitch control to audition the change. to find the original recording on disk, use the audio clip or event context menu to reveal its source in finder.

# linked clip copies (aliases)

**decide what should change together.** imagine four repeats of a vocal. tune a phrase once across all four, fade the second repeat into a break, then give the fourth a different pitch. [make linked copies](#write-one-hook-and-give-the-last-repeat-a-different-ending) first.

| change | what to select | what to expect |
| --- | --- | --- |
| correct the pitch | any linked member | the correction reaches all four |
| fade into the break | the second clip’s fade handle | only the second instance fades |
| change the ending | the last header, then `shift+i` | subsequent pitch edits stay on that copy |

with whole clips selected in arrangement:

- press **`d`** to create **independent copies**.
- press **`command+d`** to create **linked clip copies (aliases)**, marked with a small link icon in the clip header. hover over the link icon in arrangement to highlight the visible copies that share that source. move away to clear the highlight without changing selection.

linked audio aliases share their events, pitch, and warp edits; linked midi aliases share their note content. each alias retains its own arrangement position, trims, loop window, and fades.

- there is **no privileged original**: deleting the first clip leaves all remaining aliases linked and intact.
- press **`shift+i`** (or choose **make unique** from the clip menu) to detach selected aliases into independent clips without changing their current sound.
- choose **apply settings to aliases** from the clip menu to propagate the picked clip's local settings across every member of its alias group while preserving each clip's timeline position.

# editing midi clips and notes

![bass a in the demo. the horizontal blocks show pitch and duration. the stems below show velocity. the grid selector reads 1/16.](images/midi.png){width=100%}

click **refs** in an arrangement piano roll to see faint notes from other tracks. they follow the first pass of the open clip up to its first loop seam. click or draw over them to edit only the open clip. click **refs** again to hide them. the view shows up to 8,192 reference notes at a time.

**tighten one entrance.** use plain `q` here. `command+q` requests quit. click in the piano roll, select just the early notes and choose a subdivision that matches the phrase. press `q`. compare the left edges with the grid and listen to the unchanged notes around them. if the result feels too rigid, undo and try a smaller selection. an empty selection affects the entire clip.

press `command+shift+t` to add a track and `command+shift+m` to create a midi clip, then select the clip to open the lower piano roll.

- **draw and select**: press `b` inside the focused midi editor to toggle draw mode; `command+a` selects all notes; `shift+up`/`down` transposes selected notes by an octave; `c` or `/` toggles selected note activation (muted notes remain editable and silent).
- select one midi clip in the arranger and press `option+q` to snap note starts to the current arranger grid. the piano roll can stay closed. for looping clips, the first played onset determines the timing of each repeated note. if snapping is off or the edit would overlap notes on the same pitch, the notes stay in place.
- **copy groove** from an arrangement midi clip or a plain, non-looping resident audio clip. for edited audio, bounce first. once the status line confirms the copy, right-click a midi clip and choose **apply groove** at 25%, 50%, 75% or 100%. hex repeats the pattern from the start of the destination clip. the strongest active note or detected attack in each sixteenth-note slot supplies timing and velocity. empty slots leave notes alone. notes keep their original length and expression. a shift that would cut a note short leaves its start in place. same-pitch collisions cancel the edit. undo before comparing another strength. the copied pattern is temporary and the applied notes save with the project.
- after **copy groove**, choose **apply rhythm gate** on an independent arrangement midi clip or plain, non-looping audio clip. the copied rhythm repeats as an editable clip volume curve. midi gates follow the played note lengths. audio gates estimate each attack’s decay from 30 to 500 ms. each new attack closes the previous gate. the strongest hit reaches the original clip level. rests become silent. notes, pitches and the original audio file stay intact. open clip **automation** to adjust the points. undo once to remove the gate. clear existing curves first, consolidate partial midi loops or bounce edited audio. split long destinations if the curve would exceed 1,024 points.
- right-click an independent arrangement clip and choose **clip variations…**. loop the passage first to compare it in context. **space** toggles playback. **hear original** switches back to the saved notes or audio settings. **roll** or **r** generates a new proposal from the original clip. lock a dimension to keep its current proposed values on the next roll. **enter** applies the variation in one undo step. **escape** discards it.
- **amount** cycles from 1 to 4. each step allows one more key of pitch movement, 8 velocity units, 1/128 of a quarter note in timing and 1/16 of the original duration in length. **note chance** sets how often a roll varies each active note. playback repeats the resulting pattern. overlapping pitches that would trim notes are refused. on audio, each step allows 1.5 db of gain movement and one more pitch step measured from key 60 in the project tuning. variations require resident playback and use the same note limit as the project.
- **quantize notes**: press `q` in the focused piano roll to snap note starts to the nearest line of the current grid. if notes are selected, only those notes move. with an empty selection, the shortcut quantizes all notes in the clip. note lengths stay fixed. if the grid is off or snapping would overlap notes on the same pitch, the notes stay in place.
- **time stretching**: in arrangement, hold `shift` and drag either edge of a midi clip to scale note positions, lengths, source offsets, loop markers, and retained clip-volume points proportionally while keeping pitch and velocity intact.
- **per-note expression (mpe)**: hex stores per-note pitch, timbre, and pressure on authored notes. when routed to a hosted vst3 instrument declaring per-note tuning or brightness on that midi channel, notes transmit initial expression and live mpe pitch bend / slide (`cc74`) per member channel.
- **computer midi keyboard (`m`)**: press `m` to toggle qwerty note playback on the selected track's instrument. while enabled, letter keys play notes instead of triggering single-letter editing shortcuts.

- in the piano roll, adjust the loop brace, play-start marker, and clip-end handle independently. moving play start leaves the notes and snap grid in place.

- hex remembers whether you last used the pattern editor or piano roll for each midi clip. it also remembers pattern trig counts separately for each clip and drum rack pad.
- muted notes appear in dim gray in arrangement previews. deleting a muted midi clip leaves sounding voices shared with other clips intact.

**large midi projects.** hex sets the project note budget from installed memory at startup. a mac with 24 gib supports up to 393,216 authored notes across arrangement and console. very large projects may need a machine with more memory to reopen. older versions can reject projects above 65,536 notes. instrument polyphony and event density still depend on how many notes sound together.

**write across a clip edge.** in the arrangement piano roll, double-click or draw a note before the beginning or beyond the end of the clip. you can also drag notes across the clip boundaries. use `command+z` to undo the edit. moving a note across the playhead keeps playback running.

**duplicate notes or a passage.** select notes or a time range in the piano roll and press `d` without holding `command`. use a time selection when the space around the notes is part of the rhythm.

**edit controller points.** when several midi controller points are close together, hex edits the nearest point. a removal click that misses a per-note expression curve leaves the expression intact.

# recording and retrospective capture

## input quantization

![143 bpm · 1 bar for launches · in 1/16 for notes, enter and v.](images/input.png){width=58%}

**in** sets the timing for recorded notes, browser `return` and live paste (`v`). choose **off** for free timing, **adaptive** for the visible grid or **1/4**, **1/8** or **1/16** (default) for the nearest subdivision regardless of zoom.

recording locks the grid at the start of the take. monitoring stays live. hex snaps starts when you finish and keeps note lengths intact.

## arming tracks

in arrangement or console, click **`○`** to arm a track for recording. the button turns red **`●`**. use `command+click` to arm several tracks for recording.

`option+click` the same button to arm the track’s output for sampling. the button turns cyan **`◉`**. repeat `option+click` to disarm sampling, or click normally to switch back to recording. groups support sampling only. on main and returns, click **`◉`** directly to toggle sampling.

## recording midi notes

1. arm the target track (`○`), select a track with an enabled instrument (native or vst3), and choose **overdub** or **replace** mode on the transport record controls.
2. configure a hardware midi controller in settings (or status bar midi control) or enable the computer midi keyboard (`m`).
3. click **`●`** in the transport to start recording. live notes paint in real time on both the arrangement clip and the piano roll while recording, accounting for the prepared graph's playback latency.
4. click **`●`** again to finish while playback continues, or press `escape` to stop. the finished take commits as one undoable edit. an interrupted take is retained explicitly (`●` retries commit; `×` discards) and is never lost silently.

## recording an audio input

1. open **hex → settings…** and choose your interface or **system default** under **audio input**. grant macos microphone access if prompted.
2. choose **software** under **monitoring** to hear the armed input through hex, or choose **hardware** and monitor directly through your interface. arm the destination track.
3. start playback and use the audio record button in the transport. click it again to finish and commit the take as one undoable edit. keep recorded media in place for project reopen.

## recording and comping takes

1. right-click the destination track header in arrangement and choose **add take lane**. hex inserts a muted track immediately above it, routed to the destination.
2. arm the new lane and record a pass. finish recording before seeking back. repeat from the destination header for each new pass. uninterrupted loop recording across a wrap is unsupported.
3. right-click a recorded clip and choose **comp whole take** to lay down the first pass. to replace a phrase, drag a time selection inside another take and right-click that clip for **comp selected range**. the selection must fit inside one active audio clip.
4. listen on the destination track. each promotion replaces audio at the same time and adds short fades at new cuts. undo reverses one promotion. original takes and destination automation remain editable.

the lane uses ordinary track mute and output routing. unmute it to audition, then mute it again before comping. changing the output changes its comp destination. the comp uses the dry clip, so put shared effects on the destination. keep all take files available after saving. if a recording fails, check the reported file path before retrying.

## always-on rolling audio recorder

the [rolling recorder](#rescue-a-sound-you-played-before-pressing-record) holds recent audio beside the spectrum. keep a pass promptly before newer audio replaces it.

- press **`command+shift+i`** to toggle rolling recorder isolation on the monitored source (track, return, or main output).
- press **`command+shift+k`** to keep the current rolling audio capture so you can audition and drag excerpts directly into your arrangement.

## reference track player and spectrum comparison

the project spectrum starts at **1/24** octave so you can see nearby peaks in the highs. click **1/24** to cycle through **1/12**, **1/6**, **1/3** and **erb** for a smoother view. these settings only change the display.

click **`reference`** in the top waveform view to open the reference player beside the live spectrum. click **`waveform`** to switch back. drag the divider between the waveform and spectrum to change their widths in either view. loaded reference tracks, level-matching gain trim, and all four cue/loop slots are saved with the project and surface in missing media relinking if moved.

- **load audio**: click **`load…`** or drag a wav, aiff, or flac file onto the reference player pane.
- **seek and loop**: click the waveform to move the playhead, drag across the waveform to draw a loop region, drag loop edges to resize, `shift`-drag inside a loop to slide it, and scroll to zoom or pan.
- **four storable cue/loop slots (`1`–`4`)**: click an empty slot to store the current playhead and loop region; click a stored slot to recall it immediately; `shift`-click to overwrite, `option`-click to toggle per-slot looping, or right-click to clear.
- **quick a/b toggle (`shift+r`)**: click **`ref` / `mix`** in the transport bar, spectrum controls, or reference player—or press **`shift+r`** globally anywhere in hex (outside text fields)—for a click-free crossfade between monitoring your mix and the reference track. while **`ref`** is active, the top scrolling multiband waveform, stereometer/correlation/balance/level insight views, and spectrum analyzer display live reference track data instead of the project mix.
- **lufs volume match (`match`)**: click **`match`** beside the gain trim to level-match the reference track (or its active loop region when looping) to your project mix’s short-term bs.1770-4 lufs in one undoable, saved trim edit. if your mix has not played yet, **`match…`** arms and applies automatically once playback measures your mix; recalling another cue/loop slot while matched re-matches to that section.
- **listen** in the spectrum isolates **sub** (below 60 hz), **low** (60–250 hz), **mid** (250 hz–2 khz), **presence** (2–6 khz), or **high** (above 6 khz). click a band to switch to it. hold **command** while clicking to add or remove bands. press **`shift+r`** to compare the same bands on your mix and reference. select **full**, click the active band again, or leave the spectrum to restore full range. this only changes what you hear. analysis, recordings, and exports stay full-range.
- **mono** beside the bands sums the left and right channels of the mix or reference. click again for stereo. mono saves with the project and also affects the main mix export.
- **overlaid spectrum comparison (`cmp`)**: click **`cmp`** in the spectrum controls or reference player to overlay the live reference track spectrum (amber) alongside your project master spectrum in distinct colors, even while monitoring **`ref`**.

**compare the low end.** click **spectrum** to cycle through **harmonics**, **sub** and the standard plot. widen the plot with the divider if the controls are hidden. start both sources, use **match** to adjust the reference level and enable **cmp** for separate mix and reference rows. click the chart to freeze or resume.

- **harmonics** shows 20–250 hz in 5 hz steps. blue marks a family dominated by its fundamental. warmer colours mean stronger upper partials. grey shows other energy. the percentage estimates how much power the fundamental contributes to the first six harmonics. **h/f** compares the combined upper partials to the fundamental in db. **density** rises when energy spreads across more frequency bands.
- **sub** shows four quarter notes on the project grid. blue bars track the fundamental and orange bars track the combined upper partials. read the three band levels in dbfs above the chart. both charts use a −60 to 0 dbfs scale. when only the reference plays, its position follows the project tempo map. align your reference cue by ear. hex does not detect its downbeat.
- the analyzer looks for a dominant family rooted between 20 and 80 hz. **uncertain** and gaps in the history mean it could not identify one reliably. other instruments can coincide with harmonics. use the colours as a listening guide, not a distortion measurement.

**load from the browser.** drag an audio file from the browser directly onto the reference player. press `shift+r` to compare it with your mix. the main insight display stays live when you select another track or drag and release an arrangement time selection.

**navigate and store a reference loop.** scroll to zoom, then hold the middle mouse button and drag the waveform horizontally to pan. drag either loop edge to adjust the range. a rose highlight and an asterisk beside **loop** indicate an unsaved change. shift-click **loop** to store it in the active slot or the first empty slot. shift-click a numbered slot to choose where to save. click a stored slot to recall it and discard temporary changes.

**adjust a listening band.** select a band and drag its cutoff edges on the spectrum. the response curve and shaded regions show which frequencies you are hearing. click a modified preset to restore its original cutoffs. hold `command` while clicking other bands to combine them. choose **full** to return to full-range monitoring.

when you drop browser audio onto the reference player, the browser preview stops once the player accepts the file.

**inspect a reference loop closely.** zoom into the waveform until you can see individual samples. drag either loop handle to refine the boundary. hold the middle mouse button and drag horizontally to inspect another part of the waveform without changing the loop.

## retrospective capture midi and capture automation

- **capture midi (`command+option+c`)**: captures notes you played live without clicking record and inserts them into the arrangement as a midi clip.
- **capture automation (`command+option+a`)**: captures recent live parameter tweaks performed without recording armed and writes them directly onto the corresponding automation lanes.

# automation

![automation view in the demo. the clips dim so you can edit the lane over them.](images/automation.png){width=100%}

**dip the level under a vocal.** show the backing track’s volume lane. place four points, two just before the words and two just after. leave the outer pair at the original level and lower the inner pair. play through the phrase. the first pair sets the fade down, the middle holds the dip and the last pair returns to the original level. move the outer points farther apart for gentler fades.

press **`a`** or click **`a`** in the toolbar to toggle **arrangement automation view** across all tracks. clips fade into the background while automation curves own editing. press **`shift+a`** to reveal all active and previously shown automation lanes across the arranger at once.

## editing automation lanes

- click the track volume field to show its gain curve. if the field reads **auto**, click it to edit the existing curve.

- click a device parameter to edit it on the main track row. when you switch parameters, a curve with points or recorded moves stays visible in its own lane below. an empty preview is replaced.

- click empty lane space to insert a point; drag points to move (`command` gives free beat placement); drag a marquee rectangle to select multiple points (`shift` adds, `command` toggles); drag any selected point to move the selection together; press `backspace` to delete selected points; press `escape` to cancel a held drag.
- right-click a supported device parameter and choose **show automation** (main track automation row) or **add new automation lane** (dedicated lane). track, return, and main headers also provide **automatable parameters…**.
- **show used automation lanes** displays lanes with authored points; **show all automation lanes** restores shown empty lanes and the active parameter preview.
- right-click a node in a continuous automation lane and choose **step node** to hold its value until the next point, or **curve node** to reconnect the points with a straight segment you can bend. press `h` to toggle the selected nodes between these modes. a right-click on a selected node keeps the group selected.
- drag across empty space in a continuous device automation lane to select a time range. press `0` or right-click the lane and choose **simplify** to reduce interior points and refit the curve. repeat to reduce it further. the first and last selected points stay in place, and step changes are preserved. each pass has its own undo.
- drag a device automation selection handle to scale, ramp or stretch the curve. the faint line shows the original shape over the starting selection until you release or cancel.
- right-click a lane for **clear automation** (returns to base value) or **hide lane** (keeps the curve active while hiding its lane). parameters with authored curves display a red indicator on the device control and graph handle.

- **enter an exact value.** select one or more device automation nodes, click the value in the status bar, type a value in the parameter's displayed units and press `enter`. selecting several nodes applies the same value to all of them.
- **preview a curve edit.** drag a device automation point during playback to hear the change. the preview stays visible through release. toggling automation view keeps the arrangement centered on the same passage.

**select an eq parameter without changing it.** click the frequency, gain or q label for an eq node. hex focuses the corresponding value and selects its automation lane.

**keep curves and switches intact.** time selection and arrangement section edits preserve curved device, pan and send automation. bypass stays at its previous value until the switch beat, including when you cut the automation.

## console automation modes

enable both **record** and **automation record** in the transport to write parameter moves during playback. leave audio and midi tracks unarmed to record only automation. you do not need to arm a track. with automation record off, existing lanes play back.

move an automatable vst3 control in the plug-in window or in the device parameter list. the lane shows the movement during playback. new continuous recordings become editable curves. parameters with fixed choices keep their steps. lanes with older recorded touch overlays retain that format to preserve earlier moves.

drag an existing eq node during playback to record frequency and gain together, or frequency and q for cuts and notches. `command`-drag a bell vertically to record only q. undo once to remove the pass.

click the mode beside **automation record** to switch between two global behaviors. selecting a mode alone does not start writing.

- **touch** writes while you move a control and returns to the authored curve when you release it.
- **latch** holds the last value after release. stop playback, turn either recording switch off, or switch to touch to finish the pass.
- **retrospective capture**: press **`command+option+a`** (**capture automation**) to write recent live parameter moves after the fact even when no writing mode was armed.

when recording over an existing mixer curve, listen before and after the punched passage to check the transition back to the original automation. through repeated loop passes, hex retains the latest device moves and records mute and device bypass against the scheduled loop position. if a take cannot be completed, the existing lanes are preserved.

**record a filter gesture.** with both recording switches on, drag the filter handle during playback. hex records the changing axes together in one editable pass. live white traces show the recorded movement for each changed filter or eq axis.

switching **automation record** on or off leaves sounding playback intact. continuous takes are fitted to editable curves so you can refine the movement with fewer points.

**record several controls in latch.** move a native or vst3 parameter, release it and select another control. the first value stays latched while you adjust the next one. return to the first parameter to continue its movement. the live trace extends through the held passage.

adding or removing a device keeps automation recording active. pausing playback finishes pending recorded vst3 gestures. continuous recording boundaries remain editable without extra hold points.

**record switches in latch.** during playback, click track mute or device bypass to change the state you currently hear. click again to switch back during the same pass. you can hear the changes before stopping and record them alongside mixer moves, native knobs and filter or eq drags.

while recording volume, existing pan and mute automation continues to play. recorded pan and send values hold until release. turning off automation recording also captures a filter or eq drag you are still holding.

## automatable parameter coverage

- **native effects**: all built-in audio effects across tracks, returns, main, and bound zero-latency source chains support parameter automation—including `declick`, `clipper`, `transient shaper`, and `filter` discrete choice controls—alongside host **input gain**, **output gain**, and **on/off** (bypass).
- **native instruments**: `fm4`, `vector` (`operator`), `sampler` (once a sample is loaded), `subtractive`, `wavetable`, `multisample`, and `drum rack` gain support parameter automation and host bypass.
- **native midi processors**: all 9 built-in midi processors (`pitch`, `chord`, `velocity`, `scale`, `random`, `cc control`, `note length`, `arpeggiator`, and `midi rack` branch bypasses) support parameter automation and host bypass both in track slots and in pre-instrument source-prefix chains.
- **source-owned chains**: bound native sources expose their pre-instrument midi prefix processors, instrument, and zero-latency post-instrument effects in the receiving track's **automatable parameters…** menu, **show used / all automation lanes**, and right-click device menus (keeping source controls visible with red automation indicators when automated).
- **structural non-realtime settings**: controls that alter dsp latency or graph structure—such as latency-changing lookahead, hardware audio/midi port routing, dynamic chain topology, and cyclic `fm4` self-modulation edges—remain intentionally non-automatable.

## automation override and lock

- manually editing an automated parameter overrides its curve without deleting points. right-click the control/lane and choose **re-enable automation**, use the inline re-enable button on an overridden lane, or click the transport's global re-enable control to restore all overridden lanes. a device's automation indicator shows when its automation is overridden, and a device-level re-enable control restores its overridden automation.
- **lock automation**: toggles whether automation envelopes move along with clip and time-range edits.
- while recording automation, delivered mixer and native-device parameter changes appear live in the arrangement lanes.

# bouncing, mixing and routing

right-click a track header and choose **why is this track silent?** to check
the audible position during playback or the playback start when stopped.
the time in the heading stays fixed while you read. type to filter the
findings, use the arrows and enter to visit a control or clip, or press
escape to close. run the check again after making a change.

the check follows the track's main signal path, including downstream
channels. it can flag solo, monitoring, automation, offline media and
confirmed session overrides. it does not measure the signal inside
plug-ins or trace every send. a monitoring hint applies to live input.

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

**bounce with an external sidechain.** when making a merged range bounce, an external key can still drive an effect in the selected material. the key signal itself stays out of the rendered mix. for example, bounce a bass passage with kick-driven compression to keep the ducking without printing the kick.

## track freeze and flatten

> [early / underdeveloped] **track freeze ui**: project commands (`FreezeTrack`, `UnfreezeTrack`) and persistence support exist in hex's engine and storage layers, but **no menu, context menu, or shortcut exposes track freeze in the ui yet**. use the bounce workflows (`b` / `command+b` / **bounce in place**) today for freezing heavy device chains.

## groups, return buses, multi-output, and sidechain routing

in arrangement, open a track’s input or output menu and hover a routing choice to preview the connection. in console, hover a track input or output to underline the connected channels. hover a send or feed to trace its source and destination. the lines show routing, even when a channel is muted. moving away clears them.

- right-click a track header or empty track area for **insert track** or **insert return track**. return buses stay pinned above **main** in arrangement.
- in console, show **sends** and turn the lettered knob for the return you want. in arrangement, drag the bottom of a track header down to reveal the knobs. scroll sideways for more returns, or click **↗** for the full list at any height.
- click **post** on a return to switch all its incoming track sends to **pre**. **post** follows each source track’s volume and pan. **pre** takes the signal after track effects and before volume and pan. for example, lower a vocal fader to silence and a pre-fader reverb still receives the vocal. muting the track stops new signal in both modes.
- tracks can be grouped into hierarchical submix buses with shared group devices, mixer controls, and sends.
- **multi-output routing**: multi-output instruments and drum racks can expose distinct output buses to separate mixer paths.
- **sidechain**: `compressor`, `gate`, `filter`, and compatible vst3 effects accept external stereo sidechain keys with dedicated sidechain gain, mix, and eq filtering.

- type in a track input or output dropdown to filter routing choices by fuzzy search. soloed destinations keep their external sidechain keys active, and sidechain routing can be edited while a vst3 instrument plays.
- use **fx** on a track or on main to bypass its processing while keeping instruments audible and individual device bypass settings intact. this setting saves with the project.

- unmuting a member track or enabling its solo also unmutes its enclosing groups. solo remains assigned to the member track.

### make room for a kick in the bass

1. put **compressor** on the bass. choose the kick track under **sidechain**, or drag its track header onto that field. the kick triggers the detector while the bass changes level.
2. set **key mix** to 100% to trigger from the kick alone. loop a bar and watch **activity**. the key rises from the bottom and reduction dips from the top. the peak shows the largest reduction in the last three seconds.
3. lower the threshold until the bass dips enough to make room for the kick. use **range** to limit the deepest dip.
4. listen to the bass between kicks. increase **hold** if the bass comes back too soon, or shorten **release** if the next note loses its attack. **dry/wet** blends the processed bass with the original.

open **sidechain** to set the detector source and **advanced** for additional controls. the two panels open independently. the activity graph keeps scrolling while you adjust parameters. copying compressor settings preserves the destination's sidechain routing.

**solo a routed track.** soloing a track keeps its signal audible through downstream buses without adding those buses’ own clips. soloing a destination bus keeps its exclusive track inputs audible. when several tracks feed a shared instrument, solo follows the instrument’s output.

## latency and performance indicators

- **view → track latency indicators**: displays a `lat` badge in track headers; hover to inspect local device latency, post-fader arrival, default route compensation, send alignment, and main output arrival in samples and milliseconds (applied graph delay, excluding hardware interface round-trip).
- **view → track performance indicators**: displays six compact cpu-share segments per track and return header; hover for sampled audio-thread share. dim segments indicate no fresh sample (not zero load). external worker cpu is excluded; indicators are diagnostic and do not by themselves prove dropout causality.

- **audio miss report** — click the audio miss badge to open a copyable report of recent callback deadline misses. compare the recorded processing time with the available buffer time. include the report when describing audio interruptions.

**read the actual buffer size.** open **settings → audio** and check **callback** for the measured number of frames, period in milliseconds and sample rate. if the device uses a different size from the one requested, the readout also shows the requested size. use the measured period when comparing processing time with an audio miss report.

# working with devices, presets and a/b compare

select a track, press `command+shift+p` and choose **open / focus device chain** to show its devices in the lower detail strip.

## inserting, organizing, and bypassing devices

- click the trailing `+` to open the device picker. the last insertion slot stays visible, and intermediate slots reveal `+` on hover. you can also drag instruments and audio effects from the browser onto a track header or chain. an instrument drop onto a header requires an empty instrument slot.
- on tracks, groups, returns, and main, use the far-right **out** section to organize output devices separately. collapse or resize it as needed, or pan inside it with the middle mouse button.
- `left` and `right` move between devices, `command+a` selects the chain, `command+c` / `command+x` / `command+v` copy, cut, and paste, `d` duplicates selected effects, and `x` or `backspace` removes them.
- drag a device header onto another track to move it, or hold `option` while dropping to copy it.
- press `/` with device headers selected to toggle bypass together in one edit. latency-bearing native effects keep dry audio aligned when bypassed.
- double-click a title or press `-` or `+` with the device focused to collapse or expand it while processing stays active.
- on native device numeric controls, drag vertically or turn the wheel to adjust. hold `shift` for fine adjustment. double-click the control or readout to reset to the parameter default. click an editable readout to type a value, then press `enter` to apply or `escape` to cancel. a continuous wheel gesture takes one undo step.

hex no longer applies a single project-wide processor count limit when inserting devices. individual chain limits and available processing resources still matter. the project-wide cutoff for native automation targets has also been removed.

**edit several devices together.** with a device header focused, press `command+a` to select every existing device slot on the track. you can remove selected midi processors and audio effects together with `x` or `backspace` in one edit. opening another device’s context menu preserves the selection.

## blend a group with a parallel effects chain

to wrap existing effects, select one or more effects at the same level, right-click a selected device title and choose **group in container**. the container starts at 100% mix. each selected effect keeps its nested chain. if you skip effects in the selection, hex gathers the selected effects at the first selected position in chain order. undo restores the previous order in one step.

to start with an empty container, select the group, click the trailing `+` and insert **container**. use **↳** on its header to add nested effects. for a vst3 effect, first insert it on the same group, then drag its title onto the container’s nested arrow. a container can blend native, vst3 and compatible clap effects. keep any effects that should process the combined signal after the container, outside its nested chain.

try a compressor followed by an eq inside the container. turn **mix** to 100% to hear both effects in series. pull it back to blend in the original group signal. 50% gives both paths equal weight and 0% plays the original. the dry path follows the chain’s reported latency, up to 4096 frames. folding the nested chain leaves mix available.

## shape a kick with drum bus

loop a kick and leave a little headroom with **trim**. turn up **bass**, then raise **solo** to 100% to hear just the added tone. tune it in hz. at 100%, **snap** pulls the frequency to the nearest equal-tempered note. the line shows the bass return and the columns show the output over the last two seconds.

lower **solo** and shorten **decay** until the next kick has room. at 145 bpm, quarter notes are about 414 ms apart. try 250 ms first. decay sets the time for the resonator to fall by 60 db after excitation stops. it also shapes the original low end with bass at zero. 300 ms leaves the original bass envelope unchanged.

use **comp** to blend in compression before **drive**. **shape** moves from soft saturation through limiting at 50% to bass-heavy clipping at 100%. add **crunch** for upper harmonics and lower **damp** to tame the top. turn **transient** left for a shorter hit or right for more sustain. both bring out the onset. use **attack** to adjust the click separately.

set **mix** and match **output** against bypass by ear. raise **delta** to 100% to hear the difference from dry. return **delta** and **solo** to zero before exporting.

## reading device displays

- hover over the stereo meter beside a device to inspect recent peaks. transient shaper, clipper, declick, channel eq, eq three, redux, erosion and phaser-flanger show the history directly on the card. the line shows input and the columns show output. the readouts show the loudest peaks in the last two seconds. the top grid line is 0 dbfs. output above it uses the overload color. these are meter peaks, so individual sample shapes and phase are not shown.
- on **transient shaper**, adjust attack or sustain to see how the detector shapes a 128 ms reference hit. the preview works while stopped. on **clipper**, the curve shows the static clipping stage and the knee shows the input level at which clipping starts.
- on **filter**, drag the point left or right for cutoff, up or down for resonance. click or drag the point to select it, then scroll over the graph to choose 24 db/octave (up) or 12 db/octave (down). click elsewhere to deselect. listen while dragging, press escape to cancel or undo once to restore both values. the cutoff marker follows the static wet response before lfo and envelope modulation. the center line represents 0 db of gain. toggle **spectrum** to see the incoming trace, filled output and filter curve on the same logarithmic frequency axis. inside a drum rack these signals come from that insert on the selected pad, before the pads are mixed. the spectrum uses its own −96 to 0 dbfs scale and clears when fresh audio is unavailable.

## universal a/b compare

every native device and hosted vst3 card supports instant two-slot a/b comparison:

- press **`'`** to toggle between **slot a** and **slot b**.
- press **`;`** to copy the active slot to the inactive slot (a → b when a is active, b → a when b is active; keeps the current slot active and is undoable with `command+z`).
- a/b shortcuts stay active even while focusing or dragging non-text controls and graph handles on the device card.

click the a/b control to switch slots, or right-click it to copy the active slot. try the [eq comparison](#compare-an-eq-cut-at-the-same-point-in-the-song) on a loop.

### compare at matched loudness

stop arrangement playback and set the play start on an audible passage.
open the device preset menu and choose **capture loudness reference**.
when the reference is ready, switch a/b, bypass the device or adjust its
settings. click **compare current**. hex repeats the same two seconds of
the full mix, alternating the reference and the current sound. the label
shows which pass is playing and its temporary gain adjustment.

hex matches integrated loudness by turning down the louder pass. it can
lower both passes to leave sample peak headroom before browser audition
gain. press escape or **end** to exit. your device edits remain. comparison
gain never changes the project. a new edit stops the loop and keeps the
reference for another comparison.

this preview starts with fresh effects, requires fully resident audio,
native devices and output at the project rate. it rejects silence or
passages that cannot be matched reliably.

## track sounds

open a device’s preset menu on an unfrozen track. choose **capture sound a**,
edit the sound, then **capture sound b**. use **recall sound a** and
**recall sound b** to compare while playing. to update a filled slot,
choose its **overwrite** command. the two slots travel with the project.

**device from sound a** restores just the device that opened the menu.
right-click a native parameter and choose **value from sound a** to take
only that value. the same choices are available for b. undo reverses a recall.
automation can still control what you hear.

a sound holds device settings, bypass and modulation. it leaves clips,
routing, automation and the individual device comparison slots in place.
use the original devices in the same order. capture a new sound after
changing the chain. use native devices without external media. the combined
project limit for snapshot state payloads is 8 mib.

## user presets and `.hexdevice` packages

- every native device supports saving/loading **user presets** (`.hexpreset`, with legacy `.hex-device-preset.json` support) and **save as default**, preserving both a/b comparison slots and nested device units.
- select multiple device titles on one track, open the preset menu on a selected device and choose **save selected chain**. name the `.hexchain` file in the browser and press enter.
- select a destination track and double-click the chain in the browser. hex restores devices in signal order, with midi processing before the instrument and effects appended after existing effects. occupied instrument slots and incompatible tracks are refused. undo removes the insertion in one step.
- chains keep nested units and a/b settings. keep the referenced original media available in the local store and install the required device providers before loading a chain on another machine.
- **factory library note**: hex does not yet ship a bundled factory preset library in the app bundle.
- **`.hexdevice` packages**: drop signed packages onto the arrangement separately from audio. compare the publisher and public key with a trusted source before choosing install. cancel skips that file. hex stores approved packages in its application support devices folder and preserves system quarantine. installation leaves tracks unchanged. compatible packages appear by display name in the browser after installation. devices with an unsupported panel use generic parameter controls. quarantined and incompatible packages remain unavailable. restart to activate a newer generation of an already loaded device.

approved packages can also supply drum rack and midi rack templates, hardware profiles and named modulation presets. choose installed modulation presets from the modulation menu. approved hardware profiles insert as external devices.

compatible installed devices share native editing controls, including sampler waveform gestures, eq graph editing, filter spectra and dynamics displays. compatible installed instruments and effects can also run inside drum rack pads.

**load a preset from the browser.** drag a `.hexpreset` file onto an arrangement track to load the saved device there, or drop it in a gap between tracks to create a track with that device. the preset restores its saved settings and a/b comparison slots. dropping an instrument preset onto a track with an instrument replaces that instrument.

# modulation and modulators `[early / underdeveloped]`

> [early / underdeveloped] hex supports device-local modulation, routes to other devices and selected mixer controls. available destinations depend on the source and receiving device. check the mapping choices before building a patch around a particular route.

## what works today

use the **dial** button for macros and the **wave** button for modulators. each open strip has a thin border in its button's color. click an empty `+` slot to add a macro or choose a modulator. installed source presets appear in the modulation menu.

select a device and open **project → modulators** in the browser to inspect its sources and destinations. drag a signed percentage up or down to preview the depth. use **map** on a free output or **remap** on an existing route, then choose a destination. **back** leaves the route unchanged. remapping retains the depth, range and on/off state. undo restores the previous destination.

**move more than one device with a source.** choose an eligible source such as an `lfo`, start mapping and select a supported parameter on another device. adjust the depth while listening. mixer destinations include track volume, pan and sends, return volume and pan, and main volume.

modulator banks are available on supported effects and instruments, including `vector`, loaded `sampler`, `fm4`, `subtractive`, `wavetable`, `multisample`, `drum rack`, vst3 instruments and native midi effects. hosted vst3 audio effects support up to 16 continuous plug-in parameters as local modulation targets.

eligible devices support up to **32 modulators** and **256 modulation routes per device**. supported local routes include host input and output gain and modulation of another modulator where the routing does not form a cycle.

## draw a repeating curve

choose **wave → + → curve** on a device such as utility. select **edit curve** and drag across the grid. the center line is zero. the upper half adds to the target and the lower half subtracts at positive mapping depths. each cycle follows the arrangement beat, including seeks and loops.

choose a cycle from **1/16** to **4/1**. **flat** clears the drawing to zero, **invert** flips it vertically, **smooth** softens sharp changes and **duck** restores the starting shape. press **enter** to apply the whole drawing as one edit or **escape** to cancel. match the two endpoints for a seamless repeat.

for a pumping bass line, leave the cycle at **1/4**, select **map**, then choose the bass track’s mixer gain. increase the positive depth until the downbeat dips enough. the starting curve returns to the original gain halfway through each beat.

## built-in modulators

- **periodic and random** — `lfo`, `random`, `audio rate`, `steps`, `curve`, `ramp`
- **envelopes and followers** — `follower`, `adsr`, `ahd on release`
- **performance and macros** — `macro`, `macro-4`, `button`, `buttons`, `note pressure`, `note counter`, `note snapshots`
- **utility and combiners** — `math`, `mix`

## what is not implemented yet

- audio-input and note-triggered modulators cannot target other devices or mixer controls.
- `note pressure` modulation is limited to `fm4` source receivers targeting carrier weights 1–4.
- the parametric `eq` (`hex.eq`) exposes output gain for modulation. individual band frequency, gain and q remain unavailable as modulation targets.
- modulation of effects in a source's prefix chain remains unsupported.

# hex instrument reference

open the device panel `+` picker to choose an instrument. use presets and a/b compare to keep a starting point while editing.

## vector (4-operator fm / additive synthesizer)

![vector on the demo lead. the four operator rows sit on the left. the blue envelope traces the shape of the selected operator over time.](images/vector.png){width=100%}

**soften a sharp entrance.** loop a phrase with spaces between notes. [copy your starting sound](#universal-ab-compare) to the other slot. select an audible operator, lengthen its attack and compare the two slots. shorten release if the notes run into one another. on a modulating operator the most obvious change can be brightness.

- **operators & routing**: classic fm routing algorithms plus free oscillator-to-oscillator and oscillator-to-pitch fm modulation matrix; per-operator adsr envelopes with adjustable slopes, end levels, and loop-sync.
- **filter & shaper**: resonant multimode filter with nonlinear circuit drive, waveshaper, dedicated filter envelope, and velocity/key tracking.
- **pitch & modulation**: bipolar pitch envelope, extended lfo with envelope, global voice count, time scaling, tone, transpose, and volume, plus full automation and device-local modulator bank support.
- **modulating envelopes** — activate **map** on a modulator and select attack, decay, sustain or release on an oscillator, filter, pitch or lfo envelope. for the filter, turn it on and set **env st** above or below zero to hear the envelope. release time is taken at note-off, so later changes leave the ringing note alone.
- *note*: the custom harmonic-drawing toolbar inside `vector` is currently disabled in the ui while its interaction contract is finalized.

**edit a sounding note.** hold a note while adjusting an oscillator envelope. vector keeps the voice running through the edit so you can hear the change without retriggering the note.

## sampler

right-click an arrangement or session audio clip and choose **slice transients to sampler**.
hex detects transients in memory (resampling when needed) and adds a sampler track in slice mode with an editable midi pattern at the same time.
solo the new track to hear it by itself; the original clip stays active. each key triggers a slice through to the next marker, with the base note starting at midi note 36 (`c1`) and shifting lower for long patterns up to 128 slices. one undo removes the new track and its imported asset.

a new sampler starts in **one-shot** with **trigger** enabled, so even a short midi note plays the whole hit. the amplitude envelope starts at 0 ms attack, 100 ms decay and 100% sustain. switch to **gate** on **playback** to use the 50 ms release. replacing a loaded sample keeps your mode and envelope.

drop a sample onto a standalone sampler from the sample browser, **project samples**, finder, or an online arrangement or session audio clip—or click **load** / **load sample…** to choose a file from disk. click **clr** to clear a loaded sample back to an empty sampler in one undo step, and click **▶** / **■** to audition the loaded file. sample replacement works in classic, one-shot, and slice modes.

to compare kicks in a pattern, loop the midi clip and click **replace** beside **load** on the sampler. click a sample in the browser or step through the list with the arrow keys. the next notes play the selected sample through the instrument. press **return** or double-click to keep it. press **escape** to restore the original. only the confirmed replacement adds an undo step.

- **waveform navigation & editing**: scroll vertically (or click **+** / **−** / **1:1**) to zoom the waveform horizontally, and scroll horizontally (or click **<** / **>**) to pan. click to place the edit cursor and use **left** / **right** (**shift** for 1-frame fine nudging, **option** for 100-frame steps) plus the `[←` / `→]` buttons to set start and end at the cursor.
- **direct handles & snap**: drag the visible **start** / **end** grab tabs to trim the sample, hold **shift** for fine adjustment, and double-click a handle to reset it to its default. toggle **0x** in the ruler to snap dragged trim, loop, and slice boundaries to nearby zero-crossings. a live readout shows the exact frame, time, or envelope value during drags.
- **classic looping**: click **loop on** / **loop off** to toggle looping. drag the loop-in and loop-out tabs on the 16 px lower strip, drag the loop band body to shift the loop window atomically, or drag the warm-accent **crossfade** handle directly to adjust seam crossfade length. press **escape** during any drag to cancel.
- **amplitude envelope**: on **main** or **voice**, drag **a**, **h**, **d**, and **r** horizontally to set attack, hold, decay, and release. drag **s** vertically for sustain. double-click a handle to reset it. the short ticks mark the actual breakpoints. handles stay apart even at zero milliseconds. stage widths use a logarithmic scale, independent of the waveform timeline. the sustain length illustrates a held note. trigger mode leaves out release.
- **filter and pitch envelopes**: enable a filter on **filter** to edit its adsr graph. raise or lower the filter envelope amount to hear its effect. on **mod**, drag **p** up or down for positive or negative pitch movement and adjust **a** and **d** for timing. the adjacent plot shows two lfo cycles and the duration of one cycle.
- on **grain**, turn **grains** on. with sync off, hold a gated note and move **position** to explore the trimmed sample or slice. **size** sets the window in milliseconds. **density** overlaps one to four windows per voice. **spread** scatters them around the chosen position. waveform lines show the active reads, up to eight. turn on **sync beats** to scan in time, or use trigger mode for a finite pass.
- **sync beats** on **playback** sets the length of one loop, slice or trimmed sample in quarter notes. enter **4** for a bar of 4/4. pitch follows the key independently. a ping-pong loop takes two passes to return. without a host clock, playback uses 120 bpm. reset to **off** for normal repitch.
- **automatic chopping**: load a loop, select **slice** on **playback**, trim the region, then click **chop**. hex finds attacks in the original audio and replaces the slice markers in one undo step. the first key starts at the trim boundary. click **cancel** during analysis to keep your markers. use **undo** after the edit lands.
- **slice editing**: switch to **playback** for an unobstructed waveform. in **slice** mode, slice regions, markers, and midi key labels (`s1 c1`, …) render on the waveform: drag any slice marker, double-click the waveform or click **+slice** to add a slice, right-click a marker or click **-slice** to remove it, and edit **slice base** in the main tab.
- **five compact control tabs**: switch between **main** (gain in db, transpose, trim, loop or slice controls, adsr), **playback** (mode: classic/one-shot/slice, gate/trigger, reverse, root note, detune, pan, velocity, fade in/out, loop mode forward/ping-pong, linear/equal-power crossfade law), **voice** (voices, poly/mono/legato, glide, choke, pitch bend range, amp hold/curve, interpolation, sustain-loop release tail), **filter** (off/lp/hp/bp/notch svf, cutoff, resonance, drive, keytrack, velocity, filter adsr), and **mod** (pitch envelope, internal lfo shape/retrigger/rate/pitch/filter/amp/pan depths, mod wheel).
- **live playheads, presets & modulators**: up to 8 active polyphonic playheads and an active voice count badge animate directly over the waveform. loaded samplers support automation, user presets, a/b compare, and device-local modulators targeting all 18 modulatable sampler parameters across both track and unassigned source views.

## fm4

standalone 4-operator phase-modulation synthesizer kernel exposing `op1`–`op4` ratio, level, and phase, full 4×4 modulation matrix, carrier weights, and adsr envelope. renders using generic parameter rows; supports automation, user presets, and device-local modulators (including `note pressure` on carrier weights when bound as a source receiver).

## subtractive

two band-limited oscillators with semitone, detune and level controls feed a 24 db/octave low-pass filter with cutoff and resonance. shape the sound with the adsr envelope and play up to 64 voices. the generic parameter rows support automation and presets. open the modulator bank to map supported controls.

## sine

minimal zero-parameter analytic sine-wave instrument, tuning-aware for quick testing and microtonal reference auditioning.

## dyadra

add `dyadra` to a midi track and play a note. **sound** keeps both layers visible. choose a model, then shape it with the two dials beside pitch. their names change with the model. use each layer’s filter switch to compare its filtered and dry sound. pan and level set the blend. drive and limit act on the two layers together.

### choose where movement belongs

for a sweep that moves the whole chord together, open **modulators** in the device sidebar. add an lfo, choose **map** and drag on layer a’s cutoff. map the same lfo to layer b with the opposite depth. use a shared macro to play both layers from one control.

for movement that belongs to a single note, open **voice**. pick the receiving layer and a destination. drag a source value up or down to set a signed depth. for example, select **layer b**, choose **cutoff**, then enable b’s filter, lower its cutoff and raise **other mod**. each new note now opens b’s filter with a’s modulation envelope. try **slide** for note-by-note control from an expressive keyboard. zero removes the connection.

**expand matrix** shows every destination for the selected layer. the columns marked **x** come from the other layer. copy replaces the opposite layer’s internal routes. clear removes the displayed layer’s routes. use undo to reverse either edit. return to **sound** to close the grid.

### shape a note

- **env** edits the amplitude and modulation contours. link copies a’s envelopes to b and keeps edits together. unlink to edit them independently. use undo to recover the earlier contours. drag a handle vertically to change a segment, or edit the value below it. gate holds sustain. trigger plays once, loop repeats the full contour and ad loop repeats attack and decay.
- **motion** sets two lfos per layer. choose a free rate or a beat division. the two effects process lfo 1 in order. **voice** offers the original lfo 1 and the processed **fx** signal separately.
- **play** sets polyphony, glide, stacking, phase and scale. stack makes extra copies of a note. use spread as a voice source or raise stereo to separate those copies. more copies and resonators use more processing time. scale root and mode belong to the patch. the project tuning supplies the key frequencies.

try a short metallic pluck. select **tine** on a, switch b off, enable **plate**, and shorten release. for a wider sound, bring b back with **triangle flock**, choose two stacked voices and raise spread and stereo. save the result from the device preset menu.

## wavetable

insert `wavetable` and play a midi note. on **osc**, drag vertically on the wave stack to scan through the bank. basic shapes moves from sine through triangle and saw to square. raise the level of oscillator b to blend in a second bank. tune the oscillators independently and try a warp mode with the warp dial.

open the device preset menu for **undertow** (bass), **porcelain** (keys), **filament** (lead), **drift glass** (pad) or **relay** (texture). **init · basic shapes** resets the synth. these presets return to the factory banks and keep any imported file attached.

in a resident project, drop a mono or stereo wav file onto the wavetable device card. use 64 to 524,288 source frames. the two oscillators share the file and scan it independently. **smooth** fades each cycle at the seam. **raw** keeps the original waveform. choose **bank** to return to a factory sound while keeping the file attached. dropping another file replaces the shared sample. undo restores the previous one.

- **expand** on **osc** shows both filters beside the wave stacks. choose a mode and drag a curve vertically to change its cutoff. when linked, either curve adjusts both cutoffs.
- **filters** lets you drag the cutoff curves. choose serial, parallel or split routing.
- **env** shapes the amplitude and two modulation envelopes.
- **matrix** routes envelopes, lfos and performance controls to sound parameters. choose a source and target, then set a positive or negative depth.
- **voices** controls mono glide and stereo unison. increase detune and width to spread the voices.

older patches with no table stay silent. patches with a project sample keep their original source.

## multisample `[early / underdeveloped]`

> [early / underdeveloped] `multisample` implements resident key-zone and velocity-layer playback in the engine (`gain`, `overlap policy`, `voice limit`), but currently exposes only a generic 3-row parameter panel and **has no key-zone, velocity-layer editor, or sample-mapping ui yet**.

open the modulator bank to map supported multisample controls. key-zone and velocity-layer editing remain unavailable.

## drum rack

open a midi clip on a drum rack track to see loaded pad names and colours alongside their note numbers. empty keys keep their pitch labels. the keyboard follows the clip being edited in arrangement or session.

scroll the 4×4 grid vertically or choose a bank from the overview to reach all 128 midi keys. click **8×8** for a larger performance grid and **4×4** to see names again. enable **follow** to select newly sounding notes on the selected track. the line under an active pad shows velocity.

click a pad to select and audition it. drop a sample or built-in instrument on the pad or its chain to the right. when another track has a compatible instrument, click **+** on the chain to copy its sound. selecting another pad shows its own instrument. change the play note beside **mute** to tune the triggered note independently of the incoming midi key.

drop **filter** or another supported stereo effect after the instrument to process only that pad. use the same controls as on a track, including the filter response display and cutoff dial. drag an effect by its title to reorder it. each pad holds up to eight effects. click a device title to select it, then use left and right to move the selection. double-click the title to collapse or expand the device. **−** collapses and **+** expands. **d** duplicates a selected effect and backspace removes it. removing the instrument clears the pad and its effects.

drag a sound to move it. drop it on another sound to swap them. option-drag to an empty pad to make an independent copy. choose a swatch below **name** and **solo** to colour the pad and the brackets around its devices. **×** resets the colour. shift-click loaded pads to apply a colour, **mute** or **solo** together. click a single pad to clear the group. use **name** to rename the selected sound. the small waveform uses the sample’s original peak overview when available.

the **gain** dial sets the whole rack’s level. the controls below it set the selected pad’s level, choke group and output. a loaded pad sampler shares the standalone sampler’s waveform view, direct trim/loop/adsr handles, live per-pad playheads, and five control tabs (**main**, **playback**, **voice**, **filter**, **mod**). click or drag any numeric field (hold shift for fine adjustments, double-click to reset), and click toggles to switch discrete modes.

for open and closed hats, click **choke** on both pads until they show the same number. shift-click steps backwards. playing one sends a note-off to the other. choose **aux** only when the rack’s auxiliary output is routed. **main** restores the normal output.

## external instruments and effects

choose **external instrument** for a hardware sound source or **external audio effect** for an outboard processor. confirm the interface send and return paths and check the round trip before recording. keep the hardware connected during playback. print a pass to audio before taking the project to a computer without that hardware.

> [early / underdeveloped] a device chain and a rack are different. the audio and instrument rack editors are unavailable. use a group for a shared chain across several tracks.

# hex audio effect reference

![the demo lead’s eq. the steep rise at the left removes low frequencies. the shallow dip and boost shape the middle of the sound.](images/equalizer.png){width=85%}

**clean up a lead in context.** play the lead and bass together. open **eq** on the lead and double-click near the left edge of the graph to add a low cut. move it up in frequency until the lead starts losing body, then back off. use `shift`-wheel over the cut to change its slope. select the band and press `/` to compare with the cut disabled. double-click the node to remove it and its automation. undo restores both.

## choose a processor by ear

| what you hear | start with | listen for |
| --- | --- | --- |
| one pitched ring | **eq** with **grab peak** | pull down the peak and adjust q with the wheel. keep the neighboring notes intact. |
| a few isolated clicks | **declick** | loop one click with its surrounding audio. check that drum attacks stay clear. |
| drums with too little attack | **transient shaper** | bring up attack, then adjust sustain for space between hits. |
| uneven phrase levels | **compressor** | lower the threshold until loud notes settle. check that the next note recovers its attack. |
| peaks above the intended ceiling | **clipper** | set the ceiling first. raise drive gradually and compare cymbals and consonants. |
| a dry part that needs depth | **reverb** or **delay** | listen through the next phrase. reduce the tail or repeats if they mask it. |

hex provides native audio effects through the left browser and the device panel `+` picker. effects support live automation, a/b compare, and user presets; supported device panels also expose device-local modulators.

**shape a kick.** try [drum bus](#shape-a-kick-with-drum-bus) when the kick needs a tuned low end and a separately adjustable attack. listen to the resonance decay against the next hit before adding more drive.

# hex midi effect reference

find all **9 native midi effects** in the browser under **midi effects** or use the device panel `+` picker. each has dedicated controls and supports user presets, a/b compare and modulator banks.

**build a chain.** insert `chord` before `arpeggiator` on a track with an instrument. hold one note and listen to the arpeggiator step through the generated chord. adjust the chord intervals and arpeggiator rate, then bypass one processor at a time to hear what each stage contributes. the processors run in chain order.

| device | what it does and key controls |
| --- | --- |
| **`pitch`** | transposes notes by semitones. set `lowest`, `range` and the `clamp`, `drop` or `fold` overflow behavior. |
| **`chord`** | adds up to six harmonic voices with individual interval and velocity settings. |
| **`velocity`** | reshapes note dynamics using mode, output limits, range, drive and companding controls. |
| **`scale`** | constrains notes to a scale using base, transpose, range and overflow settings. |
| **`random`** | varies note pitch using chance, choices, scale, sign, seed and overflow settings. |
| **`cc control`** | generates and smooths two midi cc lanes with independent controller numbers, values, limits and channel settings. |
| **`note length`** | changes note duration using trigger, mode, length, sync, gate and retrigger controls. length ranges from 1 to 10000 ms and gate from 1 to 200%. |
| **`arpeggiator`** | steps through held notes using style, rate, gate, steps, distance and retrigger settings. |
| **`midi rack`** | organizes midi processing into two branches with nesting up to depth two. |

# third-party plug-ins (vst3, clap, au)

## vst3 plug-in hosting

hex hosts vst3 instruments and audio effects out-of-process via a native helper bridge on macos apple silicon, protecting the host process from plug-in crashes.

- **scanning**: in the browser's vst3 section, click **scan vst3** to discover new or changed plug-ins in enabled folders. hold `option` while clicking **scan vst3** to force a full rescan and retry previously failed bundles.
- **capabilities**: supports audio effects, instruments, stereo sidechain, vst3 processor midi output routing, parameter automation and touch recording, universal a/b compare, mpe per-note tuning/brightness (when declared by the plug-in), up to 16 modulated targets on vst3 audio effects, and offline export (including real-time fallback where required).
- **spacebar transport focus**: **space controls transport in vst3 editors** is enabled by default in settings so plain `space` plays/pauses even when a plug-in window has focus (turn off and restart hex to pass plain `space` to plug-ins).
- *packaging note*: local `./release` beta builds exclude optional external vst3 helper profiles unless configured; check your package's release notes if vst3 hosting is unavailable in a given build.

- editor popups stay above the floating plug-in window. automation lane edits keep vst3 effect editors open, and moving a vst3 device between chains preserves its live settings.

vst3 instruments also expose modulator banks. check the available mapping targets on the selected device. vst3 processing at 256 frames is supported with smaller audio device buffers.

**record from the plug-in window.** enable **record** and **automation record**, start playback and move an automatable control in the vst3 editor. watch the movement appear in its automation lane. continuous gestures become editable curves. delayed parameter feedback no longer reverses an active controller movement.

**refresh the plug-in list.** browser scans can queue while another scan is running. rescanning enabled folders removes entries for deleted vst3 bundles. hex can clean up stale entries even when the scanning helper is unavailable.

when saving with playback stopped, allow pending plug-in parameter edits to finish. if hex refuses an edit, check the workspace for the recovery options.

**use auto map with a plug-in.** click a numeric parameter in the vst3 parameter panel, or touch a control in an editor that reports parameter touches to hex. turn a midi cc knob to adjust the focused parameter. see [audio, midi and application settings](#audio-midi-and-application-settings) for controller setup.

## clap and audio units (au) `[early / underdeveloped]`

> [early / underdeveloped] on macos apple silicon, hex can scan installed clap plug-ins and host compatible stereo audio effects. clap instrument hosting remains unavailable.

1. select the destination track and open the plug-ins browser.
2. click **scan clap** to discover installed plug-ins.
3. select a compatible clap effect and press `enter` to insert it.
4. open the effect’s editor to adjust its sound. save the project to keep your changes.

clap effects can share a chain with native and vst3 effects. supported effects run in isolated helper processes.

audio units plug-in hosting is not implemented. hex uses coreaudio and auhal for macos hardware audio i/o.

# microtonal tuning and mts-esp

![the audition panel and eight local preset slots. triangle is selected here. the keyboard hints sit below release.](images/audition.png){width=43%}

start with **triangle** at a low level. use `z` and `x` to change octave and `c` and `v` for velocity. compare the same interval on **saw** to hear how extra harmonics affect it. choose a spare preset slot and **save** before experimenting further. use **enable tuning** for the project and check the broadcast status separately. the [offline demo](#compare-a-scale-against-a-familiar-interval) shows **mts unavailable**.

press **`command+option+t`** to open hex's built-in microtonal tuning editor and live mts-esp master.

- **repeating-scale editor**: drag scale degrees directly along an interactive pitch line, snap degrees to a just-intonation (ji) lattice, inspect harmonic analysis and interval plots, and explore the generative variation palette.
- **built-in auditioning**: audition scales immediately with the integrated tuning synth via qwerty keyboard or hardware midi input before applying them to your tracks.
- **presets**: save and load portable tuning presets alongside your projects.
- **live mts-esp master**: hex broadcasts the active project tuning live as an **mts-esp master**, allowing compatible external microtonal vst3 plug-ins to follow hex's scale in real time alongside tuning-aware native instruments.

the toolbar tuning icon lights up when project tuning is enabled. check it before comparing a passage with and without the project's tuning.

# exporting audio and stems

**send a mix and matching stems.** select the whole song, including enough time for the last delay to decay. export **main mix** first. keep the same start and end, select the tracks you want to send and export **selected stems and shared returns** into a separate folder. check the first downbeat and the last tail in both exports. keep the main mix as a listening reference, especially when it uses a compressor or limiter.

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

under **appearance → track & element colors**, slots 1–8 match the track and scene menus. choose **auto balance** to bring the saturation and brightness of the numbered colors closer together. grays, near-grays and custom clip colors stay unchanged. preview the result, then choose **save theme** to keep it or **cancel theme** to discard your edits.

under **editing → remove silence**, drag **sensitivity** or click the value to enter a threshold in dbfs. raising it from `-60` to `-40` treats more quiet audio as silence. lower it to preserve softer sounds. **min silence** sets how long the audio must stay below the threshold. **lead pad** and **trail pad** keep a margin before and after each sound. changes are saved automatically and apply the next time you run **remove silence**. **reset** restores all four defaults.

right-click audio clips, a track or a time range and choose **preview silence removal…**. the strip shows the current clip with kept regions in colour, gaps in the background colour and new fades shaded at the edges. use the clip arrows to inspect each target. adjust lead and trail padding in 5 ms steps. cut fades start at 5 ms and range from 0 to 100 ms. short regions share the available space between fades. these changes apply only to this edit.

choose **apply** or press **enter** to commit all cuts together. **escape** cancels. if the project or detected ranges change, preview again. the original **remove silence** command still runs immediately with your saved settings and adds no new fades.

- **audio output** — choose the macos output device, preferred sample rate (`44.1`, `48`, `88.2`, `96`, `176.4`, or `192 khz`), and hardware buffer size (`64`, `128`, `256`, `512`, or `1024` frames). for output recovery, open the toolbar's sample-rate or **offline** pill and choose **restart audio engine**.
- **audio input and monitoring** — select an input device or **system default** under **audio input**, refresh the device list if needed, and choose **hardware** or **software** monitoring. finish recording before changing these settings.
- **midi input and mpe** — select a port and channel in settings or from the status-bar midi control. choose **refresh** to rediscover ports or **off** to disconnect. match the mpe zone, member channels, and pitch-bend range to your controller.
- **auto map** — auto map starts on with no target selected. choose a midi input and channel, then click a numeric device control. turn any cc knob to adjust it. click another control to switch. turn off **auto map** in midi input settings to clear the target and stop mapping. for vst3, use the parameter panel or a plug-in editor that reports touches to hex. use the usual automation recording controls to write a lane.
- **knob format** — **knobs · auto** recognizes 1/127 ticks, 2/126 double steps and 65/63 ticks and adjusts from the current parameter value. for position data, the first recognized position sets a starting point for that knob. subsequent turns move the parameter by the change in position. if the first step moves the wrong way or the encoder sends accelerated steps, click the format beside **auto map** to choose an explicit encoding. match the clockwise and counterclockwise values sent by your encoder. to match the hardware position directly, select **absolute · scaled**. the first message moves the parameter to the hardware position. 0 selects the minimum and 127 selects the maximum. for endless travel from the focused value, configure your controller to send relative ticks. click the target again after changing the format. notes, switch pedals (cc 64–69) and channel mode messages do not adjust the parameter. ordinary midi routing remains active.
- **vst3 and recording preferences** — configure **space controls transport in vst3 editors**. restart hex after changing the vst3 editor preference.

**check the audio callback.** under **audio**, compare the measured callback size and period with your preferred buffer size. the readout also identifies the device default when applicable.

**experimental windows audio.** windows builds support recording and optional asio playback and capture. the macos installation instructions and macos-specific plug-in support do not apply to windows.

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
| toggle record | backtick (`` ` ``) |
| toggle metronome | `§` |
| switch workspace (arrangement ↔ console) | `tab` / `shift+tab` |
| toggle computer midi keyboard | `m` |
| toggle browser | `command+option+b` |
| open microtonal tuning / mts-esp editor | `command+option+t` |
| capture midi / capture automation | `command+option+c` / `command+option+a` |
| rolling recorder isolate / keep capture | `command+shift+i` / `command+shift+k` |
| toggle reference track / mix monitoring (a/b) | `shift+r` |
| settings | `command+,` |
| open changelog | `command+shift+l` |
| report issue / request | `command+shift+r` |
| quit hex | `command+q` (also in the piano roll) |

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
| apply, refresh or clear scene focus | `q` |

## tracks, clips, scenes, and markers

| action | shortcut |
| --- | --- |
| add track / add midi track / add midi clip | `t` / `command+shift+t` / `command+shift+m` |
| rename selected clip, track, scene, locator, browser file or project folder | `command+r` |
| isolate selected tracks / toggle additive solo | `s` / `shift+s` |
| clear regular solos / toggle locked solo | `option+s` / `shift+option+s` |
| mute or unmute selected tracks | `\` |
| split at selection edges or cursor / split across touched tracks | `e` / vertical cursor drag with `e` |
| select all clips on the focused arrangement clip's track | `command+a` |
| regroup an edited audio cycle through the original loop end | `shift+g` |
| group clips or extract an audio event / consolidate in arrangement | `g` / `command+g` or `option+g` |
| independent duplicate / linked alias duplicate | `d` / `command+d` |
| make linked alias unique | `shift+i` |
| reverse clips or a time selection | `r` |
| toggle activation for the focused selection / momentary mute brush | `c` or `/` / hold `5` and drag |
| delete selected clips, tracks, or devices | `x` or `backspace` |
| toggle object and time selection / momentary time-selection tool | `y` / hold `2` |
| paste into the time range covered by the arrangement selection, including gaps | `command+y` |
| insert a selected browser sample at the playhead | `return` on the sample row |
| play the arrangement clipboard at the playhead | `command+c` or `command+x`, then tap `v` |
| fill a selected time range with repeats | `command+v` with the range selected |
| copy / cut / paste selection | `command+c` / `command+x` / `command+v` |
| copy / cut / ripple-paste / duplicate / delete song-wide time | `command+shift+c` / `command+shift+x` / `command+shift+v` / `command+shift+d` / `command+shift+backspace` |
| show fade handles / create selection fades or crossfade | hold `f` / `option+f` or `command+option+f` |
| apply default fades to selected unfaded audio clips | `option+f` |
| lock, move, or unlock arrangement play start | `u` |
| unlock arrangement play start from any position | `command+u` |
| set scope and loop / toggle existing transport loop | `w` / `command+l` or `command+w` |
| launch a scene in a loop | hold `w` and click the scene's play button |
| add locator / navigate to previous or next locator | `i` / `command+option+left` or `command+option+right` |
| place, move or remove a review bookmark | tap `l` to place · hold `l`, then drag to move or click to remove |
| toggle mark brush / choose type / erase span | `'` / hold `'` / `option`-drag with brush active |
| delete scene marker only | `option+command+backspace` |

**additional arrangement shortcuts**

| action | shortcut |
| --- | --- |
| remove active track lanes | `option+x` |
| duplicate selected arrangement scenes as one scene | `command+d` with the scene selection focused |
| slide audio or forward midi contents while keeping both clip edges fixed | `command+option`-drag |

**automation and alignment shortcuts**

| action | shortcut |
| --- | --- |
| toggle selected continuous automation nodes between step and curve | `h` with automation nodes selected |
| simplify the selected continuous device automation range | `0` once per pass |
| align a moving arrangement clip or review bookmark with nearby clip edges or locators | hold `shift` while dragging with the grid on |
| move freely while dragging a clip or review bookmark | hold `command` |
| rename the focused arrangement track | `command+r` with no clip selected |

**track setup and loop editing**

| action | shortcut |
| --- | --- |
| duplicate selected track setups without arrangement or console clips | `shift+d` with a track header focused |
| extend an arrangement clip or time selection as a loop | `shift+d` |
| repeat audio or midi from either clip edge | `option`-drag the header edge |
| resize all selected loops by the same amount | `option`-drag a selected header edge |
| switch a regular track’s arm control between recording and sampling | click for recording or `option`-click for sampling |

## bouncing, devices, browser, and midi editor

| action | shortcut |
| --- | --- |
| bounce and deactivate sources / keep originals | `b` / `command+b` |
| mixed-range bounce and deactivate sources / keep originals | `shift+b` / `command+shift+b` |
| drag-drop bounce / merge bounce into destination track | hold `b` / hold `shift+b` while dropping |
| paste arrangement clipboard as bounced audio | `shift+v` |
| previous / next device / select all devices | `left` / `right` / `command+a` |
| bypass selected devices / collapse or expand device | `/` / `-` or `+` |
| toggle device a/b / copy active slot to other slot | `'` / `;` |
| toggle selected eq nodes / adjust bell q in parametric eq | `/` / `command`-drag a bell vertically |
| browser navigate / preview / collapse / random / activate | `up` and `down` / `right` / `left` / `r` / `return` |
| quantize one selected midi clip to the current arranger grid | `option+q` |
| quantize selected midi note starts, or all note starts with an empty selection | `q` |
| midi editor draw mode / select all / octave up or down | `b` / `command+a` / `shift+up` or `shift+down` |
| adjust parametric eq node q / cut slope | wheel over node / `shift`-wheel over cut node |

**sample browser shortcuts**

| action | shortcut |
| --- | --- |
| mark or unmark the focused sample | `c` |
| place the marked sample on the selected arrangement track | `v` |
| raise or lower the selected item's rating | `+` / `-` |

**piano roll shortcuts**

| action | shortcut |
| --- | --- |
| duplicate selected notes or a time range | `d` |

# development maturity, known limitations and roadmap gaps

hex is active alpha software. macos on apple silicon is the primary platform. windows support remains experimental.

| subsystem | current status | concrete gaps and limitations |
| --- | --- | --- |
| **modulation and modulators** | `[early / underdeveloped]` | 17 built-in sources include the beat-synced curve. cross-device mapping and selected mixer destinations are available. audio-input and note-triggered sources remain local. per-note pressure and per-band parametric eq modulation remain limited. see [what works today](#what-works-today). |
| **wavetable** | implemented | the native editor includes two oscillators, a sub, dual filters, envelopes, modulation routing, mono glide and stereo unison. wav import requires a resident project. |
| **multisample ui** | `[early / underdeveloped]` | key and velocity zone editing remains unavailable. |
| **audio and instrument racks** | `[early / underdeveloped]` | general audio and instrument rack editors remain unavailable. use a [container](#blend-a-group-with-a-parallel-effects-chain) to blend a nested effects chain. drum rack and midi rack have their own workflows. external instrument and external audio effect are separate hardware devices. |
| **midi effects browser and ui** | implemented | all nine native midi effects have browser entries, dedicated controls and modulator banks. tracks support multiple midi processing stages. see the [midi effect reference](#hex-midi-effect-reference). |
| **clap and au plug-in hosting** | `[early / underdeveloped]` | macos arm64 supports scanning and inserting compatible clap stereo effects, live editors and project saving. clap instruments and audio units hosting remain unavailable. vst3 hosting is macos arm64 only. |
| **track freeze and flatten** | `[early / underdeveloped]` | engine commands and saved state exist. no menus or shortcuts expose these operations yet. use bounce workflows instead. |
| **comping and take lanes** | partial | [record separate passes](#recording-and-comping-takes) and promote whole clips or selected phrases. finish each recording before a loop wraps. |
| **groove pool and swing** | not implemented | global groove extraction and swing quantization are unavailable. |
| **midi learn and control surface scripts** | not implemented | hardware midi input, recording and mpe work. global midi cc learn and controller scripting remain unavailable. |
| **automation recording** | implemented | record and automation record together with global touch and latch in the transport. see [console automation modes](#console-automation-modes). |
| **video track** | not implemented | no video import or synchronized video playback. |
| **factory preset library** | partial | wavetable includes five original sounds and an init preset. native devices also support user presets and save as default. |
| **export formats** | partial | wav (`16/24/32f`) and flac (`16/24`) are supported. mp3, aac, ogg, aiff and `.mid` export are unavailable. |
| **platforms** | macos arm64, experimental windows | windows builds support recording and optional asio playback and capture. linux and intel macs remain unsupported. |

## additional operational notes

- **streamed media modified during playback** — if a file-backed sample moves or disappears during playback, hex continues with already-verified pages until stop or reopen prompts for relinking. if the file's bytes change on disk, hex refuses playback to protect against corrupted audio.
- **performance claims** — headless measurements on one apple silicon machine cannot guarantee physical device deadlines on your hardware. long 100-track live sessions have not completed soak qualification.
- **native testing** — automated unit and headless checks do not substitute for human interaction, listening and physical hardware testing.

clap remains `[early / underdeveloped]`. see [third-party plug-ins](#third-party-plug-ins-vst3-clap-au) for scanning, inserting and saving compatible effects.

**midi controller support.** [auto map](#control-a-device-with-a-midi-knob) lets a midi cc knob follow the focused native or vst3 parameter. global midi cc learn and control surface scripting remain unavailable.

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

filtered log copies retain errors and the actions leading up to them. when investigating an audio interruption, check for increases in deadline misses or streaming starvation alongside the editor activity recorded at the same time.

**copy a performance report.** open the performance profiler and click **copy report**. paste the report into an issue description alongside the steps that caused the interruption. it includes build information and performance measurements without project or device labels, file paths or raw log lines.

## in-app changelog (`command+shift+l`)

click the changelog icon or press `command+shift+l` to see the installed hex version and its offline release notes. for repository-built test packages, `TESTING.md` lists the human verification checklist for that build.

# what's new in hex

every tagged hex release records its user-visible additions, improvements, and fixes below, newest version first. this chapter is maintained automatically during every `ship` release via `scripts/sync-manual.py`.

## what's new in 0.1.11

### highlights

- scan and insert compatible clap stereo effects from the plug-ins browser on macos apple silicon. adjust them in their own editors and save the changes with your project. clap support remains early.
- select effects, right-click a selected title and choose **group in container**. turn **mix** to blend the nested native, vst3 or clap effects with the original signal.
- enable **open most recent project on startup** in **settings → editing** to return to your last project when you launch hex.
- record mute and device bypass changes in latch, hear them immediately and switch them again during the same pass.

### instruments and effects

- reduce vector processing costs for fm, lfos, sparse harmonic spectra and release tails. adjust envelope attack and peak together during playback.
- improve repeated vector notes and voice counting in long arrangements, duplicated midi loops and trimmed loop boundaries.
- keep sampler voices playing when muting unrelated tracks. mute and unmute dedicated instrument tracks with a short fade.
- keep held vst3 notes playing through compatible time-range deletions and duplication of independent instrument tracks.
- press `command+a` with a device header focused to select all device slots on the track. remove selected midi processors and effects together in one edit.

### automation and mixing

- record latched switches alongside mixer moves, native knobs and filter or eq drags. keep the last switch change even when you stop on the same frame.
- keep pan and mute automation playing while recording volume. preserve held filter and eq moves when turning off automation recording.
- retain curved device, pan and send automation through time selection and section edits. bypass automation switches at the authored beat and stays discrete when cut.
- solo a track through downstream buses without hearing their local clips. soloing a bus keeps its exclusive inputs audible, and solo follows shared instrument outputs.
- preserve volume, pan and send modulation on grouped tracks and return volume and pan modulation during latency compensation.
- keep volume ramps running while adjusting sends and finish live device moves on tracks with mixer automation.

### arrangement and editing

- keep waveforms visible while moving or copying audio events and releasing a split clip trim. trim autoscroll follows the actual audio or midi edge.
- limit linked audio event drags and nudges to the shared start boundary. hold `shift` before dragging event gain for fine adjustment from the start.
- protect audio after an empty `command+d` selection and refuse audio event duplicates that would overwrite their source.
- edit the nearest midi controller point and keep per-note expression intact when a removal click misses the curve.
- reduce clicks when reversing resident audio, trimming streamed audio or changing the playback start during playback and undo.

### browser and playback

- sample auditions start at −12 db. synced previews stay aligned more reliably with high latency and small audio buffers.
- prepare queued console audio ahead of quantized launches and release sounding midi notes more reliably when changing scenes.
- improve seeking in long flac recordings and reject malformed flac frames and invalid aiff sample rates before playback.

### fixes and stability

- keep ordinary undo in place after switching reference tracks. stop monitoring replaced reference media and limit retries after failed loads.
- preserve clip and track selection when track removal is refused. recover live scene deletion after a cancelled seek.
- keep pending automation with its original project during new and open. preserve recording lanes and report refused passes when the project changes.
- improve midi note and sustain release ordering when hardware output queues fill, reducing the risk of stuck notes.
- add playback restart, output continuity, worker timing and audio device interruption details to diagnostics for investigating live edits.

## what's new in 0.1.10

### highlights

- press `shift+d` to extend an arrangement audio or midi clip as a loop. keep holding `shift` and tap `d` to add the original length each time.
- select time inside an existing loop and press `shift+d` to repeat just that passage. the lead-in stays attached and plays once.
- press `d` to duplicate selected piano roll notes or a time range.
- drag a `.hexpreset` file from the browser onto an arrangement track or into a gap to create a new track with the saved device.

### reference player and insight

- switch the spectrum to **harmonics** to compare fundamental and upper harmonic levels, or **sub** to follow their movement across four beats. enable **cmp** for separate mix and reference rows.
- zoom the reference waveform down to individual samples, drag the loop handles to refine boundaries and middle-drag to pan.
- spot unsaved reference loop edits by the rose highlight and `loop *` label. `shift`-click **loop** to store the edit or click a saved slot to recall it.

### instruments and playback

- adjust vector oscillator envelopes while notes sound without restarting the voices.
- move looping midi passages to dyadra more reliably. larger midi loops can use more of the available midi memory budget.
- keep held vst3 notes playing through compatible mixer and solo changes, native device insertions and live control edits. deleting a vst3 track fades it out while unaffected voices continue.
- keep live `v` placements audible when vst3 instruments remain active during playback.

### fixes and stability

- prevent a second piano roll preview when releasing the mouse and improve chord audition when earlier previews have finished.
- fix loop playback limits that counted some note releases twice at the first wrap.
- improve reliability when adjusting reference gain and cues during playback or making successive midi edits.
- allow progressive imports to finish after their original edits leave the undo history. prevent overlapping project replacements from interfering with recovery.

## what's new in 0.1.9

### midi editing and playback

- work with larger midi projects. the note limit for editing and playback now scales with installed memory, from 65,536 to 1,048,576 notes. instrument polyphony remains unchanged.
- preview and apply midi clip variations using the same note limit as the project.
- reduce clicks when editing sounding midi notes during playback. hex smooths the transition when playback must restart at the cursor.

## what's new in 0.1.8

### highlights

- control the focused native or vst3 parameter with a midi cc knob. **auto map** starts enabled with no target selected. click a numeric control to begin, then click another to switch targets.
- record several native and vst3 controls in latch. earlier values stay held as you switch parameters, and you can return to a knob to continue its movement.
- mark a browser sample with `c` and tap `v` repeatedly to play it through the destination track while hex prepares each placement.
- audition long seekable recordings in the browser without loading the entire file into memory.

### midi controllers and automation

- **knobs · auto** follows knob movement from the current parameter value. choose **absolute · scaled** to map hardware positions from 0 to 127 across the full parameter range.
- improve recognition of fast relative turns on the mpk mini 3. hex presets and controller backup and restore tools are included.
- click an eq node’s frequency, gain or q label to focus the value and select its automation lane without changing the sound.
- keep automation recording active when adding or removing devices. held values extend the live trace, and continuous recording boundaries remain editable without extra hold points.
- finish recorded vst3 gestures before pausing playback. repeated mapped knob movements resume the latched gesture.

### arrangement and playback

- tap `v` to paste at the playhead while still holding down the mouse button after selecting a track. cut or copy clips or a time range to use the arrangement clipboard.
- stream long recordings directly through slide edits and event splits, preserving automatic fades and combined gain where applicable.
- stream unmodified loop introductions and repeating cycles directly from disk. introductory waveforms remain visible when zoomed out.
- disabling a long audio loop keeps the silent remainder without allocating audio for the entire tail.
- play adjacent vector notes in transport loops and free voices once their releases finish.

### browser and projects

- browse automatic content tags for samples, presets, devices, plug-ins, projects and folders. **content → sample** filters audio within the selected place or collection.
- keep vst3 scanner reports out of the browser results.
- reuse verified media information when saving successive project versions and reuse audio windows when reopening grouped clips.

### fixes and stability

- prevent stale vst3 parameter pages from appearing after refresh errors and preserve mapped knob movement through control refreshes.
- reduce repeated audio preparation when pasting consolidated sections, inserting devices and editing unchanged warped audio.
- copy a diagnostic report from the performance profiler with **copy report**. audio diagnostics distinguish render cpu time from elapsed time and provide more detail about playback stalls.

## what's new in 0.1.7

### highlights

- play dyadra, a new two-layer instrument with 25 oscillator models, per-layer filters and resonators, expressive voice routing and cross-layer modulation.
- build wavetable sounds with two independent stereo oscillators, a sub, two filters and a modulation matrix. import a wav file or start with one of five original presets.
- chop a loaded sampler loop at its transients, sync its length to beats independently of pitch or explore it with grains and moving waveform playheads.
- turn an arrangement scene into a playable console scene while preserving later entrances, multiple clips and gaps on the original tracks.
- draw a beat-synced modulation curve and map it to a device or mixer control. use the starting duck shape or paint your own rhythm.
- switch between the waveform and reference player beside the live spectrum. isolate and combine listening bands to compare the same frequencies in your mix and reference.

### instruments and effects

- shape a kick with drum bus. tune the low resonance, adjust its decay and control the attack independently of compression and drive.
- link dyadra’s envelopes, process two lfos per layer and route per-note expression or movement from one layer to the other. choose polyphony or mono glide.
- scan and warp independent wavetable banks, route two filters in serial, parallel or split mode and shape the sound with three looping envelopes, two synced lfos and stereo unison.
- edit sampler amplitude, filter and pitch envelopes directly. adjust grain position during playback and watch the active reads on the waveform.
- save a track’s device chain and separate out effects as the default for new tracks. clear the default from the track menu.
- see finer treble detail in eq and the project spectrum. new eq nodes stay under the pointer when soloing a track, and double-click removes a node on release.

### arrangement, editing and mixing

- hold `option` and drag either clip header edge to repeat audio or midi. with several clips selected, resize all their loops together while each keeps its own cycle.
- press `shift+d` on selected track headers to duplicate their setup without clips. use **track → remove empty and muted-only tracks…** to clean up unused tracks in one undoable edit.
- press `command+y` to paste over the full span of an arrangement selection, including gaps. edit clips and time ranges directly on group tracks, including folded subgroups.
- draw or move midi notes beyond clip boundaries. split a midi loop into two independently editable repeating clips. moving notes across the playhead keeps audio running.
- consolidate matching audio and midi repeats into compact looping clips. long waveforms and note overviews remain visible across tempo changes.
- resize grouped audio from several source files. when editable grouping cannot represent a selection, `g` can consolidate it into audio while leaving track effects and routing live.
- arrangement clips observe a minimum length of `1/128` of a whole note. splitting or overwriting removes shorter remnants in the same edit.
- clips fall silent while you drag them and return on drop or cancellation. live trims and loop resizing have smoother transitions.
- launch locators inside scenes from the main lane. queued play triangles pulse, and the scene filter appears below the arrangement ruler.
- assign a reusable colored tag from a track header. choose custom clip colors or restore track color inheritance. appearance settings can balance the numbered palette colors.
- drag the spectrum’s listening filter edges to adjust cutoffs. `command`-click to combine bands, click a modified preset to reset it and use **mono** beside the listening bands.

### recording and playback

- click the track arm control for recording or `option`-click it for output sampling. the same control shows which mode is armed.
- pause playback and let delays and reverbs ring out. click **stop** again or press `escape` again to clear the tails.
- keep sounding notes and latency-compensated audio through live loop toggles. stopping automation recording preserves device timing.
- check the measured callback size and period in audio settings, including the requested buffer size when it differs.
- experimental windows builds support recording and optional asio playback and capture.

### browser and projects

- drag selected browser audio files together into arrangement. the browser icon picker now offers 96 designs, and classified plug-ins use the native instrument and effect icons.
- new project folders and numbered builds include the project tempo by default. turn off **include bpm in project names** in editing settings to omit it.
- project opening shows progress and blocks editor input until loading finishes. missing files no longer prevent opening when the project or recovery journal no longer uses them.
- queue vst3 scans and remove stale entries for deleted bundles when rescanning folders. cleanup can run even when the scanning helper is unavailable.
- import saved track groups with oversized audio using streaming. unsupported aifc preview errors now identify the codec.

### fixes and stability

- reduce playback startup overruns on macos and prevent short streamed starts from dropping out at the next page. cancelling a clip edit keeps its live streamed files available.
- preserve individual fades, silent gaps and timing across long audio loops, including reversed and warped material. repeated midi controller and pitch bend events follow their cycles.
- fix playback dips and lingering notes after loop resizing. preserve queued track audio during edits with main latency compensation.
- improve vst3 editor opening, first-click focus and parameter changes after release. pending edits can finish before saving while stopped, and refused edits have workspace recovery options.
- keep spectrum labels and analysis visible when changing tracks. dropping a browser file onto the reference player stops its preview.
- report recording worker shutdown failures. filtered diagnostic log copies retain errors and preceding actions, and audio deadline misses and streaming starvation are logged alongside editor activity.

## what's new in 0.1.6

### highlights

- press backtick (`` ` ``) to toggle record regardless of editor focus. record stays armed across stop and pause.
- record eq node drags, filter sweeps and vst3 window gestures as editable automation. enable both record and automation record to write during playback.
- select automation nodes and press `h` to switch between step and curve. press `0` to simplify a selected continuous device automation range, one undoable pass at a time.
- choose **file → collect samples** to save a portable numbered build with audio used by clips and hex devices. external originals stay in place.
- tap `l` to place a review bookmark. hold `l` to move or remove bookmarks. their positions now save with the project.

### recording and automation

- watch continuous white traces appear while recording automation, including each changed axis of eq and filter gestures. recorded curves use fewer editable points.
- enter an exact value for one or more selected automation nodes from the status bar.
- preview device automation while dragging during playback. the preview stays visible through release, and native effect curve edits transition more smoothly.
- toggle record or automation record without interrupting sounding playback. a failed audio take now switches record off instead of repeatedly retrying.
- the project-wide cutoff for native automation targets has been removed. compatible saved sampler settings also support automation preparation.

### arrangement, editing and mixing

- clip moves and review bookmark drags snap to the grid. hold `shift` to align with nearby clip edges or locators, or `command` to move freely.
- press `command+r` with no clip selected to rename the focused arrangement track. selected tracks have brighter headers and dimmer lanes, and muted midi notes appear in dim gray.
- see arrangement time duplicates immediately after pressing `d`. musical duplicates stay on the beat, and long repeats draw through the final cycle.
- looped audio and midi editors fit one source cycle. hex remembers the pattern or piano roll view per midi clip and pattern trig counts per clip and pad.
- moving play start preserves audio events. switching automation view keeps the arrangement centered, and placing a cursor leaves the device panel open.
- merged range bounces retain external sidechain processing without mixing the external key signal into the rendered audio.
- drag browser audio directly onto the reference player. main insight stays live while switching tracks or dragging and releasing arrangement time selections.

### instruments and effects

- insert devices without the former project-wide processor count limit.
- adjust utility width more smoothly during playback. eq uses less processing for idle and automated controls, and sampler reuses steady modulation values.
- drum rack uses pad pitch when determining one-shot sampler release length.
- vst3 editor gestures retain control during playback, with improved handling of delayed parameter feedback and live mixer edits.
- the toolbar tuning icon lights up when project tuning is enabled.

### fixes and stability

- preserve the attack of sounds placed with `v` during playback. repeated placements reuse marked browser audio, and live arrangement clip drops sound smoother.
- keep held midi notes audible across scene jumps with note chase on. deleting muted midi clips preserves shared sounding voices.
- restore playback with `space` after certain paused playback failures. improve recovery after repeated stops with vst3 devices.
- fix project opening failures involving paused instruments and midi processor memory. improve clip duplication when existing notes use all available live voices.
- saving an untitled project during close or quit now completes the requested close or quit after a successful save.
- click the audio miss badge to open a copyable report of recent callback deadline misses. streaming failures before a main device insertion now report more precise errors.

## what's new in 0.1.5

### highlights

- map eligible modulators to other devices and mixer controls, including track volume, pan and sends, return volume and pan, and main volume.
- find all nine native midi effects in the browser, edit them with dedicated controls and chain multiple processors on a track.
- mark a browser sample with `c`, then tap `v` to place it during playback, even after switching tracks.
- save numbered project builds automatically. hex reuses the latest build for one hour from its first save, then creates the next numbered build on the following save.
- browse saved projects and drag tracks or groups into arrangement with their clips, devices and automation. undo removes the import in one step.

### instruments and effects

- open modulator banks on subtractive, wavetable, multisample, drum rack, vst3 instruments and native midi effects. installed modulation presets appear in the source menu.
- use the compressor's hold and range controls to shape ducking. inspect detector timing and peak gain reduction on the activity graph, and open sidechain and advanced controls independently.
- compatible installed devices share native editing panels, sampler waveform gestures, eq graphs, filter spectra and dynamics meters. drum rack pads can host compatible installed instruments and effects.
- approved packages can supply drum rack and midi rack templates and external hardware profiles.

### arrangement, editing and mixing

- select an edited audio cycle on one arrangement lane and press `shift+g` to repeat its cuts and gaps through the original loop end.
- hold `command+option` and drag an audio or forward midi clip to slide its contents while keeping both edges fixed.
- edit pitch and warp on individual audio events. audition replacement samples in the browser and double-click to keep one, or press `escape` to restore the original.
- hear clip pitch and clip or event fades while dragging during playback. audio clip automation now overlays the waveform.
- normalize individual clips or events with an undoable gain change. browser normalization separately asks for confirmation before permanently replacing the sample file on disk.
- press `command+d` with arrangement scenes selected to duplicate the passage as one scene. use `option+x` to remove active track lanes and `command+u` to release the play-start lock from anywhere in arrangement.
- switch between global touch and latch in the transport. enable both record and automation record to write without arming tracks.

### browser and projects

- choose a projects folder in editing settings. double-click a project folder to open its highest numbered build, or expand it to browse earlier builds and their tracks.
- assign color-coded stages to one or more project folders. recent projects keeps the highest numbered build in your history for each project.
- rate browser items with `+` and `-`, revisit loved samples and restore items from virtual trash without deleting files. hex also keeps sample audition history.
- rename browser files and closed project folders with `command+r`. reveal browser files, folders, audio clips and events in finder.

### fixes and stability

- preserve existing mixer automation outside a recorded punch and retain the latest device automation across loop wraps. mute and device bypass follow the scheduled loop position.
- keep looping clips editable across silent repeat gaps. prevent hidden fades from returning after reversed clip splits and keep waveforms anchored during lower fade trims.
- keep audio and midi grids fixed when moving play start. arrangement time edits and scene duplication retain musical boundaries more accurately.
- restore undo and redo after eq node drags and restore live vst3 editor values when undoing host parameter changes.
- preserve compressor sidechain routing when copying settings. keep the activity graph scrolling during edits and the last device and append button reachable in long chains.
- keep local samples linked across saved versions when renaming a project folder in hex. verified wav analysis is retained more effectively when reopening projects under cache pressure.
- keep play cancellable while the editor catches up with audio changes. improve live device edit recovery and support 256-frame vst3 processing with smaller device buffers.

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
- tap `l` to place a review bookmark at the play point. click to jump to it. hold `l` briefly, then drag to move it or click to remove it. use `w` to loop the selection and hold `w` while clicking a section's play button to loop that section.
- press `shift+v` to paste the arrangement clipboard as bounced audio. hold `shift+b` while dragging clips or a time range to merge the bounce into the destination track, including its source track.
- use `fx` to bypass processing on a track or on main while keeping instruments audible. use `mono` beside the spectrum filters to sum the mix or reference to mono. both controls save with the project.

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

- **track → remove empty and muted-only tracks…** checks every regular track in arrangement and session, including hidden tracks. the confirmation counts tracks with no clips or only deactivated clips. mixer mute alone does not qualify. groups, returns, main, and retained source paths needed by surviving tracks stay in place. devices and automation on removed tracks go with them. undo once to restore them all.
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
