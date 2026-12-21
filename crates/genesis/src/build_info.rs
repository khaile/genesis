//! The version and revision this binary was built from, shown in About.

/// The application version, from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The short commit hash of the build, or `unknown` outside a git checkout.
pub const COMMIT: &str = env!("GENESIS_COMMIT");
