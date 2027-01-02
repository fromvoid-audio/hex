# first steps

## install hex

download the `.dmg` from the [latest release](https://github.com/fromvoid-audio/hex/releases/latest), open it and drag hex into applications. the release runs on apple silicon macs. windows builds are experimental and you [build them yourself](https://github.com/fromvoid-audio/hex/blob/main/docs/build.md).

hex is alpha software. start with a new project, or work on a copy of a song you want to keep.

shortcuts in this manual use mac names. on windows and linux, read `command` as `ctrl` and `option` as `alt`.

## set up audio and midi

1. choose **hex → settings…** or press `command+,`.
2. under **audio**, choose an output device, sample rate and buffer size. a smaller buffer responds faster and needs more processing.
3. choose an audio input if you want to record.
4. under **midi & plug-ins**, leave **all ports** selected to play from any connected midi keyboard, or choose a specific port and channel. you can connect a keyboard while hex is open.

## make a first loop

1. press `command+n` for a new project.
2. drag a `.wav` file from the browser or finder onto the arrangement.
3. click the clip's header and press `w` to loop it.
4. press `space` to play and stop.
5. press `command+s` to save.

# the hex window

![the arrangement with the browser, the insight view and the device chain.](images/window.png)

- **toolbar**: transport, tempo, launch and input quantization, automation and the switch between arrangement and console.
- **insight view**: a live waveform, stereo meters and a spectrum across the top. see [the insight view](#the-insight-view).
- **browser**: sounds, devices, plug-ins and projects on the left. press `command+option+b` to show or hide it.
- **arrangement or console**: the main area. press `tab` to switch.
- **detail strip**: the selected track's devices, or the selected clip's editor, along the bottom.
- **status bar**: messages, exact values and the midi input.

the arrangement and the console show the same tracks and the same mixer. switching between them never interrupts the sound.

## the command palette

press `command+shift+p` or `command+/` to open a searchable list of commands with their shortcuts. use the arrow keys and `enter` to run one.

## finding things in a project

press `command+shift+f` and type part of a track, clip, scene, sample, device or parameter name. press `enter` to jump to the match.

## undo

`command+z` undoes an edit and `command+shift+z` redoes it. press `command+option+z` for the undo history, where you can step to any earlier edit.

# projects and files

## saving

`command+s` saves and `command+shift+s` saves under a new name. the first save creates a folder named after the song and its tempo, such as `song_138`, with a numbered build inside it. hex updates that build for one hour. the next save after that starts a new build, so earlier versions stay on disk.

turn off **include bpm in project names** in **settings → editing** to leave the tempo out of new names.

## opening

`command+o` opens a project. **file → recent projects** lists the ones you used last. turn on **open most recent project on startup** in **settings → editing** to continue where you left off.

set a **projects folder** in the same place to see your songs under **library → projects** in the browser. right-click a project folder there to give it a stage, such as **idea**, **mixing** or **complete**.

select a project folder to hear its latest **main mix** export without opening the song. press play in the browser, click the waveform to start partway through, or turn on automatic audition to listen as you move between folders.

double-click a folder in **projects** to open its highest numbered build. if a project folder has only one `.hex` file, it also opens without a build number. if there are several unnumbered files and no builds, the folder expands so you can choose one.

### older projects

if a song uses multisample, subtractive, fm4, sine or channel eq, hex opens it without those devices and lists the affected tracks. those parts can sound different or fall silent. presets containing a removed device cannot be loaded.

to keep the original sound, bounce those parts to audio in the version of hex that created the project. opening a project leaves the file untouched. if hex asks before overwriting, choose **save as** (`command+shift+s`) and give the copy a new name.

eq8 opens as [eq](#eq) with its bands, automation and modulation. listen back to moving shelves and modulated filter types, which can sound different.

## templates

choose **file → save as default template** to start new projects from the current one, including its console scenes. **reset default template** goes back to a blank start with five empty console scenes.

## collecting samples

**file → collect samples** saves a new build with every sample used by clips and hex devices copied into the project's `samples` folder. do this before you move a project to another computer. plug-ins keep their own libraries.

## missing files

if audio has moved since the last save, hex opens the **missing files** panel.

- **locate…** points to one file. others from the same folder follow.
- **locate project folder…** matches everything below a folder you moved.
- **search folders…** looks through folders you choose, and can recognize a renamed copy.
- **open with missing offline** opens the project with the missing sounds silent, so you can relink them later.

hex never moves, renames or deletes your files while relinking.

## recovery

after a crash, open the **file** menu and choose the command that fits:

- **recover latest untitled project…** for a song you never named.
- **recover saved project edits…** for changes made since your last save.
- **recover previous save…** for the save before that.
- **recover kept session…** for a session you chose to keep.

save the result under a new name.

# the browser

![the browser with its places and results.](images/browser.png){.half}

press `command+f` to search. pick a category such as **samples**, **devices** or **vst3** to narrow the results, or a folder under **places**.

## samples

- move through results with `up` and `down`. `right` plays a sample and `left` closes a folder.
- drag a sample onto a track, or press `return` during playback to place it at the playhead on the selected track.
- press `c` to mark a sample, then tap `v` to place it repeatedly on the selected track.
- press `r` to pick a random sample from the visible results. `command+option+r` includes collapsed subfolders and respects the current filters.
- turn on **s** in the preview bar to hear loops in time with the song. this needs a tempo in the filename, such as `drums_124bpm.wav`.
- to try other sounds while the song plays, click **r** on an audio clip or **replace** on a [sampler](#sampler). step through samples with `up` and `down`. `enter` keeps the choice and `escape` restores the original.

- click **show selected sample** to find the current sound in the browser. hex opens the folders leading to the file without restarting the preview.

## save clips and tracks

drag a clip or a track header to a folder under **places**, or drop it on **devices** to keep it in hex’s library (`~/Documents/hex/library`). an editable `.hexclip` keeps the notes or audio, loop settings and device chain. a `.hextrack` keeps the whole track, including its arrangement and console clips. hold `option` while dropping an arrangement audio clip into a folder to bounce a wav instead.

with auto-audition on, click a saved item to hear up to four seconds of its sound. drag it to the gap between tracks or below the last track to make a new track. drop it on an empty track to restore its devices, or on a track already in use to keep that track’s sound and add the clips. as you drag a saved clip over the arrangement, its waveform or notes show where it will start and end. move across the grid or between tracks to adjust the placement before you let go. a whole track keeps its original timing.

each new `.hexclip` includes its original samples and preview. move or share the file on its own. when you drop it into a project, hex keeps a copy of the samples for that project. older clips and `.hextrack` files still use the shared **samples** folder beside them. keep that folder with those files. to pack an older clip, drag it into the arrangement with its samples available and save a new clip.

## places, collections and tags

- drag files or folders onto a folder to move them on the same volume. hex keeps their names and never replaces an existing item. moving an older clip or a saved track copies its samples and leaves shared samples in place.
- right-click a folder and choose **new folder** to create a subfolder. right-click a file or folder to **rename** it or **move to trash**.
- choose **duplicate** (`command+d`) to make a copy alongside the original. to copy elsewhere, choose **copy** (`command+c`), select a destination folder and choose **paste** (`command+v`). the browser has its own clipboard and gives copies unused names. copy a whole project folder to include its samples.
- drag a folder onto **places** to keep it at hand.
- drag samples, devices or plug-ins onto a **collection** to gather favorites. hover over the heading to rename or recolor collections.
- rate an item with `+` and `-`. **loved** shows the best rated ones. **trash** hides an item without deleting the file.
- open the tag editor to tag an item. choose tags at the top of the browser to filter by them. expand **audio & sort** to filter by format, length or sample rate.

> **normalize** in a sample's context menu rewrites the original file and cannot be undone. to keep the original, normalize the clip or event instead.

## packages

drop a signed `.hexdevice` package onto the arrangement to install an extra device. check the publisher before you approve it. installed devices appear in the browser next to the native ones.

# tracks

a hex track holds audio clips and midi clips side by side. there are no separate audio and midi tracks. each track has one chain of devices and one mixer strip.

## adding and arranging tracks

- press `t` or `command+shift+t` to add a track below the selected one.
- drag a track's name to move it. drop it on a group to put it inside.
- press `command+r` to rename a track.
- select track headers in the arrangement or console to copy, cut and paste whole tracks with `command+c`, `command+x` and `command+v`.
- `d` or `command+d` duplicates the selected tracks. `shift+d` copies their setup without clips.
- `x` or `backspace` deletes the selected tracks.
- right-click a header and choose **save as default track** to give new tracks the same devices.
- **track → remove empty and muted-only tracks…** clears out unused tracks.

click the small triangle on a track's name to give it a colored tag.

## track height

drag the bottom edge of a header to resize a track. hold `option` to resize all of them. `command+h` switches a compact overview on and off, and `h` resets the heights.

## mute and solo

- `\` mutes the selected tracks.
- `s` solos the selected tracks and releases other solos. `shift+s` adds to the current solos.
- click the thin strip on the left of **s** to lock or unlock solo in arrangement or console. `option`-click anywhere on **s** does the same.
- the selection stays available from other panels and the separate terrain and spectrogram windows. it also works while the computer keyboard plays notes. typing, snapping an automation point and blocking dialogs take priority over solo.
- `shift+option+s` locks a solo so it stays on, and `option+s` clears the regular ones.

if a track makes no sound, right-click its header and choose **why is this track silent?** to list the likely causes.

## groups

select several tracks and press `g` to group them. a group has its own devices, fader and sends. click the bar on a group's lane to select its contents, or drag below the bar to select a time range across all its tracks.

put an instrument on a group and every midi track inside plays it, so several tracks can share one sound:

- drop the instrument on the group's header, or select the group and add it in the device panel.
- write or record notes on the tracks inside. mute and solo still work on each track.
- a track inside with its own instrument keeps it. a track with only audio clips stays an audio track.
- the notes meet in one instrument, so the group's fader, effects and sends shape them. the faders of the tracks inside only change their own audio.
- in a group within a group, tracks play the nearest instrument above them.
- select a track inside to see which group it plays. click that label to open the group's devices.
- bouncing a track inside prints its notes through the group's instrument. the group's effects stay live.
- older projects in which several tracks shared one instrument open with that instrument on a group and those tracks inside. the file itself changes only when you save.
- each track inside can automate the group's devices. see [automation inside a group](#automation-inside-a-group).

drop a browser sample or saved track onto a group's arrangement lane to create a track inside the group. hex unfolds the group to show the new track. dropping a sample on the group header instead loads it into a sampler on the group.

## return tracks

right-click a track header and choose **insert return track** to add a shared effect. each track gets a send knob for every return. see [mixing and routing](#mixing-and-routing).

## track focal points

![focal points on a percussion track.](images/events.png)

focal points mark which track matters at a given moment. press `'` to switch the brush on and drag across a track. hold `'` to choose another type of mark. the red **mute** mark silences the span it covers. the others only show on screen.

# arrangement view

![the arrangement, with scenes along the bottom.](images/structure.png)

tracks run from top to bottom and time runs from left to right.

## playback

- `space` plays from the edit cursor or the start of the selection. press it again to pause. when a clip editor has focus, its cursor sets the start.
- `shift+space` locks the current start and plays from it, even during playback. move the cursor and press `shift+space` again to move the lock.
- `option`-click or `option`-drag in the ruler to set the lock without starting playback. drag the locked marker to move it.
- `u` or `command+u` releases the lock. use `command+u` while the computer midi keyboard is on.
- `escape` stops. press it twice to cut off effect tails and return to the beginning.

right-click the play button for **note chase**, which plays notes that began before the start position, and **play with history**, which prepares effects from the music before the cursor.

### the scope bar

press `w` to loop the selection. double-click the scope bar or press `command+l` to switch an existing loop on or off. `[` and `]` set its start and end. you can switch looping on or off while recording.

click the scope bar to select it and place the cursor at its start. `left` and `right` move it to the previous or next grid line. `up` moves it forward by its full length and `down` moves it back. press `escape` or click elsewhere to deselect.

right-click the bar and choose **follow scope bar**. a play arrow marks its start. playback begins at the cursor if it is inside the bar, or at the start of the bar otherwise. a locked start always takes priority. with loop off, playback continues past the end.

move the bar during playback to restart at its new start when you release it. if looping is on and the playhead stays inside the moved bar, playback continues to the new end before wrapping. choose **follow scope bar** again to return to the usual play start.

### metronome

click the metronome or press `command+k` to switch it on or off. right-click it to adjust **volume** or choose a sound. hex recalls the metronome settings with each saved project.

- **wood** and **click** mark each beat.
- **kick + hat** plays a kick on the beat and a hat halfway to the next beat.
- **low + high** uses the same timing with a lower knock and a higher tick.

volume ranges from 0% to 400%. 100% is the original level. the metronome stays full range when you listen to selected frequency bands in insight. while it plays, hex limits the combined listening mix to −1 dbfs. the metronome and this ceiling stay out of exports.

### metronome patterns

right-click the metronome and choose **pattern…**. choose 1–4 bars and 1–16 steps. the steps divide the whole pattern evenly, so 16 steps across two bars gives eight steps per bar.

click a cell in the **low** or **high** row to add or remove a hit. use both rows on one step to hear both sounds, or leave both empty for a rest. **clear** empties both rows.

choose **save as…**, type a name and press `return`. use a different name for each variation. saved patterns are available across projects on this computer.

choose a name from **pattern** to recall its rows, bars and steps. **working pattern** restores the grid you were editing. choose **use pattern** or press `return` to apply the grid. **cancel** or `escape` leaves the active rhythm alone.

### using a scene as the metronome

right-click a scene header in arrangement or console and choose **set scene as metronome**. hex captures one pass of the arrangement range or just the cells in that console row. it selects **custom** without starting playback, switching on the metronome or adding a track.

save the project to keep the capture, its name and its timing. right-click the metronome and choose **custom** to return to it after using another sound. the capture follows the song's beat grid, changing speed and pitch with the tempo. editing the source leaves it alone. capture the scene again to refresh it.

scenes can include audio streamed from disk. plug-ins must support offline rendering. a capture holds up to 4,194,304 stereo frames, about 87 seconds at 48 khz. if the scene is silent or cannot be rendered, the previous metronome stays selected.

## selecting and moving clips

- click a clip's header to select it. drag the header to move it.
- `shift`- or `command`-click another header to select both clips and everything between them, across tracks too. a selection never skips a clip, so you can duplicate, move or delete it as if it were one clip. `command`-click a clip at either end to leave it out.
- hold `option` and drag a single clip into a gap between tracks or below the last track to move it onto a new track with the same device chain. the original track keeps its devices. dropping on an existing track with `option` makes a copy of the clip.
- drag just inside either end of a clip header to trim that clip, even when both touching clips are selected. hold `option` on an edge to loop or `shift` to stretch.
- hold `command` while dragging to ignore the grid, or `shift` to line up with nearby clips and locators.
- when you move a clip freely, a coloured bar shows how early or late its start is. it fades from the nearest grid line towards the clip, from green for slightly off to red for almost halfway. with several clips selected, watch the one you grabbed.
- hold `command+option` and drag to slide the contents without moving the clip.
- `d` or `option`-drag on an existing track makes an independent copy. `command+d` or `option+shift`-drag creates a [clip instance](#clip-instances). drop it next to the original or leave a gap.
- `shift+d` turns on **loop** and adds one repeat to each selected clip under the same header. each press adds one cycle, even if you release `shift` between presses. if the clips would collide, the whole edit stops. with time selected, `shift+d` loops that range.
- `r` reverses, `c` or `/` switches a clip off and on, and `x` deletes it.
- `g` groups clips into one. `command+g` or `option+g` renders them into one plain clip.

right-click a clip and choose **clip color**. the clips change color as you drag in the picker. click outside to keep the color, or press `escape` to cancel. choose **use track color** to follow the track again.

to color several clips at once, drag a time selection across the tracks and right-click a clip in it. the color applies to every clip that overlaps the selection, including clips that cross either edge. undo once to restore all their previous colors.

### splitting clips

tap `e` to split at the cursor. hold `e` and click to cut clips along the line under the pointer. hold `command` to ignore the grid. release `e` to finish.

new arrangement clips and cut pieces must be at least a 1/128 note long. hex removes shorter pieces when you split clips, mute a time selection or unmute it. if every piece would be too short, the original stays whole. imports, recordings and copies keep their original length.

when dragging a clip to another track, move close to its original start to snap back to that time, even if the clip started off the grid. hold `command` to place it freely.

## time selections

drag below the clip headers to select time on a track. hold `2` to start anywhere, even over a header. `y` switches between a time selection and the clips it covers.

- drag across either beat ruler, above the tracks or below **main**, to select time on every track, including hidden tracks.
- drag below the scene headers on **main** to select scene time alone. hold `shift` to extend the selection.
- click either ruler to place the cursor without moving playback. drag the row of seconds at the top to scrub.
- double-click a ruler to play from that point. while playing, a triangle pulses at the destination until the next global launch quantization boundary. stop cancels the jump. playback starts immediately when stopped or when quantization is **none**.

press `d` or `command+d` to duplicate a time selection on the selected tracks. the selection moves to the copy. undo returns it to the original range and redo moves it to the copy again.

`command+shift` with `c`, `x`, `v`, `d` or `backspace` copies, cuts, inserts, duplicates or deletes time across the whole song. `command+i` inserts silence as long as the selection.

## pasting

- `command+v` pastes at the cursor. with a time range selected, it repeats the copy until the range is full.
- tap `v` during playback to paste at the position you hear. **in** on the toolbar sets how the placement snaps.
- `command+y` starts the copy again at the left edge of each selected clip and fills just that clip. gaps and unselected clips stay in place. to fill across gaps, select time first with `y`, then press `command+y`.
- `shift+v` pastes as audio.

## brushes

- hold `3` and drag to draw a straight gain ramp, or `4` to draw freehand. on midi clips the brush changes velocity.
- hold `5` and drag to mute or unmute a span.

## fades

new clip and event fades start with an s-curve, including automatic fades at cuts. double-click the diamond to make a fade straight.

hold `f` to show fade handles on audio clips. drag a corner for the length and the diamond for the curve.

- select time over a clip edge and press `option+f` to fit a fade to the range. select across a join for a crossfade.
- with clips or events selected and no time range, `option+f` adds short default fades and keeps existing fades.
- `command+option+f` fits fades only when a time range is selected.

when a split or overlap cuts through a fade, the remaining part keeps its shape.

## zoom and grid

turn on **follow playhead** beside the meter in the arrangement ruler to scroll with playback at the current zoom. the playhead moves to the center, then the tracks scroll beneath it. turn it off to keep the view where it is.

- `z` fits the selection. when you select time in an automation lane, `z` fits just that range, even if it contains no points. press `z` again to go back.
- `command+=` and `command+-` zoom. `command+0` shows the whole song.
- hold `shift+z` for a temporary close-up at the pointer.
- `option+left` and `option+right` scroll.
- `command+option+=` and `command+option+-` change waveform height. `command+option+0` resets it.
- `+` makes the grid coarser and `-` makes it finer. `command+4` switches snapping on and off.

the grid and rulers distinguish bars, beats and subdivisions. the adaptive grid follows the meter as you zoom out, including in 3/4, 6/8 and 7/8.

## locators and bookmarks

press `i` to add a locator at the cursor. double-click its triangle to play from there. `command+option+left` and `command+option+right` step between locators. right-click one to attach a note.

tap `l` to drop a bookmark at the playhead while you listen. hold `l`, then click a bookmark to remove it or drag to move it.

# scenes

a scene is a named section of the song, such as a verse. scenes sit in the lane beside **main** at the bottom of the arrangement. a new project makes the first one for you when you add a clip.

## working with scenes

- click in the scene lane and press `e` to split a scene. `command+r` renames it.
- select time below the scene headers on **main** and press `g` to create a scene in a gap or merge two or more scenes. the clips stay in place.
- press `command+d` on that selection to repeat its scenes right after it, or `delete` to remove them. the clips, automation and tempo inside come along, and later music moves to fit. each copied scene and clip stays separate.
- `command+x`, `command+c`, `command+v` and `e` to split at the edges change only the scenes. so does dragging the top edge of the selection to move the scenes, with `option` to copy them. the music stays in place.
- drag a scene's header to move the section with its clips, automation and tempo.
- hold `option` while dragging to copy it. drop it on another scene to replace that one.
- hold `command+option` while dragging to move only the marker. `command+option+backspace` removes the marker and keeps the music.
- `command+d` duplicates the selected scenes together.
- click a scene's play triangle to start there. during playback it waits for the launch quantization set in the toolbar. hold `w` and click to loop the scene.

## scene focus

press `q` to show only the tracks used in the selected scenes. press it again to bring the others back.

## alternatives

right-click a scene and choose **store alternative** to keep a version of a section. change the arrangement, then choose **swap with alt 1** to trade places. each scene holds up to eight alternatives.

## checking a transition

stop playback, right-click a scene and choose **audition transition to next scene**. hex repeats the second before and after the join while you edit it. press `escape` to finish.

# console view

![the console, with clip cells above the mixer.](images/cells.png)

press `tab` to open the console. each column is a track and each row is a scene. new projects start with five empty scenes.

click a track header to highlight the whole column. dark lines separate the columns from the headers through the mixer. a band above the track headers shows which tracks belong to a group. click the round button at the right of the group header to hide or show its members.

stripes in a group cell show up to three clip colors from that scene. fold the group to widen the stripes beside the launch button. right-click the group cell to recolor all its clips in that scene, including clips in nested groups. choose **use track color** to restore each track’s color. undo reverses the whole change in one step.

## editing console clips

- double-click an empty cell to create a looping midi clip, or drop in a sample to play it once. right-click a clip and choose **loop** to change this.
- drag from an empty cell to select a rectangle. hold `command` to begin on a clip. `shift`-click extends the selection. `command`-click adds or removes individual cells.
- `d` copies the selection to the next rows with room for it, adding scenes if needed. `command+d` creates instances. `delete` clears the selected cells.
- drag a selected clip to move the selection together. hold `option` over empty cells to copy. if a destination is occupied, the selection stays in place.
- drop on the line between columns to create tracks. hold `option` at the line to move the clips with copies of their device chains. hold near an edge to scroll.
- open a clip to use the same editor as in the arrangement. for an audio sample, `option`-drag a source boundary to adjust it by one frame.

## launching and stopping

select a clip or scene name and press `return` to launch it. launches and stops follow the launch quantization in the toolbar. a waiting clip counts down the beats. a playing clip shows its position and completed repeats.

- each track plays one clip at a time. click **■** in an empty cell or above the mixer to stop that track. the row above the mixer also shows the playing clip's length and progress when the window has room.
- click **▶** in a group's column or press `return` on its group cell to launch the row only inside that group, including nested groups. a stop cell stops its track. tracks without a cell play on.
- click **↩** on an arrangement track header to return just that track to the arrangement. **↩** in the console toolbar returns every track.
- click **+▶** to save the playing clips as a new scene with independent copies. stopped tracks stop when you launch it. tracks playing the arrangement continue to do so.
- drag a scene's name to move the row, or press `command+option+up` or `command+option+down`.

## recording into a cell

arm a track to turn **■** in its empty cells into **●**. click **●** to start a take. the clip editor opens and shows your notes or waveform as you record. held notes grow until you release them. click **●** again to finish and loop the new clip from its beginning. click **■** above the mixer to finish without launching it.

select an empty cell on an armed track and press `shift`-`return` to record. press it again during the take to queue playback. `option`-`shift`-`return` cancels a waiting start or withdraws a queued finish on that track. `option`-`return` stops the selected track. these shortcuts and mapped pads leave text entry alone.

the cell shows **setup** while the input opens, **in** for a count or queued start, and **rec** once recording begins. the notes or waveform show what has arrived. **queued** changes to **end** with the time left once the audio clock confirms the line. keep playing until then. **▶ saving** means the loop is playing while hex stores it. the line below shows its position. **saved** confirms the clip has taken over playback. if **check** appears, read the status message before trying again. a saved clip can be launched again after restoring the output.

the start and finish follow the launch quantization in the toolbar. if an input is still getting ready at the line, recording waits for the next one. choose **none** for an immediate start or finish. a grid-aligned audio loop stays in time with the set and keeps the original recording. audio uses the track’s chosen input from another track or an audio interface. the arrangement loop does not end a cell recording.

## recording a scene

arm two or more tracks and choose a row with an empty cell on each one. click **●** beside the scene launch button. hex waits for every input and starts the tracks on the same line. click the row’s **■** to finish together and play the loops. one undo removes the recorded pass.

a scene can record one instrument, one audio track routed from the mix and up to four stereo pairs from the selected interface. interface tracks take channels 1–2, 3–4, 5–6 and 7–8 in project order, regardless of which track you armed first. check the channel count and sample rate before starting. if you hear the input through your interface, turn off software monitoring on that track.

## following clips and scenes

- right-click a clip and choose **follow with…** to pick the next clip on its track. open the menu again to set the number of passes. the clip shows ↓ and the pass count. launching or stopping something on that track cancels the wait.
- choose **random clip from the pool** on several clips of one track to form a pool. **another random clip from the pool** avoids consecutive repeats. pool clips show ? after the pass count. muted clips are left out.
- right-click a scene and choose **next scene after 4 bars** or another length to launch the next row automatically. launching something else, stopping or turning off the rule cancels it. a changed length takes effect on the next launch.
- choose **lead in with…** on a scene and pick a non-looping clip on a track where the scene has no cell. launch the scene during playback to hear that clip finish as the scene begins. both wait for a later launch point if necessary. canceling the scene cancels its lead-in. starting from stop or following another scene skips the lead-in.

## recalling controls with a scene

right-click an effect control and choose **recall with scene…**, or right-click a console track and choose **recall mix with scene…**. the scene stores the current values. right-click the scene and choose **recalled values…** to inspect, update or remove them.

values apply when the scene starts and take priority over automation. set a transition of 1–64 bars to move continuous controls gradually. a line under the scene shows progress. switches, mutes and choices change immediately.

move a control yourself to take it back until the next launch. launching another scene or clicking **↩** releases the recalled controls. stopping or jumping finishes a transition. a scene holds up to 32 mixer and native effect values.

## recording a jam

click **●** in the console toolbar to record launches, stops and control moves into the arrangement. click **●** again or stop playback to finish. click **×** to discard the jam.

if the jam would replace arrangement clips, check the count and choose **✓** to write it or **×** to discard it. stopped tracks clear the recorded span. tracks playing the arrangement stay unchanged. one undo restores the previous arrangement.

recorded controls hold each value until the next move or the end of the jam. if a control is no longer available, hex offers to write just the launches. with **automation record** on, moves become separate [automation](#automation) edits.

## between console and arrangement

press `tab` to find the selected track in the other view. with several tracks selected, the last one you focused comes into view.

- drag an arrangement clip, press `tab` and drop it into an empty console cell to copy it.
- drag one or more console clips, press `tab` and drop them on arrangement lanes to copy them. clips from successive scenes follow one another in time. the preview shows where they will land.
- drop between arrangement tracks to create new tracks, or on a group lane to create tracks inside it. hold `option` at a gap to move the clips out of the console with copies of their device chains.
- audio keeps its events, warp settings, gain and fades. reversed midi keeps its editable notes and repeats the whole reversed section when looping.
- drag a console scene and press `tab` to place it in the arrangement. to go the other way, hold `shift+option` when you start dragging an arrangement scene. you can also right-click it and choose **add to console**. hold `command` while choosing it to create instances.

## the mixer strip

each strip lists the track's devices, sends, pan, fader and peak level. click a device to show its controls. drag devices to reorder them or move them to another track. click the peak level to reset it.

# audio clips

drag an audio file from outside hex over the arrangement to see its waveform under the filename before you drop it. move the preview to line up a transient with the grid. the name appears first while hex reads the sample. if an overview is unavailable, you can still place the clip by its outline.

![the audio clip editor.](images/audio.png)

select an audio clip to open the clip editor. **events** shows the pieces inside the clip and **source** shows the original file.

in the arrangement, one continuous header ties the individual audio events together. double-click that header to edit events in place. the clip header dims and each event gets its own header. drag an event header to move it or drag its edges to trim. click the waveform and press `e` to split an event, or drag across the waveform to select time. edits follow the same event across repeats and instances.

double-click the clip header again or click elsewhere in the arrangement to return to whole-clip editing. in automation view, the area below the clip header stays available for automation.

drag the divider beside the inspector to make more room for controls or for the timeline. the width carries over when you switch between audio and midi. press `escape` during a drag to restore the previous width.

- the loop brace sets the repeating part, and the play start marker sets the first sound you hear.
- in **events**, click the ruler to place the cursor. right-click the ruler and choose **set start here** to move the clip's play start to that cursor.
- the inspector on the left shows the clip's length, source range, pitch and warp settings.
- split a clip with `e` in the editor to make separate events. each has its own gain, fades and pitch.
- drag a header edge to trim an event, hold `option` to loop it or hold `shift` to stretch it. drag the header to move it.
- hold `command+option` and drag to slide the sound inside the selected events while their edges stay put.
- `shift+d` adds a cycle to each selected event. with time selected, it repeats that section, including gaps. the outer clip keeps its position and length.
- `/` mutes an event or the selected time.
- the inspector follows a single event, a set of events or a time range. clip timing stays available beside it or below it in a narrow editor.
- `option`-drag a selected event’s gain strip vertically to change the selected events together. the first gain limit stops the whole selection, keeping the balance intact. hold `shift` for fine changes.
- **random gain** in the inspector varies each selected event by up to the amount you set. select separated events to leave everything between them untouched, or select time to include every event it touches.
- **normalize** renders a new sample with its loudest peak at full scale, before the track mixer. the clip or event plays the new sample at unity gain. its timing and the original file stay intact. select several audio clip or event headers and right-click one of them to normalize each separately. gaps and unselected audio stay in place. undo restores the entire selection in one step.

## warping and pitch

select a complete audio recording in the arrangement and choose **detect bpm** in the clip inspector. hex checks the original file for a steady beat. you can cancel without changing the clip. use one independent recording with loop off between six seconds and one hour.

- check the source beat times near the start, middle and end. a positive offset means the attack falls after the proposed beat. **check pulse** or **weak pulse** calls for a closer listen. a single tempo may drift if the performance speeds up or slows down.
- try **½** or **×2** if the pulse feels too fast or too slow. adjust the tempo by 1 bpm or hold `shift` for 0.01 bpm. move the first beat by 1 ms or hold `shift` for 10 ms.
- switch between **keep start** and **align beat**. aligning moves the clip to put the first beat on the project grid. the displayed shift includes any space needed to keep the intro.
- choose **apply warp** to follow the project tempo in **tones** mode. leave room on the track for the new length. undo restores the previous timing in one step.

turn on **warp** to make a clip follow the tempo. choose a mode for the material.

- **beats** keeps attacks sharp. use it for drums.
- **re-pitch** changes speed and pitch together.
- **tones** suits single notes, such as a bass or a voice.
- **texture** suits pads and noise.
- **complex** and **complex+** suit whole mixes and need the most processing.

double-click a transient tick to pin it to the grid, then drag the pin to move that moment in time.

turn **pitch** to transpose. with warp off, lowering the pitch slows the sound and lengthens its tail. extend the clip's right edge to hear the rest.

## clip automation

click **automation** in the clip editor to draw a gain curve inside the clip. click to add a point and double-click to remove it. the curve repeats with the clip's loop.

## clip instances

turn on **loop** to repeat the same material. in the console, a looping clip plays until you stop it. with loop off, it plays once. in the arrangement, playback ends at the right edge of the clip. if only one cycle fits, you hear it once. drag the right edge of a looping clip to reveal more repeats or part of a repeat.

use `command+d` or `option+shift`-drag to create another instance. each instance has its own header, even when two touch. the overlapping rectangles on the header show that edits to audio events, pitch, warp or midi notes affect every instance and repeat.

you can move or trim one instance without changing the others. each has its own play start, loop range, length, fades and clip automation. choose **apply settings to instances** to share the supported settings.

to edit the content of one instance independently, select it and press `shift+i` (**make unique**). undo restores the connection. use `d` for an independent copy from the start.

## removing silence

right-click a clip and choose **preview silence removal…** to cut out the quiet parts. adjust the padding and fades, then press `enter`. the threshold is under **settings → editing**.

## adding samples to an audio clip

open **events** and drag a sample from the browser onto the waveform. the preview shows where the new event will start. hold `command` to ignore the grid. the new event replaces the audio it covers and leaves the rest in place.

use an independent clip with warp off. if it shares content with other instances, press `shift+i` in the arrangement to make it independent first.

## following the clip loop

in an audio or midi clip editor, right-click the scope bar and choose **follow scope bar**. this turns looping on and puts the clip's play start at the beginning of the loop. move or resize the bar to move the start with it, even past the previous start.

choose **follow scope bar** again to release the start. setting a different play start or turning looping off also releases it. the project keeps the edited positions. the follow setting lasts for the current editing session.

# midi clips

![the piano roll.](images/midi.png)

press `command+shift+m` to create a midi clip on the selected track, then click it to open the piano roll in the same clip editor. the inspector on the left shows source and loop settings.

select a note to see its start, pitch, length and velocity. use **−** and **+** to adjust one note or a whole selection. with several notes selected the inspector shows the change per click. drag across time to see the start, end and length of the range. scroll down for clip settings in a narrow inspector.

- drag across the ruler or empty space in the piano roll or velocity lane to select time and all notes that overlap it, at every pitch. hold `2` to start over a note or stem.
- press `command+c` to copy the whole selected notes, click empty space to place the cursor and press `command+v` to paste. the earliest note starts at the cursor. when pasting notes with expression, extend the source first if they would go past its end.
- click empty space in the piano roll to place the cursor. right-click the ruler and choose **set start here** to start the clip at that cursor. a regular click on the ruler cues playback.
- press `e` to split every note that crosses the cursor, including unselected notes. one undo restores them all.
- `command`-drag from empty space to select notes with a rectangle. add `shift` to keep the current selection. press `escape` to cancel.
- double-click to add a note, or press `b` for draw mode.
- drag notes to move them, and drag their edges to change the length.
- hold `command` while dragging a note to place it off the grid. a coloured bar shows how early or late it starts, from green for slightly off to red for almost halfway.
- drag the stems in the lane below to change velocity.
- `q` snaps the selected notes to the grid. with nothing selected, it snaps them all.
- `shift+up` and `shift+down` move notes by an octave.
- `d` duplicates notes or a time selection.
- `c` or `/` mutes notes.
- **refs** shows notes from other tracks in grey.

hex keeps pitch, timbre and pressure for each note, and sends them to plug-ins that support mpe.

## the computer keyboard

press `m` to play notes from the computer keyboard. the keys `a w e d f t g y h u j k o l p ;` play notes, with one semitone left out between `w` and `e`. `l` plays that note an octave higher. `s` still solos the selected tracks. `z` and `x` change the octave. `c` and `v` lower and raise velocity.

press `m` again to return to single-letter editing shortcuts.

### step entry

turn on **step input** in the midi editor and press `m` to enable the computer keyboard. hold a note or chord and press `right` to enter it and advance one grid step. press `right` without holding notes to enter a rest. `left` moves back one step.

## groove and variations

1. right-click an arrangement clip and choose **add to groove pool**. hex captures active midi notes, audio event starts and levels, or transients in plain audio held in memory. for other audio, bounce the clip first. the project keeps the groove even if you delete the source.
2. select the clips you want to change. right-click one and choose **groove pool…**, or click **groove** in the clip editor. choose a name in the list and click **link**. **linked** in the editor opens the assigned groove.
3. choose a **base** division. **quantize** pulls hits toward the grid. **timing** adds the captured pushes and delays. **accent** blends midi velocities or adjusts event levels. **random** adds repeatable timing variation. events need space to move without shortening their neighbors.
4. edit the name or controls and choose **save groove** to update all linked clips. **revert** discards your changes. **defaults** resets the controls.
5. **unlink** restores the original notes and events. **commit** writes the performance into the selected clips and releases their links. make shared clip sources independent before committing. **remove groove** releases all its links and removes the entry. undo works for each operation.

for a quick edit without a link, use the clip menu.

- right-click a clip and choose **copy groove**, then choose **apply groove** on a midi clip to match its timing and velocity.
- **apply rhythm gate** turns the copied rhythm into volume automation.
- **clip variations…** lets you try changes to notes or audio. press `r` for another variation, `space` to play or pause, `return` to keep it or `escape` to cancel.

## generating notes

click **generate** in the midi editor. choose one generator for the clip and play the track through its instrument. closing the window keeps the generator playing. choosing another replaces the live pattern and its moves.

- **rail** plays pitched steps. drag across the columns to draw a melody. the bottom is a rest, then the root, then semitones above it. change length to repeat a shorter phrase.
- **orbit** spreads pulses evenly over the cycle. rotate moves the hits together. pulses above the cycle length fill every step.
- **drift** walks a minor scale. set range in scale steps and density in percent. change seed to find a new path. a seed plays the same path again.

choose a division from 1/4 to 1/32. **gate** sets how much of each step sounds. turn on **record moves** and adjust controls while the clip plays. changes take effect at the next step and repeat with the clip. division stays fixed across the phrase. **clear moves** returns to the underlying settings.

translucent notes play alongside the editable notes. an existing note, even a muted one, takes priority over an overlapping generated note of the same pitch. **remove** discards the live layer. **bake midi** keeps the generated notes and disconnects the generator in one undoable edit. you can now edit those notes or layer a new generator over them. make a shared instance unique before baking.

## step sequencer and fold

click **steps** in an arrangement or console midi clip to switch from the piano roll to the step sequencer. both views edit the same notes and share the selection and undo history.

- click the division to cycle through 1/4, 1/8, 1/16 and 1/32 notes.
- in **paint**, drag from an empty step to add notes along a row. drag from a note to erase. painting leaves existing notes that cross a step intact.
- choose **edit** to change timing, length or velocity. choose **paint** to draw again. click **piano roll** to return to your previous tools and grid.
- click **fold** in either view to show only pitches used in the clip. on a drum rack, fold shows the loaded pads, even in an empty clip. click **fold** again to restore the previous pitch range.

# recording

## midi

1. click **○** on an instrument track and turn on **midi record** in the toolbar.
2. connect a midi keyboard or press `m` to use the computer keyboard. you can switch the computer keyboard on during a take.
3. turn **midi overdub** on to add notes to existing clips, or leave it off to replace them.
4. press `` ` `` or click **●** to record. if **start playback on record** is off in **settings → playback**, press `space` to start playback.
5. press record again to finish the take and keep playing. turn on **automation record** to capture control moves too.

stopping the transport disarms tracks. `shift`-click an arm button to lock it through stops. `shift`-click again to unlock it, or click normally to disarm.

## audio

1. choose an input in **settings → audio**. use **software** monitoring to hear it through hex, or **hardware** if your interface handles monitoring.
2. to record another track instead, choose it in the destination track's input menu. you can play a live instrument while its audio records on the destination.
3. arm the destination, start playback and click **●**. the clip and waveform grow on the arrangement lane as sound arrives. click record again to finish.

`command`-click the second arm button to record one midi track and one audio track together. turn on **midi record** to keep the notes as well as the sound.

during a take you can select other tracks and clips, browse, mix, mute, solo and switch the arrangement loop on or off. the take stays on its original track. you can also insert, bypass or remove effects while recording when hex can keep the take aligned.

when recording across a loop, the last pass occupies the recorded part of the arrangement. earlier audio stays in the source file. extend the clip's left edge to reveal it.

## input quantization

**in** on the toolbar sets how recorded notes and samples placed with `return` or `v` snap to time. choose **off** to keep your own timing, or **adaptive** to follow the grid on screen.

## takes

1. right-click a track header and choose **add take lane** for each pass.
2. arm the lane and record.
3. right-click a take and choose **comp whole take**, or select part of it and choose **comp selected range**. the audio goes to the main track with short fades.

## capturing what you just played

- `command+option+c` turns the notes you just played into a clip.
- `command+option+a` writes recent parameter moves as automation.
- click **recorder** beside the spectrum to see the rolling audio recorder. `command+shift+i` switches between the main mix and the selected track for capture. `command+shift+k` keeps up to the last 60 seconds.
- `option`-click a track's arm button to arm its output for sampling. it shows **◉**. start and stop sample recording in the recorder panel. the waveform grows while you record.

click a recorded waveform to listen from that position. drag to select a range, drag either edge to resize it or drag the lower grip to move it. **loop** repeats the range. scroll to zoom at the pointer and `shift`-scroll or middle-drag to pan.

hold `shift` to adjust the range without snapping. `option`-drag inside it to move by whole range lengths, or `option`-drag an edge to resize in those steps. choose **prepare drag** if shown, then drag **drag range** to the arrangement or a console cell.

# automation

![an automation lane over dimmed clips.](images/automation.png)

press `a` to show or hide automation. the selected track stays in place when it is visible and there is room to scroll.

click a clip header to select it or drag the header to move it. the area below the header is for automation, with the highest value at the top.

click a device parameter or a track's volume to preview its curve over the clips. a dotted line shows the current value when there are no points.

add the first point and a separate lane appears below the track. edit the same curve in either place. choosing another control changes the preview and leaves the lanes below in place. `shift+a` brings hidden lanes back into view.

## drawing

- click to add a point and drag to move it. hold `command` to ignore the grid.
- hold `s` while dragging a point to snap its value without moving it in time.
- `option`-drag a device automation segment to bend it. `option`-double-click to straighten it.
- drag across points to select them. `h` switches them between curves and steps. `backspace` deletes them.
- double-click a device automation point to remove it.
- drag from empty space across one or more lanes to select the same time range in each. a preview and its own lane count once.
- drag inside a multi-lane selection to move the curves together. drag the side handles to stretch time, or the top and bottom handles to scale values. corner handles tilt the curves.
- copy, cut, paste, duplicate and delete apply to the selected lanes together. paste places the curves on their original lanes at the new time. one undo restores the whole edit.
- select a range in one device lane and press `0` to simplify the curve.
- select points and click the value in the status bar to type an exact number.
- press `i` to add a locator without leaving automation view.

## automation inside a group

tracks that play a group's instrument can each have their own lanes for the group's devices. right-click the track's header, choose **automatable parameters…** and pick one.

- these lanes are offsets. the centre line changes nothing, above it turns the control up and below it turns the control down.
- offsets from all tracks add up on top of the group's own curve, or on top of the knob if there is none. the sum stops at the ends of the control's range.
- switches, menus and plug-in parameters cannot add up. they follow the group's own curve, or else the topmost track that has one.
- the group's lane shows both: the bold line is what plays, the thin line is the group's own curve, and the shade between them is what the tracks change.
- recorded moves always go to the group's own curve.

## recording

turn on **record** and **automation record**, start playback and move a control. tracks do not need to be armed.

- **touch** returns to the earlier curve when you let go.
- **latch** holds the last value until you stop.

hex saves this choice with each project.

native devices, plug-ins, the mixer, mute and device bypass can all be recorded.

## overriding

moving an automated control by hand pauses its automation. right-click the control and choose **re-enable automation**, or click the button in the transport to bring everything back. **lock automation** keeps curves in place while you move clips.

you can change devices and parameters during an automation pass. in **latch**, the last value continues after you release the control. switching the arrangement loop on or off keeps the pass running. later passes replace only the parts you record over.

# mixing and routing

![mixer strips with sends.](images/sends.png){.half}

## sends

turn a send knob to feed a return track. returns run **post** fader by default. click **post** on a return to switch it to **pre**, so the send ignores the track's fader and pan. in the arrangement, make a track taller to see its sends.

## inputs and outputs

use the menus on a track header to choose where a track gets its signal and where it goes. type to filter the list. hover over a route to see it drawn between the tracks. instruments with several outputs, such as the drum rack, can feed separate tracks.

## the out section

every track ends in an **out** section to the right of its chain. use it for devices that should always come last. the **fx** button bypasses a track's effects and leaves the instrument on.

## sidechain

the [compressor](#compressor), [gate](#gate), [filter](#filter) and many plug-ins can listen to another track. choose the source under **sidechain**, or drag a track header onto that field.

to make a bass duck under a kick, put a compressor on the bass, choose the kick as its source, set **key mix** to 100% and lower the threshold.

## latency and load

hex delays tracks to line them up when a device adds latency. **view → track latency indicators** shows the delay. **view → track performance indicators** shows which tracks use the most processing.

click the cpu meter in the toolbar to open the profiler. choose **copy report** to copy timing measurements, audio device overload counts and details about late audio callbacks. the report leaves out project names, device names and file paths.

# the insight view

![the insight view: waveform, stereo meters and spectrum.](images/insight.png)

the strip across the top shows what you hear. drag the divider to resize its parts.

## waveform and meters

the scrolling waveform is colored by frequency. click **highlight** to show the selected track's contribution. this starts off. beside the waveform are the stereo field, correlation, balance and level.

## spectrum

the button that starts at **1/24** sets how smooth the curve is. click **spectrum** to step through three displays:

- **spectrum** shows level across the whole range.
- **harmonics** shows the fundamental of the bass and its overtones between 20 and 250 hz.
- **sub** follows the bass over four beats, with the fundamental in blue and its overtones in orange.

click the chart to freeze it.

### spectrogram

click **spectrogram** beside the spectrum to see the last ten seconds of the mix. new sound enters on the right and moves left. low notes appear at the bottom, high notes at the top. brighter colors mean louder sound at that frequency.

choose **pop out** to keep the spectrogram in its own resizable window while you work. you can hide insight and keep watching the mix. choose **dock** to bring it back, then **spectrum** to return to the usual display.

### terrain

click **terrain** beside the spectrum to compare how a sound changes over time. **a** shows your reference and **b** shows the mix. choose **reference…** to load a file or select a loop.

- turn **follow** off to hold a reference passage while the mix keeps moving. **freeze** holds both displays while you listen.
- choose **sub**, **body**, **mids** or **highs** to look closer at one range. **all** brings the whole spectrum back.
- hover over either surface to read time, frequency and level. scroll to zoom. turn on **pan** and drag either surface to move both views together, even over a highlighted track. turn **pan** off to rotate or adjust gain again. **reset** restores the view and frequency range and turns **pan** off.
- switch between **crest** and **shaded** to highlight peaks or see the shape between them.
- select tracks to see their measured activity in **b**. the surface height still shows the whole mix. where tracks overlap, the strongest one supplies the color. hover a name to trace just that track. a group and its members can carry the same sound, so their highlights can overlap.
- drag a highlighted area or its track name up or down to change gain. selected tracks move together as they do in the mixer. release to finish one edit or press `escape` to cancel. drag outside the highlights to rotate. `shift`-drag always moves the camera. **freeze** holds the picture and disables gain dragging.
- turn **highlights** off to hide track colors and names and disable gain dragging in **b**. turn it back on to see the measured activity again, even while frozen. hex remembers your choice.
- **match rms** lines up the display levels after each side has at least one second of signal. **trim a** adjusts the reference display. neither changes the audio.
- choose **pop out** to keep terrain beside the spectrum and **dock** to bring it back. click **spectrum** to leave terrain.

## listening to part of the range

click **sub**, **low**, **mid**, **presence** or **high** to hear only that band. hold `command` to combine bands.

drag the short handle at the bottom of a band to sweep it left or right without changing its width. neighboring bands move together. for separate bands, use the outer edges to adjust the range.

drag either edge to resize. the edited buttons change color. click one to restore the preset cutoffs. **full** returns to everything. recordings and exports are not affected.

**mono** sums left and right. it is saved with the project and does affect the main export.

## reference track

1. click **reference** and drop an audio file onto the player.
2. click the waveform to listen from that position, or click **play** to continue from the current position. both switch monitoring to the reference.
3. press `shift+r` to switch between your mix and the reference.
4. click **match** to bring the reference to the loudness of your mix.
5. click **cmp** to draw both spectra together.

the waveform is amber while you hear the reference and grey when it is paused or running silently for comparison. press `space` or click the main **play** button to return to your mix. if the mix is already playing, it continues from its current position.

drag across the waveform to loop a passage. drag either edge to resize it. `shift`-drag inside the loop or drag its lower grip to move it. scroll to zoom at the pointer and `shift`-scroll or middle-drag to pan.

click an empty slot from **1** to **4** to store the loop. click a filled slot to recall it. the reference is saved with the project.

# bouncing

bouncing renders clips to audio, including their devices.

- `b` bounces the selection to a new track and switches the originals off.
- `command+b` does the same and leaves the originals on.
- `shift+b` mixes a time selection across several tracks into one clip. add `command` to keep the originals on.
- `shift+b` with track headers selected mixes those tracks into one new track that replaces them. with one header selected, it bounces that track in place. if a track inside a selected group has a return send or send automation, hex refuses the merge to keep that route intact.
- hold `b` while you drop a clip to bounce it where it lands.
- hold `shift+b` while you drop to merge it into that track's audio.
- **bounce in place** in the track header menu replaces the whole track.
- every bounce keeps the original track in **bounced tracks** inside the project folder, with its instrument, effects, notes and automation. to bring it back, open that folder under **projects** in the browser, expand the file and drag the track in. sends and connections to other tracks are not kept.

reverb and delay tails are kept beyond the end of the clip. drag its right edge to reveal them.

a clip bounce includes audio the track receives from other tracks. if an audio rate modulator uses another track, hex also uses that signal when rendering the modulation.

# working with devices

![a device chain on a track.](images/chain.png)

select a track to see its devices along the bottom. sound runs from left to right: midi effects, then one instrument, then audio effects.

## building a chain

- click **+** at the end of the chain, or drag a device from the browser.
- drag a device by its header to move it within the chain or to another track. hold `option` to copy.
- `left` and `right` move between devices. `command+a` selects all devices on the track.
- `command+c`, `command+x` and `command+v` copy, cut and paste devices.
- `/` bypasses the selected device. `d` duplicates it and `x` deletes it.
- `-` and `+` collapse and expand selected devices.
- right-click selected effects and choose **group in container** to blend them with the dry sound.

click the nested chain button on a device to open or close its inner chain. you can also hold a dragged device over the button to open the chain, then drop it where you want it. switching off the parent bypasses its children and preserves their individual settings.

## adjusting controls

drag a dial up or down. hold `shift` for fine steps. double-click to reset it, or click the number to type a value. press `return` to accept or `escape` to cancel.

select a modulator to highlight its targets. modulated controls show both the live value and your original setting.

## comparing two settings

every device and plug-in has slots **a** and **b**. press `'` to switch between them and `;` to copy the current one to the other.

to compare at equal loudness, choose **capture loudness reference** in the device's preset menu, change the settings and click **compare current**.

**capture sound a** and **capture sound b** in the same menu do this for the whole track.

## presets

open a device's preset menu to save, load or set its default. select several devices and choose **save selected chain** to store them together. double-click a saved chain in the browser to load it.

## plug-ins

hex runs vst3 instruments and effects on apple silicon macs, each in its own process, so a crash does not take the project with it. click **scan vst3** in the browser to find new ones. hold `option` to scan everything again.

clap effects work too, with **scan clap**. clap instruments and audio units are not supported.

press `space` in a plug-in window to play and stop. you can turn that off under **settings → midi & plug-ins**.

in a vst3 window, `s` and its `shift` and `option` forms solo tracks as in hex, unless the plug-in uses the key itself, for example in a text field.

## controlling a device from midi

**auto map** links any cc knob on your controller to the control you clicked last. click a parameter, turn the knob, then click another. switch it off from the midi menu in the status bar.

**pads** can launch and stop in the console. choose your midi input first, then right-click a scene or clip, choose **map a midi pad…** and press the pad. a button that sends a cc works too. the midi menu in the status bar lists every pad and lets you map record or finish, stop and cancel for the selected cell’s track. you can also map launch selection, stop all clips and cancel queued launches. click a line to press another pad, or **×** to remove it.

- a mapped pad no longer plays the instrument. every other key and pad does.
- launches wait for the launch quantization, as with a click, and are recorded in a jam.
- the pads are saved in the project and stay with their scene or clip when you move it. on another computer they look for a midi input with the same name.

# instruments

an instrument turns midi notes into sound. a track has one. drag it from the browser onto a track, or click **+** in the device chain.

## vector

![the vector device.](devices/hex.instrument.operator.png){.device}

a four-operator fm synthesizer. each operator is an oscillator that can be heard, or bend the pitch of another one.

click **a**, **b**, **c** or **d** on the right to edit that oscillator. the filled button and matching outline show which oscillator is selected. the strip on the left turns it on or off.

choose **wave** to paint harmonics across the full center panel. choose **16**, **32** or **64** to set the number of bars. drag across the bars to draw, or hold `shift` to adjust one bar. the waveform above follows your edits. click **envelope** to return to the envelope controls.

- **op 1–4**: **coarse** and **fine** set the pitch of an operator against the note, **wave** its shape and **level** its strength. **osc options** has the rest.
- **routing**: pick a layout, or set how much each operator modulates every other one.
- **envelopes**: every operator has its own. on a modulating operator, the envelope shapes brightness instead of volume.
- **filter**, **lfo** and **pitch envelope** apply to the whole sound.

## sampler

![the sampler device.](devices/hex.instrument.sampler.png){.device}

plays a sample from the keyboard. drop a sound on it or click **load**. new samplers start in **one-shot** with **trigger**, immediate attack and full sustain.

- **main** puts gain, pitch and trim on the left and the volume envelope on the right. the middle controls follow the playback mode. set the loop in **classic**, shape the fades in **one-shot** or set the base key in **slice**.
- in **classic** and **one-shot**, the marks above the waveform show time from the start of playback. they run right to left in reverse. the strip below shows the filename and duration. click the waveform to see the cursor position or the triangle to hear the source.
- drag the waveform handles to trim the sound. turn on **snap zero** to find a nearby zero crossing as you drag. drag the loop band to move it, its edges to resize it and the small lower handle to set the crossfade. the loop strip shows how long the loop and fade take to play. the fields below it edit the source.
- drag an envelope dot sideways to set time or drag **sustain** vertically to set its level. hover to identify a dot, hold `shift` for fine adjustment or double-click to reset. when stages meet, the dots spread out and the line stays on time.
- the volume and filter curves show one pass at the root key, including pitch and fine tuning. **sync beats** uses the starting tempo. **slice** shows the selected slice or the first slice until you pick one. zoom in to see short stages.
- in **gate**, the graph previews release at the end of the region when it fits. longer stages are cut off in the preview. lifting the key sets the actual release point. **trigger** has no release dot.
- **playback** offers **classic** for held and looped notes, **one-shot** for individual hits and **slice** for playing parts of a loop on separate keys.
- in **one-shot** and **slice**, **gate** follows the key release and **trigger** lets the sound finish.
- **chop** finds slices. **sync beats** fits the sample to the tempo.
- **voice** sets the voice count, mono or legato playback, glide and choke.
- **filter** offers low pass, high pass, band pass and notch, with its own envelope.
- **mod** contains the pitch envelope and lfo.
- **grain** plays overlapping grains around **position**.
- **replace** lets you [try other samples](#samples) while your pattern plays.

right-click an audio clip and choose **slice transients to sampler** to turn a loop into slices and a midi clip.

## wavetable

![the wavetable device.](devices/hex.instrument.wavetable.png){.device}

two oscillators that scan through tables of waveforms, plus a sub oscillator.

- **osc**: drag a wave stack to move through its table. **warp** bends the wave with fm, sync, fold, pulse or bend.
- **filters**: two filters in series, in parallel or one per oscillator.
- **env**: a volume envelope and two for modulation.
- **matrix**: connect envelopes, lfos and playing controls to the sound.
- **voices**: glide and unison.

drop a short wav on the device to use your own table. the preset menu includes five sounds to start from.

## dyadra

![the dyadra device.](devices/hex.instrument.dyadra.png){.device}

two layers, **a** and **b**, each with its own oscillator model, filter, envelopes, lfos and effects.

- **sound**: choose a **model** for each layer and shape it with the two dials beside the pitch. **drive** and **limit** act on both layers.
- **env**: volume and modulation envelopes. **link** keeps both layers the same.
- **motion**: two lfos per layer, and two effects that process the first lfo.
- **voice**: connect sources such as velocity, slide or the other layer to any control, separately for each note. **expand matrix** shows them all.
- **play**: voices, glide, stacking and scale.

## drum rack

![the drum rack device.](devices/hex.rack.drum.png){.device}

a grid of pads, each with its own sound. keep the notes on one rack lane in the arrangement.

- click an empty pad, click the circle beside the grid and choose an instrument. you can also drop a built-in instrument or a vst3 instrument directly on the pad. each loaded pad has its own sound and settings.
- a new instrument gets its own channel in the console. click its pad to hear it. open the chain to see the instrument, add effects and open nested chains. the border follows the pad color. click the arrow to close the chain.
- open the chain on an effect to add another effect inside it. switching off the parent bypasses its children without changing their individual switches.
- drag a pad to an empty key to move its channel, or onto another channel to swap sounds. hold `option` and drag to an empty key to make an independent copy, including all nested effects. use **−** and **+** to change the note the instrument plays while keeping the pad on the same key.
- **clear** removes the pad and its channel. undo restores the chain.
- drop a sample on an empty pad to create a sampler and its console channel. the pad plays the sample as a one-shot. drop another sound on the same pad to replace it and keep the channel’s effects.
- **4×4** and **8×8** change the grid. **follow** selects the pad that is playing.
- **gain**: level of the whole rack.

kits with instruments stored inside the rack keep their original pad controls and up to eight effects per pad. drag these pads to move or swap them, or hold `option` to copy. **choke** makes pads with the same number cut each other off. **aux** sends a pad to a separate rack output.

## external instrument

![the external instrument device.](devices/hex.external_instrument.png){.device}

send midi to a hardware instrument and bring its audio back into the track. **saved ports** shows the midi output and audio return stored in the project. a saved port may be disconnected. with no audio return assigned, the instrument is silent.

- set **midi channel** from 1 to 16. enter a **program** from 0 to 127, or type **off** to leave the hardware's program unchanged.
- use **return** to adjust the level of the returning sound.
- enter the **hardware latency** in milliseconds and turn on **compensate** to account for the delay.

# audio effects

audio effects process the sound of a track, a group, a return or the main output.

## mix

![the mix device.](devices/hex.utility.png){.device}

level and stereo tools.

- use **gain** for level and **balance** for left and right.
- drag **width** from mono to extra wide. the two marks show 100%. click the label or right-click the dial to switch to **mid/side**.
- **channel** selects both channels, just one, or swaps them. **ø l** and **ø r** flip polarity.
- **mono** folds the full signal to mono. width and the bass controls dim until you turn mono off. gain, balance and mid/side still work.
- **bass mono** folds only the frequencies below the cutoff. hold the headphones to hear that band. drag up or down to adjust the cutoff, or hold space or enter and use the arrow keys. hold shift for finer steps. release to keep the frequency and hear the full signal again. escape cancels the adjustment.
- **dc** removes offset. **mute** silences the output and disables the other mix controls. unmute to continue with the same settings.

## eq

![the eq device.](devices/hex.eq.png){.device}

a parametric equalizer with up to 64 bands.

when you listen to selected frequencies in insight, the eq graph highlights those ranges and dims the rest. you can still edit every band. choose **full** in insight to hear the whole mix again.

- double-click the graph to add a band. double-click a band to remove it.
- drag a band for frequency and gain. scroll over it to change its width, or `shift`-scroll over a cut to change its slope.
- bands can be **bell**, **low shelf**, **high shelf**, **low cut**, **high cut** or **notch**.
- **grab peak** finds the loudest peak under the pointer so you can pull it down.
- **mode**: treat stereo, left and right, or mid and side separately.
- `/` switches the selected bands off and on.

## three band eq

![the three band eq device.](devices/hex.eq_three.png){.device}

a quick equalizer for the lows, mids and highs, with two shapes.

compare **in** and **out** with the level history on the right. **gentle** draws the filter response and marks the mid frequency. **split** marks the two crossovers and shows each band's level setting. the center line is 0 db for the settings.

- **shape**: **gentle** boosts or cuts each area softly. **split** divides the sound into three separate bands that you can turn down or off.
- **low**, **mid** and **high** stay in the same positions in both shapes. in **gentle**, the low and high bands have 15 db of cut or boost and the mid band has 12 db. in **split**, each band goes from silence up to 6 db.
- **high pass**: removes rumble.
- **output**: level.

only in the gentle shape:

- **mid freq**: moves the middle area.

only in the split shape:

- click **kill** under a band to mute it. click again to bring it back at the same level.
- **freq low** and **freq high** set where the bands meet.
- **slope**: 24 or 48 db per octave. a higher slope separates the bands more sharply.

## compressor

![the compressor device.](devices/hex.compressor.png){.device}

evens out level, or ducks one sound under another.

drag the dot on the curve to set **threshold**. the shaded area shows how much the output differs from the original level. switch to meters to see input, gain reduction and output, or to activity to see the last three seconds.

- **ratio** sets how strongly the compressor reacts. **knee** softens the transition around the threshold.
- **attack** and **release** set how fast it reacts and lets go. **auto release** adapts the timing to the signal.
- **dry/wet** blends in the compressed sound. **output** adds gain and **auto makeup** compensates for compression.
- beside the view buttons, choose **peak** for transients or **rms** for average level.
- drag a track header onto **sidechain** to use it as the key. click the button to choose a different source or return to **internal**. **key mix** blends the key with the input, and the eq filters what the detector hears.
- open **advanced** to switch between compression and expansion, shape the envelope, or set **hold** and **range**. range limits gain reduction. **lookahead** catches fast peaks and adds latency.

## multiband dynamics

![the multiband dynamics device.](devices/hex.multiband_dynamics.png){.device}

control the high, mid and low bands independently. **hi split** and **lo split** set where the bands meet. **detector** chooses between following peaks and the average level.

- drag either bracket sideways to set its threshold. drag up or down in the shaded area on the left to lift quiet sounds or on the right to reduce loud sounds. click a value to type it.
- the thin marker follows the detected level. the fading bars show where it has been recently. the blue line and signed number show the change in gain before the band's **gain** control.
- **s** solos a band. solo several to hear them together. **m** silences a band even when soloed. **other solo** means another band is soloed.
- click the lit **on** button to bypass the band's dynamics and gain. you still hear that frequency range. click again to restore your settings.
- **attack** and **release** set how quickly each band responds and recovers. **amount** scales the dynamics, **time ×** scales all attack and release times, and **out** sets the final level.

## gate

![the gate device.](devices/hex.gate.png){.device}

silences a sound when it drops below a level.

- **th**: the level that opens the gate. **ret**: the level it must fall below to close.
- **attack**, **hold** and **release**: the shape of the opening.
- **flr**: how quiet the closed gate is.
- **flip**: lets through only what the gate would remove.
- **sidechain**: open the gate from another track.

## limiter

![the limiter device.](devices/hex.limiter.png){.device}

stops peaks from passing a ceiling.

- **input**: drives the sound into the limiter.
- **ceiling**: the highest level allowed.
- **release** or **auto**.
- **mode**: standard, soft clip or true peak.
- **lookahead**: catches fast peaks and adds latency.
- **link**: how closely left and right are turned down together.
- **maximize**: swaps input and ceiling for a **threshold** and an **output** level.

## clipper

![the clipper device.](devices/hex.clipper.png){.device}

cuts off peaks above a set level.

- **drive** sets the level going into the clipper.
- **ceiling** sets where it cuts.

## transient shaper

![the transient shaper device.](devices/hex.transient-shaper.png){.device}

changes the front and the tail of a hit, whatever its level.

- **attack**: sharper or softer hits.
- **sustain**: longer or shorter tails.

## drum bus

![the drum bus device.](devices/hex.drum-bus.png){.device}

set the input level with **trim** and compress the drums with **comp**.
raise **drive** for saturation. **shape** moves from soft to hard clipping.
**crunch** adds high harmonics and **damp** softens the top. use **transient**
and **attack** to shape the hit.

raise **bass** to add a low resonance. set **tune** and **decay**, then use
**note snap** to pull the pitch toward the nearest note. the preview shows
the resulting pitch and the first 150 ms of the decay, even with bass at zero.
the lower graph shows the last two seconds of bass and output peaks in dbfs.

**mix** blends the dry and processed drums. **output** sets the level of
that blend. turn up **delta** to hear how it differs from the dry input.
**bass solo** fades toward the resonance alone. at 100% it takes priority
over delta.

## saturator

![the saturator device.](devices/hex.saturator.png){.device}

adds harmonics, from soft warmth to hard folding.

- raise **drive** to push the signal into the curve. trim **output** to match levels and use **mix** to blend in the dry signal.
- the menu above the graph offers eight curves. choose **waveshaper** to hear the six sliders on the right. you can set them while the panel reads **idle**.
- **base** changes how hard the low end is driven, even when **color** is off.
- **color**: boosts a range going in and cuts it coming out. set it with **freq**, **width** and **depth**.
- **soft clip**: a smooth ceiling at the output.
- **dc**: removes offset.

## overdrive

![the overdrive device.](devices/hex.overdrive.png){.device}

choose which frequencies to distort. the curve shows the filter before
distortion. read its level in db on the left.

play a sound and watch **in** and **out** behind the curve. the dimmer trace
shows the input. the brighter one shows the output after the mix control.
both use a separate scale from −96 to 0 dbfs. raise **drive** and look for
new peaks above the original notes.

drag the diamond sideways to set **freq** or up to widen the band. the guides
point to the center frequency below and **width** in octaves on the right.
with modulation, the moving dot shows the live setting. the diamond stays at
your setting.

- **drive** sets the amount of distortion. raise **tone** for a brighter sound.
- **dynamics** brings back the original changes in level.
- **mix** blends the dry and distorted signals.

## rattle

![rattle at 40% drive with five nested diamonds.](devices/hex.rattle.png){.device}

rattle adds grit to a stereo signal. drag the diamond up to raise **drive**
from a light edge to noisy breakup. each new outline winds toward the center.
drag down to ease off.

hold shift while dragging for finer changes, or click the percentage to type
an exact value. double-click the diamond to reset to 40%.

## kiln

![the kiln device.](devices/hex.kiln.png){.device}

choose **routing** at the top left. follow each stage’s color from the
signal path to its name and curve. switching routes keeps your settings.

- **bands** splits the input into lows, mids and highs for a, b and c.
- **serial** sends a into b, then b into c. driving a harder changes what both later stages receive.
- **parallel** sends the same input to all three stages and averages their outputs.
- **mid/side** sends the centre to a and the stereo difference to b. c shapes the combined stereo signal.
- **loop** sends a into b. b feeds the output. raise **feedback** to hear c feed back into b.
- **single** enlarges a’s curve and shows all its controls. b and c sit out.

the display on the left compares input and output peaks over two seconds.
turn **drive** or adjust **bias** to see how each shaper bends the signal away
from the dashed diagonal. the diagonal means equal input and output.

choose a shape below each graph. use the tabs to edit the same controls
across stages a, b and c. a letter on a tab marks a stage with changed
settings, automation or modulation. use left and right when the tabs have focus.

- **drive** sets how hard each shaper works. **bias** changes the symmetry.
- **filter** groups type, cutoff and resonance. choose a **pre** type to filter before shaping.
- **motion** uses the dry **key** signal to move drive. try **attack** and a negative amount to keep the attack cleaner.
- **balance** blends each stage with its own input, then sets its level.

**low split** and **high split** set the band edges. outside **bands**,
they only affect motion keyed to low, mid or high. **tune** and
**damping** shape the feedback repeats.

in **bands**, press **mute** above a curve to leave that band out of the
wet mix. try muting the lows to hear what the mids and highs contribute.
**solo** isolates one stage, even a muted one. press it again to return to
your previous mix. dimmed curves show which bands are out of the mix.
mute leaves each band’s level and the feedback path intact. older signed
versions of kiln have solo only.

press **delta** beside the display to hear the processed signal minus the
original. press it again to return. solo and delta share the **listen**
automation lane. **release** affects both motion and compression. **dry/wet**
blends the wet mix with the original. set it to 100% to hear just the
bands you’ve left on.

## crush

![the crush device.](devices/hex.redux.png){.device}

compare the smooth **reference** with **crush** above the live meter. the top plot sends a short test wave through the current settings without playing it. the lower plot shows the actual input and output peaks during playback.

lower **rate** for longer holds. the time window expands at slow rates so the steps stay visible. raise **jitter** to vary the timing.

- lower **bits** for coarser steps. fractional values work too. raise **shape** to keep more detail in quiet sounds.
- turn on **pre filter** to reduce aliasing before the rate changes. **post filter** softens the steps afterwards. both filters follow **rate**.
- **dry/wet** blends the processed signal with the original.

## fray

![the fray device.](devices/hex.erosion.png){.device}

roughens a sound by shaking a very short delay. the curve shows the noise filter. higher **width** values narrow its band. **sine** uses a single frequency, marked by a line. compare **in** and **out** to hear and see what the movement adds.

- **mode**: noise, wide noise or sine.
- **frequency** and **width**: the sound of the shaking.
- **amount**.

## filter

![the filter device.](devices/hex.filter.png){.device}

a filter with an lfo and an envelope follower.

- **type** and **slope**: low, high and band pass, notch, morph, dj and more, at 12 or 24 db.
- **circuit** and **drive**: the character of the filter.
- **cutoff** and **resonance**: drag the point on the graph.
- **lfo**: moves the cutoff, free or in time with the song.
- **envelope**: opens or closes the filter with the level of the input or a sidechain.

## pan

![the pan device.](devices/hex.auto-pan.png){.device}

moves a sound from side to side, or pulses its level.
compare the two waves to see when each side gets louder. **phase** and **offset** are in degrees. for **amount**, type a fraction such as **0.75** or a percentage such as **75%**.

- **mode**: panning or tremolo.
- **amount** and **rate**: free or in time with the song.
- **wave**, **shape** and **inv**.
- **phase** and **spin**: the difference between the channels.

## chorus

![the chorus device.](devices/hex.chorus.png){.device}

thickens a sound with slightly detuned copies.
the two rows show one second of delay movement for the left and right channels. each has two voices. raise **width** to separate the timing of the two channels.

- **rate** and **amount**: speed and depth of the movement.
- **delay** sets the center time. **feedback** feeds the delayed sound back in.
- **width** and **warmth**.
- **high pass** keeps the low end clean.
- **mix**: dry against wet.

## wave bank

![wave bank with left and right gain curves, range, oscillator and output controls.](devices/hex.wave-bank.png){.device}

wave bank moves a pattern of gains across 16 fixed frequency bands on each side of the stereo signal. try it on a sustained chord or a drum loop. choose **curve** to follow the shape or **bars** to see all 32 levels in pairs. during playback the display follows the applied gains. when stopped, it shows the starting shape.

- set **sync** to **free** and turn **rate** from 0 to 4 hz. at zero, drag **position** through one cycle by hand. **rev** changes direction. **freeze** holds all four clocks while you adjust the shape.
- choose a note length or up to 32 four-beat bars under **sync** to follow the project tempo. **timing** gives straight, triplet, dotted or a longer cycle of 1.618 times the selected length.
- raise **density** for more peaks and **ripple** for sharper contours. negative **depth** swaps peaks and dips. **bias** shifts the whole shape up or down. **variation** bends the spacing. higher **stiffness** values let bands open faster and **release** sets how long they take to close.
- set the **low** and **high** limits separately or move them together in octaves with **slide**. **slope** sets the width of the transition. adjust the two outside gains independently or **link** them to the low gain.
- select **a**, **b** or **c** to edit one lfo. choose **position**, **depth** or **bias** as its target. set the shape, minimum and maximum offsets, speed and direction. the three offsets add together. choose **off** to remove a route. random holds a value for one cycle.
- choose **center** for matched motion or spread the two waves apart with **narrow**, **wide** or **opposed**. **width** adjusts the stereo signal and **bass mono** centers the lows around 120 hz. use **mix** to blend the result with the original sound.

## phaser-flanger

![the phaser-flanger device.](devices/hex.phaser_flanger.png){.device}

sweeping comb and notch effects. in **phaser**, the line marks the center and the shaded area shows the sweep range. **flanger** and **doubler** show the spacing of the first comb peaks at the base delay. during playback, follow the left channel along the top edge and the right along the bottom. the dots show the current center or comb spacing. the moving dips mark phaser notches and the short lines mark comb peaks. raise **lfo amount** for wider travel or change **lfo phase** to separate the channels. the live **in** and **out** traces show how the sound changes.

- **mode**: phaser, flanger or doubler.
- **notches** and **center freq**: for the phaser. **delay**: for the other two.
- **feedback**: stronger resonance.
- **lfo rate, amount, shape** and **phase**: the sweep.
- **dry/wet**.

## alloy

![the alloy device.](devices/hex.alloy.png){.device}

put **alloy** after a short sound and turn up **mix** to hear the body ring. start with a rim hit, choose **string**, then move **hit** and **listen** to bring out different overtones. longer **decay** gives those overtones time to separate.

- choose a bar, mallet, string, membrane, plate, pipe or tube. **light**, **standard** and **fine** use four, eight and sixteen modes per channel. the two rows of marks show the spacing of the modes relative to the first body's pitch.
- adjust **material**, **bright**, **shape** and **spread** to change the tone. on a pipe or tube, **radius** takes the place of material. on a pipe, increasing shape opens the far end.
- raise **couple** to let a second body ring in sympathy. set **interval** in semitones. try seven for a fifth. **width** and **detune** separate the two channels.
- set **tune** directly or put alloy after a midi instrument and choose **last** or **low** to follow a held key. releasing one key lets another take over. **damp** shortens the tail on the last release. **coarse** and **fine** offset the note and **bend** sets the channel pitch bend range.
- **motion** sets how far the pitch swings. choose a wave and a free rate or turn on **sync** and select a division. **offset** shifts both channels and **phase** shifts the right channel. **spin** separates their rates in free mode.
- turn on **filter** to isolate a band with **center** and **band**. add **bleed** for more of the original attack. **gain** trims the wet sound and **limit** lights when the stereo limiter catches a peak. turning **mix** down stops new excitation while the existing tail rings out.

drag across the body drawing to set **hit** horizontally and **listen** vertically. drag along the bottom to change only the strike position or along the left edge to change only the pickup position. double-click to reset the positions or press `escape` to cancel a drag. the drawing previews how the bodies ring.

## bond

![the bond device.](devices/hex.bond.png){.device}

put **bond** on a drum group or on main. start with **2:1**, a **10 ms** attack and **auto** release. lower **threshold** until the needle moves a few db on the loudest hits. the fading mark shows the deepest recent reduction. watch how far the needle returns toward zero before the next hit.

- both channels follow the louder peak. raise **ratio** for firmer compression and a tighter knee. use **range** to cap the reduction. slower **attack** lets more of the transient through.
- **auto** recovers quickly from short hits and more slowly after sustained sound. choose **sync** under **release** to set the recovery in beats with **division**. a time in seconds stays fixed when tempo changes.
- choose a sidechain track and turn on **ext**. **key gain** adjusts the external signal and **key mix** blends it with the original input for detection. turn on **eq** to filter the detector and **listen** to hear it. turn listen off to hear the compressed group again.
- **makeup** and **soft** shape the compressed signal before **mix** blends it with the dry input. **soft** lights on peaks that reach the soft knee. **over** lights when the device output reaches full scale. **2x** reduces aliasing and adds eleven frames of compensated delay. switching it changes timing, so it cannot be automated.

## shifter

![the shifter device.](devices/hex.shifter.png){.device}

changes pitch, shifts frequencies or ring modulates.
the **l** and **r** traces show the lfo depth on each channel. with **amount** at zero, a faint outline shows the selected wave behind the flat traces.

- **mode**: **pitch** transposes, **freq** moves every frequency by the same number of hertz and **ring** multiplies by a tone.
- **coarse** and **fine**: the amount.
- **win**: short for drums, long for smooth sounds.
- **wide**: applies **fine** in opposite directions on left and right.
- **delay**: repeats the shifted sound, with **time** and **fb**.
- **lfo** and **env fol**: move the shift.
- **tone**, **drive**, **out** and **dry/wet**.

## delay

![the delay device.](devices/hex.delay.png){.device}

echoes with separate times for left and right. the filter graph compares
**in** with the whole **out** signal, including the dry sound. watch the
repeats fade after the input stops.

- **time**: in milliseconds, or in sixteenths with **sync**. **↔** joins both sides.
- **feedback**: how many repeats.
- **ping pong**: repeats jump between the sides.
- **✱**: holds the current echo.
- **filter**: limits the range of the repeats.
- **lfo**: moves the time and the filter.
- **smoothing**: what you hear when the time changes.
- **dry/wet**.

## grain echo

![the grain echo device.](devices/hex.grain-echo.png){.device}

turns repeats into overlapping pieces of sound called grains. try it on a short drum loop.

- choose a note length under **grid**, or choose **free** and set **time** in milliseconds. **t** means triplet and **d** means dotted. the base delay goes up to three seconds.
- **size** sets the grain length. **pitch** transposes the grains in semitones. at very short delays, a grain pitched up may need to start later to have enough sound to play.
- **scatter** moves grains later by up to the displayed time. **drift** varies their pitch above and below your setting. **spread** moves individual grains left and right.
- **anchor** blends in a clean repeat at the base delay. turn it up to keep the beat clear as you increase **scatter**.
- **feedback** sends the blend through again. set **pitch** to +7 and lower **anchor** to hear the repeats climb.
- **mix** balances the original sound with the echoes. use 100% on a return.

## filter delay

![the filter delay device.](devices/hex.filter_delay.png){.device}

each column is a separate delay. click **left**, **l+r** or **right** to switch that tap on or off. the middle tap takes the average of both input channels.

read the three coloured rows together to see when the echoes line up. the marks show the first second, up to 64 repeats per tap. their height estimates the level of each repeat. the matching curves below show which frequencies each tap lets through, even while playback is stopped.

during playback, **in** and **out** compare the original sound with the mix of all three taps and the dry signal.

- **time** sets the delay in milliseconds. **feedback** controls how much of each repeat comes back.
- **freq** sets the centre of the band-pass filter. raise **filter q** to narrow the band.
- **level** and **pan** place each tap in the stereo mix.
- **dry** sets the level of the original sound across all three taps.

## reverb

![the reverb device.](devices/hex.reverb.png){.device}

places a sound in a room. the **input filter** graph shows the incoming
spectrum behind the filter curve. use it to choose what excites the room.

- **decay** and **size**: how long and how large.
- **predelay**: the gap before the reverb.
- **lo cut** and **hi cut**: filter the input.
- **high** and **low**: make those ranges fade sooner or later than the rest.
- **reflect** and **diffuse**: level of the early echoes and of the tail.
- **diffusion**, **scale** and **density**: how smooth the tail is.
- **spin** and **chorus**: movement.
- **freeze**: holds the tail. **cut** keeps new sound out of it.
- **stereo** and **dry/wet**.

## declick

![the declick device.](devices/hex.declick.png){.device}

repairs short clicks and leaves the rest alone.

- **sensitivity**: raise it until the clicks go. lower it if drum hits suffer.

## container

![the container device.](devices/hex.container.png){.device}

holds a chain of effects and blends it with the dry sound.

- **mix**: 100% is the chain, 0% the original.
- use **↳** on the header to add effects inside. native effects and plug-ins can be combined.

## external audio effect

![the external audio effect device.](devices/hex.external_audio_effect.png){.device}

send audio through a hardware processor and blend the return with the original signal. **saved ports** shows the send and return stored in the project, including their stereo channel pairs. a saved port may be disconnected. with no return signal, you hear only the dry share of the mix. at 100% wet the output is silent.

- adjust **send** and **return** in db. **dry/wet** sets the share of the return in the mix.
- enter the **hardware latency** in milliseconds and turn on **compensate** to account for the delay.
- keep **feedback guard** on to block the send and the wet signal if send and return address the same port and stereo pair.

# midi effects

midi effects change notes before they reach the instrument. they run from left to right, so a [chord](#chord) before an [arpeggiator](#arpeggiator) gives you an arpeggio of that chord.

## arpeggiator

![the arpeggiator device.](devices/hex.midi.arpeggiator.png){.device}

plays held notes one after another.

- **style**: up, down, up and down, down and up, or the order you played.
- **rate** and **gate**: speed and note length.
- **steps** and **dist**: repeat the pattern higher or lower.
- **retrig**: start the pattern again when you play after releasing all keys.

## chord

![the chord device.](devices/hex.midi.chord.png){.device}

adds up to six notes to every note you play.

- **shift**: the interval of each added note.
- **vel**: its loudness against the original.

## scale

![the scale device.](devices/hex.midi.scale.png){.device}

moves notes into a scale.

- **base**: the root.
- **degree map**: where each of the twelve notes goes, counted from the base. **off** removes it.
- **trans**: transposes the result.
- **lowest** and **range**: which incoming notes get through. the rest are dropped.

## pitch

![the pitch device.](devices/hex.midi.pitch.png){.device}

transposes notes.

- **pitch**: up to 48 semitones either way.
- **lowest** and **range**: which incoming notes get through. the rest are dropped.
- **mode**: clamp, drop or fold notes that end up beyond the midi range.

## random

![the random device.](devices/hex.midi.random.png){.device}

changes the pitch of notes by chance.

- **chance**: how often a note changes.
- **choices** and **scale**: how many steps there are and how large.
- **sign**: up, down or both.
- **seed**: another number gives another pattern.

## velocity

![the velocity device.](devices/hex.midi.velocity.png){.device}

reshapes how hard notes play.

- **mode**: **clip** limits velocities, **gate** drops notes outside the range and **fixed** gives every note the same one.
- **lowest** and **range**: the incoming velocities it uses.
- **out lo** and **out hi**: the velocities that come out. **fixed** uses **out hi**.
- **drive**: bends the curve toward louder or softer.

## note length

![the note length device.](devices/hex.midi.note_length.png){.device}

gives notes a new length.

- **mode**: time in milliseconds, or **sync** for note values.
- **time**, **sync** and **gate**: the new length.
- **trig**: start when a key goes down or when it comes up.
- **retrig**: let repeated notes overlap, or cut the previous one.

## cc control

![the cc control device.](devices/hex.midi.cc_control.png){.device}

sends two midi controllers from dials you can automate.

- **slot a** and **slot b**: controller number, value and limits.
- **ch**: midi channel.
- **slew**: smooths jumps.
- **conflict**: what happens when the same controller arrives from the clip.

## midi rack

![the midi rack device.](devices/hex.rack.midi.png){.device}

splits notes into two parallel branches. you cannot add effects to a branch yet.

- **bypass**: mutes a branch. branch 2 starts muted.

# modulators

modulators move device and mixer controls. each device holds up to 32 modulators.

1. click the wave button for modulators or the dial button for macros. click an empty **+** slot and choose a source.
2. click a slot to open its controls and see its targets. the slot and mapping icon show the live output.
3. click the **map** button for the output you want. drag a target control up or down to set the depth and direction. repeat for other targets.
4. click the mapping button again, press `escape` or close the strip to finish. the assignments stay in place.

adjust the target's own setting to change the base value. **depth** sets how far one assignment moves from that base. **scale** changes the strength of every assignment from the source. gain depths in db keep the same amount of movement as you change the base level.

switch individual routes off or remove them with **×**. one modulator can move another. sources that need neither notes nor audio can also reach other devices and the mixer. open **project → modulators** in the browser to find routes.

note-triggered sources need a device that receives notes. follower and audio rate need an audio effect. on compatible controls in sampler, vector, wavetable and dyadra, lfo and random can run **shared** across the instrument or **per note** for independent movement on overlapping notes.

## lfo

![the lfo device.](devices/hex.modulator.lfo.png){.device}

a repeating wave that moves one or more controls.

- choose sine, triangle, ramp or square. **phase** moves the starting point and **skew** changes the shape.
- set the rate in **hz** or **beats**. **free** runs continuously and **song** follows the arrangement position.
- where notes are available, **note** restarts the wave on each note and **random note** starts at a different phase.
- choose **bipolar** for movement around the base or **positive** for movement in one direction. **fade** brings the movement in gradually.
- switch between **shared** and **per note** on supported instruments.

## curve

![the curve device.](devices/hex.modulator.curve.png){.device}

draw a repeating modulation shape.

- click **edit curve** and drag to paint. the center is zero in **bipolar** mode and 0.5 in **positive** mode. choose **apply** or press `return` to keep the drawing.
- **cycle** runs from 1/16 to four bars. **duck**, **flat**, **invert** and **smooth** reshape the drawing.
- choose **beats**, **hz** or **khz** for timing, **pitch** to follow a note where available, or **hold** to stay at one position.
- set **phase** and choose free running, song alignment or an available note restart mode. use **swing** for uneven beat timing and **slew** to soften changes.

## steps

![the steps device.](devices/hex.modulator.steps.png){.device}

a sequence of values. drag the bars to set them.

- **steps** sets the length. choose forward, backward or ping pong for the direction.
- use **free** for a step time or **arrangement** for a beat division with **swing**.
- in free mode on a device that receives notes, choose **run**, **note restart**, **note random** or **note advance**. note advance moves one step per note.
- **phase** shifts the starting position. choose **positive** or **bipolar** for the output range.

## random

![the random device.](devices/hex.modulator.random-hold.png){.device}

picks a new value at regular intervals.

- set the rate in **hz** or **beats**. choose **free**, **song** or a note restart where available.
- raise **slew** to glide between values. choose **positive** or **bipolar** for the output range.
- **new seed** creates another sequence. the same seed repeats the same sequence.
- switch between **shared** and **per note** on supported instruments.

## ramp

![the ramp device.](devices/hex.modulator.ramp.png){.device}

starts a rising or falling movement when a note begins.

- **duration** sets the time and **curve** shapes the movement.
- choose **rising** or **falling**, then **one shot** or **loop**.

## adsr

![the adsr device.](devices/hex.modulator.adsr.png){.device}

an envelope that follows a held note.

- **pre-delay** waits before the attack. choose **ms** or **beats**.
- **attack** and **decay** lead to the **sustain** level. **release** sets how long the envelope takes to fall when you lift the key.
- choose **single trigger** to continue across overlapping notes or **retrigger** to start again.

## ahd on release

![the ahd on release device.](devices/hex.modulator.ahd-release.png){.device}

an envelope that starts when you release a note.

- **attack**, **hold** and **decay** set the three stages. adjust the attack and decay curves to change their shape.
- choose **single trigger** or **retrigger** for overlapping notes.

## follower

![the follower device.](devices/hex.modulator.envelope-follower.png){.device}

moves controls with the level of the sound entering the effect.

- **gain** adjusts the signal used for detection. choose **peak**, **mean** or **rms** to measure its level.
- **attack** sets how quickly the follower rises. **release** sets how quickly it falls.

## audio rate

![the audio rate device.](devices/hex.modulator.audio-rate.png){.device}

uses an audio waveform to move controls fast enough to create new tones.

- under **input**, choose **device input** or a track's post-fader signal. each audio rate slot can use a different track.
- **gain** adjusts the modulation signal. turn on **low-pass** and set the cutoff to remove high frequencies.
- **rectify** turns negative parts of the waveform positive.

## macro

![the macro device.](devices/hex.modulator.macro.png){.device}

one dial moves several controls together.

- set **value** to position the dial. set a different **depth** for each target.

## macro 4

![the macro 4 device.](devices/hex.modulator.macro-four.png){.device}

four independent dials share one slot.

- adjust each numbered value and use its own mapping button to assign targets.

## button

![the button device.](devices/hex.modulator.button.png){.device}

a switch that moves its targets between two settings.

- click **output on** or **output off** to change state. raise **smooth** to make the transition gradual.

## buttons

![the buttons device.](devices/hex.modulator.buttons.png){.device}

two independent switches share one slot.

- click a numbered switch to change its state. map each output separately. **smooth** sets the transition time for both.

## note counter

![the note counter device.](devices/hex.modulator.note-counter.png){.device}

moves through a sequence of positions as notes arrive.

- **steps** sets the number of positions and **increment** sets how far each note moves.
- **unipolar** moves up from zero. **bipolar** moves around zero.

## note snapshots

![the note snapshots device.](devices/hex.modulator.note-snapshots.png){.device}

give different keys their own sound. one slot stores all 128 midi keys and shares up to eight controls across them.

1. click a key, then move controls that accept modulation. hex stores offsets from the base sound. to use the computer keyboard, click **map notes** and hold a note while moving a control.
2. use **−** and **+** to switch octaves. click a marked key to adjust or **copy** its offsets. select another key and click **paste**. **clear** removes just the selected snapshot.
3. click **done mapping** or press `escape`. the latest mapped note sets the sound until you play another mapped note. use **glide** for smoother transitions.

the value beside a note name changes just that note. **depth** scales that control for all notes in the slot.

## math

![the math device.](devices/hex.modulator.math.png){.device}

combines two modulation signals.

- map other modulators to **a** and **b**. choose multiply, add, subtract, min or max under **operation**.

## mix

![the mix device.](devices/hex.modulator.mix.png){.device}

fades between two modulation signals.

- map other modulators to **a** and **b**. **blend** sets the balance between them.

# tuning

press `command+option+t` to open the tuning editor. a tuning is a set of pitches that repeats, usually every octave.

1. drag a pitch on the line to change it, or choose **just major** or **equal divisions** as a start.
2. play the built-in sound with your selected midi keyboard or the computer keys from `a` to `;`. while the tuning editor has focus, `s` plays the note between `w` and `e`. `z` and `x` change the computer keyboard octave.
3. click **enable tuning** to use it in the project. the tuning icon in the toolbar lights up.

- **snap ratios** pulls pitches to simple ratios.
- **root key** and **root hz** set the note and frequency the tuning starts from.
- **save** stores a tuning for other projects. **import** and **export** share it as a file.
- **broadcast mts** sends the tuning to plug-ins that support mts-esp.

# exporting

select the time you want, then press `command+shift+e`.

1. choose what to export: **main mix**, **selected tracks**, **shared returns** or **selected stems and shared returns**.
2. choose a format: wav in 16, 24 or 32-bit, or flac in 16 or 24-bit.
3. for a single file you can also choose a sample rate and a normalization level.
4. click **choose destination & export…**.

leave room at the end for reverb and delay to fade out. when you export stems, use the same range as the mix so that everything lines up.

when you save a project in its own hex folder, each completed export also goes into **exports** inside that folder. the copy keeps the format and sound of your export. repeated names get a number. if you export directly into **exports**, hex uses that file or stem folder in place.

only **main mix** updates the project preview. exporting selected tracks, returns or stems keeps the previous mix. if you choose that mix as the destination for a track export, choose another name to keep the preview intact.

if you replace a file, hex keeps the old one as a backup and shows where it is.

# settings

press `command+,`.

- **audio**: output and input device, sample rate, buffer size and monitoring. a smaller buffer reacts faster, a larger one is safer. click the sample rate in the toolbar and choose **restart audio engine** if the sound stops.
- **playback**: live mode and recording.
- **editing**: defaults for clips and tracks, silence removal, and **open most recent project on startup**.
- **midi & plug-ins**: controller, channel, mpe and [auto map](#controlling-a-device-from-midi).
- **appearance**: colors, interface size and waveform display. choose **save theme** to keep your colors.

# getting help

- **report an issue**: press `command+shift+r`. say what you did, what you expected and what happened. hex adds the version and the relevant part of the log, without private paths. if you are offline, the report is sent later.
- **log**: click **log** next to the version number. search, or pick a time and category, then select lines and choose **copy selection**.
- **changelog**: press `command+shift+l` to see what changed in every version.

# keyboard shortcuts

single-letter editing shortcuts give way to notes while the computer midi keyboard is on. shortcuts for clips, tracks, devices and notes depend on which area has focus.

## projects and windows

| action | shortcut |
| --- | --- |
| new project / open project | `command+n` / `command+o` |
| save / save as | `command+s` / `command+shift+s` |
| export | `command+shift+e` |
| undo / redo | `command+z` / `command+shift+z` |
| undo history | `command+option+z` |
| command palette | `command+/` or `command+shift+p` |
| search the project | `command+shift+f` |
| switch between arrangement and console | `tab` |
| show or hide the browser | `command+option+b` |
| tuning | `command+option+t` |
| settings | `command+,` |
| changelog | `command+shift+l` |
| report an issue | `command+shift+r` |
| submit the issue report | `command+return` |
| confirm / cancel a name change | `return` / `escape` |
| close an open panel or cancel a dialog | `escape` |
| full screen (windows only) | `f11` |
| close the window / quit | `command+w` / `command+q` |

## transport and recording

| action | shortcut |
| --- | --- |
| play or pause | `space` |
| stop or cancel a drag | `escape` |
| cut off tails and return to the beginning | press `escape` twice |
| record | backtick (`` ` ``) |
| arm another track | `command`-click its arm button |
| lock or unlock a record arm | `shift`-click its arm button |
| metronome | `command+k` or `§` |
| apply a metronome pattern / cancel | `return` / `escape` |
| loop on or off | `command+l` |
| loop the selection | `w` |
| set the start / end of the loop | `[` / `]` |
| move the selected scope bar one grid line earlier / later | `left` / `right` |
| move the selected scope bar forward / back by its length | `up` / `down` |
| deselect the scope bar | `escape` |
| lock the play start and play | `shift+space` |
| set the lock without playing | `option`-click or `option`-drag in the ruler |
| unlock the play start | `u` or `command+u` |
| computer midi keyboard | `m` |
| play notes | `a w e d f t g y h u j k o l p ;` |
| octave down / up while playing keys | `z` / `x` |
| velocity down / up while playing keys | `c` / `v` |
| capture midi / automation | `command+option+c` / `command+option+a` |
| isolate the selected track for rolling capture | `command+shift+i` |
| keep the rolling audio capture | `command+shift+k` |
| arm a track for sampling | `option`-click its arm button |
| switch between mix and reference | `shift+r` |
| pan a recorder or reference waveform | `shift`-scroll or middle-drag |
| move a reference loop | `shift`-drag inside it |
| adjust a recorded range without snapping | `shift`-drag |
| move or resize a recorded range in whole range lengths | `option`-drag inside it or on an edge |

## zoom and view

| action | shortcut |
| --- | --- |
| zoom to the selection or back | `z` |
| temporary close-up at the pointer | hold `shift+z` |
| fit the whole arrangement | `command+0` |
| zoom in | `command+=` or `command++` |
| zoom out | `command+-` |
| scroll left / right | `option+left` / `option+right` |
| taller waveforms | `command+option+=` or `command+option++` |
| shorter waveforms / reset | `command+option+-` / `command+option+0` |
| coarser / finer grid | `+` / `-` |
| snap to grid | `command+4` |
| show automation / all lanes in use | `a` / `shift+a` |
| compact tracks / reset track heights | `command+h` / `h` |
| focus selected scenes | `q` |

## track headers

| action | shortcut |
| --- | --- |
| add a track | `t` or `command+shift+t` |
| previous / next track | `up` / `down` |
| rename | `command+r` |
| solo only the selected tracks / add to the solo | `s` / `shift+s` |
| clear regular solos / lock solo | `option+s` / `shift+option+s` |
| mute | `\` |
| select all tracks | `command+a` |
| copy / cut / paste tracks | `command+c` / `command+x` / `command+v` |
| duplicate with clips | `d` or `command+d` |
| duplicate without clips | `shift+d` |
| group tracks | `g` |
| remove | `x`, `backspace` or `delete` |
| resize all tracks | `option`-drag a header's bottom edge |
| toggle the focal point brush / choose its type | tap `'` / hold `'` |

## clips and time

| action | shortcut |
| --- | --- |
| select all clips on the track | `command+a` |
| add a midi clip | `command+shift+m` |
| rename a clip | `command+r` |
| copy / cut / paste | `command+c` / `command+x` / `command+v` |
| paste at the audible playhead | `v` |
| paste over the selection | `command+y` |
| duplicate / create instance | `d` / `command+d` |
| make instance unique | `shift+i` |
| add one repeat | `shift+d` |
| delete | `x`, `backspace` or `delete` |
| split at the cursor | tap `e` |
| cut the clip under the pointer | hold `e` and click |
| cut without snapping | hold `e` and `command`-click |
| group / consolidate | `g` / `command+g` or `option+g` |
| regroup an audio loop | `shift+g` |
| reverse | `r` |
| activate or deactivate | `c` or `/` |
| move left / right | `left` / `right` |
| trim left / right | `shift+left` / `shift+right` |
| switch between object and time selection | `y` |
| select time anywhere | hold `2` and drag |
| draw a gain or velocity ramp | hold `3` and drag |
| draw gain or velocity freehand | hold `4` and drag |
| mute or unmute a span | hold `5` and drag |
| show fade handles | hold `f` |
| fit fades to a range or add default fades | `option+f` |
| fit fades only to a selected range | `command+option+f` |
| quantize a midi clip | `option+q` |
| ignore the grid | `command`-drag |
| align with nearby clips and locators | `shift`-drag the header |
| slide the contents of a clip | `command+option`-drag |
| repeat / stretch from the clip edge | `option`-drag / `shift`-drag the edge |

## whole song

| action | shortcut |
| --- | --- |
| copy / cut / insert time | `command+shift+c` / `command+shift+x` / `command+shift+v` |
| duplicate time | `command+shift+d` |
| delete time | `command+shift+backspace` or `command+shift+delete` |
| insert silence | `command+i` |
| add a locator | `i` |
| previous / next locator | `command+option+left` / `command+option+right` |
| place a bookmark | tap `l` |
| move or remove a bookmark | hold `l`, then drag or click |

## scenes and console

| action | shortcut |
| --- | --- |
| split a scene on main | `e` |
| create or merge scenes from a main selection | `g` |
| duplicate a main selection with its music | `command+d` |
| delete a main selection with its music | `backspace` or `delete` |
| cut / copy / paste scene markers in a main selection | `command+x` / `command+c` / `command+v` |
| move / copy a main selection without its music | drag / `option`-drag its top edge |
| rename a scene | `command+r` |
| copy / cut / paste arrangement scenes | `command+c` / `command+x` / `command+v` |
| duplicate selected arrangement scenes | `command+d` |
| loop a scene | hold `w` and click its play button |
| copy a scene | `option`-drag its header |
| move only the scene marker | `command+option`-drag its header |
| remove a marker and keep the music | `command+option+backspace` or `command+option+delete` |
| move between console cells | arrow keys |
| extend a console selection | `shift`-click |
| add or remove a console cell | `command`-click |
| select a rectangle starting on a clip | `command`-drag |
| duplicate console clips / create instances | `d` / `command+d` |
| clear selected console cells | `backspace` or `delete` |
| copy console clips to empty cells | `option`-drag |
| move clips with their device chains to new tracks | `option`-drag to a gap |
| launch the selected console clip, scene or group cell | `return` |
| record or finish the selected console cell | `shift`-`return` |
| stop the selected console track | `option`-`return` |
| cancel the selected console track’s queued action | `option`-`shift`-`return` |
| move a console scene earlier / later | `command+option+up` / `command+option+down` |
| previous / next console return header | `left` / `right` |
| mute the focused return | `\` |
| rename the focused return | `command+r` |
| change views while dragging clips or a console scene | `tab` |
| start dragging an arrangement scene to the console | `shift+option`-drag, then press `tab` |

## bounce shortcuts

| action | shortcut |
| --- | --- |
| bounce and mute the source / keep the source | `b` / `command+b` |
| bounce as one mixed file and mute / keep the source | `shift+b` / `command+shift+b` |
| merge the selected track headers into one track | `shift+b` |
| bounce by dragging / merge into an existing track | hold `b` / hold `shift+b` while dropping |
| paste as audio | `shift+v` |

## automation editing

| action | shortcut |
| --- | --- |
| switch selected points between steps and curves | `h` |
| simplify the selected range | `0` |
| snap a point's value while dragging | hold `s` or `shift+s` |
| ignore the time grid | `command`-drag |
| bend / straighten a device automation segment | `option`-drag / `option`-double-click |
| remove selected points | `backspace` or `delete` |
| copy / cut / paste | `command+c` / `command+x` / `command+v` |
| insert copied automation | `command+shift+v` |
| duplicate | `d` |
| add a locator | `i` |

## devices

| action | shortcut |
| --- | --- |
| previous / next device | `left` / `right` |
| select all devices on the track | `command+a` |
| copy / cut / paste | `command+c` / `command+x` / `command+v` |
| duplicate | `d` |
| copy to another position | `option`-drag the header |
| switch off or on | `/` |
| collapse / expand | `-` / `+` |
| switch between a and b / copy to the other | `'` / `;` |
| remove | `x` or `backspace` |
| adjust a dial in fine steps | `shift`-drag |
| previous / next item in the device picker | `up` / `down` |
| insert the chosen device / close the picker | `return` / `escape` |
| select a focused modulator for editing | `return` |
| next / previous modulator focus target | `tab` / `shift+tab` |
| start or stop assigning a focused mapping button | `return` or `space` |
| leave modulation mapping | `escape` |
| raise / lower a focused macro | `up` or `right` / `down` or `left` |
| toggle a focused button modulator | an arrow key |
| remove a focused modulator | `backspace` or `delete` |
| apply / cancel a curve drawing | `return` / `escape` |
| activate the focused vector section, power switch, options or routing | `return` |
| open vector routing settings | `option+return` on routing |
| previous / next vector routing | `up` or `left` / `down` or `right` |
| close vector routing | `escape` |
| switch selected eq bands off or on | `/` |
| remove a selected eq band | `x` or `backspace` |
| change an eq cut slope | `shift`-scroll |
| audition the mix bass cutoff with the headphones focused | hold `space` or `return` |
| adjust the cutoff while auditioning | arrow keys, with `shift` for fine steps |
| cancel the cutoff adjustment or an alloy body drag | `escape` |
| copy a drum rack pad to an empty key | `option`-drag |
| previous / next focused kiln tab | `left` / `right` |

## midi editor

| action | shortcut |
| --- | --- |
| toggle draw mode | `b` |
| select all notes | `command+a` |
| split all notes crossing the cursor | `e` |
| copy / cut / paste notes | `command+c` / `command+x` / `command+v` |
| select time starting over a note or velocity stem | hold `2` and drag |
| select notes with a rectangle | `command`-drag from empty space |
| add a rectangle to the selection | `command+shift`-drag from empty space |
| cancel a selection drag | `escape` |
| move selected notes or the cursor earlier / later | `left` / `right` |
| shorten / lengthen selected notes | `shift+left` / `shift+right` |
| move up / down a semitone | `up` / `down` |
| move up / down an octave | `shift+up` / `shift+down` |
| quantize | `q` |
| duplicate notes or a time selection | `d` |
| move a note off the grid and see its timing | `command`-drag |
| copy notes while dragging | `option`-drag |
| temporarily switch between melodic and pitch-locked drawing | hold `option` while drawing |
| mute or unmute notes | `c` or `/` |
| delete | `x`, `backspace` or `delete` |
| enter held notes or a rest in step input | `right` |
| move back one step in step input | `left` |

## audio event editor

click an event header to select it. drag selected headers to move events together. only their occupied destinations replace audio. drag below the headers to select time instead.

copy, cut, paste and delete affect selected events only. paste into the same clip to preserve the audio between them. select time to include the gaps. `command+y` restarts the copied pattern at each selected event and trims the last repeat at its edge.

right-click a selected header to edit all selected events. right-click inside a time selection to edit that interval, or outside it to target the event under the pointer. **split** uses the grid at the pointer or both ends of the selected time.

`g` groups events with the silence between them. if another event lies in the way, select it too or select the full interval. the outer clip stays in place.

| action | shortcut |
| --- | --- |
| select the whole event range | `command+a` |
| add or remove an event | `command`-click |
| extend the selection / add a span | `shift`-click / `command+shift`-click |
| switch between events and the time they span | `y` |
| group the selected events or time | `g` |
| split into events | `e` |
| reverse each event in place or mirror the selected time including gaps | `r` |
| move the selected events earlier / later | `left` / `right` |
| shorten / lengthen the selected event | `shift+left` / `shift+right` |
| loop / stretch from a header edge | `option`-drag / `shift`-drag |
| slide the sound inside the events | `command+option`-drag |
| adjust selected gains / adjust in fine steps | `option`-drag the gain strip / `shift+option`-drag |
| ignore the grid when dropping a sample | hold `command` |
| adjust a console sample boundary by one frame | hold `option` while adjusting |
| copy / cut / paste | `command+c` / `command+x` / `command+v` |
| insert copied events | `command+shift+v` |
| duplicate events with their spacing or duplicate time | `d` or `command+d` |
| repeat copied material inside each event or throughout the selected time | `command+y` |
| extend each event or selected time as a loop | `shift+d` |
| delete | `x`, `backspace` or `delete` |
| mute an event or selected time | `/` |
| add missing fades or fit fades to selected time | `option+f` |
| fit fades only to selected time | `command+option+f` |
| toggle snapping | `command+4` |
| zoom in / out | `command+=` or `command++` / `command+-` |
| fit the whole clip | `command+0` |
| scroll left / right | `option+left` / `option+right` |
| cancel a drag or clear the time selection | `escape` |

## browser

| action | shortcut |
| --- | --- |
| search | `command+f` |
| clear the search | `escape` |
| previous / next item | `up` / `down` |
| listen / close a folder | `right` / `left` |
| activate a search result or insert a sample during playback | `return` |
| random visible sample / include subfolders | `r` / `command+option+r` |
| rename | `command+r` |
| duplicate a file or folder | `command+d` |
| copy / paste files and folders | `command+c` / `command+v` |
| mark a sample / place it on the selected track | `c` / `v` |
| raise / lower the rating | `+` / `-` |
| keep / cancel a sample replacement | `return` / `escape` |
| save an arrangement audio clip as a wav | `option`-drag to a folder |

## clip variations

| action | shortcut |
| --- | --- |
| roll another variation | `r` |
| play or pause | `space` |
| keep / cancel the variation | `return` / `escape` |

## text, values and menus

| action | shortcut |
| --- | --- |
| move the cursor | `left` / `right` |
| extend the selection | `shift+left` / `shift+right` |
| go to the start / end | `home` / `end` |
| go to the start / end of a text field | `command+left` / `command+right` |
| select all | `command+a` |
| copy / cut / paste | `command+c` / `command+x` / `command+v` |
| delete backward / forward | `backspace` / `delete` |
| raise / lower a value | `up` / `down` |
| adjust a value in fine steps | `shift+up` / `shift+down` |
| adjust in fine steps where supported | `command+up` / `command+down` |
| accept / cancel a value | `return` / `escape` |
| open a selector or accept a choice | `return` |
| previous / next choice | `up` / `down` |
| close a selector without changing it | `escape` |

# what's new in hex

## what's new in 0.1.14

### highlights

- record a console jam into editable arrangement clips. launches, stops and control moves follow the timing you heard.
- arm a track and click **●** in an empty console cell to record audio or midi. click again to loop the new clip immediately.
- switch between **steps** and **piano roll** to paint a rhythm and edit its individual notes.
- capture a groove from a clip and link other midi clips and audio events to it. edit the shared timing and accents or commit them to the clips.
- save editable clips and whole tracks in the browser, audition their previews and drag them into another song.
- use an arrangement or console scene as the metronome. save the project to keep the captured sound and timing.

### instruments and effects

- **alloy** makes incoming sounds ring through two coupled resonators. drag the body drawing to change where you strike and listen.
- **bond** compresses a stereo bus with linked channels, a gain-reduction needle, sidechain filtering and tempo-synced release.
- **grain echo** breaks repeats into pitched grains. use scatter, drift and spread for variation or anchor to keep the beat clear.
- **wave bank** moves a pattern across 16 frequency bands per stereo channel. watch the applied gains as curves or bars.
- drop samples, native instruments or vst3 instruments onto drum rack pads. each loaded pad gets its own console channel and device chain.
- move, swap or copy drum rack pad channels with their nested effects. change the note a pad plays without moving its key.
- edit sampler envelopes against the actual playback region. the waveform shows playback time, loop duration and crossfade length.

### modulation

- select a modulator to open its controls and watch its output. use the separate mapping button to assign targets.
- adjust **scale** to change all assignments from one modulator while keeping their individual depths.
- switch lfo and random between shared and per-note movement on compatible sampler, vector, wavetable and dyadra controls.
- shape lfo movement with phase, skew, polarity and fade. restart it from notes or align it with the song.
- choose a separate post-fader track input for each audio rate modulator. shape the signal with gain, low-pass filtering and rectification.
- store offsets for all 128 midi keys in one note snapshots slot. copy settings between keys and glide between sounds.

### console and scenes

- select a block of console cells, add individual clips and move, duplicate or delete the selection together.
- drag console clips between columns or press `tab` to place them on arrangement tracks. drop in a gap to create tracks.
- edit console audio in the full clip editor. keep event edits, fades, gain and warp settings when moving between views.
- click **↩** on an arrangement track header to return just that track from the console.
- launch a scene inside one group while other tracks keep playing.
- choose **random clip from the pool** under **follow with…** on several clips to vary a part.
- recall mixer and effect values with a scene. move continuous controls to their stored settings over 1–64 bars.
- duplicate or delete a scene range on main together with its clips, automation and tempo. copied scenes stay separate.
- switch views with `tab` to bring the selected track into view. group outlines show which tracks belong together.

### arrangement and clip editing

- double-click the arrangement ruler during playback to queue a jump at the next launch boundary.
- use **detect bpm** to review a recording's tempo and first beat before applying warp.
- drag a browser sample directly into the audio event editor to add a new event.
- select separated audio events and move, reverse, duplicate or edit their gain together without changing the gaps.
- normalize selected clips or events into separate project samples in one undoable edit. the original files stay untouched.
- click **fold** to show only the pitches in the clip or the loaded pads of a drum rack.
- choose **set start here** in a clip ruler menu to start at the cursor. use **follow scope bar** to keep the start with the clip loop.
- move a clip between tracks and snap it back to its original start, even if it was off the grid.
- `option`-drag a clip into a gap to move it onto a new track with a copy of its devices.

### recording and playback

- record one midi track and one audio track together. `command`-click the second arm button to add it.
- record audio from another track, including an instrument you play live.
- watch the waveform grow on the arrangement lane or in the sample recorder as you record.
- record through loop boundaries and keep earlier audio passes in the source file.
- switch an existing arrangement loop on or off during audio, midi or automation recording.
- stop the transport to release record arms. `shift`-click an arm button to keep it armed through stops.
- select tracks, browse, mix, mute and solo during a take without changing its destination.
- insert, bypass or remove effects during recording while keeping the take aligned.
- continue an automation pass across device and parameter changes. latch keeps writing the last value after release.
- zoom, pan, audition and adjust loops directly on recorded and reference waveforms.

### browser, mixing and insight

- create, rename, move, duplicate, copy and paste files and folders in the browser.
- drop a sample or saved track onto an arrangement group lane to create a track inside it.
- keep completed exports in the project's **exports** folder and audition the latest main mix from the projects browser.
- watch the last ten seconds of the mix in **spectrogram**. pop it out into a separate window.
- turn on **highlight** in the insight waveform to see the selected track's contribution.
- use `s` to solo selected tracks from other panels. `option`-click **s** or click its left strip to lock the solo.
- bounce selected clips with the audio they receive from other tracks.

### fixes and stability

- keep playback moving while editing notes, changing sampler sounds or adjusting clip fades and gain.
- delete a clip after stopping without waiting for a plug-in to finish preparing for monitoring.
- keep waveforms visible while sliding or panning edited audio and show every repeated copy.
- retain earlier automation outside the last recorded loop pass.
- keep plug-ins playing more reliably when opening their editors, removing tracks or restoring an audio output.
- retain tuning pitch changes after releasing the pointer.
