//! Genesis: a small, local-first PDF reader with optional
//! Hugging Face Storage Bucket sync.
//!
//! Domain state lives in `genesis-core`, PDF work in `genesis-pdf`, and this
//! crate is the GPUI application that composes them.
//!
//! On macOS, closing the window may log
//! `handling active status change for window ...: window not found`.
//! That is a benign teardown race inside GPUI's platform layer (an async
//! activation callback runs after the window is gone), not an application
//! error; the app exits normally.

pub mod app;
pub mod assets;
pub mod build_info;
pub mod components;
pub mod fonts;
mod library_view;
pub mod theme;
pub mod views;
