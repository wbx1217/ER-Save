//! Review 5 visual tokens (light/dark) translated from `migration/design/styles.css`.
//! All components consume these semantic roles; no raw hex in UI modules.

use gpui_kit::{Rgba, rgb, rgba};

pub const FONT_UI: &str = "Microsoft YaHei UI";
pub const FONT_NUM: &str = "Segoe UI Variable Display";
pub const FONT_MONO: &str = "Cascadia Mono";

pub const RADIUS_XS: f32 = 5.0;
pub const RADIUS_SM: f32 = 7.0;
pub const RADIUS_MD: f32 = 9.0;
pub const RADIUS_LG: f32 = 12.0;

/// 224 px sidebar; at `<= 1040` the shell collapses to a 68 px rail.
pub const SIDEBAR_W: f32 = 224.0;
pub const RAIL_W: f32 = 68.0;
/// The rail breakpoint from review 5 (`@media (max-width: 1040px)`).
pub const RAIL_BREAKPOINT: f32 = 1040.0;
pub const INSPECTOR_W: f32 = 328.0;
pub const INSPECTOR_W_COMPACT: f32 = 308.0;
pub const ROW_H: f32 = 68.0;
pub const ROW_H_COMPACT: f32 = 56.0;
pub const TITLEBAR_H: f32 = 32.0;
/// Toast is centered at y=90 for normal height, 82 for compact (`<= 680`).
pub const TOAST_TOP: f32 = 90.0;
pub const TOAST_TOP_COMPACT: f32 = 82.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub fn from_ui(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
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
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    /// Resolve to a concrete light/dark appearance given the current system flag.
    pub fn resolve(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub base: Rgba,
    pub chrome: Rgba,
    pub surface: Rgba,
    pub surface2: Rgba,
    pub field: Rgba,
    pub hover: Rgba,
    pub line: Rgba,
    pub line_strong: Rgba,
    pub text: Rgba,
    pub text2: Rgba,
    pub text3: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub on_accent: Rgba,
    pub accent_ink: Rgba,
    pub accent_soft: Rgba,
    pub accent_soft2: Rgba,
    pub selected: Rgba,
    pub selected_hover: Rgba,
    pub selected_border: Rgba,
    pub focus: Rgba,
    pub focus_ring: Rgba,
    pub nav_active: Rgba,
    pub nav_active_border: Rgba,
    pub nav_hover: Rgba,
    pub seg_bg: Rgba,
    pub seg_strong_bg: Rgba,
    pub seg_thumb: Rgba,
    pub timeline: Rgba,
    pub node_bg: Rgba,
    pub gold: Rgba,
    pub gold_soft: Rgba,
    pub gold_border: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub danger_soft_hover: Rgba,
    pub danger_border: Rgba,
    pub danger_fill: Rgba,
    pub danger_fill_hover: Rgba,
    pub danger_on: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub success_border: Rgba,
    pub toast_bg: Rgba,
    pub toast_text: Rgba,
    pub toast_action: Rgba,
    pub toast_check: Rgba,
    pub kbd_bg: Rgba,
    pub kbd_border: Rgba,
    pub kbd_text: Rgba,
    pub kbd_accent_bg: Rgba,
    pub kbd_accent_border: Rgba,
    pub profile_bg: Rgba,
    pub avatar_bg: Rgba,
    pub avatar_border: Rgba,
    pub thumb_bg: Rgba,
    pub scrim: Rgba,
    pub shadow_panel: Rgba,
    pub shadow_toast: Rgba,
}

pub fn light() -> Palette {
    Palette {
        dark: false,
        base: rgb(0xF5F5F7),
        chrome: rgb(0xF3F3F5),
        surface: rgb(0xFFFFFF),
        surface2: rgb(0xF6F6F8),
        field: rgb(0xFFFFFF),
        hover: rgb(0xF3F3F5),
        line: rgb(0xE5E5EA),
        line_strong: rgb(0xD1D1D6),
        text: rgb(0x1D1D1F),
        text2: rgb(0x5F5F64),
        text3: rgb(0x6E6E73),
        accent: rgb(0x0071E3),
        accent_hover: rgb(0x0066CC),
        on_accent: rgb(0xFFFFFF),
        accent_ink: rgb(0x0066CC),
        accent_soft: rgb(0xEAF3FF),
        accent_soft2: rgb(0xDCEBFF),
        selected: rgb(0xEEF5FF),
        selected_hover: rgb(0xE5F0FF),
        selected_border: rgb(0xC3DBF7),
        focus: rgb(0x0071E3),
        focus_ring: rgba(0x0071E33D),
        nav_active: rgb(0xFFFFFF),
        nav_active_border: rgb(0xE1E1E5),
        nav_hover: rgb(0xEAEAED),
        seg_bg: rgb(0xEFEFF1),
        seg_strong_bg: rgb(0xE8E8EB),
        seg_thumb: rgb(0xFFFFFF),
        timeline: rgb(0xD5D5DA),
        node_bg: rgb(0xFFFFFF),
        gold: rgb(0x9A6200),
        gold_soft: rgb(0xFBF2E1),
        gold_border: rgb(0xEEDFC2),
        danger: rgb(0xB3262B),
        danger_soft: rgb(0xFCEDEC),
        danger_soft_hover: rgb(0xF9E1DF),
        danger_border: rgb(0xF0C4C1),
        danger_fill: rgb(0xC7202B),
        danger_fill_hover: rgb(0xAD1B24),
        danger_on: rgb(0xFFFFFF),
        success: rgb(0x1E7C43),
        success_soft: rgb(0xE9F5EE),
        success_border: rgb(0xBFE2CE),
        toast_bg: rgb(0x1D1D1F),
        toast_text: rgb(0xFFFFFF),
        toast_action: rgb(0x8CC5FF),
        toast_check: rgb(0x6FD899),
        kbd_bg: rgb(0xF5F5F7),
        kbd_border: rgb(0xE5E5EA),
        kbd_text: rgb(0x636368),
        kbd_accent_bg: rgba(0xFFFFFF2B),
        kbd_accent_border: rgba(0xFFFFFF3B),
        profile_bg: rgb(0xFFFFFF),
        avatar_bg: rgb(0xFBF2E1),
        avatar_border: rgb(0xEEDFC2),
        thumb_bg: rgb(0xECECEF),
        scrim: rgba(0x14141699),
        shadow_panel: rgba(0x00000009),
        shadow_toast: rgba(0x00000029),
    }
}

pub fn dark() -> Palette {
    Palette {
        dark: true,
        base: rgb(0x1C1C1E),
        chrome: rgb(0x1B1B1D),
        surface: rgb(0x262628),
        surface2: rgb(0x2C2C2E),
        field: rgb(0x232325),
        hover: rgb(0x2E2E31),
        line: rgb(0x3A3A3C),
        line_strong: rgb(0x4A4A4E),
        text: rgb(0xF5F5F7),
        text2: rgb(0xB0B0B5),
        text3: rgb(0x9C9CA3),
        accent: rgb(0x5EB3FF),
        accent_hover: rgb(0x78C0FF),
        on_accent: rgb(0x071B30),
        accent_ink: rgb(0x7DC3FF),
        accent_soft: rgb(0x1D3148),
        accent_soft2: rgb(0x24405C),
        selected: rgb(0x1D3248),
        selected_hover: rgb(0x223B56),
        selected_border: rgb(0x315374),
        focus: rgb(0x7DC3FF),
        focus_ring: rgba(0x7DC3FF3D),
        nav_active: rgb(0x2A2A2D),
        nav_active_border: rgb(0x39393C),
        nav_hover: rgb(0x232326),
        seg_bg: rgb(0x2C2C2E),
        seg_strong_bg: rgb(0x252527),
        seg_thumb: rgb(0x3D3D40),
        timeline: rgb(0x3D3D40),
        node_bg: rgb(0x262628),
        gold: rgb(0xF0C675),
        gold_soft: rgb(0x3A2F1E),
        gold_border: rgb(0x59482B),
        danger: rgb(0xFF9C93),
        danger_soft: rgb(0x3A2422),
        danger_soft_hover: rgb(0x482B28),
        danger_border: rgb(0x6B3A35),
        danger_fill: rgb(0xC7202B),
        danger_fill_hover: rgb(0xAD1B24),
        danger_on: rgb(0xFFFFFF),
        success: rgb(0x72D397),
        success_soft: rgb(0x1D3328),
        success_border: rgb(0x2F5942),
        toast_bg: rgb(0xF5F5F7),
        toast_text: rgb(0x1D1D1F),
        toast_action: rgb(0x0066CC),
        toast_check: rgb(0x1E7C43),
        kbd_bg: rgb(0x2E2E31),
        kbd_border: rgb(0x3D3D40),
        kbd_text: rgb(0xA9A9AF),
        kbd_accent_bg: rgba(0x071B301F),
        kbd_accent_border: rgba(0x071B3029),
        profile_bg: rgb(0x262628),
        avatar_bg: rgb(0x3A2F1E),
        avatar_border: rgb(0x59482B),
        thumb_bg: rgb(0x202022),
        scrim: rgba(0x000000A8),
        shadow_panel: rgba(0x0000004D),
        shadow_toast: rgba(0x0000007A),
    }
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        crate::theme::dark()
    } else {
        crate::theme::light()
    }
}
