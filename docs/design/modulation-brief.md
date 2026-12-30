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

## Source controls and displays

Clicking a slot selects its settings. The arrow arms mapping for one output.
Closing the strip ends mapping. With no source selected the settings area is
empty. Keep the parameter's own setting editable throughout. Depth belongs to
each route, in the destination's units where supported. Scale from 0 to 1
multiplies all of a source's routes. For example, a positive 10 dB movement
at scale 0.5 takes a −20 dB base up to −15 dB.

The slot and detail view read the same committed levels and positions. The
arrow shows the signed level after scale. The drawn shape stays visible when
a source is disabled. A source that needs notes is available only where it
can receive note events. For a per-note source the meter follows the latest
note while the instrument computes movement separately for each voice.

| Source | Controls and behavior | Display |
| --- | --- | --- |
| LFO | Sine, triangle, ramp, square. Rate in Hz or beats per cycle, phase, skew, polarity and fade. Free, song, note or random note start. Shared or per note. | Shaped cycle, start and live position |
| Random | Seed, rate in Hz or beats per cycle, polarity and slew from 0 to 100%. Free, song or note start. Shared or per note. | First eight seeded holds at rest. Measured level history and cycle progress during playback |
| Curve | Draw 65 points. Beats, Hz, kHz, note pitch or hold. Phase, polarity, smoothing, start mode and song swing where applicable. | Drawing and live position |
| Steps | 1–16 levels, direction, time division, phase, polarity and swing. Run, restart, random start or advance on a note where supported. | Pattern and current step |
| Audio Rate | Device input or a routed track, gain from −36 to +36 dB, low-pass cutoff from 20 Hz to 20 kHz and rectification. | Signed or positive level history |
| Follower | Local input gain, peak, mean or RMS response, attack and release up to 10 seconds. | Positive level history |
| ADSR | Pre-delay in milliseconds or beats, attack, decay, sustain, release and single trigger or retrigger. | Current stage and level including pre-delay |
| AHD on release | Attack, hold, decay, rise and fall curves, single trigger or retrigger. Starts at note release. | Current stage and level |
| Ramp | Duration, shape, rise or fall, one shot or loop. Starts with a note. | Curve and live position |
| Macro | Single value from 0 to 100%. | One level |
| Macro-4 | Four independent values from 0 to 100%. | Four levels |
| Button | On or off and transition smoothing. | One level |
| Buttons | Two independent switches with smoothing. | Two levels |
| Math | Two signed inputs. Multiply, add, subtract, minimum or maximum. | Signed result |
| Mix | Two signed inputs with a 0 to 100% blend. | Signed result |
| Note Counter | 2–128 positions, increment from 1 to 128 and polarity. | Active position |
| Note Snapshots | Up to 128 notes with eight signed values each, capture and glide up to 2 seconds. | Eight levels and active key |

The 48-point histories show the latest meter readings at display refresh
speed. They cannot resolve individual audio cycles at high rates. Identical
repaints with a frozen clock add nothing. Discard old levels on loss of the
audible source or a backwards jump in its performance clock.

A per-note source can target compatible local instrument controls. Shared
destinations and incoming shared rate assignments must be removed before
that choice is available. The destination picker, mapping overlays and edit
handler use the same eligibility rules as audio preparation.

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
