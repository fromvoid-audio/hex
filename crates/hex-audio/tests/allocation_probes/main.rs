//! Independent prepared-callback fixtures share one integration-test process.
//! The allocation counter measures each test thread independently. Keep fixtures
//! and measured scopes local to each test.

#[path = "../common/mod.rs"]
mod common;

mod audio_event_placement_allocations;
mod compiled_sparse_fade;

mod callback_allocations;
mod callback_session_batch;
mod clap_bridge;
mod compressor_modulation_allocations;
mod controller_keyboard_allocations;
mod delay_timing_fork_allocations;
mod endurance_soak_boundary;
mod eq_audition_allocations;
mod foreign_continuation_match;
mod fresh_publication_cancellation;
mod gate_modulation_allocations;
mod hardware_routing;
mod host_output_modulation_allocations;
mod instrument_modulation_allocations;
mod limiter_allocations;
mod limiter_bypass;
mod limiter_lookahead_allocations;
mod limiter_modulation;
mod live_release_receiver;
mod main_chain_allocations;
mod manual_host_gain_allocations;

mod kiln_modulation_allocations;
mod midi_once_allocations;
mod midi_source_prefix;
mod modulation_compositor_allocations;
mod modulation_lfo_allocations;
mod modulation_runtime_allocations;
mod modulation_source_bank_allocations;
mod multi_output_routing_allocations;
mod multiband_meter;
mod note_pressure_allocations;
mod occurrence_gain_composition;
mod operator_filter_proof_allocations;
mod operator_fixed_allocations;
mod overdrive_sealed_allocations;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod parallel_render_profile;
mod phaser_sweep;
mod pitch_multiplier_allocations;
mod rattle_modulation_allocations;
mod retained_track_input;
mod retarget_release_deadline_allocations;
mod return_feed_allocations;
mod route_transition_allocations;
mod routed_midi_allocations;
mod serial_effect_units;
mod session_audio_loop_allocations;
mod session_silence_effect_allocations;
mod shared_source_allocations;
mod short_latency_bypass;
mod signed_envelope_allocations;
mod source_automation;
mod source_effect_modulation_allocations;
mod sparse_eq_modulation_allocations;
mod spectrum_capture_allocations;
mod static_release_receiver;
mod stream_miss_fade;
mod streamed_loop_seam;
mod streamed_publication_boundary;
mod timed_foreign_transport_allocations;
mod timed_stream_transport_allocations;
mod timed_transport_allocations;
mod touch_playback_allocations;
mod track_gain_allocations;
mod track_tag_allocations;
mod vector_fine_delivery;
mod vector_global_allocations;
mod warp_preview_metadata_cost;
mod wave_bank;
