//! Settings, bucket configuration, and sync controls.

use super::{GenesisApp, SettingsState, StatusKind, View};
use crate::fonts::FontConfig;
use crate::theme;
use crate::update::CheckNotice;
use genesis_core::config::BucketConfig;
use genesis_core::llm::{LlmConfig, list_models};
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
        let font = self.font.with_size_offset(delta);
        if font.size != self.font.size {
            self.font = font;
            self.apply_font(cx);
        }
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bucket_config = BucketConfig::load(&self.prefs).unwrap_or_default();
        self.font = FontConfig::load(&self.prefs).unwrap_or_default();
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
                    this.font.family = family.clone();
                    this.apply_font(cx);
                }
            },
        );

        self.settings = Some(SettingsState {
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
            font_family,
            _font_family_subscription,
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
            llm_testing: false,
            auto_check_updates: self.auto_check_updates,
        });
        self.view = View::Settings;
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

    pub(crate) fn collect_llm_config(&self, cx: &App) -> LlmConfig {
        match self.settings.as_ref() {
            Some(settings) => LlmConfig {
                endpoint: settings.llm_endpoint.read(cx).value().trim().to_string(),
                model: settings.llm_model.read(cx).value().trim().to_string(),
                api_key: settings.llm_api_key.read(cx).value().trim().to_string(),
            },
            None => LlmConfig::default(),
        }
    }

    pub(crate) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        let llm = self.collect_llm_config(cx);
        let auto_check = self
            .settings
            .as_ref()
            .map(|settings| settings.auto_check_updates)
            .unwrap_or(self.auto_check_updates);
        let result = config
            .save(&self.prefs)
            .and_then(|()| self.font.save(&self.prefs))
            .and_then(|()| llm.save(&self.prefs))
            .and_then(|()| crate::update::save_auto_check(&self.prefs, auto_check));
        match result {
            Ok(()) => {
                self.bucket_config = BucketConfig::from_preferences(&self.prefs).unwrap_or(config);
                self.font = FontConfig::load(&self.prefs).unwrap_or_default();
                self.auto_check_updates = auto_check;
                if auto_check {
                    // A fresh check so the header icon reflects the setting
                    // right away (no-op while one is already running).
                    self.update
                        .update(cx, |update, cx| update.check(CheckNotice::Silent, cx));
                }
                self.library.configure(self.bucket_config.clone());
                // The bucket scope may have changed: re-read the database and
                // rebuild the library list (rows, covers, page).
                self.reload_library();
                self.set_status(t!("status.settings_saved"), StatusKind::Success, cx);
                self.view = View::Library;
                self.settings = None;
            }
            Err(error) => {
                self.set_status(
                    t!("status.settings_save_failed", error = error.to_string()),
                    StatusKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn start_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_running {
            return;
        }
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(self.message_text(&message), StatusKind::Error, cx);
            if self.settings.is_none() {
                self.open_settings(window, cx);
            } else {
                self.view = View::Settings;
                cx.notify();
            }
            return;
        }
        self.bucket_config = config.clone();
        let _ = config.save(&self.prefs);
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
        let config = self.collect_llm_config(cx);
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
        if let Some(settings) = self.settings.as_mut() {
            settings.llm_testing = true;
        }
        self.set_status(t!("status.llm_testing"), StatusKind::Info, cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { list_models(&config) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(settings) = app.settings.as_mut() {
                    settings.llm_testing = false;
                }
                match result {
                    Ok(models) => {
                        if !model.is_empty() && !models.contains(&model) {
                            app.set_status(
                                t!("status.llm_model_missing", model = model),
                                StatusKind::Error,
                                cx,
                            );
                        } else {
                            app.set_status(
                                t!("status.llm_connected", count = models.len()),
                                StatusKind::Success,
                                cx,
                            );
                        }
                    }
                    Err(error) => app.set_status(
                        t!("status.llm_test_failed", error = format!("{error:#}")),
                        StatusKind::Error,
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn test_connection(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(self.message_text(&message), StatusKind::Error, cx);
            return;
        }
        self.library.configure(config);
        self.set_status(t!("status.sync_testing"), StatusKind::Info, cx);
        self.library.test_connection();
    }
}
