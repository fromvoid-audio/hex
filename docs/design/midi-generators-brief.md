# MIDI clip generators

From a MIDI clip, try a phrase while the track plays. Keep shaping it over the loop or turn it into ordinary, editable notes. This brief follows the [Hex overview](../../README.md) and [UI style guide](ui-style-guide.md).

## Working surface

In the note editor, **generate** opens a chooser. **steps** continues to edit the clip's own notes. The chosen generator opens in a separate native window tied to the clip. Closing the window keeps the sound. Reopening it brings back the controls. Keep the clip name, generator choice, timing, recording state and **bake midi** visible. Give the middle of the window to the musical gesture.

- **rail** plays a row of up to sixteen pitches. Draw a contour, leave rests and shorten the cycle to move the accents against the bar.
- **orbit** spreads a number of pulses over a cycle. Rotate the pattern against the beat without changing the pulse count. Show where the hits land relative to the first step.
- **drift** takes a repeatable walk through the minor scale. Change the range to open up the melody, density to leave space and seed to find a different path. The same seed and moves yield the same notes after a seek or reopen.

One generator plays per clip. Root, division, gate and velocity have the same meaning across all three. Keep exact values visible. Use the same clock as the clip, including its start and loop markers. A generator makes MIDI for the track's existing instrument.

## Keep the performance

Draw generated gates with a translucent fill and a distinct outline behind solid editable notes. Leave grey reference notes recognizable. Selecting, deleting or moving ordinary notes cannot select ghosts. Wherever an authored note occupies the same pitch and time, omit the conflicting ghost, even if the authored note is muted. This protects existing gates, velocity and expression when baking.

Record control moves in source beats. Each move holds until the next change of that control. A loop reads the same moves again. The controls and ghosts follow the performance. Editing a sound stays separate from recording incoming MIDI.

**bake midi** keeps the displayed gates and removes their live generator together. Undo restores the live phrase with its moves. Starting another generator layers it over the kept notes. Baking shared material needs an explicit choice of scope so a change cannot unexpectedly reach other instances.
