#![warn(missing_docs)]

//! The Genesis application layer: views, theme, and shared UI state.
//!
//! This crate composes `genesis-core` (documents and library state) and
//! `genesis-pdf` (rendering and text) into the GPUI app. The binary stays at
//! the workspace root and only wires services together.

rust_i18n::i18n!("locales", fallback = "en-US");

pub mod app;
pub mod assets;
pub mod components;
pub mod fonts;
pub mod i18n;
mod library_view;
pub mod theme;
mod update;
pub mod views;

/// Hooks used by the memory profile suite.
#[cfg(feature = "profile-hooks")]
#[doc(hidden)]
pub mod profile_hooks {
    use std::path::Path;

    /// Stream a URL to `path` with the updater's downloader and return the
    /// SHA-256 hex digest of the content.
    pub fn fetch_update_to_file(url: &str, path: &Path) -> anyhow::Result<String> {
        crate::update::profile_fetch_to_file(url, path)
    }
}
