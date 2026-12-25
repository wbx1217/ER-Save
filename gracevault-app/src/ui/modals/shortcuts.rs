//! Global & in-app shortcut help dialog (US-60).

use super::{dialog_shadow, nested_scrim_layer, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::action_button;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::HotkeyField;
use gracevault_app::theme::{Palette, TEXT_LG, TEXT_SM, TEXT_XS};
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Batch 4 — shortcut help (initial version; full settings page in B5)
// ---------------------------------------------------------------------------

/// Shortcut-help dialog: the four current bindings (persisted settings), the
/// F9 double-press rule (3 s) and the `?` availability rule. Opened from the
/// settings `快捷键帮助` button (on top of settings) or by `?` on the main
/// window (the app only calls `open_shortcut_help` when no input/modal is
/// focused). `关闭` / Esc / × close it; the app restores focus to the trigger.
pub(super) fn render_shortcut_help(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    nested: bool,
) -> AnyElement {
    let height = if compact { 32. } else { 36. };
    let focus_color = p.focus_ring;
    let bindings = app.model.state.hotkey_bindings();

    let p_tip = *p;
    let close_x = action_button(
        "shortcut-help-x",
        "×",
        None,
        ButtonVariant::Quiet,
        p,
        28.,
        true,
        cx.listener(|this, _, window, cx| this.act_shortcut_help_close(window, cx)),
    )
    .aria_label("关闭快捷键帮助")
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
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child("快捷键帮助"),
        )
        .child(close_x);

    let mut rows = div().flex().flex_col().gap(px(5.)).w_full();
    let labels = [
        ("保存当前存档", "立即保存当前存档（不抢焦点）"),
        ("保存并收藏", "保存并星标收藏"),
        ("还原（3 秒内按两次）", "游戏内二次静默直接还原，非游戏内打开确认页"),
        ("显示/隐藏窗口", "保留窗口内容、选中项与搜索词"),
    ];
    for (i, field) in HotkeyField::ALL.into_iter().enumerate() {
        let label = labels[i].0;
        let desc = labels[i].1;
        let value = bindings[field.index()].clone();
        rows = rows.child(
            div()
                .id(format!("shortcut-help-row-{}", field.index()))
                .role(Role::Group)
                .aria_label(format!("{label}：{value}，{desc}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(8.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(TEXT_SM))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_XS))
                                .line_height(px(15.))
                                .text_color(p.text3)
                                .whitespace_normal()
                                .child(desc),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .child(widgets::kbd(value, p, false)),
                ),
        );
    }

    let f9_note = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(p.accent_soft)
        .border_1()
        .border_color(p.selected_border)
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent_ink)
                .whitespace_normal()
                .child("F9 双击还原（3 秒）"),
        )
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(16.5))
                .text_color(p.text2)
                .whitespace_normal()
                .child("3 秒内连按两次 F9 还原当前档案的最新存档：游戏运行且窗口在后台时直接静默还原（自动建还原点保护，不切出游戏）；非游戏中或在应用前台时打开还原确认对比页。模态、输入或捕获态中忽略 F9。"),
        );

    let q_note = div()
        .text_size(px(TEXT_XS))
        .line_height(px(16.5))
        .text_color(p.text3)
        .whitespace_normal()
        .w_full()
        .child("按 ? 打开本帮助：仅主窗口非输入、非模态时生效；在输入框、备注编辑、热键捕获或对话框打开时不触发。Esc 或“关闭”返回；从设置打开时返回设置。");

    let close = action_button(
        "shortcut-help-close",
        "关闭",
        None,
        ButtonVariant::Primary,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_shortcut_help_close(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .track_focus(&app.focus.shortcut_help_close)
    .tab_stop(true);

    let dialog = div()
        .id("shortcut-help-dialog")
        .role(Role::Dialog)
        .aria_label("快捷键帮助")
        .aria_description("当前四个全局快捷键、F9 双击还原（3 秒）与 ? 帮助的可用条件；Esc 或关闭返回。")
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 14. }))
        .w_full()
        .max_w(px(480.))
        .p(px(if compact { 16. } else { 18. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(rows)
        .child(f9_note)
        .child(q_note)
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .w_full()
                .child(close),
        );

    let layer = if nested {
        nested_scrim_layer("shortcut-help-layer", p, 24.)
    } else {
        scrim_layer("shortcut-help-layer", p, 24.)
    };
    layer
        .on_click(cx.listener(|this, _, window, cx| this.act_shortcut_help_close(window, cx)))
        .child(dialog)
        .into_any_element()
}
