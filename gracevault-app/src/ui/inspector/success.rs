//! Restore success summary page inside the right-hand inspector.

use super::{action_button, date_weekday, hhmm, panel_inner_h, top_row};
use crate::app::GraceApp;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{category_label, Busy, SuccessState};
use gracevault_app::theme::{Palette, TEXT_LG, TEXT_SM, TEXT_XS};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Success
// ---------------------------------------------------------------------------

pub(super) fn render_success(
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
        .child(widgets::icon_el(IconName::Check, 18., p.success));
    let title_el = div()
        .id("result-title")
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(title.clone())
        .track_focus(&app.focus.result_title)
        .tab_stop(false)
        .text_size(px(TEXT_LG))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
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
                .text_size(px(TEXT_SM))
                .line_height(px(18.))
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
                .text_size(px(TEXT_SM))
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
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text2)
                    .child(heading),
            );
        if s.rebuilt {
            text_col = text_col.child(
                div()
                    .text_size(px(TEXT_XS))
                    .line_height(px(16.5))
                    .text_color(p.text3)
                    .whitespace_normal()
                    .child(sub_line),
            );
        } else {
            text_col = text_col.child(
                div()
                    .text_size(px(TEXT_XS))
                    .line_height(px(16.5))
                    .text_color(p.text3)
                    .whitespace_normal()
                    .child(sub_line),
            );
            if let Some(line) = demoted_line {
                text_col = text_col.child(
                    div()
                        .text_size(px(TEXT_XS))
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
                .text_size(px(TEXT_SM))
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
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.warn)
                    .child("已完成，但有警告"),
            );
        for warning in &s.warnings {
            wcol = wcol.child(
                div()
                    .text_size(px(TEXT_XS))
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
                .bg(p.warn_soft)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::TriangleAlert, 13., p.warn)),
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

