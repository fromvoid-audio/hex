# Hex UI style guide

Apply these conventions to sketches, prototypes and native UI. Start with the
closest existing Hex control and the relevant [design brief](README.md).
Use the shared widget as the visual reference when drawing a proposal.

## Sliders are plain filled rectangles

Draw one square-cornered field. A solid, full-height rectangle shows the
amount, with the editable value and unit inside the field. The end of the fill
is the position indicator. Leave out separate handles, thin tracks, rounded
caps, tick dots, gradients and shadows.

- For a unipolar range, fill from the left edge to the current value.
- For a bipolar range, fill from the center toward the value. At neutral the
  fill disappears. The shared widget can show a fine center mark.
- Keep the value legible over both the filled and empty parts. Preserve the
  full hit area even when the visible field is compact.

In the Mix modulator, look at the three fields on the right. Inputs A and B
fill from the center. Blend fills from the left. At 50% the filled area of
Blend covers the left half of the field.

![Mix modulator with rectangular fields at 0, 100 and 50 percent](../manual/devices/hex.modulator.mix.png)

Use [NumericControlPresentation](../../crates/hex-widgets/src/numeric_control.rs).
`FilledSlider`, `CompactSlider` and `LabeledSlider` share the
[filled field](../../crates/hex-widgets/src/numeric_control/render/elements.rs).
Choose the surrounding [layout](../../crates/hex-widgets/src/numeric_control/render.rs)
to fit the row. See the [modulator fields](../../crates/hex-ui/src/editor/device_panel/modulators/panel/field.rs)
for a working example. A compact vertical strip uses `FilledVerticalSlider`.
The Console's dedicated `MixerFader` belongs to the mixer.

## Choose the control by the task

| What the musician needs | Use |
| --- | --- |
| Adjust a few prominent continuous parameters | Shared [dials](../../crates/hex-widgets/src/dial.rs) with aligned labels and readable values. Give balance a clear center. |
| Compare several amounts in a tight space | Aligned rectangular sliders with consistent widths and units. |
| Set an exact value beside a related control | An inline numeric field, such as a cutoff beside its audition button. |
| See a switch state or choose a mode | A toggle with a clear active state or a selector with a visible arrow. Keep the current choice visible. |
| Understand a spatial or time relationship | A compact graphic when its shape explains the setting. Keep the exact value visible. |

For example, a stereo width graphic can open as width increases. Gain and
balance can stay as compact knobs beside each other. A graphic of a setting
should be distinguishable from a live meter. Follow the
[visible modulation rules](modulation-brief.md) when a setting moves.

## Compose the panel

- Group controls people use together. Use alignment and a small gap first.
  Add a heading or divider only when it clarifies a real distinction.
- Keep the [device host](device-host-brief.md) at 200 px high. Start inside
  the existing width. Give space to the main task and keep related secondary
  controls directly accessible. Avoid growing the device to repeat a graphic.
- Use the [shared theme](../../crates/hex-ui-kit/src/theme/mod.rs) and bundled
  Ioskeley Mono. Use lowercase for Hex labels and preserve user text, paths
  and identifiers. Use theme roles for text, quiet labels, fills and accents.
  Keep focus and active state clear through shape or text as well as color.
- Keep positions stable across modes. Preserve shared drag, fine adjustment,
  numeric entry, reset and keyboard behavior. Give icons accessible names
  and concise tooltips.

## Review at actual size

1. Compare the proposal with an existing Hex panel at 1×. Check the footprint,
   alignment, hit areas and whether controls read as a group without headings.
2. Try minimum, neutral, maximum and the longest formatted value. Check units,
   negative signs and alternate modes for clipping or movement.
3. Check focus, disabled, active and modulated states where applicable. Verify
   that a slider still reads as a single filled rectangle in every state.
