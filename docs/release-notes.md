# what's new in hex

notes for earlier releases. the latest release is described in the [manual](manual/manual.md).

## what's new in 0.1.13

### highlights

- put an instrument on a group and play it from the midi tracks inside. keep a bass line and its fills on separate tracks while you shape their sound together.
- click **terrain** beside the spectrum to compare a reference passage with your live mix. hover over a peak to read its time, frequency and level.
- click **+▶** in the console to save the playing clips as a new, independent scene.
- select track headers and press `shift+b` to replace the tracks with one audio track. find the originals in **bounced tracks** in the project folder.

### changes to older projects

- projects open without multisample, subtractive, fm4, sine and channel eq. hex lists affected tracks and asks before overwriting. choose **save as** to keep the original file.
- eq8 opens as eq. check moving shelves and modulated filter types, which can sound different.
- tracks that shared an instrument now open together in a group with that instrument.

### console and arrangement

- right-click a clip to toggle **loop**. see its position, repeats and launch countdown.
- choose **follow with…** to play another clip on the same track after a set number of passes.
- right-click a console scene to launch the next row after a set number of bars.
- select time below scene headers on **main** to cut, copy, paste, duplicate, delete, split or move scenes while leaving the music in place.
- `command`-drag a piano roll note off the grid to see how early or late it starts.

### devices and mixing

- draw automation for a group device on individual tracks inside the group. the group lane shows how the offsets add up.
- open terrain beside the spectrum with **pop out**. switch between **crest** and **shaded**.
- see the frequencies selected for listening in insight highlighted on the eq graph.
- switch **three band eq** between gentle tone adjustments and split bands with kill switches.
- set multiband dynamics thresholds against recent levels and read the gain change for each band. solo, mute or bypass bands independently.
- drag a track header onto **sidechain** in compressor to make it respond to that track.
- hold the headphones in mix to hear the bass while you adjust the cutoff. full mono suspends bass mono and its preview.
- preview the bass tuning in drum bus and follow recent peaks on its display.
- find the bitcrusher under **crush** and the modulated delay under **fray**.

### fixes and stability

- change the pitch of long warped clips more reliably.
- keep recorded automation while the audio engine applies the previous edit.
- recover playback when a render worker stalls or a group effect tail holds up an edit.
- keep bounced originals recoverable if **save as** cannot finish transferring them.
- prevent a merged bounce from silently losing return sends on tracks inside a group.

## what's new in 0.1.12

### highlights

- hold `e` and click to cut arrangement clips under the pointer. release `e` to finish.
- press `shift+space` to lock the play start and play from it, even during playback. press `u` to unlock it.
- click **replace** on sampler and use `up` and `down` in the browser to hear samples with your pattern. `return` keeps the choice and `escape` restores the original.
- select a modulator to highlight its targets. device controls, curves, envelopes and mixer controls show live modulation.
- record from the computer keyboard or a midi keyboard connected while hex is open.

### instruments and effects

- new samplers start in **one-shot** with **trigger**, immediate attack and full sustain. short notes play the full sample.
- hear sampler changes, including pitch adjustments, while dragging controls during playback.
- duplicate scenes and undo edits without interrupting sampler notes or retriggering finished hits.
- keep console midi loops playing through long vector releases.
- vector uses less processing when voices are idle or only one operator is audible.
- build longer native effect chains with less memory.
- duplicate tracks containing several vst3 plug-ins more quickly.

### arrangement and editing

- drag below scene headers on **main** to select scene time alone. press `g` to create a scene in a gap or merge selected scenes.
- drag either beat ruler to select time across every track, including hidden tracks.
- see bars, beats and subdivisions more clearly. the adaptive grid follows bar boundaries when zoomed out in 3/4, 6/8 and 7/8.
- split close to a clip edge. hex removes pieces shorter than a 1/128 note and keeps the original if every piece would be too short.
- keep the remaining shape of a fade when a split or overlap cuts through it.
- see the waveform while resizing an audio clip and preview the contents while moving a time selection.
- drag clips from the full visible header at any track height.
- tap `v` to place a sample at the audible playhead before input quantization. repeated pastes also work with streamed project samples.
- keep short audio edges and the last hit when grouping a time selection.
- keep the longer tail when pitching down unwarped audio.
- see waveforms for audio streamed from disk.
- edit pitch on **beats** clips with many transients.
- keep trimmed midi notes playable when duplicating arrangement scenes.
- edit midi velocities and clip loops without interrupting arrangement playback.
- press `i` to add a locator in automation view.

### recording, automation and mixing

- record successive midi takes without losing monitored input between passes.
- adjust device controls while recording midi.
- save the **touch** or **latch** automation recording mode with each project.
- draw straight device automation ramps and bend them into smooth curves that match playback.
- use more device automation lanes and staggered vst3 curves in large projects.
- preview vst3 automation drags without repeatedly restarting playback.
- hear less crackle while dragging native effect automation.
- keep automated plug-ins running while moving a loop range, whether looping is on or off.
- distinguish groups from individual tracks more easily in the console.
- use track clipboard shortcuts and `tab` from console track headers.

### fixes and stability

- restore saved vst3 instances when reopening projects with automation.
- reopen projects containing long texture warps.
- recover pending edits after a plug-in tail blocks an audio update.
- restore paused sampler notes after a latency change in the console.
- keep clip edits responsive in arrangements with tempo-following loops.
- reduce interruptions when audio starts on macos, including the first playback buffer with latency compensation.
- see audio device overload counts, their timing and details about late audio callbacks in copied performance reports.
- use ctrl shortcuts and alt gestures again on windows.
- read the revised manual online with each release.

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

- **6 new native audio effects**: `shifter` (pitch/frequency/ring-mod shifter with delay, lfo, and envelope follower), `eq three` (linkwitz-riley 3-band dj isolator), `channel eq` (3-band musical channel strip), `crush` (sample-rate reducer and bitcrusher), `fray` (noise or sine modulation of a short delay), and `phaser-flanger` (multi-mode phaser/flanger/doubler).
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
