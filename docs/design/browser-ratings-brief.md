# Browser ratings and audition history

This subsystem follows the [Hex overview](../../README.md) and shared product design philosophy. A producer stepping through a library should be able to express a preference without breaking the rhythm of listening. A recent listen and a strong preference answer different questions.

## While browsing

With a sample or device preset row focused, tap + or = to upvote and − to downvote. Each deliberate press counts. Holding a key does not. Search and inline edits retain normal typing. Right-click for votes, reset, unlove or restore. Keep the current sound, scroll position and ordering. If a row disappears, highlight its successor or the previous last row silently.

A slim green or red edge and signed score show tentative votes. A wider green edge, heart and loved label keep a favorite unmistakable even after months away. Keep focused text and rating marks clear. Only sample names become quieter with age. Show elapsed audition time on hover and in accessible text. Never auditioned has its own wording.

## Initial proposals

- Start at zero. Each 30 full days since the last vote brings an unlocked score one step closer to zero. A new vote starts from today's score and restarts the interval.
- Lock loved at +4 and virtual trash at −5. Both ignore votes and time. Unlove and restore return to neutral. Offer one-step Browser undo independently of project history.
- Use four contrast levels for 0–6, 7–29, 30–89 and 90+ elapsed days. Unheard samples share the quietest level. Count actual Browser preview starts, including automatic auditions. Focus, failed loads and project playback leave history alone.

## Library scope

Loved and trash combine samples and presets. Trash hides files from ordinary browsing and search. Existing manual collections, tags and project references remain independent. Store preferences only on this computer, keyed by file kind and full native path. Disconnected libraries retain their entries. Reconnecting at the same path restores access. Moves and renames start fresh, and a replacement at an old path inherits its history. No file changes, content scans, sync, new sorting or settings.

Success means a producer can vote repeatedly, recognize an old loved sound, recover a hidden preset and reopen the same project with its media untouched.
