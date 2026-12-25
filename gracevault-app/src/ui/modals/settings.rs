//! Settings dialog: two-column category rail (常规 / 快捷键 / 存储) with grouped cards.

use super::settings_storage::render_storage_tab;
use super::settings_subdialogs::{render_discard_dialog, render_prune_dialog};
use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::{action_button, icon_only_button};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{Busy, HotkeyField, SettingsModal, CLOSE_BEHAVIOR_CHOICES};
use gracevault_app::theme::{FONT_NUM, Palette, TEXT_BASE, TEXT_SM, TEXT_XL, TEXT_XS, ThemeChoice};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const SETTINGS_TABS: [(u8, &'static str, IconName); 3] = [
    (0, "常规", IconName::SlidersHorizontal),
    (1, "快捷键", IconName::Layers),
    (2, "存储", IconName::FolderOpen),
];

pub(super) fn render_settings(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    modal: &SettingsModal,
) -> AnyElement {
    let has_child = modal.confirm_prune.is_some() || modal.confirm_discard;
    let layer = render_settings_dialog(app, window, cx, p, compact, modal, has_child);
    if let Some(preview) = modal.confirm_prune.as_ref() {
        return layer
            .child(render_prune_dialog(app, cx, p, compact, modal, preview))
            .into_any_element();
    }
    if modal.confirm_discard {
        return layer
            .child(render_discard_dialog(app, cx, p, compact, modal))
            .into_any_element();
    }
    layer.into_any_element()
}

pub(super) fn settings_busy(app: &GraceApp, modal: &SettingsModal) -> bool {
    modal.busy || app.model.is_busy()
}

fn pill_switch(
    id: &'static str,
    aria_label: String,
    checked: bool,
    locked: bool,
    p: &Palette,
    focus: Option<&FocusHandle>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let focus_ring_color = p.focus_ring;
    let thumb_shadow = BoxShadow::new(px(0.), px(1.), p.shadow_thumb.into()).blur_radius(px(2.));
    let mut el = div()
        .id(id)
        .role(Role::Switch)
        .aria_label(aria_label)
        .aria_toggled(if checked { Toggled::True } else { Toggled::False })
        .flex()
        .items_center()
        .flex_shrink_0()
        .w(px(38.))
        .h(px(22.))
        .p(px(2.))
        .rounded(px(11.))
        .bg(if checked { p.accent } else { p.line_strong })
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .when(!locked, |d| {
            d.cursor_pointer()
                .hover(|s| s.opacity(0.9))
                .on_click(on_click)
        })
        .when(locked, |d| d.opacity(0.55).cursor_default())
        .focus_visible(move |s| {
            s.shadow(vec![
                BoxShadow::new(px(0.), px(0.), focus_ring_color.into()).spread_radius(px(2.5)),
            ])
        })
        .child(
            div()
                .size(px(18.))
                .rounded(px(9.))
                .bg(p.surface)
                .shadow(vec![thumb_shadow]),
        );
    el = if let Some(handle) = focus {
        el.track_focus(handle).tab_stop(!locked)
    } else {
        el.focusable().tab_stop(!locked)
    };
    el.a11y_disabled(locked).into_any_element()
}

fn section_heading(title: &'static str, p: &Palette) -> Div {
    div()
        .text_size(px(TEXT_SM))
        .line_height(px(18.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text2)
        .child(title)
}

fn grouped_card(p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .overflow_hidden()
}

fn row_title_col(title: &'static str, subtitle: &'static str, p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .flex_1()
        .min_w(px(0.))
        .child(
            div()
                .text_size(px(TEXT_BASE))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title),
        )
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(16.))
                .text_color(p.text3)
                .whitespace_normal()
                .child(subtitle),
        )
}

pub(super) fn render_settings_dialog(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    modal: &SettingsModal,
    occluded_by_child: bool,
) -> Stateful<Div> {
    let busy = settings_busy(app, modal);
    let capturing: Option<HotkeyField> = app.model.state.hotkey_capture;
    let capture_error: Option<String> = app.model.state.hotkey_capture_error.clone();
    let locked = busy || capturing.is_some() || occluded_by_child || app.game_path_browsing;
    let viewport_h = f32::from(window.viewport_size().height);
    let dialog_h = (viewport_h - 48.).clamp(360., 560.);
    let dirty = modal.is_dirty();
    let btn_h = if compact { 30. } else { 32. };
    let row_btn_h = if compact { 26. } else { 28. };
    let active_tab = if capturing.is_some() || capture_error.is_some() {
        1
    } else {
        app.settings_tab.min(2)
    };

    // ------------------------------------------------------------------
    // Left navigation rail
    // ------------------------------------------------------------------
    let mut rail_items = div().flex().flex_col().gap(px(2.)).w_full();
    for (idx, label, icon) in SETTINGS_TABS {
        let selected = active_tab == idx;
        let item = div()
            .id(format!("settings-tab-{idx}"))
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .h(px(32.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(if selected { p.nav_active } else { p.chrome })
            .text_size(px(TEXT_SM))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if selected { p.text } else { p.text2 })
            .when(!locked && !selected, |d| {
                d.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover(move |s| s.bg(p.nav_hover).text_color(p.text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_settings_tab(idx, window, cx)
                    }))
            })
            .when(selected && !locked, |d| {
                d.cursor_default().focusable().tab_stop(true)
            })
            .when(locked, |d| d.opacity(0.6).cursor_default())
            .child(widgets::icon_el(
                icon,
                14.,
                if selected { p.accent_ink } else { p.text3 },
            ))
            .child(label)
            .a11y_disabled(locked);
        rail_items = rail_items.child(item);
    }

    let open_log_rail = div()
        .id("settings-open-log")
        .role(Role::Button)
        .aria_label("打开日志位置")
        .flex()
        .items_center()
        .gap(px(7.))
        .w_full()
        .h(px(28.))
        .px(px(10.))
        .rounded(px(7.))
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text3)
        .when(!locked, |d| {
            d.cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover(move |s| s.bg(p.nav_hover).text_color(p.text))
                .on_click(cx.listener(|this, _, window, cx| this.act_open_log_location(window, cx)))
        })
        .when(locked, |d| d.opacity(0.55).cursor_default())
        .child(widgets::icon_el(IconName::FolderOpen, 13., p.text3))
        .child("打开日志目录")
        .a11y_disabled(locked);

    let left_rail = div()
        .id("settings-rail")
        .flex()
        .flex_col()
        .justify_between()
        .w(px(if compact { 140. } else { 164. }))
        .h_full()
        .flex_shrink_0()
        .bg(p.chrome)
        .rounded_tl(px(11.))
        .rounded_bl(px(11.))
        .border_r_1()
        .border_color(p.line)
        .p(px(12.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .px(px(10.))
                        .pt(px(2.))
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text3)
                        .child("设置"),
                )
                .child(rail_items),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .pt(px(8.))
                .border_t_1()
                .border_color(p.line)
                .w_full()
                .child(open_log_rail)
                .child(
                    div()
                        .px(px(10.))
                        .text_size(px(TEXT_XS))
                        .font_family(FONT_NUM)
                        .text_color(p.text3)
                        .child(format!("ER-Save v{}", env!("CARGO_PKG_VERSION"))),
                ),
        );

    // ------------------------------------------------------------------
    // Right pane header
    // ------------------------------------------------------------------
    let tab_title = SETTINGS_TABS[active_tab as usize].1;
    let mut header = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .px(px(if compact { 16. } else { 22. }))
        .pt(px(if compact { 14. } else { 18. }))
        .pb(px(10.))
        .child(
            div()
                .text_size(px(TEXT_XL))
                .line_height(px(24.))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .child(tab_title),
        );
    if dirty {
        header = header.child(
            div()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(6.))
                .bg(p.accent_soft)
                .text_size(px(TEXT_XS))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent_ink)
                .child("未保存"),
        );
    }
    if let Some(field) = capturing {
        header = header.child(
            div()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(6.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .text_size(px(TEXT_XS))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.gold)
                .child(format!("捕获中：{}", field.label())),
        );
    }
    header = header.child(div().flex_1()).child(
        icon_only_button(
            "settings-close",
            IconName::X,
            "关闭设置",
            p,
            28.,
            14.,
            !locked,
            cx.listener(|this, _, window, cx| this.act_settings_close(window, cx)),
        )
        .track_focus(&app.focus.settings_close)
        .tab_stop(!locked)
        .a11y_disabled(locked),
    );

    // ------------------------------------------------------------------
    // Right pane body (by active tab)
    // ------------------------------------------------------------------
    let tab_body = match active_tab {
        0 => render_general_tab(app, window, cx, p, modal, locked, compact, row_btn_h),
        1 => render_hotkeys_tab(cx, p, modal, capturing, locked, row_btn_h),
        _ => {
            let cleaning = app.model.state.busy == Busy::CleaningExpired;
            render_storage_tab(cx, p, modal, locked, cleaning, row_btn_h)
        }
    };

    // ------------------------------------------------------------------
    // Pinned errors (above footer, outside scroll)
    // ------------------------------------------------------------------
    let errors_block = if !modal.errors.is_empty() {
        let mut err_col = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.danger)
                    .child("保存失败"),
            );
        for err in &modal.errors {
            err_col = err_col.child(
                div()
                    .text_size(px(TEXT_XS))
                    .line_height(px(16.))
                    .text_color(p.danger)
                    .whitespace_normal()
                    .child(err.clone()),
            );
        }
        Some(
            div()
                .id("settings-errors")
                .role(Role::Alert)
                .aria_label(format!("保存失败：{}", modal.errors.join("；")))
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(p.danger_soft)
                .border_1()
                .border_color(p.danger_border)
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.))
                        .child(widgets::icon_el(IconName::CircleAlert, 13., p.danger)),
                )
                .child(err_col),
        )
    } else {
        None
    };

    let capture_error_block = capture_error.as_ref().map(|err| {
        div()
            .id("hotkey-capture-error")
            .role(Role::Alert)
            .aria_label(format!("快捷键不可用：{err}"))
            .flex()
            .items_start()
            .gap(px(6.))
            .w_full()
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(p.danger_soft)
            .border_1()
            .border_color(p.danger_border)
            .child(widgets::icon_el(IconName::CircleAlert, 13., p.danger))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(TEXT_XS))
                    .line_height(px(16.))
                    .text_color(p.danger)
                    .whitespace_normal()
                    .child(format!("快捷键不可用：{err}")),
            )
    });

    // ------------------------------------------------------------------
    // Footer
    // ------------------------------------------------------------------
    let cancel = widgets::button(
        "settings-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_settings_close(window, cx)),
    )
    .track_focus(&app.focus.settings_cancel)
    .tab_stop(!locked)
    .a11y_disabled(locked);
    let save_enabled = !locked && dirty;
    let save_label = if app.model.state.busy == Busy::ApplyingSettings {
        "正在保存…"
    } else {
        "保存"
    };
    let save = widgets::button(
        "settings-save",
        save_label,
        None,
        ButtonVariant::Primary,
        p,
        btn_h,
        save_enabled,
        cx.listener(|this, _, window, cx| this.act_settings_save(window, cx)),
    )
    .track_focus(&app.focus.settings_save)
    .tab_stop(save_enabled)
    .a11y_disabled(!save_enabled);

    let pad_x = if compact { 16. } else { 22. };
    let scroll = div()
        .id("settings-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_y_scroll()
        .px(px(pad_x))
        .pb(px(16.))
        .child(tab_body);

    let mut right_pane = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .child(header)
        .child(scroll);

    if errors_block.is_some() || capture_error_block.is_some() {
        right_pane = right_pane.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .px(px(pad_x))
                .pb(px(10.))
                .when_some(errors_block, |d, el| d.child(el))
                .when_some(capture_error_block, |d, el| d.child(el)),
        );
    }

    let footer = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(8.))
        .w_full()
        .px(px(pad_x))
        .py(px(11.))
        .border_t_1()
        .border_color(p.line)
        .child(cancel)
        .child(save);
    right_pane = right_pane.child(footer);

    let dialog = div()
        .id("settings-dialog")
        .role(Role::Dialog)
        .aria_label("设置")
        .aria_description("自动备份、应用行为、游戏启动路径、全局快捷键与存储管理。")
        .flex()
        .flex_row()
        .w_full()
        .max_w(px(if compact { 640. } else { 740. }))
        .h(px(dialog_h))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .overflow_hidden()
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(left_rail)
        .child(right_pane);

    scrim_layer("settings-layer", p, 24.)
        .when(!locked, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.act_settings_escape(window, cx)))
        })
        .child(dialog)
}

#[allow(clippy::too_many_arguments)]
fn render_general_tab(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    modal: &SettingsModal,
    locked: bool,
    compact: bool,
    row_btn_h: f32,
) -> Div {
    let auto_on = modal.draft.auto_backup_enabled;
    let auto_switch = pill_switch(
        "settings-auto-toggle",
        format!("自动备份：{}", if auto_on { "已开启" } else { "已关闭" }),
        auto_on,
        locked,
        p,
        Some(&app.focus.settings_toggle),
        cx.listener(|this, _, window, cx| this.act_settings_auto_toggle(window, cx)),
    );

    let line_c = p.line;
    let surf = p.surface;
    let txt = p.text;
    let hover_bg = p.hover;
    let step = |id: &'static str, glyph: &'static str, label: &'static str, delta: i64, is_interval: bool| {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .focusable()
            .tab_stop(!locked)
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(line_c)
            .bg(surf)
            .text_color(txt)
            .text_size(px(TEXT_BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .when(!locked, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(|s| s.opacity(0.75))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_interval {
                            this.act_settings_step_interval(delta, window, cx);
                        } else {
                            this.act_settings_step_max_keep(delta, window, cx);
                        }
                    }))
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .child(glyph)
            .a11y_disabled(locked)
    };

    let interval_focused = app.interval_input.read(cx).focus_handle(cx).is_focused(window);
    let max_keep_focused = app.max_keep_input.read(cx).focus_handle(cx).is_focused(window);
    let numeric_box = |id: &'static str,
                       aria: &'static str,
                       unit: &'static str,
                       entity: &Entity<gpui_kit::component::input::InputState>,
                       focused: bool| {
        let ring = p.focus_ring;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(4.))
            .w(px(94.))
            .h(px(26.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(p.field)
            .border_1()
            .border_color(if focused { p.accent } else { p.line })
            .when(focused, move |d| {
                d.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), ring.into()).spread_radius(px(2.)),
                ])
            })
            .child(
                Input::new(entity)
                    .appearance(false)
                    .bordered(false)
                    .aria_label(aria)
                    .font_family(FONT_NUM)
                    .text_color(p.text)
                    .text_size(px(TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(20.)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(TEXT_XS))
                    .text_color(p.text3)
                    .child(unit),
            )
    };

    let preset_chip = |id: String,
                       label: String,
                       active: bool,
                       val: u32,
                       is_interval: bool,
                       cx: &Context<GraceApp>| {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .flex_shrink_0()
            .px(px(7.))
            .py(px(2.))
            .rounded(px(5.))
            .bg(if active { p.accent_soft } else { p.surface })
            .text_size(px(TEXT_XS))
            .font_family(FONT_NUM)
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active { p.accent_ink } else { p.text3 })
            .when(!locked, |d| {
                d.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover(move |s| {
                        s.bg(if active { p.accent_soft2 } else { p.hover })
                            .text_color(if active { p.accent_ink } else { p.text })
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_interval {
                            this.act_settings_set_interval(val, window, cx);
                        } else {
                            this.act_settings_set_max_keep(val, window, cx);
                        }
                    }))
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .child(label)
            .a11y_disabled(locked)
    };

    let mut interval_presets = div().flex().items_center().gap(px(4.));
    for m in [5u32, 10, 15, 30] {
        interval_presets = interval_presets.child(preset_chip(
            format!("interval-preset-{m}"),
            format!("{m}m"),
            modal.draft.interval_minutes == m,
            m,
            true,
            cx,
        ));
    }
    let mut max_keep_presets = div().flex().items_center().gap(px(4.));
    for k in [15u32, 30, 50, 100] {
        max_keep_presets = max_keep_presets.child(preset_chip(
            format!("maxkeep-preset-{k}"),
            format!("{k}"),
            modal.draft.max_keep == k,
            k,
            false,
            cx,
        ));
    }

    let backup_card = grouped_card(p)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.))
                .px(px(14.))
                .py(px(11.))
                .child(row_title_col(
                    "自动备份",
                    "进出游戏与定时自动保存，不影响收藏",
                    p,
                ))
                .child(auto_switch),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .px(px(14.))
                .py(px(10.))
                .border_t_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .id("interval-value")
                                .role(Role::Label)
                                .aria_label(format!(
                                    "备份间隔：{} 分钟",
                                    modal.draft.interval_minutes
                                ))
                                .aria_value(format!("{} 分钟", modal.draft.interval_minutes))
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(TEXT_BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .child("备份间隔"),
                                )
                                .child(
                                    div()
                                        .text_size(px(TEXT_XS))
                                        .text_color(p.text3)
                                        .child("范围 1–180 分钟"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(numeric_box(
                                    "interval-input-wrap",
                                    "备份间隔分钟数",
                                    "分钟",
                                    &app.interval_input,
                                    interval_focused,
                                ))
                                .child(step("interval-dec", "−", "减少备份间隔", -1, true))
                                .child(step("interval-inc", "+", "增加备份间隔", 1, true)),
                        ),
                )
                .child(interval_presets),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .px(px(14.))
                .py(px(10.))
                .border_t_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .id("maxkeep-value")
                                .role(Role::Label)
                                .aria_label(format!("最多保留：{} 条", modal.draft.max_keep))
                                .aria_value(format!("{} 条", modal.draft.max_keep))
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(TEXT_BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .child("最多保留"),
                                )
                                .child(
                                    div()
                                        .text_size(px(TEXT_XS))
                                        .text_color(p.text3)
                                        .child("超限自动清理旧未收藏自动存档"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(numeric_box(
                                    "maxkeep-input-wrap",
                                    "最多保留条数",
                                    "条",
                                    &app.max_keep_input,
                                    max_keep_focused,
                                ))
                                .child(step("maxkeep-dec", "−", "减少最多保留", -1, false))
                                .child(step("maxkeep-inc", "+", "增加最多保留", 1, false)),
                        ),
                )
                .child(max_keep_presets),
        );

    // --- App behavior group: Segmented close behavior + Autostart switch ---
    let close_behavior = modal.draft.close_behavior.clone();
    let thumb_shadow = BoxShadow::new(px(0.), px(1.), p.shadow_thumb.into()).blur_radius(px(2.));
    let mut close_seg = div()
        .id("settings-close-behavior")
        .role(Role::RadioGroup)
        .aria_label("关闭主窗口")
        .flex()
        .items_center()
        .flex_shrink_0()
        .p(px(2.))
        .rounded(px(999.))
        .bg(p.seg_bg)
        .border_1()
        .border_color(p.line);
    for (value, full_label) in CLOSE_BEHAVIOR_CHOICES {
        let short_label = match value {
            "ask" => "询问",
            "tray" => "托盘",
            "exit" => "退出",
            _ => full_label,
        };
        let selected = close_behavior == value;
        let value_static: &'static str = value;
        let seg_btn = div()
            .id(format!("settings-close-{value}"))
            .role(Role::RadioButton)
            .aria_label(format!(
                "关闭主窗口：{}{}",
                full_label,
                if selected { "（已选中）" } else { "" }
            ))
            .aria_selected(selected)
            .flex()
            .items_center()
            .justify_center()
            .h(px(24.))
            .px(px(11.))
            .rounded(px(999.))
            .text_size(px(TEXT_XS))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if selected { p.text } else { p.text3 })
            .when(selected, |d| {
                d.bg(p.seg_thumb).shadow(vec![thumb_shadow.clone()])
            })
            .when(!locked && !selected, |d| {
                d.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover(move |s| s.text_color(p.text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_settings_close_behavior(value_static, window, cx)
                    }))
            })
            .when(!locked && selected, |d| {
                d.cursor_default().focusable().tab_stop(true)
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .child(short_label)
            .a11y_disabled(locked);
        close_seg = close_seg.child(seg_btn);
    }

    let auto_start_on = modal.draft.auto_start;
    let autostart_switch = pill_switch(
        "settings-autostart-toggle",
        format!("开机自启：{}", if auto_start_on { "已开启" } else { "已关闭" }),
        auto_start_on,
        locked,
        p,
        None,
        cx.listener(|this, _, window, cx| this.act_settings_auto_start_toggle(window, cx)),
    );

    let theme_choice = app.theme_choice;
    let mut theme_seg = div()
        .id("settings-theme-seg")
        .role(Role::RadioGroup)
        .aria_label("外观模式")
        .flex()
        .items_center()
        .flex_shrink_0()
        .p(px(2.))
        .rounded(px(999.))
        .bg(p.seg_bg)
        .border_1()
        .border_color(p.line);
    for (choice, icon, label) in [
        (ThemeChoice::System, IconName::Monitor, "系统"),
        (ThemeChoice::Light, IconName::Sun, "浅色"),
        (ThemeChoice::Dark, IconName::Moon, "深色"),
    ] {
        let selected = theme_choice == choice;
        let seg_btn = div()
            .id(format!("settings-theme-{}", choice.as_str()))
            .role(Role::RadioButton)
            .aria_label(format!(
                "外观模式：{}{}",
                choice.label(),
                if selected { "（已选中）" } else { "" }
            ))
            .aria_selected(selected)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .h(px(24.))
            .px(px(9.))
            .rounded(px(999.))
            .text_size(px(TEXT_XS))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if selected { p.text } else { p.text3 })
            .when(selected, |d| {
                d.bg(p.seg_thumb).shadow(vec![thumb_shadow.clone()])
            })
            .when(!locked && !selected, |d| {
                d.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover(move |s| s.text_color(p.text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_theme(choice, window, cx)
                    }))
            })
            .when(!locked && selected, |d| {
                d.cursor_default().focusable().tab_stop(true)
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .child(widgets::icon_el(
                icon,
                12.,
                if selected { p.accent_ink } else { p.text3 },
            ))
            .child(label)
            .a11y_disabled(locked);
        theme_seg = theme_seg.child(seg_btn);
    }

    let app_card = grouped_card(p)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.))
                .px(px(14.))
                .py(px(11.))
                .child(row_title_col("外观模式", "切换浅色、深色或跟随系统，即时生效", p))
                .child(theme_seg),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.))
                .px(px(14.))
                .py(px(11.))
                .border_t_1()
                .border_color(p.line)
                .child(row_title_col("关闭主窗口", "点击关闭按钮时的默认行为", p))
                .child(close_seg),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.))
                .px(px(14.))
                .py(px(11.))
                .border_t_1()
                .border_color(p.line)
                .child(row_title_col("开机自启", "登录 Windows 后自动运行", p))
                .child(autostart_switch),
        );

    // --- Game launch path group (unified all-profiles configurator when profiles exist) ---
    let launch_section: AnyElement = if !app.model.state.profiles.is_empty() {
        super::profile_menu::render_all_profile_launch_rows(app, cx, p, locked, row_btn_h)
            .into_any_element()
    } else {
        let focus_ring_color = p.focus_ring;
        let game_path_focused = app.game_path_input.read(cx).focus_handle(cx).is_focused(window);
        let game_path_field = div()
            .id("settings-game-path-field")
            .flex()
            .items_center()
            .gap(px(7.))
            .w_full()
            .h(px(if compact { 30. } else { 32. }))
            .px(px(9.))
            .rounded(px(7.))
            .bg(p.field)
            .border_1()
            .border_color(if game_path_focused { p.accent } else { p.line })
            .when(game_path_focused, move |d| {
                d.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), focus_ring_color.into()).spread_radius(px(2.)),
                ])
            })
            .child(widgets::icon_el(IconName::FolderOpen, 13., p.text3))
            .child(
                Input::new(&app.game_path_input)
                    .appearance(false)
                    .bordered(false)
                    .aria_label("游戏启动路径")
                    .text_color(p.text)
                    .text_size(px(TEXT_SM))
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(if compact { 24. } else { 26. })),
            );

        grouped_card(p)
            .child(
                div()
                    .id("settings-game-path")
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(11.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(row_title_col("启动路径", "留空自动探测 Steam 版法环", p))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .flex_shrink_0()
                                    .child(
                                        widgets::button(
                                            "settings-game-path-browse",
                                            "浏览",
                                            None,
                                            ButtonVariant::Soft,
                                            p,
                                            row_btn_h,
                                            !locked,
                                            cx.listener(|this, _, window, cx| {
                                                this.act_settings_browse_game_path(window, cx)
                                            }),
                                        )
                                        .focusable()
                                        .tab_stop(!locked)
                                        .a11y_disabled(locked),
                                    )
                                    .child(
                                        widgets::button(
                                            "settings-game-path-detect",
                                            "探测",
                                            None,
                                            ButtonVariant::Soft,
                                            p,
                                            row_btn_h,
                                            !locked,
                                            cx.listener(|this, _, window, cx| {
                                                this.act_settings_detect_game_path(window, cx)
                                            }),
                                        )
                                        .focusable()
                                        .tab_stop(!locked)
                                        .a11y_disabled(locked),
                                    )
                                    .child(
                                        widgets::button(
                                            "settings-game-path-clear",
                                            "清空",
                                            None,
                                            ButtonVariant::Quiet,
                                            p,
                                            row_btn_h,
                                            !locked,
                                            cx.listener(|this, _, window, cx| {
                                                this.act_settings_clear_game_path(window, cx)
                                            }),
                                        )
                                        .focusable()
                                        .tab_stop(!locked)
                                        .a11y_disabled(locked),
                                    ),
                            ),
                    )
                    .child(game_path_field),
            )
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(section_heading("自动备份", p))
                .child(backup_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(section_heading("应用", p))
                .child(app_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(section_heading("游戏路径", p))
                .child(launch_section),
        )
}

fn render_hotkeys_tab(
    cx: &mut Context<GraceApp>,
    p: &Palette,
    modal: &SettingsModal,
    capturing: Option<HotkeyField>,
    locked: bool,
    row_btn_h: f32,
) -> Div {
    let mut card = grouped_card(p);
    for (idx, field) in HotkeyField::ALL.iter().copied().enumerate() {
        let value = field.value(&modal.draft).to_string();
        let is_capturing = capturing == Some(field);
        let mut right = div().flex().items_center().gap(px(6.)).flex_shrink_0();
        if is_capturing {
            right = right
                .child(
                    div()
                        .id(format!("hotkey-prompt-{}", field.index()))
                        .role(Role::Status)
                        .aria_label(format!("正在捕获{}快捷键，按 Esc 取消", field.label()))
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.gold)
                        .whitespace_nowrap()
                        .child("请按下新快捷键…"),
                )
                .child(
                    action_button(
                        format!("hotkey-capture-cancel-{}", field.index()),
                        "取消",
                        None,
                        ButtonVariant::Quiet,
                        p,
                        row_btn_h,
                        true,
                        cx.listener(|this, _, window, cx| this.act_hotkey_cancel_capture(window, cx)),
                    )
                    .aria_label(format!("取消捕获{}快捷键", field.label()))
                    .focusable()
                    .tab_stop(true),
                );
        } else {
            right = right
                .child(
                    div()
                        .id(format!("hotkey-value-{}", field.index()))
                        .role(Role::Label)
                        .aria_label(format!("{}当前快捷键：{}", field.label(), value))
                        .aria_value(value.clone())
                        .h(px(row_btn_h))
                        .flex()
                        .items_center()
                        .px(px(10.))
                        .rounded(px(6.))
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.line)
                        .font_family(FONT_NUM)
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(value.clone()),
                )
                .child(
                    action_button(
                        format!("hotkey-modify-{}", field.index()),
                        "修改",
                        None,
                        ButtonVariant::Soft,
                        p,
                        row_btn_h,
                        !locked,
                        cx.listener(move |this, _, window, cx| {
                            this.act_hotkey_begin(field, window, cx)
                        }),
                    )
                    .aria_label(format!("修改 {} 快捷键，当前 {}", field.label(), value))
                    .focusable()
                    .tab_stop(!locked)
                    .a11y_disabled(locked),
                );
        }

        let row = div()
            .id(format!("hotkey-row-{}", field.index()))
            .role(Role::Group)
            .aria_label(format!(
                "快捷键：{}，当前 {}",
                field.label(),
                if is_capturing { "捕获中" } else { value.as_str() }
            ))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .w_full()
            .px(px(14.))
            .py(px(10.))
            .when(idx > 0, |d| d.border_t_1().border_color(p.line))
            .when(is_capturing, |d| {
                d.bg(p.gold_soft)
                    .when(idx == 0, |d| d.rounded_tl(px(9.)).rounded_tr(px(9.)))
                    .when(idx + 1 == HotkeyField::ALL.len(), |d| {
                        d.rounded_bl(px(9.)).rounded_br(px(9.))
                    })
            })
            .child(
                div()
                    .text_size(px(TEXT_BASE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(field.label()),
            )
            .child(right);
        card = card.child(row);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .child(section_heading("全局快捷键", p))
                .child(
                    action_button(
                        "settings-shortcut-help",
                        "快捷键列表",
                        None,
                        ButtonVariant::Quiet,
                        p,
                        26.,
                        !locked,
                        cx.listener(|this, _, window, cx| this.act_shortcut_help_open(window, cx)),
                    )
                    .focusable()
                    .tab_stop(!locked)
                    .a11y_disabled(locked),
                ),
        )
        .child(card)
}
