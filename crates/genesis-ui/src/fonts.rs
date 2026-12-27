//! User-adjustable interface typography.

use anyhow::Result;
use gpui_kit::SharedString;

use crate::theme;
use genesis_core::preferences::{PreferenceWriter, Preferences};

const KEY_FAMILY: &str = "ui.font_family";
const KEY_SIZE: &str = "ui.font_size";

/// Smallest and largest interface font size, in design pixels at a 16px rem.
pub const MIN_SIZE: f32 = 12.0;
/// Largest interface font size, in the same units as [`MIN_SIZE`].
pub const MAX_SIZE: f32 = 20.0;
/// The size a fresh install uses, and the size every design length assumes.
pub const DEFAULT_SIZE: f32 = 16.0;
/// How much one click on the size stepper changes the font size.
pub const SIZE_STEP: f32 = 1.0;

/// Keep `size` inside the supported range, replacing non-finite values with
/// [`DEFAULT_SIZE`].
///
/// Preferences are user-editable, so `ui.font_size` can hold `"NaN"` or
/// `"inf"`; `f32::parse` accepts both. `f32::clamp` passes NaN straight
/// through, and a NaN size becomes the window's rem size, turning every
/// rem-based length in the interface into NaN.
fn sanitize_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_SIZE, MAX_SIZE)
    } else {
        DEFAULT_SIZE
    }
}

/// The interface font chosen in Settings.
#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
    /// Interface font family name.
    pub family: SharedString,
    /// Base font size in pixels; also the window's rem size.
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
            .map(SharedString::from)
            .unwrap_or_else(|| Self::default().family);
        let size = prefs
            .get(KEY_SIZE)?
            .and_then(|value| value.trim().parse::<f32>().ok())
            .map_or(DEFAULT_SIZE, sanitize_size);
        Ok(Self { family, size })
    }

    /// Persist this font choice. A non-finite size is stored as the default,
    /// so a poisoned value can never be written back to preferences.
    ///
    /// `prefs` may be a live store or an atomic batch from
    /// [`Preferences::write_batch`]; with a batch, the writes become visible
    /// only when the surrounding save commits.
    pub fn save(&self, prefs: &impl PreferenceWriter) -> Result<()> {
        prefs.set(KEY_FAMILY, self.family.as_ref())?;
        prefs.set(KEY_SIZE, &sanitize_size(self.size).to_string())?;
        Ok(())
    }

    /// The size moved by `delta`, kept inside the supported range, and back at
    /// the default if either side is not a finite number.
    #[must_use]
    pub fn with_size_offset(&self, delta: f32) -> Self {
        Self {
            family: self.family.clone(),
            size: sanitize_size(self.size + delta),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_the_bundled_sans_font() {
        let config = FontConfig::default();
        assert_eq!(config.family.as_ref(), theme::SANS);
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
    fn non_finite_stored_sizes_fall_back_to_the_default() {
        let prefs = Preferences::open_in_memory().unwrap();
        for raw in [
            "NaN",
            "nan",
            "inf",
            "-inf",
            "infinity",
            "-infinity",
            " NaN ",
        ] {
            prefs.set(KEY_SIZE, raw).unwrap();
            let config = FontConfig::load(&prefs).unwrap();
            assert!(config.size.is_finite(), "stored value {raw:?}");
            assert_eq!(config.size, DEFAULT_SIZE, "stored value {raw:?}");
        }
    }

    #[test]
    fn a_poisoned_size_cannot_survive_save_or_stepping() {
        let prefs = Preferences::open_in_memory().unwrap();
        let poisoned = FontConfig {
            size: f32::NAN,
            ..Default::default()
        };
        assert_eq!(poisoned.with_size_offset(SIZE_STEP).size, DEFAULT_SIZE);
        assert_eq!(poisoned.with_size_offset(-SIZE_STEP).size, DEFAULT_SIZE);

        poisoned.save(&prefs).unwrap();
        assert_eq!(prefs.get(KEY_SIZE).unwrap().as_deref(), Some("16"));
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
