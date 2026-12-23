//! Full-window overlay modals: lightbox, irreversible purge confirmation, the
//! settings v2 dialog (with its nested prune / discard confirmations), the
//! close-behaviour confirmation (US-59) and the shortcut-help dialog (US-60).
//!
//! `render_overlays` is rendered as the last child of the window root (before
//! the toast), so the returned `absolute().inset_0()` layer covers the whole
//! window. Each dialog registers a GPUI focus trap keyed on its primary focus
//! handle; Esc handling stays in `GraceApp::handle_key`.

use crate::app::GraceApp;
use crate::ui::inspector::{
    action_button, date_weekday_time, format_bytes, icon_only_button,
};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::theme::{FONT_MONO, FONT_NUM, Palette};
use gracevault_app::model::{
    close_choice_label, close_confirm_body, close_confirm_title, close_remember_label, Busy,
    CloseChoice, CloseConfirmState, ExportConfirmModal, HotkeyField, JournalModal, LightboxState,
    PurgeConfirm, SettingsModal, SettingsPreview, VaultStorageStats, CLOSE_BEHAVIOR_CHOICES,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// Overlay / lightbox tokens from the review-5 CSS. `theme::Palette` does not
// carry the overlay-specific colours yet, so they live here (no other raw hex).
fn overlay_text() -> Rgba {
    rgb(0xFFFFFF)
}

fn overlay_text2() -> Rgba {
    rgba(0xFFFFFFB8) // 72 % white
}

fn overlay_control_bg() -> Rgba {
    rgba(0xFFFFFF24) // 14 % white
}

fn overlay_control_hover() -> Rgba {
    rgba(0xFFFFFF3D) // 24 % white
}

fn lightbox_bg() -> Rgba {
    rgb(0x000000)
}

fn lightbox_border() -> Rgba {
    rgba(0xFFFFFF1F) // 12 % white
}

fn transparent() -> Rgba {
    rgba(0xFFFFFF00)
}

fn dialog_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(10.), p.shadow_toast.into()).blur_radius(px(30.)),
        BoxShadow::new(px(0.), px(2.), p.shadow_toast.into()).blur_radius(px(6.)),
    ]
}

fn scrim_layer(id: &'static str, p: &Palette, pad: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(p.scrim)
        .occlude()
        .p(px(pad))
}

/// Lighter veil used for secondary dialogs stacked directly inside an existing
/// modal layer (e.g. discard / prune / shortcut-help over Settings), so the
/// underlying Settings modal remains clearly visible rather than blacked out.
fn nested_scrim_layer(id: &'static str, p: &Palette, pad: f32) -> Stateful<Div> {
    let veil = if p.dark {
        rgba(0x00000059)
    } else {
        rgba(0x14141642)
    };
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(veil)
        .occlude()
        .p(px(pad))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn render_overlays(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    _compact_w: bool,
    compact_h: bool,
) -> Option<AnyElement> {
    // Stack shortcut-help cleanly ON TOP of the settings modal when opened
    // from settings, attaching it directly inside `settings-layer` so the
    // underlying settings dialog never unmounts or loses scroll position.
    if app.model.state.shortcut_help_open {
        if let Some(modal) = app.model.state.settings_modal.clone() {
            let help = render_shortcut_help(app, window, cx, p, compact_h, true);
            return Some(
                render_settings_dialog(app, window, cx, p, compact_h, &modal, true)
                    .child(help)
                    .into_any_element(),
            );
        }
        return Some(render_shortcut_help(app, window, cx, p, compact_h, false));
    }
    if let Some(lb) = app.model.state.lightbox.clone() {
        return Some(render_lightbox(app, window, cx, p, compact_h, &lb));
    }
    if let Some(pc) = app.model.state.purge_confirm.clone() {
        return Some(render_purge(app, window, cx, p, compact_h, &pc));
    }
    if let Some(modal) = app.model.state.settings_modal.clone() {
        return Some(render_settings(app, window, cx, p, compact_h, &modal));
    }
    if app.model.state.profile_menu.open {
        return Some(render_profile_menu(app, cx, p, compact_h));
    }
    // US-59 close confirmation. The model only opens it when no other overlay
    // is showing, so it never has to be stacked above settings/lightbox.
    if let Some(confirm) = app.model.state.close_confirm {
        return Some(render_close_confirm(app, window, cx, p, compact_h, confirm));
    }
    // B5 (US-55): journal. Never stacked on other overlays by the model.
    if let Some(journal) = app.model.state.journal.clone() {
        return Some(render_journal(app, window, cx, p, compact_h, &journal));
    }
    // B5 (US-56): same-name export overwrite confirmation (topmost of the B5
    // dialogs; only opened from the export flow when no other overlay is up).
    if let Some(confirm) = app.model.state.export_confirm.clone() {
        return Some(render_export_confirm(app, window, cx, p, compact_h, &confirm));
    }
    None
}

fn render_profile_menu(
    app: &mut GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
) -> AnyElement {
    let profiles = app.model.state.profiles.clone();
    let active_key = app.model.state.active_key();
    let active = app.model.state.active_profile.clone();
    let menu = app.model.state.profile_menu.clone();
    let first_handle = app.focus.profile_first.clone();
    let height = if compact { 32. } else { 36. };
    let mut list = div().flex().flex_col().gap(px(4.)).w_full();
    if profiles.is_empty() {
        list = list.child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(p.text2)
                .child("未发现存档。请检查存档位置，或启动游戏后再试。"),
        );
    }
    for (pi, profile) in profiles.iter().enumerate() {
        let key = gracevault_app::model::ProfileKey::new(
            profile.steam_id.clone(),
            profile.filename.clone(),
        );
        let is_current = active_key.as_ref().is_some_and(|k| k == &key);
        let mut sub = if profile.on_disk {
            profile.filename.clone()
        } else {
            format!("仅在备份中 · {}", profile.filename)
        };
        if profile.is_readonly {
            sub.push_str(" · 只读");
        }
        let label = format!(
            "{}{}",
            if is_current { "当前档案：" } else { "" },
            profile.display_name
        );
        let key_for = key.clone();
        let row_btn = div()
            .id(("profile-row", pi))
            .role(Role::Button)
            .aria_label(format!("{}，{}", profile.display_name, sub))
            .focusable()
            .tab_stop(true)
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(if is_current { p.accent_soft } else { p.surface2 })
            .border_1()
            .border_color(if is_current { p.accent } else { p.line })
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.act_choose_profile(key_for.clone(), window, cx)
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text3)
                            .truncate()
                            .child(sub),
                    ),
            )
            .when(is_current, |d| {
                d.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(p.accent_ink)
                        .child("当前"),
                )
            });
        list = list.child(row_btn);
    }

    // Read-only (练 Boss) immediate command: real file attribute, not a draft.
    let (ro_label, ro_enabled, ro_desc) = match active.as_ref() {
        Some(profile) if profile.on_disk => (
            format!(
                "只读练 Boss：{}",
                if profile.is_readonly { "已开启" } else { "已关闭" }
            ),
            !menu.readonly_busy,
            "立即改写当前存档的真实只读属性；不进设置草稿，备份/还原仍可用。".to_string(),
        ),
        Some(_) => (
            "只读练 Boss：不可用".to_string(),
            false,
            "原文件丢失，重建后可设置".to_string(),
        ),
        None => (
            "只读练 Boss：不可用".to_string(),
            false,
            "没有可用档案".to_string(),
        ),
    };
    let ro = div()
        .id("readonly-toggle")
        .role(Role::Button)
        .aria_label(ro_label.clone())
        .aria_description(ro_desc.clone())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .w_full()
        .mt(px(8.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .when(ro_enabled, |d| {
            d.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .on_click(cx.listener(|this, _, window, cx| this.act_toggle_readonly(window, cx)))
        })
        .when(!ro_enabled, |d| d.opacity(0.6))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(ro_label),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(15.5))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child(ro_desc.clone()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active.as_ref().is_some_and(|pr| pr.is_readonly && pr.on_disk) {
                    p.accent_ink
                } else {
                    p.text2
                })
                .child(if active.as_ref().is_some_and(|pr| pr.is_readonly && pr.on_disk) {
                    "已开启"
                } else {
                    "已关闭"
                }),
        )
        .a11y_disabled(!ro_enabled);
    let err_line = menu.readonly_error.as_ref().map(|e| {
        div()
            .id("readonly-error")
            .role(Role::Alert)
            .aria_label(e.clone())
            .mt(px(6.))
            .text_size(px(11.))
            .text_color(p.danger)
            .whitespace_normal()
            .child(e.clone())
    });
    let close = action_button(
        "profile-menu-close",
        "关闭",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_close_profile_menu(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.));
    let col = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight(650.))
                        .text_color(p.text)
                        .child("切换档案"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(p.text3)
                        .child(format!("共 {} 个档案", profiles.len())),
                ),
        )
        .child(
            div()
                .id("profile-list")
                .role(Role::Group)
                .aria_label("档案列表")
                .flex()
                .flex_col()
                .gap(px(4.))
                .w_full()
                .child(list),
        )
        .child(ro)
        .when(err_line.is_some(), |d| d.child(err_line.unwrap()))
        .child(close);
    let dialog = div()
        .id("profile-dialog")
        .role(Role::Dialog)
        .aria_label("切换档案")
        .aria_description("选择当前档案；可即时设置只读练 Boss（不进设置草稿）。")
        .track_focus(&first_handle)
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .max_w(px(380.))
        .p(px(18.))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .child(col);
    scrim_layer("profile-layer", p, 24.)
        .on_click(cx.listener(|this, _, window, cx| this.act_close_profile_menu(window, cx)))
        .child(dialog)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Lightbox
// ---------------------------------------------------------------------------

fn render_lightbox(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    lb: &LightboxState,
) -> AnyElement {
    let viewport_w = f32::from(window.viewport_size().width);
    let viewport_h = f32::from(window.viewport_size().height);
    let pad_x = if compact { 34. } else { 48. };
    let pad_y = if compact { 22. } else { 34. };
    let dialog_w = (viewport_w - 2. * pad_x).clamp(240., 820.);
    let outer_h = viewport_h + 32.;
    let max_img_h = (outer_h.min(700.) - 150.).max(120.);
    let mut img_w = (dialog_w - 2.).max(200.);
    let mut img_h = img_w * 9. / 16.;
    if img_h > max_img_h {
        img_h = max_img_h;
        img_w = img_h * 16. / 9.;
    }

    let record = app.model.record(lb.snapshot_id).cloned();
    let meta = record
        .as_ref()
        .map(|r| date_weekday_time(r.created_at))
        .unwrap_or_else(|| lb.meta.clone());
    app.ensure_thumb(lb.snapshot_id);
    let image = app.image(lb.snapshot_id);

    let p_tip = *p;
    let close = div()
        .id("lightbox-close")
        .role(Role::Button)
        .aria_label("关闭预览")
        .aria_description("关闭大图")
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view("关闭 (Esc)", &p_tip, cx))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(if compact { 28. } else { 32. }))
        .rounded(px(16.))
        .border_2()
        .border_color(transparent())
        .bg(overlay_control_bg())
        .cursor_pointer()
        .hover(move |s| s.bg(overlay_control_hover()))
        .focus(move |s| s.border_color(overlay_text()))
        .track_focus(&app.focus.lightbox_close)
        .tab_stop(true)
        .child(widgets::icon_el(
            IconName::X,
            if compact { 14. } else { 16. },
            overlay_text(),
        ))
        .on_click(cx.listener(|this, _, window, cx| this.act_lightbox_close(window, cx)));

    let caption = div()
        .flex()
        .items_baseline()
        .gap(px(10.))
        .flex_1()
        .min_w(px(0.))
        .child(
            div()
                .min_w(px(0.))
                .text_size(px(13.5))
                .line_height(px(19.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(overlay_text())
                .whitespace_nowrap()
                .truncate()
                .child(lb.title.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.5))
                .line_height(px(17.))
                .font_family(FONT_NUM)
                .text_color(overlay_text2())
                .whitespace_nowrap()
                .child(meta),
        );

    let head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .w_full()
        .min_h(px(if compact { 28. } else { 32. }))
        .child(caption)
        .child(close);

    let figure_child: AnyElement = match image {
        Some(image) => img(image)
            .w(px(img_w))
            .h(px(img_h))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(img_w))
            .h(px(img_h))
            .text_size(px(12.))
            .text_color(overlay_text2())
            .child("预览图暂不可用")
            .into_any_element(),
    };
    let figure = div()
        .id("lightbox-figure")
        .role(Role::Image)
        .aria_label(format!("大图：{}", lb.title))
        .flex()
        .items_center()
        .justify_center()
        .w(px(img_w + 2.))
        .h(px(img_h + 2.))
        .flex_shrink_0()
        .rounded(px(12.))
        .border_1()
        .border_color(lightbox_border())
        .bg(lightbox_bg())
        .overflow_hidden()
        .shadow(vec![
            BoxShadow::new(px(0.), px(24.), rgba(0x00000099).into()).blur_radius(px(80.))
        ])
        .child(figure_child);

    let dialog = div()
        .id("lightbox-dialog")
        .role(Role::Dialog)
        .aria_label("游戏画面预览")
        .relative()
        .flex()
        .flex_col()
        .gap(px(if compact { 8. } else { 10. }))
        .w_full()
        .max_w(px(820.))
        .max_h(px((viewport_h - 2. * pad_y).max(120.)))
        // Clicks on the dialog / image / close must not bubble to the scrim.
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(div().flex().justify_center().w_full().child(figure));

    scrim_layer("lightbox-layer", p, 0.)
        .pt(px(pad_y))
        .pb(px(pad_y))
        .pl(px(pad_x))
        .pr(px(pad_x))
        .on_click(cx.listener(|this, _, window, cx| this.act_lightbox_close(window, cx)))
        .child(dialog)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Purge confirmation (irreversible)
// ---------------------------------------------------------------------------

fn render_purge(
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
        .text_size(px(17.))
        .line_height(px(23.))
        .font_weight(FontWeight(650.))
        .text_color(p.text)
        .whitespace_normal()
        .child("彻底删除这份快照？");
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
                .text_size(px(13.))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .whitespace_normal()
                .child(format!("#{} · {}", pc.id, pc.title)),
        )
        .child(
            div()
                .text_size(px(11.5))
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
                .text_size(px(12.))
                .line_height(px(18.6))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.danger)
                .whitespace_normal()
                .child("此操作不可恢复：将删除快照、缩略图与无引用的存档数据，且不会进入回收站。"),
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
        .aria_description("此操作不可恢复：将删除快照、缩略图与无引用的存档数据，且不会进入回收站。")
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

// ---------------------------------------------------------------------------
// Settings v0
// ---------------------------------------------------------------------------

fn render_settings(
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

fn settings_busy(app: &GraceApp, modal: &SettingsModal) -> bool {
    modal.busy || app.model.is_busy()
}

fn storage_breakdown_item(label: &'static str, value: String, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(11.5))
                .line_height(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text2)
                .whitespace_nowrap()
                .child(value),
        )
}

fn render_storage_metrics(stats: &VaultStorageStats, p: &Palette) -> Div {
    let total_disk = format_bytes(stats.total_disk_bytes());
    let raw_total = format_bytes(stats.raw_total_bytes);
    let savings = stats.savings_percent();
    let recycle_note = if stats.restore_point_count > 0 {
        format!(
            "回收站 {} 项 · 含 {} 个活跃还原点",
            stats.recycle_count, stats.restore_point_count
        )
    } else {
        format!("回收站 {} 项 · 无活跃还原点", stats.recycle_count)
    };

    let disk_sub_text = if stats.raw_total_bytes > 0 {
        format!("快照原始总计 {raw_total}")
    } else {
        "暂无快照数据".to_string()
    };

    let disk_tile = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .flex_1()
        .min_w(px(0.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.))
                .text_color(p.text3)
                .child("实际磁盘占用"),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(15.))
                .line_height(px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(total_disk),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.))
                .text_color(p.text3)
                .child(disk_sub_text),
        );

    let count_tile = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .flex_1()
        .min_w(px(0.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.))
                .text_color(p.text3)
                .child("快照与回收站"),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(15.))
                .line_height(px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(format!("活跃 {} 条", stats.active_count)),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.))
                .text_color(p.text3)
                .whitespace_normal()
                .child(recycle_note),
        );

    let mut blob_group = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(storage_breakdown_item(
            "压缩后快照",
            format_bytes(stats.stored_blob_bytes),
            p,
        ));
    if stats.raw_total_bytes > 0 {
        if savings > 0 {
            blob_group = blob_group.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(5.))
                    .bg(p.success_soft)
                    .border_1()
                    .border_color(p.success_border)
                    .font_family(FONT_NUM)
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.success)
                    .whitespace_nowrap()
                    .child(format!("快照压缩节省 {savings}%")),
            );
        } else {
            blob_group = blob_group.child(
                div()
                    .font_family(FONT_NUM)
                    .text_size(px(10.5))
                    .line_height(px(15.))
                    .text_color(p.text3)
                    .whitespace_nowrap()
                    .child("快照压缩节省 0%"),
            );
        }
    }

    let breakdown = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(12.))
        .gap_y(px(4.))
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .child(blob_group)
        .child(storage_breakdown_item(
            "缩略图",
            format_bytes(stats.thumb_bytes),
            p,
        ))
        .child(storage_breakdown_item(
            "索引",
            format_bytes(stats.index_bytes),
            p,
        ));

    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .flex()
                .items_stretch()
                .gap(px(6.))
                .w_full()
                .child(disk_tile)
                .child(count_tile),
        )
        .child(breakdown)
}

fn render_storage_card(
    cx: &mut Context<GraceApp>,
    p: &Palette,
    modal: &SettingsModal,
    locked: bool,
    cleaning: bool,
    row_btn_h: f32,
) -> Stateful<Div> {
    let mut head = div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("存储空间占用"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.5))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child("只读统计保险库内所有档案的快照、缩略图与索引占用，不影响存档与启动速度。"),
                ),
        );

    if modal.storage_stats_loading && modal.storage_stats.is_some() {
        head = head.child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .flex_shrink_0()
                .pt(px(2.))
                .child(widgets::icon_el(IconName::LoaderCircle, 12., p.text3))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(p.text3)
                        .child("刷新中…"),
                ),
        );
    }

    let mut card = div()
        .id("settings-storage")
        .role(Role::Group)
        .aria_label("存储空间占用")
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(head);

    if let Some(stats) = modal.storage_stats.as_ref() {
        card = card.child(render_storage_metrics(stats, p));
    } else if modal.storage_stats_loading {
        card = card.child(
            div()
                .id("settings-storage-loading")
                .role(Role::Status)
                .aria_label("正在统计保险库空间")
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .px(px(10.))
                .py(px(9.))
                .rounded(px(8.))
                .bg(p.surface)
                .border_1()
                .border_color(p.line)
                .child(widgets::icon_el(IconName::LoaderCircle, 13., p.text3))
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(p.text2)
                        .child("正在统计保险库空间…"),
                ),
        );
    }

    if let Some(err) = modal.storage_stats_error.as_ref() {
        let retry_enabled = !locked && !modal.storage_stats_loading;
        let retry = widgets::button(
            "settings-storage-retry",
            "重试",
            Some(IconName::RotateCcw),
            ButtonVariant::Quiet,
            p,
            row_btn_h,
            retry_enabled,
            cx.listener(|this, _, _, cx| {
                this.start_storage_stats_load(cx);
                cx.notify();
            }),
        )
        .focusable()
        .tab_stop(retry_enabled)
        .a11y_disabled(!retry_enabled);
        card = card.child(
            div()
                .id("settings-storage-error")
                .role(Role::Alert)
                .aria_label(format!("读取存储统计失败：{err}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(p.danger_soft)
                .border_1()
                .border_color(p.danger_border)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .flex_1()
                        .min_w(px(0.))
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
                                .text_size(px(11.5))
                                .line_height(px(17.))
                                .text_color(p.danger)
                                .whitespace_normal()
                                .child(err.clone()),
                        ),
                )
                .child(retry),
        );
    }

    let open_vault = widgets::button(
        "settings-open-vault",
        "打开保险库目录",
        Some(IconName::FolderOpen),
        ButtonVariant::Quiet,
        p,
        row_btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_open_vault_location(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);

    let cleanup_enabled = !locked && !modal.storage_stats_loading;
    let cleanup_label = if cleaning {
        "正在清理…"
    } else {
        "清理过期回收站"
    };
    let cleanup = widgets::button(
        "settings-cleanup-expired",
        cleanup_label,
        Some(IconName::Trash),
        ButtonVariant::Quiet,
        p,
        row_btn_h,
        cleanup_enabled,
        cx.listener(|this, _, window, cx| this.act_cleanup_expired_now(window, cx)),
    )
    .focusable()
    .tab_stop(cleanup_enabled)
    .a11y_disabled(!cleanup_enabled);

    card.child(
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_wrap()
            .w_full()
            .child(open_vault)
            .child(cleanup),
    )
}

fn render_settings_dialog(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    modal: &SettingsModal,
    occluded_by_child: bool,
) -> Stateful<Div> {
    let busy = settings_busy(app, modal);
    // US-60/82: while a hotkey row is capturing, or while a stacked child
    // dialog (discard / prune / shortcut-help) sits above settings, lock the
    // underlying controls so keyboard Tab and clicks stay on the top dialog.
    let capturing: Option<HotkeyField> = app.model.state.hotkey_capture;
    let capture_error: Option<String> = app.model.state.hotkey_capture_error.clone();
    let locked = busy || capturing.is_some() || occluded_by_child || app.game_path_browsing;
    let viewport_h = f32::from(window.viewport_size().height);
    let max_dialog_h = (viewport_h - 48.).max(300.);
    let dirty = modal.is_dirty();
    let on = modal.draft.sound_enabled;
    let height = if compact { 32. } else { 34. };

    let title = div()
        .text_size(px(17.))
        .line_height(px(23.))
        .font_weight(FontWeight(650.))
        .text_color(p.text)
        .child("设置");
    let mut header = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .child(title);
    if dirty {
        header = header.child(
            div()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(6.))
                .bg(p.accent_soft)
                .text_size(px(10.5))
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
                .text_size(px(10.5))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.gold)
                .child(format!("正在捕获：{}", field.label())),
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

    // Toggle switch 40×24, thumb 20×20, 2 px inset.
    let toggle = div()
        .id("settings-sound-toggle")
        .role(Role::Switch)
        .aria_label(format!(
            "提示音：{}",
            if on { "已开启" } else { "已关闭" }
        ))
        .aria_description("提示音")
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .flex()
        .items_center()
        .flex_shrink_0()
        .w(px(40.))
        .h(px(24.))
        .p(px(2.))
        .rounded(px(12.))
        .bg(if on { p.accent } else { p.line_strong })
        .when(on, |d| d.justify_end())
        .when(!on, |d| d.justify_start())
        .when(!locked, |d| {
            d.cursor_pointer()
                .hover(move |s| s.opacity(0.9))
                .active(|s| s.opacity(0.78))
                .on_click(cx.listener(|this, _, window, cx| this.act_sound_toggle(window, cx)))
        })
        .when(locked, |d| d.opacity(0.55).cursor_default())
        .track_focus(&app.focus.settings_toggle)
        .tab_stop(!locked)
        .focus(move |s| {
            s.shadow(vec![BoxShadow::new(px(0.), px(0.), p.focus_ring.into())
                .blur_radius(px(0.))
                .spread_radius(px(3.))])
        })
        .child(
            div()
                .size(px(20.))
                .rounded(px(10.))
                .bg(p.surface)
                .shadow(vec![BoxShadow::new(px(0.), px(1.), rgba(0x00000033).into())
                    .blur_radius(px(2.))]),
        )
        .a11y_disabled(locked);

    let card = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .w_full()
        .px(px(12.))
        .py(px(12.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("提示音"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.25))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child("手动保存或还原成功后播放短促提示音；自动备份与失败不响铃。"),
                ),
        )
        .child(toggle);

    let auto_on = modal.draft.auto_backup_enabled;
    let auto_toggle = div()
        .id("settings-auto-toggle")
        .role(Role::Button)
        .aria_label(format!("自动备份：{}", if auto_on { "已开启" } else { "已关闭" }))
        .focusable()
        .tab_stop(!locked)
        .px(px(9.))
        .py(px(5.))
        .rounded(px(7.))
        .border_1()
        .border_color(if auto_on { p.accent } else { p.line })
        .bg(if auto_on { p.accent_soft } else { p.surface })
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if auto_on { p.accent_ink } else { p.text2 })
        .when(!locked, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .active(|s| s.opacity(0.82))
                .on_click(cx.listener(|this, _, window, cx| this.act_settings_auto_toggle(window, cx)))
        })
        .when(locked, |d| d.opacity(0.55).cursor_default())
        .child(if auto_on { "已开启" } else { "已关闭" })
        .a11y_disabled(locked);
    let line_c = p.line;
    let surf = p.surface;
    let txt = p.text;
    let txt2 = p.text2;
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
            .text_size(px(15.))
            .when(!locked, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(|s| s.opacity(0.75))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_interval {
                            this.act_settings_step_interval(delta, cx);
                        } else {
                            this.act_settings_step_max_keep(delta, cx);
                        }
                    }))
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .child(glyph)
            .a11y_disabled(locked)
    };
    let num_style = |id: &'static str, script: String, value: String| {
        div()
            .id(id)
            .role(Role::Label)
            .aria_label(format!("{script}：{value}"))
            .aria_value(value.clone())
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(txt2)
                    .child(script),
            )
            .child(
                div()
                    .min_w(px(34.))
                    .text_size(px(13.))
                    .font_family(FONT_NUM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(txt)
                    .child(value),
            )
    };
    let auto_block = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("自动备份"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(16.5))
                                .text_color(p.text3)
                                .whitespace_normal()
                                .child("总开关控制进游戏、退游戏、定时三类自动快照；关闭后仍可手动/F8 保存。"),
                        ),
                )
                .child(auto_toggle),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(num_style(
                    "interval-value",
                    "间隔（1–180 分钟）".to_string(),
                    format!("{} 分钟", modal.draft.interval_minutes),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(step("interval-dec", "−", "减少备份间隔", -1, true))
                        .child(step("interval-inc", "+", "增加备份间隔", 1, true)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(num_style(
                    "maxkeep-value",
                    "最多保留（1–500）".to_string(),
                    format!("{} 条", modal.draft.max_keep),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(step("maxkeep-dec", "−", "减少最多保留", -1, false))
                        .child(step("maxkeep-inc", "+", "增加最多保留", 1, false)),
                ),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.5))
                .text_color(p.text3)
                .whitespace_normal()
                .child("超限时立即硬删除未收藏的自动快照（不进回收站、不可撤销）；手动、收藏与还原点永不参与。"),
        );

    let focus_ring_color = p.focus_ring;
    let row_btn_h = if compact { 26. } else { 28. };

    // --- US-59: close behaviour (ask / tray / exit) -------------------------
    let close_behavior = modal.draft.close_behavior.clone();
    let mut close_options = div()
        .id("settings-close-behavior")
        .role(Role::RadioGroup)
        .aria_label("关闭窗口时")
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_wrap()
        .w_full();
    for (value, label) in CLOSE_BEHAVIOR_CHOICES {
        let selected = close_behavior == value;
        let value_static: &'static str = value;
        let option = div()
            .id(format!("settings-close-{value}"))
            .role(Role::RadioButton)
            .aria_label(format!(
                "关闭窗口时：{}{}",
                label,
                if selected { "（已选中）" } else { "" }
            ))
            .aria_description("选择点击窗口关闭按钮时的行为")
            .aria_selected(selected)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .h(px(row_btn_h))
            .px(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(if selected { p.accent } else { p.line })
            .bg(if selected { p.accent_soft } else { p.surface })
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if selected { p.accent_ink } else { p.text2 })
            .when(!selected, |d| d.hover(move |s| s.bg(p.hover)))
            .when(selected, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .size(px(5.))
                        .rounded(px(2.5))
                        .bg(p.accent),
                )
            })
            .child(label)
            .when(!locked, |d| {
                d.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| {
                        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_ring_color.into())
                            .blur_radius(px(0.))
                            .spread_radius(px(2.))])
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act_settings_close_behavior(value_static, window, cx)
                    }))
            })
            .when(locked, |d| d.opacity(0.55).cursor_default())
            .a11y_disabled(locked);
        close_options = close_options.child(option);
    }
    let close_block = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("关闭窗口时"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.5))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child("点击窗口关闭按钮、Alt+F4 或任务栏关闭时的行为；托盘退出与系统关机不受此设置影响。"),
                ),
        )
        .child(close_options);

    // --- US-68: auto-start switch (registry is the source of truth) ---------
    let auto_start_on = modal.draft.auto_start;
    let auto_start_toggle = div()
        .id("settings-autostart-toggle")
        .role(Role::Switch)
        .aria_label(format!(
            "开机自启：{}",
            if auto_start_on { "已开启" } else { "已关闭" }
        ))
        .aria_description("开机自启")
        .aria_toggled(if auto_start_on {
            Toggled::True
        } else {
            Toggled::False
        })
        .flex()
        .items_center()
        .flex_shrink_0()
        .w(px(40.))
        .h(px(24.))
        .p(px(2.))
        .rounded(px(12.))
        .bg(if auto_start_on { p.accent } else { p.line_strong })
        .when(auto_start_on, |d| d.justify_end())
        .when(!auto_start_on, |d| d.justify_start())
        .when(!locked, |d| {
            d.cursor_pointer()
                .hover(move |s| s.opacity(0.9))
                .on_click(
                    cx.listener(|this, _, window, cx| this.act_settings_auto_start_toggle(window, cx)),
                )
        })
        .when(locked, |d| d.opacity(0.55).cursor_default())
        .focusable()
        .tab_stop(!locked)
        .focus_visible(move |s| {
            s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_ring_color.into())
                .blur_radius(px(0.))
                .spread_radius(px(3.))])
        })
        .child(
            div()
                .size(px(20.))
                .rounded(px(10.))
                .bg(p.surface)
                .shadow(vec![BoxShadow::new(px(0.), px(1.), rgba(0x00000033).into())
                    .blur_radius(px(2.))]),
        )
        .a11y_disabled(locked);
    let autostart_card = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .w_full()
        .px(px(12.))
        .py(px(12.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("开机自启"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.25))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child("登录 Windows 后自动启动并显示主窗口；启动时以真实注册表状态为准。"),
                ),
        )
        .child(auto_start_toggle);

    // --- US-60: four global hotkeys (capture pauses global registration) ----
    let mut hotkey_rows = div().flex().flex_col().gap(px(5.)).w_full();
    for field in HotkeyField::ALL {
        let value = field.value(&modal.draft).to_string();
        let is_capturing = capturing == Some(field);
        let mut right = div().flex().items_center().gap(px(6.)).flex_shrink_0();
        if is_capturing {
            right = right.child(
                div()
                    .id(format!("hotkey-prompt-{}", field.index()))
                    .role(Role::Status)
                    .aria_label(format!(
                        "正在捕获{}快捷键：请按下新快捷键，按 Esc 取消",
                        field.label()
                    ))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.gold)
                    .whitespace_nowrap()
                    .child("请按下新快捷键…（Esc 取消）"),
            );
            right = right.child(
                action_button(
                    format!("hotkey-capture-cancel-{}", field.index()),
                    "取消捕获",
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
            right = right.child(
                div()
                    .id(format!("hotkey-value-{}", field.index()))
                    .role(Role::Label)
                    .aria_label(format!("{}当前快捷键：{}", field.label(), value))
                    .aria_value(value.clone())
                    .h(px(row_btn_h))
                    .flex()
                    .items_center()
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(p.surface2)
                    .border_1()
                    .border_color(p.line)
                    .font_family(FONT_NUM)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(value.clone()),
            );
            right = right.child(
                action_button(
                    format!("hotkey-modify-{}", field.index()),
                    "修改",
                    None,
                    ButtonVariant::Soft,
                    p,
                    row_btn_h,
                    !locked,
                    cx.listener(move |this, _, window, cx| this.act_hotkey_begin(field, window, cx)),
                )
                .aria_label(format!("修改 {} 快捷键，当前 {}", field.label(), value))
                .focusable()
                .tab_stop(!locked)
                .a11y_disabled(locked),
            );
        }
        let row_state = if is_capturing {
            "正在捕获".to_string()
        } else {
            value.clone()
        };
        let row = div()
            .id(format!("hotkey-row-{}", field.index()))
            .role(Role::Group)
            .aria_label(format!("快捷键：{}，当前 {}", field.label(), row_state))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(if is_capturing { p.gold_soft } else { p.surface })
            .border_1()
            .border_color(if is_capturing { p.gold_border } else { p.line })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w(px(0.))
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(field.label()),
                    ),
            )
            .child(right);
        hotkey_rows = hotkey_rows.child(row);
    }
    let hotkey_block = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("全局快捷键"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(16.5))
                                .text_color(p.text3)
                                .whitespace_normal()
                                .child("默认 F8 保存、Shift+F8 收藏保存、F9 双击确认还原、Alt+E 显示/隐藏；捕获时全局热键暂停。"),
                        ),
                )
                .child(
                    action_button(
                        "settings-shortcut-help",
                        "快捷键帮助",
                        None,
                        ButtonVariant::Soft,
                        p,
                        row_btn_h,
                        !locked,
                        cx.listener(|this, _, window, cx| this.act_shortcut_help_open(window, cx)),
                    )
                    .focusable()
                    .tab_stop(!locked)
                    .a11y_disabled(locked),
                ),
        )
        .child(hotkey_rows);

    // --- B5 / US-58: game launch path (draft input + browse/detect/clear) -----
    let game_path_focused = app.game_path_input.read(cx).focus_handle(cx).is_focused(window);
    let game_path_field = div()
        .id("settings-game-path-field")
        .flex()
        .items_center()
        .gap(px(7.))
        .w_full()
        .h(px(if compact { 32. } else { 34. }))
        .px(px(9.))
        .rounded(px(8.))
        .bg(p.field)
        .border_1()
        .border_color(if game_path_focused { p.accent } else { p.line })
        .when(game_path_focused, move |d| {
            d.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_ring_color.into())
                .blur_radius(px(0.))
                .spread_radius(px(3.))])
        })
        .child(widgets::icon_el(IconName::FolderOpen, 14., p.text3))
        .child(
            Input::new(&app.game_path_input)
                .appearance(false)
                .bordered(false)
                .aria_label("游戏启动路径")
                .text_color(p.text)
                .text_size(px(12.))
                .flex_1()
                .min_w(px(0.))
                .h(px(if compact { 26. } else { 28. })),
        );
    let game_browse = widgets::button(
        "settings-game-path-browse",
        "浏览文件",
        Some(IconName::FolderOpen),
        ButtonVariant::Soft,
        p,
        row_btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_settings_browse_game_path(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);
    let game_detect = widgets::button(
        "settings-game-path-detect",
        "自动探测",
        None,
        ButtonVariant::Soft,
        p,
        row_btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_settings_detect_game_path(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);
    let game_clear = widgets::button(
        "settings-game-path-clear",
        "清空",
        None,
        ButtonVariant::Quiet,
        p,
        row_btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_settings_clear_game_path(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);
    let game_path_block = div()
        .id("settings-game-path")
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("游戏启动路径"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.5))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child("用于侧栏「启动游戏」。留空时自动探测 Steam 版法环；也可浏览选择 start_protected_game.exe、eldenring.exe 或 Mod 启动脚本，保存后下次启动生效。"),
                ),
        )
        .child(game_path_field)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_wrap()
                .w_full()
                .child(game_browse)
                .child(game_detect)
                .child(game_clear),
        );

    let cleaning = app.model.state.busy == Busy::CleaningExpired;
    let storage_block = render_storage_card(cx, p, modal, locked, cleaning, row_btn_h);

    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(auto_block)
        .child(card)
        .child(close_block)
        .child(autostart_card)
        .child(hotkey_block)
        .child(game_path_block)
        .child(storage_block);

    // Save / OS-apply errors stay pinned above the footer (outside the scroll
    // area) so a failure is visible even when the long v2 form is scrolled to
    // the top — e.g. an autostart registry failure while the 保存 button has
    // focus.
    let mut errors_block: Option<Stateful<Div>> = None;
    if !modal.errors.is_empty() {
        let mut err_col = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.danger)
                    .child("保存失败"),
            );
        for err in &modal.errors {
            err_col = err_col.child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(17.25))
                    .text_color(p.danger)
                    .whitespace_normal()
                    .child(err.clone()),
            );
        }
        errors_block = Some(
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
        );
    }
    // US-60: capture validation errors are pinned above the footer too, so the
    // text stays visible no matter which hotkey row is being captured.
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
                    .text_size(px(11.5))
                    .line_height(px(17.25))
                    .text_color(p.danger)
                    .whitespace_normal()
                    .child(format!("快捷键不可用：{err}")),
            )
    });

    col = col.child(
        div()
            .text_size(px(11.))
            .line_height(px(16.5))
            .text_color(p.text3)
            .whitespace_normal()
            .child("存档只读保护在左下角档案卡菜单中即时生效；可随时按 ? 或点“快捷键帮助”查看当前绑定。"),
    );

    let cancel = widgets::button(
        "settings-cancel",
        "取消",
        None,
        ButtonVariant::Quiet,
        p,
        height,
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
        height,
        save_enabled,
        cx.listener(|this, _, window, cx| this.act_settings_save(window, cx)),
    )
    .track_focus(&app.focus.settings_save)
    .tab_stop(save_enabled)
    .a11y_disabled(!save_enabled);
    // US-70/77: the local log location is reachable from the B4 settings
    // dialog (full About page remains B5).
    let open_log = widgets::button(
        "settings-open-log",
        "打开日志位置",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        !locked,
        cx.listener(|this, _, window, cx| this.act_open_log_location(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);

    // The dialog can be taller than an 880×580 window: the header and footer
    // stay fixed and the field column scrolls inside a bounded dialog.
    let scroll = div()
        .id("settings-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_y_scroll()
        .pr(px(4.))
        .child(col);
    let footer = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .w_full()
        .child(open_log)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(cancel)
                .child(save),
        );
    let dialog = div()
        .id("settings-dialog")
        .role(Role::Dialog)
        .aria_label("设置")
        .aria_description("自动备份开关、间隔、最多保留、提示音、关闭行为、开机自启、四个全局快捷键、游戏启动路径、存储空间占用与快捷键帮助；只读练 Boss 在档案卡菜单中即时设置。")
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 14. }))
        .w_full()
        .max_w(px(600.))
        .max_h(px(max_dialog_h))
        .p(px(if compact { 16. } else { 20. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(header)
        .child(scroll)
        .when_some(errors_block, |d, errors| d.child(errors))
        .when_some(capture_error_block, |d, errors| d.child(errors))
        .child(footer);

    scrim_layer("settings-layer", p, 24.)
        .when(!locked, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.act_settings_escape(window, cx)))
        })
        .child(dialog)
}

fn render_prune_dialog(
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
    let title_text = format!("将永久删除 {total} 条旧自动快照");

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
                .text_size(px(16.))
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
                .text_size(px(12.))
                .line_height(px(18.6))
                .text_color(p.text2)
                .whitespace_normal()
                .child("保存后会把超限的未收藏自动快照立即硬删除（不进回收站，不可撤销）："),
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
                        .text_size(px(12.))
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
            .text_size(px(11.))
            .line_height(px(16.5))
            .text_color(p.text3)
            .whitespace_normal()
            .child("这是由当前“最多保留”设置与现有自动快照数量决定的，与本次提示音修改无关。"),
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
            "保存后会把超限的未收藏自动快照立即硬删除，不进回收站，不可撤销；共 {total} 条。这是由当前最多保留设置与现有自动快照数量决定的，与本次提示音修改无关。"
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

fn render_discard_dialog(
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
                .text_size(px(16.))
                .line_height(px(22.))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .whitespace_normal()
                .child("放弃未保存的修改？"),
        );

    let body = div()
        .text_size(px(12.))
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

// ---------------------------------------------------------------------------
// Batch 4 — US-59 close confirmation
// ---------------------------------------------------------------------------

/// `close_confirm` dialog: title/body from the core policy, the three choices
/// (`最小化到托盘` / `直接退出` / `取消`), the `以后都这样（可在设置改回）`
/// checkbox and `×` = cancel. Default focus is `取消` (`app.focus.close_cancel`,
/// focused by the app when it opens the dialog); Esc is handled in `handle_key`
/// through `act_close_cancel`. `act_close_choice(choice)` resolves the choice
/// through `model.close_choice_action`, persists `以后都这样` without prune, then
/// hides / exits / stays.
fn render_close_confirm(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    confirm: CloseConfirmState,
) -> AnyElement {
    let height = if compact { 32. } else { 36. };
    let focus_color = p.focus_ring;
    let title_text = close_confirm_title().to_string();
    let body_text = close_confirm_body().to_string();
    let remember_label = close_remember_label().to_string();
    let remember = confirm.remember;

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
        "close-confirm-x",
        "×",
        None,
        ButtonVariant::Quiet,
        p,
        28.,
        true,
        cx.listener(|this, _, window, cx| this.act_close_cancel(window, cx)),
    )
    .aria_label("取消关闭，返回应用")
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
                        .text_size(px(16.))
                        .line_height(px(22.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .whitespace_normal()
                        .child(title_text.clone()),
                ),
        )
        .child(close_x);

    let body = div()
        .text_size(px(12.))
        .line_height(px(18.6))
        .text_color(p.text2)
        .whitespace_normal()
        .w_full()
        .child(body_text.clone());

    // `以后都这样（可在设置改回）` — a real checkbox (not persisted by the model).
    let check_box = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(16.))
        .rounded(px(4.))
        .border_1()
        .border_color(if remember { p.accent } else { p.line_strong })
        .bg(if remember { p.accent } else { p.surface })
        .when(remember, |d| {
            d.child(widgets::icon_el(
                IconName::Check,
                11.,
                p.on_accent,
            ))
        });
    let remember_row = div()
        .id("close-confirm-remember")
        .role(Role::CheckBox)
        .aria_label(remember_label.clone())
        .aria_description("勾选后记住本次选择：最小化到托盘或直接退出；取消不会记住。可在设置中改回。")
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
        .gap(px(8.))
        .w_full()
        .px(px(9.))
        .py(px(7.))
        .rounded(px(8.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .hover(move |s| s.bg(p.hover))
        .focus_visible(move |s| {
            s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
                .blur_radius(px(0.))
                .spread_radius(px(2.))])
        })
        .on_click(cx.listener(|this, _, window, cx| this.act_close_toggle_remember(window, cx)))
        .child(check_box)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(p.text)
                .whitespace_normal()
                .child(remember_label.clone()),
        );

    let cancel = action_button(
        "close-confirm-cancel",
        close_choice_label(CloseChoice::Cancel),
        None,
        ButtonVariant::Quiet,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_close_cancel(window, cx)),
    )
    .flex_grow(1.)
    .flex_basis(px(0.))
    .aria_label("取消：关闭本对话框并返回应用")
    .track_focus(&app.focus.close_cancel)
    .tab_stop(true);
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
    .flex_grow(1.15)
    .flex_basis(px(0.))
    .aria_label("最小化到托盘：隐藏主窗口，后台继续运行")
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });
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
    .aria_label("直接退出：结束 GraceVault，后台自动备份和热键停止")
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
        .aria_description(format!(
            "{body_text} 默认焦点在取消；Esc 或 × 取消。勾选「以后都这样」后最小化到托盘/直接退出会记住选择，可在设置中改回。"
        ))
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 14. }))
        .w_full()
        .max_w(px(460.))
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
                .child(cancel)
                .child(tray)
                .child(exit),
        );

    scrim_layer("close-confirm-layer", p, 24.)
        .child(dialog)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Batch 4 — shortcut help (initial version; full settings page in B5)
// ---------------------------------------------------------------------------

/// Shortcut-help dialog: the four current bindings (persisted settings), the
/// F9 double-press rule (3 s) and the `?` availability rule. Opened from the
/// settings `快捷键帮助` button (on top of settings) or by `?` on the main
/// window (the app only calls `open_shortcut_help` when no input/modal is
/// focused). `关闭` / Esc / × close it; the app restores focus to the trigger.
fn render_shortcut_help(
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
                .text_size(px(16.))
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
        ("还原（3 秒内按两次）", "第一击只提示，第二击打开还原确认页"),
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
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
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
                .text_size(px(11.5))
                .line_height(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent_ink)
                .whitespace_normal()
                .child("F9 双击还原（3 秒）"),
        )
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(16.5))
                .text_color(p.text2)
                .whitespace_normal()
                .child("第一击只提示“再按一次 F9 确认还原”；第二击把主窗带到前台并打开当前档案最新可见快照的确认页（不直接写盘）。3 秒超时、取消、切换档案或操作完成都会重置计时；模态、输入或捕获态中忽略 F9。"),
        );

    let q_note = div()
        .text_size(px(11.))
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

// ---------------------------------------------------------------------------
// Batch 5 — US-55 journal (角色与卷宗)
// ---------------------------------------------------------------------------

/// `Xh Ym` playtime shown by the journal rail / summary (seconds truncated).
fn journal_playtime(secs: u32) -> String {
    format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
}

fn journal_status_block(
    id: &'static str,
    role: Role,
    aria: String,
    text: String,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(role)
        .aria_label(aria)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .w_full()
        .py(px(28.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(p.text2)
        .whitespace_normal()
        .child(text)
}

/// Format an integer with ASCII thousands separators (`1234567` → `1,234,567`)
/// for clean Wiki-style rune / counter tables.
fn format_thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Derive a concise Elden Ring Wiki build archetype tag from the five scaling
/// offense stats (`STR` / `DEX` / `INT` / `FTH` / `ARC`).
fn build_archetype_label(s: &gracevault_core::elden::CharacterStats) -> &'static str {
    let mut offense = [
        ("力气", s.strength),
        ("灵巧", s.dexterity),
        ("智力", s.intelligence),
        ("信仰", s.faith),
        ("感应", s.arcane),
    ];
    offense.sort_by(|a, b| b.1.cmp(&a.1));
    let (top_name, top_val) = offense[0];
    let (_, second_val) = offense[1];
    if top_val < 20 {
        return "前期探索";
    }
    if top_val >= second_val + 10 {
        match top_name {
            "力气" => "力气主修",
            "灵巧" => "灵巧主修",
            "智力" => "智力主修",
            "信仰" => "信仰主修",
            "感应" => "感应主修",
            _ => "均衡构筑",
        }
    } else if second_val >= 25 {
        "复合双修"
    } else {
        "均衡构筑"
    }
}

fn journal_kpi_tile(label: &'static str, value: String, tone: Rgba, p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .min_w(px(96.))
        .flex_1()
        .px(px(10.))
        .py(px(7.))
        .rounded(px(8.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .text_size(px(10.))
                .line_height(px(14.))
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(13.))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tone)
                .whitespace_nowrap()
                .child(value),
        )
}

fn journal_slot_card(slot_label: &'static str, item_name: Option<&str>, gold_accent: bool, p: &Palette) -> Div {
    let filled = item_name.is_some_and(|n| !n.trim().is_empty());
    let border = if filled && gold_accent {
        p.gold_border
    } else {
        p.line
    };
    let bg = if filled && gold_accent {
        p.gold_soft
    } else if filled {
        p.surface
    } else {
        p.base
    };
    let slot_color = if filled && gold_accent { p.gold } else { p.text3 };
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .min_w(px(0.))
        .px(px(9.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(
            div()
                .text_size(px(10.))
                .line_height(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(slot_color)
                .whitespace_nowrap()
                .child(slot_label),
        )
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(16.5))
                .font_weight(if filled {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if filled { p.text } else { p.text3 })
                .truncate()
                .child(if let Some(name) = item_name.filter(|n| !n.trim().is_empty()) {
                    name.trim().to_string()
                } else {
                    "— 空槽位".to_string()
                }),
        )
}

fn render_journal(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    journal: &JournalModal,
) -> AnyElement {
    let height = if compact { 32. } else { 36. };
    let focus_color = p.focus_ring;
    let viewport = window.viewport_size();
    let viewport_h = f32::from(viewport.height);
    let viewport_w = f32::from(viewport.width);
    let wide_sheet = viewport_w >= 860.;
    let max_dialog_h = (viewport_h - 48.).max(340.);

    let p_tip = *p;
    let close_x = action_button(
        "journal-x",
        "×",
        None,
        ButtonVariant::Quiet,
        p,
        28.,
        true,
        cx.listener(|this, _, window, cx| this.act_close_journal(window, cx)),
    )
    .aria_label("关闭卷宗")
    .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
    .tooltip(move |_, cx| widgets::tooltip_view("关闭 (Esc)", &p_tip, cx))
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });

    let subtitle = format!(
        "{} · {}",
        if journal.snapshot_title.trim().is_empty() {
            "快照"
        } else {
            journal.snapshot_title.trim()
        },
        date_weekday_time(journal.snapshot_created_at)
    );
    let head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .pb(px(8.))
        .border_b_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(widgets::icon_el(IconName::BookOpen, 17., p.gold))
                        .child(
                            div()
                                .text_size(px(17.))
                                .line_height(px(23.))
                                .font_weight(FontWeight(650.))
                                .text_color(p.text)
                                .child("角色与卷宗"),
                        ),
                )
                .child(
                    div()
                        .id("journal-subtitle")
                        .role(Role::Label)
                        .aria_label(subtitle.clone())
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(p.text3)
                        .whitespace_normal()
                        .child(subtitle),
                ),
        )
        .child(close_x);

    let mut body: AnyElement = if journal.loading {
        journal_status_block(
            "journal-loading",
            Role::Status,
            "正在解析卷宗…".to_string(),
            "正在解析卷宗…".to_string(),
            p,
        )
        .into_any_element()
    } else if let Some(err) = journal.error.as_ref() {
        let retry = action_button(
            "journal-retry",
            "重试",
            None,
            ButtonVariant::Soft,
            p,
            30.,
            true,
            cx.listener(|this, _, window, cx| this.act_journal_retry(window, cx)),
        )
        .aria_label("重试加载卷宗")
        .focusable()
        .tab_stop(true);
        div()
            .id("journal-error")
            .role(Role::Alert)
            .aria_label(format!("读取卷宗失败：{err}"))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .w_full()
            .py(px(24.))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.danger)
                    .whitespace_normal()
                    .text_center()
                    .child(err.clone()),
            )
            .child(retry)
            .into_any_element()
    } else if let Some(details) = journal.details.as_ref() {
        if details.characters.is_empty() {
            journal_status_block(
                "journal-empty",
                Role::Status,
                "该存档中没有可解析的角色数据（可能为空槽位或格式未支持）".to_string(),
                "该存档中没有可解析的角色数据（可能为空槽位或格式未支持）".to_string(),
                p,
            )
            .into_any_element()
        } else {
            let chars = &details.characters;
            let single = chars.len() <= 1;
            let selected_index = journal.selected_character.min(chars.len() - 1);

            // --- 1. Wiki character tab rail -----------------------------------
            let mut rail = div()
                .id("journal-rail")
                .role(Role::Group)
                .aria_label(format!("角色列表，共 {} 个", chars.len()))
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_wrap()
                .flex_1()
                .min_w(px(0.));
            for (i, ch) in chars.iter().enumerate() {
                let selected = i == selected_index;
                let char_display = if ch.name.trim().is_empty() {
                    "未命名角色".to_string()
                } else {
                    ch.name.clone()
                };
                let label = format!(
                    "角色 {}：{}，等级 {}，游玩时长 {}",
                    i + 1,
                    char_display,
                    ch.level,
                    journal_playtime(ch.playtime_secs)
                );
                let mut btn = div()
                    .id(format!("journal-char-{i}"))
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_description(if selected {
                        "当前选中的角色"
                    } else {
                        "切换到该角色"
                    })
                    .focusable()
                    .tab_stop(!single)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if selected { p.accent } else { p.line })
                    .bg(if selected { p.accent_soft } else { p.surface2 })
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if selected { p.accent_ink } else { p.text2 });
                if single {
                    btn = btn.cursor_default();
                } else {
                    let hover_bg = p.hover;
                    btn = btn
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .active(|s| s.opacity(0.84))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.act_journal_select_character(i, window, cx)
                        }));
                }
                rail = rail.child(
                    btn.child(div().max_w(px(160.)).truncate().child(char_display))
                        .child(
                            div()
                                .font_family(FONT_NUM)
                                .text_size(px(11.))
                                .text_color(if selected { p.accent_ink } else { p.text3 })
                                .child(format!("Lv.{}", ch.level)),
                        ),
                );
            }
            let rail_header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .child(rail)
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(p.text3)
                        .whitespace_nowrap()
                        .child(format!(
                            "共 {} 个角色 · 已删槽位 {}",
                            chars.len(),
                            details.deleted_slot_count
                        )),
                );

            // --- 2. Wiki Hero Character Infobox Header ------------------------
            let ch = &chars[selected_index];
            let unknown = || "未知".to_string();
            let char_name = if ch.name.trim().is_empty() {
                "未命名角色".to_string()
            } else {
                ch.name.trim().to_string()
            };
            let location = if ch.location_name.trim().is_empty() {
                unknown()
            } else {
                ch.location_name.trim().to_string()
            };
            let map_block = if ch.map_id.trim().is_empty() {
                unknown()
            } else {
                ch.map_id.trim().to_string()
            };

            let level_emblem = div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .w(px(56.))
                .h(px(52.))
                .rounded(px(10.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .child(
                    div()
                        .text_size(px(9.5))
                        .line_height(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.gold)
                        .child("LEVEL"),
                )
                .child(
                    div()
                        .font_family(FONT_NUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .font_weight(FontWeight(700.))
                        .text_color(p.gold)
                        .child(ch.level.to_string()),
                );

            let identity = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .flex_1()
                .min_w(px(220.))
                .child(level_emblem)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(px(17.))
                                        .line_height(px(22.))
                                        .font_weight(FontWeight(700.))
                                        .text_color(p.text)
                                        .child(char_name.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(7.))
                                        .py(px(1.5))
                                        .rounded(px(6.))
                                        .bg(p.accent_soft)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.accent_ink)
                                        .child(format!("槽位 {}", ch.slot_index)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(17.))
                                        .text_color(p.text2)
                                        .child(location.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(5.))
                                        .bg(p.surface)
                                        .border_1()
                                        .border_color(p.line)
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.))
                                        .text_color(p.text3)
                                        .child(map_block.clone()),
                                ),
                        ),
                );

            let kpis = div()
                .flex()
                .items_stretch()
                .gap(px(6.))
                .flex_wrap()
                .w_full()
                .child(journal_kpi_tile(
                    "游玩时长",
                    journal_playtime(ch.playtime_secs),
                    p.text,
                    p,
                ))
                .child(journal_kpi_tile(
                    "持有卢恩",
                    ch.runes.map(format_thousands).unwrap_or_else(unknown),
                    p.gold,
                    p,
                ))
                .child(journal_kpi_tile(
                    "累计卢恩",
                    format_thousands(ch.runes_memory),
                    p.text,
                    p,
                ))
                .child(journal_kpi_tile(
                    "死亡次数",
                    ch.death_count
                        .map(format_thousands)
                        .unwrap_or_else(unknown),
                    if ch.death_count.unwrap_or(0) > 0 {
                        p.danger
                    } else {
                        p.text
                    },
                    p,
                ));

            let summary = div()
                .id("journal-summary")
                .role(Role::Group)
                .aria_label(format!(
                    "角色信息：{}，槽位 {}，等级 {}，游玩时长 {}，地点 {}，地图块 {}",
                    char_name,
                    ch.slot_index,
                    ch.level,
                    journal_playtime(ch.playtime_secs),
                    location,
                    map_block
                ))
                .flex()
                .flex_col()
                .gap(px(10.))
                .w_full()
                .px(px(14.))
                .py(px(12.))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(identity)
                .child(kpis);

            // --- 3. Left Column: Wiki Attributes Table (with bar gauges) ------
            const STAT_SPECS: [(&str, &str, bool, fn(&gracevault_core::elden::CharacterStats) -> u32); 8] = [
                ("生命力", "VIG", false, |s| s.vigor),
                ("集中力", "MND", false, |s| s.mind),
                ("耐力", "END", false, |s| s.endurance),
                ("力气", "STR", true, |s| s.strength),
                ("灵巧", "DEX", true, |s| s.dexterity),
                ("智力", "INT", true, |s| s.intelligence),
                ("信仰", "FTH", true, |s| s.faith),
                ("感应", "ARC", true, |s| s.arcane),
            ];
            let max_offense = ch
                .stats
                .as_ref()
                .map(|s| {
                    s.strength
                        .max(s.dexterity)
                        .max(s.intelligence)
                        .max(s.faith)
                        .max(s.arcane)
                })
                .unwrap_or(0);
            let total_stats: Option<u32> = ch.stats.as_ref().map(|s| {
                s.vigor
                    + s.mind
                    + s.endurance
                    + s.strength
                    + s.dexterity
                    + s.intelligence
                    + s.faith
                    + s.arcane
            });

            let mut stats_head = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .w_full()
                .pb(px(6.))
                .border_b_1()
                .border_color(p.line)
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("基础属性"),
                );
            if let Some(st) = ch.stats.as_ref() {
                stats_head = stats_head.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(5.))
                                .bg(p.gold_soft)
                                .border_1()
                                .border_color(p.gold_border)
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.gold)
                                .child(build_archetype_label(st)),
                        )
                        .when_some(total_stats, |d, sum| {
                            d.child(
                                div()
                                    .font_family(FONT_NUM)
                                    .text_size(px(10.5))
                                    .text_color(p.text3)
                                    .child(format!("总计 {sum}")),
                            )
                        }),
                );
            }

            let mut stats_rows = div()
                .id("journal-stats")
                .role(Role::Group)
                .aria_label("角色八维属性".to_string())
                .flex()
                .flex_col()
                .gap(px(7.))
                .w_full();
            for (zh, abbr, is_offense, getter) in STAT_SPECS {
                let raw_val = ch.stats.as_ref().map(getter);
                let is_primary = is_offense
                    && raw_val.is_some_and(|v| v >= 20 && v == max_offense);
                let fill_ratio = raw_val
                    .map(|v| (v.min(99) as f32) / 99.0)
                    .unwrap_or(0.0);
                let bar_color = if is_primary {
                    p.accent
                } else if !is_offense {
                    p.gold
                } else {
                    p.line_strong
                };
                stats_rows = stats_rows.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(4.))
                                .w(px(72.))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(if is_primary {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_primary { p.text } else { p.text2 })
                                        .child(zh),
                                )
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(9.5))
                                        .text_color(p.text3)
                                        .child(abbr),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(6.))
                                .rounded(px(3.))
                                .bg(p.surface)
                                .border_1()
                                .border_color(p.line)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(fill_ratio))
                                        .rounded(px(3.))
                                        .bg(bar_color),
                                ),
                        )
                        .child(
                            div()
                                .w(px(28.))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(FONT_NUM)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_primary { p.accent_ink } else { p.text })
                                .child(
                                    raw_val
                                        .map(|v| v.to_string())
                                        .unwrap_or_else(|| "—".to_string()),
                                ),
                        ),
                );
            }

            let stats_card = div()
                .flex()
                .flex_col()
                .gap(px(9.))
                .when(wide_sheet, |d| d.w(px(285.)).flex_shrink_0())
                .when(!wide_sheet, |d| d.w_full())
                .px(px(13.))
                .py(px(12.))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(stats_head)
                .child(stats_rows);

            // --- 4. Right Column: Wiki Equipment Loadout Grid -----------------
            let find_weapon = |slot_key: &str| -> Option<&str> {
                ch.equipment
                    .weapons
                    .iter()
                    .find(|w| w.slot == slot_key)
                    .map(|w| w.name.as_str())
            };
            let find_armor = |slot_key: &str| -> Option<&str> {
                ch.equipment
                    .armor
                    .iter()
                    .find(|a| a.slot == slot_key)
                    .map(|a| a.name.as_str())
            };

            let right_hand = div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .flex_1()
                .min_w(px(0.))
                .child(journal_slot_card("右手 1", find_weapon("右手 1"), false, p))
                .child(journal_slot_card("右手 2", find_weapon("右手 2"), false, p))
                .child(journal_slot_card("右手 3", find_weapon("右手 3"), false, p));
            let left_hand = div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .flex_1()
                .min_w(px(0.))
                .child(journal_slot_card("左手 1", find_weapon("左手 1"), false, p))
                .child(journal_slot_card("左手 2", find_weapon("左手 2"), false, p))
                .child(journal_slot_card("左手 3", find_weapon("左手 3"), false, p));

            let weapons_grid = div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(right_hand)
                .child(left_hand);

            let armor_row1 = div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "头部",
                    find_armor("头"),
                    false,
                    p,
                )))
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "躯干",
                    find_armor("身"),
                    false,
                    p,
                )));
            let armor_row2 = div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "臂部",
                    find_armor("手"),
                    false,
                    p,
                )))
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "腿部",
                    find_armor("腿"),
                    false,
                    p,
                )));

            let talismans = &ch.equipment.talismans;
            let talisman_row1 = div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "护符 1",
                    talismans.first().map(String::as_str),
                    true,
                    p,
                )))
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "护符 2",
                    talismans.get(1).map(String::as_str),
                    true,
                    p,
                )));
            let talisman_row2 = div()
                .flex()
                .items_start()
                .gap(px(6.))
                .w_full()
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "护符 3",
                    talismans.get(2).map(String::as_str),
                    true,
                    p,
                )))
                .child(div().flex_1().min_w(px(0.)).child(journal_slot_card(
                    "护符 4",
                    talismans.get(3).map(String::as_str),
                    true,
                    p,
                )));

            let section_label = |text: &'static str| {
                div()
                    .text_size(px(10.5))
                    .line_height(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text3)
                    .child(text)
            };

            let equip_card = div()
                .id("journal-equipment")
                .role(Role::Group)
                .aria_label("角色装备：武器、护甲、护符".to_string())
                .flex()
                .flex_col()
                .gap(px(8.))
                .flex_1()
                .min_w(px(0.))
                .px(px(13.))
                .py(px(12.))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .pb(px(6.))
                        .border_b_1()
                        .border_color(p.line)
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("装备构筑"),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(p.text3)
                                .child(format!(
                                    "武器 {} · 防具 {} · 护符 {}",
                                    ch.equipment.weapons.len(),
                                    ch.equipment.armor.len(),
                                    ch.equipment.talismans.len()
                                )),
                        ),
                )
                .child(section_label("武器（右手 / 左手）"))
                .child(weapons_grid)
                .child(section_label("防具"))
                .child(div().flex().flex_col().gap(px(5.)).w_full().child(armor_row1).child(armor_row2))
                .child(section_label("护符"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .w_full()
                        .child(talisman_row1)
                        .child(talisman_row2),
                );

            let main_grid = if wide_sheet {
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .w_full()
                    .child(stats_card)
                    .child(equip_card)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .w_full()
                    .child(stats_card)
                    .child(equip_card)
            };

            // --- 5. Footer Technical Metadata Strip ---------------------------
            let meta = div()
                .id("journal-meta")
                .role(Role::Group)
                .aria_label(format!(
                    "BLAKE3：{}；原档大小 {}；存储大小 {}；已删除槽位 {}",
                    details.raw_hash,
                    format_bytes(details.raw_size),
                    format_bytes(details.stored_size),
                    details.deleted_slot_count
                ))
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(9.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .flex_wrap()
                        .w_full()
                        .text_size(px(11.))
                        .text_color(p.text3)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .flex_wrap()
                                .child(format!("文件：{}", details.filename))
                                .child(format!("原档：{}", format_bytes(details.raw_size)))
                                .child(format!("压缩存储：{}", format_bytes(details.stored_size)))
                                .child(format!("已删槽位：{}", details.deleted_slot_count)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text3)
                                .child("BLAKE3"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .font_family(FONT_MONO)
                                .text_size(px(10.5))
                                .line_height(px(15.))
                                .text_color(p.text2)
                                .truncate()
                                .child(details.raw_hash.clone()),
                        ),
                );

            div()
                .id("journal-content")
                .flex()
                .flex_col()
                .gap(px(10.))
                .w_full()
                .child(rail_header)
                .child(summary)
                .child(main_grid)
                .child(meta)
                .into_any_element()
        }
    } else {
        journal_status_block(
            "journal-empty",
            Role::Status,
            "该存档中没有可解析的角色数据（可能为空槽位或格式未支持）".to_string(),
            "该存档中没有可解析的角色数据（可能为空槽位或格式未支持）".to_string(),
            p,
        )
        .into_any_element()
    };
    let _ = &mut body;

    let close = action_button(
        "journal-close",
        "关闭",
        None,
        ButtonVariant::Quiet,
        p,
        height,
        true,
        cx.listener(|this, _, window, cx| this.act_close_journal(window, cx)),
    )
    .aria_label("关闭卷宗")
    .track_focus(&app.focus.journal_close)
    .tab_stop(true)
    .min_w(px(88.));

    let dialog = div()
        .id("journal-dialog")
        .role(Role::Dialog)
        .aria_label("角色与卷宗")
        .aria_description("当前快照的角色卷宗：角色列表、等级、游玩时长、地点、八维属性、装备构筑、BLAKE3 与大小；Esc 或关闭返回主窗口。")
        .flex()
        .flex_col()
        .gap(px(if compact { 10. } else { 12. }))
        .w_full()
        .max_w(px(920.))
        .max_h(px(max_dialog_h))
        .p(px(if compact { 16. } else { 20. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(head)
        .child(
            div()
                .id("journal-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_y_scroll()
                .pr(px(4.))
                .child(body),
        )
        .child(div().flex().items_center().justify_end().w_full().child(close));

    scrim_layer("journal-layer", p, 24.)
        .on_click(cx.listener(|this, _, window, cx| this.act_close_journal(window, cx)))
        .child(dialog)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Batch 5 — US-56 same-name export overwrite confirmation
// ---------------------------------------------------------------------------

fn render_export_confirm(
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
    let note_text = "只会替换目标导出副本；不会修改存档、快照或 live 存档。";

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
                        .text_size(px(16.))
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
                .text_size(px(12.5))
                .line_height(px(19.))
                .text_color(p.text)
                .whitespace_normal()
                .child(body_text.clone()),
        )
        .child(
            div()
                .text_size(px(11.5))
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
