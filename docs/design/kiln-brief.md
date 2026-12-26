# Kiln

Kiln is a native effect for producers shaping the attack, body and stereo image
of a sound. It follows the [Hex overview](../../README.md) and
[shared device host](device-host-brief.md). Keep the three stages visible
together so a musician can compare settings while a loop plays.

## Working from left to right

Choose the signal path, set the two splits and push the shared drive. Bands
assigns A, B and C to lows, mids and highs. Serial chains them, parallel
averages them, and mid/side sends the centre and difference through A and B
before processing the reconstructed stereo signal with C. Loop puts C in
the return path around B. Single uses just A.

The shared display compares input and output peaks over the last two seconds
of playback. Each stage plots output against input for the selected shape,
shared and stage drive, and bias. The dashed diagonal is unity gain. Compare
the bend against that line, then use listen to audition the result. The curve
excludes detector motion, filtering, mix and level.

Filter choices with ‘pre’ act before saturation. Motion adds or removes drive
in response to the dry signal. For punchy drums try negative motion keyed to
attack, or positive motion keyed to body. For rhythmic grit set B's key to low
and turn B's motion up. The key stays independent of feedback. Use release
to change how long the detector responds.

Feedback is bipolar. Tune sets the delay by frequency and damping rolls off
the repeats. Start with low output when exploring resonant settings. Use
listen to isolate a stage or hear the difference from dry with delta. Adjust
compression, mix and output while comparing with bypass.

Use the host's shared control gestures, automation, modulation and undo.
Space controls playback. No separate plug-in window or settings page is needed.
Listening tests should cover drum transients, side-only material, feedback
decay, level-matched bypass and recall of a modulated patch.
