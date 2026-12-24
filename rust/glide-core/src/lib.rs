//! `glide-core`: Pure-Rust desktop intelligence, vision, audio DSP, command parsing,
//! batch validation, approval sanitization, SSE streaming, and Windows OS primitives.

pub mod app_index;
pub mod approval;
pub mod arrival;
pub mod audio;
pub mod bounds;
pub mod browser_cmd;
#[cfg(windows)]
pub mod capture;
pub mod commands;
pub mod controls;
pub mod conversation;
pub mod imgcodec;
pub mod input_guard;
pub mod lang;
pub mod look;
pub mod numbers_cmd;
#[cfg(windows)]
pub mod open;
pub mod pixels;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod system;
pub mod validate;
pub mod workflow;
pub mod zoom;
