//! Restore / operation error page inside the right-hand inspector.

use super::{action_button, date_weekday, hhmm, panel_inner_h, top_row};
use crate::app::GraceApp;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{ErrorKind, ErrorState};
use gracevault_app::theme::{Palette, TEXT_LG, TEXT_SM};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::*;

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

pub(super) fn render_error(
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
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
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
                .text_size(px(TEXT_SM))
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
                .text_size(px(TEXT_SM))
                .line_height(px(18.))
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
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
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
                        .text_size(px(TEXT_SM))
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
                        .line_height(px(17.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.warn)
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
                        .line_height(px(17.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.warn)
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

