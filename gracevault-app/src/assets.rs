//! Minimal embedded SVG icon source for GraceVault.
//!
//! Instead of mounting `gpui_kit::assets::AllAssets` (which embeds all 1,830+
//! Lucide icons, ~1+ MiB), we compose `gpui_kit::assets::Assets` (the ~107
//! default component icons, ~44 KB) with only the 11 extra icons used by our
//! UI. All SVG bytes are borrowed directly from static storage with zero
//! runtime copies.

use gpui_kit::assets::Assets as DefaultAssets;
use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Expand,
        Image,
        Layers,
        Monitor,
        Pencil,
        RotateCcw,
        Shield,
        ShieldCheck,
        SlidersHorizontal,
        Trash,
        X,
    ]
);

/// Application asset source passed to `gpui_kit::application().with_assets(...)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        DefaultAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = DefaultAssets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::AppAssets;
    use gpui_kit::assets::IconName;
    use gpui_kit::AssetSource;

    /// Every `IconName` referenced in `gracevault-app/src/ui/*` must resolve
    /// to a non-empty embedded SVG payload so no icon can render blank.
    #[test]
    fn all_used_icons_are_embedded() {
        let used = [
            IconName::BookOpen,
            IconName::Check,
            IconName::ChevronLeft,
            IconName::ChevronRight,
            IconName::CircleAlert,
            IconName::Expand,
            IconName::FolderOpen,
            IconName::Image,
            IconName::Info,
            IconName::Layers,
            IconName::LoaderCircle,
            IconName::Monitor,
            IconName::Moon,
            IconName::Pencil,
            IconName::Play,
            IconName::Plus,
            IconName::RotateCcw,
            IconName::Search,
            IconName::Shield,
            IconName::ShieldCheck,
            IconName::SlidersHorizontal,
            IconName::Star,
            IconName::StarFill,
            IconName::Sun,
            IconName::Trash,
            IconName::TriangleAlert,
            IconName::X,
        ];
        for icon in used {
            let path = icon.path();
            let loaded = AppAssets
                .load(path.as_ref())
                .unwrap_or_else(|e| panic!("failed to load icon {icon:?} ({path}): {e}"));
            let bytes = loaded.unwrap_or_else(|| panic!("missing icon {icon:?} ({path})"));
            assert!(
                !bytes.is_empty(),
                "icon {icon:?} ({path}) resolved to empty payload"
            );
        }
    }
}
