//! Application assets: the default GPUI Kit icons plus a few extra ones.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets as ComponentAssets, icon_assets},
};

icon_assets!(
    ExtraIcons,
    [
        Bookmark,
        LayoutGrid,
        List,
        BookmarkCheck,
        Cloud,
        CloudDownload,
        Download,
        LocateFixed,
        Moon,
        Palette,
        Pencil,
        PlugZap,
        Search,
        Sparkles,
        Sun,
        SunMoon,
        Tag,
        Trash,
        Volume2
    ]
);

/// The application icon, shown in the About dialog.
pub(crate) const APP_ICON: &str = "logo/genesis-icon-256.png";
const APP_ICON_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/logo/genesis-icon-256.png"
));

/// Bundled assets: the app icon and any component assets GPUI Kit needs.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_BYTES)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ComponentAssets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        if path.is_empty() || APP_ICON.starts_with(path) {
            paths.push(APP_ICON.into());
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_icons_resolve() {
        assert!(AppAssets.load("icons/trash.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/pencil.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/search.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/sparkles.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/cloud.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/locate-fixed.svg").unwrap().is_some());
        assert!(
            AppAssets
                .load("icons/cloud-download.svg")
                .unwrap()
                .is_some()
        );
        assert!(AppAssets.load("icons/download.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/sun.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/moon.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/sun-moon.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/palette.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/tag.svg").unwrap().is_some());
        assert!(AppAssets.load("icons/volume-2.svg").unwrap().is_some());
        assert!(AppAssets.load(APP_ICON).unwrap().is_some());
        assert!(
            AppAssets
                .list("icons/")
                .unwrap()
                .iter()
                .any(|path| path == "icons/trash.svg")
        );
    }
}
