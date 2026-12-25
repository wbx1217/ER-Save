//! Root composition and shell chrome for the Batch 2 window. Components live in
//! `sidebar`, `topbar`, `list`, `inspector` and `modals`.

pub mod inspector;
pub mod list;
pub mod modals;
pub mod sidebar;
pub mod topbar;
pub mod widgets;

use crate::app::GraceApp;
use gracevault_app::model::{BannerTone, ContextMenuAction, ToastTone, ViewKind};
use gracevault_app::theme::{FONT_MONO, FONT_UI, Palette, TEXT_SM, TEXT_XS};
use gpui_kit::assets::IconName;
use gpui_kit::base::{A11yDisabledExt as _, FocusTrapElement as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(crate) fn focus_ring(color: impl Into<Hsla>) -> Vec<BoxShadow> {
    let color: Hsla = color.into();
    vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.))]
}

pub fn render(app: &mut GraceApp, window: &mut Window, cx: &mut Context<GraceApp>) -> AnyElement {
    let p = app.palette();
    let compact_w = app.is_compact_width(window);
    let compact_h = app.is_compact_height(window);

    let root = div()
        .id("er-save-root")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(p.base)
        .text_color(p.text)
        .font_family(FONT_UI)
        .track_focus(&app.focus.root)
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.handle_key(event, window, cx);
        }));

    let body = div()
        .flex()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .child(sidebar::render(
            app, window, cx, &p, compact_w, compact_h,
        ))
        .child(workspace(app, window, cx, &p, compact_w, compact_h));

    let mut root = root.child(body);

    if let Some(menu) = render_context_menu(app, window, cx, &p) {
        root = root.child(menu);
    }

    if let Some(overlay) = modals::render_overlays(app, window, cx, &p, compact_w, compact_h) {
        let trapped = div()
            .id("overlay-trap")
            .absolute()
            .inset_0()
            .track_focus(&app.focus.overlay_trap)
            .focus_trap("overlay-trap", &app.focus.overlay_trap)
            .child(overlay);
        root = root.child(trapped);
    }
    if let Some(toast) = render_toast(app, window, cx, &p) {
        root = root.child(toast);
    }
    root.child(render_sr_status(app, &p)).into_any_element()
}

fn workspace(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let pad_x = if compact_w { 12. } else { 16. };
    let pad_top = if compact_w { 10. } else { 14. };
    let pad_bottom = if compact_w { 12. } else { 16. };
    let gap = if compact_w { 10. } else { 14. };
    let split_gap = if compact_w { 12. } else { 16. };
    let inspector_w = if compact_w { 308. } else { 328. };
    let is_recycle = app.model.state.view.kind == ViewKind::Recycle;

    let mut col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .h_full()
        .bg(p.base)
        .pl(px(pad_x))
        .pr(px(pad_x))
        .pt(px(pad_top))
        .pb(px(pad_bottom))
        .gap(px(gap));

    if let Some(banner) = render_migration_banner(app, window, cx, p) {
        col = col.child(banner);
    }
    if let Some(banner) = render_banner(app, window, cx, p) {
        col = col.child(banner);
    }

    col = col.child(topbar::render(
        app, window, cx, p, compact_w, compact_h,
    ));

    let history = div()
        .id("history-panel")
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .bg(p.surface)
        .rounded(px(12.))
        .shadow(vec![
            BoxShadow::new(px(0.), px(1.), p.shadow_card.into()).blur_radius(px(3.)),
        ])
        .overflow_hidden()
        .when(!is_recycle, |d| {
            d.child(list::render_filter(
                app, window, cx, p, compact_w, compact_h,
            ))
        })
        .child(
            div()
                .id("list-wrap")
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .on_scroll(cx.listener(|this, _, _, cx| {
                    if this.model.state.context_menu.is_some() {
                        this.act_close_context_menu(cx);
                    }
                }))
                .px(px(if compact_w { 6. } else { 8. }))
                .pb(px(if compact_w { 2. } else { 4. }))
                .child(list::render_rows(
                    app, window, cx, p, compact_w, compact_h,
                )),
        )
        .child(list::render_footer(
            app, window, cx, p, compact_w, compact_h,
        ));

    let mut insp_content = inspector::render(app, window, cx, p, compact_w, compact_h);
    if !app.model.state.inspector.is_detail() {
        insp_content = div()
            .id("inspector-trap")
            .w_full()
            .track_focus(&app.focus.inspector_trap)
            .focus_trap("inspector-trap", &app.focus.inspector_trap)
            .child(insp_content)
            .into_any_element();
    }
    let inspector = div()
        .id("inspector-panel")
        .flex()
        .flex_col()
        .w(px(inspector_w))
        .flex_shrink_0()
        .h_full()
        .min_h(px(0.))
        .bg(p.surface)
        .rounded(px(12.))
        .shadow(vec![
            BoxShadow::new(px(0.), px(1.), p.shadow_card.into()).blur_radius(px(3.)),
        ])
        .overflow_hidden()
        .child(
            div()
                .id("inspector-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .px(px(if compact_w { 14. } else { 16. }))
                .py(px(if compact_h { 12. } else { 16. }))
                .child(insp_content),
        );

    let split = div()
        .flex()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .gap(px(split_gap))
        .child(history)
        .child(inspector);

    col.child(split).into_any_element()
}

fn banner_colors(tone: BannerTone, p: &Palette) -> (Rgba, Rgba, Rgba) {
    match tone {
        BannerTone::Error => (p.danger_soft, p.danger_border, p.danger),
        BannerTone::Warning => (p.warn_soft, p.warn_border, p.warn),
        BannerTone::Success => (p.success_soft, p.success_border, p.success),
        BannerTone::Info => (p.accent_soft, p.selected_border, p.accent_ink),
    }
}

fn banner_strip(
    id: &'static str,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    tone: BannerTone,
    p: &Palette,
    action_label: &'static str,
    on_action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (bg, _border, fg) = banner_colors(tone, p);
    let title: SharedString = title.into();
    let message: SharedString = message.into();
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(format!("{}：{}", title, message))
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .rounded(px(9.))
        .bg(bg)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .min_w(px(0.))
                .flex_1()
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(TEXT_XS))
                        .line_height(relative(1.45))
                        .text_color(p.text2)
                        .child(message),
                ),
        )
        .child(
            div()
                .id(format!("{id}-action"))
                .role(Role::Button)
                .aria_label(action_label)
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .hover(move |s| s.bg(p.hover))
                .child(action_label)
                .on_click(on_action),
        )
}

fn render_migration_banner(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
) -> Option<Stateful<Div>> {
    if app.migration_acknowledged {
        return None;
    }
    let notice = app.model.state.migration_notice.clone()?;
    Some(banner_strip(
        "migration-banner",
        "已迁移旧版数据",
        notice,
        BannerTone::Info,
        p,
        "知道了",
        cx.listener(|this, _, window, cx| this.act_migration_ack(window, cx)),
    ))
}

fn render_banner(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
) -> Option<Stateful<Div>> {
    let banner = app.model.state.banner.clone();
    let warnings = app.model.state.integration_warnings.clone();
    if banner.is_none() && warnings.is_empty() {
        return None;
    }
    let mut col = div()
        .id("runtime-banners")
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full();
    // US-70/77: every persistent startup/runtime warning (index recovery,
    // empty-vault rebuild, hotkey/tray/autostart failure) points at the local
    // log location; the settings dialog has an "打开日志位置" button.
    let log_hint = gracevault_app::desktop::logging::log_path()
        .map(|p| format!("日志位置：{}（设置 → 打开日志位置）", p.display()))
        .unwrap_or_default();
    if let Some(banner) = banner {
        let message = if log_hint.is_empty() {
            banner.message
        } else {
            format!("{}\n{}", banner.message, log_hint)
        };
        col = col.child(banner_strip(
            "runtime-banner",
            banner.title,
            message,
            banner.tone,
            p,
            "关闭",
            cx.listener(|this, _, window, cx| this.act_banner_dismiss(window, cx)),
        ));
    }
    // B4 (US-64/70): hotkey / tray / autostart failures are persistent warnings
    // (never a 2.2 s toast). They stay visible until the user dismisses them;
    // the ordinary runtime banner above keeps its own dismiss action.
    if !warnings.is_empty() {
        let message = if log_hint.is_empty() {
            warnings.join("\n")
        } else {
            format!("{}\n{}", warnings.join("\n"), log_hint)
        };
        col = col.child(banner_strip(
            "integration-warnings",
            "系统集成警告",
            message,
            BannerTone::Warning,
            p,
            "关闭",
            cx.listener(|this, _, window, cx| {
                if this.model.dismiss_integration_warnings() {
                    window.focus(&this.focus.root, cx);
                    cx.notify();
                }
            }),
        ));
    }
    Some(col)
}

fn context_menu_icon(action: ContextMenuAction, starred: bool) -> IconName {
    match action {
        ContextMenuAction::Restore => IconName::RotateCcw,
        ContextMenuAction::ToggleStar => {
            if starred {
                IconName::StarFill
            } else {
                IconName::Star
            }
        }
        ContextMenuAction::EditNote => IconName::Pencil,
        ContextMenuAction::InspectJournal => IconName::BookOpen,
        ContextMenuAction::Export => IconName::FolderOpen,
        ContextMenuAction::Delete => IconName::Trash,
        ContextMenuAction::Rescue => IconName::RotateCcw,
        ContextMenuAction::Purge => IconName::Trash,
    }
}

fn context_menu_shortcut(action: ContextMenuAction) -> Option<&'static str> {
    match action {
        ContextMenuAction::EditNote => Some("F2"),
        ContextMenuAction::Delete | ContextMenuAction::Purge => Some("Del"),
        _ => None,
    }
}

fn render_context_menu(
    app: &GraceApp,
    window: &Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
) -> Option<AnyElement> {
    let cm = app.model.state.context_menu?;
    if app.model.state.has_blocking_overlay() {
        return None;
    }
    let items = app.model.context_menu_items(cm.snapshot_id);
    if items.is_empty() {
        return None;
    }

    let snapshot_id = cm.snapshot_id;
    let is_starred = app
        .model
        .record(snapshot_id)
        .map(|r| r.starred)
        .unwrap_or(false);

    // Compute exact menu height so right/bottom viewport edge flipping never clips.
    let menu_w = 192.0_f32;
    let sep_count = items
        .iter()
        .enumerate()
        .filter(|(idx, item)| *idx > 0 && item.separator_before)
        .count();
    let menu_h = 12.0 + (items.len() as f32) * 30.0 + (sep_count as f32) * 9.0;

    let vp = window.viewport_size();
    let vw = f32::from(vp.width);
    let vh = f32::from(vp.height);
    let margin = 8.0_f32;

    let raw_x = cm.x_px as f32;
    let raw_y = cm.y_px as f32;
    let max_x = (vw - menu_w - margin).max(margin);
    let max_y = (vh - menu_h - margin).max(margin);
    let x = if raw_x + menu_w + margin <= vw {
        raw_x.clamp(margin, max_x)
    } else {
        (raw_x - menu_w).clamp(margin, max_x)
    };
    let y = if raw_y + menu_h + margin <= vh {
        raw_y.clamp(margin, max_y)
    } else {
        (raw_y - menu_h).clamp(margin, max_y)
    };

    let mut menu = div()
        .id("snapshot-context-menu")
        .role(Role::Menu)
        .aria_label("存档快捷菜单")
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(menu_w))
        .p(px(5.))
        .rounded(px(10.))
        .bg(p.elevated)
        .shadow(vec![
            BoxShadow::new(px(0.), px(8.), p.shadow_toast.into()).blur_radius(px(24.)),
            BoxShadow::new(px(0.), px(2.), p.shadow_panel.into()).blur_radius(px(6.)),
        ])
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

    for (idx, item) in items.iter().enumerate() {
        if idx > 0 && item.separator_before {
            menu = menu.child(div().w_full().h(px(1.)).my(px(4.)).bg(p.line));
        }
        let action = item.action;
        let enabled = item.enabled;
        let danger = item.danger;
        let icon = context_menu_icon(action, is_starred);
        let shortcut = context_menu_shortcut(action);
        let fg = if !enabled {
            p.text3
        } else if danger {
            p.danger
        } else {
            p.text
        };
        let icon_color = if !enabled {
            p.text3
        } else if danger {
            p.danger
        } else if action == ContextMenuAction::ToggleStar && is_starred {
            p.gold
        } else {
            p.text2
        };
        let hover_bg = if danger { p.danger_soft } else { p.hover };
        let active_bg = if danger {
            p.danger_soft_hover
        } else {
            p.selected
        };

        let on_click = cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.act_context_menu_action(snapshot_id, action, window, cx);
        });

        let mut row = div()
            .id(format!("ctx-item-{idx}"))
            .role(Role::MenuItem)
            .aria_label(item.label)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .h(px(30.))
            .px(px(9.))
            .rounded(px(7.))
            .font_family(FONT_UI)
            .text_size(px(TEXT_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .when(enabled, move |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_click(on_click)
            })
            .when(!enabled, |d| d.opacity(0.48).cursor_default())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w(px(0.))
                    .child(widgets::icon_el(icon, 14., icon_color))
                    .child(div().whitespace_nowrap().child(item.label)),
            );

        if let Some(hint) = shortcut {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .font_family(FONT_MONO)
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if danger && enabled {
                        p.danger.opacity(0.75)
                    } else {
                        p.text3
                    })
                    .child(hint),
            );
        }

        menu = menu.child(row.a11y_disabled(!enabled));
    }

    Some(
        div()
            .id("context-menu-layer")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.act_close_context_menu(cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.act_close_context_menu(cx);
                    cx.stop_propagation();
                }),
            )
            .on_scroll(cx.listener(|this, _, _, cx| {
                this.act_close_context_menu(cx);
            }))
            .child(menu)
            .into_any_element(),
    )
}

fn render_toast(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
) -> Option<Stateful<Div>> {
    let toast = app.model.state.toast.clone()?;
    let top = app.toast_top(window);
    let action = toast.action;
    let check_color = if toast.tone == ToastTone::Error {
        p.danger
    } else {
        p.toast_check
    };
    let mut row = div()
        .id("toast")
        .role(Role::Status)
        .aria_label(toast.text.clone())
        .flex()
        .items_center()
        .gap(px(8.))
        .max_w(px(620.))
        .px(px(12.))
        .py(px(9.))
        .rounded(px(11.))
        .bg(p.toast_bg)
        .text_color(p.toast_text)
        .text_size(px(TEXT_SM))
        .font_weight(FontWeight::MEDIUM)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_color(check_color)
                .child(widgets::icon_el(
                    if toast.tone == ToastTone::Error {
                        gpui_kit::assets::IconName::CircleAlert
                    } else {
                        gpui_kit::assets::IconName::Check
                    },
                    14.,
                    check_color,
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.))
                .min_w(px(0.))
                .child(
                    div()
                        .line_height(px(18.))
                        .when(toast.tone == ToastTone::Error, |d| {
                            d.whitespace_normal()
                        })
                        .when(toast.tone != ToastTone::Error, |d| d.truncate())
                        .child(toast.text.clone()),
                )
                .when_some(toast.subtitle.clone(), |d, sub| {
                    d.child(
                        div()
                            .text_size(px(TEXT_XS))
                            .line_height(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.toast_text)
                            .whitespace_normal()
                            .child(sub),
                    )
                }),
        );
    if let Some(action) = action {
        let action_hover = p.hud_border;
        row = row.child(
            div()
                .id("toast-action")
                .role(Role::Button)
                .aria_label(action.label())
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(px(TEXT_SM))
                .line_height(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.toast_action)
                .hover(move |s| s.bg(action_hover))
                .child(action.label())
                .on_click(cx.listener(|this, _, window, cx| this.act_toast_action(window, cx))),
        );
    }
    Some(
        div()
            .id("toast-layer")
            .absolute()
            .top(px(top))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(row),
    )
}

fn render_sr_status(app: &GraceApp, p: &Palette) -> Stateful<Div> {
    let text = if app.announce.is_empty() {
        " ".to_string()
    } else {
        app.announce.clone()
    };
    div()
        .id("sr-status")
        .role(Role::Status)
        .aria_label(text.clone())
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(1.))
        .h(px(1.))
        .overflow_hidden()
        .text_color(p.text)
        .child(text)
}

// Keep the font constants referenced even when compact builds tree-shake.
#[allow(dead_code)]
fn _font_markers() -> (&'static str, &'static str) {
    (FONT_UI, FONT_MONO)
}
