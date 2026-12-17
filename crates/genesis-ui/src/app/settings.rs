//! Settings, bucket configuration, and sync controls.

use super::*;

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
                    .placeholder("your-name or org")
                    .default_value(config.namespace)
            }),
            bucket: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("my-bucket")
                    .default_value(config.bucket)
            }),
            prefix: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("pdfs")
                    .default_value(config.prefix)
            }),
            mount_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional: a local mount of the bucket")
                    .default_value(config.mount_path)
            }),
            access_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("HFAK…")
                    .default_value(config.access_key)
            }),
            secret_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("S3 secret key")
                    .default_value(config.secret_key)
                    .masked(true)
            }),
            auto_sync: config.auto_sync,
            use_mount: config.mount,
            font_family,
            _font_family_subscription,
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

    pub(crate) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        let result = config
            .save(&self.prefs)
            .and_then(|()| self.font.save(&self.prefs));
        match result {
            Ok(()) => {
                self.bucket_config = BucketConfig::from_preferences(&self.prefs).unwrap_or(config);
                self.font = FontConfig::load(&self.prefs).unwrap_or_default();
                self.library.configure(self.bucket_config.clone());
                // The bucket scope may have changed: re-read the database and
                // rebuild the library list (rows, covers, page).
                self.reload_library();
                self.set_status("Settings saved.", StatusKind::Success, cx);
                self.view = View::Library;
                self.settings = None;
            }
            Err(error) => {
                self.set_status(
                    format!("Could not save settings: {error}"),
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
            self.set_status(message, StatusKind::Error, cx);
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
        self.set_status("Contacting the bucket…", StatusKind::Info, cx);
        self.library.sync();
    }

    pub(crate) fn test_connection(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(message, StatusKind::Error, cx);
            return;
        }
        self.library.configure(config);
        self.set_status("Testing the bucket connection…", StatusKind::Info, cx);
        self.library.test_connection();
    }
}
