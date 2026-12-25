//! Minimal embedded SVG icon source for ER-Save.
//!
//! Embeds ONLY the exact 28 Lucide SVG icons used by ER-Save (and GPUI Input)
//! via `icon_assets!`, dropping both `AllAssets` (1,830+ icons) and default
//! `Assets` (107+ icons) so LTO dead-strips all unused SVG bytes from `.rdata`.

use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    AppIcons,
    [
        ArrowLeftRight,
        BookOpen,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        CircleAlert,
        CircleX,
        Expand,
        FolderOpen,
        Gamepad2,
        Image,
        Info,
        Layers,
        LoaderCircle,
        Monitor,
        Moon,
        Pencil,
        Play,
        Plus,
        RotateCcw,
        Search,
        Shield,
        ShieldCheck,
        SlidersHorizontal,
        Star,
        StarFill,
        Sun,
        Trash,
        TriangleAlert,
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
        AppIcons.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        AppIcons.list(path)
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
            IconName::ArrowLeftRight,
            IconName::BookOpen,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronLeft,
            IconName::ChevronRight,
            IconName::CircleAlert,
            IconName::Expand,
            IconName::FolderOpen,
            IconName::Gamepad2,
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
