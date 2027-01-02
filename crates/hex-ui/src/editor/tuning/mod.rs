//! Native project-scale editor. The worker owns tuning edits and grouped history.
//! Pitch-line pointers use the shared Window lease only while physically held;
//! canonical preview/terminal custody remains with TuningGestureClient until ACK.
mod audition;
mod broadcast;
mod edits;
pub(super) mod library;
mod lifecycle;
#[cfg(all(test, feature = "ui-test-support"))]
mod lifecycle_tests;
mod midi_activity;
mod plots;
mod pointer;
#[cfg(all(test, feature = "ui-test-support"))]
mod pointer_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;
mod view;
use super::EditorView;
use crate::theme;
use gpui::{
    Context, Div, Entity, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Stateful, Subscription, Window, canvas, div, prelude::*, px, rgb,
};
use hex_session::{
    service::{Request, SubmitError},
    tuning_gesture::TuningGestureClient,
};
use hex_tuning::{Audition, ProjectTuning, Scale, Waveform, nearest_lattice};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use view::{button, tuning_section};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Field {
    Count,
    RootHz,
    RootKey,
    RootDegree,
    Period,
    Level,
    Attack,
    Release,
    Reach,
    Hz(usize),
    Cents(usize),
}
struct Control {
    entity: Entity<NumericControl>,
    _subscription: Subscription,
}
#[derive(Clone, Copy)]
struct Drag {
    degree: usize,
    anchor_x: f32,
    anchor_cents: f32,
}

pub(super) struct TuningState {
    pub open: bool,
    pub(super) window_active: bool,
    slots_in_use: std::sync::Arc<audition::AuditionSlots>,
    pub(super) broadcast: broadcast::Broadcast,
    audition_keyboard: super::computer_keyboard::ComputerKeyboard,
    pub(super) audition_input:
        Option<std::sync::Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
    pub(super) audition_preparing: bool,
    held_keys: [u64; 2],
    midi_keys: [u64; 2],
    midi_last_query: Option<Instant>,
    midi_spans: Option<Box<hex_engine::MidiSpanBuffer>>,
    recent_keys: [Option<Instant>; 128],
    pub client: TuningGestureClient,
    // Ignore the remaining widget events after declining its Begin during preview recovery.
    numeric_begin_refused: bool,
    pub(super) value: ProjectTuning,
    generation: u64,
    focus: FocusHandle,
    controls: HashMap<Field, Control>,
    control_epoch: std::rc::Rc<()>,
    selected: usize,
    pair: usize,
    drag: Option<Drag>,
    pitch_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    palette_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    palette_hover: Option<usize>,
    context: Option<usize>,
    reach: f32,
    variation_seed: u64,
    snap: bool,
    pub(super) shift: bool,
    choices: std::sync::Arc<[Scale]>,
    positions: std::sync::Arc<[(f32, f32)]>,
    analysis_pending: bool,
    analysis_serial: u64,
    analysis_queued: Option<(u64, Scale, f32, u64)>,
    analysis: hex_tuning::analysis::Analysis,
    root_shapes: Vec<(usize, usize, f32)>,
    last_variations: Instant,
    pub(super) error: Option<String>,
    pub(super) slot: usize,
    pub(super) name: Option<Entity<hex_widgets::TextInput>>,
    pub library_pending: Option<u64>,
    library_terminal: Option<library::DeviceTerminalContext>,
    pub library_next: u64,
    deferred_library: Option<(
        hex_session::tuning_gesture::TuningLibraryOperation,
        Option<(u64, u64)>,
    )>,
    deferred_dialog: Option<bool>,
    slots: Vec<SlotView>,
}
// UI-owned read-only projection; no filesystem dependency or I/O.
#[derive(Clone)]
struct SlotView {
    number: usize,
    name: Option<String>,
    error: Option<String>,
}
impl TuningState {
    pub fn new(cx: &mut Context<EditorView>) -> Self {
        let value = ProjectTuning::default();
        Self {
            open: false,
            window_active: false,
            slots_in_use: Default::default(),
            broadcast: broadcast::Broadcast::default(),
            audition_keyboard: super::computer_keyboard::ComputerKeyboard::default(),
            audition_input: None,
            audition_preparing: false,
            held_keys: [0; 2],
            midi_keys: [0; 2],
            midi_last_query: None,
            midi_spans: None,
            recent_keys: [None; 128],
            client: TuningGestureClient::default(),
            numeric_begin_refused: false,
            value,
            generation: 0,
            focus: cx.focus_handle(),
            controls: HashMap::new(),
            control_epoch: std::rc::Rc::new(()),
            selected: 0,
            pair: 1,
            drag: None,
            pitch_bounds: None,
            palette_bounds: None,
            palette_hover: None,
            context: None,
            reach: 80.0,
            variation_seed: 0,
            snap: false,
            shift: false,
            choices: std::sync::Arc::from([value.scale()]),
            positions: std::sync::Arc::from([(0.5, 0.5)]),
            analysis_pending: false,
            analysis_serial: 0,
            analysis_queued: None,
            analysis: hex_tuning::analysis::Analysis::new(value.scale()),
            root_shapes: hex_tuning::analysis::Analysis::new(value.scale())
                .root_shapes(value.scale()),
            last_variations: Instant::now(),
            error: None,
            slot: 1,
            name: None,
            library_pending: None,
            library_terminal: None,
            library_next: 0,
            deferred_library: None,
            deferred_dialog: None,
            slots: Vec::new(),
        }
    }
}

impl Drop for TuningState {
    fn drop(&mut self) {
        if let Some(input) = &self.audition_input {
            input.cancel();
        }
    }
}
impl Field {
    fn spec(
        self,
        t: ProjectTuning,
        reach: f32,
    ) -> Result<(NumericSpec, f64, String), hex_widgets::NumericError> {
        let s = t.scale();
        let a = t.audition();
        let (min, max, value, precision, label, scale) = match self {
            Self::Count => (
                3.0,
                48.0,
                s.count() as f64,
                0,
                "notes".into(),
                NumericScale::Linear,
            ),
            Self::RootHz => (
                10.0,
                20000.0,
                s.root_hz(),
                3,
                "root hz".into(),
                NumericScale::Logarithmic,
            ),
            Self::RootKey => (
                0.0,
                127.0,
                s.root_key() as f64,
                0,
                "root key".into(),
                NumericScale::Linear,
            ),
            Self::RootDegree => (
                1.0,
                48.0,
                (s.root_degree() + 1) as f64,
                0,
                "root degree".into(),
                NumericScale::Linear,
            ),
            Self::Period => (
                600.0,
                2400.0,
                s.period_cents() as f64,
                2,
                "repeat cents".into(),
                NumericScale::Linear,
            ),
            Self::Level => (
                0.0,
                1.0,
                a.level() as f64,
                3,
                "level".into(),
                NumericScale::Linear,
            ),
            Self::Attack => (
                2.0,
                500.0,
                a.attack_ms() as f64,
                1,
                "attack ms".into(),
                NumericScale::Logarithmic,
            ),
            Self::Release => (
                100.0,
                3000.0,
                a.release_ms() as f64,
                1,
                "release ms".into(),
                NumericScale::Logarithmic,
            ),
            Self::Reach => (
                10.0,
                200.0,
                reach as f64,
                1,
                "reach cents".into(),
                NumericScale::Linear,
            ),
            Self::Hz(i) => (
                2.0,
                80001.0,
                s.degree_frequency(i).unwrap_or(s.root_hz()),
                3,
                format!("node {} hz", i + 1),
                NumericScale::Logarithmic,
            ),
            Self::Cents(i) => (
                0.0,
                2400.0,
                s.cents().get(i).copied().unwrap_or(0.0) as f64,
                2,
                format!("node {} cents", i + 1),
                NumericScale::Linear,
            ),
        };
        let steps = if matches!(self, Self::Count | Self::RootKey | Self::RootDegree) {
            (1.0, 1.0)
        } else if self == Self::Level {
            (0.01, 0.001)
        } else {
            (1.0, 0.01)
        };
        Ok((
            NumericSpec::new(
                min,
                max,
                value,
                scale,
                precision,
                None::<std::sync::Arc<str>>,
            )?
            .with_keyboard_steps(steps.0, steps.1)?,
            value,
            label,
        ))
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod audition_level_unit_tests {
    use super::*;

    #[test]
    fn review_final_audition_level_keyboard_steps_are_fractional_and_reversible() {
        let (spec, _, _) = Field::Level.spec(ProjectTuning::default(), 80.0).unwrap();
        assert!((spec.step(0.5, 1.0, false).unwrap() - 0.51).abs() < 1e-12);
        assert!((spec.step(0.5, -1.0, false).unwrap() - 0.49).abs() < 1e-12);
        assert!((spec.step(0.5, 1.0, true).unwrap() - 0.501).abs() < 1e-12);
        assert_eq!(spec.step(1.0, 1.0, false).unwrap(), 1.0);
    }
}
