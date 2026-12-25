//! Right-hand inspector: snapshot detail (active / restore point / deleted /
//! rebuild), the restore confirmation, success and error pages, and the
//! inline note editor.
//!
//! `mod.rs` already gives us a padded scroll container; the returned element
//! is width-adaptive and only adds its own internal blocks. Confirm / Success
//! / Error pages use a minimum height equal to the inspector's inner height so
//! their body sits vertically centred (matching the design) while still
//! scrolling if a long error message overflows.
mod confirm;
mod detail;
mod error;
mod success;


use crate::app::GraceApp;
use crate::ui::focus_ring;
use crate::ui::widgets::{self, ButtonVariant};
use chrono::{Datelike, Local, TimeZone, Weekday};
use gracevault_app::theme::{
    FONT_MONO, FONT_NUM, FONT_UI, Palette, TEXT_BASE, TEXT_SM, TEXT_XL, tabular_features,
};
use gracevault_app::model::{category_label, Inspector, SnapshotRecord};
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Formatting helpers (shared with `modals.rs`)
// ---------------------------------------------------------------------------

fn local_dt(secs: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_opt(secs, 0).single()
}

fn weekday_zh(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "一",
        Weekday::Tue => "二",
        Weekday::Wed => "三",
        Weekday::Thu => "四",
        Weekday::Fri => "五",
        Weekday::Sat => "六",
        Weekday::Sun => "日",
    }
}

/// Local `HH:MM` for a UTC-seconds timestamp (`--:--` when invalid).
pub(crate) fn hhmm(secs: i64) -> String {
    local_dt(secs)
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".to_string())
}

/// Local `YYYY年M月D日 · 周X` for the prominent inspector header.
pub(crate) fn date_full_weekday(secs: i64) -> String {
    match local_dt(secs) {
        Some(d) => format!(
            "{}年{}月{}日 · 周{}",
            d.year(),
            d.month(),
            d.day(),
            weekday_zh(d.weekday())
        ),
        None => "—".to_string(),
    }
}

/// Local `M月D日 · 周X` (compact format for timelines and secondary labels).
pub(crate) fn date_weekday(secs: i64) -> String {
    match local_dt(secs) {
        Some(d) => format!(
            "{}月{}日 · 周{}",
            d.month(),
            d.day(),
            weekday_zh(d.weekday())
        ),
        None => "—".to_string(),
    }
}

/// Local `M月D日 · 周X · HH:MM` — the lightbox meta format from the design.
pub(crate) fn date_weekday_time(secs: i64) -> String {
    match local_dt(secs) {
        Some(d) => format!(
            "{}月{}日 · 周{} · {}",
            d.month(),
            d.day(),
            weekday_zh(d.weekday()),
            d.format("%H:%M")
        ),
        None => "—".to_string(),
    }
}

/// Design playtime format: `77 小时 40 分` (seconds truncated to minutes).
pub(crate) fn playtime_zh(secs: u32) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    if hours > 0 {
        format!("{hours} 小时 {minutes} 分")
    } else {
        format!("{minutes} 分")
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn target_summary(record: &SnapshotRecord) -> String {
    let cat = category_label(&record.category);
    let title = record.title.trim();
    if title.is_empty() || title == cat {
        cat.to_string()
    } else {
        format!("{cat} · {title}")
    }
}

/// `(level · playtime, location)` with missing fields omitted; `—` when
/// nothing at all is known.
pub(crate) fn compare_values(
    level: Option<u32>,
    playtime: Option<u32>,
    location: Option<&str>,
) -> (String, Option<String>) {
    let mut parts: Vec<String> = Vec::new();
    if let Some(lv) = level {
        parts.push(format!("Lv.{lv}"));
    }
    if let Some(secs) = playtime {
        parts.push(playtime_zh(secs));
    }
    let top = if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(" · ")
    };
    let loc = location
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (top, loc)
}

/// Inner height of the inspector scroll area (excluding its padding). Used as
/// the minimum height of the centred confirm / success / error bodies so they
/// match the design's vertical centring without ever being clipped.
pub(crate) fn panel_inner_h(window: &Window, compact_w: bool, compact_h: bool) -> f32 {
    let vh = f32::from(window.viewport_size().height);
    let ws_v = if compact_w { 10. + 12. } else { 14. + 16. };
    let ws_gap = if compact_w { 10. } else { 14. };
    let topbar_h = if compact_h { 32. } else { 34. };
    let insp_pad_v = 2. * if compact_h { 12. } else { 16. };
    let panel = (vh - ws_v - ws_gap - topbar_h).max(120.);
    (panel - 2. - insp_pad_v).max(120.)
}

// ---------------------------------------------------------------------------
// Shared button builders
// ---------------------------------------------------------------------------

fn button_colors(
    variant: ButtonVariant,
    p: &Palette,
    enabled: bool,
) -> (Rgba, Rgba, Rgba, Rgba, Rgba, Rgba, FontWeight) {
    // (bg, hover_bg, fg, hover_fg, border, hover_border, weight)
    let (bg, hover_bg, fg, hover_fg, border, hover_border, weight) = match variant {
        ButtonVariant::Primary => (
            p.accent,
            p.accent_hover,
            p.on_accent,
            p.on_accent,
            p.accent,
            p.accent_hover,
            FontWeight::SEMIBOLD,
        ),
        ButtonVariant::Quiet => (
            p.surface,
            p.surface2,
            p.text2,
            p.text,
            p.line,
            p.line_strong,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::Soft => (
            p.surface2,
            p.hover,
            p.text2,
            p.text,
            p.line,
            p.line_strong,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::DangerOutline => (
            p.surface,
            p.danger_soft,
            p.danger,
            p.danger,
            p.danger_border,
            p.danger,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::DangerFill => (
            p.danger_fill,
            p.danger_fill_hover,
            p.danger_on,
            p.danger_on,
            p.danger_fill,
            p.danger_fill_hover,
            FontWeight::SEMIBOLD,
        ),
    };
    if enabled {
        (bg, hover_bg, fg, hover_fg, border, hover_border, weight)
    } else {
        (p.surface2, p.surface2, p.text3, p.text3, p.line, p.line, weight)
    }
}

/// Single-layer rounded action button so hover, active, border, and focus ring
/// all follow the same 9 px radius cleanly (no square outer overhang). Callers
/// chain `.flex_grow(...)`, `.track_focus(...)`, `.tab_stop(...)`, etc.
pub(crate) fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    variant: ButtonVariant,
    p: &Palette,
    height: f32,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let (bg, hover_bg, fg, hover_fg, border, hover_border, weight) =
        button_colors(variant, p, enabled);
    let focus_c = p.focus;
    let is_quiet = matches!(variant, ButtonVariant::Quiet);
    let needs_border = matches!(variant, ButtonVariant::Quiet | ButtonVariant::DangerOutline);
    let active_quiet_bg = p.hover;
    let mut btn = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_string())
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(height))
        .px(px(10.))
        .rounded(px(9.))
        .when(needs_border, |d| d.border_1().border_color(border))
        .bg(bg)
        .text_size(px(TEXT_SM))
        .font_family(FONT_UI)
        .font_weight(weight)
        .text_color(fg)
        .flex_shrink_0()
        .min_w(px(0.))
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    let s = s.bg(hover_bg).text_color(hover_fg);
                    if needs_border {
                        s.border_color(hover_border)
                    } else {
                        s
                    }
                })
                .active(move |s| {
                    if is_quiet {
                        s.bg(active_quiet_bg)
                    } else {
                        s.opacity(0.84)
                    }
                })
                .focus_visible(move |s| s.shadow(focus_ring(focus_c)))
                .on_click(on_click)
        })
        .when(!enabled, |d| d.opacity(0.55).cursor_default());
    if let Some(icon) = icon {
        btn = btn.child(widgets::icon_el(icon, 14., fg));
    }
    btn.child(div().whitespace_nowrap().child(label))
}

/// Square icon-only button (close X, etc.). Callers add focus tracking and
/// disabled semantics.
pub(crate) fn icon_only_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    p: &Palette,
    size: f32,
    icon_size: f32,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let fg = if enabled {
        p.text3
    } else {
        p.text3.opacity(0.45)
    };
    let hover_bg = p.hover;
    let hover_fg = p.text;
    let focus_c = p.focus;
    let p_tip = *p;
    let tip = label.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_string())
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(7.))
        .text_color(fg)
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(|s| s.opacity(0.75))
                .focus_visible(move |s| s.shadow(focus_ring(focus_c)))
                .on_click(on_click)
        })
        .when(!enabled, |d| d.opacity(0.55).cursor_default())
        .child(widgets::icon_el(icon, icon_size, fg))
}

// ---------------------------------------------------------------------------
// Shared small blocks
// ---------------------------------------------------------------------------

fn label_text(text: impl Into<SharedString>, p: &Palette, _compact: bool) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id("insp-top-label")
        .role(Role::Label)
        .aria_label(text.clone())
        .aria_value(text.clone())
        .flex_1()
        .min_w(px(0.))
        .text_size(px(TEXT_BASE))
        .line_height(px(18.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text2)
        .child(text)
}

fn heading(created_at: i64, p: &Palette, compact: bool) -> Stateful<Div> {
    let time = hhmm(created_at);
    let date = date_weekday(created_at);
    div()
        .id("insp-heading")
        .role(Role::Heading)
        .aria_level(3)
        .aria_label(format!("{time}，{date}"))
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .mb(px(if compact { 6. } else { 10. }))
        .child(
            div()
                .font_family(FONT_NUM)
                .font_features(tabular_features())
                .text_size(px(TEXT_XL))
                .line_height(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .whitespace_nowrap()
                .child(time),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(TEXT_SM))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(date),
        )
}

fn top_row(
    label: impl Into<SharedString>,
    p: &Palette,
    compact: bool,
    right: Option<AnyElement>,
) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_h(px(if compact { 28. } else { 30. }))
        .mb(px(if compact { 2. } else { 7. }))
        .w_full()
        .child(label_text(label, p, compact));
    if let Some(right) = right {
        row = row.child(right);
    }
    row
}


// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn render(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    match app.model.state.inspector.clone() {
        Inspector::Detail => detail::render_detail(app, window, cx, p, compact_w, compact_h),
        Inspector::Confirm(cs) => confirm::render_confirm(app, window, cx, p, compact_w, compact_h, &cs),
        Inspector::Success(s) => success::render_success(app, window, cx, p, compact_w, compact_h, &s),
        Inspector::Error(e) => error::render_error(app, window, cx, p, compact_w, compact_h, &e),
    }
}
