//! User-adjustable interface typography.

use anyhow::Result;

use crate::theme;
use genesis_core::preferences::Preferences;

const KEY_FAMILY: &str = "ui.font_family";
const KEY_SIZE: &str = "ui.font_size";

/// Smallest and largest interface font size, in design pixels at a 16px rem.
pub const MIN_SIZE: f32 = 12.0;
/// Largest interface font size, in design pixels at a 16px rem.
pub const MAX_SIZE: f32 = 20.0;
/// The size a fresh install uses, and the size every design length assumes.
pub const DEFAULT_SIZE: f32 = 16.0;
/// How much one click on the size stepper changes the font size.
pub const SIZE_STEP: f32 = 1.0;

/// The interface font chosen in Settings.
#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
    /// Interface font family.
    pub family: String,
    /// Base font size in pixels; every design length scales with it.
    pub size: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: theme::SANS.into(),
            size: DEFAULT_SIZE,
        }
    }
}

impl FontConfig {
    /// Read the stored font settings, falling back to the defaults for
    /// missing or unreadable values.
    pub fn load(prefs: &Preferences) -> Result<Self> {
        let family = prefs
            .get(KEY_FAMILY)?
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| Self::default().family);
        let size = prefs
            .get(KEY_SIZE)?
            .and_then(|value| value.trim().parse::<f32>().ok())
            .map(|value| value.clamp(MIN_SIZE, MAX_SIZE))
            .unwrap_or(DEFAULT_SIZE);
        Ok(Self { family, size })
    }

    /// Persist the font settings.
    pub fn save(&self, prefs: &Preferences) -> Result<()> {
        prefs.set(KEY_FAMILY, &self.family)?;
        prefs.set(KEY_SIZE, &self.size.to_string())?;
        Ok(())
    }

    /// The size moved by `delta`, kept inside the supported range.
    #[must_use]
    pub fn with_size_offset(&self, delta: f32) -> Self {
        Self {
            family: self.family.clone(),
            size: (self.size + delta).clamp(MIN_SIZE, MAX_SIZE),
        }
    }

    /// The interface scale: 1.0 at the 16px default.
    #[must_use]
    pub fn scale(&self) -> f32 {
        theme::scale(self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_the_bundled_sans_font() {
        let config = FontConfig::default();
        assert_eq!(config.family.as_str(), theme::SANS);
        assert_eq!(config.size, DEFAULT_SIZE);
    }

    #[test]
    fn font_settings_round_trip_through_preferences() {
        let prefs = Preferences::open_in_memory().unwrap();
        let config = FontConfig {
            family: "Literata".into(),
            size: 14.0,
        };
        config.save(&prefs).unwrap();
        assert_eq!(FontConfig::load(&prefs).unwrap(), config);
    }

    #[test]
    fn missing_or_out_of_range_values_fall_back() {
        let prefs = Preferences::open_in_memory().unwrap();
        assert_eq!(FontConfig::load(&prefs).unwrap(), FontConfig::default());

        prefs.set(KEY_SIZE, "200").unwrap();
        assert_eq!(FontConfig::load(&prefs).unwrap().size, MAX_SIZE);

        prefs.set(KEY_SIZE, "not a number").unwrap();
        assert_eq!(FontConfig::load(&prefs).unwrap().size, DEFAULT_SIZE);
    }

    #[test]
    fn size_stepping_stays_within_bounds() {
        let config = FontConfig {
            size: MIN_SIZE,
            ..Default::default()
        };
        assert_eq!(config.with_size_offset(-SIZE_STEP).size, MIN_SIZE);
        assert_eq!(
            config.with_size_offset(SIZE_STEP).size,
            MIN_SIZE + SIZE_STEP
        );

        let config = FontConfig {
            size: MAX_SIZE,
            ..Default::default()
        };
        assert_eq!(config.with_size_offset(SIZE_STEP).size, MAX_SIZE);
    }
}
