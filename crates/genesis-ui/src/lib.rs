//! The Genesis application layer: views, theme, and shared UI state.
//!
//! This crate composes `genesis-core` (documents and library state) and
//! `genesis-pdf` (rendering and text) into the GPUI app. The binary stays at
//! the workspace root and only wires services together.

pub mod app;
pub mod assets;
pub mod build_info;
pub mod components;
pub mod fonts;
mod library_view;
pub mod theme;
pub mod views;
