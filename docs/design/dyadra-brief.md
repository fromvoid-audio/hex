# dyadra

Dyadra is a two-layer macro synthesizer for building sounds whose parts move
together. It follows the [hex overview](../../README.md) and [device host](device-host-brief.md).
The [Live 12 instrument reference](https://www.ableton.com/en/live-manual/12/live-instrument-reference/#meld)
defines the musical scope. The algorithms, controls and sounds are original.
This brief describes the intended instrument.

## Build a sound

Start with a solid low note on a. Bring in a second texture on b. Keep both
rows visible in the 200 px strip, with power, pitch, model, two named sound
controls, filter, tone, pan and level aligned vertically. Step through models
with arrows or open the picker. Changing a model updates its two control
labels in place. Power and selection have separate targets.

Select a section to open its detail to the right. Keep the corresponding
curve from the other layer faintly visible and draw the selected curve in
front. Link matching envelopes to edit both layers together. Opening, closing
or moving focus between sections must leave the sound untouched.

## Make the layers interact

Select any destination to see its incoming modulation. For example, choose
the width of a, then raise the depth of b’s processed first lfo. Show the
source layer, signed depth and resulting range together. Keep the raw lfo
available independently. Expand to see the whole matrix, including per-note
expression. Return to the destination without losing the selection.

Use project tuning for scale steps and show whether pitch changes are in
degrees or semitones. Keep voice count, stacking, spread, glide, drive,
limiting and output reachable while shaping either layer. Use shared keyboard
focus, exact value entry and one undo step per gesture throughout.
