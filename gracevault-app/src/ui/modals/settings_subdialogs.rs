//! Nested prune and unsaved-discard confirmation dialogs for Settings.

use super::settings::settings_busy;
use super::{dialog_shadow, nested_scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::action_button;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{SettingsModal, SettingsPreview};
use gracevault_app::theme::{Palette, TEXT_LG, TEXT_SM, TEXT_XS};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::*;

pub(super) fn render_prune_dialog(
    app: &mut GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    modal: &SettingsModal,
    preview: &SettingsPreview,
) -> AnyElement {
    let busy = settings_busy(app, modal);
    let height = if compact { 32. } else { 36. };
    let total = preview.total_prune;
    let title_text = format!("将永久删除 {total} 条旧自动存档");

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
        .child(widgets::icon_el(IconName::TriangleAlert, 18., p.danger));
    let head = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .whitespace_normal()
                .child(title_text.clone()),
        );

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(18.6))
                .text_color(p.text2)
                .whitespace_normal()
                .child("保存后会把超限的未收藏自动存档立即硬删除（不进回收站，不可撤销）："),
        );
    for (key, count) in &preview.prune_counts {
        let label = app
            .model
            .state
            .profiles
            .iter()
            .find(|pr| pr.steam_id == key.steam_id && pr.filename == key.filename)
            .map(|pr| format!("{}（{}）", pr.display_name, pr.filename))
            .unwrap_or_else(|| key.filename.clone());
        body = body.child(
            div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(4.))
                        .mt(px(7.))
                        .rounded(px(2.))
                        .bg(p.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(TEXT_SM))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .whitespace_normal()
                        .child(format!("{label}：{count} 条")),
                ),
        );
    }
    body = body.child(
        div()
            .text_size(px(TEXT_XS))
            .line_height(px(16.5))
            .text_color(p.text3)
            .whitespace_normal()
            .child("按当前“最多保留”上限计算，收藏存档不受影响。"),
    );

    let cancel = action_button(
        "prune-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_settings_prune_cancel(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .track_focus(&app.focus.prune_cancel)
    .tab_stop(!busy)
    .a11y_disabled(busy);
    let ok_label = if busy { "正在保存…" } else { "保存并清理" };
    let ok = action_button(
        "prune-ok",
        ok_label,
        None,
        ButtonVariant::DangerFill,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_settings_prune_confirm(window, cx)),
    )
    .flex_grow(1.25)
    .flex_basis(px(0.))
    .track_focus(&app.focus.prune_ok)
    .tab_stop(!busy)
    .a11y_disabled(busy);

    let dialog = div()
        .id("prune-dialog")
        .role(Role::AlertDialog)
        .aria_label(title_text)
        .aria_description(format!(
            "保存后会把超限的未收藏自动存档立即永久删除，不进回收站，不可撤销；共 {total} 条。收藏存档不受影响。"
        ))
        .flex()
        .flex_col()
        .gap(px(14.))
        .w_full()
        .max_w(px(380.))
        .p(px(18.))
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

    nested_scrim_layer("settings-prune-layer", p, 24.)
        .child(dialog)
        .into_any_element()
}

fn format_dirty_fields_summary(modal: &SettingsModal) -> String {
    let fields = modal.dirty_fields();
    if fields.is_empty() {
        return "当前有尚未保存的设置修改。继续编辑将保留草稿；放弃更改会关闭设置并丢弃这些修改。"
            .to_string();
    }
    let labels: Vec<&'static str> = fields.iter().map(|f| f.label()).collect();
    let list = if labels.len() <= 4 {
        labels.join("、")
    } else {
        format!("{} 等 {} 项设置", labels[..3].join("、"), labels.len())
    };
    format!("以下修改尚未保存：{list}。继续编辑将保留草稿；放弃更改将丢弃这些修改并关闭设置。")
}

pub(super) fn render_discard_dialog(
    app: &mut GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    modal: &SettingsModal,
) -> AnyElement {
    let busy = settings_busy(app, modal);
    let height = if compact { 32. } else { 36. };
    let body_text = format_dirty_fields_summary(modal);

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
    let head = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .whitespace_normal()
                .child("放弃未保存的修改？"),
        );

    let body = div()
        .text_size(px(TEXT_SM))
        .line_height(px(18.6))
        .text_color(p.text2)
        .whitespace_normal()
        .child(body_text.clone());

    let keep = action_button(
        "discard-cancel",
        "继续编辑",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_settings_discard_cancel(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .track_focus(&app.focus.discard_cancel)
    .tab_stop(!busy)
    .a11y_disabled(busy);
    let discard = action_button(
        "discard-ok",
        "放弃更改",
        None,
        ButtonVariant::DangerFill,
        p,
        height,
        !busy,
        cx.listener(|this, _, window, cx| this.act_settings_discard_confirm(window, cx)),
    )
    .flex_grow(1.25)
    .flex_basis(px(0.))
    .track_focus(&app.focus.discard_ok)
    .tab_stop(!busy)
    .a11y_disabled(busy);

    let dialog = div()
        .id("discard-dialog")
        .role(Role::AlertDialog)
        .aria_label("放弃未保存的修改")
        .aria_description(body_text)
        .flex()
        .flex_col()
        .gap(px(14.))
        .w_full()
        .max_w(px(360.))
        .p(px(18.))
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
                .child(keep)
                .child(discard),
        );

    nested_scrim_layer("settings-discard-layer", p, 24.)
        .child(dialog)
        .into_any_element()
}

