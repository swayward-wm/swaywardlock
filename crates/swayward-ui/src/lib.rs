//! Shared UI, KDL widget config, and GLES rendering primitives for the swayward-wm family.

#[allow(dead_code)] // copied from swayward wholesale; not every helper is used here
pub mod animation;
pub mod canvas;
pub mod config;
pub mod egl;
pub mod render;
pub mod secret;
pub mod state;
pub mod textvars;

pub use state::{AuthState, AuthView, InputState};
