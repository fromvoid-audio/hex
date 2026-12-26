# Visible modulation

## Rule

Whatever a modulator moves must visibly move on screen.

- Every control and every display drawn from a modulated value follows the
  value being heard. This covers knobs, sliders, number fields, curves, nodes,
  handles, envelopes, previews and mixer controls.
- The user's own setting stays visible and is what a drag edits. Live movement
  is drawn on top of it, in the modulator's color. It never creates an edit.
- Selecting a modulator marks everything it affects in one distinct color.
  Controls it could reach but does not are only faintly outlined.
- Movement is drawn only while modulated sound is audible.

A new control or display is not finished until it meets this rule. Changes to a
listed gap update this page.

## How

- One control: `modulators::target_overlay`, or `mixer_target_overlay` for the
  mixer. Both include modulators on other devices.
- A display drawn from a whole device: `modulators::live_shape`. Use `overlay`
  or `placed` for a drawn shape and `follow_graph` for a `ResponseGraph`. Both
  take one function from device state to picture, and update only their own view.
- Selection: `modulators::affected_parameters` and `affected_color`.

## Checked on 2026-12-25

Follow modulation:

- Knobs, sliders and number fields of all native devices, and Sampler fields
- VST3 parameter controls
- Curve and nodes of both EQ devices

- Mixer controls: track gain and pan, sends, return gain and main gain
- Any of these controls when the modulator is on another device

Not shown on a control of their own: host input and output trim. Their movement
is drawn on the assignment row in the modulator panel.

Not checked: drum pad sampler fields, if a pad can be modulated at all.

Displays with a setting that can be modulated draw the audible shape over the
user's own:

- Filter, Compressor, Gate, Overdrive, Saturator, Kiln and Rattle
- Auto Pan and Shifter LFO shapes, Chorus delay voices, Reverb decay
- Filter Delay repeats and filter bands
- Fray modulation band, Phaser–Flanger sweep or spacing and Three Band EQ response or splits
- Crush sample holds and reduced levels
- Vector filter, envelopes and LFO
- Wavetable graphs, Dyadra envelopes, Sampler region and envelope

No modulator can be assigned to the settings behind the Clipper and Transient
Shaper shapes, the Delay filter, the Reverb input filter and the Vector
harmonics, so those displays have nothing to follow. The Drum Bus bass preview
follows Tune, Snap and Decay during edits and Arrangement automation. These
three parameters do not accept modulator assignments.

Gaps for displays: none.
