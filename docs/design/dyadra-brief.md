# dyadra

Dyadra is a two-layer macro synthesizer for building sounds whose parts move
together. It follows the [hex overview](../../README.md) and [device host](device-host-brief.md).
The [Live 12 instrument reference](https://www.ableton.com/en/live-manual/12/live-instrument-reference/#meld)
defines the musical scope. The algorithms, controls and sounds are original.
This brief describes the intended instrument.

## Build a sound

Start with a solid low note on a. Bring in a second texture on b. Keep both
rows visible in the 200 px strip, with power, pitch, model, two named sound
controls, filter, tone, pan and level aligned vertically. Choose models
from the picker. Changing a model updates its two control labels in place.
Power and selection have separate targets.

Select a section to open its detail to the right. Keep the corresponding
curve from the other layer faintly visible and draw the selected curve in
front. Link matching envelopes to edit both layers together. Opening, closing
or moving focus between sections must leave the sound untouched.

## Make the layers interact

Use hex’s device modulators for motion shared by a chord. Map one lfo to
both cutoffs, set opposite depths and hear the balance shift. Keep the two
sound rows available while assigning sources. Shared macros and automation
use the same parameter controls as other hex instruments.

Open voice in one click for movement inside each note. Choose a receiving
layer and destination, then set signed depths from the local sources,
expression or the other layer. Keep the raw and processed first lfo
independent. Expand the matrix only for an overview or a batch edit.
Retain the destination when returning to voice.

Use project tuning for key frequencies and patch root and mode for scale
steps. Group voice count, stacking, spread, phase and glide under play.
Keep drive, limiting and output beside the page controls while shaping
either layer. Use shared keyboard focus, exact value entry and one undo
step per gesture throughout.
