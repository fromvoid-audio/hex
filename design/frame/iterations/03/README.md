# hex UI iteration 3

Accepted by the user on 8 October 2026. The approved layout is the visual
reference for subsequent native GPUI implementation. Frame revision: hex-layout-r70.

The editable project retains the approved geometry. Example labels were
updated after review. The manifest covers the retained files.

## Reference files

- `hex.frame.json`: portable editable Frame project, including view states.
- `theme-palette.json` and `theme-palette.png`: theme tokens and color board.
- `clip-colors.json`: custom color picker with at most 64 user-saved swatches.
- `review.json`: zero reported visual issues; eight prototype scenarios passed.
- `manifest.json`: revision identity and SHA-256 hashes of saved source/artifacts.

## Native implementation handoff

Preserve the compact Arrangement/Session composition, contiguous panels, small
controls, dark dividers and individual darker tag rectangles. Use warm charcoal
backgrounds (#2a2828), surfaces (#2f2d2d), wells (#242222), muted off-white text
(#c3c5c0), primary orange (#f06449), secondary cyan (#70e8e3), and tertiary soft
violet (#9994bd). Clearer blue (#719cce) supports parameters. Strawberry is removed.
Use a faint orange fill and a thin orange left marker for library selection.
Concept clips use harmonious gray (#454c49); user colors are independent of theme.
All app-owned text remains lowercase through hex-ui's text helper, using bundled
Ioskeley Mono. Preserve existing native capabilities and canonical command/state
boundaries; JS/HTML are design tooling only.

Meters use opaque continuous stereo bars, orange upper regions and red peaks,
with peak markers. Prototype levels are static simulation; the visual thresholds
are not calibrated dB values. Native metering should use real telemetry and a
separately defined scale. Play/Stop visibility is illustrative design behavior.

Routing, sends, device and clip editing controls are visual references, not evidence
of implemented functionality. Do not add decorative native controls that pretend
to work. Native implementation requires a scoped behavior mapping and rendered
window checks; this acceptance does not establish native parity, accessibility,
small-window behavior, audio behavior or user-swatch persistence.

Iteration 3 is the current implementation reference, accepted 8 October 2026.
It supersedes iteration 2's colors and adds the Arrangement time-selection state.
Iteration 2 remains preserved in its own folder.

Time selection spans three adjacent lanes from bar 33 to bar 65, with translucent
cyan fill, strong range edges and an aligned ruler strip. This is visual selection
artwork; native drag and range-editing behavior require separate implementation.

Keep this snapshot unchanged when iterating. Future designs should receive a new
iteration folder; the working files in design/frame may continue evolving.

## State views

Import the [editable project](hex.frame.json) and choose a state at 1900 × 1120.
Arrangement and Session each have stopped and playing states. Open the custom clip color picker in Session. Arrangement also includes a time selection.
