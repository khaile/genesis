#![warn(missing_docs)]

//! The Genesis application layer: views, theme, and shared UI state.
//!
//! This crate composes `genesis-core` (documents and library state) and
//! `genesis-pdf` (rendering and text) into the GPUI app. The binary stays at
//! the workspace root and only wires services together.

rust_i18n::i18n!("locales", fallback = "en-US");

pub mod app;
pub mod appearance;
pub mod assets;
pub mod components;
pub mod fonts;
pub mod i18n;
mod library_view;
mod speech;
pub mod theme;
mod update;
#[cfg(target_os = "macos")]
pub use update::install_macos_terminate_hook;
pub use update::{QuitWhen, request_quit};
pub mod views;
