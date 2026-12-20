//! Product identity shared across crates.

/// Lowercase product name used for executables, paths, and release assets.
pub const NAME: &str = "genesis";

/// Reverse-DNS application ID naming the Linux desktop-entry and AppStream
/// metadata files.
pub const APP_ID: &str = "io.github.khaile.genesis";

/// User-facing product name used in titles, menus, and messages.
pub const DISPLAY_NAME: &str = "Genesis";

/// GitHub repository (`owner/name`) that publishes releases.
pub const REPOSITORY: &str = "khaile/genesis";
