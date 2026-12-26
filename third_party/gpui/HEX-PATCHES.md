# hex external GPUI patch

Published gpui 0.2.2, Apache-2.0; upstream files and LICENSE-APACHE retained.
See `hex-provenance.json` for verified crates.io archive checksum and original
file hashes; `hex-patches.diff` records the documented input, cursor, and
titlebar-control, view-cache epoch, scene replay and explicit grid-literal deltas. Upstream's
published VCS metadata includes dirty=true, so the archive checksum, not a
claim of a clean git commit, identifies this baseline.

Changes: forward right/other mouse drag callbacks on macOS; preserve the
per-event device-direction inversion flag; offer opt-in physical_delta() while
keeping ordinary scroll delta unchanged; initialize the flag false on other
platforms; clear rendered debug selector bounds between test-support frames.
AppKit access stays inside GPUI's existing native boundary.
Test-support also exposes completed path triangles with their actual fill and replay mask,
so nonrectangular application surfaces can be checked without framebuffer claims.

This is an excluded external dependency, not a Hex workspace crate. Hex crates
retain unsafe_code=forbid. Do not edit the machine's registry cache, add app FFI,
or grow this patch beyond the documented input, cursor, titlebar, test-support,
explicit grid-literal, bounded accessibility, text decoration storage,
view-cache epoch, scene replay, retained path placement, Blade atlas lifetime
and macOS Blade layer ownership decisions.
See scripts/check-gpui-patch.py and run python3 scripts/check-gpui-patch.py from the Hex
workspace.

For refresh: obtain a verified published upstream archive; review which documented
changes are upstream; replace baseline deliberately, reapply only necessary delta,
regenerate provenance/diff and run native-input checks. Never apply formatting
or unrelated refactors to the vendor tree.
See `docs/third-party-alignment.md` for the 4-bucket upstream-alignment and
patch-reduction plan, `Cargo.lock` duplication audit, and `scripts/check-third-party.py`.

9 October cursor extension: original left/right bracket CursorStyle variants,
public AppKit vector cursor drawing retained in two MacPlatformState StrongPtr
fields, native directional fallbacks elsewhere. Test-only cursor state readout
supports deterministic hover assertions; it is not an app control protocol.
License/source headers and original baseline hashes remain unchanged.

9 October custom title controls: `TitlebarOptions::hide_native_window_controls`
opts selected macOS windows out of the three standard AppKit titlebar buttons.
The existing native titlebar, movement and resizing configuration remain in
place; default windows retain native controls. Hex draws its compact replacement
controls in the reserved titlebar strip. No app-side native calls or unsafe code
were added. The source change is confined to `platform.rs` and
`platform/mac/window.rs`; provenance hashes and the cumulative patch were
regenerated from the verified published 0.2.2 archive.

11 October debug selector lifecycle: clear `Frame::debug_bounds` when clearing
the frame under the existing test/test-support cfg. This keeps visual-test
selectors aligned with the most recently rendered frame and does not affect
production layout or input behavior.

16 October cached debug selectors: under the same test/test-support cfg, retain
each frame's selector insertion history and include its range in `PaintIndex`.
Cached paint replay restores only that range, preserving nested replay and
duplicate-selector paint order while frame clearing removes absent selectors.
Only `src/window.rs` changes; no production runtime, public API, native or unsafe
boundary changes. Hex's real cached-view regression covers nested reuse without
extra renders, duplicate overwrite order, movement and removal. The existing
audio-trim regression locates and drags the cached handle without disabling cache.

16 October view-cache epoch: `AnyView::cached_with_epoch(style, u64)` includes an
opaque caller epoch in the existing view-cache key. A changed epoch rebuilds in
the current draw while retaining the entity/global element identity and pending
input state. Existing `cached(style)` uses epoch zero, preserving its behavior.
Epoch changes do not schedule a draw or enqueue notifications; the owner does
that. Default construction and weak upgrades start at zero; cloning and failed
downcasts retain the supplied epoch. The change is confined to `src/view.rs`,
with no native, unsafe, scheduling, event-delivery or scene-replay implementation
change. Hex tests cover same-draw rebuilding, subsequent reuse, and preserved
mouse-down capture through a same-project immutable snapshot refresh.

16 October ordered scene replay: `Scene::replay` may reserve one conservative
bounds-tree interval for an already ordered cached subtree. Eligibility requires
no current external layer, no old external layer at range entry, a balanced
contained layer stream, finite nonnegative geometry and a finite union of clipped
primitive/layer bounds. Checked global order arithmetic, including one following
live order of headroom, precedes any mutation. Source order differences and ties
are translated without collapsing them; typed buffers and paint operations share
the original append logic and paths receive fresh IDs. Contained Start/End
operations remain in the stream. Refusal uses the unchanged per-operation replay.
The scene records the outermost layer boundaries for both live and bulk-replayed
paint operations. Replay tests for an enclosing layer at the requested start
with a binary search. An unmatched earlier end still forces per-operation replay.

Cached replay accumulates the exact minimum and maximum corners of its clipped
envelope. If the final origin-and-size conversion rounds an outer edge inward,
the scene uses per-operation replay before reserving any order. The mixed-kind
oracle checks a later visible overlap that the rounded envelope would hide.

No whole-row layer shortcut, native calls, unsafe code or new dependency is added.

The implementation is confined to `src/scene.rs` and `src/bounds_tree.rs`;
one test-support-only `TestAppContext` verifier in the already patched
`src/app/test_context.rs` reaches deterministic private fixtures using Hex's
existing locked graph. It avoids GPUI's separate, unresolved development-only
test dependencies. The oracle compares actual legacy/fast batch painter
sequences in every elementary overlap region for six allocatable primitive
kinds, translucent payloads, mixed-kind ties, 1×/2× geometry, nested layers,
multiple ranges, future overlays, eight repeated cached generations and legacy
fallback. It checks stable spans, fresh PathIds and mutation-free refusal for
invalid layer contexts/ranges/geometry and near-order-overflow reservations.
macOS native image-buffer Surface allocation is outside this fixture; its
unchanged shared append branch remains compiled, without a fake native handle.

Live draw order is resolved after best-fit descent, starting at the nearby leaf
and visiting the original sibling subtrees in reverse path order. A high nearby
order can prune older branches sooner. Placement topology, bounds arithmetic and
queried geometry stay unchanged; no placement-path bounds check is introduced,
because floating-point origin + size unions can round an edge inward. Reserved
replay intervals keep their checked admission and skip the live query. A locked-
graph test-support verifier checks insert/reserve/clear/overflow against a linear
scan over deterministic mixed geometry at 1×/2× and a rounded-ancestor case,
alongside the mixed-primitive replay oracle. No balancing, primitive/layer
grouping, native API, allocation or dependency is added.

Live ordering can reuse the nearest leaf when its clipped bounds exactly match
the new rectangle. After the usual query, keep the largest order in the leaf
and propagate the maximum along the usual ancestor path. Every primitive
keeps its own assigned order and every future overlap has the same maximum.
The locked verifier covers repeated overlap, reservation and disjoint reuse.

Draw-order nodes retain both corners directly. A union no longer recreates
an edge from a rounded origin and size, which could hide a fractional
intersection in a sibling subtree. The independent ordering oracle checks a
five-rectangle reproduction alongside cached replay and reserve coverage.

Best-fit insertion also keeps the draw-order tree height balanced. In-place
rotations retain every leaf and the ordering of intersecting draws. Each affected
ancestor is refreshed from its children after insertion. The ordering
verifier covers 4,096 consecutive non-overlapping clip positions and
their repeated draws, with logarithmic tree depth.

The Arrangement clip backdrop can submit a bounded group of fresh primitives
through `Window::paint_ordered_group`. The Scene keeps the effective clipped
bounds and exact ordinary draw order for each member but places one grouped
leaf in the balanced tree. Subsequent queries refine this leaf against its
actual members. The group ends before layer or replay operations and at its
size limit. If group order assignment fails, queued primitives use ordinary
insertion. The Scene oracle compares exact order, operation payloads, cache
replay and later mixed-kind overlaps.

Mac display requests still service dirty frames and explicit presentation.
The optional recent-input replay of an unchanged scene is skipped on macOS
(25 December 2026; until then only during a GPUI pointer drag), because each
replay adds about a refresh interval of GPU time. A display request from AppKit
through `displayLayer:` requires presentation. The TestPlatform verifies the
replay decision after dispatching real pan and clip drag inputs.

11 October compiler compatibility: explicitly type the grid repeat helper's
zero minimum and one-fraction literals as f32. Pinned Taffy 0.9.0's `length`
and `fr` helpers accept `Into<f32>`; this preserves the same values/layout and
removes Rust 1.98.1's float fallback warning without suppressing the lint.

11 October value-drag cursor: cached transparent `CursorStyle::Hidden` on macOS,
arrow fallback elsewhere. Window-scoped frame override persists outside hover
bounds and restores through deactivation/removal/destruction, without NSCursor
hide-count changes. Test-only platform cursor readout verifies restoration after
rendered gesture termination; native appearance/delivery acceptance is separate.

13 October painted-background test support: `VisualTestContext::rendered_background`
reads the last completed scene quad matching an element's debug bounds. It neither
draws another frame nor injects pointer input, so tests can distinguish actual
paint from focus state that has not reached the screen. Test-support only; no
production rendering or native graphics behavior changes.

`rendered_filled_quads` also exposes filled canvas fragments within a debug
element, clipped to the completed scene's content/replay masks. It supports
pointer/worker tests of primitives without inventing per-primitive UI elements.
It remains test-support only and is not native framebuffer readback.

14 October accessibility extension (ticket29/PR188): safe bounded semantic
snapshots/actions and cached prepaint integration. The first native AppKit
candidate is quarantined for an off-UI final-owner hazard; no native AX backend
is enabled at this checkpoint. The reviewed file list and added accessibility.rs are explicitly hashed;
all original baseline hashes, license and prior input/cursor deltas remain.
See third_party/gpui/src/accessibility.rs in the Hex repository for owner/revision,
revocation, asynchronous dispatch, offscreen refusal and native acceptance limits.
The unified diff uses zero context; apply only against the verified archive with
`git apply --unidiff-zero`. Hash verification remains mandatory.

14 October replacement AppKit accessibility boundary: data-only immutable snapshots,
revocable bounded mailbox and UI-only generational native registry in explicitly
listed added platform files. PlatformWindow revokes before core removal; accepted
native close and Drop/dealloc revoke before callbacks/resources. Main-queue wake
contains checked IDs only. No weak/strong MacWindowState is reachable from AX
objects. Scalar queries are snapshot-only; off-UI parent/children return unavailable.
The original unsafe-lifetime candidate remains quarantined. This native source
requires exact Mac compilation/AX teardown/veto/VoiceOver checks; Linux tests do
not establish OS exposure. All baseline identity/hashes and prior patches remain.

14 October native teardown repair: clear semanticBridge/semanticState through the
Objective-C runtime before reclaiming their owning Box. The private helper and
real-ivar reentrant-drop/uncleared-pointer negative control stay inside the existing
Mac accessibility patch. Native execution remains a separate required Mac check.
16 October rounded-layout test support: `rendered_background` skips transparent
border-only quad fills, which `Style::paint` emits after the filled surface.
`rendered_surface_geometry` exposes the last filled matching quad's corner radii
and ancestor mask in scaled pixels. Both read only the completed test scene;
no production paint, native API, cursor or input behavior changes. Hex widget
regressions cover opaque fills followed by same-bounds border-only quads, rounded
surface geometry, oversized content masks and hit exclusion at constrained sizes.


16 October disposable profiler input: safe public `Window::dispatch_input`
forwards to the existing `dispatch_event` and discards its private metadata.
The result type stays private. No native handler, FFI, scheduling, OS-event
injection or default behavior changes. This primary-approved adapter lets the
explicit native timing window exercise the regular mouse dispatch path.

17 October AppKit getter repair: register the SDK's isAccessibilityHidden,
isAccessibilityEnabled and isAccessibilityFocused selectors. A Mac-only real
semantic-object regression verifies enabled/focused snapshot changes and revoked
hidden/unavailable state; the old selectors fail it. All four native fixtures
pass with Hex's macos-blade features. Inspector/VoiceOver acceptance remains open;
see third_party/gpui/src/accessibility.rs. Original archive identity remains unchanged.

17 October clip-border test support: `rendered_border` reads the last matching
completed scene quad with nonzero border widths and returns its color, widths
and ancestor mask. It is confined to the existing test-support context and
changes no production rendering, native behavior, layout or input. Clip selection
regressions use it to verify the actual painted outline and viewport clipping.
Original baseline hashes remain unchanged; the cumulative patch is regenerated
against the hash-verified original test_context.rs.

18 October project Open test support: the existing deterministic test platform now
queues Open picker requests and lets tests complete them with paths or Cancel.
TestAppContext exposes the matching queue/selection methods. This replaces an
unimplemented test-platform leaf; production native picker APIs and behavior are
unchanged. Actual window dispatch, unsaved Save/Don’t Save/Cancel and canonical
save/open events can be tested without touching a user document. Injected picker
results are not evidence of native macOS picker presentation or physical input.

18 October clip-bottom-border test support: `rendered_quad_paint_layers` reads the
completed scene's quad draw order, stable position and masks for all matching
fragments of a debug element, including retained cache replay.
Combined with existing painted border widths, ancestor mask and real separator
bounds, this detects an occluding later row separator. It adds no production
paint/layout/input behavior or native framebuffer claim. Original archive and
source hashes remain verified; the cumulative patch is regenerated.

19 October project picker directory: additive
`App::prompt_for_paths_with_directory(options, Option<&Path>)` delegates through
Platform with ordinary-picker default behavior on other platforms. macOS applies
the optional NSOpenPanel directoryURL before opening; old Open calls retain their
behavior. Save and Open share a filesystem-representation NSURL helper preserving
native bytes and refusing NUL, replacing Save's lossy display conversion. No
security, permission or directory-creation policy changes. TestPlatform records
Open directory and Save directory/suggested-name arguments and supports injected
cancel/error results; these are not native picker acceptance. A test-support Mac
NSURL roundtrip helper shows/configures no panel. Original archive/file hashes,
license and prior deltas remain; the cumulative patch is checked by applying it
to the hash-verified original archive and comparing every patched/added byte.

18 October opt-in bundled-font test support: `TestAppContext::use_native_text_system`
selects the existing macOS `MacTextSystem` before any test windows are created.
Both the App and test-context shaping references receive the same instance.
Existing no-op test contexts remain unchanged. The method rejects replacement
beneath live windows; it creates no OS window, registers no system font and adds
no FFI or unsafe code. EQ tests still require the real embedded Ioskeley family;
this corrects their otherwise impossible native assertion against NoopTextSystem.
Native shaping is not evidence of GPU pixels, audio or physical interaction.

18 October EQ wheel momentum metadata: additive `ScrollWheelEvent::is_momentum`
(default false) retains the platform-reported inertial continuation independently
of physical touch phases. macOS reads the existing `NSEvent::momentumPhase`
inside the existing native input boundary; other platform constructors initialize
false. Raw delta, physical_delta, phase mapping and ordinary content consumers
remain unchanged. Only owner-opted-in parameter graph scrolling uses this bit to
refuse inertial parameter steps/new history gestures after physical Ended. No new
FFI, framework, timer, scroll system or production test-context change. Existing
published baseline hashes verified; unrelated cumulative patch blocks preserved.

19 October EQ terminal/tick metadata: preserve NSEventPhaseCancelled as an
additive TouchPhase::Cancelled. Add optional wheel_ticks and an opt-in physical
helper; retain X11 increments, Wayland discrete/value120 information (including
frames also carrying pixel deltas), and Windows WHEEL_DELTA fractions before
content-line preferences. Raw delta, content scrolling and unknown/Pixels
fallback remain unchanged; macOS tick metadata stays None rather than guessing
an undocumented tick law. Existing constructors/matches are audited together.
Only the opted-in parameter graph uses this metadata; no native framework,
FFI, callback owner, clock, timeout or general scrolling policy is introduced.
Original archive/file hashes and unrelated cumulative patch blocks are retained;
the cumulative patch is regenerated against hash-verified original source and
applied back to verify every changed/added byte. Linux synthetic checks do not
claim macOS/Windows compilation or physical device acceptance.

19 October Wayland v9 per-axis wheel direction: the existing pointer-frame
fold retains raw content accumulation and source/Shift routing. Optional
parameter tick metadata is normalized per original protocol axis before routing
collapse, with frame-local constant-size bookkeeping. Conflicting/unknown axis
direction reports fall back to the old sign for that axis only; other known axes
remain independent. Every Frame drains metadata before any window delivery,
including empty or unfocused frames. The event-wide inversion flag stays false;
physical_delta, the physical tick getter and other platforms are unchanged.
Continuous-only frames do not invent detents. Typed protocol-event unit tests
exercise the production-used fold; they are not compositor/hardware validation.
Original source hashes, license and unrelated cumulative patch blocks remain;
only changed-source provenance hashes are updated and the patch is reapplied
against verified originals to compare every patched/added byte.

23 October stateless action semantics: the existing bounded accessibility value
contract adds Button, permitting only Focus/Press. AppKit exposes AXButton with no
editable value or value description; value-setting actions refuse. Owner lifetime, revision, snapshot
budgets, revocation and mailbox validation remain unchanged; no new FFI or native
application pointer path. The browser clear action is the first consumer. A real
AppKit semantic-object regression checks role/no-value and action restrictions;
actual Inspector/VoiceOver acceptance remains separate. Original archive hashes
are retained; added-source hashes and cumulative patch are regenerated.

24 October loop cursor: additive `CursorStyle::Loop` uses original circular-arrow
vector artwork, a centered hotspot and cached AppKit ownership alongside existing
bracket cursors. Allocation happens at platform setup, never pointer movement;
headless platforms skip native construction. Linux/Windows retain horizontal
resize fallbacks. No workspace FFI or unsafe code is added. Original published
archive/file hashes and unrelated patch blocks are retained; changed hashes and
the cumulative patch are regenerated from the verified original archive. Native
hover selection is checked headlessly; actual cursor appearance remains a user
interaction acceptance item on the optimized macOS app.

25 October immutable scaled path mesh sharing: Path uses a private owned/shared
vertex store. Mutable logical-pixel construction retains its directly owned Vec,
while scaling keeps original arithmetic/order and publishes a fresh shared
Arc<Vec<_>> array. Cloned scaled Scene paths retain immutable mesh bytes; order,
PathId, mask, color, bounds and contour state remain independent values. Editing
a shared path detaches through Arc::make_mut; normal construction avoids that
atomic work. Existing metal/blade/directx iterators still copy vertex values into
renderer-owned uploads; no borrowed GPU lifetime, native/unsafe call, dependency
or public method change. The root-locked oracle checks clone/original edits,
shared mutation and exact scaled xy/ST/mask bits with retained mixed-alpha/order/
refusal/repeated replay coverage. Full navigation profiles include construction,
sharing and metadata costs, and retain RSS/tails separately from native GPU
acceptance. Published archive/license and unrelated cumulative blocks remain;
changed scene bytes are reproduced by original-archive and offline full guards.

25 October sibling query upper-bound reuse: BoundsTree's private draw-order
query retains both child maxima already loaded for visitation order. After the
first recursive result it visits the second child only if that child's maximum
can improve the result. No new geometric predicate or placement-path pruning,
topology, storage, allocation, reservation or painter-order change. The locked
independent leaf-scan oracle includes higher-child misses, tied maxima and
already-satisfied queries, retaining numeric union/clear/overflow coverage.

### Compact element identities

`GlobalElementId` and Window's active/deferred ID stacks use eight inline
`ElementId` entries instead of 32. The existing SmallVec dynamic spill retains
longer paths without a depth limit or truncation. This reduces inline payloads
moved through Drawable phases and state-map keys. It changes the concrete inline
capacity exposed through GlobalElementId's derived Deref target; callers retain
the same complete sequence, equality/hash/display and push/pop semantics. No
identity interning, shared ownership, lifecycle, dispatch, layout or painter
contract changes. Deep identical-prefix click/focus and held-click repaint tests,
plus keys built in ordinary/forced-dynamic storage, exercise the retained values
and state through the existing root-locked UI test-support graph. Source size
alone is not navigation performance or native acceptance evidence.

### Pointer drag hover state

Window tracks pressed-pointer motion across the shared two-pixel drag threshold
before mouse dispatch. This input state survives consumed move events and cached
view replay, and ends on matching release, button loss, escape or window
inactivation. Drag-state transitions invalidate only views with hover/tooltip paint
dependencies whose painted/current hover can change. Their insertion ranges
replay with cached/deferred paint; group dependencies retain clipped bounds rather
than an external parent's transient hitbox ID. Unrelated clip scenes and ordinary
clicks retain their caches. Div suppresses ordinary/group hover styles and tooltip eligibility
while this state is active. Stored hover callbacks run before mouse dispatch,
independently of propagation, and reconcile at pointer/key terminals. Focus
changes clear drag state without synthesizing hover entry. Callbacks never
mutate view state during paint. Already visible hoverable
tooltips are hidden immediately, and pending tooltip builders do not run during
the drag even when capture swallowed their cancellation event. Typed drag-over styles and
drop handlers keep their existing hit testing and delivery. This is a bounded
pure-Rust input/paint change in the existing dependency; there is no native API,
unsafe Hex code, new UI framework or project/audio contract change.

Window-level state is needed because ordinary Hex capture listeners can stop
propagation without affecting GPUI's style calculation. This state does not grant
exclusive mouse routing, own gesture cancellation or select a gesture cursor;
consumers retain those contracts. Completed-scene regressions check consumed
movement and repeated repaint, tooltip eligibility, release/button-loss/escape/
deactivation recovery, and retained typed drop feedback/delivery. Native pointer
and OS tooltip acceptance remain separate from these headless scene checks.

21 November typed drag admission from the original press. Div can ask a typed
factory for the drag value after its existing movement threshold. The factory
can decline the source and leave the move available to subsequent handlers.
Eager callers retain their value and constructor behavior. This shares the
existing active-drag view, cursor and drop delivery contract with clip surfaces
that choose their source from the completed press geometry.

26 October explicit pointer ownership: Window admits one pressed-button lease
before a control mutates its gesture. Captured mouse input bypasses ordinary/raw
listeners after the initiating press; that press retains gesture-owned ancestor
selection. Keyboard dispatch and the existing typed drag path stay independent.
The owner supplies its mouse handler, cancellation and cursor. Paint records only
a live-held witness, including cached/deferred replay ranges. Missing witnesses,
escape, button loss, deactivation and control-side window removal cancel once
outside paint; normal matching release commits through the owner without cancel.
Cancelled buttons retain bounded inline tombstones until their old release or
next press, preventing trailing actions. Numeric controls use weak entity handlers
and retain their existing typed events, drafts and owner-acknowledgement contracts.
Selection-anchor loss preserves newer text/IME drafts. No native API/FFI or new
unsafe code is added; actual OS interaction acceptance remains separate.

Capture-start input notification also clears framework-only click/drag and active
latches on affected Divs. It uses the existing cached/deferred observer range and
never invokes an action or synthesizes mouse-up. The initiating press's ancestor
selection still runs; an ancestor cannot retain that press and begin a phantom
drag after the exclusive owner releases, including without an intervening repaint.

Pointer-lease Escape sequencing: dispatch the existing keyboard path before
retiring any remaining lease. Gesture key handlers still see held state and keep
their cancellation/propagation guards; a handled Escape cannot accidentally reach
the parent after premature model cancellation. The terminal still runs outside
paint in that same input turn, and idempotent widget cancellation retains one
typed terminal. Other loss/normal release paths and native APIs are unchanged.

Owners may revoke their own lease with `cancel_pointer_capture_for` when a
host refuses Begin after pointer admission. It checks the exact EntityId, leaves
other owners/typed drags untouched, and runs the existing cancellation terminal
immediately outside paint. Refusal therefore retains no input lease while its
trailing release remains suppressed. Splitter sizing snapshots remain host-owned.

The existing macOS cursor owner rasterizes Hex's three embedded SVG sources in
`../../assets/cursors/` using the pinned GPUI SVG dependencies. The 24-point
logical size, centered (12, 12) hotspot, cached native cursor ownership and OS
fallbacks remain in this dependency boundary; the 48-pixel raster is derived
at startup. No new workspace unsafe code or native cursor path is introduced.

Test support may install an application's asset source and inspect completed
monochrome sprite geometry. This is for deterministic SVG consumer tests; it
does not change the native asset cache, create an OS window, or establish
native framebuffer appearance.

30 October text decoration storage: `ShapedLine`, `WrappedLine` and the two
`WindowTextSystem` shaping accumulators keep up to four `DecorationRun`s inline
instead of thirty-two, and spill beyond that to the existing dynamic storage. No
span, text-length or project limit is added; run order, styles, glyph shaping,
wrapping and painting are unchanged. Ordinary labels carry one to three runs, so
each shaped line copies and caches far less inline storage. Only
`src/text_system.rs` and `src/text_system/line.rs` change; provenance hashes and
the cumulative patch were regenerated from the verified published 0.2.2 archive.
Hex's `text_decoration_runs` regression shapes and paints 1/4/5/32/33/80-run
mixed-UTF-8 lines across both inline boundaries.

1 November should-terminate hook (Pulse #4092): the macOS app delegate also
registers `applicationShouldTerminate:`. When the app installed a handler with
`App::on_should_quit`, the delegate runs it and returns NSTerminateLater; the app
answers once with `App::reply_to_quit(bool)`, which sends
`replyToApplicationShouldTerminate:` on a later main run-loop turn so that a YES
reply (and the synchronous `applicationWillTerminate:` shutdown) never runs
inside an App borrow. Without a handler the delegate returns NSTerminateNow, so
upstream behavior is unchanged; replies with no pending request are ignored and
a repeated request while one is pending stays deferred. `App::quit` reaches the
same handler through `terminate:`. New `Platform::on_should_quit`/`reply_to_quit`
methods have no-op defaults, so Linux/Windows sources are untouched. The test
platform records the request and each reply; `TestAppContext::simulate_should_quit`,
`quit_request_pending` and `quit_replies` drive it headlessly (Hex regression:
`crates/hex-widgets/tests/should_quit.rs`). Native code stays in the existing
delegate class inside this excluded dependency; no new framework, FFI owner or
unsafe Hex code. Changes are confined to `src/platform.rs`, `src/app.rs`,
`src/platform/mac/platform.rs`, `src/platform/test/platform.rs` and
`src/app/test_context.rs`; changed-source hashes and their cumulative patch
blocks were regenerated against the hash-verified published 0.2.2 sources.
Dock Quit/logout/restart prompting and AppKit's modal-panel run-loop delivery
during NSTerminateLater remain native user acceptance items.

3 November quit-reply correction: `App::quit` invokes AppKit termination from
the main dispatch queue. During `NSTerminateLater`, AppKit can run a nested
main run loop while that queue remains occupied, so dispatching the reply to
the same queue deadlocks. Schedule a copied Objective-C block in the main run
loop's common modes and wake it instead; this retains the deferred App-borrow
and one-reply contracts. Core Foundation copies the block before returning.
The noninteractive `native_quit_probe` exercises the actual GPUI/AppKit path
for acceptance and cancellation followed by acceptance; run it with
`crates/hex-ui/tests/native_quit_test.py` after building the example. This uses the
existing native dependency boundary and adds no unsafe Hex workspace code.

6 November rotated device titles: the existing monochrome glyph raster cache
and sprite transform support a bottom-to-top quarter turn at a shaped glyph's
baseline. Scene admission and cached replay use the transformed sprite bounds
for clipping and paint order. The app supplies the name and title hitbox, so
normal text layout and pointer handling remain with their existing owners.
Test support exposes the resulting rotated glyph bounds without GPU readback.

6 November macOS Blade layer ownership: the backing-properties callback borrows
the Metal layer retained by the Blade surface. Its accessor returns a
`MetalLayerRef` tied to the renderer borrow. The previous owning wrapper released
a reference on every scale update despite receiving only a borrowed pointer.
The change stays in the existing external renderer and leaves surface custody,
display-link behavior, and Hex's workspace unsafe prohibition intact.

12 November retained path translation: add `Window::paint_path_with_offset`,
which borrows a retained logical-pixel path and applies its logical offset to
vertices, bounds and contour points before device scaling. The active content
mask is scaled without translation; current element opacity and scene ordering
are preserved. Existing `paint_path` and `Path::scale` remain unchanged. The
translated scene path is built in one vertex pass without cloning the retained
path or introducing a new public `Path` API.

12 November disjoint waveform path reservation: two translated filled stereo
paths may share one bounds-tree order if both clipped device-space bounds are
finite, vertically separated by at least one device pixel and covered by their
computed union. Otherwise each path uses ordinary insertion. The pair retains
separate masks, primitive records and PathIds, and inherits any enclosing layer.
Cached scene tests cover ordering, fallback and replay, and widget tests compare
the completed triangles under the live clip mask.

20 November piano-roll border test support: `rendered_quad_borders_at` reads the
colors and widths of completed canvas quads at a logical point inside their
content masks. Hex uses it to distinguish the idle, hover, and selected rounded
note outlines. It is confined to the existing test-support context.

21 November cached glyph clipping: Scene bulk replay uses each sprite's
transformed painted bounds when copying the cached operations, matching
fresh paint and fallback. A rotated glyph can remain visible through a
mask outside its original horizontal rectangle. The cached-scene oracle
checks visible and clipped transformed sprites, unchanged ordinary glyphs,
and their relative order against a translucent overlay at both scales.

21 November ordered paint groups: an overlapping earlier member whose
stored corners contain the new member already follows every older-tree
overlap of that new member. The new member can use the group's running
overlap result without a repeated tree query. Merely intersecting members
still query the older tree; rounded-flat non-overlap remains distinct.

21 November paint opacity query: expose the current accumulated element
opacity as a read-only fully-opaque predicate during paint. Callers still
have to establish that their own fill is opaque. Hex's Main miniature uses
the predicate with its same-frame section fill coverage. The existing
opacity stack, blending, masks and scene insertion retain their owners.

21 November canvas debug-bounds test support: `Window::record_debug_bounds`
exposes the existing test-support `Frame::debug_bounds` insertion to custom
canvas/element painters without instantiating per-region `Div`s. Compiled only
under `#[cfg(any(test, feature = "test-support"))]`; no production code, native
API, or scene behavior changes.

23 November modal mouse dispatch: a full-window `Div::modal_mouse` limits
capture and bubble dispatch to its painted subtree. Hitbox occlusion also
hides the background from hover and scroll hit testing. Frame paint replay
carries the modal ranges for listeners and pointer capture renewals. A held
pointer capture outside the modal retires through the existing cancellation
path. The playback interruption confirmation opts in to keep raw canvas
listeners from receiving its clicks and scrolls.

25 November passive div prepaint extent skip (#8838): `Div::prepaint` only
resolves direct-child layout bounds for parent `content_size` when an actual
consumer is present — a `tracked_scroll_handle`, an active `scroll_offset`
(untracked scrollable container), an `on_children_prepainted` listener, or an
active inspector state under `cfg(any(feature = "inspector", debug_assertions))`.
Passive containers omit the redundant parent extent fold while each child still
resolves its own layout bounds once during its own prepaint. Tracked and
untracked wheel scrolling, scroll clamping, listener bounds/order, and
debug/inspector content size remain unchanged.

25 November cached-view frame-generation validation: `Frame` tracks a
monotonically advancing `generation: u64` assigned on each `Window::draw` and
cleared with the frame. `AnyViewState` records `painted_frame: Option<u64>`
only when `AnyView::paint` completes, clears it during `AnyView::prepaint`, and
requires `element_state.painted_frame == Some(window.rendered_frame.generation)`
before reusing `prepaint_range` or `paint_range`. When an outer cached
`AnyView` hits its cache and carries a nested `AnyViewState` across frames via
`accessed_element_states`, a later switch of the outer view to uncached
rendering (or a `Window::transact` prepaint rollback) cannot replay stale
previous-frame `LineLayoutCache` or scene indices against a newer
`rendered_frame`. Confined to `src/window.rs` and `src/view.rs`; no native API,
unsafe code, public API or scheduling change. Hex regressions cover nested
outer-cache-hit to uncached transitions with shrinking text layouts and the
hosted `EditorWindowRoot` sibling-overlay transition.

26 November consecutive identical draw-order leaf reuse (#8784): `BoundsTree`
retains `last_leaf` and its verified root-to-leaf ancestor path `last_path`
after live insertions of nonempty rectangles that perform no tree rotation.
When the immediately following live insertion submits an exact identical
nonempty rectangle, it advances that leaf's order by one (`checked_add(1)`)
and propagates `max_order` along `last_path` without descending the tree or
re-scanning sibling subtrees. Rotations, reservations, ordered groups, clears,
and degenerate/empty rectangles clear or bypass the cached path. Confined to
`src/bounds_tree.rs`; verified by `BoundsTree::verify_ordering` against the
independent leaf-scan oracle across duplicates, intervening overlaps,
degenerate rectangles, reservations, ordered groups and clears.

Native file drops sample the platform modifiers on every update and submit.
Synthetic mouse events carry those modifiers and leaving refreshes the window
to retire drop previews. Test support can construct external path payloads
for the same window dispatch path.

6 December modal-owned deferred mouse dispatch & transact accessibility rollback:
`Div::modal_mouse` records its owning modal hitbox on `DeferredDraw` entries
created (or replayed via `reuse_prepaint`) inside its prepaint subtree, and
attaches mouse-listener and pointer-capture ranges painted by matching
`paint_deferred_draws` (plus top-level prompt/tooltip elements painted above the
modal) onto that `ModalMouseScope`. On `reuse_prepaint`, a cached child
`DeferredDraw` preserves its recorded `modal_mouse_owner` only when that
`HitboxId` belongs to a hitbox inside the reused subtree (nested modal); when
owned by an enclosing outer modal that re-prepaints with a fresh `HitboxId`,
`reuse_prepaint` rebases `modal_mouse_owner` to `active_modal`.
`dispatch_mouse_event` and pointer-capture validation include those modal-owned
extra ranges in capture/bubble order while still excluding background deferred
draws. `Window::transact` also checkpoints and rolls back
`next_frame.accessibility` (`nodes`, `text_bytes`, `invalid`) on `Err` so `List`
autoscroll retries never duplicate `AccessibilityId`s or invalidate `AnyView`
caches. Confined to `src/accessibility.rs`, `src/elements/div.rs`, and
`src/window.rs`.

7 December offscreen Metal GPU frame capture (release screenshot automation):
`BladeRenderer::draw` delegates scene encoding to `encode_scene` and adds
`BladeRenderer::render_to_rgba`, which renders the exact GPUI `Scene` into a
temporary `TARGET | COPY` texture, copies it into a 256-byte-aligned
`Memory::Shared` readback buffer, waits for GPU completion, swizzles BGRA to
RGBA8, and destroys all temporary GPU resources before returning. Exposed via
`PlatformWindow::capture_rgba` (implemented on macOS Blade windows) and
`Window::capture_frame_rgba` so automated release screenshot capture renders
exact GPU frames without requiring macOS Screen Recording permissions or an
unlocked display session. Confined to `src/platform/blade/blade_renderer.rs`,
`src/platform/mac/window.rs`, `src/platform.rs`, and `src/window.rs`.

7 December `render_to_rgba` format/wait hardening & file-drop drag reset:
`BladeRenderer::render_to_rgba` validates 8-bit 4-bpp BGRA/RGBA surface format
and checked byte sizes before allocating GPU resources and loops on
`self.gpu.wait_for(&sync_point, MAX_FRAME_TIME_MS)` (matching `wait_for_gpu`)
before reading or destroying readback resources. macOS `conclude_drag_operation`
(and rejected `perform_drag_operation`) clears `external_files_dragged = false`
so `synthetic_drag` stays active after external file drops. Confined to
`src/platform/blade/blade_renderer.rs` and `src/platform/mac/window.rs`.

7 December macOS IME, `synthetic_drag`, and `NSAlert` hardening:
- `attributed_substring_for_proposed_range` guards `actual_range` for `NULL`
  before writing the adjusted `NSRange` and autoreleases the returned
  `NSAttributedString`.
- `synthetic_drag` breaks out of its 16 ms timer loop when
  `window_state.upgrade()` returns `None` so closing a window mid-drag never
  leaks a permanent 60 Hz background task.
- `MacWindow::prompt` checks `usize::try_from(answer)` before sending so
  negative `NSModalResponse` values (`-1000`/`-1001`/`-1002`) cancel cleanly
  instead of panicking across Objective-C FFI.
Confined to `src/platform/mac/window.rs`.

8 December `modal_mouse` scope ordering & single-dispatch fix:
- `Window::with_modal_mouse_scope` pushes `ModalMouseScope` pre-order and
  finalizes `listeners` / `capture_owners` at `scope_index` after `paint(self)`,
  so directly nested `.modal_mouse()` scopes keep the innermost modal topmost.
- `Window::paint_in_topmost_modal_mouse_scope` only appends `extra_listeners` /
  `extra_capture_owners` when `modal_mouse_scopes.len() == existing_scopes`,
  preventing double-dispatch when a prompt paints its own `.modal_mouse()` scope.
Confined to `src/window.rs`.

9 December truncated text re-measure run-preservation fix:
- `TextLayout::layout` clones `runs` per `truncate_line` call instead of mutating
  the captured `Vec<TextRun>` inside its `request_measured_layout` closure. When
  Taffy measures a `.line_clamp(1).text_ellipsis()` flex child at a narrower width
  before a wider width (for example, `audio output status` during window resize),
  the wider pass no longer inherits the stale truncated byte length, preventing
  UTF-8 char-boundary panics in DirectWrite (`direct_write.rs`) and CoreText
  (`mac/text_system.rs`).
- `NoopTextSystem::layout_line` validates each `FontRun` slice against `text` so
  headless GPUI tests enforce the same UTF-8 char-boundary invariant as native
  shapers.
Confined to `src/elements/text.rs` and `src/platform.rs`.

Custom titlebar dragging on macOS: implement the existing
`PlatformWindow::start_window_move` hook using the receiving window's current
left mouse-down event and AppKit's `performWindowDragWithEvent:`. The editor
disables automatic titlebar dragging and owns the empty-space hit test.
No event is retained and the native handoff does not depend on mouse-up.

12 December macOS save panel ownership. The existing native picker in
`platform/mac/platform.rs` presents NSSavePanel as a sheet on the main GPUI
window. It checks the initiating window again before presentation and reports
a retryable error if it changed or already has a sheet. The asynchronous
result, cancellation and extension handling remain unchanged. The application
cannot attach a platform panel itself through the public GPUI API. AppKit
stays inside the existing dependency boundary. Headless picker tests cover
result handling only. Native ordering and Spaces require macOS acceptance.

12 December 2026 modal window ordering (alignment bucket 1, platform and input).
`Window::set_modal_panel_level` lets an in-window modal temporarily sit above
floating panels from another process. GPUI withdraws the request on deactivation
and reapplies it on activation if the modal remains visible. The macOS backend
only switches between normal and modal panel levels. Other backends keep their
existing ordering. The test-support getter reports the effective request.

24 December 2026 shared path passes (alignment bucket 2, rendering). The Blade
renderer interrupted the main pass and ran a full-window multisampled clear and
resolve for every path batch. `Scene::path_passes` groups consecutive batches
whose copied pixels do not overlap, and the first group is rasterized before the
main pass opens. `path_copy_bounds` is the only definition of the copied areas,
so grouping and copying cannot disagree. Draw order, batches and shaders are
unchanged. The fixture behind `verify_cached_scene_replay` covers separate,
touching, overlapping, fractional and mixed-order paths.
Confined to `src/scene.rs` and `src/platform/blade/blade_renderer.rs`.

24 December 2026 retained unchanged picture (alignment bucket 2, rendering).
When a frame reuses a cached view that is painted first and mostly covers the
window, `Scene::mark_unchanged_prefix` orders all later drawing above it. Blade
then draws that prefix into one window-sized texture on the second consecutive
frame with the same content. Later frames copy it and draw only what follows.
`PrefixPictureCache` owns that decision: content that keeps changing is never
stored, and the texture is freed on resize or after 240 frames without use.
Content is identified by its view and the frame that last painted it. The fixture
behind `verify_cached_scene_replay` covers the split and the cache, and
`Window::unchanged_prefix_batches` is a test-support query.
Confined to `src/scene.rs`, `src/view.rs`, `src/window.rs` and
`src/platform/blade/blade_renderer.rs`.

24 December 2026 packed path passes (alignment bucket 2, rendering). Paths drawn
over a retained picture were antialiased in passes that clear and resolve the
whole window. `Scene::pack_paths` places the areas they cover side by side, and
Blade rasterizes them in one pass over a texture an eighth or a third of the
window's height. Paths of one batch that touch stay together, and offsets are
whole pixels. Shapes that do not fit, and content without a retained picture, use
the shared full-window passes. Each texture is created on first use and freed on
resize. Shaders are unchanged: a viewport moves each copy back into place. Moving
a path can round one antialiasing sample or colour step differently. The fixture
behind `verify_cached_scene_replay` covers placement, joining and refusal.
Confined to `src/scene.rs` and `src/platform/blade/blade_renderer.rs`.

24 December 2026 retained whole scene (alignment bucket 2, rendering). For one
second after input a window shows its finished scene again at the display rate,
and each time redrew every primitive. `Window::draw` now identifies each finished
scene by its frame. When a scene has no unchanged prefix, Blade draws it into the
retained picture the third time in a row that it is shown, then only copies it. A
scene drawn at half the display rate is shown twice, so it is never stored. The
presents themselves are unchanged. Scenes with platform surfaces are redrawn as
before, and adding a primitive drops the identity. The fixture behind
`verify_cached_scene_replay` covers both rules, and `Window::retained_scene_frame`
is a test-support query.
Confined to `src/scene.rs`, `src/view.rs`, `src/window.rs` and
`src/platform/blade/blade_renderer.rs`.

25 December 2026 partial picture redraws (alignment bucket 2, rendering). A
repaint of the cached view redrew every primitive, usually for a small change.
`Scene::tile_fingerprints` hashes what the retainable content draws in each
64-pixel tile, in drawing sequence. `PrefixPictureCache` compares that with the
picture and with the previous frame. If at most half of the window differs, Blade
clears the differing areas of the picture and draws into them, limited by scissor
rectangles. There are at most eight areas and they never overlap. Otherwise the
earlier rules for drawing and storing apply. Path batches keep their grouping and
position, so pixels are unchanged. Images count as changed when painted again,
because an atlas can reuse the place of a dropped image. A cached view is now
marked as unchanged content after painting as well as after reuse. The fixture
behind `verify_cached_scene_replay` covers fingerprints, areas, path passes and
the picture policy. `Window::retained_content_frame`, a test-support query,
replaces `Window::retained_scene_frame`.
Confined to `src/scene.rs`, `src/view.rs`, `src/window.rs` and
`src/platform/blade/blade_renderer.rs`.

25 December 2026 redraw counts (alignment bucket 2, rendering). Nothing told an
application how often a window is redrawn or how much of it. `Window::draw_stats`
returns running totals of scenes, pointer movements and frames: how each frame
updated the retained picture, the pixels redrawn in it, the primitives submitted
and the path passes. Hex writes them to its session log. Counting does not
allocate or change what is drawn. Platforms without the Blade renderer report
zero for the frame totals. The fixture behind `verify_cached_scene_replay` covers
the frame counts.
Confined to `src/scene.rs`, `src/window.rs`, `src/platform.rs`,
`src/platform/mac/window.rs` and `src/platform/blade/blade_renderer.rs`.

25 December split tool: additive `CursorStyle::Split` uses original scissors
artwork through the existing vector cursor owner, with the crosshair as the
fallback elsewhere. `GPUIApplication` overrides `sendEvent:` to hand a key
release made with Command down to its own window, because NSApplication drops it
and a held key then looks pressed until something else ends it. Every other
event goes to NSApplication unchanged. No workspace FFI or unsafe code is added.

26 December failed-test teardown (test support). `#[gpui::test]` skips its
teardown when a test panics, which kept the failed test's windows and views alive
for the rest of the process. In Hex such a view can hold the one audio output, so
every later test waited for it and failed as well. `TestAppContext` now shuts its
app down when the last context is dropped by a panic. Tests that pass are
unchanged. Confined to `src/app/test_context.rs`.

26 December image retirement (alignment bucket 1, renderer correctness).
After the final key of an atlas page was removed, Blade immediately destroyed
the texture and view. A submitted frame could still sample them, and queued
uploads could still target their slot. The macOS backend submits commands
with unretained references. A failed submission can leave the window waiting
for completion indefinitely.

An empty page now keeps its slot until a frame neither uploads to it nor
draws it, including replayed sprites. Only after the preceding submission has
finished does the renderer destroy the page and recycle its slot. Capture
already waits before encoding. The existing wait in the presentation path
still overlaps submission of the next frame. The offscreen test-support probe
checks replacement, queued upload, replay and reclamation on macOS.
Confined to `src/platform/blade/blade_atlas.rs` and
`src/platform/blade/blade_renderer.rs`.
