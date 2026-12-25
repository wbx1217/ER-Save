//! Window close-behavior confirmation modal (US-59).

use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::{action_button, icon_only_button};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{
    close_choice_label, close_confirm_body, close_confirm_title, close_remember_label, CloseChoice,
    CloseConfirmState,
};
use gracevault_app::theme::{Palette, TEXT_LG, TEXT_SM};
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Batch 4 — US-59 close confirmation
// ---------------------------------------------------------------------------

/// Compact mainstream close confirmation dialog: concise title + 1-line hint,
/// inline `记住我的选择` checkbox, and uniform action buttons (`直接退出` /
/// `最小化到托盘`, with `×` / Esc to cancel).
pub(super) fn render_close_confirm(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    confirm: CloseConfirmState,
) -> AnyElement {
    let height = if compact { 32. } else { 34. };
    let focus_color = p.focus_ring;
    let title_text = close_confirm_title().to_string();
    let body_text = close_confirm_body().to_string();
    let remember_label = close_remember_label().to_string();
    let remember = confirm.remember;

    let close_x = icon_only_button(
        "close-confirm-x",
        IconName::X,
        "取消 (Esc)",
        p,
        28.,
        14.,
        true,
        cx.listener(|this, _, window, cx| this.act_close_cancel(window, cx)),
    )
    .track_focus(&app.focus.close_cancel)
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
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title_text.clone()),
        )
        .child(close_x);

    let body = div()
        .text_size(px(TEXT_SM))
        .line_height(px(18.5))
        .text_color(p.text2)
        .whitespace_normal()
        .w_full()
        .child(body_text.clone());

    let check_box = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(15.))
        .rounded(px(4.))
        .border_1()
        .border_color(if remember { p.accent } else { p.line_strong })
        .bg(if remember { p.accent } else { p.surface })
        .when(remember, |d| {
            d.child(widgets::icon_el(IconName::Check, 10., p.on_accent))
        });
    let remember_row = div()
        .id("close-confirm-remember")
        .role(Role::CheckBox)
        .aria_label(remember_label.clone())
        .aria_description("勾选后记住本次选择，可在设置中修改。")
        .aria_toggled(if remember {
            Toggled::True
        } else {
            Toggled::False
        })
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(7.))
        .py(px(2.))
        .rounded(px(6.))
        .hover(move |s| s.text_color(p.text))
        .focus_visible(move |s| {
            s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
                .blur_radius(px(0.))
                .spread_radius(px(2.))])
        })
        .on_click(cx.listener(|this, _, window, cx| this.act_close_toggle_remember(window, cx)))
        .child(check_box)
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
                .text_color(p.text2)
                .child(remember_label.clone()),
        );

    let exit = action_button(
        "close-confirm-exit",
        close_choice_label(CloseChoice::Exit),
        None,
        ButtonVariant::DangerOutline,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_close_choice(CloseChoice::Exit, window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .aria_label("直接退出：结束法环存档管理")
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });

    let tray = action_button(
        "close-confirm-tray",
        close_choice_label(CloseChoice::MinimizeToTray),
        None,
        ButtonVariant::Primary,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| {
            this.act_close_choice(CloseChoice::MinimizeToTray, window, cx)
        }),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .aria_label("最小化到托盘：隐藏主窗口，后台继续运行")
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });

    let dialog = div()
        .id("close-confirm-dialog")
        .role(Role::Dialog)
        .aria_label(title_text)
        .aria_description(format!("{body_text} Esc 或 × 取消。"))
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 12. }))
        .w_full()
        .max_w(px(368.))
        .p(px(if compact { 16. } else { 18. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(body)
        .child(remember_row)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .pt(px(2.))
                .child(exit)
                .child(tray),
        );

    scrim_layer("close-confirm-layer", p, 24.)
        .on_click(cx.listener(|this, _, window, cx| this.act_close_cancel(window, cx)))
        .child(dialog)
        .into_any_element()
}

