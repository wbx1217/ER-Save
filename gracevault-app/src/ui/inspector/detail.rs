//! Snapshot detail inspector: thumbnail, header, property table, inline note editor, and actions.

use super::{action_button, date_full_weekday, hhmm, panel_inner_h, playtime_zh};
use crate::app::GraceApp;
use crate::ui::focus_ring;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{category_label, display_title, format_timestamp, SnapshotRecord, NOTE_MAX_CHARS};
use gracevault_app::theme::{
    FONT_MONO, FONT_NUM, Palette, TEXT_BASE, TEXT_SM, TEXT_XL, TEXT_XS, tabular_features,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Detail
// ---------------------------------------------------------------------------

/// Optional screenshot preview. When the snapshot has no thumbnail (or is a
/// restore point / deleted), returns `None` so the media area collapses to
/// literally 0 px — never showing an empty placeholder box.
fn preview_block(
    app: &mut GraceApp,
    record: &SnapshotRecord,
    p: &Palette,
    compact: bool,
    cx: &mut Context<GraceApp>,
) -> Option<AnyElement> {
    let id = record.id;
    let title = display_title(record).to_string();
    let height = if compact { 136. } else { 148. };
    let radius = if compact { 9. } else { 10. };
    let mb = if compact { 10. } else { 12. };
    let preview_allowed = !app.model.is_deleted(id) && !app.model.is_restore_point(id);
    let has_image = preview_allowed && app.ensure_thumb(id) && app.image(id).is_some();
    if !has_image {
        return None;
    }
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
        .bg(p.media_overlay_bg)
        .child(widgets::icon_el(IconName::Expand, 13., p.media_overlay_fg));
    let p_tip = *p;
    Some(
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
            .bg(p.thumb_bg)
            .overflow_hidden()
            .cursor_pointer()
            .focus(move |s| s.shadow(focus_ring(p.focus)))
            .child(img(image).size_full().object_fit(ObjectFit::Cover))
            .child(expand)
            .on_click(cx.listener(move |this, _, window, cx| this.act_zoom(id, window, cx)))
            .into_any_element(),
    )
}

/// Structured Key-Value property table (`surface2` container with crisp 1 px
/// internal row dividers, left muted label + right-aligned tabular value).
/// Every fact appears strictly once; playtime uses the unified Chinese format.
fn facts_block(
    record: &SnapshotRecord,
    is_rp: bool,
    is_deleted: bool,
    p: &Palette,
    compact: bool,
) -> Stateful<Div> {
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    if is_deleted {
        rows.push(("存档来源", category_label(&record.category).to_string(), false));
    }

    let char_name = record
        .char_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let char_summary = match (char_name, record.char_level) {
        (Some(n), Some(lv)) => Some(format!("{n} · Lv.{lv}")),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(lv)) => Some(format!("Lv.{lv}")),
        (None, None) => None,
    };
    if let Some(ch) = char_summary {
        rows.push(("角色", ch, true));
    }

    if let Some(loc) = record
        .location_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rows.push(("地点", loc.to_string(), false));
    }

    if let Some(secs) = record.playtime_secs {
        rows.push(("游戏时长", playtime_zh(secs), true));
    }

    if is_deleted {
        rows.push(("保留策略", "30 天后自动清理".to_string(), false));
        let deleted_at = if record.deleted_at > 0 {
            record.deleted_at
        } else {
            record.created_at
        };
        let deleted = format_timestamp(deleted_at);
        if !deleted.is_empty() {
            rows.push(("删除时间", deleted, true));
        }
    } else if is_rp {
        rows.push(("保留策略", "仅保留最近一次".to_string(), false));
    }

    let summary = rows
        .iter()
        .map(|(k, v, _)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join("；");

    let row_py = if compact { 6. } else { 7.5 };
    let mut table = div()
        .id("insp-facts")
        .role(Role::Group)
        .aria_label(summary)
        .flex()
        .flex_col()
        .w_full()
        .mb(px(if compact { 8. } else { 12. }))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .overflow_hidden();

    for (idx, (key, value, tabular)) in rows.into_iter().enumerate() {
        let mut val_el = div()
            .flex_1()
            .min_w(px(0.))
            .text_right()
            .text_size(px(TEXT_SM))
            .line_height(px(17.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text)
            .whitespace_normal()
            .child(value);
        if tabular {
            val_el = val_el
                .font_family(FONT_NUM)
                .font_features(tabular_features());
        }
        table = table.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .px(px(11.))
                .py(px(row_py))
                .when(idx > 0, |d| d.border_t_1().border_color(p.line))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(TEXT_SM))
                        .line_height(px(17.))
                        .text_color(p.text3)
                        .whitespace_nowrap()
                        .child(key),
                )
                .child(val_el),
        );
    }

    table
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
                            .text_size(px(TEXT_SM))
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
                .font_family(FONT_MONO)
                .text_size(px(TEXT_XS))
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

pub(super) fn render_detail(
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
            .aria_label("存档详情")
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
                    .text_size(px(TEXT_BASE))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child("选择一个时刻"),
            )
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
                    .text_color(p.text3)
                    .child("查看角色、地点与还原选项。"),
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
        "已删除".to_string()
    } else if is_rp {
        "还原点".to_string()
    } else {
        category_label(&record.category).to_string()
    };
    let starred = record.starred;

    let mut root = div()
        .id("inspector-detail")
        .role(Role::Group)
        .aria_label("存档详情")
        .flex()
        .flex_col()
        .w_full();

    // --- optional thumbnail (0 px collapsed when absent) --------------------
    if let Some(preview) = preview_block(app, &record, p, compact, cx) {
        root = root.child(preview);
    }

    // --- header row 1: single category badge + star toggle ------------------
    let badge_fg = if is_deleted {
        p.danger
    } else if is_rp {
        p.warn
    } else {
        p.accent_ink
    };
    let badge_bg = if is_deleted {
        p.danger_soft
    } else if is_rp {
        p.warn_soft
    } else {
        p.accent_soft
    };
    let mut eyebrow = div()
        .id("insp-eyebrow")
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .w_full()
        .mb(px(if compact { 4. } else { 6. }))
        .child(
            div()
                .id("insp-top-label")
                .role(Role::Label)
                .aria_label(top_label.clone())
                .aria_value(top_label.clone())
                .flex_shrink_0()
                .px(px(8.))
                .py(px(2.5))
                .rounded(px(6.))
                .bg(badge_bg)
                .text_size(px(TEXT_XS))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(badge_fg)
                .child(top_label.clone()),
        );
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
            .flex_shrink_0()
            .size(px(28.))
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
                17.,
                fg,
            ))
            .a11y_disabled(!star_enabled);
        eyebrow = eyebrow.child(star);
    }
    root = root.child(eyebrow);

    // --- header row 2: prominent tabular HH:MM + crisp full date ------------
    let time_str = hhmm(record.created_at);
    let date_str = date_full_weekday(record.created_at);
    root = root.child(
        div()
            .id("insp-heading")
            .role(Role::Heading)
            .aria_level(3)
            .aria_label(format!("{date_str} {time_str}"))
            .flex()
            .items_baseline()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .mb(px(if compact { 6. } else { 9. }))
            .child(
                div()
                    .font_family(FONT_NUM)
                    .font_features(tabular_features())
                    .text_size(px(TEXT_XL))
                    .line_height(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .whitespace_nowrap()
                    .child(time_str),
            )
            .child(
                div()
                    .font_family(FONT_NUM)
                    .font_features(tabular_features())
                    .text_size(px(TEXT_SM))
                    .line_height(px(18.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text2)
                    .whitespace_nowrap()
                    .child(date_str),
            ),
    );

    // --- header row 3: inline note editor or clickable note row -------------
    // Never repeats the category label ("手动保存") when note is empty.
    if editing {
        root = root.child(note_form(app, window, cx, p, compact, busy));
    } else if !note.is_empty() {
        let focus_c = p.focus;
        let hover_bg = p.hover;
        let editable = can_edit_note && !is_deleted && !busy;
        let note_row = div()
            .id("insp-rename")
            .role(if can_edit_note && !is_deleted {
                Role::Button
            } else {
                Role::Label
            })
            .aria_label(if can_edit_note && !is_deleted {
                format!("备注：{note}，点击编辑")
            } else {
                format!("备注：{note}")
            })
            .track_focus(&app.focus.rename_btn)
            .tab_stop(editable)
            .flex()
            .items_start()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .px(px(10.))
            .py(px(if compact { 6. } else { 7.5 }))
            .mb(px(if compact { 8. } else { 10. }))
            .rounded(px(8.))
            .bg(p.surface2)
            .when(editable, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .focus_visible(move |s| s.shadow(focus_ring(focus_c)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_rename(id, window, cx)
                    }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(TEXT_BASE))
                    .line_height(px(18.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .whitespace_normal()
                    .line_clamp(2)
                    .child(note.clone()),
            )
            .when(can_edit_note && !is_deleted, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::Pencil, 13., p.text3)),
                )
            })
            .a11y_disabled(can_edit_note && !is_deleted && busy);
        root = root.child(note_row);
    } else if can_edit_note && !is_deleted {
        let focus_c = p.focus;
        let hover_bg = p.hover;
        let text_hover = p.text2;
        let editable = !busy;
        let add_note = div()
            .id("insp-rename")
            .role(Role::Button)
            .aria_label("添加备注")
            .track_focus(&app.focus.rename_btn)
            .tab_stop(editable)
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .h(px(if compact { 28. } else { 30. }))
            .px(px(10.))
            .mb(px(if compact { 8. } else { 10. }))
            .rounded(px(8.))
            .bg(p.surface2)
            .text_size(px(TEXT_SM))
            .text_color(p.text3)
            .when(editable, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(text_hover))
                    .focus_visible(move |s| s.shadow(focus_ring(focus_c)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_rename(id, window, cx)
                    }))
            })
            .when(!editable, |d| d.opacity(0.55).cursor_default())
            .child(widgets::icon_el(IconName::Pencil, 12., p.text3))
            .child("添加备注…")
            .a11y_disabled(busy);
        root = root.child(add_note);
    }

    // --- structured key/value property table --------------------------------
    root = root.child(facts_block(&record, is_rp, is_deleted, p, compact));

    // --- rebuild explanation (Warning Amber-Orange, not Brand Gold) ----------
    if rebuild && !is_deleted {
        root = root.child(
            div()
                .id("insp-rebuild-notice")
                .role(Role::Label)
                .aria_label("游戏目录中暂无存档，将用这份备份重建。")
                .aria_value("游戏目录中暂无存档，将用这份备份重建。")
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .px(px(9.))
                .py(px(7.))
                .mb(px(if compact { 6. } else { 10. }))
                .rounded(px(8.))
                .bg(p.warn_soft)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::Info, 13., p.warn)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(TEXT_SM))
                        .line_height(px(17.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.warn)
                        .whitespace_normal()
                        .child("游戏目录中暂无存档，将用这份备份重建。"),
                ),
        );
    }

    // --- rule ----------------------------------------------------------------
    root = root.child(widgets::rule(p).mb(px(if compact { 8. } else { 10. })));

    // --- unified action footer: full-width primary CTA + equal-width secondary row ---
    let primary_h = if compact { 32. } else { 36. };
    let secondary_h = if compact { 30. } else { 32. };

    if is_deleted {
        let rescue = action_button(
            "insp-rescue",
            "恢复存档",
            Some(IconName::RotateCcw),
            ButtonVariant::Primary,
            p,
            primary_h,
            !busy,
            cx.listener(move |this, _, window, cx| this.act_rescue(id, window, cx)),
        )
        .w_full()
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        let journal = action_button(
            "insp-journal",
            "角色详情",
            Some(IconName::BookOpen),
            ButtonVariant::Soft,
            p,
            secondary_h,
            !busy,
            cx.listener(move |this, _, window, cx| {
                this.act_open_journal_for(id, window, cx)
            }),
        )
        .px(px(6.))
        .gap(px(4.))
        .flex_grow(1.)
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
            secondary_h,
            !busy,
            cx.listener(move |this, _, window, cx| {
                this.act_purge_open(id, window, cx)
            }),
        )
        .px(px(6.))
        .gap(px(4.))
        .flex_grow(1.)
        .flex_basis(px(0.))
        .track_focus(&app.focus.purge_btn)
        .tab_stop(!busy)
        .a11y_disabled(busy);
        root = root.child(rescue).child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .mt(px(if compact { 6. } else { 8. }))
                .child(journal)
                .child(purge),
        );
    } else {
        if can_restore {
            let main_label = if rebuild {
                "重建存档"
            } else if is_rp {
                "还原到还原点"
            } else {
                "还原到此存档"
            };
            let main = action_button(
                "insp-restore",
                main_label,
                Some(IconName::RotateCcw),
                ButtonVariant::Primary,
                p,
                primary_h,
                !busy,
                cx.listener(move |this, _, window, cx| {
                    this.act_restore_open(id, window, cx)
                }),
            )
            .w_full()
            .track_focus(&app.focus.restore_btn)
            .tab_stop(!busy)
            .a11y_disabled(busy);
            root = root.child(main);
        }

        // Equal 1:1:1 width & uniform height secondary row: 角色详情 · 导出 · 删除
        let journal = action_button(
            "insp-journal",
            "角色详情",
            Some(IconName::BookOpen),
            ButtonVariant::Soft,
            p,
            secondary_h,
            !busy,
            cx.listener(|this, _, window, cx| {
                this.act_open_journal_from_detail(window, cx)
            }),
        )
        .px(px(6.))
        .gap(px(4.))
        .flex_grow(1.)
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
        .px(px(6.))
        .gap(px(4.))
        .flex_grow(1.)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);
        let delete = action_button(
            "insp-delete",
            "删除",
            Some(IconName::Trash),
            ButtonVariant::DangerOutline,
            p,
            secondary_h,
            !busy,
            cx.listener(move |this, _, window, cx| this.act_delete(id, window, cx)),
        )
        .px(px(6.))
        .gap(px(4.))
        .flex_grow(1.)
        .flex_basis(px(0.))
        .focusable()
        .tab_stop(!busy)
        .a11y_disabled(busy);

        root = root.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .mt(px(if compact { 6. } else { 8. }))
                .child(journal)
                .child(export)
                .child(delete),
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
                .text_size(px(TEXT_XS))
                .line_height(px(16.5))
                .text_color(p.text3)
                .whitespace_normal()
                .child(text),
        );
    }

    root.into_any_element()
}

