"""Policy constants and reviewed boundary tables for Hex local CI selection."""
from __future__ import annotations

import re

POLICY_VERSION = 56
UI_PACKAGES = {"hex-ui", "hex-widgets"}
# Opaque state reaches storage through runtime type IDs, not a Cargo dependency.
# Changes here must be reviewed with the real registration/codec consumers.
RUNTIME_CONSUMERS = {"hex-devices": {"hex-storage"}}
# Reviewed device-persistence unit modules in hex-storage covering opaque
# device state, presets, modulation/automation schemas, and serial units.
# Scopes non-compressor hex-devices edits without running unrelated storage
# integration binaries (e.g. 16s audio_events, 6s provenance).
DEVICE_STORAGE_TEST_FILTERS = (
    "files::",
    "preset::",
    "schema::bound_source_effects::",
    "schema::device_automation::",
    "schema::device_automation_touch::",
    "schema::device_modulation::",
    "schema::native_sources::",
    "schema::sampler_crossfade::",
    "schema::serial_units::",
    "schema::sidechain::",
)
# No cross-crate #[path] shims remain: hex-text and hex-ui-kit are normal
# Cargo dependencies, so owner-boundary selection follows the Cargo graph.
PATH_RUNTIME_CONSUMERS: dict[str, set[str]] = {}
RUNTIME_CONSUMER_NAMES = {name for names in RUNTIME_CONSUMERS.values() for name in names}
TOOLING = {
    ".config/nextest.toml",
    "launch", "scripts/launch-restart.py", "scripts/hex-test-build.py",
    "scripts/hex-test-build.json", "scripts/bundle-macos.sh",
    "scripts/check-cpal-patch.py", "scripts/check-xattr-compat.py", "scripts/check-third-party.py",
    "scripts/ci_plan.py", "scripts/local-ci.py", "scripts/python_test_plan.py", "scripts/ci_checkpoint.py", "scripts/ci_target_storage.py",
    "scripts/test_shards.py", "scripts/python_shards.py",
}
TOOLING_PREFIXES = ("scripts/hex_ci/",)
# Excluded Hex-authored FFI/SHM crates and patched vendored dependencies that sit
# outside the Cargo workspace to keep workspace-wide `unsafe_code = "forbid"`
# intact. Changes inside these crates (or owning adapter crates when
# `trigger_on_owner` is enabled) trigger explicit manifest/third-party checks.
EXCLUDED_FFI_CRATES: dict[str, dict[str, object]] = {
    "mts-esp-master": {
        "prefix": "third_party/mts-esp-master/",
        "manifest": "third_party/mts-esp-master/Cargo.toml",
        "owner": "hex-mts",
        "step_id": "mts-esp-master-tests",
    },
    "hex-shm-ring": {
        "prefix": "third_party/hex-shm-ring/",
        "manifest": "third_party/hex-shm-ring/Cargo.toml",
        "owner": "hex-plugin-host",
        "step_id": "hex-shm-ring-tests",
    },
    "hex-device-abi": {
        "prefix": "third_party/hex-device-abi/",
        "manifest": "third_party/hex-device-abi/Cargo.toml",
        "owner": "hex-device-packages",
        "step_id": "hex-device-abi-tests",
    },
    "cpal": {
        "prefix": "third_party/cpal/",
        "manifest": "third_party/cpal/Cargo.toml",
        "owner": "hex-audio",
        "step_id": "third-party-cpal-checks",
        "check_crate": "cpal",
        "trigger_on_owner": False,
    },
    "gpui": {
        "prefix": "third_party/gpui/",
        "manifest": "third_party/gpui/Cargo.toml",
        "owner": "hex-ui-kit",
        "owners": ("hex-ui-kit", "hex-widgets", "hex-ui", "hex-sandbox", "hex-desktop"),
        "step_id": "third-party-gpui-checks",
        "check_crate": "gpui",
        "trigger_on_owner": False,
    },
}


def excluded_crate_owners(info: dict[str, object]) -> tuple[str, ...]:
    """Return the workspace owner crate(s) for an excluded third_party entry."""
    owners = info.get("owners")
    if owners is not None:
        return tuple(str(name) for name in owners)
    return (str(info["owner"]),)


# Reviewed test-only features that add APIs/tests without changing default behavior,
# so a package's default `cargo test` is a subset of its combined feature run
# (doctests excepted; --all-targets omits them, so plans keep a --doc run).
# Default-feature compilation and cfg(not(feature)) branches stay proven by
# default affected-clippy.
# - hex-ui ui-test-support: enables gpui/test-support (test executor/platform and
#   debug selectors only) and hex-session's overview hooks. Complementary
#   library unit tests are explicitly scheduled by their module prefixes.
#   Its separately selected ui-unit-tier companion gates source-local tests only.
# - hex-session: source-overview-test-support, recording-fault-test-support, and
#   recovery-checkpoint-test-support are purely additive hooks/fault injectors
#   combined into one single test build.
# - hex-engine/hex-export instrument-test-support: probe/fixture modules only.
# - hex-desktop/recording-fault-test-support, hex-audio/stream-test-support,
#   hex-stream/test-support, hex-plugin-host/test-support, hex-media/test-support,
#   hex-mts/test-support, hex-lattice/conformance: reviewed additive test-support
#   features folded so default+feature test once instead of spawning redundant
#   builds. allocation-probe installs a counting global allocator and keeps its
#   own isolated run via SINGLE_RUN_COMPANION_FEATURES.
ADDITIVE_TEST_FEATURES: dict[str, tuple[str, ...]] = {
    "hex-ui": ("ui-test-support",),
    "hex-session": (
        "recording-fault-test-support",
        "recovery-checkpoint-test-support",
        "source-overview-test-support",
    ),
    "hex-engine": ("instrument-test-support",),
    "hex-export": ("instrument-test-support",),
    "hex-desktop": ("recording-fault-test-support",),
    "hex-audio": ("stream-test-support", "worker-test-support"),
    "hex-stream": ("test-support",),
    "hex-plugin-host": ("test-support",),
    "hex-media": ("test-support",),
    "hex-mts": ("test-support",),
    "hex-lattice": ("conformance",),
}
# Non-additive companion features that retain their own dedicated test steps
# (such as allocation-probe or ui-unit-tier) without disqualifying the package's
# reviewed additive features from folding default+feature into a single run.
SINGLE_RUN_COMPANION_FEATURES: dict[str, frozenset[str]] = {
    # The optional profiler is tested and linted as its own extra configuration.
    "hex-ui": frozenset({"ui-unit-tier", "profiling-tools"}),
    "hex-desktop": frozenset({"allocation-probe", "ui-test-support", "profiling-tools"}),
    "hex-audio": frozenset({"allocation-probe", "vst3-sdk-tests"}),
    "hex-stream": frozenset({"allocation-probe"}),
    "hex-plugin-host": frozenset({"allocation-probe", "vst3-sdk-tests"}),
}


# Test-only cfg exclusions whose default lib module runs explicitly in merge plans.
CONTROLLER_PUBLICATION_UNIT = "editor::controller::publication::"
CONTROLLER_SESSION_ACTION_UNIT = "editor::controller::session_action_unit_tests::"
CONTROLLER_SOURCE_BINDING_UNIT = "editor::controller::source_binding_unit_tests::"
UI_DEFAULT_LIB_UNIT_MODULES: dict[str, tuple[str, ...]] = {
    "src/report.rs": ("report::tests::",),
    "src/editor/issue_report.rs": ("editor::issue_report::tests::",),
    "src/update.rs": ("update::tests::cancelled_ready_cannot_block_or_replace_a_new_request",),
    "src/editor/export.rs": ("editor::export::status_tests::",),
    "src/editor/header.rs": ("editor::header::tests::",),
    "src/editor/automation_take_recovery.rs": ("editor::automation_take_recovery::unit_tests::",),
    "src/editor/device_automation.rs": ("editor::device_automation::unit_tests::",),
    "src/editor/device_automation/vst3.rs": ("editor::device_automation::vst3::tests::",),
    "src/editor/edit_cursor.rs": ("editor::edit_cursor::tests::",),
    "src/editor/edit_cursor/hover.rs": ("editor::edit_cursor::hover::tests::",),
    "src/editor/native_automation_recording.rs": ("editor::native_automation_recording::unit_tests::",),
    "src/editor/native_automation_recording/editor_input.rs": ("editor::native_automation_recording::editor_input::tests::",),
    "src/editor/drag_autoscroll.rs": ("editor::drag_autoscroll::tests::",),
    "src/editor/clip_selection.rs": ("editor::clip_selection::unit_tests::",),
    "src/editor/trim.rs": ("editor::trim::tests::",),
    "src/editor/changelog.rs": ("editor::changelog::tests::",),
    "src/editor/device_panel/utility_panel.rs": ("editor::device_panel::utility_panel::tests::",),
    "src/editor/controller_input/monitoring.rs": ("editor::controller_input::monitoring::unit_tests::",),
    "src/editor/controller_input.rs": ("editor::controller_input::tests::",),
    "src/editor/clip_range_fit.rs": ("editor::clip_range_fit::tests::",),
    "src/editor/selection.rs": ("editor::selection::tests::",),
    "src/editor/clip_header_loop.rs": ("editor::clip_header_loop::tests::",),
    "src/editor/clip_loop_handles.rs": ("editor::trim::loop_handles::tests::",),
    "src/editor/browser/history.rs": ("editor::browser::history::tests::",),
    "src/editor/musical_audio_controls.rs": ("editor::musical_audio_controls::tests::",),
    "src/editor/musical_audio_controls/sample_bpm.rs": ("editor::musical_audio_controls::sample_bpm::tests::",),
    "src/editor/tuning/mod.rs": ("editor::tuning::snap_tests::", "editor::tuning::audition_level_unit_tests::"),
    "src/editor/tuning/plots.rs": ("editor::tuning::plots::tests::",),
    "src/editor/session_grid.rs": ("editor::session_grid::tests::",),
    "src/editor/clip_boundary.rs": ("editor::clip_boundary::tests::corner_geometry_is_bounded_and_resolves_again_after_resize",),
    "src/editor/midi_draw.rs": ("editor::midi_draw::tests::",),
    "src/editor/midi_pan.rs": ("editor::midi_pan::tests::",),
    "src/editor/track_performance/tests.rs": ("editor::track_performance::tests::",),
    "src/editor/clip_content_cache.rs": ("editor::clip_content_cache::unit_tests::",),
    "src/editor/track_meters.rs": ("editor::track_meters::tests::",),
    "src/editor/missing_media.rs": ("editor::missing_media::tests::",),
    "src/editor/display_error.rs": ("editor::display_error::tests::",),
    "src/editor/audio_unavailable.rs": ("editor::audio_unavailable::tests::",),
    "src/editor/audio_event_editor/paint.rs": ("editor::audio_event_editor::paint::tests::",),
    "src/editor/audio_event_editor/view/events.rs": ("editor::audio_event_editor::view::events::tests::",),
    "src/editor/navigation_metrics.rs": ("editor::navigation_metrics::tests::",),
    "src/editor/poll_cadence.rs": ("editor::poll_cadence::tests::",),
    "src/editor_backend.rs": ("editor_backend::tests::",),
    "src/editor/truncated_import.rs": ("editor::truncated_import::unit_tests::",),
    "src/editor/timeline_strip.rs": ("editor::timeline_strip::tests::",),
    "src/editor/shortcut_tests.rs": ("editor::shortcut_tests::",),
    "src/editor/scrub_tests.rs": ("editor::scrub::tests::latest_target_replaces_moves_and_release_survives_an_in_flight_destination",),
    "src/editor/sample_recorder/beat_guides.rs": ("editor::sample_recorder::beat_guides::tests::",),
    "src/editor/gain_lane/tests.rs": ("editor::gain_lane::tests::unit_tests::",),
    "src/editor/close.rs": ("editor::close::tests::",),
    "src/editor/recovery.rs": ("editor::recovery::cursor_tests::",),
    "src/editor/project_recovery.rs": ("editor::project_recovery::tests::",),
    "src/editor/dialogs.rs": ("editor::dialogs::tests::",),
    "src/editor/console_returns.rs": ("editor::console_returns::tests::",),
    "src/editor/session_audio_panel.rs": ("editor::session_audio_panel::unit_tests::",),
    "src/editor/save.rs": ("editor::save::tests::",),
    "src/editor/zoom_fit.rs": ("editor::zoom_fit::unit_tests::",),
    "src/editor/browser.rs": ("editor::browser::unit_tests::",),
    "src/editor/track_tags.rs": ("editor::track_tags::tests::normalized_tags_use_only_the_eight_musical_element_colors",),
    "src/editor/menus.rs": ("editor::menus::tests::",),
    "src/editor/device_panel.rs": ("editor::device_panel::chain_layout_unit_tests::", "editor::device_panel::header_style_unit_tests::",),
    "src/editor/device_panel/chain_window.rs": ("editor::device_panel::chain_window::tests::",),
    "src/editor/device_panel/sampler_cursor_tests.rs": ("editor::device_panel::sampler_overview::tests::sampler_cursor_original_frame_mapping_bounds_and_time",),
    "src/editor/device_panel/vst3_parameters/scrollbar.rs": ("editor::device_panel::vst3_parameters::scrollbar::tests::thumb_clamps_extents_and_rejects_invalid_geometry",),
    "src/editor/device_panel/rattle_panel.rs": ("editor::device_panel::rattle_panel::tests::",),
    "src/editor/device_panel/modulators.rs": ("editor::device_panel::modulators::tests::",),
    "src/editor/device_panel/eq_panel/gestures.rs": ("editor::device_panel::eq_panel::gestures::tests::",),
    "src/editor/device_panel/parameter_rows.rs": ("editor::device_panel::parameter_rows::tests::",),
    "src/editor/arrangement_seek.rs": ("editor::arrangement_seek::unit_tests::",),
    "src/editor/arrangement_sections.rs": (
        "editor::arrangement_sections::tests::section_insertion_uses_edges_and_does_not_move_a_clicked_source",
    ),
    "src/editor/device_panel/eq8_panel/graph.rs": ("editor::device_panel::eq8_panel::graph::tests::",),
    "src/editor/device_panel/eq8_panel/group.rs": ("editor::device_panel::eq8_panel::group::tests::",),
    "src/editor/device_panel/eq8_panel/selection.rs": ("editor::device_panel::eq8_panel::selection::tests::",),
    "src/editor/device_panel/eq_panel.rs": ("editor::device_panel::eq_panel::tests::",),
    "src/editor/device_panel/eq_panel/actions.rs": ("editor::device_panel::eq_panel::actions::tests::",),
    "src/editor/fade_handles.rs": ("editor::fade_handles::tests::",),
    "src/editor/controller/submission.rs": ("editor::controller::submission::observation_tests::",),
    "src/editor/controller.rs": (CONTROLLER_SESSION_ACTION_UNIT,
                                   CONTROLLER_SOURCE_BINDING_UNIT),
    "src/editor/arrangement_audio_panel.rs": ("editor::arrangement_audio_panel::tests::",),
    "src/editor/arrangement_audio_panel/tests.rs": ("editor::arrangement_audio_panel::tests::",),
    "src/editor/arrangement_audio_panel/controls.rs": ("editor::arrangement_audio_panel::controls::tests::",),
    "src/editor/device_gesture.rs": ("editor::device_gesture::unit_tests::",),
    "src/editor/device_panel/operator_panel.rs": ("editor::device_panel::operator_panel::tests::",),
    "src/editor/device_panel/operator_panel/algorithms.rs": ("editor::device_panel::operator_panel::algorithms::tests::",),
    "src/editor/device_panel/operator_panel/envelope.rs": ("editor::device_panel::operator_panel::envelope::tests::",),
    "src/editor/device_panel/operator_panel/filter_response.rs": ("editor::device_panel::operator_panel::filter_response::tests::",),
    "src/editor/device_panel/operator_panel/harmonics.rs": ("editor::device_panel::operator_panel::harmonics::tests::",),
    "src/editor/device_panel/operator_panel/lfo_editor.rs": ("editor::device_panel::operator_panel::lfo_editor::tests::",),
    "src/editor/device_panel/operator_panel/pitch_page.rs": ("editor::device_panel::operator_panel::pitch_page::tests::",),
    "src/editor/device_panel/operator_panel/waveform_editor.rs": ("editor::device_panel::operator_panel::waveform_editor::tests::",),
    "src/editor/device_panel/package_panel.rs": ("editor::device_panel::package_panel::tests::",),
    "src/editor/tracks.rs": ("editor::tracks::midi_trim_unit_tests::",),
    "src/editor/pending_clip_move.rs": ("editor::pending_clip_move::tests::",),
    "src/editor/midi_loop.rs": ("editor::midi_ruler::loop_brace::tests::",),
    "src/editor/midi_origin_view.rs": ("editor::midi_origin_view::tests::",),
    "src/editor/midi_loop_notes.rs": ("editor::midi_loop_notes::tests::",),
    "src/editor/waveform_geometry/tests.rs": ("editor::waveform_geometry::tests::",),
    "src/editor/waveform_stretch.rs": ("editor::waveform_stretch::tests::",),
}
UI_DEFAULT_LIB_UNIT_CFG = '#[cfg(all(test, not(feature = "ui-test-support")))]'

# These reviewed gates are test-only fallbacks or None-hook equivalents whose
# default cfg(not(feature)) branch remains compiled and linted by default Clippy.
REVIEWED_EQUIVALENT_FEATURE_CFGS: dict[tuple[str, str], str] = {
    # Only the lint level changes; the method exists in both configurations.
    ("hex-ui", "src/editor/browser/samples.rs"): '#[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]',
    ("hex-ui", "src/editor/clip_boundary.rs"): '#[cfg(not(any(test, feature = "ui-test-support")))]',
    ("hex-ui", "src/editor/trim/geometry.rs"): '#[cfg(all(test, any(feature = "ui-unit-tier", not(feature = "ui-test-support"))))]',
    ("hex-ui", "src/vertical_scrollbar/geometry.rs"): '#[cfg(all(test, any(feature = "ui-unit-tier", not(feature = "ui-test-support"))))]',
    ("hex-session", "src/service/resident_audio/tests/native_automation_recording.rs"): '#[cfg(not(feature = "recording-fault-test-support"))]',
    ("hex-desktop", "tests/native_vst3_plugins/instruments.rs"): '#[cfg(not(feature = "recording-fault-test-support"))]',
    ("hex-stream", "tests/reference_channel.rs"): '#[cfg(not(feature = "test-support"))]',
    ("hex-audio", "src/candidate_custody.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/candidate_custody/eligible_bridge.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/candidate_custody/eligible/preparation.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/prepared/eligible_publication/tests/device_removal.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/prepared/eligible_publication/tests/ordinary.rs"): '#[cfg(not(feature = "stream-test-support"))]',
}
UI_FEATURE_EQUIVALENT_TEST_CFGS = {
    rel: cfg for (pkg, rel), cfg in REVIEWED_EQUIVALENT_FEATURE_CFGS.items() if pkg == "hex-ui"
}
UI_UNIT_TIER_TEST_CFGS = frozenset({
    '#[cfg(all(test, feature = "ui-unit-tier"))]',
    '#[cfg(all(test, any(feature = "ui-test-support", feature = "ui-unit-tier")))]',
    '#[cfg(all(test, any(feature = "ui-unit-tier", feature = "ui-test-support")))]',
})


TEST_CFG = re.compile(r"#\[cfg\((test|all\(test\b[^()]*(\([^()]*\)[^()]*)*\))\)\]")


TEST_ATTRIBUTE = re.compile(r"#\[(?:gpui::)?test\b")
# Unit test targets which compile the owning source directly. Keep their libtest
# names under the original module path so scoped coverage remains observable.
UI_UNIT_TARGETS = {"editor::tempo_input::value::": "unit_editor_logic",
                   "log_viewer::presentation::": "unit_editor_logic",
                   "log_viewer::filter::": "unit_editor_logic",
                   "vertical_scrollbar::geometry::": "unit_editor_logic",
                   "editor::console_track_page::": "unit_editor_logic",
                   "editor::time_move_preview::intervals::tests::": "unit_editor_logic",
                   "editor::browser::geometry::": "unit_editor_logic",
                   "editor::browser::audition_geometry::": "unit_editor_logic",
                   "editor::browser::random_rank::": "unit_editor_logic",
                   "editor::browser::samples::state::": "unit_editor_logic",
                   "editor::browser::scan::": "unit_editor_logic",
                   "editor::group_overview::model::": "unit_editor_logic",
                   "editor::browser::tree::state::": "unit_editor_logic",
                   "editor::arrangement_map::model::": "unit_editor_logic",
                   "editor::arrangement_seek::admission::": "unit_editor_logic",
                   "editor::controller::publication::": "unit_editor_logic",
                   "editor::controller::session_feedback::": "unit_editor_logic",
                   "editor::waveform::paint_geometry::": "unit_editor_logic",
                   "editor::waveform_geometry::grid::": "unit_editor_logic",
                   "editor::waveform_loop::projection::": "unit_editor_logic",
                   "editor::waveform_loop::accepted_root::": "unit_editor_logic",
                   "editor::waveform_stretch::accepted_root::": "unit_editor_logic",
                   "editor::waveform_stretch::projection::": "unit_editor_logic",
                   "editor::drag::geometry::": "unit_timeline",
                   "editor::drag::logic::": "unit_timeline",
                   "editor::loop_rail::geometry::": "unit_timeline",
                   "editor::overview_waveform::": "unit_editor_logic",
                   "editor::waveform_columns::": "unit_editor_logic",
                   "editor::device_panel::device_meter::logic::": "unit_device",
                   "editor::device_panel::header_style::": "unit_editor_logic",
                   "editor::device_panel::eq_panel::axes::": "unit_editor_logic",
                   "editor::device_panel::eq_panel::response::": "unit_editor_logic",
                   "editor::session_audio_panel::playhead::": "unit_editor_logic",
                   "editor::device_panel::vst3_parameters::cache::": "unit_device",
                   "editor::device_panel::vst3_parameters::row_projection::": "unit_device",
                   "editor::midi_cue::timing::": "unit_timeline",
                   "editor::waveform_source::": "unit_editor_logic",
                   "editor::computer_keyboard::state::": "unit_editor_logic",
                   "editor::audio_import_settings::admission::": "unit_editor_logic",
                   "editor::controller::audio_event_correlation::": "unit_editor_logic",
                   "editor::device_automation::plot_geometry::": "unit_automation",
                   "editor::device_panel::eq_panel::group_move::": "unit_device",
                   "editor::device_panel::eq_panel::selection::": "unit_device",
                   "editor::device_panel::eq_panel::slope::": "unit_device",
                   "editor::device_panel::eq_panel::state_edit::": "unit_device",
                   "editor::device_panel::numeric_display::": "unit_device",
                   "editor::device_panel::spectrum_display::": "unit_device",
                   "editor::fade_calculation::": "unit_editor_logic",
                   "editor::fade_handle_geometry::": "unit_editor_logic",
                   "editor::midi_drag::": "unit_piano_roll",
                   "editor::midi_group_drag::": "unit_piano_roll",
                   "editor::midi_canvas::geometry::": "unit_piano_roll",
                   "editor::midi_pitch_viewport::": "unit_piano_roll",
                   "editor::midi_ruler::geometry::": "unit_piano_roll",
                   "editor::midi_scene::": "unit_piano_roll",
                   "editor::midi_selection::": "unit_piano_roll",
                   "editor::midi_source_controls::": "unit_piano_roll",
                   "editor::midi_stroke::": "unit_piano_roll",
                   "editor::midi_velocity::": "unit_piano_roll",
                   "editor::midi_viewport_grid::": "unit_piano_roll",
                   "editor::midi_wheel_mapping::": "unit_piano_roll",
                   "editor::musical_time::": "unit_timeline",
                   "editor::recent_projects::labels::": "unit_editor_logic",
                   "editor::refresh_state::": "unit_editor_logic",
                   "editor::seek::": "unit_timeline",
                   "editor::session_grid::actions::": "unit_editor_logic",
                   "editor::session_navigation::": "unit_editor_logic",
                   "editor::session_route_view::": "unit_editor_logic",
                   "editor::section_launch::geometry::": "unit_editor_logic",
                   "editor::track_latency::presentation::": "unit_editor_logic",
                   "editor::trim::admission::": "unit_editor_logic",
                   "editor::trim::geometry::": "unit_editor_logic",
                   "editor::trim::preview_state::": "unit_editor_logic",
                   "editor::trim::stretch_preview::resolver::": "unit_editor_logic",
                   "editor::signed_frame_viewport::": "unit_timeline",
                   "editor::track_meters::decay::": "unit_editor_logic",
                   "editor::track_meters::follower::": "unit_editor_logic",
                   "editor::track_meters::selection::": "unit_editor_logic",
                   "editor::tracks::clone_source_window::": "unit_editor_logic",
                   "editor::tracks::group_overlap::": "unit_editor_logic",
                   "editor::user_errors::": "unit_editor_logic"}
UI_UNIT_HARNESS_FILES = {"tests/piano_roll_unit/midi_canvas.rs": "unit_piano_roll"}
UI_UNIT_HARNESS_MODULES = {
    "tests/editor_logic_unit/recent_projects.rs": {"editor::recent_projects::labels::"},
    "tests/editor_logic_unit/session_grid.rs": {"editor::session_grid::actions::"},
    "tests/editor_logic_unit/tracks.rs": {
        "editor::tracks::clone_source_window::", "editor::tracks::group_overlap::",
    },
}
UI_UNIT_FEATURES = {"unit_piano_roll": "ui-unit-tier", "unit_timeline": "ui-unit-tier", "unit_automation": "ui-unit-tier", "unit_device": "ui-unit-tier", "unit_section": "ui-unit-tier", "unit_editor_logic": "ui-unit-tier"}
UI_DEFAULT_STANDALONE_TESTS = (
    "track_group_focus", "browser_disclosure_assets", "browser_place_assets",
    "cursor_assets", "midi_audition_icon", "transport_icon_assets",
)
# These standalone targets run separately from a module-scoped library run.
UI_EXTRA_TEST_TARGETS = {"editor::arrangement_focus::": "track_group_focus",
                         "editor::track_hierarchy_indent::": "track_group_focus",
                         "editor::track_reorder::subtree::": "track_group_focus",
                         "editor::midi_recording::pressure_fixture::": "midi_pressure_boundary",
                         "editor::sample_recorder::": "sample_recorder_layout",
                         "editor::device_panel::operator_panel::": "operator_focus",
                         "editor::device_panel::operator_focus_fixture::": "operator_focus",
                         "editor::device_panel::tests::operator_tab_tests::": "operator_focus"}
UI_EXTRA_TEST_FEATURES = {
    "midi_pressure_boundary": "ui-test-support",
    "sample_recorder_layout": "ui-test-support",
    "operator_focus": "ui-test-support",
}
# Reviewed tests for owners whose direct coverage lives in sibling modules.
UI_MODULE_TEST_DEPENDENCIES = {
    "editor_backend::": (
        "editor::recovery::tests::explicit_play_from_recovers_degraded_vst3_at_the_requested_frame",
    ),
    "editor::shortcut_tests::": (
        "editor::edit_cursor_ui_test::ripple_shortcuts_route_to_insert_and_respect_editor_focus",
    ),
    "editor::zoom_fit::tests::": ("editor::zoom_fit::unit_tests::",),
    "editor::browser::ui_test::": ("editor::browser::unit_tests::",),
    "editor::browser::ui_test::scrollbar_ui_tests::": (
        "editor::browser::unit_tests::",
        "editor::browser::ui_test::arrangement_wheel_zoom_is_pointer_anchored_and_does_not_escape_its_timeline",
    ),
    "editor::device_panel::rattle_panel::": (
        "editor::device_panel::tests::rattle_ui_tests::rattle_display_reads_authored_automation_and_manual_draft_precedence",
        "editor::device_panel::tests::rattle_ui_tests::rattle_track_return_panel_fits_and_drive_draft_commits_one_undo",
    ),
    "editor::device_panel::operator_panel::algorithms::": (
        "editor::device_panel::tests::operator_algorithm_ui_tests::",
    ),
    "editor::device_panel::operator_panel::lfo_editor::": (
        "editor::device_panel::tests::operator_navigation_tests::lfo_slot_editor_exposes_waveform_extended_params_and_routes_with_undo",
    ),
    "editor::device_panel::operator_panel::pitch_page::": (
        "editor::device_panel::tests::operator_navigation_tests::pitch_page_binds_bipolar_envelope_transpose_spread_and_destinations_with_undo",
    ),
    "editor::device_panel::operator_panel::waveform_editor::": (
        "editor::device_panel::tests::operator_waveform_editor_tests::",
    ),
    "editor::device_panel::operator_focus_fixture::": (
        "editor::device_panel::tests::operator_tab_tests::",
    ),
    "editor::device_panel::vst3_parameters::scrollbar::": (
        "editor::device_panel::vst3_parameters::tests::vst3_header_and_list_bounds_stay_fixed_across_touch_states",
    ),
    "editor::display_error::": (
        "editor::controller::project_replacement_tests::failed_batch_worker_event_displays_original_path_in_status_and_tooltip",
    ),
    "editor::menus::": (
        "editor::recent_projects::labels::",
        "editor::recent_projects::tests::recent_menu_action_keeps_its_path_after_mru_reordering_and_obeys_open_guard",
        "editor::dialogs::ui_tests::project_menu_without_active_or_after_closed_window_cannot_touch_another_editor",
    ),
    "editor::recent_projects::labels::": (
        "editor::menus::tests::",
        "editor::recent_projects::tests::recent_menu_action_keeps_its_path_after_mru_reordering_and_obeys_open_guard",
        "editor::dialogs::ui_tests::project_menu_without_active_or_after_closed_window_cannot_touch_another_editor",
    ),
    "editor::recent_projects::": (
        "editor::menus::tests::",
        "editor::dialogs::ui_tests::project_menu_without_active_or_after_closed_window_cannot_touch_another_editor",
    ),
    "editor::midi_canvas::created_selection_tests::": ("editor::midi_draw::tests::",),
    "editor::midi_canvas::pending_drag_tests::stroke_preview_tests::capture_tests::": ("editor::midi_draw::tests::",),
    "editor::session_audio_panel::playhead::": ("editor::session_audio_panel::unit_tests::",),
    "editor::device_automation::host_tests::": ("editor::device_automation::unit_tests::",
        "editor::native_automation_recording::unit_tests::",
        "editor::native_automation_recording::editor_input::tests::"),
    "editor::device_automation::tests::": ("editor::device_automation::unit_tests::",),
    "editor::device_automation::vst3::": (
        "editor::device_automation::host_tests::vst3_dotted_guide_tracks_raw_zero_through_delayed_commit_ack",
        "editor::device_automation::host_tests::vst3_first_lane_menu_arms_and_disarms_the_raw_zero_knob",
    ),
    "editor::pending_clip_move::": (
        "editor::clip_drag_ui_test::rendered_move_survives_same_revision_worker_work",
        "editor::clip_drag_ui_test::rendered_move_real_refusal_retires_only_its_matching_fifo_terminal",
        "editor::clip_drag_ui_test::rendered_move_retains_destination_until_real_worker_ack",
        "editor::drag::group_drag_ui_test::group_pending_or_actual_revision_change_refuses_all_members_without_losing_independent_edit",
    ),
    "editor::clip_content_cache::tests::": ("editor::clip_content_cache::unit_tests::",),
    "editor::device_panel::modulators::": (
        "editor::device_panel::tests::modulation_panel_adds_and_maps_an_audio_rate_modulator",
    ),
    "editor::midi_origin_view::": ("editor::clip_drag_ui_test::midi_origin_capture_is_beat_exact_at_both_edges",),
    "editor::midi_origin_view::tests::": ("editor::clip_drag_ui_test::midi_origin_capture_is_beat_exact_at_both_edges",),
    "editor::project_recovery::": (
        "editor::leftover_recovery::tests::launch_offers_each_untitled_leftover_and_sets_a_recovered_foreign_slot_aside",
    ),
    "editor::clip_drag_ui_test::": ("editor::drag_autoscroll::tests::",),
    "editor::drag_autoscroll::resize_pan_tests::": ("editor::drag_autoscroll::tests::",),
    "editor::drag::": ("editor::drag_autoscroll::tests::",),
    "editor::drag::group_drag_ui_test::": ("editor::drag_autoscroll::tests::",),
    "editor::trim::midi_left_extension_ui_tests::": ("editor::drag_autoscroll::tests::",),
    "editor::trim::": ("editor::drag_autoscroll::tests::",),
    "editor::tracks::": (
        "editor::clip_drag_ui_test::rendered_midi_trim_previews_note_geometry_and_commits_release_snap",
        "editor::clip_drag_ui_test::rendered_midi_left_trim_keeps_source_note_timeline_position",
    ),
    "editor::tracks::midi_trim_unit_tests::": (
        "editor::clip_drag_ui_test::rendered_midi_trim_previews_note_geometry_and_commits_release_snap",
        "editor::clip_drag_ui_test::rendered_midi_left_trim_keeps_source_note_timeline_position",
    ),
    "editor::controller_input::": ("editor::controller_input::monitoring::unit_tests::",),
    "editor::midi_canvas::audition_tests::": ("editor::controller_input::monitoring::unit_tests::",),
    "editor::device_panel::tests::eq_ui_tests::graph_layout_tests::": ("editor::device_panel::eq_panel::tests::",),
    "editor::device_panel::tests::eq_ui_tests::": ("editor::device_panel::eq_panel::tests::",),
    "editor::device_panel::tests::header_style_tests::": (
        "editor::device_panel::header_style::",
        "editor::device_panel::header_style_unit_tests::",
    ),
    "editor::arrangement_seek::admission::": ("editor::arrangement_seek::unit_tests::",),
    "editor::arrangement_seek::admission::tests::": ("editor::arrangement_seek::unit_tests::",),
    "editor::arrangement_sections::": ("editor::arrangement_seek::unit_tests::",),
    "editor::edit_cursor::": (
        "editor::edit_cursor_ui_test::clicked_audio_cursor_is_visible_and_e_uses_it_offline",
        "editor::edit_cursor_ui_test::completed_time_selection_survives_idle_ticks_and_remains_rendered",
        "editor::edit_cursor_ui_test::space_restarts_from_selection_then_edit_cursor_and_respects_focus",
    ),
    "editor::edit_cursor_ui_test::": (
        "editor::arrangement_seek::unit_tests::",
        "editor::edit_cursor::tests::",
    ),
    "editor::browser::audition::": ("editor::browser::audition_geometry::",),
    "editor::browser::random::": ("editor::browser::random_rank::",),
    "editor::controller::publication::publication_unit_tests::": (CONTROLLER_PUBLICATION_UNIT,),
    "editor::controller::project_replacement_tests::": (CONTROLLER_PUBLICATION_UNIT,),
    "editor::controller::verified_gain_tests::": (CONTROLLER_PUBLICATION_UNIT,),
    "editor::arrangement_focus::visibility::": (
        "editor::arrangement_focus::tests::section_focus_renders_visible_child_with_nested_group_headers",
        "editor::track_tags::tests::rendered_tag_selection_modifiers_overflow_and_filter_are_view_only",
        "editor::track_tags::tests::folded_matches_stay_selected_and_filter_applies_to_console_headers",
    ),
    "editor::track_hierarchy_indent::": (
        "editor::track_clipboard_ui_test::nested_group_plates_and_poles_join_follow_selection_and_close_at_visible_ends",
        "editor::track_clipboard_ui_test::group_track_header_menu_arrangement",
        "editor::track_clipboard_ui_test::group_track_header_menu_session",
    ),
}
# These geometry modules call one another; a change to one must exercise the
# complete pure boundary rather than only its own test-name prefix.
# These consumers live in larger test modules; a selected ancestor must retain
# the unit owner as well as the specific consumer checks.
UI_PREFIX_COHORTS = [{"editor::device_panel::utility_panel::tests::",
                      "editor::device_panel::tests::utility_gain_is_presented_in_db_and_typed_values_remain_linear_canonical",
                      "editor::device_panel::tests::utility_default_width_and_audio_readouts_use_reference_units"},
                    {"editor::tempo_input::value::",
                      "editor::tempo_input::keyboard_tests::focused_project_arrows_adjust_local_draft_then_commit_exact_micro_bpm",
                      "editor::tempo_input::keyboard_tests::project_steps_preserve_bounds_precision_cancel_invalid_and_composition",
                      "editor::tempo_input::tests::project_tempo_same_value_explicit_commit_collapses_later_points_and_cursor_is_display_only",
                      "editor::tempo_input_ui_test::project_tempo_direct_input_validation_cancel_focus_and_canonical_commit",
                      "editor::tempo_input_ui_test::project_tempo_blur_commits_valid_text_and_invalid_blur_releases_editor_shortcuts",
                      "editor::tempo_input_ui_test::project_tempo_stale_revision_and_project_switch_retire_drafts",
                      "editor::tempo_input_ui_test::project_tempo_cursor_movement_cannot_retarget_an_active_draft"},
                    {"editor::sample_recorder::beat_guides::tests::",
                     "editor::sample_recorder::waveform::tests::take_waveform_drag_selects_exact_original_frames"},
                    {"editor::timeline_strip::tests::",
                     "editor::timeline_strip_ui_tests::arrangement_audio_and_midi_paint_the_same_compact_timeline_surfaces",
                     "editor::timeline_strip_ui_tests::loop_endpoints_exactly_at_viewport_edges_remain_painted"},
                    {"editor::midi_canvas::geometry::",
                     "editor::midi_canvas::creation_tests::held_creation_clamps_to_clip_end_and_positive_minimum"},
                    {"editor::midi_pan::tests::",
                     "editor::midi_canvas::pan_tests::middle_drag_moves_both_axes_without_editing_and_ack_keeps_blank_space",
                     "editor::midi_pan::capture_tests::piano_pan_owns_both_buttons_and_finishes_outside_without_edit"},
                    {"editor::dialogs::tests::pending_import_rejects_same_numeric_track_id_from_a_new_project",
                     "editor::dialogs::ui_tests::one_open_stale_picker_or_confirmation_cannot_replace_a_new_project",
                     "editor::dialogs::ui_tests::native_open_action_survives_editor_focus_loss"},
                    {"editor::save::tests::",
                     "editor::dialogs::ui_tests::one_open_save_current_completes_original_selection_after_success",
                     "editor::save::ui_tests::older_format_explicit_overwrite_warns_once_and_save_as_keeps_original"},
                    {"editor::gain_lane::tests::unit_tests::",
                     "editor::automation_view::tests::foreground_curve_owns_pointer_and_released_marker_until_exact_worker_terminal",
                     "editor::automation_view::tests::earlier_completion_cannot_retire_released_gain_preview_and_own_refusal_does",
                     "editor::gain_lane::tests::native::occupied_pointer_move_refuses_before_actor_and_keeps_visible_draft"},
                    {"editor::midi_loop_notes::tests::",
                     "editor::midi_ruler::geometry::",
                     "editor::midi_ruler::loop_brace::tests::",
                     "editor::midi_loop_notes::tests::rendered_long_loop_paints_every_repeat_without_a_sample_badge",
                     "editor::midi_loop_notes::tests::rendered_tiled_loop_paints_one_sprite_per_visible_tile",
                     "editor::midi_loop_notes::tests::rendered_long_loop_trim_preview_paints_every_visible_repeat",
                     "editor::midi_ruler::tests::marker_drag_at_nonzero_arrangement_placement_acks_once_and_preserves_other_state",
                     "editor::midi_ruler::tests::marker_cancels_on_escape_focus_viewport_competing_ack_and_clip_retirement",
                     "editor::midi_ruler::loop_tests::loop_capture_cancel_and_stale_frame_preserve_source_and_transport",
                     "editor::midi_ruler::loop_tests::console_loop_resize_enable_and_roundtrip_leave_arrangement_source_unchanged"},
                     {"editor::time_move_preview::intervals::tests::",
                      "editor::time_move_preview::visual_tests::fragment_titles_cuts_crops_and_compact_body_preserve_source_mapping",
                      "editor::edit_cursor_ui_test::audio_time_move_preview_masks_overlaps_and_restores_when_cancelled",
                      "editor::edit_cursor_ui_test::midi_time_move_preview_translates_cached_notes_to_the_destination",
                      "editor::edit_cursor_ui_test::pending_time_move_preview_survives_until_worker_failure_then_restores_source"},
                    {"editor::browser::samples::state::",
                      "editor::browser::ui_test::samples_catalog_combines_roots_and_active_place_indexed_search",
                      "editor::browser::ui_test::all_search_unions_samples_folder_and_devices_and_preserves_identity_on_refresh",
                      "editor::browser::ui_test::browser_samples_count_tracks_hierarchy_items_and_flat_sample_matches",
                      "editor::browser::ui_test::browser_history_ui_test::review_history_waits_for_the_used_catalog_not_an_unrelated_scan",
                      "editor::browser::folder_places_ui_test::moved_place_shows_missing_and_relocates_with_icon_order_and_samples",
                      "editor::missing_media::ui_tests::sample_catalog_matches_are_offered_then_relinked_all_at_once",
                      "editor::browser::ui_test::search_selection::toggle_fixture_same_root_retains_actual_catalog_job_after_view_and_caller_drop"},
                     {"editor::browser::tree::state::",
                      "editor::browser::ui_test::browser_inline_tree_nested_keyboard_refresh_and_hover_retain_identity",
                      "editor::browser::ui_test::browser_tree_same_name_files_keep_distinct_preview_paths_and_bounded_labels",
                      "editor::browser::ui_test::browser_tree_refresh_updates_expanded_branch_hidden_by_indexed_query",
                      "editor::browser::ui_test::browser_folder_expansion_preserves_its_position_when_an_earlier_branch_closes",
                      "editor::browser::ui_test::browser_history_ui_test::review_readiness_obsolete_tree_worker_does_not_hold_saved_root"},
                    {"editor::browser::audition_geometry::",
                     "editor::browser::ui_test::browser_waveform_click_is_manual_positioned_audition_and_retains_focus",
                     "editor::browser::ui_test::browser_audition_row_observes_pcm_completion_and_stop_without_project_transport"},
                    {"editor::browser::random_rank::",
                     "editor::browser::ui_test::random_ui_tests::random_button_and_r_reveal_offscreen_audio_and_share_auto_audition",
                     "editor::browser::ui_test::random_ui_tests::random_pick_obeys_all_search_projection_and_empty_results_leave_playback_unchanged"},
                    {"editor::browser::scrollbar::",
                     "editor::browser::ui_test::scrollbar_ui_tests::browser_thumb_tracks_wheel_and_drag_without_selection_or_audition",
                     "editor::browser::ui_test::scrollbar_ui_tests::browser_thumb_recomputes_after_filter_and_resize_and_retires_capture"},
                    {"editor::browser::geometry::",
                     "editor::browser::ui_test::browser_right_edge_drag_resizes_and_release_stops_resizing",
                     "editor::browser::ui_test::browser_audio_drag_floats_outside_lanes_locks_preview_and_imports_exact_candidate",
                     "editor::track_layout_ui_test::empty_project_main_header_width_handle_uses_current_window_limit"},
                    {"editor::browser::scan::",
                     "editor::browser::ui_test::browser_source_transition_discards_late_scan_and_keeps_query_and_keyboard_scope",
                     "editor::browser::ui_test::place_correctness_reselect_gates_cached_rows_and_old_audition_callbacks",
                     "editor::browser::ui_test::place_correctness_refresh_retains_identity_only_after_current_success",
                     "editor::browser::ui_test::browser_inline_tree_nested_keyboard_refresh_and_hover_retain_identity",
                     "editor::browser::ui_test::browser_history_ui_test::browser_history_missing_place_remains_recoverable_and_late_scan_cannot_retarget"},
                    {"editor::loop_rail::geometry::",
                     "editor::loop_rail::loop_bar_ui_tests::review_ui_tests::minimum_frame_bar_body_keeps_move_even_when_pointer_rounds_to_end",
                     "editor::loop_rail::loop_bar_ui_tests::review_ui_tests::narrow_loop_center_drag_preserves_whole_range_at_two_zoom_levels",
                     "editor::loop_rail::loop_bar_ui_tests::review_ui_tests::viewport_edge_caps_resize_the_existing_loop_instead_of_painting_a_new_range",
                     "editor::loop_rail::pending_ui_tests::replacement_loop_stays_painted_until_its_real_response_installs"},
                    {"editor::device_panel::eq8_panel::graph::tests::",
                     "editor::device_panel::eq8_panel::group::tests::",
                     "editor::device_panel::eq8_panel::selection::tests::",
                     "editor::device_panel::tests::eq8_marquee_tests::eq8_group_drag_cancel_and_blank_selection_never_remove_fixed_device",
                     "editor::device_panel::tests::eq8_marquee_tests::eq8_marquee_group_move_and_disable_each_commit_one_undo"},
                    {"editor::device_panel::chain_layout_unit_tests::",
                     "editor::device_panel::chain_window::tests::",
                     "editor::device_panel::parameter_rows::tests::",
                     "editor::device_panel::tests::chain_window_tests::short_chain_window_does_not_add_scroll_extent",
                     "editor::device_panel::tests::clipped_overflow_card_cannot_restore_a_drop_preview_outside_the_rail",
                     "editor::device_panel::tests::keyboard_navigation_tests::arrows_step_devices_and_paste_lands_in_the_clicked_gap",
                     "editor::device_panel::tests::parameter_rows_tests::generic_track_effect_rows_preserve_extent_identity_and_pins"},
                    {"editor::device_panel::operator_panel::tests::",
                     "editor::device_panel::tests::operator_tab_tests::operator_tab_cycles_rendered_controls_in_both_directions_without_project_edits",
                     "editor::device_panel::tests::operator_waveform_editor_tests::waveform_cycle_updates_from_real_partial_edits_and_undo"},
                    {"editor::device_panel::operator_panel::envelope::tests::",
                     "editor::device_panel::tests::operator_envelope_reference_ui_tests::other_envelopes_refresh_without_stealing_selection_and_reuse_repaint_geometry"},
                    {"editor::device_panel::operator_panel::filter_response::tests::",
                     "editor::device_panel::tests::operator_filter_response_tests::native_filter_display_fits_reuses_cache_and_follows_real_control_history",
                     "editor::device_panel::tests::operator_filter_response_tests::filter_curve_keeps_released_parameter_preview_across_completed_repaints"},
                    {"editor::device_panel::operator_panel::harmonics::tests::",
                     "editor::device_panel::tests::operator_waveform_editor_tests::waveform_cycle_updates_from_real_partial_edits_and_undo"},
                    {"editor::arrangement_audio_panel::tests::controls_map_to_typed_clip_edits_and_loop_toggle",
                     "editor::arrangement_audio_panel::tests::gain_steps_use_db_units_and_refuse_the_bounds",
                     "editor::arrangement_audio_panel::tests::invalid_edges_and_overflow_refuse_without_partial_command",
                     "editor::arrangement_audio_panel::tests::review_play_start_uses_retained_source_looping_independent_of_placement_mode",
                     "editor::arrangement_audio_panel::controls::tests::",
                     "editor::arrangement_audio_panel::controls::pitch_ui_tests::pitch_knob_real_worker_history_entry_reset_group_scope_and_save_reopen",
                     "editor::arrangement_audio_panel::controls::pitch_ui_tests::pitch_release_keeps_its_draft_until_accepted_or_refused_ack",
                     "editor::arrangement_audio_panel::controls::ui_tests::clip_slider_cancel_and_frozen_release_wait_for_own_terminal",
                     "editor::arrangement_audio_panel::tests::length_worker_returns::placed_length_ordinary_trim_real_worker_control",
                     "editor::arrangement_audio_panel::tests::review_placed_mode_only_change_invalidates_captured_control"},
                    {"editor::arrangement_map::model::",
                      "editor::arrangement_map::tests::main_lane_paints_canonical_intervals_at_the_ruler_scale",
                      "editor::arrangement_focus::visibility::",
                      "editor::group_overview::model::",
                      "editor::group_overview::tests::",
                      "editor::arrangement_sections::tests::section_lower_body_paints_all_tracks_without_section_edit_even_when_focused"},
                    {"editor::arrangement_sections::tests::section_has_opaque_chamfered_fill_and_compact_header_across_palettes_and_layouts",
                     "editor::arrangement_main_track_ui_test::clips_and_main_sections_share_grid_endpoints_through_fractional_pan_and_resize",
                     "editor::group_overview::tests::native_group_preview_tracks_viewport_content_removal_and_undo",
                     "editor::arrangement_map::tests::main_lane_paints_canonical_intervals_at_the_ruler_scale"},
                    {"editor::section_launch::geometry::",
                     "editor::arrangement_sections::tests::launch_action_geometry_matches_raw_exclusion_without_enlarging_tiny_sections",
                     "editor::arrangement_sections::tests::section_autoplay_click_dispatches_stateless_loop_and_toggle_off_cancels"},
                    {"editor::track_latency::presentation::",
                     "editor::track_latency::tests::view_action_mounts_the_indicator_in_actual_headers",
                     "editor::track_performance::tests::view_actions_fit_independent_indicators_in_arrangement_and_console_headers"},
                    {"editor::trim::admission::",
                     "editor::trim::resize_terminal_tests::restart_offline_pending_work_blocks_actual_resize_capture_until_completion",
                     "editor::trim::resize_release_tests::resize_escape_stale_generation_pending_refusal_and_no_motion_do_not_retain_a_commit"},
                    {"editor::trim::geometry::",
                     "editor::clip_drag_ui_test::rendered_audio_trim_updates_the_clip_waveform_geometry_and_commits_release_snap",
                     "editor::clip_drag_ui_test::rendered_audio_trim_release_upper_rail_commits_captured_clip_and_actual_worker_ack",
                     "editor::clip_drag_ui_test::rendered_midi_trim_previews_note_geometry_and_commits_release_snap",
                     "editor::track_compact_ui_test::compact_audio_and_midi_trim_edges_keep_title_and_exact_preview_until_cancel"},
                    {"editor::trim::preview_state::",
                     "editor::trim::resize_release_tests::normal_resize_preserves_visible_extent_and_source_through_release_and_ack",
                     "editor::trim::resize_release_tests::midi_resize_keeps_released_geometry_until_actual_worker_ack_and_one_history_step",
                     "editor::trim::loop_ui_tests::clip_loop_outer_real_pointer_retains_released_paint_and_one_worker_history_edge",
                     "editor::trim::midi_stretch_ui_tests::midi_shift_stretch_both_edges_projects_notes_through_release_ack_and_one_undo"},
                    {"editor::trim::stretch_preview::resolver::",
                     "editor::trim::stretch_limit_tests::",
                     "editor::trim::resize_release_tests::shift_resize_preserves_visible_extent_through_release_and_real_worker_ack",
                     "editor::clip_drag_ui_test::shift_edge_stretch_previews_live_and_stationary_modifier_changes_dispatch_one_edit",
                     "editor::drag_autoscroll::resize_pan_tests::resize_pan_preserves_stationary_snap_and_shift_stretch_preview_release",
                     "editor::drag_autoscroll::resize_pan_tests::inward_pan_then_supported_stretch_release_commits_once_and_undoes"},
                     {"editor::controller::session_feedback::",
                      "editor::controller::tests::earlier_session_rejection_is_not_reported_as_consumed",
                      "editor::action_outcome_ui_tests::editor_reports_each_rejection_and_keeps_reader_through_retirement"},
                     {"editor::waveform_stretch::projection::",
                      "editor::waveform_stretch::tests::geometry_cache_replaces_preview_snapshot_and_distinguishes_source_and_map"},
                     {"editor::waveform_loop::accepted_root::",
                      "editor::waveform::resize_tests::shift_stretch_keeps_live_sample_varied_waveforms_visible",
                      "editor::waveform::resize_tests::trim_keeps_sample_varied_waveforms_visible_with_warp_on_and_off"},
                     {"editor::waveform_geometry::grid::",
                      "editor::waveform::resize_tests::silent_left_prefix_keeps_waveform_and_geometry_through_real_worker_ack"},
                     {"editor::drag::geometry::", "editor::drag::logic::",
                      "editor::clip_drag_ui_test::rendered_move_retains_destination_until_real_worker_ack",
                      "editor::drag::group_drag_ui_test::stationary_group_snap_modifier_uses_one_anchor_delta_and_authoritative_release"},
                     {"editor::session_grid::actions::", "editor::delete_ui_tests::",
                      "editor::controller::session_action_unit_tests::launch_and_transport_actions_have_explicit_play_intents",
                      "editor::controller::session_action_unit_tests::project_edit_backpressure_preserves_transport_but_invalidates_session_actions",
                      "editor::session_navigation_ui_test::scene_launch_leads_the_caption_and_uses_the_guarded_offline_action",
                      "editor::context_menu::tests::global_launch_dropdown_renders_all_choices_and_restores_focus_without_project_edits",
                      "editor::device_panel::tests::device_comparison_tests::device_comparison_metadata_pending_callback_then_applied_authoring_is_not_a_new_ack"},
                    {"editor::tracks::clone_source_window::",
                     "editor::tracks::overlap_tests::held_midi_drag_keeps_actual_note_paint_and_colored_name_below_header",
                     "editor::tracks::overlap_tests::held_processed_audio_drag_reuses_ready_root_on_lane_and_floating",
                     "editor::tracks::overlap_tests::held_looped_warp_drag_keeps_last_ready_content_in_mixed_copy_group"},
                    {"editor::tracks::group_overlap::",
                     "editor::drag::group_drag_ui_test::group_overlap_is_passive_clipped_and_excludes_selected_originals_in_both_modes",
                     "editor::drag::group_drag_ui_test::review_group_landing_paints_unselected_overwrite_victim",
                     "editor::audio_event_editor::paint::tests::replacement_accents_follow_occupied_victims_and_range_overwrite_semantics",
                     "editor::audio_event_editor::workflow_tests::event_overlap_accent_covers_only_replaced_audio_and_survives_release"},
                    {"editor::console_track_page::",
                     "editor::browser::console_drop_ui_test::console_column_paged_narrow_target_uses_painted_anchor_and_rejects_stale_source",
                     "editor::session_track_reorder_ui_test::session_group_band_survives_paging_past_its_parent",
                     "editor::session_track_reorder_ui_test::console_page_turn_rejects_fold_and_window_changes",
                     "editor::track_clipboard_ui_test::console_fold_hides_cells_navigation_and_invalidates_column_frame",
                     "editor::track_meters::selection::",
                     "editor::track_meters::tests::steady_state_meter_ticks_reuse_the_staging_buffers"},
                    {"log_viewer::scrollbar::",
                     "log_viewer::scrollbar::tests::native_scrollbar_tracks_wheel_outside_release_escape_and_preserves_selection_copy",
                     "log_viewer::scrollbar::tests::page_refresh_resize_and_deactivation_retire_old_scroll_captures"},
                    {"log_viewer::filter::",
                     "log_viewer::tests::rapid_filter_changes_install_only_the_latest_result",
                     "log_viewer::copy_tests::copy_all_uses_frozen_filters_and_real_clipboard_and_read_failures_keep_previous_copy",
                     "log_viewer::copy_tests::filtered_excerpt_reports_empty_limits_and_failed_clipboard_confirmation"},
                    {"log_viewer::presentation::",
                     "log_viewer::tests::severity_badges_keep_rows_readable_and_copy_original_records",
                     "log_viewer::tests::long_log_rows_stay_within_their_visual_bounds",
                     "log_viewer::copy_tests::copy_all_uses_frozen_filters_and_real_clipboard_and_read_failures_keep_previous_copy",
                     "log_viewer::copy_tests::filtered_excerpt_reports_empty_limits_and_failed_clipboard_confirmation"}]
UI_UNIT_COHORTS = [{"editor::device_panel::eq_panel::axes::", "editor::device_panel::eq_panel::response::"},
                   {"editor::midi_canvas::geometry::", "editor::midi_drag::", "editor::midi_group_drag::", "editor::midi_scene::", "editor::midi_selection::", "editor::midi_stroke::", "editor::midi_velocity::", "editor::midi_viewport_grid::"},
                   {"editor::device_panel::eq_panel::group_move::", "editor::device_panel::eq_panel::gestures::"},
                   {"editor::musical_time::", "editor::seek::", "editor::signed_frame_viewport::", "editor::viewport::"},
                   {"editor::refresh_state::", "editor::track_meters::decay::", "editor::track_meters::follower::", "editor::track_meters::scale::"},
                   {"editor::midi_cue::", "editor::midi_cue::timing::", "editor::clip_range_fit::"},
                   {"editor::device_panel::vst3_parameters::", "editor::device_panel::vst3_parameters::row_projection::"},
                   {"editor::session_audio_panel::", "editor::session_audio_panel::playhead::"},
                   {"editor::overview_waveform::", "editor::waveform_columns::",
                    "editor::browser::ui_test::browser_hover_and_selection_keep_selected_waveform_and_surroundings_stable",
                    "editor::sampler_parameter::tests::source_hints_and_paint_require_same_view_source_facts_and_context",
                    "editor::waveform_source::", "editor::waveform::", "editor::waveform_geometry::",
                    "editor::waveform_geometry::grid::",
                    "editor::waveform_loop::", "editor::waveform_loop::projection::",
                    "editor::waveform_stretch::", "editor::waveform_stretch::accepted_root::",
                    "editor::waveform_stretch::projection::",
                    "editor::audio_event_editor::tests::moved_and_pasted_waveform_positions_read_event_composed_pcm",
                    "editor::audio_event_editor::free_placement_tests::finite_frame_drag_preserves_the_cycle_markers_and_root_waveform"}]
# Recovery's real prepared-audio test is a sibling so importing its state into
# the unit binary cannot also compile and run the integration fixture there.
UI_INTEGRATION_PAIRS = {"editor::automation_take_recovery::unit_tests::": "editor::automation_take_recovery::tests::",
                        "editor::selection::tests::": "editor::controller::project_replacement_tests::worker_snapshots_and_undo_keep_the_last_user_detail_focus",
                        "editor::session_audio_panel::unit_tests::": "editor::session_audio_panel::tests::",
                        "editor::waveform_geometry::grid::": "editor::waveform_geometry::tests::",
                        "editor::overview_waveform::": "editor::browser::ui_test::browser_hover_and_selection_keep_selected_waveform_and_surroundings_stable",
                        "editor::waveform_columns::": "editor::sampler_parameter::tests::source_hints_and_paint_require_same_view_source_facts_and_context",
                        "editor::device_panel::eq_panel::response::": "editor::device_panel::tests::eq_ui_tests::graph_layout_tests::eq_axis_labels_are_logarithmic_nonoverlapping_and_keep_the_plot_hit_map",
                        "editor::computer_keyboard::state::": "editor::computer_keyboard::tests::",
                        "editor::recovery_state::": "editor::recovery_state_integration_tests::",
                        "editor::audio_import_settings::admission::": "editor::track_defaults::",
                        "editor::controller::audio_event_correlation::": "editor::controller::sampler_native_ui_protocol_tests::",
                        "editor::controller::source_binding_unit_tests::": "editor::controller::sampler_native_ui_protocol_tests::worker_preview_ack_waits_for_exact_submission_metadata",
                        "editor::fade_calculation::": "editor::fades::",
                        "editor::fade_handle_geometry::": "editor::fade_handles::",
                        "editor::midi_wheel_mapping::": "editor::midi_wheel::",
                        "editor::refresh_state::": "editor::output_meter_ui_test::",
                        "editor::session_grid::actions::": "editor::session_grid::tests::",
                        "editor::session_navigation::": "editor::session_navigation_ui_test::",
                        "editor::track_meters::selection::": "editor::track_meters::tests::",
                        "editor::track_meters::decay::": "editor::track_meters::tests::",
                        "editor::track_meters::follower::": "editor::track_meters::main_output::tests::",
                        "editor::poll_cadence::tests::": "editor::poll_cadence::ui_tests::"}
MOD_LINE = re.compile(r"(pub(\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
INLINE_MOD_LINE = re.compile(r"(pub(\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
PATH_ATTRIBUTE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
_RUST_STR_OR_COMMENT = re.compile(r'//.*$|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])\'')



WAVEFORM_PAINT_GEOMETRY_UNIT = "editor::waveform::paint_geometry::"
WAVEFORM_PAINT_GEOMETRY_TESTS = {
    "editor::audio_event_editor::free_placement_tests::finite_frame_drag_preserves_the_cycle_markers_and_root_waveform",
    "editor::audio_event_editor::tests::moved_and_pasted_waveform_positions_read_event_composed_pcm",
    "editor::audio_event_editor::workflow_tests::cut_publishes_clipboard_on_ack_and_paste_survives_save_reopen_with_original_media",
    "editor::fade_handles::ui_tests::released_two_axis_fade_stays_painted_until_real_worker_ack",
    "editor::fades::musical_tests::transformed_cropped_musical_fades_keep_readouts_reset_adjust_and_projected_curve",
    "editor::waveform::tests::waveform_canvas_paints_full_clip_extent",
    "editor::waveform::waveform_header_ui_test::waveform_body_painter_stays_below_ordinary_selected_and_looped_headers",
    "editor::waveform_geometry::tests::event_detail_keeps_a_transient_in_its_visible_column",
}
CONTROLLER_PUBLICATION_TESTS = {
    "editor::controller::tests::earlier_session_rejection_is_not_reported_as_consumed",
    "editor::controller::comparison_source_binding_tests::comparison_exact_source_maps_verified_observations_without_status_oscillation_or_old_ack_promotion",
    "editor::controller::project_replacement_tests::receive_preserves_fresh_installation_through_edits_and_failed_open",
    "editor::controller::project_replacement_tests::stopped_restore_installs_fresh_without_replacing_project_or_losing_policy_to_later_edits",
    "editor::controller::sampler_native_ui_protocol_tests::worker_preview_ack_waits_for_exact_submission_metadata",
    "editor::controller::verified_gain_tests::verified_preview_submission_waits_for_exact_view_without_canonical_promotion",
}
WAVEFORM_PAINT_GEOMETRY_CONSUMERS = {
    "crates/hex-ui/src/editor/audio_event_editor/waveform_preview.rs",
    "crates/hex-ui/src/editor/audio_event_editor/free_placement_tests.rs",
    "crates/hex-ui/src/editor/audio_event_editor/tests.rs",
    "crates/hex-ui/src/editor/audio_event_editor/workflow_tests.rs",
    "crates/hex-ui/src/editor/fade_handles_ui_test.rs",
    "crates/hex-ui/src/editor/fades/musical_tests.rs",
    "crates/hex-ui/src/editor/tracks.rs",
    "crates/hex-ui/src/editor/waveform_geometry.rs",
    "crates/hex-ui/src/editor/waveform_header_ui_test.rs",
}


# Build-speed and debug-info profile keys: they change codegen, never program
# semantics. debug-assertions, overflow-checks, panic, lto and rpath stay unreviewed.
PROFILE_SAFE_KEYS = {"opt-level", "debug", "codegen-units", "incremental", "split-debuginfo", "strip"}
PROFILE_PACKAGE = re.compile(r'profile\.[A-Za-z0-9_-]+\.package\."?([A-Za-z0-9_-]+)"?')


# A base advance through these inputs can change every compiled configuration.
CARRY_BLOCKING_NAMES = {"Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml", "rust-toolchain"}

