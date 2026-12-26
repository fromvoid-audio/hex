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

Keep the stage names, shape menus and graphs in place. The selected tab
changes the controls below all three graphs together. Drive pairs drive and
bias. Filter groups type, cutoff and resonance. Motion pairs the dry key with
its signed effect on drive. Balance pairs the local blend and level. Remember
the view per device. Mark a tab with the relevant stage letters when settings
depart from defaults or have automation or modulation assignments. Keep a
direct path back to those controls even when the signal is silent.

Listen selects the signal to hear. The edit tabs never select a listening
tap. Keep the two actions visually distinct. When routing changes, name
each stage for its role. Outside bands mode, the crossover frequencies
still define the low, mid and high keys for motion.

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
compression, dry/wet and output while comparing with bypass. Release also
controls the compressor detector.

Use the host's shared control gestures, automation, modulation and undo.
Space controls playback. No separate plug-in window or settings page is needed.
Listening tests should cover drum transients, side-only material, feedback
decay, level-matched bypass and recall of a modulated patch.
