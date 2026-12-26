# Kiln

Kiln is a native effect for producers shaping the attack, body and stereo image
of a sound. It follows the [Hex overview](../../README.md) and
[shared device host](device-host-brief.md). Show the signal path first so
a musician can choose what to shape, then compare active stages while a loop plays.

## Working from left to right

Put all six routings within one click. Show the selected path above them
and name each stage by its role. Bands
assigns A, B and C to lows, mids and highs. Serial chains them, parallel
averages them, and mid/side sends the centre and difference through A and B
before processing the reconstructed stereo signal with C. Loop puts C in
the return path around B. Dim C when the return is off unless the user solos
it. Single gives A a larger graph and shows all of A’s controls at once.
Preserve the other stages and the selected tab when the routing changes.

Carry Hex’s orange, cyan and violet element colors through the routing
line, stage names, curves and tab letters for A, B and C respectively.
Keep each letter and role readable when colors coincide. Preserve the
modulator’s own color on the moving trace and the shared control states.

In the three-stage routes, keep the shape menus and graphs in place. The selected tab
changes the controls below all three graphs together. Drive pairs drive and
bias. Filter groups type, cutoff and resonance. Motion pairs the dry key with
its signed effect on drive. Balance pairs the local blend and level. Remember
the view per device. Mark a tab with the relevant stage letters when settings
depart from defaults or have automation or modulation assignments. Keep a
direct path back to those controls even when the signal is silent.

Put Solo and Mute in each band header. Solo selects one tap, including a
muted one. A second press restores the previous set of audible bands. Mute
removes just that band from the wet sum with a 2 ms fade. It leaves the
stage level, feedback send and dry path alone. Dim the curves of unheard
bands. Keep a selected solo available to release after routing changes.
Outside Bands, hide Mute. The splits still define the low, mid and high
keys for motion. Dim them until a stage selects a band key. Older signed Kilns
without mute parameters show Solo alone.

The shared display compares input and output peaks over the last two seconds
of playback. Each stage plots output against input for the selected shape,
shared and stage drive, and bias. The dashed diagonal is unity gain. Compare
the bend against that line, then solo the stage to audition it. The curve
excludes detector motion, filtering, mix and level.

Filter choices with ‘pre’ act before saturation. Motion adds or removes drive
in response to the dry signal. For punchy drums try negative motion keyed to
attack, or positive motion keyed to body. For rhythmic grit set B's key to low
and turn B's motion up. The key stays independent of feedback. Use release
to change how long the detector responds.

Feedback is bipolar. Tune sets the delay by frequency and damping rolls off
the repeats. Start with low output when exploring resonant settings. Delta
beside the peak display plays the difference from dry. It shares the
original Listen automation lane with the three solo buttons. Adjust
compression, dry/wet and output while comparing with bypass. Release also
controls the compressor detector.

Use the host's shared control gestures, automation, modulation and undo.
Space controls playback. No separate plug-in window or settings page is needed.
Listening tests should cover drum transients, side-only material, feedback
decay, level-matched bypass and recall of a modulated patch.
