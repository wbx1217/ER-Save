//! Right-hand inspector: snapshot detail (active / restore point / deleted /
//! rebuild), the restore confirmation, success and error pages, and the
//! inline note editor.
//!
//! `mod.rs` already gives us a padded scroll container; the returned element
//! is width-adaptive and only adds its own internal blocks. Confirm / Success
//! / Error pages use a minimum height equal to the inspector's inner height so
//! their body sits vertically centred (matching the design) while still
//! scrolling if a long error message overflows.

use crate::app::GraceApp;
use crate::ui::focus_ring;
use crate::ui::widgets::{self, ButtonVariant};
use chrono::{Datelike, Local, TimeZone, Weekday};
use gracevault_app::theme::{FONT_NUM, FONT_UI, Palette};
use gracevault_app::model::{
    category_label, display_title, format_playtime, format_signed_i64, format_signed_playtime,
    format_timestamp, Busy, ConfirmState, ErrorKind, ErrorState, Inspector, RestoreDelta,
    SnapshotRecord, SuccessState, NOTE_MAX_CHARS,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// `--media-control-bg` from the review-5 CSS (not part of `theme::Palette`).
const MEDIA_CONTROL_BG: u32 = 0x0000007A;
const OVERLAY_FG: u32 = 0xFFFFFF;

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

/// Local `M月D日 · 周X` (design format; not `YYYY年M月D日`).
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

fn size_text(record: &SnapshotRecord) -> String {
    if record.raw_size > 0 {
        format_bytes(record.raw_size)
    } else if record.stored_size > 0 {
        format_bytes(record.stored_size)
    } else {
        String::new()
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
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(12.))
        .font_family(FONT_UI)
        .font_weight(weight)
        .text_color(fg)
        .flex_shrink_0()
        .min_w(px(0.))
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    s.bg(hover_bg)
                        .border_color(hover_border)
                        .text_color(hover_fg)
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

fn label_text(text: impl Into<SharedString>, p: &Palette, compact: bool) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id("insp-top-label")
        .role(Role::Label)
        .aria_label(text.clone())
        .aria_value(text.clone())
        .flex_1()
        .min_w(px(0.))
        .text_size(px(if compact { 12.5 } else { 13. }))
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
        .items_end()
        .justify_between()
        .gap(px(12.))
        .w_full()
        .mb(px(if compact { 6. } else { 12. }))
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(if compact { 28. } else { 32. }))
                .line_height(px(if compact { 31. } else { 35. }))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .whitespace_nowrap()
                .child(time),
        )
        .child(
            div()
                .text_size(px(if compact { 13.5 } else { 14. }))
                .line_height(px(19.6))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text2)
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
// Detail
// ---------------------------------------------------------------------------

fn preview_block(
    app: &mut GraceApp,
    record: &SnapshotRecord,
    p: &Palette,
    compact: bool,
    cx: &mut Context<GraceApp>,
) -> AnyElement {
    let id = record.id;
    let title = display_title(record).to_string();
    let height = if compact { 156.4 } else { 165.4 };
    let radius = if compact { 9. } else { 10. };
    let mb = if compact { 8. } else { 12. };
    // The design deliberately shows no preview for restore points or deleted
    // rows (their thumbnail is not offered as a preview target).
    let preview_allowed = !app.model.is_deleted(id) && !app.model.is_restore_point(id);
    let has_image = preview_allowed && app.ensure_thumb(id) && app.image(id).is_some();
    if has_image {
        let image = app.image(id).expect("image checked above");
        let expand = div()
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(14.))
            .bg(rgba(MEDIA_CONTROL_BG))
            .child(widgets::icon_el(IconName::Expand, 13., rgb(OVERLAY_FG)));
        let p_tip = *p;
        div()
            .id("insp-preview")
            .role(Role::Button)
            .aria_label(format!("放大预览：{title}"))
            .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
            .tooltip(move |_, cx| widgets::tooltip_view("点击放大预览", &p_tip, cx))
            .track_focus(&app.focus.preview_btn)
            .tab_stop(true)
            .relative()
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .mb(px(mb))
            .rounded(px(radius))
            .border_1()
            .border_color(p.line)
            .bg(p.thumb_bg)
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.border_color(p.line_strong))
            .focus(move |s| s.border_color(p.focus))
            .child(img(image).size_full().object_fit(ObjectFit::Cover))
            .child(expand)
            .on_click(cx.listener(move |this, _, window, cx| this.act_zoom(id, window, cx)))
            .into_any_element()
    } else {
        div()
            .id("insp-preview-empty")
            .role(Role::Image)
            .aria_label("此快照没有预览图")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .mb(px(mb))
            .rounded(px(radius))
            .border_1()
            .border_color(p.line)
            .bg(p.surface2)
            .child(div().opacity(0.7).child(widgets::icon_el(IconName::Image, 20., p.text3)))
            .child(
                div()
                    .text_size(px(10.5))
                    .line_height(px(16.))
                    .text_color(p.text3)
                    .child("此快照没有预览图"),
            )
            .into_any_element()
    }
}

fn who_row(record: &SnapshotRecord, p: &Palette, compact: bool) -> Option<Stateful<Div>> {
    let name = record
        .char_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let level = record.char_level;
    let playtime = record.playtime_secs;
    if name.is_none() && level.is_none() && playtime.is_none() {
        return None;
    }
    let initial = name
        .and_then(|n| n.chars().next())
        .map(|c| c.to_string())
        .unwrap_or_else(|| "?".to_string());
    let mut parts: Vec<String> = Vec::new();
    if let Some(lv) = level {
        parts.push(format!("Lv.{lv}"));
    }
    if let Some(secs) = playtime {
        parts.push(playtime_zh(secs));
    }
    let meta = if parts.is_empty() {
        name.unwrap_or("").to_string()
    } else {
        parts.join(" · ")
    };
    let mut aria = String::new();
    if let Some(n) = name {
        aria.push_str(&format!("角色 {n}"));
    }
    if let Some(lv) = level {
        if !aria.is_empty() {
            aria.push_str("，");
        }
        aria.push_str(&format!("Lv.{lv}"));
    }
    if let Some(secs) = playtime {
        if !aria.is_empty() {
            aria.push_str("，");
        }
        aria.push_str(&format!("游戏时长 {}", playtime_zh(secs)));
    }
    let avatar = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(if compact { 28. } else { 32. }))
        .rounded(px(if compact { 8. } else { 9. }))
        .bg(p.accent_soft)
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight(650.))
        .text_color(p.accent_ink)
        .child(initial);
    let mut row = div()
        .id("insp-who")
        .flex()
        .items_center()
        .gap(px(9.))
        .min_w(px(0.))
        .w_full()
        .mb(px(if compact { 2. } else { 8. }))
        .child(avatar);
    if !meta.is_empty() {
        row = row.child(
            div()
                .min_w(px(0.))
                .text_size(px(12.))
                .line_height(px(17.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text2)
                .child(meta),
        );
    }
    if !aria.is_empty() {
        row = row.role(Role::Group).aria_label(aria);
    }
    Some(row)
}

fn title_block(title: &str, p: &Palette, compact: bool) -> Stateful<Div> {
    div()
        .id("insp-title")
        .role(Role::Heading)
        .aria_level(3)
        .aria_label(title.to_string())
        .w_full()
        .mb(px(if compact { 4. } else { 8. }))
        .text_size(px(if compact { 16. } else { 17. }))
        .line_height(px(if compact { 22. } else { 23. }))
        .font_weight(FontWeight(650.))
        .text_color(p.text)
        .whitespace_normal()
        .line_clamp(2)
        .child(title.to_string())
}

fn note_line(note: &str, p: &Palette, compact: bool) -> Stateful<Div> {
    div()
        .id("insp-note")
        .role(Role::Group)
        .aria_label(format!("备注：{note}"))
        .flex()
        .items_start()
        .gap(px(6.))
        .w_full()
        .mb(px(if compact { 4. } else { 8. }))
        .px(px(9.))
        .py(px(if compact { 5. } else { 7. }))
        .rounded(px(8.))
        .bg(p.surface2)
        .child(
            div()
                .flex_shrink_0()
                .mt(px(2.))
                .child(widgets::icon_el(IconName::Pencil, 12., p.text3)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(if compact { 11.5 } else { 12. }))
                .line_height(px(if compact { 17.25 } else { 18. }))
                .text_color(p.text)
                .whitespace_normal()
                .child(note.to_string()),
        )
}

fn facts_block(
    record: &SnapshotRecord,
    is_rp: bool,
    is_deleted: bool,
    p: &Palette,
    compact: bool,
) -> Stateful<Div> {
    // Compact key/value grid. Rows hold one or two cells; short pairs share a
    // row so the rich B2 facts still fit the 1060/880 inspector without
    // turning the standard states into a scroll.
    let mut rows: Vec<Vec<(&'static str, String)>> = Vec::new();
    if is_deleted {
        rows.push(vec![("类型", category_label(&record.category).to_string())]);
    }
    let created = format_timestamp(record.created_at);
    if !created.is_empty() {
        rows.push(vec![("创建时间", created)]);
    }
    let name = record
        .char_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let level = record.char_level.map(|lv| format!("Lv.{lv}"));
    match (name, level) {
        (Some(n), Some(lv)) => rows.push(vec![("角色", n), ("等级", lv)]),
        (Some(n), None) => rows.push(vec![("角色", n)]),
        (None, Some(lv)) => rows.push(vec![("等级", lv)]),
        (None, None) => {}
    }
    let playtime = record.playtime_secs.map(format_playtime);
    let size = if record.raw_size > 0 || record.stored_size > 0 {
        Some(size_text(record))
    } else {
        None
    };
    match (playtime, size) {
        (Some(pt), Some(sz)) => rows.push(vec![("游戏时长", pt), ("大小", sz)]),
        (Some(pt), None) => rows.push(vec![("游戏时长", pt)]),
        (None, Some(sz)) => rows.push(vec![("大小", sz)]),
        (None, None) => {}
    }
    if let Some(loc) = record
        .location_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rows.push(vec![("地点", loc.to_string())]);
    }
    if is_deleted {
        let deleted_at = if record.deleted_at > 0 {
            record.deleted_at
        } else {
            record.created_at
        };
        let deleted = format_timestamp(deleted_at);
        let value = if deleted.is_empty() {
            "30 天后自动清理".to_string()
        } else {
            format!("30 天后自动清理 · 删除于 {deleted}")
        };
        rows.push(vec![("保留", value)]);
    } else if is_rp {
        rows.push(vec![("保留", "仅最近一次".to_string())]);
    }

    let row_h = if compact { 15. } else { 17. };
    let label_size = if compact { 10.5 } else { 11. };
    let value_size = if compact { 11. } else { 11.5 };
    let mut summary: Vec<String> = Vec::new();
    for row in &rows {
        for (key, value) in row {
            summary.push(format!("{key} {value}"));
        }
    }
    let mut col = div()
        .id("insp-facts")
        .role(Role::Group)
        .aria_label(summary.join("；"))
        .flex()
        .flex_col()
        .gap(px(if compact { 1. } else { 2. }))
        .w_full()
        .mb(px(if compact { 6. } else { 10. }));
    for row in rows {
        let two = row.len() == 2;
        let mut line = div().flex().items_start().gap(px(12.)).w_full();
        for (key, value) in row {
            let label_w = if two {
                if key.chars().count() >= 4 {
                    44.
                } else {
                    24.
                }
            } else {
                44.
            };
            line = line.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .w(px(label_w))
                            .flex_shrink_0()
                            .text_size(px(label_size))
                            .line_height(px(row_h))
                            .text_color(p.text3)
                            .whitespace_nowrap()
                            .child(key),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(value_size))
                            .line_height(px(row_h))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text2)
                            .whitespace_normal()
                            .child(value),
                    ),
            );
        }
        col = col.child(line);
    }
    col
}

fn note_form(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    busy: bool,
) -> AnyElement {
    let focused = app.note_input.read(cx).focus_handle(cx).is_focused(window);
    let len = app.note_input.read(cx).value().chars().count();
    let error = app.model.state.note_error.clone();
    let border = if focused { p.accent } else { p.line_strong };
    let height = if compact { 30. } else { 32. };
    let input_wrap = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w(px(0.))
        .h(px(height))
        .px(px(9.))
        .rounded(px(8.))
        .bg(p.field)
        .border_1()
        .border_color(border)
        .when(focused, |d| {
            d.shadow(vec![BoxShadow::new(px(0.), px(0.), p.focus_ring.into())
                .blur_radius(px(0.))
                .spread_radius(px(3.))])
        })
        .child(
            Input::new(&app.note_input)
                .appearance(false)
                .bordered(false)
                .aria_label("备注，最多 40 个字")
                .h(px(30.))
                .w_full(),
        );
    let save_enabled = !busy;
    let save = widgets::button(
        "note-save",
        "保存",
        None,
        ButtonVariant::Primary,
        p,
        height,
        save_enabled,
        cx.listener(|this, _, window, cx| this.act_note_save_with_window(window, cx)),
    )
    .focusable()
    .tab_stop(save_enabled)
    .a11y_disabled(!save_enabled);
    let cancel = widgets::button(
        "note-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        save_enabled,
        cx.listener(|this, _, window, cx| this.act_note_cancel(window, cx)),
    )
    .focusable()
    .tab_stop(save_enabled)
    .a11y_disabled(!save_enabled);
    let form = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .mb(px(if compact { 2. } else { 8. }))
        .child(input_wrap)
        .child(save)
        .child(cancel);
    let over = len > NOTE_MAX_CHARS;
    // The character counter is shown while there is an error or the draft is
    // over the 40-character limit; otherwise the editor keeps the design's
    // single compact row so the inspector stays scroll-free.
    let show_status_row = error.is_some() || over;
    let error_row = div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(8.))
        .w_full()
        .mb(px(if compact { 4. } else { 8. }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .when_some(error, |d, err| {
                    d.child(
                        div()
                            .id("note-error")
                            .role(Role::Alert)
                            .aria_label(err.clone())
                            .text_size(px(11.5))
                            .line_height(px(17.))
                            .text_color(p.danger)
                            .whitespace_normal()
                            .child(err),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .line_height(px(17.))
                .text_color(if over { p.danger } else { p.text3 })
                .child(format!("{len}/40")),
        );
    let mut col = div().flex().flex_col().w_full().child(form);
    if show_status_row {
        col = col.child(error_row);
    }
    col.into_any_element()
}

fn render_detail(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let compact = compact_h;
    let Some(record) = app.model.selected_record().cloned() else {
        let inner_h = panel_inner_h(window, compact_w, compact_h);
        return div()
            .id("inspector-empty")
            .role(Role::Group)
            .aria_label("快照详情")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .w_full()
            .min_h(px(inner_h))
            .px(px(24.))
            .py(px(24.))
            .text_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(40.))
                    .rounded(px(20.))
                    .bg(p.surface2)
                    .mb(px(5.))
                    .child(widgets::icon_el(IconName::Image, 20., p.text3)),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child("选择一个时刻"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(p.text3)
                    .child("查看画面、角色与还原选项。"),
            )
            .into_any_element();
    };

    let id = record.id;
    // B5: an export in flight is read-only but briefly locks the detail
    // actions too (export/restore/save are not mixed).
    let exporting = app.model.export_in_flight();
    let busy = app.model.is_busy() || exporting;
    let is_deleted = app.model.is_deleted(id);
    let is_rp = app.model.is_restore_point(id);
    let can_restore = app.model.can_restore(id);
    let can_edit_note = app.model.can_edit_note(id);
    let can_toggle_star = app.model.can_toggle_star(id);
    let rebuild = can_restore
        && app
            .model
            .state
            .active_profile
            .as_ref()
            .map(|pr| !pr.on_disk)
            .unwrap_or(false);
    let editing = app.model.state.note_editing == Some(id);
    let note = record.note.trim().to_string();
    let top_label = if is_deleted {
        "已删除的快照".to_string()
    } else if is_rp {
        "还原点".to_string()
    } else if record.title.trim().is_empty() {
        category_label(&record.category).to_string()
    } else {
        record.title.trim().to_string()
    };
    let dtitle = display_title(&record).to_string();
    let starred = record.starred;

    let mut root = div()
        .id("inspector-detail")
        .role(Role::Group)
        .aria_label("快照详情")
        .flex()
        .flex_col()
        .w_full();

    // --- top row: type label + star (active snapshots only) -----------------
    let mut top = top_row(top_label.clone(), p, compact, None);
    if can_toggle_star {
        let star_label = if starred {
            "取消收藏这个时刻"
        } else {
            "收藏这个时刻"
        };
        let star_hint = if starred { "取消收藏" } else { "收藏" };
        let fg = if starred { p.gold } else { p.text3 };
        let star_enabled = !busy;
        let p_tip = *p;
        let star = div()
            .id("insp-star")
            .role(Role::Button)
            .aria_label(star_label)
            .aria_toggled(if starred {
                Toggled::True
            } else {
                Toggled::False
            })
            .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
            .tooltip(move |_, cx| widgets::tooltip_view(star_hint, &p_tip, cx))
            .flex()
            .items_center()
            .justify_center()
            .size(px(30.))
            .rounded(px(7.))
            .when(star_enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(p.hover).text_color(p.text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_star(id, window, cx)
                    }))
            })
            .when(!star_enabled, |d| d.opacity(0.55))
            .focusable()
            .tab_stop(star_enabled)
            .child(widgets::icon_el(
                if starred {
                    IconName::StarFill
                } else {
                    IconName::Star
                },
                18.,
                fg,
            ))
            .a11y_disabled(!star_enabled);
        top = top.child(star);
    }
    root = root.child(top);

    // --- time + date ---------------------------------------------------------
    root = root.child(heading(record.created_at, p, compact));

    // --- preview -------------------------------------------------------------
    root = root.child(preview_block(app, &record, p, compact, cx));

    // --- character summary ---------------------------------------------------
    if let Some(who) = who_row(&record, p, compact) {
        root = root.child(who);
    }

    // --- title (restore point / deleted only) or note line -------------------
    if !editing {
        if !note.is_empty() {
            root = root.child(note_line(&note, p, compact));
        } else if !dtitle.trim().is_empty() && dtitle != top_label {
            root = root.child(title_block(&dtitle, p, compact));
        }
    }

    // --- facts ---------------------------------------------------------------
    root = root.child(facts_block(&record, is_rp, is_deleted, p, compact));

    // --- rebuild explanation -------------------------------------------------
    if rebuild && !is_deleted {
        root = root.child(
            div()
                .id("insp-rebuild-notice")
                .role(Role::Label)
                .aria_label("当前存档不存在，将用这份快照重建。")
                .aria_value("当前存档不存在，将用这份快照重建。")
                .flex()
                .items_start()
                .gap(px(5.))
                .w_full()
                .mb(px(if compact { 4. } else { 8. }))
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::Info, 13., p.gold)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(if compact { 11. } else { 11.5 }))
                        .line_height(px(if compact { 17. } else { 17.8 }))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.gold)
                        .whitespace_normal()
                        .child("当前存档不存在，将用这份快照重建。"),
                ),
        );
    }

    // --- note form (editing) or the single B2 "改备注" action ----------------
    if editing {
        root = root.child(note_form(app, window, cx, p, compact, busy));
    } else if can_edit_note && !is_deleted {
        let rename = action_button(
            "insp-rename",
            "改备注",
            Some(IconName::Pencil),
            ButtonVariant::Soft,
            p,
            if compact { 30. } else { 32. },
            !busy,
            cx.listener(move |this, _, window, cx| this.act_rename(id, window, cx)),
        )
        .w_full()
        .track_focus(&app.focus.rename_btn)
        .tab_stop(!busy)
        .a11y_disabled(busy);
        root = root.child(
            div()
                .flex()
                .w_full()
                .mb(px(if compact { 8. } else { 12. }))
                .child(rename),
        );
    }

    // --- rule ----------------------------------------------------------------
    root = root.child(widgets::rule(p).mb(px(if compact { 8. } else { 12. })));

    // --- restore / rescue / delete actions -----------------------------------
    let height = if compact { 32. } else { 36. };
    let mut actions = div().flex().items_center().gap(px(8.)).w_full();
    if is_deleted {
        let rescue = action_button(
            "insp-rescue",
            "恢复快照",
            Some(IconName::RotateCcw),
            ButtonVariant::Primary,
            p,
            height,
            !busy,
            cx.listener(move |this, _, window, cx| this.act_rescue(id, window, cx)),
        )
        .flex_grow(1.55)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        let purge = action_button(
            "insp-purge",
            "彻底删除",
            Some(IconName::Trash),
            ButtonVariant::DangerOutline,
            p,
            height,
            !busy,
            cx.listener(move |this, _, window, cx| {
                this.act_purge_open(id, window, cx)
            }),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.purge_btn)
        .tab_stop(!busy)
        .a11y_disabled(busy);
        actions = actions.child(rescue).child(purge);
    } else if can_restore {
        let main_label = if rebuild {
            "重建存档…"
        } else if is_rp {
            "还原到这个还原点…"
        } else {
            "还原到此快照…"
        };
        let delete_label = if is_rp { "删除还原点" } else { "删除快照" };
        let main = action_button(
            "insp-restore",
            main_label,
            Some(IconName::RotateCcw),
            ButtonVariant::Primary,
            p,
            height,
            !busy,
            cx.listener(move |this, _, window, cx| {
                this.act_restore_open(id, window, cx)
            }),
        )
        .flex_grow(1.55)
        .flex_basis(px(0.))
        .track_focus(&app.focus.restore_btn)
        .tab_stop(!busy)
        .a11y_disabled(busy);
        let delete = action_button(
            "insp-delete",
            delete_label,
            Some(IconName::Trash),
            ButtonVariant::DangerOutline,
            p,
            height,
            !busy,
            cx.listener(move |this, _, window, cx| this.act_delete(id, window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        actions = actions.child(main).child(delete);
    }
    root = root.child(actions);

    // --- B5: journal (角色与装备) + export (US-55/56), non-deleted only ------
    let secondary_h = if compact { 30. } else { 32. };
    if !is_deleted {
        let journal = action_button(
            "insp-journal",
            "角色与装备",
            Some(IconName::BookOpen),
            ButtonVariant::Soft,
            p,
            secondary_h,
            !busy,
            cx.listener(|this, _, window, cx| {
                this.act_open_journal_from_detail(window, cx)
            }),
        )
        .flex_grow(1.15)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        let export = action_button(
            "insp-export",
            "导出",
            Some(IconName::FolderOpen),
            ButtonVariant::Soft,
            p,
            secondary_h,
            !busy,
            cx.listener(|this, _, window, cx| this.act_export_selected(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        root = root.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .mt(px(if compact { 6. } else { 8. }))
                .child(journal)
                .child(export),
        );
    }
    if let Some(job) = app.model.state.export_busy.clone() {
        let text = format!("正在导出到 {}…", job.target_path.display());
        root = root.child(
            div()
                .id("insp-export-busy")
                .role(Role::Status)
                .aria_label(text.clone())
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .mt(px(if compact { 6. } else { 8. }))
                .text_size(px(11.))
                .line_height(px(16.5))
                .text_color(p.text3)
                .whitespace_normal()
                .child(text),
        );
    }

    root.into_any_element()
}

// ---------------------------------------------------------------------------
// Confirm
// ---------------------------------------------------------------------------

fn compare_row(
    label: &'static str,
    top: &str,
    location: Option<&str>,
    target: bool,
    p: &Palette,
    compact: bool,
) -> Div {
    let key_color = if target { p.accent_ink } else { p.text3 };
    let value_color = if target { p.text } else { p.text2 };
    let key_weight = if target {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    let value_weight = if target {
        FontWeight::MEDIUM
    } else {
        FontWeight::NORMAL
    };
    let mut value = div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .flex_1()
        .min_w(px(0.))
        .text_size(px(if compact { 11. } else { 11.5 }))
        .line_height(px(if compact { 16. } else { 16.7 }))
        .font_weight(value_weight)
        .text_color(value_color)
        .child(div().min_w(px(0.)).whitespace_normal().child(top.to_string()));
    if let Some(loc) = location {
        value = value.child(div().min_w(px(0.)).whitespace_normal().child(loc.to_string()));
    }
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .w(px(50.))
                .flex_shrink_0()
                .pt(px(1.))
                .text_size(px(10.5))
                .line_height(px(if compact { 16. } else { 16.3 }))
                .font_weight(key_weight)
                .text_color(key_color)
                .whitespace_nowrap()
                .child(label),
        )
        .child(value)
}

fn compare_loading_row(p: &Palette, compact: bool) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .w(px(50.))
                .flex_shrink_0()
                .pt(px(1.))
                .text_size(px(10.5))
                .line_height(px(if compact { 16. } else { 16.3 }))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text3)
                .whitespace_nowrap()
                .child("当前存档"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .flex_1()
                .min_w(px(0.))
                .text_size(px(if compact { 11. } else { 11.5 }))
                .line_height(px(if compact { 16. } else { 16.7 }))
                .text_color(p.text3)
                .child(widgets::icon_el(IconName::LoaderCircle, 12., p.text3))
                .child("正在读取当前存档…"),
        )
}

#[derive(Clone, Copy)]
enum DeltaPillTone {
    Negative,
    Positive,
    Neutral,
    Highlight,
}

fn delta_tone_for_progress(delta: i64) -> DeltaPillTone {
    if delta < 0 {
        DeltaPillTone::Negative
    } else if delta > 0 {
        DeltaPillTone::Positive
    } else {
        DeltaPillTone::Neutral
    }
}

fn delta_pill(
    label: &'static str,
    value: String,
    tone: DeltaPillTone,
    on_warning_card: bool,
    p: &Palette,
    compact: bool,
) -> Div {
    let (bg, border, value_color) = match tone {
        DeltaPillTone::Negative => (p.danger_soft, p.danger_border, p.danger),
        DeltaPillTone::Positive => (p.success_soft, p.success_border, p.success),
        DeltaPillTone::Neutral => (p.surface, p.line, p.text2),
        DeltaPillTone::Highlight => (
            if on_warning_card {
                p.surface
            } else {
                p.gold_soft
            },
            p.gold_border,
            p.gold,
        ),
    };
    let font_size = if compact { 10.5 } else { 11. };
    let line_h = if compact { 15. } else { 16. };
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .py(px(if compact { 2.5 } else { 3. }))
        .rounded(px(6.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(
            div()
                .text_size(px(font_size))
                .line_height(px(line_h))
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(font_size))
                .line_height(px(line_h))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .whitespace_nowrap()
                .child(value),
        )
}

/// Structured progress delta summary card (`target - current`) shown on the
/// restore confirmation page. Returns `None` when neither side yielded any
/// comparable metric so unparseable saves never display misleading zero deltas.
fn restore_delta_block(delta: &RestoreDelta, p: &Palette, compact: bool) -> Option<Stateful<Div>> {
    let has_any_metric = delta.level_delta.is_some()
        || delta.playtime_delta_secs.is_some()
        || delta.runes_delta.is_some()
        || delta.death_delta.is_some()
        || delta.location_changed;
    if !has_any_metric {
        return None;
    }

    let all_unchanged = delta.level_delta.unwrap_or(0) == 0
        && delta.playtime_delta_secs.unwrap_or(0) == 0
        && delta.runes_delta.unwrap_or(0) == 0
        && delta.death_delta.unwrap_or(0) == 0
        && !delta.location_changed;

    let is_regression = delta.is_regression;
    let card_bg = if is_regression { p.gold_soft } else { p.surface2 };
    let card_border = if is_regression { p.gold_border } else { p.line };

    let mut summary_parts: Vec<String> = Vec::new();
    if is_regression {
        summary_parts.push("注意：将回退部分进度".to_string());
    }

    let mut pills = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(5.))
        .w_full();

    if all_unchanged {
        summary_parts.push("角色进度基本一致".to_string());
        pills = pills.child(
            div()
                .px(px(8.))
                .py(px(if compact { 2.5 } else { 3. }))
                .rounded(px(6.))
                .bg(p.surface)
                .border_1()
                .border_color(p.line)
                .text_size(px(if compact { 10.5 } else { 11. }))
                .line_height(px(if compact { 15. } else { 16. }))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text2)
                .child("角色进度基本一致"),
        );
    } else {
        if let Some(d) = delta.level_delta {
            let text = format_signed_i64(d);
            summary_parts.push(format!("等级 {text}"));
            pills = pills.child(delta_pill(
                "等级",
                text,
                delta_tone_for_progress(d),
                is_regression,
                p,
                compact,
            ));
        }
        if let Some(d) = delta.playtime_delta_secs {
            let text = format_signed_playtime(d);
            summary_parts.push(format!("时长 {text}"));
            pills = pills.child(delta_pill(
                "时长",
                text,
                delta_tone_for_progress(d),
                is_regression,
                p,
                compact,
            ));
        }
        if let Some(d) = delta.runes_delta {
            let text = format_signed_i64(d);
            summary_parts.push(format!("卢恩 {text}"));
            pills = pills.child(delta_pill(
                "卢恩",
                text,
                delta_tone_for_progress(d),
                is_regression,
                p,
                compact,
            ));
        }
        if let Some(d) = delta.death_delta {
            let text = format_signed_i64(d);
            summary_parts.push(format!("死亡 {text}"));
            pills = pills.child(delta_pill(
                "死亡",
                text,
                DeltaPillTone::Neutral,
                is_regression,
                p,
                compact,
            ));
        }
        if delta.location_changed {
            summary_parts.push("地点 已变化".to_string());
            pills = pills.child(delta_pill(
                "地点",
                "已变化".to_string(),
                DeltaPillTone::Highlight,
                is_regression,
                p,
                compact,
            ));
        }
    }

    let header: Div = if is_regression {
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .w_full()
            .child(widgets::icon_el(IconName::TriangleAlert, 13., p.gold))
            .child(
                div()
                    .text_size(px(if compact { 11. } else { 11.5 }))
                    .line_height(px(if compact { 16. } else { 17. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.gold)
                    .child("注意：将回退部分进度"),
            )
    } else {
        div()
            .w_full()
            .text_size(px(if compact { 10.5 } else { 11. }))
            .line_height(px(if compact { 15. } else { 16. }))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text2)
            .child("进度变化对比")
    };

    Some(
        div()
            .id("confirm-delta")
            .role(Role::Group)
            .aria_label(format!("进度变化对比：{}", summary_parts.join("，")))
            .flex()
            .flex_col()
            .gap(px(if compact { 5. } else { 7. }))
            .w_full()
            .mb(px(if compact { 8. } else { 10. }))
            .px(px(if compact { 10. } else { 11. }))
            .py(px(if compact { 7. } else { 9. }))
            .rounded(px(10.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .child(header)
            .child(pills),
    )
}

fn render_confirm(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
    cs: &ConfirmState,
) -> AnyElement {
    let compact = compact_h;
    let inner_h = panel_inner_h(window, compact_w, compact_h);
    let busy = cs.busy || app.model.is_busy();
    let missing_on_disk = app
        .model
        .state
        .active_profile
        .as_ref()
        .map(|pr| !pr.on_disk)
        .unwrap_or(false);
    let rebuild = cs.is_rebuild()
        || (cs.preview.is_none() && cs.preview_error.is_none() && missing_on_disk);
    let cancel_enabled = !cs.busy;
    let top_label = if rebuild { "确认重建" } else { "确认还原" };
    let close_label = if rebuild { "取消重建" } else { "取消还原" };
    let target = cs
        .preview
        .as_ref()
        .map(|pv| pv.target.clone())
        .or_else(|| app.model.record(cs.target_id).cloned());

    let close = icon_only_button(
        "confirm-close",
        IconName::X,
        close_label,
        p,
        30.,
        14.,
        cancel_enabled,
        cx.listener(|this, _, window, cx| this.act_cancel_confirm(window, cx)),
    )
    // The close X and the footer 取消 button are two separate nodes; only the
    // footer button owns the `cancel` focus handle (app.rs focuses it when the
    // confirm opens). The X gets its own auto handle so it stays tabbable.
    .focusable()
    .tab_stop(cancel_enabled)
    .a11y_disabled(!cancel_enabled);

    let top = top_row(top_label, p, compact, Some(close.into_any_element()));

    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .justify_center()
        .w_full()
        .min_w(px(0.));

    // Target time + date (from the preview when available, else the row).
    if let Some(t) = target.as_ref() {
        body = body.child(heading(t.created_at, p, compact));
    }

    let height = if compact { 32. } else { 36. };

    if let Some(err) = cs.preview_error.as_ref() {
        // Preview request failed: explain, offer 取消 / 重试, never fake data.
        body = body.child(
            div()
                .flex()
                .items_start()
                .gap(px(9.))
                .w_full()
                .mb(px(if compact { 10. } else { 12. }))
                .px(px(11.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(p.danger_soft)
                .border_1()
                .border_color(p.danger_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(1.))
                        .child(widgets::icon_el(IconName::CircleAlert, 16., p.danger)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(19.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.danger)
                                .child("无法读取还原预览"),
                        )
                        .child(
                            div()
                                .id("preview-error-msg")
                                .role(Role::Alert)
                                .aria_label(err.clone())
                                .text_size(px(11.5))
                                .line_height(px(17.5))
                                .text_color(p.text2)
                                .whitespace_normal()
                                .child(err.clone()),
                        ),
                ),
        );
        let retry_enabled = !busy && !cs.loading;
        let cancel = action_button(
            "confirm-cancel",
            "取消",
            None,
            ButtonVariant::Quiet,
            p,
            height,
            cancel_enabled,
            cx.listener(|this, _, window, cx| this.act_cancel_confirm(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.cancel)
        .tab_stop(cancel_enabled)
        .a11y_disabled(!cancel_enabled);
        let retry = action_button(
            "confirm-retry",
            "重试",
            Some(IconName::RotateCcw),
            ButtonVariant::Primary,
            p,
            height,
            retry_enabled,
            cx.listener(|this, _, window, cx| this.act_retry_preview(window, cx)),
        )
        .flex_grow(1.25)
        .flex_basis(px(0.))
        .track_focus(&app.focus.confirm_ok)
        .tab_stop(retry_enabled)
        .a11y_disabled(!retry_enabled);
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(cancel)
                .child(retry),
        );
    } else {
        // Target identification: type + record title, and the note if any.
        if let Some(t) = target.as_ref() {
            let summary = target_summary(t);
            body = body.child(
                div()
                    .id("confirm-target")
                    .role(Role::Label)
                    .aria_label(summary.clone())
                    .aria_value(summary.clone())
                    .w_full()
                    .mb(px(if compact { 5. } else { 6. }))
                    .text_size(px(if compact { 12. } else { 12.5 }))
                    .line_height(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .whitespace_normal()
                    .child(summary),
            );
            let note = t.note.trim();
            if !note.is_empty() {
                body = body.child(
                    div()
                        .id("confirm-target-note")
                        .role(Role::Label)
                        .aria_label(format!("备注：{note}"))
                        .aria_value(format!("备注：{note}"))
                        .flex()
                        .items_start()
                        .gap(px(5.))
                        .w_full()
                        .mb(px(if compact { 5. } else { 6. }))
                        .child(
                            div()
                                .flex_shrink_0()
                                .mt(px(2.))
                                .child(widgets::icon_el(IconName::Pencil, 11., p.text3)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(11.5))
                                .line_height(px(17.))
                                .text_color(p.text2)
                                .whitespace_normal()
                                .child(format!("备注：{note}")),
                        ),
                );
            }
        }

        // Lead line (design wording; rebuild uses the US-33 wording).
        let lead = if rebuild {
            "当前存档不存在，将用这份快照重建。"
        } else if cs.target_is_restore_point() {
            "将用这份还原点覆盖当前存档。"
        } else {
            "将用这份快照覆盖当前存档。"
        };
        body = body.child(
            div()
                .id("confirm-lead")
                .role(Role::Label)
                .aria_label(lead)
                .aria_value(lead)
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .text_size(px(if compact { 13.5 } else { 14. }))
                .line_height(px(if compact { 21. } else { 21.7 }))
                .font_weight(FontWeight(550.))
                .text_color(p.text)
                .whitespace_normal()
                .child(lead),
        );

        // Comparison block.
        let preview = cs.preview.as_ref();
        let (target_top, target_loc) = target
            .as_ref()
            .map(|t| compare_values(t.char_level, t.playtime_secs, t.location_name.as_deref()))
            .unwrap_or_else(|| ("—".to_string(), None));
        let target_desc = match target_loc.as_deref() {
            Some(loc) => format!("{target_top} / {loc}"),
            None => target_top.clone(),
        };
        let mut compare = div()
            .id("confirm-compare")
            .flex()
            .flex_col()
            .gap(px(if compact { 6. } else { 8. }))
            .w_full()
            .mb(px(if compact { 8. } else { 10. }))
            .px(px(if compact { 10. } else { 11. }))
            .py(px(if compact { 8. } else { 10. }))
            .rounded(px(10.))
            .bg(p.surface2)
            .border_1()
            .border_color(p.line);
        if rebuild {
            compare = compare.child(compare_row(
                "将重建为",
                &target_top,
                target_loc.as_deref(),
                true,
                p,
                compact,
            ));
        } else {
            let mut current_desc: Option<String> = None;
            if cs.loading || (preview.is_none() && cs.preview_error.is_none()) {
                compare = compare.child(compare_loading_row(p, compact));
            } else if let Some(pv) = preview {
                if let Some(cur) = pv.current.as_ref() {
                    let (cur_top, cur_loc) = compare_values(
                        cur.char_level,
                        cur.playtime_secs,
                        cur.location_name.as_deref(),
                    );
                    current_desc = Some(match cur_loc.as_deref() {
                        Some(loc) => format!("{cur_top} / {loc}"),
                        None => cur_top.clone(),
                    });
                    compare = compare.child(compare_row(
                        "当前存档",
                        &cur_top,
                        cur_loc.as_deref(),
                        false,
                        p,
                        compact,
                    ));
                }
                // current == None: only the target row is shown (no fake data).
            }
            compare = compare.child(compare_row(
                "将还原为",
                &target_top,
                target_loc.as_deref(),
                true,
                p,
                compact,
            ));
            let compare_aria = match current_desc {
                Some(cur) => format!("还原前后对比：当前存档 {cur}；将还原为 {target_desc}"),
                None => format!("还原前后对比：将还原为 {target_desc}"),
            };
            compare = compare.role(Role::Group).aria_label(compare_aria);
        }
        if rebuild {
            compare = compare
                .role(Role::Group)
                .aria_label(format!("重建目标：{target_desc}"));
        }
        body = body.child(compare);

        // B7-5: Structured progress delta highlights (skipped in rebuild mode
        // or when the live save could not be read / parsed).
        if !rebuild
            && preview.is_some_and(|pv| !pv.is_rebuild)
            && let Some(delta) = cs.delta()
            && let Some(delta_card) = restore_delta_block(delta, p, compact)
        {
            body = body.child(delta_card);
        }

        // Degraded current-save comparison (US-28): only the target row above
        // is real; say what will happen and keep the confirm button available.
        if let Some(pv) = preview {
            if !pv.is_rebuild && pv.current.is_none() {
                if let Some(cur_err) = pv.current_error.as_deref() {
                    let mut note_col = div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(17.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.danger)
                                .whitespace_normal()
                                .child("当前存档读取失败，还原时会重新尝试保护；失败会中止"),
                        );
                    if !cur_err.trim().is_empty() {
                        note_col = note_col.child(
                            div()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(p.text3)
                                .whitespace_normal()
                                .child(format!("（{}）", cur_err.trim())),
                        );
                    }
                    body = body.child(
                        div()
                            .id("confirm-current-error")
                            .role(Role::Alert)
                            .aria_label(format!(
                                "当前存档读取失败，还原时会重新尝试保护；失败会中止。{}",
                                cur_err.trim()
                            ))
                            .flex()
                            .items_start()
                            .gap(px(5.))
                            .w_full()
                            .mb(px(if compact { 6. } else { 8. }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt(px(2.))
                                    .child(widgets::icon_el(IconName::CircleAlert, 13., p.danger)),
                            )
                            .child(note_col),
                    );
                }
            }
        }

        // Light reminder (one gold line, never blocking).
        let hint_text = "还原前请退回游戏标题界面。";
        body = body.child(
            div()
                .id("confirm-hint")
                .role(Role::Label)
                .aria_label(hint_text)
                .aria_value(hint_text)
                .flex()
                .items_start()
                .gap(px(5.))
                .w_full()
                .mb(px(if compact { 5. } else { 6. }))
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.5))
                        .child(widgets::icon_el(IconName::Info, 13., p.gold)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(if compact { 11. } else { 11.5 }))
                        .line_height(px(if compact { 17. } else { 17.8 }))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.gold)
                        .whitespace_normal()
                        .child(hint_text),
                ),
        );

        // Accurate recycle-bin explanation.
        let note_text = if rebuild {
            "当前存档不存在，将用这份快照重建；不会新建还原点。"
        } else {
            "还原前会把当前状态存成新的还原点；原还原点（如有）移入已删除，保留 30 天。"
        };
        body = body.child(
            div()
                .id("confirm-note")
                .role(Role::Label)
                .aria_label(note_text)
                .aria_value(note_text)
                .w_full()
                .mb(px(if compact { 10. } else { 14. }))
                .text_size(px(if compact { 10.5 } else { 11. }))
                .line_height(px(if compact { 16.3 } else { 17. }))
                .text_color(p.text3)
                .whitespace_normal()
                .child(note_text),
        );

        // Actions: 取消 (default focus) + primary.
        let primary_enabled = cs.can_confirm() && !app.model.is_busy() && !cs.busy;
        let primary_label: &'static str = if cs.busy {
            if rebuild {
                "正在重建…"
            } else {
                "正在还原…"
            }
        } else if rebuild {
            "重建存档"
        } else {
            "确认还原"
        };
        let primary_variant = if rebuild {
            ButtonVariant::Primary
        } else {
            ButtonVariant::DangerFill
        };
        let cancel = action_button(
            "confirm-cancel",
            "取消",
            None,
            ButtonVariant::Quiet,
            p,
            height,
            cancel_enabled,
            cx.listener(|this, _, window, cx| this.act_cancel_confirm(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.cancel)
        .tab_stop(cancel_enabled)
        .a11y_disabled(!cancel_enabled);
        let primary = action_button(
            "confirm-ok",
            primary_label,
            Some(IconName::RotateCcw),
            primary_variant,
            p,
            height,
            primary_enabled,
            cx.listener(|this, _, window, cx| this.act_confirm_restore(window, cx)),
        )
        .flex_grow(if rebuild { 1. } else { 1.25 })
        .flex_basis(px(0.))
        .track_focus(&app.focus.confirm_ok)
        .tab_stop(primary_enabled)
        .a11y_disabled(!primary_enabled);
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(cancel)
                .child(primary),
        );
    }

    div()
        .id("inspector-confirm")
        .role(Role::Group)
        .aria_label(top_label)
        .flex()
        .flex_col()
        .w_full()
        .min_h(px(inner_h))
        .child(top)
        .child(body)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Success
// ---------------------------------------------------------------------------

fn render_success(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
    s: &SuccessState,
) -> AnyElement {
    let compact = compact_h;
    let inner_h = panel_inner_h(window, compact_w, compact_h);
    let busy = app.model.is_busy();
    let undoing = matches!(app.model.state.busy, Busy::UndoingRestore);
    let time = hhmm(s.target_created_at);
    let date = date_weekday(s.target_created_at);
    let kind = category_label(&s.target_category);
    let top_label = if s.rebuilt { "重建完成" } else { "还原完成" };
    let title = if s.rebuilt {
        format!("已重建到 {time}")
    } else {
        format!("已回到 {time}")
    };
    let sub = format!("{date} · {kind}");
    let undo_possible = !s.rebuilt && s.can_undo_restore();
    let view_rp = s.view_rp_id();
    let has_note_row = if s.rebuilt {
        s.existing_rp_id.is_some()
    } else {
        s.new_restore_point_id.is_some()
    };

    let top = top_row(top_label, p, compact, None);

    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .justify_center()
        .w_full()
        .min_w(px(0.));

    // Result head: check circle + title (programmatically focused) + sub.
    let check = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(if compact { 32. } else { 36. }))
        .rounded(px(if compact { 16. } else { 18. }))
        .bg(p.success_soft)
        .border_1()
        .border_color(p.success_border)
        .child(widgets::icon_el(IconName::Check, 18., p.success));
    let title_el = div()
        .id("result-title")
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(title.clone())
        .track_focus(&app.focus.result_title)
        .tab_stop(false)
        .text_size(px(if compact { 16. } else { 17. }))
        .line_height(px(if compact { 22. } else { 23. }))
        .font_weight(FontWeight(650.))
        .text_color(p.text)
        .whitespace_normal()
        .child(title.clone());
    let mut copy = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .child(title_el)
        .child(
            div()
                .id("result-sub")
                .role(Role::Label)
                .aria_label(sub.clone())
                .aria_value(sub.clone())
                .mt(px(3.))
                .text_size(px(if compact { 11.5 } else { 12. }))
                .line_height(px(if compact { 17. } else { 18. }))
                .text_color(p.text2)
                .whitespace_normal()
                .child(sub),
        );
    let target_title = s.target_title.trim();
    if !target_title.is_empty() && target_title != kind {
        copy = copy.child(
            div()
                .id("result-target-title")
                .role(Role::Label)
                .aria_label(target_title.to_string())
                .aria_value(target_title.to_string())
                .mt(px(1.))
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(p.text3)
                .whitespace_normal()
                .child(target_title.to_string()),
        );
    }
    body = body.child(
        div()
            .flex()
            .items_center()
            .gap(px(if compact { 10. } else { 12. }))
            .w_full()
            .mb(px(if compact { 10. } else { 12. }))
            .child(check)
            .child(copy),
    );

    body = body.child(widgets::rule(p).mb(px(if compact { 10. } else { 12. })));

    // Retained restore-point note (only when the corresponding RP exists).
    if has_note_row {
        let heading = if s.rebuilt {
            "现有还原点仍保留"
        } else {
            "还原点已保留"
        };
        let sub_line = if s.rebuilt {
            "现有还原点未被改变。"
        } else {
            "新还原点保存的是还原前状态。"
        };
        let demoted_line = if !s.rebuilt && (!s.demoted_ids.is_empty() || s.target_was_rp) {
            Some("原还原点（含刚还原的那份，如有）已移入已删除，保留 30 天。")
        } else {
            None
        };
        let mut note_summary = format!("{heading}。{sub_line}");
        if let Some(line) = demoted_line {
            note_summary.push_str(line);
        }
        let mut text_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text2)
                    .child(heading),
            );
        if s.rebuilt {
            text_col = text_col.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(16.5))
                    .text_color(p.text3)
                    .whitespace_normal()
                    .child(sub_line),
            );
        } else {
            text_col = text_col.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(16.5))
                    .text_color(p.text3)
                    .whitespace_normal()
                    .child(sub_line),
            );
            if let Some(line) = demoted_line {
                text_col = text_col.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.5))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child(line),
                );
            }
        }
        let mut note_row = div()
            .id("success-note")
            .role(Role::Group)
            .aria_label(note_summary)
            .flex()
            .items_start()
            .gap(px(7.))
            .w_full()
            .mb(px(if compact { 12. } else { 14. }))
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(2.))
                    .child(widgets::icon_el(IconName::Shield, 14., p.gold)),
            )
            .child(text_col);
        if view_rp.is_some() {
            let link_enabled = !busy;
            let link = div()
                .id("success-view-rp")
                .role(Role::Button)
                .aria_label("查看还原点")
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .px(px(5.))
                .py(px(3.))
                .rounded(px(6.))
                .text_size(px(12.))
                .line_height(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent_ink)
                .when(link_enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(p.accent_soft))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.act_success_view_rp(window, cx)
                        }))
                })
                .when(!link_enabled, |d| d.opacity(0.55))
                .track_focus(&app.focus.view_rp)
                .tab_stop(link_enabled)
                .child("查看还原点")
                .a11y_disabled(!link_enabled);
            note_row = note_row.child(link);
        }
        body = body.child(note_row);
    }

    // Non-fatal warnings stay on the success page.
    if !s.warnings.is_empty() {
        let mut wcol = div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.gold)
                    .child("已完成，但有警告"),
            );
        for warning in &s.warnings {
            wcol = wcol.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(16.5))
                    .text_color(p.text2)
                    .whitespace_normal()
                    .child(warning.clone()),
            );
        }
        body = body.child(
            div()
                .id("success-warnings")
                .role(Role::Alert)
                .aria_label(format!("已完成，但有警告：{}", s.warnings.join("；")))
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .mb(px(if compact { 10. } else { 12. }))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::TriangleAlert, 13., p.gold)),
                )
                .child(wcol),
        );
    }

    // Actions: 撤销还原 (non-rebuild, only when bound) + 完成.
    let height = if compact { 32. } else { 36. };
    let done_enabled = !busy;
    let done = action_button(
        "success-done",
        "完成",
        None,
        ButtonVariant::Primary,
        p,
        height,
        done_enabled,
        cx.listener(|this, _, window, cx| this.act_success_done(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .track_focus(&app.focus.done)
    .tab_stop(done_enabled)
    .a11y_disabled(!done_enabled);
    let mut actions = div().flex().items_center().gap(px(8.)).w_full();
    if undo_possible {
        let undo_enabled = !busy;
        let undo_label = if undoing {
            "正在撤销还原…"
        } else {
            "撤销还原"
        };
        let undo = action_button(
            "success-undo",
            undo_label,
            Some(IconName::RotateCcw),
            ButtonVariant::Quiet,
            p,
            height,
            undo_enabled,
            cx.listener(|this, _, window, cx| this.act_undo_restore(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.undo_restore)
        .tab_stop(undo_enabled)
        .a11y_disabled(!undo_enabled);
        actions = actions.child(undo).child(done);
    } else {
        actions = actions.child(done);
    }
    body = body.child(actions);

    div()
        .id("inspector-success")
        .role(Role::Group)
        .aria_label(top_label)
        .flex()
        .flex_col()
        .w_full()
        .min_h(px(inner_h))
        .child(top)
        .child(body)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

fn message_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                " ".to_string()
            } else {
                line.to_string()
            }
        })
        .collect()
}

fn render_error(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
    e: &ErrorState,
) -> AnyElement {
    let compact = compact_h;
    let inner_h = panel_inner_h(window, compact_w, compact_h);
    let busy = app.model.is_busy();
    let target_record = app.model.record(e.target_id).cloned();
    let undo_related = e.from_undo || e.is_undo_stale();
    let missing_on_disk = app
        .model
        .state
        .active_profile
        .as_ref()
        .map(|pr| !pr.on_disk)
        .unwrap_or(false);
    let rebuild = !undo_related
        && (e.message.contains("重建")
            || (missing_on_disk && target_record.is_some() && !e.is_undo_stale()));
    let heading_text = if undo_related {
        "无法撤销还原"
    } else if rebuild {
        "重建失败"
    } else {
        "还原失败"
    };

    let top = top_row(heading_text, p, compact, None);

    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .justify_center()
        .w_full()
        .min_w(px(0.));

    // Heading: alert circle + title (+ target context).
    let mut copy = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .child(
            div()
                .id("error-heading")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(heading_text)
                .track_focus(&app.focus.error_title)
                .text_size(px(if compact { 16. } else { 17. }))
                .line_height(px(if compact { 22. } else { 23. }))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .whitespace_normal()
                .child(heading_text),
        );
    if let Some(t) = target_record.as_ref() {
        let target_ctx = format!(
            "目标时刻 {} · {}",
            hhmm(t.created_at),
            date_weekday(t.created_at)
        );
        copy = copy.child(
            div()
                .id("error-target")
                .role(Role::Label)
                .aria_label(target_ctx.clone())
                .aria_value(target_ctx.clone())
                .mt(px(3.))
                .text_size(px(if compact { 11.5 } else { 12. }))
                .line_height(px(17.))
                .text_color(p.text2)
                .whitespace_normal()
                .child(target_ctx),
        );
    }
    body = body.child(
        div()
            .flex()
            .items_center()
            .gap(px(if compact { 10. } else { 12. }))
            .w_full()
            .mb(px(if compact { 10. } else { 12. }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .size(px(if compact { 32. } else { 36. }))
                    .rounded(px(if compact { 16. } else { 18. }))
                    .bg(p.danger_soft)
                    .border_1()
                    .border_color(p.danger_border)
                    .child(widgets::icon_el(IconName::CircleAlert, 18., p.danger)),
            )
            .child(copy),
    );

    // Service message verbatim, preserving line breaks.
    let msg_col = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .children(message_lines(&e.message).into_iter().map(|line| {
            div()
                .text_size(px(if compact { 11.5 } else { 12. }))
                .line_height(px(if compact { 17.3 } else { 18. }))
                .text_color(p.text2)
                .whitespace_normal()
                .child(line)
        }));
    body = body.child(
        div()
            .id("error-message")
            .role(Role::Alert)
            .aria_label(e.message.clone())
            .w_full()
            .mb(px(if compact { 8. } else { 10. }))
            .px(px(if compact { 10. } else { 11. }))
            .py(px(if compact { 8. } else { 10. }))
            .rounded(px(10.))
            .bg(p.surface2)
            .border_1()
            .border_color(p.line)
            .child(msg_col),
    );

    // Factual post-failure status block: only claims what the model knows.
    let mut facts: Vec<String> = Vec::new();
    let uncertain = e.is_uncertain();
    match e.target_written {
        Some(false) if e.new_rp_id.is_some() => {
            facts.push("目标存档未改动".to_string());
        }
        Some(false)
            if !uncertain
                && !e.is_undo_stale()
                && e.kind != Some(ErrorKind::NeedsReconfirm) =>
        {
            if e.demoted_ids.is_empty() {
                facts.push("目标存档未改动；回收站未发生变化。".to_string());
            } else {
                facts.push("目标存档未改动".to_string());
            }
        }
        Some(true) => facts.push("目标存档已写入".to_string()),
        _ => {}
    }
    if e.new_rp_id.is_some() {
        if e.target_written == Some(false) {
            facts.push("当前状态已保存为新的还原点，可在回收站找到".to_string());
        } else {
            facts.push("当前状态已保存为新的还原点".to_string());
        }
    }
    if !e.demoted_ids.is_empty() {
        let ids = e
            .demoted_ids
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join("、");
        facts.push(format!("已移入已删除的旧还原点：{ids}"));
    }
    if !facts.is_empty() {
        let facts_aria = facts.join("；");
        let mut col = div().flex().flex_col().gap(px(3.)).w_full();
        for fact in facts {
            col = col.child(
                div()
                    .text_size(px(if compact { 11. } else { 11.5 }))
                    .line_height(px(if compact { 16.5 } else { 17.3 }))
                    .text_color(p.text2)
                    .whitespace_normal()
                    .child(fact),
            );
        }
        body = body.child(
            div()
                .id("error-facts")
                .role(Role::Group)
                .aria_label(format!("失败后的实际状态：{facts_aria}"))
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .px(px(if compact { 10. } else { 11. }))
                .py(px(if compact { 8. } else { 10. }))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(col),
        );
    }

    // Safety notices.
    if e.is_uncertain() {
        body = body.child(
            div()
                .id("error-uncertain")
                .role(Role::Alert)
                .aria_label("操作结果不确定：请刷新后确认目标存档与回收站的实际状态，再决定是否重试。")
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(p.danger_soft)
                .border_1()
                .border_color(p.danger_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::CircleAlert, 13., p.danger)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.danger)
                        .whitespace_normal()
                        .child("操作结果不确定：请刷新后确认目标存档与回收站的实际状态，再决定是否重试。"),
                ),
        );
    }
    if e.is_undo_stale() {
        body = body.child(
            div()
                .id("error-undo-stale")
                .role(Role::Alert)
                .aria_label("还原点已变化，请到回收站选择。")
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::Info, 13., p.gold)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.gold)
                        .whitespace_normal()
                        .child("还原点已变化，请到回收站选择。"),
                ),
        );
    }
    if e.kind == Some(ErrorKind::NeedsReconfirm) {
        body = body.child(
            div()
                .id("error-needs-reconfirm")
                .role(Role::Alert)
                .aria_label("还原点或档案已变化，请重新确认。")
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::Info, 13., p.gold)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.gold)
                        .whitespace_normal()
                        .child("还原点或档案已变化，请重新确认。"),
                ),
        );
    }

    // Actions: retry / go-to-recycle / back. No automatic retry for uncertain.
    let height = if compact { 32. } else { 36. };
    let back_enabled = !busy;
    let mut actions = div().flex().items_center().gap(px(8.)).w_full();
    if e.retryable {
        let back = action_button(
            "error-back",
            "返回详情",
            None,
            ButtonVariant::Quiet,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_back_to_detail(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_back)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        let retry = action_button(
            "error-retry",
            "重试",
            Some(IconName::RotateCcw),
            ButtonVariant::Primary,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_retry_preview(window, cx)),
        )
        .flex_grow(1.25)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_retry)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        actions = actions.child(back).child(retry);
    } else if e.suggests_recycle() {
        let back = action_button(
            "error-back",
            "返回详情",
            None,
            ButtonVariant::Quiet,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_back_to_detail(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_back)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        let recycle = action_button(
            "error-recycle",
            "去回收站",
            Some(IconName::Trash),
            ButtonVariant::Primary,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_go_recycle(window, cx)),
        )
        .flex_grow(1.25)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_recycle)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        actions = actions.child(back).child(recycle);
    } else {
        let back = action_button(
            "error-back",
            "返回详情",
            None,
            ButtonVariant::Primary,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_back_to_detail(window, cx)),
        )
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_back)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        actions = actions.child(back);
    }
    if e.new_rp_id.is_some() && !e.suggests_recycle() {
        let view_recycle = action_button(
            "error-view-recycle",
            "查看回收站",
            Some(IconName::Trash),
            ButtonVariant::Quiet,
            p,
            height,
            back_enabled,
            cx.listener(|this, _, window, cx| this.act_go_recycle(window, cx)),
        )
        .flex_grow(1.1)
        .flex_basis(px(0.))
        .track_focus(&app.focus.error_recycle)
        .tab_stop(back_enabled)
        .a11y_disabled(!back_enabled);
        actions = actions.child(view_recycle);
    }
    body = body.child(actions);

    div()
        .id("inspector-error")
        .role(Role::Group)
        .aria_label(heading_text)
        .flex()
        .flex_col()
        .w_full()
        .min_h(px(inner_h))
        .child(top)
        .child(body)
        .into_any_element()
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
        Inspector::Detail => render_detail(app, window, cx, p, compact_w, compact_h),
        Inspector::Confirm(cs) => render_confirm(app, window, cx, p, compact_w, compact_h, &cs),
        Inspector::Success(s) => render_success(app, window, cx, p, compact_w, compact_h, &s),
        Inspector::Error(e) => render_error(app, window, cx, p, compact_w, compact_h, &e),
    }
}
