//! Settings, bucket configuration, and sync controls.

use super::llm::TestJob;
use super::{
    AppliedSettings, GenesisApp, ModelAdvancedSettings, ModelReasoningSettings, SettingsState,
    SettingsTab, StatusKind,
};
use crate::appearance::ThemePreference;
use crate::fonts::FontConfig;
use crate::theme;
use crate::update::CheckNotice;
use genesis_core::config::BucketConfig;
use genesis_core::llm::LlmConfig;
use genesis_core::preferences::Preferences;
use gpui_kit::component::IndexPath;
use gpui_kit::component::input::InputState;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::{App, Context, SharedString, Window};

use gpui_kit::prelude::*;
use rust_i18n::t;

impl GenesisApp {
    /// Push the current interface font into the GPUI Kit theme. The root view
    /// and the window's rem size are set from `self.font` while rendering.
    pub(crate) fn apply_font(&mut self, cx: &mut Context<Self>) {
        theme::set_font(self.font.family.clone(), self.font.size, cx);
        cx.notify();
    }

    /// Increase or decrease the interface font size, previewing immediately.
    pub(crate) fn change_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let current = self
            .settings
            .as_ref()
            .map_or_else(|| self.font.clone(), |settings| settings.font.clone());
        let font = current.with_size_offset(delta);
        if font.size != current.size {
            self.preview_font(font, cx);
        }
    }

    /// Show the form's font edit on the running UI now, keeping the draft in
    /// `SettingsState::font` so a failed save can revert the applied font
    /// without losing the user's choice.
    fn preview_font(&mut self, font: FontConfig, cx: &mut Context<Self>) {
        if let Some(settings) = self.settings.as_mut() {
            settings.font = font.clone();
        }
        self.font = font;
        self.apply_font(cx);
    }

    /// Record a font family picked in the Settings form and preview it.
    fn preview_font_family(&mut self, family: SharedString, cx: &mut Context<Self>) {
        let current = self
            .settings
            .as_ref()
            .map_or_else(|| self.font.clone(), |settings| settings.font.clone());
        self.preview_font(FontConfig { family, ..current }, cx);
    }

    /// Preview a theme choice immediately, before it is saved.
    pub(crate) fn preview_theme(
        &mut self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_preference = preference;
        if let Some(settings) = self.settings.as_mut() {
            settings.theme_preference = preference;
        }
        theme::set_mode(preference.mode(window.appearance()), cx);
        // The mode's theme load can replace the fonts; put them back.
        self.apply_font(cx);
        self.refresh_page_tone(window, cx);
    }

    /// Open Settings as a modal over the current page (library or reader),
    /// starting on `tab`. The page underneath is left untouched, so closing
    /// the modal returns to exactly where the user was.
    pub(crate) fn open_settings_tab(
        &mut self,
        tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Forget the page's last status: it belongs to the screen underneath
        // (a copy notice, a sync result) and would otherwise show in the
        // modal's footer until it times out.
        self.status = None;
        self.bucket_config = BucketConfig::load(&self.prefs).unwrap_or_default();
        self.font = FontConfig::load(&self.prefs).unwrap_or_default();
        self.theme_preference = ThemePreference::load(&self.prefs);
        self.apply_font(cx);
        let config = self.bucket_config.clone();
        let llm = LlmConfig::load(&self.prefs).unwrap_or_default();

        let families = self.font_families.clone();
        let selected = families
            .iter()
            .position(|family| *family == self.font.family);
        let font_family = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(families),
                selected.map(|index| IndexPath::default().row(index)),
                window,
                cx,
            )
            .searchable(true)
        });
        let _font_family_subscription = cx.subscribe(
            &font_family,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    this.preview_font_family(family.clone(), cx);
                }
            },
        );

        self.settings = Some(SettingsState {
            tab,
            namespace: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.namespace_placeholder"))
                    .default_value(config.namespace)
            }),
            bucket: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.bucket_placeholder"))
                    .default_value(config.bucket)
            }),
            prefix: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.prefix_placeholder"))
                    .default_value(config.prefix)
            }),
            mount_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.mount_placeholder"))
                    .default_value(config.mount_path)
            }),
            access_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.access_key_placeholder"))
                    .default_value(config.access_key)
            }),
            secret_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.secret_key_placeholder"))
                    .default_value(config.secret_key)
                    .masked(true)
            }),
            auto_sync: config.auto_sync,
            use_mount: config.mount,
            font: self.font.clone(),
            font_family,
            _font_family_subscription,
            theme_preference: self.theme_preference,
            llm_endpoint: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.llm_endpoint_placeholder"))
                    .default_value(llm.endpoint)
            }),
            llm_model: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.llm_model_placeholder"))
                    .default_value(llm.model)
            }),
            llm_api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.llm_api_key_placeholder"))
                    .default_value(llm.api_key)
                    .masked(true)
            }),
            llm_reasoning_settings: ModelReasoningSettings {
                enabled: llm.reasoning_settings.enabled,
                effort: llm.reasoning_settings.effort,
            },
            llm_advanced_settings: ModelAdvancedSettings {
                temperature: numeric_input(
                    window,
                    cx,
                    t!("settings.llm_temperature_placeholder").into_owned(),
                    llm.advanced_settings.temperature,
                ),
                top_p: numeric_input(
                    window,
                    cx,
                    t!("settings.llm_top_p_placeholder").into_owned(),
                    llm.advanced_settings.top_p,
                ),
                top_k: numeric_input(
                    window,
                    cx,
                    t!("settings.llm_top_k_placeholder").into_owned(),
                    llm.advanced_settings.top_k,
                ),
                presence_penalty: numeric_input(
                    window,
                    cx,
                    t!("settings.llm_presence_penalty_placeholder").into_owned(),
                    llm.advanced_settings.presence_penalty,
                ),
                repetition_penalty: numeric_input(
                    window,
                    cx,
                    t!("settings.llm_repetition_penalty_placeholder").into_owned(),
                    llm.advanced_settings.repetition_penalty,
                ),
            },
            llm_testing: false,
            llm_test_id: 0,
            auto_update: self.auto_update,
        });
        cx.notify();
    }

    /// Convenience for the common case of opening Settings on Appearance.
    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_tab(SettingsTab::Appearance, window, cx);
    }

    /// Close the settings modal without saving: drop any font, theme or bucket
    /// preview, forget the form, and return focus to the page underneath (the
    /// reader, still on the same page, or the library).
    pub(crate) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_none() {
            return;
        }
        // Closing discards unsaved edits: put back exactly what is in the
        // store, never a previewed value or anything a failed save left
        // half-applied.
        self.reload_persisted_settings(window, cx);
        self.settings = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Make the running app match the persisted store.
    ///
    /// Reads the same values [`GenesisApp::new`] loads at startup — bucket
    /// connection (with environment overrides), interface font, theme, and
    /// auto-update — and publishes them: the font and theme go back onto the
    /// theme, the bucket back onto the library, and the page tone is refreshed.
    /// The Settings form is deliberately left alone: a failed save keeps the
    /// user's edits there for a retry. Assistant settings are not cached — each
    /// explanation or connection test reads `LlmConfig` from preferences — so
    /// they already follow the store.
    pub(crate) fn reload_persisted_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = AppliedSettings::load(&self.prefs);
        // Sync points the library at the form's values while the modal is
        // open; restoring the stored bucket returns it to the settings in
        // effect (stored settings plus environment overrides).
        let bucket_previewed = self.collect_bucket_config(cx) != saved.bucket_config
            || self.bucket_config != saved.bucket_config;
        self.bucket_config = saved.bucket_config.clone();
        if bucket_previewed {
            self.library.configure(saved.bucket_config);
            self.reload_library();
        }

        let font_changed = saved.font != self.font;
        self.font = saved.font;
        let theme_changed = saved.theme_preference != self.theme_preference;
        self.theme_preference = saved.theme_preference;
        if theme_changed {
            theme::set_mode(saved.theme_preference.mode(window.appearance()), cx);
        }
        if font_changed || theme_changed {
            // Loading a mode's theme can replace the fonts; put the saved ones
            // back after the mode switch.
            self.apply_font(cx);
        }
        self.auto_update = saved.auto_update;
        self.refresh_page_tone(window, cx);
        cx.notify();
    }

    pub(crate) fn collect_bucket_config(&self, cx: &App) -> BucketConfig {
        match self.settings.as_ref() {
            Some(settings) => BucketConfig {
                namespace: settings.namespace.read(cx).value().trim().to_string(),
                bucket: settings.bucket.read(cx).value().trim().to_string(),
                prefix: settings.prefix.read(cx).value().trim().to_string(),
                mount: settings.use_mount,
                mount_path: settings.mount_path.read(cx).value().trim().to_string(),
                access_key: settings.access_key.read(cx).value().trim().to_string(),
                secret_key: settings.secret_key.read(cx).value().trim().to_string(),
                auto_sync: settings.auto_sync,
            },
            None => self.bucket_config.clone(),
        }
    }

    /// Read the assistant form into a config. Sampling fields are free text,
    /// so this can fail: an empty field omits the parameter, anything else
    /// must parse and fall in range. The error is ready to show as a status.
    pub(crate) fn collect_llm_config(&self, cx: &App) -> Result<LlmConfig, String> {
        match self.settings.as_ref() {
            Some(settings) => Ok(LlmConfig {
                endpoint: settings.llm_endpoint.read(cx).value().trim().to_string(),
                model: settings.llm_model.read(cx).value().trim().to_string(),
                api_key: settings.llm_api_key.read(cx).value().trim().to_string(),
                reasoning_settings: genesis_core::llm::ModelReasoningSettings {
                    enabled: settings.llm_reasoning_settings.enabled,
                    effort: settings.llm_reasoning_settings.effort,
                },
                advanced_settings: genesis_core::llm::ModelAdvancedSettings {
                    temperature: parse_sampling(
                        settings
                            .llm_advanced_settings
                            .temperature
                            .read(cx)
                            .value()
                            .as_ref(),
                        t!("settings.llm_temperature"),
                        0.0,
                        2.0,
                    )?,
                    top_p: parse_sampling(
                        settings
                            .llm_advanced_settings
                            .top_p
                            .read(cx)
                            .value()
                            .as_ref(),
                        t!("settings.llm_top_p"),
                        0.0,
                        1.0,
                    )?,
                    top_k: parse_top_k(
                        settings
                            .llm_advanced_settings
                            .top_k
                            .read(cx)
                            .value()
                            .as_ref(),
                    )?,
                    presence_penalty: parse_sampling(
                        settings
                            .llm_advanced_settings
                            .presence_penalty
                            .read(cx)
                            .value()
                            .as_ref(),
                        t!("settings.llm_presence_penalty"),
                        -2.0,
                        2.0,
                    )?,
                    repetition_penalty: parse_sampling(
                        settings
                            .llm_advanced_settings
                            .repetition_penalty
                            .read(cx)
                            .value()
                            .as_ref(),
                        t!("settings.llm_repetition_penalty"),
                        0.0,
                        2.0,
                    )?,
                },
            }),
            None => Ok(LlmConfig::default()),
        }
    }

    /// Save the Settings form.
    ///
    /// Everything one Save click changes — bucket connection, font, theme,
    /// assistant, and auto-update settings — is persisted as a single atomic
    /// unit, so a failure leaves the store exactly as it was. On failure the
    /// message is shown as the status and returned to the caller; callers can
    /// tell success from failure without inspecting the status.
    pub(crate) fn save_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        // Never persist fields the environment overrides: those stay in the
        // environment and the stored values remain underneath.
        let stored = BucketConfig::from_preferences(&self.prefs).unwrap_or_default();
        let config = self
            .collect_bucket_config(cx)
            .without_env_overrides(&stored);

        if let Err(message) = config.validate_for_save() {
            let message: SharedString = self.message_text(&message).into();
            self.set_status(message.clone(), StatusKind::Error, cx);
            return Err(message);
        }

        // Validate the sampling fields before anything is persisted, so a
        // typo keeps the modal open instead of saving a half-edited form.
        let llm = match self.collect_llm_config(cx) {
            Ok(llm) => llm,
            Err(message) => {
                let message: SharedString = message.into();
                self.set_status(message.clone(), StatusKind::Error, cx);
                return Err(message);
            }
        };
        let auto_update = self
            .settings
            .as_ref()
            .map(|settings| settings.auto_update)
            .unwrap_or(self.auto_update);
        // Persist the form's edits, not the applied preview fields: a failed
        // save puts the applied font/theme back without losing what the user
        // chose in the form.
        let font = self
            .settings
            .as_ref()
            .map_or_else(|| self.font.clone(), |settings| settings.font.clone());
        let theme_preference = self
            .settings
            .as_ref()
            .map_or(self.theme_preference, |settings| settings.theme_preference);
        let result = save_settings_values(
            &self.prefs,
            &config,
            &font,
            theme_preference,
            &llm,
            auto_update,
        );
        match result {
            Ok(()) => {
                // Every write landed: publish the committed store to the
                // running app (environment overrides still apply at runtime).
                // This also undoes any Settings preview and reloads the library
                // when the bucket scope changed.
                self.reload_persisted_settings(window, cx);
                if self.auto_update {
                    // A fresh check so an update is picked up right away
                    // (no-op while one is already running).
                    self.update
                        .update(cx, |update, cx| update.check(CheckNotice::Silent, true, cx));
                }
                // Close the modal back onto the page underneath (reader or
                // library). The saved assistant settings apply to the next
                // explanation, which re-reads them from preferences.
                self.settings = None;
                self.focus_handle.focus(window, cx);
                self.set_status(t!("status.settings_saved"), StatusKind::Success, cx);
                cx.notify();
                Ok(())
            }
            Err(error) => {
                // Undo any Settings preview (font, theme, synced bucket) so the
                // running app matches what the store actually committed. The
                // form keeps the user's unsaved edits so they can fix the
                // problem and retry.
                self.reload_persisted_settings(window, cx);
                let message: SharedString =
                    t!("status.settings_save_failed", error = error.to_string())
                        .into_owned()
                        .into();
                self.set_status(message.clone(), StatusKind::Error, cx);
                cx.notify();
                Err(message)
            }
        }
    }

    /// Sync with the settings currently in effect: the Settings form values
    /// while the modal is open, otherwise the saved settings plus environment
    /// overrides. Sync now (⌘S, header and Settings buttons) uses this. It
    /// never writes preferences: Save is the only path that persists them.
    pub(crate) fn start_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        self.start_sync_with(config, window, cx);
    }

    /// Sync with the last saved configuration plus environment overrides,
    /// ignoring any unsaved Settings form. Startup and the periodic auto-sync
    /// tick use this, so a background sync never applies half-edited values.
    pub(crate) fn start_sync_effective(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.bucket_config.clone();
        self.start_sync_with(config, window, cx);
    }

    fn start_sync_with(
        &mut self,
        config: BucketConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sync_running {
            return;
        }
        if let Err(message) = config.validate() {
            // Open (or switch to) Settings first: opening clears the status,
            // so the error has to be set after it to stay visible.
            if self.settings.is_none() {
                self.open_settings_tab(SettingsTab::Sync, window, cx);
            } else if let Some(settings) = self.settings.as_mut() {
                settings.tab = SettingsTab::Sync;
                cx.notify();
            }
            self.set_status(self.message_text(&message), StatusKind::Error, cx);
            return;
        }
        // Save is the only path that persists bucket settings. `config` may be
        // an unsaved form preview or carry transient environment overrides;
        // either way it belongs to this run only.
        self.library.configure(config);
        // The bucket scope may have changed with the unsaved form values.
        self.reload_library();
        self.sync_running = true;
        self.set_status(t!("status.sync_contacting"), StatusKind::Info, cx);
        self.library.sync();
    }

    /// Ask the local model server which models it has, as a connection test.
    pub(crate) fn test_llm_connection(&mut self, cx: &mut Context<Self>) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.llm_testing)
        {
            return;
        }
        let config = match self.collect_llm_config(cx) {
            Ok(config) => config,
            Err(message) => {
                self.set_status(message, StatusKind::Error, cx);
                return;
            }
        };
        if config.endpoint.trim().is_empty() {
            self.set_status(
                t!(
                    "status.llm_test_failed",
                    error = t!("settings.llm_endpoint_missing")
                ),
                StatusKind::Error,
                cx,
            );
            return;
        }
        let model = config.model.trim().to_string();
        self.llm_test_sequence += 1;
        let test_id = self.llm_test_sequence;
        if let Some(settings) = self.settings.as_mut() {
            settings.llm_testing = true;
            settings.llm_test_id = test_id;
        }
        self.set_status(t!("status.llm_testing"), StatusKind::Info, cx);
        self.llm.test_connection(TestJob {
            test_id,
            config,
            model,
        });
        cx.notify();
    }

    /// Probe the bucket on the Settings form without applying it. The test
    /// runs against the edited values, while the live bucket and the saved
    /// preferences keep what was already in effect if the user closes without
    /// saving.
    pub(crate) fn test_connection(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(self.message_text(&message), StatusKind::Error, cx);
            return;
        }
        self.set_status(t!("status.sync_testing"), StatusKind::Info, cx);
        self.library.test_connection(config);
    }
}

/// Persist every value one Settings Save applies as a single atomic unit.
///
/// The bucket connection, font, theme, assistant, and auto-update settings
/// are all written inside one SQLite transaction (`BEGIN IMMEDIATE` to
/// `COMMIT`). If any write — or the commit — fails (an I/O error or a full
/// disk, for example), the transaction is rolled back and the store keeps its
/// previous values: none of the new ones become visible. The error is returned
/// so callers can distinguish success from failure.
pub(crate) fn save_settings_values(
    prefs: &Preferences,
    bucket: &BucketConfig,
    font: &FontConfig,
    theme: ThemePreference,
    llm: &LlmConfig,
    auto_update: bool,
) -> anyhow::Result<()> {
    prefs.write_batch(|batch| {
        bucket.save(batch)?;
        font.save(batch)?;
        theme.save(batch)?;
        llm.save(batch)?;
        crate::update::save_auto_update(batch, auto_update)?;
        Ok(())
    })
}

/// A text input prefilled with an optional sampling value (empty when unset).
fn numeric_input<T: std::fmt::Display>(
    window: &mut Window,
    cx: &mut Context<GenesisApp>,
    placeholder: String,
    value: Option<T>,
) -> gpui_kit::Entity<gpui_kit::component::input::InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value.map_or_else(String::new, |value| value.to_string()))
    })
}

/// Parse a sampling field: empty omits the parameter, otherwise the value
/// must be a finite number in `min..=max`. Errors read as a status message.
fn parse_sampling(
    raw: &str,
    name: impl std::fmt::Display,
    min: f32,
    max: f32,
) -> Result<Option<f32>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match raw.parse::<f32>() {
        Ok(value) if value.is_finite() && (min..=max).contains(&value) => Ok(Some(value)),
        _ => Err(t!(
            "status.llm_param_invalid",
            name = name,
            value = raw,
            min = min,
            max = max
        )
        .into_owned()),
    }
}

/// Parse the top-k field: empty omits it, otherwise a whole number ≥ 0.
fn parse_top_k(raw: &str) -> Result<Option<u32>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<u32>().map(Some).map_err(|_| {
        t!(
            "status.llm_top_k_invalid",
            name = t!("settings.llm_top_k"),
            value = raw
        )
        .into_owned()
    })
}

#[cfg(test)]
mod tests;
