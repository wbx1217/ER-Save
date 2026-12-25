//! ER-Save（法环存档管理）Design System — Two-Layer Design Tokens.
//!
//! Layer 1 (`primitive`): raw calibrated warm-obsidian, warm-alabaster,
//! Grace antique-gold, warning amber-orange, danger crimson, and success
//! emerald color scales.
//!
//! Layer 2 (`Palette`): semantic UI roles consumed by `ui/*` and `hud.rs`.
//! No business UI module may embed raw `rgb`/`rgba`/`hsla` literals.
//!
//! Automated unit tests in this module enforce WCAG 2.1 AA contrast ratios
//! (body text >= 4.5:1, large text / icons / key borders >= 3.0:1),
//! monotonic discernible surface elevation steps, and strict hue separation
//! between Brand Gold, Warning Amber-Orange, Danger Crimson, and Success Emerald.

use gpui_kit::{FontFallbacks, FontFeatures, Rgba, rgb, rgba};
use std::sync::Arc;

/// Primary UI font (DirectWrite CJK + Latin balanced baseline).
pub const FONT_UI: &str = "Microsoft YaHei UI";
/// Numerals & compact KPI font (registered Win11 family name for `SegUIVar.ttf`).
pub const FONT_NUM: &str = "Segoe UI Variable";
/// Monospace font for timestamps, byte sizes, SteamIDs, and hotkey badges.
pub const FONT_MONO: &str = "Cascadia Mono";

/// Explicit DirectWrite fallback chain for UI prose.
pub fn font_fallbacks_ui() -> FontFallbacks {
    FontFallbacks::from_fonts(vec![
        "Segoe UI Variable".to_string(),
        "Segoe UI".to_string(),
    ])
}

/// Explicit DirectWrite fallback chain for monospace / tabular telemetry.
pub fn font_fallbacks_mono() -> FontFallbacks {
    FontFallbacks::from_fonts(vec![
        "Consolas".to_string(),
        "Microsoft YaHei UI".to_string(),
    ])
}

/// OpenType tabular lining numerals (`tnum`) for crisp vertical column alignment.
pub fn tabular_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
}

// ---------------------------------------------------------------------------
// Standard 5-Tier Type Ramp (all UI text sizes MUST use one of these 5 tiers)
// ---------------------------------------------------------------------------

/// Tier 1 (11 px): micro badges, hotkey pills, section eyebrows, footer meta.
pub const TEXT_XS: f32 = 11.0;
/// Tier 2 (12 px): secondary metadata, helper copy, timestamps, compact tags.
pub const TEXT_SM: f32 = 12.0;
/// Tier 3 (13 px): body copy, inputs, buttons, list row titles, navigation.
pub const TEXT_BASE: f32 = 13.0;
/// Tier 4 (16 px): inspector primary note title, modal headers, panel titles.
pub const TEXT_LG: f32 = 16.0;
/// Tier 5 (20 px): hero build stats and empty-state display headings.
pub const TEXT_XL: f32 = 20.0;

pub const RADIUS_XS: f32 = 5.0;
pub const RADIUS_SM: f32 = 7.0;
pub const RADIUS_MD: f32 = 9.0;
pub const RADIUS_LG: f32 = 12.0;

/// 224 px sidebar; at `<= 1040` the shell collapses to a 68 px rail.
pub const SIDEBAR_W: f32 = 224.0;
pub const RAIL_W: f32 = 68.0;
pub const RAIL_BREAKPOINT: f32 = 1040.0;
pub const INSPECTOR_W: f32 = 328.0;
pub const INSPECTOR_W_COMPACT: f32 = 308.0;
pub const ROW_H: f32 = 68.0;
pub const ROW_H_COMPACT: f32 = 56.0;
pub const TITLEBAR_H: f32 = 32.0;
/// Toast is centered at y=90 for normal height, 82 for compact (`<= 680`).
pub const TOAST_TOP: f32 = 90.0;
pub const TOAST_TOP_COMPACT: f32 = 82.0;

/// User-selected appearance mode. Fresh installs default to Light (warm alabaster).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeChoice {
    System,
    #[default]
    Light,
    Dark,
}

impl ThemeChoice {
    pub fn from_ui(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("dark") => Self::Dark,
            Some("system") => Self::System,
            Some("light") | None => Self::Light,
            _ => Self::Light,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
            Self::System => Self::Light,
        }
    }

    /// Resolve to a concrete dark flag given the current OS dark mode.
    pub fn resolve(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

// ===========================================================================
// Layer 1: Global Primitives (calibrated hex scales — never used directly in UI)
// ===========================================================================
mod primitive {
    // Warm Obsidian Neutrals (Dark Surface Ladder: base -> chrome -> surface -> surface2 -> elevated)
    pub const OBSIDIAN_950: u32 = 0x141312;
    pub const OBSIDIAN_900: u32 = 0x1A1917;
    pub const OBSIDIAN_850: u32 = 0x1C1B19;
    pub const OBSIDIAN_800: u32 = 0x22201D;
    pub const OBSIDIAN_750: u32 = 0x2B2824;
    pub const OBSIDIAN_700: u32 = 0x35312C;
    pub const OBSIDIAN_650: u32 = 0x413C36;
    pub const OBSIDIAN_500: u32 = 0x736A5F;
    pub const OBSIDIAN_300: u32 = 0xA39A8B;
    pub const OBSIDIAN_200: u32 = 0xC6BEB0;
    pub const OBSIDIAN_50: u32 = 0xF2EDE4;

    // Warm Alabaster Neutrals (Light Surface Ladder: surface2 -> base -> chrome -> surface -> elevated)
    pub const ALABASTER_0: u32 = 0xFFFFFF;
    pub const ALABASTER_50: u32 = 0xFCFBF8;
    pub const ALABASTER_100: u32 = 0xF6F4EF;
    pub const ALABASTER_150: u32 = 0xEFECE6;
    pub const ALABASTER_200: u32 = 0xE6E1D7;
    pub const ALABASTER_250: u32 = 0xDDD7CB;
    pub const ALABASTER_300: u32 = 0xD3CCC0;
    pub const ALABASTER_500: u32 = 0x827A6E;
    pub const ALABASTER_600: u32 = 0x675F54;
    pub const ALABASTER_700: u32 = 0x4F483E;
    pub const ALABASTER_950: u32 = 0x1F1C18;

    // Brand Grace Gold (Hue ~41 deg — strictly distinct from Warning Amber ~24 deg)
    pub const GOLD_50: u32 = 0xFFFDF9;
    pub const GOLD_100: u32 = 0xF5ECDA;
    pub const GOLD_150: u32 = 0xECDFC3;
    pub const GOLD_250: u32 = 0xE2C484;
    pub const GOLD_300: u32 = 0xD6B46C;
    pub const GOLD_400: u32 = 0xC8B080;
    pub const GOLD_650: u32 = 0x6A5733;
    pub const GOLD_700: u32 = 0x845D12;
    pub const GOLD_800: u32 = 0x6E4D0D;
    pub const GOLD_900: u32 = 0x332B1E;
    pub const GOLD_925: u32 = 0x3E3422;
    pub const GOLD_950: u32 = 0x181510;

    // Warning Amber-Orange (Hue ~24-26 deg)
    pub const AMBER_100: u32 = 0xFBECE1;
    pub const AMBER_300: u32 = 0xE2B28B;
    pub const AMBER_400: u32 = 0xEE8434;
    pub const AMBER_650: u32 = 0x7A4922;
    pub const AMBER_700: u32 = 0xA64405;
    pub const AMBER_900: u32 = 0x3A2516;

    // Danger Crimson (Hue ~357 deg)
    pub const CRIMSON_100: u32 = 0xFBEAEB;
    pub const CRIMSON_150: u32 = 0xF5DADA;
    pub const CRIMSON_300: u32 = 0xE4B2B5;
    pub const CRIMSON_400: u32 = 0xEC686D;
    pub const CRIMSON_600: u32 = 0xB82D34;
    pub const CRIMSON_650: u32 = 0x7A3D41;
    pub const CRIMSON_700: u32 = 0xB5262D;
    pub const CRIMSON_800: u32 = 0x991E24;
    pub const CRIMSON_850: u32 = 0x4A282B;
    pub const CRIMSON_900: u32 = 0x3B2123;

    // Success Emerald (Hue ~150 deg)
    pub const EMERALD_100: u32 = 0xE6F4EC;
    pub const EMERALD_300: u32 = 0xA9D6BE;
    pub const EMERALD_400: u32 = 0x4CC285;
    pub const EMERALD_650: u32 = 0x306047;
    pub const EMERALD_700: u32 = 0x176E43;
    pub const EMERALD_900: u32 = 0x1A3226;
}

// ===========================================================================
// Layer 2: Semantic Alias Palette
// ===========================================================================

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    // Surface elevation ladder
    pub base: Rgba,
    pub chrome: Rgba,
    pub surface: Rgba,
    pub surface2: Rgba,
    pub elevated: Rgba,
    pub field: Rgba,
    pub hover: Rgba,
    // Hairline & key borders
    pub line: Rgba,
    pub line_strong: Rgba,
    // Text hierarchy
    pub text: Rgba,
    pub text2: Rgba,
    pub text3: Rgba,
    // Primary Brand Accent (Grace Antique Gold)
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub on_accent: Rgba,
    pub accent_ink: Rgba,
    pub accent_soft: Rgba,
    pub accent_soft2: Rgba,
    // Selection & Focus
    pub selected: Rgba,
    pub selected_hover: Rgba,
    pub selected_border: Rgba,
    pub focus: Rgba,
    pub focus_ring: Rgba,
    // Navigation & Segmented controls
    pub nav_active: Rgba,
    pub nav_active_border: Rgba,
    pub nav_hover: Rgba,
    pub seg_bg: Rgba,
    pub seg_strong_bg: Rgba,
    pub seg_thumb: Rgba,
    // Timeline rail
    pub timeline: Rgba,
    pub node_bg: Rgba,
    // Grace star / gold highlight
    pub gold: Rgba,
    pub gold_soft: Rgba,
    pub gold_border: Rgba,
    // Warning (Amber-Orange — strictly distinct from Brand Gold)
    pub warn: Rgba,
    pub warn_soft: Rgba,
    pub warn_border: Rgba,
    // Danger (Crimson)
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub danger_soft_hover: Rgba,
    pub danger_border: Rgba,
    pub danger_fill: Rgba,
    pub danger_fill_hover: Rgba,
    pub danger_on: Rgba,
    // Success (Emerald)
    pub success: Rgba,
    pub success_soft: Rgba,
    pub success_border: Rgba,
    // Toast pill
    pub toast_bg: Rgba,
    pub toast_text: Rgba,
    pub toast_action: Rgba,
    pub toast_check: Rgba,
    // Hotkey badges
    pub kbd_bg: Rgba,
    pub kbd_border: Rgba,
    pub kbd_text: Rgba,
    pub kbd_accent_bg: Rgba,
    pub kbd_accent_border: Rgba,
    // Profile & Media
    pub profile_bg: Rgba,
    pub avatar_bg: Rgba,
    pub avatar_border: Rgba,
    pub thumb_bg: Rgba,
    pub media_overlay_bg: Rgba,
    pub media_overlay_fg: Rgba,
    // In-game non-activating HUD
    pub hud_bg: Rgba,
    pub hud_border: Rgba,
    pub hud_title_fg: Rgba,
    pub hud_subtitle_fg: Rgba,
    // Scrims & Elevation Shadows
    pub scrim: Rgba,
    pub scrim_nested: Rgba,
    pub scrim_lightbox: Rgba,
    pub shadow_soft: Rgba,
    pub shadow_card: Rgba,
    pub shadow_panel: Rgba,
    pub shadow_toast: Rgba,
    pub shadow_dialog: Rgba,
    pub shadow_thumb: Rgba,
    pub shadow_hairline: Rgba,
}

impl Palette {
    /// Convert an opaque `Rgba` to Win32 `COLORREF` (`0x00BBGGRR`) for DWM.
    pub fn colorref(c: Rgba) -> u32 {
        let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        (b << 16) | (g << 8) | r
    }

    /// Win11 `DWMWA_CAPTION_COLOR` matching the app chrome topbar.
    pub fn caption_colorref(&self) -> u32 {
        Self::colorref(self.chrome)
    }

    /// Win11 `DWMWA_TEXT_COLOR` matching the primary title text.
    pub fn caption_text_colorref(&self) -> u32 {
        Self::colorref(self.text)
    }
}

pub fn light() -> Palette {
    use primitive::*;
    Palette {
        dark: false,
        base: rgb(ALABASTER_150),
        chrome: rgb(ALABASTER_100),
        surface: rgb(ALABASTER_50),
        surface2: rgb(ALABASTER_200),
        elevated: rgb(ALABASTER_0),
        field: rgb(ALABASTER_50),
        hover: rgb(ALABASTER_200),
        line: rgb(ALABASTER_300),
        line_strong: rgb(ALABASTER_500),
        text: rgb(ALABASTER_950),
        text2: rgb(ALABASTER_700),
        text3: rgb(ALABASTER_600),
        accent: rgb(GOLD_700),
        accent_hover: rgb(GOLD_800),
        on_accent: rgb(GOLD_50),
        accent_ink: rgb(GOLD_800),
        accent_soft: rgb(GOLD_100),
        accent_soft2: rgb(GOLD_150),
        selected: rgb(GOLD_100),
        selected_hover: rgb(GOLD_150),
        selected_border: rgb(GOLD_400),
        focus: rgb(GOLD_700),
        focus_ring: rgba(0x845D1240),
        nav_active: rgb(ALABASTER_50),
        nav_active_border: rgb(ALABASTER_300),
        nav_hover: rgb(ALABASTER_200),
        seg_bg: rgb(ALABASTER_200),
        seg_strong_bg: rgb(ALABASTER_250),
        seg_thumb: rgb(ALABASTER_0),
        timeline: rgb(ALABASTER_300),
        node_bg: rgb(ALABASTER_50),
        gold: rgb(GOLD_700),
        gold_soft: rgb(GOLD_100),
        gold_border: rgb(GOLD_400),
        warn: rgb(AMBER_700),
        warn_soft: rgb(AMBER_100),
        warn_border: rgb(AMBER_300),
        danger: rgb(CRIMSON_700),
        danger_soft: rgb(CRIMSON_100),
        danger_soft_hover: rgb(CRIMSON_150),
        danger_border: rgb(CRIMSON_300),
        danger_fill: rgb(CRIMSON_700),
        danger_fill_hover: rgb(CRIMSON_800),
        danger_on: rgb(ALABASTER_0),
        success: rgb(EMERALD_700),
        success_soft: rgb(EMERALD_100),
        success_border: rgb(EMERALD_300),
        toast_bg: rgb(OBSIDIAN_800),
        toast_text: rgb(OBSIDIAN_50),
        toast_action: rgb(GOLD_250),
        toast_check: rgb(EMERALD_400),
        kbd_bg: rgb(ALABASTER_150),
        kbd_border: rgb(ALABASTER_300),
        kbd_text: rgb(ALABASTER_600),
        kbd_accent_bg: rgba(0xFFFDF929),
        kbd_accent_border: rgba(0xFFFDF93D),
        profile_bg: rgb(ALABASTER_50),
        avatar_bg: rgb(GOLD_100),
        avatar_border: rgb(GOLD_400),
        thumb_bg: rgb(ALABASTER_200),
        media_overlay_bg: rgba(0x141312BA),
        media_overlay_fg: rgb(OBSIDIAN_50),
        hud_bg: rgb(OBSIDIAN_900),
        hud_border: rgb(OBSIDIAN_650),
        hud_title_fg: rgb(OBSIDIAN_50),
        hud_subtitle_fg: rgb(OBSIDIAN_200),
        scrim: rgba(0x1413128C),
        scrim_nested: rgba(0x1413126B),
        scrim_lightbox: rgba(0x100F0ED9),
        shadow_soft: rgba(0x1F1C180D),
        shadow_card: rgba(0x1F1C180A),
        shadow_panel: rgba(0x1F1C1814),
        shadow_toast: rgba(0x1F1C182E),
        shadow_dialog: rgba(0x1F1C1829),
        shadow_thumb: rgba(0x1F1C1814),
        shadow_hairline: rgba(0x1F1C180A),
    }
}

pub fn dark() -> Palette {
    use primitive::*;
    Palette {
        dark: true,
        base: rgb(OBSIDIAN_950),
        chrome: rgb(OBSIDIAN_900),
        surface: rgb(OBSIDIAN_800),
        surface2: rgb(OBSIDIAN_750),
        elevated: rgb(OBSIDIAN_700),
        field: rgb(OBSIDIAN_850),
        hover: rgb(OBSIDIAN_750),
        line: rgb(OBSIDIAN_650),
        line_strong: rgb(OBSIDIAN_500),
        text: rgb(OBSIDIAN_50),
        text2: rgb(OBSIDIAN_200),
        text3: rgb(OBSIDIAN_300),
        accent: rgb(GOLD_300),
        accent_hover: rgb(GOLD_250),
        on_accent: rgb(GOLD_950),
        accent_ink: rgb(GOLD_250),
        accent_soft: rgb(GOLD_900),
        accent_soft2: rgb(GOLD_925),
        selected: rgb(GOLD_900),
        selected_hover: rgb(GOLD_925),
        selected_border: rgb(GOLD_650),
        focus: rgb(GOLD_250),
        focus_ring: rgba(0xD6B46C47),
        nav_active: rgb(OBSIDIAN_750),
        nav_active_border: rgb(OBSIDIAN_650),
        nav_hover: rgb(OBSIDIAN_800),
        seg_bg: rgb(OBSIDIAN_800),
        seg_strong_bg: rgb(OBSIDIAN_850),
        seg_thumb: rgb(OBSIDIAN_700),
        timeline: rgb(OBSIDIAN_650),
        node_bg: rgb(OBSIDIAN_800),
        gold: rgb(GOLD_300),
        gold_soft: rgb(GOLD_900),
        gold_border: rgb(GOLD_650),
        warn: rgb(AMBER_400),
        warn_soft: rgb(AMBER_900),
        warn_border: rgb(AMBER_650),
        danger: rgb(CRIMSON_400),
        danger_soft: rgb(CRIMSON_900),
        danger_soft_hover: rgb(CRIMSON_850),
        danger_border: rgb(CRIMSON_650),
        danger_fill: rgb(CRIMSON_600),
        danger_fill_hover: rgb(CRIMSON_800),
        danger_on: rgb(ALABASTER_0),
        success: rgb(EMERALD_400),
        success_soft: rgb(EMERALD_900),
        success_border: rgb(EMERALD_650),
        toast_bg: rgb(OBSIDIAN_700),
        toast_text: rgb(OBSIDIAN_50),
        toast_action: rgb(GOLD_250),
        toast_check: rgb(EMERALD_400),
        kbd_bg: rgb(OBSIDIAN_750),
        kbd_border: rgb(OBSIDIAN_650),
        kbd_text: rgb(OBSIDIAN_300),
        kbd_accent_bg: rgba(0x18151024),
        kbd_accent_border: rgba(0x18151038),
        profile_bg: rgb(OBSIDIAN_800),
        avatar_bg: rgb(GOLD_900),
        avatar_border: rgb(GOLD_650),
        thumb_bg: rgb(OBSIDIAN_900),
        media_overlay_bg: rgba(0x141312C4),
        media_overlay_fg: rgb(OBSIDIAN_50),
        hud_bg: rgb(OBSIDIAN_900),
        hud_border: rgb(OBSIDIAN_650),
        hud_title_fg: rgb(OBSIDIAN_50),
        hud_subtitle_fg: rgb(OBSIDIAN_200),
        scrim: rgba(0x0B0A09B5),
        scrim_nested: rgba(0x0B0A097A),
        scrim_lightbox: rgba(0x080706E6),
        shadow_soft: rgba(0x0000003D),
        shadow_card: rgba(0x00000030),
        shadow_panel: rgba(0x00000059),
        shadow_toast: rgba(0x00000080),
        shadow_dialog: rgba(0x0000008C),
        shadow_thumb: rgba(0x0000004D),
        shadow_hairline: rgba(0x00000014),
    }
}

pub fn palette(is_dark: bool) -> Palette {
    if is_dark { dark() } else { light() }
}

// ===========================================================================
// Automated WCAG 2.1, Surface Elevation (Delta-L*), and Hue Separation Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn linearize(channel: f32) -> f64 {
        let c = channel.clamp(0.0, 1.0) as f64;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn composite_over(fg: Rgba, bg: Rgba) -> Rgba {
        let a = fg.a.clamp(0.0, 1.0);
        Rgba {
            r: fg.r * a + bg.r * (1.0 - a),
            g: fg.g * a + bg.g * (1.0 - a),
            b: fg.b * a + bg.b * (1.0 - a),
            a: 1.0,
        }
    }

    fn relative_luminance(c: Rgba) -> f64 {
        0.2126 * linearize(c.r) + 0.7152 * linearize(c.g) + 0.0722 * linearize(c.b)
    }

    fn contrast_ratio(fg: Rgba, bg: Rgba) -> f64 {
        let bg_opaque = if bg.a < 0.999 {
            composite_over(bg, rgb(0x141312))
        } else {
            bg
        };
        let fg_opaque = if fg.a < 0.999 {
            composite_over(fg, bg_opaque)
        } else {
            fg
        };
        let la = relative_luminance(fg_opaque);
        let lb = relative_luminance(bg_opaque);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn lightness_lstar(c: Rgba) -> f64 {
        let y = relative_luminance(c);
        if y <= 0.008856 {
            y * 903.3
        } else {
            116.0 * y.cbrt() - 16.0
        }
    }

    fn hue_degrees(c: Rgba) -> f64 {
        let r = c.r as f64;
        let g = c.g as f64;
        let b = c.b as f64;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        if d.abs() < 1e-6 {
            return 0.0;
        }
        let h = if (max - r).abs() < 1e-6 {
            ((g - b) / d) % 6.0
        } else if (max - g).abs() < 1e-6 {
            ((b - r) / d) + 2.0
        } else {
            ((r - g) / d) + 4.0
        };
        let mut deg = h * 60.0;
        if deg < 0.0 {
            deg += 360.0;
        }
        deg
    }

    fn hue_distance(a: f64, b: f64) -> f64 {
        let diff = (a - b).abs() % 360.0;
        diff.min(360.0 - diff)
    }

    fn assert_body_contrast(theme: &str, name: &str, fg: Rgba, bg: Rgba) {
        let cr = contrast_ratio(fg, bg);
        assert!(
            cr >= 4.5,
            "[{theme}] body contrast `{name}` = {cr:.2}:1 (expected >= 4.5:1)"
        );
    }

    fn assert_ui_contrast(theme: &str, name: &str, fg: Rgba, bg: Rgba) {
        let cr = contrast_ratio(fg, bg);
        assert!(
            cr >= 3.0,
            "[{theme}] UI/icon/border contrast `{name}` = {cr:.2}:1 (expected >= 3.0:1)"
        );
    }

    #[test]
    fn wcag_aa_body_and_ui_contrast_dark_and_light() {
        for (name, p) in [("dark", dark()), ("light", light())] {
            // Core text hierarchy on every primary surface
            for (surf_name, surf) in [
                ("base", p.base),
                ("chrome", p.chrome),
                ("surface", p.surface),
                ("surface2", p.surface2),
                ("elevated", p.elevated),
            ] {
                assert_body_contrast(name, &format!("text on {surf_name}"), p.text, surf);
                assert_body_contrast(name, &format!("text2 on {surf_name}"), p.text2, surf);
                assert_body_contrast(name, &format!("text3 on {surf_name}"), p.text3, surf);
            }

            // Selected / soft surfaces
            assert_body_contrast(name, "text on selected", p.text, p.selected);
            assert_body_contrast(name, "text2 on selected", p.text2, p.selected);
            assert_body_contrast(name, "accent_ink on surface", p.accent_ink, p.surface);
            assert_body_contrast(name, "accent_ink on accent_soft", p.accent_ink, p.accent_soft);
            assert_body_contrast(name, "gold on surface", p.gold, p.surface);
            assert_body_contrast(name, "gold on gold_soft", p.gold, p.gold_soft);

            // Primary CTA & Danger CTA buttons
            assert_body_contrast(name, "on_accent on accent", p.on_accent, p.accent);
            assert_body_contrast(name, "on_accent on accent_hover", p.on_accent, p.accent_hover);
            assert_body_contrast(name, "danger_on on danger_fill", p.danger_on, p.danger_fill);
            assert_body_contrast(
                name,
                "danger_on on danger_fill_hover",
                p.danger_on,
                p.danger_fill_hover,
            );

            // Semantic status text on surface & soft containers
            assert_body_contrast(name, "warn on surface", p.warn, p.surface);
            assert_body_contrast(name, "warn on warn_soft", p.warn, p.warn_soft);
            assert_body_contrast(name, "danger on surface", p.danger, p.surface);
            assert_body_contrast(name, "danger on danger_soft", p.danger, p.danger_soft);
            assert_body_contrast(name, "success on surface", p.success, p.surface);
            assert_body_contrast(name, "success on success_soft", p.success, p.success_soft);

            // Toast, kbd, media overlay & HUD
            assert_body_contrast(name, "toast_text on toast_bg", p.toast_text, p.toast_bg);
            assert_body_contrast(name, "kbd_text on kbd_bg", p.kbd_text, p.kbd_bg);
            assert_body_contrast(
                name,
                "media_overlay_fg on media_overlay_bg",
                p.media_overlay_fg,
                p.media_overlay_bg,
            );
            assert_body_contrast(name, "hud_title_fg on hud_bg", p.hud_title_fg, p.hud_bg);
            assert_body_contrast(
                name,
                "hud_subtitle_fg on hud_bg",
                p.hud_subtitle_fg,
                p.hud_bg,
            );

            // Large text / icons / key borders (>= 3.0:1)
            assert_ui_contrast(name, "accent on surface", p.accent, p.surface);
            assert_ui_contrast(name, "accent on chrome", p.accent, p.chrome);
            assert_ui_contrast(name, "focus on surface", p.focus, p.surface);
            assert_ui_contrast(name, "line_strong on surface", p.line_strong, p.surface);
            assert_ui_contrast(name, "toast_action on toast_bg", p.toast_action, p.toast_bg);
            assert_ui_contrast(name, "toast_check on toast_bg", p.toast_check, p.toast_bg);
        }
    }

    #[test]
    fn surface_elevation_ladder_is_monotonic_and_discernible() {
        let d = dark();
        let d_steps = [
            ("base", lightness_lstar(d.base)),
            ("chrome", lightness_lstar(d.chrome)),
            ("surface", lightness_lstar(d.surface)),
            ("surface2", lightness_lstar(d.surface2)),
            ("elevated", lightness_lstar(d.elevated)),
        ];
        for pair in d_steps.windows(2) {
            let delta = pair[1].1 - pair[0].1;
            assert!(
                delta >= 2.2,
                "[dark] surface step {} ({:.2}) -> {} ({:.2}) delta {:.2} too flat (< 2.2 L*)",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1,
                delta
            );
        }

        let l = light();
        let l_steps = [
            ("surface2", lightness_lstar(l.surface2)),
            ("base", lightness_lstar(l.base)),
            ("chrome", lightness_lstar(l.chrome)),
            ("surface", lightness_lstar(l.surface)),
        ];
        for pair in l_steps.windows(2) {
            let delta = pair[1].1 - pair[0].1;
            assert!(
                delta >= 2.0,
                "[light] surface step {} ({:.2}) -> {} ({:.2}) delta {:.2} too flat (< 2.0 L*)",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1,
                delta
            );
        }
        assert!(
            lightness_lstar(l.elevated) > lightness_lstar(l.surface),
            "[light] elevated must sit above surface"
        );
    }

    #[test]
    fn brand_gold_and_semantic_status_hues_do_not_conflict() {
        for (name, p) in [("dark", dark()), ("light", light())] {
            let h_gold = hue_degrees(p.accent);
            let h_warn = hue_degrees(p.warn);
            let h_danger = hue_degrees(p.danger);
            let h_success = hue_degrees(p.success);

            assert!(
                hue_distance(h_gold, h_warn) >= 12.0,
                "[{name}] Brand Gold ({h_gold:.1}°) too close to Warning Amber ({h_warn:.1}°)"
            );
            assert!(
                hue_distance(h_gold, h_danger) >= 35.0,
                "[{name}] Brand Gold ({h_gold:.1}°) too close to Danger Crimson ({h_danger:.1}°)"
            );
            assert!(
                hue_distance(h_warn, h_danger) >= 20.0,
                "[{name}] Warning Amber ({h_warn:.1}°) too close to Danger Crimson ({h_danger:.1}°)"
            );
            assert!(
                hue_distance(h_gold, h_success) >= 80.0,
                "[{name}] Brand Gold ({h_gold:.1}°) too close to Success Emerald ({h_success:.1}°)"
            );
        }
    }

    #[test]
    fn default_theme_is_light_first() {
        assert_eq!(ThemeChoice::default(), ThemeChoice::Light);
        assert_eq!(ThemeChoice::from_ui(None), ThemeChoice::Light);
        assert_eq!(ThemeChoice::from_ui(Some("light")), ThemeChoice::Light);
        assert_eq!(ThemeChoice::from_ui(Some("system")), ThemeChoice::System);
        assert_eq!(ThemeChoice::from_ui(Some("dark")), ThemeChoice::Dark);
    }
}
