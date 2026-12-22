//! Batch 2 history panel contents: type filter tabs, the snapshot rows
//! (date-grouped main views, two-section recycle bin), empty states and the
//! pagination footer.
//!
//! Review 5 metrics implemented here:
//! * filter row 52 (45 compact), segmented 30 (28 compact), tabs 26/24;
//! * date group head 28 (24 compact) with a trailing hairline;
//! * row 68 (56 compact), grid columns 42/22/1fr/28 (40/22/1fr/28 compact),
//!   timeline rail + node, no thumbnails;
//! * recycle bin: pinned restore point section (`还原点 · 只保留最近一次`) +
//!   deleted section (`已删除 · 保留 30 天后自动清理`), no tabs, no pager;
//! * footer 46 (40 compact): `{start}–{end}，共 {N} 个时刻` / `共 {N} 项`.
//!
//! All colours come from `Palette`; all state comes from `AppState`.

use crate::app::GraceApp;
use crate::ui::widgets::{self, ButtonVariant};
use chrono::{Datelike, Local, TimeZone, Weekday};
use gracevault_app::theme::{FONT_NUM, FONT_UI, Palette};
use gracevault_app::model::{
    EmptyReason, ItemSection, TypeFilter, ViewItem, ViewKind, ViewSnapshot, category_label,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Small visual helpers
// ---------------------------------------------------------------------------

fn focus_ring(color: impl Into<Hsla>) -> Vec<BoxShadow> {
    let color: Hsla = color.into();
    vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.))]
}

/// An icon that inherits the surrounding text colour (hover / focus states).
fn inherited_icon(name: IconName, size: f32) -> AnyElement {
    Icon::new(name).with_size(px(size)).into_any_element()
}

fn inset_focus_ring(color: impl Into<Hsla>) -> Vec<BoxShadow> {
    let color: Hsla = color.into();
    vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.)).inset()]
}

fn thumb_shadows(p: &Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(
            px(0.),
            px(1.),
            hsla(0., 0., 0., if p.dark { 0.30 } else { 0.08 }),
        )
        .blur_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), hsla(0., 0., 0., 0.04)).spread_radius(px(1.)),
    ]
}

fn time_hm(secs: i64) -> String {
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".to_string())
}

fn weekday_cn(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "周一",
        Weekday::Tue => "周二",
        Weekday::Wed => "周三",
        Weekday::Thu => "周四",
        Weekday::Fri => "周五",
        Weekday::Sat => "周六",
        Weekday::Sun => "周日",
    }
}

/// Design format: `M月D日 · 周X` in local time (the reducer's `date_label` is
/// `YYYY年M月D日`, so the row heading is formatted here).
fn date_heading(item: &ViewItem) -> String {
    if item.date_key.is_empty() {
        return "未知日期".to_string();
    }
    match Local.timestamp_opt(item.snapshot.created_at, 0).single() {
        Some(dt) => format!(
            "{}月{}日 · {}",
            dt.month(),
            dt.day(),
            weekday_cn(dt.weekday())
        ),
        None => "未知日期".to_string(),
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// `{charName} · Lv.{level} · {H 小时 M 分} · {location}` — only the parts
/// that exist. Playtime follows the review-5 display format (`77 小时 48 分`),
/// not `model::format_playtime`'s `77:48:21` clock form.
fn meta_parts(snapshot: &ViewSnapshot) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = non_empty(snapshot.char_name.as_deref()) {
        parts.push(name.to_string());
    }
    if let Some(level) = snapshot.char_level {
        parts.push(format!("Lv.{level}"));
    }
    if let Some(secs) = snapshot.playtime_secs {
        parts.push(format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60));
    }
    if let Some(location) = non_empty(snapshot.location_name.as_deref()) {
        parts.push(location.to_string());
    }
    parts
}

/// Accessible row name, following the design formula
/// `已删除/还原点，HH:MM 标题，角色，Lv.N，地点` with missing fields omitted.
/// When the visible title is a note (so it no longer names the source type),
/// the source category is appended in parentheses so type is never lost.
fn row_aria_label(item: &ViewItem) -> String {
    let snapshot = &item.snapshot;
    let mut parts: Vec<String> = Vec::new();
    match item.section {
        ItemSection::Deleted => parts.push("已删除".to_string()),
        ItemSection::RestorePoint => parts.push("还原点".to_string()),
        ItemSection::Snapshot => {}
    }
    let title = item.display_title.trim();
    let title = if title.is_empty() { "—" } else { title };
    let mut head = format!("{} {}", time_hm(snapshot.created_at), title);
    if item.section != ItemSection::RestorePoint {
        let cat = category_label(&snapshot.category);
        if title != "—" && title != cat {
            head.push_str(&format!("（{cat}）"));
        }
    }
    parts.push(head);
    if let Some(name) = non_empty(snapshot.char_name.as_deref()) {
        parts.push(name.to_string());
    }
    if let Some(level) = snapshot.char_level {
        parts.push(format!("Lv.{level}"));
    }
    if let Some(location) = non_empty(snapshot.location_name.as_deref()) {
        parts.push(location.to_string());
    }
    // Recycle rows can share the same minute and title (e.g. two restores
    // within one minute); append the stable id so UIA names stay unique.
    if matches!(item.section, ItemSection::Deleted | ItemSection::RestorePoint) {
        parts.push(format!("#{}", snapshot.id));
    }
    parts.join("，")
}

// ---------------------------------------------------------------------------
// Filter tabs (main views only; mod.rs skips this in the recycle bin)
// ---------------------------------------------------------------------------

pub fn render_filter(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    _compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let kind = app.model.state.view.kind;
    if kind == ViewKind::Recycle {
        return div().into_any_element();
    }
    let active = app.model.state.view.filter;
    let counts = app.model.state.output.counts.types;
    let tabs: [(TypeFilter, &'static str, usize); 4] = [
        (TypeFilter::All, "全部", counts.all),
        (TypeFilter::Manual, "手动", counts.manual),
        (TypeFilter::Auto, "定时", counts.auto),
        (TypeFilter::LaunchOrExit, "进退", counts.launch_or_exit),
    ];

    let mut seg = div()
        .id("filter-seg")
        .role(Role::TabList)
        .aria_label("按来源筛选")
        .flex()
        .items_center()
        .h(px(if compact_h { 28. } else { 30. }))
        .p(px(2.))
        .rounded(px(8.))
        .bg(p.seg_bg)
        .max_w(relative(1.));
    for (filter, label, count) in tabs {
        let selected = active == filter;
        seg = seg.child(
            div()
                .id(format!("filter-tab-{}", filter_key(filter)))
                .role(Role::Tab)
                .aria_label(format!("{label}，{count} 个"))
                .aria_selected(selected)
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(if compact_h { 24. } else { 26. }))
                .px(px(if compact_h { 7. } else { 8. }))
                .rounded(px(6.))
                .text_color(if selected { p.text } else { p.text3 })
                .font_family(FONT_UI)
                .text_size(px(11.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .line_height(relative(1.0))
                .whitespace_nowrap()
                .when(selected, |d| {
                    d.bg(p.seg_thumb).shadow(thumb_shadows(p))
                })
                .when(!selected, move |d| d.hover(move |s| s.text_color(p.text)))
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act_set_type(filter, window, cx)
                }))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_family(FONT_UI)
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .line_height(relative(1.0))
                        .whitespace_nowrap()
                        .child(label),
                )
                .child(
                    div()
                        .font_family(FONT_NUM)
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .line_height(relative(1.0))
                        .text_color(if selected { p.text2 } else { p.text3 })
                        .opacity(0.9)
                        .child(count.to_string()),
                ),
        );
    }

    div()
        .id("filter-row")
        .flex()
        .items_center()
        .flex_shrink_0()
        .w_full()
        .h(px(if compact_h { 45. } else { 52. }))
        .pt(px(if compact_h { 9. } else { 12. }))
        .pb(px(if compact_h { 8. } else { 10. }))
        .pl(px(if compact_h { 12. } else { 14. }))
        .pr(px(if compact_h { 12. } else { 14. }))
        .child(seg)
        .into_any_element()
}

fn filter_key(filter: TypeFilter) -> &'static str {
    match filter {
        TypeFilter::All => "all",
        TypeFilter::Manual => "manual",
        TypeFilter::Auto => "auto",
        TypeFilter::LaunchOrExit => "launch-or-exit",
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

pub fn render_rows(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    _compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let kind = app.model.state.view.kind;
    let is_empty = app.model.state.output.items.is_empty();
    if is_empty {
        return render_empty(&*app, cx, p, compact_h);
    }
    if kind == ViewKind::Recycle {
        return render_recycle(&*app, cx, p, compact_h);
    }
    render_main(&*app, cx, p, compact_h)
}

fn group_head(scope: &'static str, item: &ViewItem, compact_h: bool, p: &Palette) -> Stateful<Div> {
    let heading = date_heading(item);
    div()
        .id(format!("group-head-{scope}-{}", item.date_key))
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(heading.clone())
        .flex()
        .items_center()
        .gap(px(7.))
        .w_full()
        .h(px(if compact_h { 24. } else { 28. }))
        .pt(px(if compact_h { 5. } else { 7. }))
        .pb(px(if compact_h { 1. } else { 2. }))
        .px(px(8.))
        .text_size(px(11.))
        .font_family(FONT_UI)
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(relative(1.4))
        .text_color(p.text3)
        .child(div().flex_shrink_0().whitespace_nowrap().child(heading))
        .child(
            div()
                .flex_1()
                .h(px(1.))
                .bg(p.line)
                .opacity(0.75),
        )
}

fn render_main(
    app: &GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_h: bool,
) -> AnyElement {
    let output = &app.model.state.output;
    let items = &output.items;
    let selected = output.selected_id;
    let mut children: Vec<AnyElement> = Vec::new();

    if !output.groups.is_empty() {
        for group in &output.groups {
            let start = group.start_index.min(items.len());
            let end = group.end_index.min(items.len()).max(start);
            if start >= end {
                continue;
            }
            children.push(group_head("main", &items[start], compact_h, p).into_any_element());
            for index in start..end {
                let item = &items[index];
                children.push(
                    row_item(
                        item,
                        index == start,
                        index + 1 == end,
                        selected == Some(item.id()),
                        compact_h,
                        p,
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
    } else {
        // Defensive fallback if a reducer ever returns rows without groups.
        let refs: Vec<&ViewItem> = items.iter().collect();
        children = grouped_rows("main", &refs, selected, compact_h, p, cx);
    }

    div()
        .id("snapshot-list")
        .role(Role::ListBox)
        .aria_label("快照列表")
        .flex()
        .flex_col()
        .w_full()
        .children(children)
        .into_any_element()
}

fn grouped_rows(
    scope: &'static str,
    items: &[&ViewItem],
    selected: Option<i64>,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Vec<AnyElement> {
    let mut children: Vec<AnyElement> = Vec::new();
    let mut start = 0usize;
    while start < items.len() {
        let key = items[start].date_key.clone();
        let mut end = start + 1;
        while end < items.len() && items[end].date_key == key {
            end += 1;
        }
        children.push(group_head(scope, items[start], compact_h, p).into_any_element());
        for index in start..end {
            let item = items[index];
            children.push(
                row_item(
                    item,
                    index == start,
                    index + 1 == end,
                    selected == Some(item.id()),
                    compact_h,
                    p,
                    cx,
                )
                .into_any_element(),
            );
        }
        start = end;
    }
    children
}

fn render_recycle(
    app: &GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_h: bool,
) -> AnyElement {
    let output = &app.model.state.output;
    let selected = output.selected_id;
    let items = &output.items;
    let restore: Vec<&ViewItem> = items
        .iter()
        .filter(|item| item.section == ItemSection::RestorePoint)
        .collect();
    let deleted: Vec<&ViewItem> = items
        .iter()
        .filter(|item| item.section == ItemSection::Deleted)
        .collect();

    // Section-empty copy: keep the design wording for a truly empty section,
    // but avoid claiming a row does not exist when a search simply hides it.
    let restore_empty_text = if output.has_restore_point {
        "还原点未匹配当前搜索"
    } else {
        "暂无还原点 · 下次还原前会自动保留"
    };
    let deleted_total = output
        .counts
        .sidebar
        .recycle
        .saturating_sub(usize::from(output.has_restore_point));
    let deleted_empty_text = if deleted_total > 0 && output.has_query() {
        "已删除的快照未匹配当前搜索"
    } else {
        "暂无已删除的快照"
    };

    // --- restore point section -----------------------------------------
    let mut restore_section = div()
        .id("recycle-restore")
        .role(Role::Group)
        .aria_label("还原点，只保留最近一次")
        .flex()
        .flex_col()
        .w_full()
        .child(section_head(
            IconName::ShieldCheck,
            "还原点",
            "只保留最近一次",
            true,
            compact_h,
            p,
        ));
    if restore.is_empty() {
        restore_section = restore_section.child(section_empty(restore_empty_text, compact_h, p));
    } else {
        restore_section = restore_section
            .children(grouped_rows("restore", &restore, selected, compact_h, p, cx));
    }

    // --- deleted section -------------------------------------------------
    let mut deleted_section = div()
        .id("recycle-deleted")
        .role(Role::Group)
        .aria_label("已删除，保留 30 天后自动清理")
        .flex()
        .flex_col()
        .w_full()
        .mt(px(6.))
        .pt(px(6.))
        .border_t_1()
        .border_color(p.line)
        .child(section_head(
            IconName::Trash,
            "已删除",
            "保留 30 天后自动清理",
            false,
            compact_h,
            p,
        ));
    if deleted.is_empty() {
        deleted_section = deleted_section.child(section_empty(deleted_empty_text, compact_h, p));
    } else {
        deleted_section = deleted_section
            .children(grouped_rows("deleted", &deleted, selected, compact_h, p, cx));
    }

    div()
        .id("recycle-list")
        .role(Role::ListBox)
        .aria_label("回收站列表")
        .flex()
        .flex_col()
        .w_full()
        .pb(px(2.))
        .child(restore_section)
        .child(deleted_section)
        .into_any_element()
}

fn section_head(
    icon: IconName,
    title: &'static str,
    hint: &'static str,
    restore: bool,
    compact_h: bool,
    p: &Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .pt(px(if compact_h { 7. } else { 9. }))
        .pb(px(if compact_h { 1. } else { 2. }))
        .px(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .flex_shrink_0()
                .child(widgets::icon_el(
                    icon,
                    13.,
                    if restore { p.gold } else { p.text3 },
                ))
                .child(
                    div()
                        .text_size(px(if compact_h { 11.5 } else { 12. }))
                        .font_family(FONT_UI)
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(relative(1.4))
                        .text_color(p.text)
                        .whitespace_nowrap()
                        .child(title),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(if compact_h { 10. } else { 10.5 }))
                .font_family(FONT_UI)
                .font_weight(FontWeight(450.))
                .line_height(relative(1.4))
                .text_color(p.text3)
                .child(hint),
        )
}

fn section_empty(text: &'static str, compact_h: bool, p: &Palette) -> Div {
    div()
        .w_full()
        .pt(px(if compact_h { 5. } else { 7. }))
        .pb(px(if compact_h { 8. } else { 11. }))
        .px(px(10.))
        .text_size(px(if compact_h { 11. } else { 11.5 }))
        .font_family(FONT_UI)
        .line_height(relative(1.5))
        .text_color(p.text3)
        .child(text)
}

#[allow(clippy::too_many_arguments)]
fn row_item(
    item: &ViewItem,
    first: bool,
    last: bool,
    selected: bool,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let snapshot = &item.snapshot;
    let id = snapshot.id;
    let is_restore_point = item.section == ItemSection::RestorePoint;
    let is_deleted = item.section == ItemSection::Deleted;
    let can_star = !is_restore_point && !is_deleted;
    let starred = can_star && snapshot.starred;
    let row_h = if compact_h { 56. } else { 68. };
    let time = time_hm(snapshot.created_at);
    let time_color = if selected {
        p.accent_ink
    } else if is_deleted {
        p.text3
    } else {
        p.text2
    };
    let title_color = if selected || !is_deleted { p.text } else { p.text2 };
    let title = {
        let value = item.display_title.trim();
        if value.is_empty() { "—" } else { value }
    };
    let label = row_aria_label(item);
    let row_group: SharedString = format!("snapshot-row-{id}").into();

    let mut row = div()
        .id(format!("row-{id}"))
        .role(Role::ListBoxOption)
        .aria_label(label)
        .aria_selected(selected)
        .focusable()
        .tab_stop(true)
        .flex()
        .items_center()
        .w_full()
        .h(px(row_h))
        .pl(px(8.))
        .pr(px(6.))
        .rounded(px(10.))
        .when(selected, move |d| {
            d.bg(p.selected).shadow(vec![
                BoxShadow::new(px(0.), px(0.), p.selected_border.into())
                    .spread_radius(px(1.))
                    .inset(),
            ])
        })
        .when(!selected, move |d| d.hover(move |s| s.bg(p.hover)))
        .when(selected, move |d| d.hover(move |s| s.bg(p.selected_hover)))
        .focus_visible(move |s| s.shadow(inset_focus_ring(p.focus)))
        .group(row_group.clone())
        .on_click(cx.listener(move |this, _, window, cx| this.act_select(id, window, cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.act_open_context_menu(id, ev.position, window, cx);
                cx.stop_propagation();
            }),
        );

    // Column 1: HH:MM (local time).
    row = row.child(
        div()
            .flex_shrink_0()
            .w(px(if compact_h { 40. } else { 42. }))
            .font_family(FONT_NUM)
            .text_size(px(if compact_h { 12. } else { 12.5 }))
            .font_weight(if selected {
                FontWeight(650.)
            } else {
                FontWeight(550.)
            })
            .line_height(relative(1.0))
            .text_color(time_color)
            .whitespace_nowrap()
            .child(time),
    );

    // Column 2: timeline rail + node.
    let mut rail = div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(22.))
        .h_full();
    if !(first && last) {
        let mut line = div()
            .absolute()
            .left(px(10.5))
            .w(px(1.))
            .top(if first { relative(0.5) } else { relative(0.) })
            .bottom(if last { relative(0.5) } else { relative(0.) })
            .bg(if selected { p.selected_border } else { p.timeline });
        if selected {
            line = line.bg(p.selected_border);
        }
        rail = rail.child(line);
    }
    let node = if selected {
        div()
            .flex_shrink_0()
            .size(px(7.))
            .rounded(px(4.))
            .bg(p.accent)
            .border(px(1.))
            .border_color(p.surface)
            .shadow(vec![
                BoxShadow::new(px(0.), px(0.), p.accent_soft.into()).spread_radius(px(2.))
            ])
    } else {
        div()
            .flex_shrink_0()
            .size(px(7.))
            .rounded(px(4.))
            .bg(p.node_bg)
            .border(px(1.5))
            .border_color(if is_restore_point { p.gold } else { p.line_strong })
    };
    row = row.child(rail.child(node));

    // Column 3: title + meta.
    let mut meta = div()
        .flex()
        .items_center()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(FONT_UI)
        .text_size(px(if compact_h { 11. } else { 11.5 }))
        .font_weight(FontWeight(450.))
        .line_height(relative(1.45))
        .text_color(p.text2);
    let parts = meta_parts(snapshot);
    if parts.is_empty() {
        meta = meta.child("—");
    } else {
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                meta = meta.child(
                    div()
                        .flex_shrink_0()
                        .mx(px(3.))
                        .text_color(p.text3)
                        .child("·"),
                );
            }
            let is_last = index + 1 == parts.len();
            let span = div().child(part.clone());
            meta = meta.child(if is_last {
                span.min_w(px(0.)).truncate()
            } else {
                span.flex_shrink_0()
            });
        }
    }
    row = row.child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .pl(px(2.))
            .gap(px(1.))
            .child(
                div()
                    .truncate()
                    .font_family(FONT_UI)
                    .text_size(px(if compact_h { 12.5 } else { 13. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(relative(1.45))
                    .text_color(title_color)
                    .child(title.to_string()),
            )
            .child(meta),
    );

    // Column 4: star button (active snapshots only) or an empty 28 px slot.
    if can_star {
        let star_label = if starred {
            format!("取消收藏快照 #{id}")
        } else {
            format!("收藏快照 #{id}")
        };
        let star_hint = if starred { "取消收藏" } else { "收藏" };
        let star_color = if starred { p.gold } else { p.text3 };
        let star_icon = if starred {
            IconName::StarFill
        } else {
            IconName::Star
        };
        let p_tip = *p;
        row = row.child(
            div()
                .id(format!("star-{id}"))
                .role(Role::Button)
                .aria_label(star_label)
                .aria_description(star_hint)
                .aria_toggled(if starred {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                .tooltip(move |_, cx| widgets::tooltip_view(star_hint, &p_tip, cx))
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(28.))
                .rounded(px(6.))
                .text_color(star_color)
                .when(starred || selected, |d| d.opacity(1.0))
                .when(!starred && !selected, |d| d.opacity(0.62))
                .group_hover(row_group.clone(), move |s| s.opacity(1.0))
                .hover(move |s| s.bg(p.hover).text_color(p.gold))
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)).opacity(1.0))
                .on_click(cx.listener(move |this, _, window, cx| {
                    // Keep the row's own click handler from running a second
                    // select after `act_star` (the app still selects the row
                    // itself when needed, matching its model contract).
                    cx.stop_propagation();
                    this.act_star(id, window, cx);
                }))
                .child(inherited_icon(star_icon, 17.)),
        );
    } else {
        row = row.child(div().flex_shrink_0().w(px(28.)).h(px(28.)));
    }

    row
}

// ---------------------------------------------------------------------------
// Empty states (US-72 / EmptyReason)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum EmptyAction {
    Reset,
    SearchClear,
    Save,
    ViewRecycle,
}

fn render_empty(
    app: &GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_h: bool,
) -> AnyElement {
    let reason = app
        .model
        .state
        .output
        .empty_reason()
        .unwrap_or(EmptyReason::NoData);
    let has_profile = app.model.state.active_profile.is_some();
    let on_disk = app
        .model
        .state
        .active_profile
        .as_ref()
        .map(|profile| profile.on_disk)
        .unwrap_or(false);
    let recycle_count = app.model.state.output.counts.sidebar.recycle;
    let in_recycle = app.model.state.view.kind == ViewKind::Recycle;

    let (icon, title, body, action): (IconName, &'static str, String, Option<(&'static str, bool, EmptyAction)>) =
        match reason {
            EmptyReason::NoSearchResults => {
                if in_recycle {
                    // Keep the recycle bin active: clearing the search shows
                    // the restore point + deleted rows again.
                    (
                        IconName::Search,
                        "没有匹配的时刻",
                        "换一个关键词，或清除搜索查看全部回收站内容。".to_string(),
                        Some(("清除搜索", false, EmptyAction::SearchClear)),
                    )
                } else {
                    (
                        IconName::Search,
                        "没有匹配的时刻",
                        "换一个关键词，或切回全部快照。".to_string(),
                        Some(("清除筛选", false, EmptyAction::Reset)),
                    )
                }
            }
            EmptyReason::NoFilterMatches => (
                IconName::Search,
                "这个类型下没有时刻",
                "换一个类型，或切回全部快照。".to_string(),
                Some(("清除筛选", false, EmptyAction::Reset)),
            ),
            EmptyReason::EmptyStarred => (
                IconName::Star,
                "还没有收藏",
                "点快照右侧的星标，把重要时刻固定在这里。".to_string(),
                Some(("查看全部快照", false, EmptyAction::Reset)),
            ),
            EmptyReason::EmptyRecycle => (
                IconName::Trash,
                "回收站是空的",
                "删除的快照与还原前的自动保护会出现在这里，保留 30 天。".to_string(),
                Some(("查看全部快照", false, EmptyAction::Reset)),
            ),
            EmptyReason::NoData => {
                if !has_profile {
                    (
                        IconName::FolderOpen,
                        "没有发现存档",
                        "请检查存档位置，或启动游戏后再试。".to_string(),
                        None,
                    )
                } else if on_disk {
                    (
                        IconName::Layers,
                        "还没有快照",
                        gracevault_app::model::empty_no_snapshots_body(
                            app.model.state.settings.auto_backup_enabled,
                        )
                        .to_string(),
                        Some(("保存当前存档", true, EmptyAction::Save)),
                    )
                } else {
                    (
                        IconName::Layers,
                        "还没有快照",
                        "原存档文件不存在，无法保存当前存档。".to_string(),
                        if recycle_count > 0 {
                            Some(("打开回收站", false, EmptyAction::ViewRecycle))
                        } else {
                            None
                        },
                    )
                }
            }
        };

    let mut block = widgets::empty_block(icon, title, body.clone(), p)
        .id("empty-state")
        .role(Role::Status)
        .aria_label(format!("{title}。{body}"))
        .flex_1();

    if let Some((label, primary, action)) = action {
        let variant = if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Quiet
        };
        let height = if compact_h { 32. } else { 30. };
        let button = match action {
            EmptyAction::Reset => widgets::button(
                "empty-action",
                label,
                None,
                variant,
                p,
                height,
                true,
                cx.listener(|this, _, window, cx| this.act_reset_empty(window, cx)),
            ),
            EmptyAction::SearchClear => widgets::button(
                "empty-action",
                label,
                None,
                variant,
                p,
                height,
                true,
                cx.listener(|this, _, window, cx| this.act_search_clear(window, cx)),
            ),
            EmptyAction::Save => widgets::button(
                "empty-action",
                label,
                None,
                variant,
                p,
                height,
                true,
                cx.listener(|this, _, window, cx| this.act_save(false, window, cx)),
            ),
            EmptyAction::ViewRecycle => widgets::button(
                "empty-action",
                label,
                None,
                variant,
                p,
                height,
                true,
                cx.listener(|this, _, window, cx| this.act_set_view(ViewKind::Recycle, window, cx)),
            ),
        };
        block = block.child(
            div().mt(px(10.)).child(
                button
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.shadow(focus_ring(p.focus))),
            ),
        );
    }

    block.into_any_element()
}

// ---------------------------------------------------------------------------
// Footer: range + pager (main views) / total only (recycle)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageEntry {
    Num(usize),
    Gap,
}

/// Windowed pager entries. Up to 7 pages show every number (as in the design's
/// 5-page showcase); longer lists show first, current±1, last and ellipses so
/// the footer can never overflow. At most 7 entries (9 controls with arrows).
fn pager_entries(current: usize, page_count: usize) -> Vec<PageEntry> {
    if page_count <= 7 {
        return (1..=page_count).map(PageEntry::Num).collect();
    }
    let mut numbers: Vec<usize> = vec![1, page_count];
    for candidate in [current.saturating_sub(1), current, current + 1] {
        if candidate >= 1 && candidate <= page_count {
            numbers.push(candidate);
        }
    }
    numbers.sort_unstable();
    numbers.dedup();
    let mut entries: Vec<PageEntry> = Vec::new();
    let mut previous = 0usize;
    for number in numbers {
        if previous != 0 && number > previous + 1 {
            entries.push(PageEntry::Gap);
        }
        entries.push(PageEntry::Num(number));
        previous = number;
    }
    entries
}

fn pager_arrow(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    description: &'static str,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if enabled { p.text2 } else { p.text3 };
    let p_tip = *p;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .aria_description(description)
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(description, &p_tip, cx))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(26.))
        .rounded(px(7.))
        .text_color(fg)
        .when(enabled, move |d| {
            d.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover).text_color(p.text))
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .on_click(on_click)
        })
        .when(!enabled, |d| d.opacity(0.45))
        .child(widgets::icon_el(icon, 14., fg))
}

fn pager_num(
    number: usize,
    active: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    div()
        .id(format!("page-{number}"))
        .role(Role::Button)
        .aria_label(format!("第 {number} 页"))
        .aria_description(if active { "当前页" } else { "" })
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .min_w(px(26.))
        .h(px(26.))
        .px(px(5.))
        .rounded(px(7.))
        .font_family(FONT_NUM)
        .text_size(px(11.5))
        .font_weight(if active {
            FontWeight(650.)
        } else {
            FontWeight::MEDIUM
        })
        .line_height(relative(1.0))
        .text_color(if active { p.accent_ink } else { p.text2 })
        .when(active, |d| d.bg(p.accent_soft))
        .when(!active, move |d| {
            d.hover(move |s| s.bg(p.hover).text_color(p.text))
        })
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(move |this, _, window, cx| this.act_page(number - 1, window, cx)))
        .child(number.to_string())
}

pub fn render_footer(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    _compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let kind = app.model.state.view.kind;
    let info = app.model.state.output.page_info;
    let total = info.total;
    let left_text = if kind == ViewKind::Recycle {
        format!("共 {total} 项")
    } else if total == 0 {
        "0 个时刻".to_string()
    } else {
        let (start, end) = info.range_1based().unwrap_or((1, 0));
        format!("{start}–{end}，共 {total} 个时刻")
    };

    let mut foot = div()
        .id("list-foot")
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .h(px(if compact_h { 40. } else { 46. }))
        .flex_shrink_0()
        .pl(px(if compact_h { 14. } else { 16. }))
        .pr(px(if compact_h { 10. } else { 12. }))
        .border_t_1()
        .border_color(p.line)
        .child(
            div()
                .id("page-range")
                .role(Role::Label)
                .aria_label(left_text.clone())
                .aria_value(left_text.clone())
                .flex_shrink_0()
                .whitespace_nowrap()
                .font_family(FONT_UI)
                .text_size(px(11.))
                .font_weight(FontWeight(450.))
                .line_height(relative(1.5))
                .text_color(p.text3)
                .child(left_text),
        );

    if kind != ViewKind::Recycle && total > 0 {
        let page_count = info.page_count.max(1);
        let current = (info.page + 1).clamp(1, page_count);
        let mut pager = div()
            .id("pager")
            .role(Role::Group)
            .aria_label(format!("分页，第 {current} 页，共 {page_count} 页"))
            .flex()
            .items_center()
            .gap(px(2.))
            .flex_shrink_0();
        let prev_enabled = info.has_prev();
        let prev = pager_arrow(
            "page-prev",
            IconName::ChevronLeft,
            "上一页",
            if prev_enabled { "上一页" } else { "已是第一页" },
            prev_enabled,
            p,
            cx.listener(|this, _, window, cx| this.act_page_delta(-1, window, cx)),
        );
        pager = pager.child(if prev_enabled {
            prev.into_any_element()
        } else {
            prev.a11y_disabled(true).into_any_element()
        });
        for entry in pager_entries(current, page_count) {
            pager = match entry {
                PageEntry::Num(number) => {
                    pager.child(pager_num(number, number == current, p, cx))
                }
                PageEntry::Gap => pager.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .w(px(14.))
                        .h(px(26.))
                        .font_family(FONT_UI)
                        .text_size(px(11.5))
                        .text_color(p.text3)
                        .child("…"),
                ),
            };
        }
        let next_enabled = info.has_next();
        let next = pager_arrow(
            "page-next",
            IconName::ChevronRight,
            "下一页",
            if next_enabled { "下一页" } else { "已是最后一页" },
            next_enabled,
            p,
            cx.listener(|this, _, window, cx| this.act_page_delta(1, window, cx)),
        );
        pager = pager.child(if next_enabled {
            next.into_any_element()
        } else {
            next.a11y_disabled(true).into_any_element()
        });
        foot = foot.child(pager);
    }

    foot.into_any_element()
}
