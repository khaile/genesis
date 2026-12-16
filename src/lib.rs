//! Genesis: a small, local-first PDF reader with optional
//! Hugging Face Storage Bucket sync.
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
pub mod config;
pub mod db;
pub mod fonts;
mod import;
pub mod library;
mod library_view;
mod page_layout;
pub mod paths;
pub mod pdf;
pub mod preferences;
pub mod text_flow;
pub mod text_layer;
pub mod theme;
pub mod thumbnails;
pub mod toc;
pub mod views;
