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

- One control: `modulators::target_overlay`.
- A display drawn from a whole device: `modulators::live::modulated_state`
  returns the device state as modulated right now. Build the display's live
  layer from it on each meter tick and update only that display's own view.
- Selection: `modulators::affected_parameters` and `affected_color`.

## Checked on 2026-12-25

Follow modulation:

- Knobs, sliders and number fields of all native devices, and Sampler fields
- VST3 parameter controls
- Curve and nodes of both EQ devices

Gaps for modulated controls:

- Mixer controls: track gain and pan, sends, return gain and main gain. They
  mark a selected modulator's targets but do not move.
- Any control modulated from another device
- Host input and output trim
- Drum pad sampler fields, if a pad can be modulated

Gaps for displays, each drawn from the user's settings only:

- Filter curve, Compressor curve, Gate thresholds
- Overdrive and Delay filter graphs, Operator filter and envelopes
- Saturator, Peak, Kiln and Rattle shapes
- Auto Pan and Shifter LFO shapes, Reverb plots
- Wavetable graphs, Dyadra envelopes, Sampler overview and envelope
