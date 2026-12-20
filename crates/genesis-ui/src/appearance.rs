//! The light/dark theme choice, persisted like the interface font.

use anyhow::Result;
use genesis_core::preferences::Preferences;

use crate::theme::{self, Mode};

const KEY: &str = "ui.theme";

/// What the user picked in Settings: a fixed mode, or follow the system.
///
/// Rune does not expose the operating system's appearance at this revision,
/// so [`Self::System`] resolves to the light palette; an explicit choice
/// always wins.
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
    pub fn save(self, prefs: &Preferences) -> Result<()> {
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

    /// The palette mode to draw with.
    #[must_use]
    pub fn mode(self) -> Mode {
        match self {
            Self::Light | Self::System => Mode::Light,
            Self::Dark => Mode::Dark,
        }
    }

    /// Apply this choice to the whole interface.
    pub fn apply(self) {
        theme::set_mode(self.mode());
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
    fn explicit_choices_pick_their_mode() {
        assert_eq!(ThemePreference::Light.mode(), Mode::Light);
        assert_eq!(ThemePreference::Dark.mode(), Mode::Dark);
        assert_eq!(ThemePreference::System.mode(), Mode::Light);
    }
}
