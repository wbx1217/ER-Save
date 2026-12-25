//! Restore confirmation page inside the right-hand inspector.

use super::{
    action_button, compare_values, heading, icon_only_button, panel_inner_h, target_summary,
    top_row,
};
use crate::app::GraceApp;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{
    format_signed_i64, format_signed_playtime, ConfirmState, RestoreDelta,
};
use gracevault_app::theme::{
    FONT_NUM, Palette, TEXT_BASE, TEXT_SM, TEXT_XS, tabular_features,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Confirm
// ---------------------------------------------------------------------------

fn compare_row(
    label: &'static str,
    top: &str,
    location: Option<&str>,
    target: bool,
    p: &Palette,
    _compact: bool,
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
        .text_size(px(TEXT_SM))
        .line_height(px(17.))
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
                .text_size(px(TEXT_XS))
                .line_height(px(16.))
                .font_weight(key_weight)
                .text_color(key_color)
                .whitespace_nowrap()
                .child(label),
        )
        .child(value)
}

fn compare_loading_row(p: &Palette, _compact: bool) -> Div {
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
                .text_size(px(TEXT_XS))
                .line_height(px(16.))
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
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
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
    let (bg, value_color) = match tone {
        DeltaPillTone::Negative => (p.danger_soft, p.danger),
        DeltaPillTone::Positive => (p.success_soft, p.success),
        DeltaPillTone::Neutral => (p.surface, p.text2),
        DeltaPillTone::Highlight => (
            if on_warning_card {
                p.surface
            } else {
                p.warn_soft
            },
            p.warn,
        ),
    };
    let line_h = if compact { 15. } else { 16. };
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .py(px(if compact { 2.5 } else { 3. }))
        .rounded(px(6.))
        .bg(bg)
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(line_h))
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .font_features(tabular_features())
                .text_size(px(TEXT_XS))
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
    let card_bg = if is_regression { p.warn_soft } else { p.surface2 };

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
                .text_size(px(TEXT_XS))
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
            .child(widgets::icon_el(IconName::TriangleAlert, 13., p.warn))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.warn)
                    .child("注意：将回退部分进度"),
            )
    } else {
        div()
            .w_full()
            .text_size(px(TEXT_XS))
            .line_height(px(16.))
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
            .child(header)
            .child(pills),
    )
}

pub(super) fn render_confirm(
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
                                .text_size(px(TEXT_BASE))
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
                                .text_size(px(TEXT_SM))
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
                    .text_size(px(TEXT_BASE))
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
                                .text_size(px(TEXT_SM))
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
            "游戏目录中暂无存档，将用这份备份重建。"
        } else if cs.target_is_restore_point() {
            "将用这份还原点覆盖当前存档。"
        } else {
            "将用这份存档覆盖当前游戏存档。"
        };
        body = body.child(
            div()
                .id("confirm-lead")
                .role(Role::Label)
                .aria_label(lead)
                .aria_value(lead)
                .w_full()
                .mb(px(if compact { 8. } else { 10. }))
                .text_size(px(TEXT_BASE))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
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
            .bg(p.surface2);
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
                                .text_size(px(TEXT_SM))
                                .line_height(px(17.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.danger)
                                .whitespace_normal()
                                .child("当前存档读取失败，还原时会重新尝试保护；失败会中止"),
                        );
                    if !cur_err.trim().is_empty() {
                        note_col = note_col.child(
                            div()
                                .text_size(px(TEXT_XS))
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

        // Light reminder (warning amber-orange, never blocking).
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
                        .child(hint_text),
                ),
        );

        // Accurate recycle-bin explanation.
        let note_text = if rebuild {
            "游戏目录中暂无存档，将用这份备份重建；不会新建还原点。"
        } else {
            "还原前会自动备份当前进度为还原点，原还原点移入回收站保留 30 天。"
        };
        body = body.child(
            div()
                .id("confirm-note")
                .role(Role::Label)
                .aria_label(note_text)
                .aria_value(note_text)
                .w_full()
                .mb(px(if compact { 10. } else { 14. }))
                .text_size(px(TEXT_XS))
                .line_height(px(17.))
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

