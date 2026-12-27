//! The light/dark theme choice, persisted like the interface font.

use anyhow::Result;
use genesis_core::preferences::{PreferenceWriter, Preferences};
use gpui_kit::WindowAppearance;

use crate::theme::Mode;

const KEY: &str = "ui.theme";

/// What the user picked in Settings: a fixed mode, or follow the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    /// Follow the operating system's light/dark appearance.
    #[default]
    System,
    /// Always the light palette.
    Light,
    /// Always the dark palette.
    Dark,
}

impl ThemePreference {
    /// Read the stored choice, falling back to [`Self::System`].
    #[must_use]
    pub fn load(prefs: &Preferences) -> Self {
        prefs
            .get(KEY)
            .ok()
            .flatten()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }

    /// Persist this choice.
    ///
    /// `prefs` may be a live store or an atomic batch from
    /// [`Preferences::write_batch`]; with a batch, the write becomes visible
    /// only when the surrounding save commits.
    pub fn save(self, prefs: &impl PreferenceWriter) -> Result<()> {
        prefs.set(KEY, self.as_str())
    }

    /// The stored spelling of this choice.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Parse a stored value, accepting either case; `None` when unknown.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    /// The palette mode to draw with, resolving [`Self::System`] against the
    /// current window appearance.
    #[must_use]
    pub fn mode(self, appearance: WindowAppearance) -> Mode {
        match self {
            Self::Light => Mode::Light,
            Self::Dark => Mode::Dark,
            Self::System => match appearance {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Mode::Dark,
                WindowAppearance::Light | WindowAppearance::VibrantLight => Mode::Light,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_following_the_system() {
        let prefs = Preferences::open_in_memory().unwrap();
        assert_eq!(ThemePreference::load(&prefs), ThemePreference::System);
    }

    #[test]
    fn choices_round_trip_through_preferences() {
        let prefs = Preferences::open_in_memory().unwrap();
        for choice in [
            ThemePreference::Light,
            ThemePreference::Dark,
            ThemePreference::System,
        ] {
            choice.save(&prefs).unwrap();
            assert_eq!(ThemePreference::load(&prefs), choice);
        }
    }

    #[test]
    fn unknown_values_fall_back() {
        let prefs = Preferences::open_in_memory().unwrap();
        prefs.set(KEY, "sepia").unwrap();
        assert_eq!(ThemePreference::load(&prefs), ThemePreference::System);
    }

    #[test]
    fn system_resolves_against_the_window_appearance() {
        assert_eq!(
            ThemePreference::System.mode(WindowAppearance::Dark),
            Mode::Dark
        );
        assert_eq!(
            ThemePreference::System.mode(WindowAppearance::Light),
            Mode::Light
        );
        assert_eq!(
            ThemePreference::Light.mode(WindowAppearance::Dark),
            Mode::Light
        );
        assert_eq!(
            ThemePreference::Dark.mode(WindowAppearance::Light),
            Mode::Dark
        );
    }
}
