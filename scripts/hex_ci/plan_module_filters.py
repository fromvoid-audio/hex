"""Per-owner libtest filter resolution for module-scoped merge plans."""
from __future__ import annotations

from pathlib import Path

from hex_ci import plan_modules as _pm
from hex_ci.plan_policy import (
    CONTROLLER_PUBLICATION_TESTS,
    CONTROLLER_PUBLICATION_UNIT,
    CONTROLLER_SESSION_ACTION_UNIT,
    DEVICE_STORAGE_TEST_FILTERS,
    UI_UNIT_HARNESS_FILES,
    UI_UNIT_HARNESS_MODULES,
    UI_INTEGRATION_PAIRS,
    UI_MODULE_TEST_DEPENDENCIES,
    UI_PREFIX_COHORTS,
    UI_UNIT_COHORTS,
    UI_UNIT_TARGETS,
    WAVEFORM_PAINT_GEOMETRY_CONSUMERS,
    WAVEFORM_PAINT_GEOMETRY_TESTS,
    WAVEFORM_PAINT_GEOMETRY_UNIT,
)

def module_test_filters(root: Path, paths: list[str], inventory: list[dict],
                        tested: list[str]) -> dict[str, list[str]]:
    """Per-owner libtest filters for module-scoped merges (user policy, 1 November 2026).

    A changed `src/` file selects the tests of its own module subtree, named
    `module::path::`. When that subtree declares no tests, the nearest ancestor
    module with tests is selected instead, so a change never merges untested.
    A crate root, an unresolved file, an `include!`, a non-`src/` input or a
    reviewed runtime consumer keeps the whole package (absent from the result).
    """
    filters: dict[str, set[str]] = {}
    whole: set[str] = set()
    resolved: dict[str, tuple[dict[Path, str], frozenset[str]] | None] = {}
    executable = [p for p in paths if not _pm.metadata_path(p)]
    for path in executable:
        owner = _pm.owner_package(path, inventory)
        if owner not in tested:
            continue
        package = next(p for p in inventory if p["name"] == owner)
        directory = (root / Path(package["manifest"]).parent).resolve()
        file = (root / path).resolve()
        if owner == "hex-ui":
            # This target compiles the real focus source by path. Keep mixed
            # owner-and-harness changes scoped while selecting its full binary.
            if file == directory / "tests" / "track_group_focus.rs" and file.is_file():
                filters.setdefault(owner, set()).add("editor::arrangement_focus::")
                continue
            if file == directory / "tests" / "midi_pressure_boundary.rs" and file.is_file():
                filters.setdefault(owner, set()).add("editor::midi_recording::")
                continue
            if file == directory / "tests" / "sample_recorder_layout.rs" and file.is_file():
                filters.setdefault(owner, set()).add("editor::sample_recorder::")
                continue
            if file == directory / "tests" / "operator_focus.rs" and file.is_file():
                filters.setdefault(owner, set()).add("editor::device_panel::tests::operator_tab_tests::")
                continue
            relative_path = file.relative_to(directory).as_posix()
            harness_target = UI_UNIT_HARNESS_FILES.get(relative_path)
            unit_modules = {module for module, target in UI_UNIT_TARGETS.items()
                            if (file == directory / "tests" / f"{target}.rs"
                                or target == harness_target)}
            unit_modules.update(UI_UNIT_HARNESS_MODULES.get(relative_path, set()))
            if unit_modules and file.is_file():
                filters.setdefault(owner, set()).update(unit_modules)
                continue
        if not path.endswith(".rs") or not file.is_file() or file.relative_to(directory).parts[0] != "src":
            whole.add(owner)
            continue
        if owner not in resolved:
            resolved[owner] = _pm._scan_source_modules(directory / "src", workspace_root=root)
        scan = resolved[owner]
        if scan is None:
            whole.add(owner)
            continue
        modules, tested_subtrees = scan
        module = modules.get(file)
        if not module:
            whole.add(owner)
            continue
        def has_tests(candidate: str) -> bool:
            prefix = candidate + "::"
            if owner == "hex-ui" and (prefix in UI_MODULE_TEST_DEPENDENCIES
                                      or prefix in UI_INTEGRATION_PAIRS
                                      or any(prefix in group for group in UI_UNIT_COHORTS)
                                      or any(name.startswith(prefix) for name in UI_UNIT_TARGETS)):
                return True
            return candidate in tested_subtrees
        selected_modules: list[str] = []
        if has_tests(module):
            selected_modules.append(module)
        else:
            # Prefer verified sibling test files (`*_tests.rs`, `*_test.rs`,
            # `*_ui_test.rs`, `*_ui_tests.rs`, or singular `foo_tests.rs` for
            # `foos.rs`) before climbing to a broad ancestor or WHOLE_PACKAGE.
            stem = file.parent.name if file.name == "mod.rs" else file.stem
            parent_dir = file.parent.parent if file.name == "mod.rs" else file.parent
            stems = [stem]
            if stem.endswith("s") and len(stem) > 1:
                stems.append(stem[:-1])
            for candidate_stem in stems:
                for suffix in ("_tests.rs", "_test.rs", "_ui_test.rs", "_ui_tests.rs"):
                    sibling = (parent_dir / f"{candidate_stem}{suffix}").resolve()
                    if sibling == file or not sibling.is_file():
                        continue
                    sibling_module = modules.get(sibling)
                    if (sibling_module
                            and has_tests(sibling_module)
                            and sibling_module not in selected_modules):
                        selected_modules.append(sibling_module)
        if not selected_modules:
            while module and not has_tests(module):
                module = module.rpartition("::")[0]
            if module:
                selected_modules.append(module)
        if not selected_modules:
            whole.add(owner)
        else:
            owner_filters = filters.setdefault(owner, set())
            for target_module in selected_modules:
                prefix = target_module + "::"
                owner_filters.add(prefix)
                if owner == "hex-ui":
                    owner_filters.update(UI_MODULE_TEST_DEPENDENCIES.get(prefix, ()))
    # Device-only edits exercise hex-storage's reviewed device-persistence
    # contract tests rather than unrelated storage integration binaries.
    if ("hex-storage" in tested
            and any(_pm.owner_package(p, inventory) == "hex-devices" for p in executable)
            and not any(_pm.owner_package(p, inventory) == "hex-storage" for p in executable)):
        filters.setdefault("hex-storage", set()).update(DEVICE_STORAGE_TEST_FILTERS)
    if "crates/hex-ui/src/editor/navigation_metrics.rs" in executable and "hex-ui" in tested:
        # Keep the ignored profiler and a real rendered waveform ACK consumer.
        filters.setdefault("hex-ui", set()).update((
            "editor::clip_content_cache::profile::navigation::headless_navigation_framework_profile",
            "editor::waveform::resize_tests::musical_left_prefix_keeps_waveform_and_geometry_through_real_worker_ack",
        ))
    if "hex-ui" in tested and WAVEFORM_PAINT_GEOMETRY_CONSUMERS.intersection(executable):
        filters.setdefault("hex-ui", set()).add(WAVEFORM_PAINT_GEOMETRY_UNIT)
    selected = {}
    for owner, names in filters.items():
        if owner in whole:
            continue
        if owner == "hex-session":
            # The shared draft writer has two receipt consumers. The native
            # fault scenario lives under resident_audio, outside its owner.
            draft = "service::automation_draft::"
            plugin = "service::plugin_recording::"
            native = "service::native_automation_recording::"
            resident = "service::resident_audio::tests::native_automation_recording::"
            shared = any(name.startswith(draft) for name in names)
            if shared or any(name.startswith(plugin) for name in names):
                names.update((draft, plugin))
            if shared or any(name.startswith((native, resident)) for name in names):
                names.update((draft, native, resident))
        if owner == "hex-ui":
            scrollbar_users = ("editor::browser::scrollbar::", "log_viewer::scrollbar::")
            scrollbar_geometry = "vertical_scrollbar::geometry::"
            if any(scrollbar_geometry.startswith(name) for name in names):
                names.update(scrollbar_users)
            # Bounded cohort expansion (at most 2 passes across direct pairs and
            # cohorts, never an unbounded fixed-point closure). Cross-boundary
            # consumers such as viewport.rs are added explicitly below so they
            # cannot trigger unrelated mega-cohorts (e.g. browser/sampler).
            for _ in range(2):
                before = len(names)
                for module, integration in UI_INTEGRATION_PAIRS.items():
                    if any(module.startswith(name) or name.startswith(module)
                           or (integration.startswith(name) and
                               (module.startswith(name) or name.count("::") > 1))
                           or name.startswith(integration)
                           for name in names):
                        names.update((module, integration))
                for cohort in UI_UNIT_COHORTS:
                    if names & cohort:
                        names.update(cohort)
                for cohort in UI_PREFIX_COHORTS:
                    if any(member.startswith(name) or name.startswith(member)
                           for name in names for member in cohort):
                        names.update(cohort)
                if len(names) == before:
                    break
            # Either UI surface uses the shared geometry. Keep the other
            # surface independent unless the shared implementation changed.
            if any(user.startswith(name) or name.startswith(user)
                   for user in scrollbar_users for name in names):
                names.add(scrollbar_geometry)
            # Direct viewport consumers stay explicit without expanding the
            # unrelated waveform overview/browser/sampler or full arrangement cohorts.
            if "crates/hex-ui/src/editor/viewport.rs" in executable:
                names.update((
                    "editor::waveform_geometry::grid::",
                    "editor::waveform_geometry::tests::",
                    "editor::waveform::resize_tests::silent_left_prefix_keeps_waveform_and_geometry_through_real_worker_ack",
                    "editor::arrangement_map::model::",
                    "editor::arrangement_focus::visibility::",
                ))
            # These exact consumers cover their owners without expanding shared cohorts.
            for unit, consumers in (
                (WAVEFORM_PAINT_GEOMETRY_UNIT, WAVEFORM_PAINT_GEOMETRY_TESTS),
                (CONTROLLER_PUBLICATION_UNIT, CONTROLLER_PUBLICATION_TESTS),
                ("editor::device_panel::eq_panel::", (
                    "editor::device_panel::tests::eq_ui_tests::eq_notch_hover_matches_creation_and_node_priority_at_narrow_and_wide_sizes",
                    "editor::device_panel::tests::eq_ui_tests::graph_layout_tests::eq_default_spectrum_intent_and_explicit_toggle_do_not_edit_or_fake_audio",
                    "editor::device_panel::tests::eq_ui_tests::graph_layout_tests::both_visible_eq_curves_advance_from_real_fft_results_without_focus_stealing",
                )),
                ("editor::midi_draw::tests::", (
                    "editor::midi_canvas::pending_drag_tests::stroke_preview_tests::capture_tests::draw_and_erase_own_input_then_handoff_preview_without_holding_capture",
                    "editor::midi_canvas::created_selection_tests::committed_draw_selects_actual_authored_ids_with_last_primary_after_later_frames",
                )),
            ):
                if any(unit.startswith(name) for name in names):
                    names.update(consumers)
            if any("editor::arrangement_seek::unit_tests::".startswith(name) for name in names):
                names.update((
                    "editor::arrangement_seek::admission::tests::post_loop_cursor_survives_actual_seek_worker_and_fenced_callback_installation",
                    "editor::arrangement_sections::tests::section_autoplay_click_dispatches_stateless_loop_and_toggle_off_cancels",
                    "editor::edit_cursor_ui_test::stateful_space_queues_play_from_without_a_seek_worker",
                ))
            if any(
                "editor::device_panel::header_style_unit_tests::".startswith(name)
                or "editor::device_panel::header_style::".startswith(name)
                for name in names
            ):
                names.update((
                    "editor::device_panel::tests::header_style_tests::retained_source_path_indicator_is_rendered_with_the_existing_chain",
                    "editor::device_panel::tests::header_style_tests::device_shell_outline_is_visible_rounded_and_tracks_selection_across_owners",
                    "editor::device_panel::tests::sine_and_effect_place_their_shared_header_to_the_left_of_the_body",
                ))
            if "crates/hex-ui/src/editor/time_selection.rs" in executable:
                names.update(("editor::clip_range_fit::tests::", "editor::clip_range_fit::ui_tests::"))
            if any("editor::controller_input::monitoring::unit_tests::".startswith(name) for name in names):
                names.update((
                    "editor::controller_input::monitoring::tests::actual_wire_ingress_reaches_host_pcm_and_stale_sink_cannot_cancel_reconnect",
                    "editor::controller_input::hardware_chord_step_uses_native_decoder_velocities_channel_ack_and_history",
                    "editor::controller_input::hardware_step_discontinuity_excludes_old_keys_and_cancel_refuses_false_rest",
                    "editor::midi_canvas::audition_tests::configured_controller_keeps_its_root_during_note_and_marquee_audition",
                ))
            if any("editor::device_panel::device_meter::logic::".startswith(name) for name in names):
                names.update((
                    "editor::device_panel::tests::clicking_a_device_meter_clears_its_held_overload_line",
                ))
            if {
                "crates/hex-ui/src/editor/session_navigation.rs",
                "crates/hex-ui/src/editor/session_navigation_ui_test.rs",
            }.intersection(executable):
                names.update((
                    "editor::controller::session_action_unit_tests::close_prompt_allows_only_owned_duplicate_continuations",
                    "editor::controller::session_action_unit_tests::rejected_scene_duplicate_clears_only_its_completion_selection_intent",
                ))
            if any(CONTROLLER_SESSION_ACTION_UNIT.startswith(name) for name in names):
                names.update((
                    "editor::controller::tests::earlier_session_rejection_is_not_reported_as_consumed",
                    "editor::session_navigation_ui_test::scene_launch_leads_the_caption_and_uses_the_guarded_offline_action",
                    "editor::session_navigation_ui_test::session_scene_duplicate_and_reorder_keys_use_worker_edits",
                    "editor::session_navigation_ui_test::failed_scene_duplicate_clears_its_pending_selection_intent",
                ))
            if any("editor::drag_autoscroll::tests::".startswith(name) for name in names):
                names.update((
                    "editor::clip_drag_ui_test::held_clip_drag_scrolls_preview_without_editing_and_rejects_stale_project",
                    "editor::clip_drag_ui_test::vertical_drag_scroll_invalidates_old_rows_before_fast_release",
                    "editor::clip_drag_ui_test::vertical_drag_scroll_retargets_stationary_clip_before_release",
                    "editor::drag_autoscroll::resize_pan_tests::resize_pan_preserves_stationary_snap_and_shift_stretch_preview_release",
                    "editor::drag::group_drag_ui_test::group_vertical_autoscroll_invalidates_all_previews_before_repaint",
                    "editor::trim::midi_left_extension_ui_tests::fresh_midi_left_extension_edge_pan_stops_interior_and_releases_exact_geometry",
                ))
            if any(unit.startswith(name) for unit in ('editor::device_automation::unit_tests::',)
                   for name in names):
                names.update((
                    "editor::device_automation::host_tests::host_header_picker_assigns_real_lanes_for_utility_and_other_native_owners",
                    "editor::device_automation::host_tests::utility_toggle_and_choice_offer_their_exact_recording_targets",
                ))
            native_recording_units = (
                "editor::native_automation_recording::unit_tests::",
                "editor::native_automation_recording::editor_input::tests::",
            )
            if any(unit.startswith(name) for unit in native_recording_units for name in names):
                names.update((
                    *native_recording_units,
                    "editor::native_automation_recording::tests::refused_and_lost_submissions_keep_delivered_receipts_until_recovery",
                    "editor::device_automation::host_tests::vst3_first_lane_menu_arms_and_disarms_the_raw_zero_knob",
                    "editor::device_automation::host_tests::vst3_dotted_guide_tracks_raw_zero_through_delayed_commit_ack",
                ))
            if {
                "crates/hex-ui/src/editor/missing_media.rs",
                "crates/hex-ui/src/editor/missing_media/tests.rs",
                "crates/hex-ui/src/editor/missing_media/ui_tests.rs",
            }.intersection(executable):
                names.update(("editor::missing_media::tests::", "editor::missing_media::ui_tests::"))
            if {
                "crates/hex-ui/src/editor/waveform_geometry.rs",
                "crates/hex-ui/src/editor/waveform_geometry/grid.rs",
                "crates/hex-ui/src/editor/waveform_resize_ui_test.rs",
                "crates/hex-ui/src/editor/clip_drag_ui_test.rs",
                "crates/hex-ui/src/editor/clip_loop_ui_tests.rs",
            }.intersection(executable):
                names.update((
                    "editor::waveform_geometry::tests::",
                    "editor::clip_drag_ui_test::rendered_audio_trim_updates_the_clip_waveform_geometry_and_commits_release_snap",
                    "editor::waveform::resize_tests::plain_lower_fade_prefix_uses_the_same_raw_source_mapping",
                    "editor::trim::loop_ui_tests::clip_loop_audio_preview_keeps_nonzero_waveform_across_the_extended_body",
                    "editor::clip_content_cache::profile::navigation::headless_navigation_framework_profile",
                ))
            if {
                "crates/hex-ui/src/editor/clip_header_loop.rs",
                "crates/hex-ui/src/editor/clip_loop_handles.rs",
            }.intersection(executable):
                names.update((
                    "editor::clip_header_loop::tests::",
                    "editor::trim::loop_handles::tests::",
                    "editor::waveform::waveform_header_ui_test::looped_header_paints_canonical_visible_cycle_edges_at_two_zooms",
                    "editor::trim::loop_ui_tests::clip_loop_outer_real_pointer_retains_released_paint_and_one_worker_history_edge",
                ))
            if "crates/hex-ui/src/editor/track_meters.rs" in executable:
                names.add("editor::track_layout_ui_test::track_meter_uses_own_peak_and_stays_inside_compact_header")
            if {
                "crates/hex-ui/src/editor/browser/history.rs",
                "crates/hex-ui/src/editor/browser_history_ui_test.rs",
            }.intersection(executable):
                names.update((
                    "editor::browser::history::tests::",
                    "editor::browser::ui_test::browser_history_ui_test::browser_history_typing_coalesces_until_navigation_and_branch_clears_forward",
                    "editor::browser::ui_test::browser_history_ui_test::browser_history_toolbar_restores_source_without_preview_or_import",
                    "editor::browser::ui_test::browser_history_ui_test::browser_history_removed_or_hidden_source_fallback_does_not_push_or_clear_forward",
                ))
            if "crates/hex-ui/src/editor/musical_audio_controls/tests.rs" in executable:
                names.update((
                    "editor::musical_audio_controls::tests::",
                    "editor::musical_audio_controls::ui_tests::algorithm_picker_dispatches_direct_choice_without_resetting_current_settings",
                    "editor::musical_audio_controls::ui_tests::selected_clip_beats_controls_are_visible_and_dispatch_existing_loop_envelope_bindings",
                    "editor::musical_audio_controls::ui_tests::selected_clip_warp_toggle_is_visible_and_dispatches_transient_beats",
                    "editor::musical_audio_controls::ui_tests::shift_selected_warp_applies_to_every_clip_with_its_own_source_region",
                ))
            if "crates/hex-ui/src/editor/tuning/plots.rs" in executable:
                names.add("editor::tuning::ui_tests::review_followup_dice_changes_the_actual_palette_without_editing_the_project")
            if {
                "crates/hex-ui/src/editor/waveform_stretch.rs",
                "crates/hex-ui/src/editor/waveform_stretch/projection.rs",
                "crates/hex-ui/src/editor/waveform_stretch/tests.rs",
            }.intersection(executable):
                names.add("editor::waveform::resize_tests::shift_stretch_keeps_live_sample_varied_waveforms_visible")
            if {
                "crates/hex-ui/src/editor/device_panel/eq_panel/gestures.rs",
                "crates/hex-ui/src/editor/device_panel/eq_panel/group_move.rs",
            }.intersection(executable):
                names.add("editor::device_panel::tests::eq_ui_tests::marquee_tests::eq_group_drag_moves_every_selected_node_and_undoes_in_one_step")
            if "crates/hex-ui/src/editor/pending_edit.rs" in executable:
                names.update((
                    "editor::clip_loop::audio::capture_tests::audio_loop_start_edge_keeps_input_and_pending_receipt_separate",
                    "editor::fade_handles::ui_tests::real_refusal_retires_frozen_curve_with_its_canonical_state",
                ))
        # A filter already covered by a broader selected module is redundant.
        selected[owner] = sorted(n for n in names if not any(n != o and n.startswith(o) for o in names))
    return selected


