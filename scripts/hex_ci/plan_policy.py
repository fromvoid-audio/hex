"""Policy constants and reviewed boundary tables for Hex local CI selection."""
from __future__ import annotations

import re

POLICY_VERSION = 58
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
    "xattr": {
        "prefix": "third_party/xattr/",
        "manifest": "third_party/xattr/Cargo.toml",
        "owner": "hex-ui-kit",
        "owners": ("hex-ui-kit", "hex-widgets", "hex-ui", "hex-sandbox", "hex-desktop"),
        "step_id": "third-party-xattr-checks",
        "check_crate": "xattr",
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
    "hex-native-audio": ("recording-fault-test-support",),
    "hex-ui-model": ("test-support",),
}
# Non-additive companion features that retain their own dedicated test steps
# (such as allocation-probe or ui-unit-tier) without disqualifying the package's
# reviewed additive features from folding default+feature into a single run.
SINGLE_RUN_COMPANION_FEATURES: dict[str, frozenset[str]] = {
    # The optional profiler is tested and linted as its own extra configuration.
    "hex-ui": frozenset({"ui-unit-tier", "profiling-tools"}),
    # `asio` only adds a Windows driver, which needs a separate SDK.
    "hex-desktop": frozenset({"allocation-probe", "asio", "ui-test-support", "profiling-tools"}),
    "hex-audio": frozenset({"allocation-probe", "asio", "vst3-sdk-tests"}),
    "hex-stream": frozenset({"allocation-probe"}),
    "hex-plugin-host": frozenset({"allocation-probe", "vst3-sdk-tests"}),
    "hex-native-audio": frozenset({"allocation-probe"}),
}


# Test-only cfg exclusions whose default lib module runs explicitly in merge plans.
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
    "src/editor/device_automation/transform_box.rs": ("editor::device_automation::transform_box::tests::",),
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
    "src/editor/midi_pitch_viewport.rs": ("editor::midi_pitch_viewport::tests::",),
    "src/editor/seek.rs": ("editor::seek::tests::",),
    "src/editor/signed_frame_viewport.rs": ("editor::signed_frame_viewport::tests::",),
    "src/editor/waveform_overrange.rs": ("editor::waveform_overrange::tests::",),
    "src/editor/waveform_geometry/tests.rs": ("editor::waveform_geometry::tests::",),
    "src/editor/waveform_stretch.rs": ("editor::waveform_stretch::tests::",),
    "src/editor/device_panel/device_add.rs": ("editor::device_panel::device_add::tests::",),
    "src/editor/keybindings.rs": ("editor::keybindings::tests::",),
    "src/editor/audio_event_editor/mod.rs": ("editor::audio_event_editor::intent_epoch_tests::",),
    "src/editor/transport/controls.rs": ("editor::transport::controls::tests::",),
    "src/editor/recovery/mod.rs": ("editor::recovery::classification_tests::", "editor::recovery::cursor_tests::"),
    "src/editor/screenshot_showcase.rs": ("editor::screenshot_showcase::tests::",),
    "src/editor/tuning/edits.rs": ("editor::tuning::edits::snap_tests::",),
    "src/editor/tuning/view.rs": ("editor::tuning::view::tests::",),
}
UI_DEFAULT_LIB_UNIT_CFG = '#[cfg(all(test, not(feature = "ui-test-support")))]'

# These reviewed gates are test-only fallbacks or None-hook equivalents whose
# default cfg(not(feature)) branch remains compiled and linted by default Clippy.
REVIEWED_EQUIVALENT_FEATURE_CFGS: dict[tuple[str, str], str] = {
    # Only the lint level changes; the method exists in both configurations.
    ("hex-ui", "src/editor/arrangement_focus/fixture.rs"): '#[cfg(not(feature = "ui-test-support"))]',
    ("hex-ui", "src/editor/browser/samples.rs"): '#[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]',
    ("hex-ui", "src/editor/browser/samples/state.rs"): '#[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]',
    ("hex-ui", "src/editor/clip_boundary.rs"): '#[cfg(not(any(test, feature = "ui-test-support")))]',
    # Spectrum fixtures exist only in the rendered harness. Production and
    # default tests both clear disconnected spectrum results.
    ("hex-ui", "src/editor/controller/tick/audio_publish.rs"): '#[cfg(not(all(test, feature = "ui-test-support")))]',
    ("hex-ui", "src/editor/device_automation/paint/mod.rs"): '#[cfg(all(test, not(feature = "ui-test-support")))]',
    ("hex-ui", "src/editor/device_panel/eq_panel/node_geometry.rs"): '#[cfg(all(test, not(feature = "ui-test-support")))]',
    # The headless header test observes a move request instead of calling the
    # native window API. The default build still compiles the native call.
    ("hex-ui", "src/editor/header.rs"): '#[cfg(not(all(test, feature = "ui-test-support")))]',
    ("hex-ui", "src/lib.rs"): '#[cfg(any(feature = "ui-test-support", all(test, feature = "ui-unit-tier")))]',
    # These source-local tests run in the default library and unit tier.
    **{("hex-ui", path): '#[cfg(all(test, any(feature = "ui-unit-tier", not(feature = "ui-test-support"))))]'
       for path in (
           "src/editor/device_automation/transform_box.rs",
           "src/editor/midi_pitch_viewport.rs",
           "src/editor/midi_ruler/geometry.rs",
           "src/editor/seek.rs",
           "src/editor/signed_frame_viewport.rs",
           "src/editor/trim/geometry.rs",
           "src/editor/waveform_geometry/tests.rs",
           "src/editor/waveform_overrange.rs",
           "src/vertical_scrollbar/geometry.rs",
       )},
    ("hex-ui", "src/editor/musical_audio_controls/sliders.rs"): '#[cfg(all(test, not(feature = "ui-test-support")))]',
    ("hex-session", "src/service/resident_audio/tests/native_automation_recording.rs"): '#[cfg(not(feature = "recording-fault-test-support"))]',
    ("hex-desktop", "tests/native_vst3_plugins/instruments.rs"): '#[cfg(not(feature = "recording-fault-test-support"))]',
    # Unit tests take the fixed-grid branch in both configurations; the feature
    # only lends it to other crates' fixtures.
    ("hex-ui-model", "src/signed_musical_time.rs"): '#[cfg(not(any(test, feature = "test-support")))]',
    ("hex-stream", "tests/reference_channel.rs"): '#[cfg(not(feature = "test-support"))]',
    ("hex-audio", "src/candidate_custody.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/candidate_custody/eligible_bridge.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/candidate_custody/eligible/preparation.rs"): '#[cfg(not(feature = "stream-test-support"))]',
    ("hex-audio", "src/lifecycle/retirement.rs"): '#[cfg(not(feature = "worker-test-support"))]',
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
from hex_ci.plan_ui_policy import (  # noqa: F401
    CONTROLLER_PUBLICATION_UNIT,
    UI_DEFAULT_STANDALONE_TESTS,
    UI_EXTRA_TEST_FEATURES,
    UI_EXTRA_TEST_TARGETS,
    UI_INTEGRATION_PAIRS,
    UI_MODULE_TEST_DEPENDENCIES,
    UI_PREFIX_COHORTS,
    UI_UNIT_COHORTS,
    UI_UNIT_FEATURES,
    UI_UNIT_HARNESS_FILES,
    UI_UNIT_HARNESS_MODULES,
    UI_UNIT_TARGETS,
)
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

