//! Localization policy: which language is active and where it comes from.
//!
//! Copy lives in `crates/genesis-ui/locales/<code>.yml` (one file per
//! language) and is read through `rust_i18n::t!` (literal keys) or [`tr`]
//! (runtime keys, for the typed messages core emits). This module owns the
//! choice itself: the persisted preference, the system-locale default, and
//! applying a change.
//!
//! Adding a language means adding a `<code>.yml` catalog and a [`Locale`]
//! variant; there is no other wiring.

use anyhow::Result;
use genesis_core::{message::Message, preferences::Preferences};
use gpui_kit::component::{locale as current_locale, set_locale};
use rust_i18n::t;

use crate::app::GenesisApp;

const KEY_LOCALE: &str = "ui.locale";

/// A language the app can run in. `En` is the fallback every other locale
/// falls back to (see `i18n!` in `lib.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    /// English, the fallback locale.
    #[default]
    En,
}

impl Locale {
    /// Every locale offered in Settings, in display order.
    pub const ALL: &[Locale] = &[Locale::En];

    /// The `rust-i18n` locale code (`en-US`) and catalog file stem for this locale.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Locale::En => "en-US",
        }
    }

    /// Match a stored or system code (`en`, `en-US`, `en_US.UTF-8`, …) to a
    /// supported locale by language subtag.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        let language = code
            .trim()
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match language.as_str() {
            "en" => Some(Locale::En),
            _ => None,
        }
    }

    /// The system language: `GENESIS_LANG`, then the usual locale variables,
    /// then macOS's AppleLocale. Falls back to English.
    #[must_use]
    pub fn system() -> Self {
        let from_env = ["GENESIS_LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .and_then(|value| {
                // LANGUAGE is a colon-separated priority list.
                value.split(':').next().map(str::to_string)
            })
            .and_then(|code| Self::from_code(&code));
        if let Some(locale) = from_env {
            return locale;
        }
        #[cfg(target_os = "macos")]
        if let Some(code) = apple_locale()
            && let Some(locale) = Self::from_code(&code)
        {
            return locale;
        }
        Self::default()
    }

    /// This locale's name in its own language, for the Settings picker.
    #[must_use]
    pub fn display_name(self) -> String {
        t!("language.name", locale = self.code()).into_owned()
    }
}

/// Read `AppleLocale` (e.g. `en_US`) — GUI apps launched from Finder usually
/// don't inherit a shell locale.
#[cfg(target_os = "macos")]
fn apple_locale() -> Option<String> {
    let output = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let code = text.trim().trim_matches('"').to_string();
    (!code.is_empty()).then_some(code)
}

/// Make `locale` the active language for `t!` lookups app-wide.
pub fn apply(locale: Locale) {
    set_locale(locale.code());
}

/// Register this app's locales as an extension of GPUI Component's built-ins,
/// so component strings resolve in our locales first. Call once at startup,
/// before `gpui_kit::init`.
pub fn init() {
    use gpui_kit::component as gpui_component;
    rust_i18n::extend!(gpui_component);
}

/// Runtime-key translation: the [`Message`] form core emits. Literal keys in
/// views should use `rust_i18n::t!` directly; this exists for dynamic keys.
#[must_use]
pub fn tr(key: &str, params: &[(String, String)]) -> String {
    let locale = current_locale();
    let mut text = crate::_rust_i18n_translate(&locale, key).into_owned();
    for (name, value) in params {
        let placeholder = format!("%{{{name}}}");
        if text.contains(&placeholder) {
            text = text.replace(&placeholder, value);
        }
    }
    text
}

/// Render a core [`Message`] in the active locale.
#[must_use]
pub fn format_message(message: &Message) -> String {
    match message {
        Message::Detail(text) => text.clone(),
        Message::Local { key, params } => tr(key, params),
    }
}

/// The persisted language choice, mirroring `FontConfig`'s pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocaleConfig {
    /// The chosen language.
    pub locale: Locale,
}

impl Default for LocaleConfig {
    fn default() -> Self {
        Self {
            locale: Locale::system(),
        }
    }
}

impl LocaleConfig {
    /// Read the stored choice, falling back to the system language.
    pub fn load(prefs: &Preferences) -> Result<Self> {
        let locale = prefs
            .get(KEY_LOCALE)?
            .and_then(|value| Locale::from_code(&value))
            .unwrap_or_else(Locale::system);
        Ok(Self { locale })
    }

    /// Persist this language choice.
    pub fn save(&self, prefs: &Preferences) -> Result<()> {
        prefs.set(KEY_LOCALE, self.locale.code())
    }
}

impl GenesisApp {
    /// Render a core [`Message`] in the active locale.
    pub(crate) fn message_text(&self, message: &Message) -> String {
        format_message(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_match_by_language_subtag() {
        assert_eq!(Locale::from_code("en"), Some(Locale::En));
        assert_eq!(Locale::from_code("en-US"), Some(Locale::En));
        assert_eq!(Locale::from_code("en_US.UTF-8"), Some(Locale::En));
        assert_eq!(Locale::from_code("EN"), Some(Locale::En));
        assert_eq!(Locale::from_code("fr"), None);
        assert_eq!(Locale::from_code(""), None);
    }

    #[test]
    fn every_core_key_is_translated_in_every_locale() {
        for locale in Locale::ALL {
            for key in genesis_core::message::KEYS {
                let text = crate::_rust_i18n_try_translate(locale.code(), key);
                assert!(
                    text.is_some(),
                    "missing translation for {key} in {}",
                    locale.code()
                );
            }
        }
    }

    #[test]
    fn runtime_lookup_substitutes_parameters() {
        apply(Locale::En);
        let text = tr(
            "library.page_of",
            &[
                ("page".to_string(), "2".to_string()),
                ("pages".to_string(), "9".to_string()),
            ],
        );
        assert_eq!(text, "Page 2 of 9");
    }

    #[test]
    fn locale_round_trips_through_preferences() {
        let prefs = Preferences::open_in_memory().unwrap();
        assert_eq!(LocaleConfig::load(&prefs).unwrap().locale, Locale::system());
        LocaleConfig { locale: Locale::En }.save(&prefs).unwrap();
        assert_eq!(
            LocaleConfig::load(&prefs).unwrap(),
            LocaleConfig { locale: Locale::En }
        );
        prefs.set(KEY_LOCALE, "xx-YY").unwrap();
        assert_eq!(LocaleConfig::load(&prefs).unwrap().locale, Locale::system());
    }

    #[test]
    fn display_names_are_themselves_translated() {
        for locale in Locale::ALL {
            assert_ne!(locale.display_name(), "language.name");
            assert!(!locale.display_name().is_empty());
        }
    }
}
