//! # Purpose
//! Run the disposable native widget, workspace, and device-composition catalog
//! mounting the real production `hex-ui-kit`, `hex-ui-model`, `hex-widgets`,
//! and `hex-devices` presentation owners.
//!
//! # Dependencies
//! Uses GPUI, `hex-ui-kit`, `hex-ui-model`, `hex-widgets`, `hex-preferences`,
//! `hex-project`, and `hex-devices` (pure EQ panel math and offline frequency
//! response sampling).
//!
//! # Does not own
//! Does not open or mutate projects, run audio callbacks, persist preferences,
//! or own live desktop/session state.

mod gallery;
mod launch;
mod sandbox;

fn main() {
    launch::run();
}
