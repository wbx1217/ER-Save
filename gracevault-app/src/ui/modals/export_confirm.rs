//! Same-name export overwrite confirmation modal (US-56).

use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::action_button;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::ExportConfirmModal;
use gracevault_app::theme::{Palette, TEXT_BASE, TEXT_LG, TEXT_SM};
use gpui_kit::assets::IconName;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Batch 5 — US-56 same-name export overwrite confirmation
// ---------------------------------------------------------------------------

pub(super) fn render_export_confirm(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    confirm: &ExportConfirmModal,
) -> AnyElement {
    let height = if compact { 32. } else { 36. };
    let focus_color = p.focus_ring;
    let path_text = confirm.path.display().to_string();
    let body_text = format!("同名文件已存在：{path_text} 要覆盖导出副本吗？");
    let note_text = "只会替换目标导出副本；不会修改保险库或当前游戏存档。";

    let icon = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.))
        .rounded(px(18.))
        .bg(p.gold_soft)
        .border_1()
        .border_color(p.gold_border)
        .child(widgets::icon_el(IconName::TriangleAlert, 18., p.gold));
    let p_tip = *p;
    let close_x = action_button(
        "export-confirm-x",
        "×",
        None,
        ButtonVariant::Quiet,
        p,
        28.,
        true,
        cx.listener(|this, _, window, cx| this.act_export_confirm_cancel(window, cx)),
    )
    .aria_label("取消导出")
    .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
    .tooltip(move |_, cx| widgets::tooltip_view("关闭 (Esc)", &p_tip, cx))
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });
    let head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .flex_1()
                .min_w(px(0.))
                .child(icon)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(TEXT_LG))
                        .line_height(px(22.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("同名文件已存在"),
                ),
        )
        .child(close_x);
    let body = div()
        .id("export-confirm-body")
        .role(Role::Label)
        .aria_label(body_text.clone())
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .text_size(px(TEXT_BASE))
                .line_height(px(19.))
                .text_color(p.text)
                .whitespace_normal()
                .child(body_text.clone()),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(17.5))
                .text_color(p.text3)
                .whitespace_normal()
                .child(note_text),
        );
    let cancel = action_button(
        "export-confirm-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_export_confirm_cancel(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .aria_label("取消导出")
    .track_focus(&app.focus.export_cancel)
    .tab_stop(true);
    let ok = action_button(
        "export-confirm-ok",
        "覆盖并导出",
        None,
        ButtonVariant::Primary,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_export_confirm_overwrite(window, cx)),
    )
    .flex_grow(1.2)
    .flex_basis(px(0.))
    .aria_label("覆盖并导出")
    .track_focus(&app.focus.export_ok)
    .tab_stop(true);

    let dialog = div()
        .id("export-confirm-dialog")
        .role(Role::Dialog)
        .aria_label("同名文件已存在，要覆盖导出副本吗？")
        .aria_description("默认焦点在取消；Esc 或 × 只取消本次导出，不修改任何文件。覆盖并导出只替换目标导出副本。")
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 14. }))
        .w_full()
        .max_w(px(520.))
        .p(px(if compact { 16. } else { 18. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(body)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(cancel)
                .child(ok),
        );

    scrim_layer("export-confirm-layer", p, 24.)
        .child(dialog)
        .into_any_element()
}
