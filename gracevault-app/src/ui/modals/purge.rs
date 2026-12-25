//! Irreversible snapshot purge confirmation modal.

use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::{action_button, date_weekday_time, icon_only_button};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::PurgeConfirm;
use gracevault_app::theme::{FONT_NUM, Palette, TEXT_BASE, TEXT_LG, TEXT_SM};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Purge confirmation (irreversible)
// ---------------------------------------------------------------------------

pub(super) fn render_purge(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    pc: &PurgeConfirm,
) -> AnyElement {
    let busy = pc.busy || app.model.is_busy();
    let height = if compact { 32. } else { 36. };

    let icon = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.))
        .rounded(px(18.))
        .bg(p.danger_soft)
        .border_1()
        .border_color(p.danger_border)
        .child(widgets::icon_el(IconName::Trash, 18., p.danger));
    let title = div()
        .flex_1()
        .min_w(px(0.))
        .text_size(px(TEXT_LG))
        .line_height(px(23.))
        .font_weight(FontWeight(650.))
        .text_color(p.text)
        .whitespace_normal()
        .child("彻底删除这份存档？");
    let close = icon_only_button(
        "purge-close",
        IconName::X,
        "取消彻底删除",
        p,
        28.,
        14.,
        !busy,
        cx.listener(|this, _, window, cx| this.act_purge_cancel(window, cx)),
    )
    .focusable()
    .tab_stop(!busy)
    .a11y_disabled(busy);
    let head = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .child(icon)
        .child(title)
        .child(close);

    let snapshot_block = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .text_size(px(TEXT_BASE))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .whitespace_normal()
                .child(format!("#{} · {}", pc.id, pc.title)),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
                .font_family(FONT_NUM)
                .text_color(p.text3)
                .whitespace_normal()
                .child(date_weekday_time(pc.created_at)),
        );

    let warning = div()
        .flex()
        .items_start()
        .gap(px(7.))
        .w_full()
        .child(
            div()
                .flex_shrink_0()
                .mt(px(2.))
                .child(widgets::icon_el(IconName::CircleAlert, 14., p.danger)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_SM))
                .line_height(px(18.6))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.danger)
                .whitespace_normal()
                .child("此操作不可恢复：将删除该存档、缩略图与相关备份数据，且不会进入回收站。"),
        );

    let cancel = action_button(
        "purge-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_purge_cancel(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .track_focus(&app.focus.purge_cancel)
    .tab_stop(!busy)
    .a11y_disabled(busy);
    let ok_label = if busy { "正在彻底删除…" } else { "彻底删除" };
    let ok = action_button(
        "purge-ok",
        ok_label,
        Some(IconName::Trash),
        ButtonVariant::DangerFill,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_purge_confirm(window, cx)),
    )
    .flex_grow(1.25)
    .flex_basis(px(0.))
    .track_focus(&app.focus.purge_ok)
    .tab_stop(!busy)
    .a11y_disabled(busy);

    let dialog = div()
        .id("purge-dialog")
        .role(Role::AlertDialog)
        .aria_label("彻底删除确认")
        .aria_description("此操作不可恢复：将删除该存档、缩略图与相关备份数据，且不会进入回收站。")
        .flex()
        .flex_col()
        .gap(px(14.))
        .w_full()
        .max_w(px(400.))
        .p(px(20.))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(snapshot_block)
        .child(warning)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(cancel)
                .child(ok),
        );

    scrim_layer("purge-layer", p, 24.)
        .child(dialog)
        .into_any_element()
}

