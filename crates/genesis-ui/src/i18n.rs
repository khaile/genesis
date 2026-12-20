//! Localization policy: which language is active and where it comes from.
//!
//! Copy lives in `locales/<code>.yml` (one file per language), the same
//! catalogs the GPUI build used. Keys are dotted paths (`settings.title`) and
//! `%{name}` placeholders are filled from the call site. Only English ships
//! today; adding a language means adding a catalog and a [`Locale`] variant.

use std::{
    collections::HashMap,
    sync::{OnceLock, RwLock},
};

use anyhow::Result;
use genesis_core::{message::Message, preferences::Preferences};

const KEY_LOCALE: &str = "ui.locale";

/// Every catalog, embedded so lookups never touch the filesystem.
const CATALOGS: &[(&str, &str)] = &[("en-US", include_str!("../locales/en-US.yml"))];

/// A language the app can run in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    /// English, the source and fallback locale.
    #[default]
    En,
}

impl Locale {
    /// Every locale offered in Settings, in display order.
    pub const ALL: &[Locale] = &[Locale::En];

    /// The catalog code (`en-US`) for this locale.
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

    /// The system language from the usual locale variables, falling back to
    /// English.
    #[must_use]
    pub fn system() -> Self {
        ["GENESIS_LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .and_then(|value| {
                // LANGUAGE is a colon-separated priority list.
                value.split(':').next().map(str::to_string)
            })
            .and_then(|code| Self::from_code(&code))
            .unwrap_or_default()
    }
}

/// The persisted language choice.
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

/// The active locale, shared by every view.
fn active() -> &'static RwLock<Locale> {
    static ACTIVE: OnceLock<RwLock<Locale>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(Locale::default()))
}

/// Make `locale` the active language for every later lookup.
pub fn apply(locale: Locale) {
    if let Ok(mut current) = active().write() {
        *current = locale;
    }
}

/// The language lookups currently use.
#[must_use]
pub fn locale() -> Locale {
    active().read().map(|locale| *locale).unwrap_or_default()
}

type Catalog = HashMap<String, String>;

fn catalogs() -> &'static HashMap<&'static str, Catalog> {
    static PARSED: OnceLock<HashMap<&'static str, Catalog>> = OnceLock::new();
    PARSED.get_or_init(|| {
        CATALOGS
            .iter()
            .map(|(code, source)| (*code, parse_catalog(source)))
            .collect()
    })
}

/// Look up a key in the active locale, falling back to English and then to
/// the key itself.
#[must_use]
pub fn t(key: &str) -> String {
    let all = catalogs();
    all.get(locale().code())
        .and_then(|catalog| catalog.get(key))
        .or_else(|| all.get("en-US").and_then(|catalog| catalog.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// Look up a key and substitute `%{name}` placeholders.
#[must_use]
pub fn tr(key: &str, params: &[(String, String)]) -> String {
    let mut text = t(key);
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

/// Parse the flat `dotted.key: "value"` catalog format without pulling in a
/// YAML dependency: nested maps are flattened by indentation, and values are
/// single-line strings, quoted or bare.
fn parse_catalog(source: &str) -> Catalog {
    let mut catalog = Catalog::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for raw in source.lines() {
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        while stack.last().is_some_and(|(level, _)| *level >= indent) {
            stack.pop();
        }
        if value.is_empty() {
            stack.push((indent, key.to_string()));
            continue;
        }
        let mut path: Vec<&str> = stack.iter().map(|(_, key)| key.as_str()).collect();
        path.push(key);
        catalog.insert(path.join("."), unquote(value));
    }
    catalog
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let inner = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        });
    match inner {
        Some(inner) => inner.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => value.to_string(),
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
    fn every_core_key_is_translated() {
        for key in genesis_core::message::KEYS {
            assert!(
                catalogs()["en-US"].contains_key(*key),
                "missing translation for {key}"
            );
        }
    }

    #[test]
    fn nested_keys_are_flattened() {
        let catalog = parse_catalog(
            "settings:\n  title: \"Settings\"\n  nav:\n    sync: Sync & Storage\n",
        );
        assert_eq!(catalog["settings.title"], "Settings");
        assert_eq!(catalog["settings.nav.sync"], "Sync & Storage");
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
        let saved = LocaleConfig { locale: Locale::En };
        saved.save(&prefs).unwrap();
        assert_eq!(LocaleConfig::load(&prefs).unwrap(), saved);
        prefs.set(KEY_LOCALE, "xx-YY").unwrap();
        assert_eq!(LocaleConfig::load(&prefs).unwrap().locale, Locale::system());
    }
}
