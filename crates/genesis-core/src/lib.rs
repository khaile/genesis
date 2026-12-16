//! Genesis domain state: documents, the library, and preferences.
//!
//! No UI toolkit: this crate owns SQLite, local files, and bucket sync behind
//! the library interface.

mod import;

pub mod brand;
pub mod config;
pub mod db;
pub mod library;
pub mod paths;
pub mod preferences;
