//! Batch 2 sidebar: three primary views, tools (settings only), appearance
//! control, read-only active profile card and the readiness status line.
//!
//! Layout follows review 5 (`migration/design/styles.css`):
//! * wide (> 1040 content width): 224 px, padding `14 12 12`, labels + counts,
//!   three-state appearance segmented control, 32 px avatar card, status line;
//! * rail (<= 1040): 68 px, icon-only 44x38 nav, tools separated at the top,
//!   38x38 appearance cycle button, 42x42 avatar card, status hidden;
//! * compact height (content height <= 648): nav 34, tools 32, bottom gaps 6,
//!   sidebar padding `10 12` (overrides the rail `12 10` like the CSS cascade).
//!
//! B2 hides the automatic-backup line and every tool that is not wired yet
//! (journal / open save folder / launch game). The profile card is static:
//! multi-profile switching belongs to B3.

use crate::app::GraceApp;
use crate::ui::widgets;
use gracevault_app::model::ViewKind;
use gracevault_app::theme::{
    self, FONT_NUM, FONT_UI, Palette, TEXT_BASE, TEXT_SM, TEXT_XS, tabular_features,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::component::theme::{ActiveTheme as _, Theme as ComponentTheme, ThemeMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// The app icon is embedded so the sidebar works from any working directory.
fn app_icon() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../assets/app-icon.png").to_vec(),
        ))
    })
    .clone()
}

/// An icon that inherits the surrounding text colour, so hover / active colour
/// changes on the parent button reach the glyph as they do in the CSS mock.
fn inherited_icon(name: IconName, size: f32) -> AnyElement {
    Icon::new(name).with_size(px(size)).into_any_element()
}

/// Outer focus ring used by the compact sidebar controls (2 px focus outline).
fn focus_ring(color: impl Into<Hsla>) -> Vec<BoxShadow> {
    let color: Hsla = color.into();
    vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.))]
}

fn soft_shadow(p: &Palette) -> BoxShadow {
    BoxShadow::new(px(0.), px(1.), p.shadow_soft.into()).blur_radius(px(2.))
}

fn side_label(text: &'static str, compact_h: bool, p: &Palette) -> Div {
    div()
        .flex_shrink_0()
        .pt(px(if compact_h { 2. } else { 4. }))
        .pb(px(if compact_h { 6. } else { 8. }))
        .px(px(10.))
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text3)
        .line_height(relative(1.4))
        .child(text)
}

pub fn render(
    app: &mut GraceApp,
    _window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    // Keep gpui-component's shared theme (search placeholder, caret, selection)
    // in step with the resolved shell palette. Guarded so it only runs when the
    // effective appearance actually changed; `Theme::change` refreshes windows.
    if cx.theme().mode.is_dark() != p.dark {
        ComponentTheme::change(
            if p.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
    }

    let rail = compact_w;
    let width = if rail {
        theme::RAIL_W
    } else {
        theme::SIDEBAR_W
    };
    let pad_top = if compact_h {
        10.
    } else if rail {
        12.
    } else {
        14.
    };
    let pad_x = if rail && !compact_h { 10. } else { 12. };
    let pad_bottom = if compact_h { 10. } else { 12. };

    let kind = app.model.state.view.kind;
    let counts = app.model.state.output.counts.sidebar;
    let settings_open = app.model.state.settings_modal.is_some();
    let active_profile = app.model.state.active_profile.clone();
    let settings_handle = app.focus.nav_settings.clone().tab_stop(true);

    let mut sidebar = div()
        .id("sidebar")
        .role(Role::Navigation)
        .aria_label("存档库")
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(p.chrome)
        .border_r_1()
        .border_color(p.line)
        .pt(px(pad_top))
        .pb(px(pad_bottom))
        .pl(px(pad_x))
        .pr(px(pad_x));

    // ------------------------------------------------------------------
    // Scrollable top: library views + tools (settings only in B2)
    // ------------------------------------------------------------------
    let mut scroll = div()
        .id("side-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .gap(px(if rail || compact_h { 12. } else { 20. }))
        .overflow_y_scroll()
        .when(rail, |d| d.items_center());

    let mut library = div()
        .flex()
        .flex_col()
        .w_full()
        .when(rail, |d| d.items_center());
    if !rail {
        library = library.child(side_label("存档库", compact_h, p));
    }
    let mut nav = div()
        .id("nav-library")
        .role(Role::Navigation)
        .aria_label("存档库视图")
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .when(rail, |d| d.items_center());
    nav = nav
        .child(nav_item(
            "nav-all",
            ViewKind::All,
            "全部存档",
            IconName::Layers,
            16.,
            counts.all,
            kind == ViewKind::All,
            rail,
            compact_h,
            p,
            cx,
        ))
        .child(nav_item(
            "nav-starred",
            ViewKind::Starred,
            "已收藏",
            IconName::Star,
            17.,
            counts.starred,
            kind == ViewKind::Starred,
            rail,
            compact_h,
            p,
            cx,
        ))
        .child(nav_item(
            "nav-recycle",
            ViewKind::Recycle,
            "回收站",
            IconName::Trash,
            16.,
            counts.recycle,
            kind == ViewKind::Recycle,
            rail,
            compact_h,
            p,
            cx,
        ));
    library = library.child(nav);
    scroll = scroll.child(library);

    let mut tools = div()
        .id("tools-group")
        .flex()
        .flex_col()
        .w_full()
        .when(rail, |d| {
            d.mt(px(2.))
                .pt(px(12.))
                .border_t_1()
                .border_color(p.line)
                .items_center()
        });
    if !rail {
        tools = tools.child(side_label("工具", compact_h, p));
    }
    let mut tools_nav = div()
        .id("nav-tools")
        .role(Role::Navigation)
        .aria_label("工具")
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .when(rail, |d| d.items_center());
    let readonly = active_profile.as_ref().map(|pr| pr.is_readonly).unwrap_or(false);
    let can_toggle_readonly = active_profile.as_ref().map(|pr| pr.on_disk).unwrap_or(false)
        && !app.model.is_busy()
        && !app.model.state.profile_menu.readonly_busy;
    tools_nav = tools_nav
        .child(boss_practice_item(
            readonly,
            can_toggle_readonly,
            active_profile.as_ref().map(|pr| pr.on_disk).unwrap_or(false),
            rail,
            compact_h,
            p,
            cx,
        ))
        .child(tool_item(
            "nav-save-location",
            "打开存档位置",
            IconName::FolderOpen,
            "在资源管理器中打开当前存档所在目录",
            rail,
            compact_h,
            p,
            cx,
            GraceApp::act_open_save_location,
        ))
        .child(settings_item(
            settings_open,
            rail,
            compact_h,
            p,
            &settings_handle,
            cx,
        ));
    tools = tools.child(tools_nav);
    scroll = scroll.child(tools);

    sidebar = sidebar.child(scroll);

    // ------------------------------------------------------------------
    // Bottom: appearance, read-only profile card, readiness status
    // ------------------------------------------------------------------
    let bottom_gap = if compact_h {
        6.
    } else if rail {
        10.
    } else {
        8.
    };
    let bottom_pt = if compact_h {
        10.
    } else if rail {
        10.
    } else {
        12.
    };
    let mut bottom = div()
        .id("side-bottom")
        .flex()
        .flex_col()
        .w_full()
        .flex_shrink_0()
        .pt(px(bottom_pt))
        .gap(px(bottom_gap))
        .border_t_1()
        .border_color(p.line)
        .when(rail, |d| d.items_center());

    let unbound_mod = app.model.active_profile_needs_launch_binding();
    let multi_profiles = app.model.state.profiles.len() >= 2;
    let menu_open = app.model.state.profile_menu.open;
    let bound_exe = active_profile.as_ref().and_then(|pr| {
        app.model
            .state
            .settings
            .display_launch_path_for_profile(&pr.steam_id, &pr.filename)
            .map(|full| {
                Path::new(full)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(full)
                    .to_string()
            })
    });
    let profile_line = match active_profile.as_ref() {
        Some(pr) => pr.display_name.clone(),
        None => "未发现存档".to_string(),
    };
    let launch_sub = match active_profile.as_ref() {
        Some(_) if unbound_mod => "未绑定启动程序".to_string(),
        Some(pr) if !pr.on_disk => {
            format!("仅存于备份 · {}", bound_exe.unwrap_or_else(|| "未绑定".to_string()))
        }
        Some(_) => match bound_exe {
            Some(exe) => exe,
            None => "Steam 自动探测".to_string(),
        },
        None => "点击配置启动路径".to_string(),
    };

    bottom = bottom.child(launch_profile_deck(
        active_profile.as_ref(),
        profile_line,
        launch_sub,
        unbound_mod,
        multi_profiles,
        menu_open,
        app.profile_menu_seq,
        app.profile_switch_seq,
        app.model.game_running(),
        app.model.launch_in_progress(),
        rail,
        compact_h,
        p,
        &app.focus.profile_card,
        cx,
    ));

    if !rail {
        let (dot, halo, label) = match active_profile.as_ref() {
            Some(profile) if profile.on_disk => {
                if app.model.game_running() {
                    (p.success, p.success_soft, "游戏运行中")
                } else {
                    (p.warn, p.warn_soft, "游戏未运行")
                }
            }
            Some(_) => (p.warn, p.warn_soft, "仅存于备份"),
            None => (p.text3, p.hover, "未发现存档"),
        };
        bottom = bottom.child(
            div()
                .id("profile-status")
                .role(Role::Status)
                .aria_label(label)
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .w_full()
                .child(
                    div()
                        .size(px(6.))
                        .rounded(px(3.))
                        .bg(dot)
                        .flex_shrink_0()
                        .shadow(vec![
                            BoxShadow::new(px(0.), px(0.), halo.into()).spread_radius(px(2.))
                        ]),
                )
                .child(
                    div()
                        .text_size(px(TEXT_XS))
                        .font_family(FONT_UI)
                        .text_color(p.text2)
                        .whitespace_nowrap()
                        .child(label),
                ),
        );
        if active_profile.is_some() {
            let auto_text = app.model.auto_status_text();
            let auto_tip: SharedString = if app.model.state.settings.auto_backup_enabled {
                format!(
                    "{auto_text}（每 {} 分钟定时备份，可在设置调整）",
                    app.model.state.settings.interval_minutes
                )
                .into()
            } else {
                "自动备份已关闭，可在设置中开启".into()
            };
            let p_tip = *p;
            bottom = bottom.child(
                div()
                    .id("profile-auto")
                    .role(Role::Status)
                    .aria_label(auto_text.clone())
                    .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                    .tooltip(move |_, cx| widgets::tooltip_view(auto_tip.clone(), &p_tip, cx))
                    .px(px(4.))
                    .w_full()
                    .text_size(px(TEXT_XS))
                    .font_family(FONT_UI)
                    .line_height(relative(1.45))
                    .text_color(p.text3)
                    .whitespace_nowrap()
                    .truncate()
                    .child(auto_text),
            );
        }
    }

    sidebar = sidebar.child(bottom);
    sidebar.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn nav_item(
    id: &'static str,
    kind: ViewKind,
    label: &'static str,
    icon: IconName,
    icon_size: f32,
    count: usize,
    active: bool,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let aria = match kind {
        ViewKind::Recycle => format!("{label}，{count} 项"),
        _ => format!("{label}，{count} 个时刻"),
    };
    // Do not use `aria_selected` on a Role::Button: AccessKit's UIA mapping
    // treats a selected control as stateful and then withholds InvokePattern,
    // which would make the primary navigation un-invokable from assistive
    // technology. The current view is carried in the name/description instead.
    let aria = if active {
        format!("{aria}，当前视图")
    } else {
        aria
    };
    let height = if rail {
        if compact_h {
            34.
        } else {
            38.
        }
    } else if compact_h {
        34.
    } else {
        36.
    };
    let icon_color = if active { p.accent_ink } else { p.text3 };
    let group_name: SharedString = format!("nav-item-{id}").into();
    let tip_text: SharedString = format!("{label} ({count})").into();
    let p_tip = *p;
    let mut item = div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria)
        .aria_description(if active { "当前视图" } else { "" })
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .h(px(height))
        .rounded(px(if rail { 10. } else { 9. }))
        .text_color(if active { p.text } else { p.text2 })
        .when(rail, move |d| {
            let tip = tip_text.clone();
            d.w(px(44.))
                .justify_center()
                .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
        })
        .when(!rail, |d| {
            d.w_full().gap(px(9.)).pl(px(10.)).pr(px(10.))
        })
        .when(active, |d| {
            let mut d = d.bg(p.nav_active).shadow(vec![soft_shadow(p)]);
            if !rail {
                d = d.shadow(vec![
                    BoxShadow::new(px(2.5), px(0.), p.accent.into()).inset(),
                    soft_shadow(p),
                ]);
            }
            d
        })
        .when(!active, move |d| {
            d.hover(move |s| s.bg(p.nav_hover).text_color(p.text))
        })
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.act_set_view(kind, window, cx)
        }))
        .group(group_name.clone())
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .text_color(icon_color)
                .group_hover(group_name.clone(), move |s| {
                    s.text_color(if active { p.accent_ink } else { p.text2 })
                })
                .child(inherited_icon(icon, icon_size)),
        );
    if !rail {
        item = item
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(TEXT_BASE))
                    .font_family(FONT_UI)
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .line_height(relative(1.4))
                    .child(label),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .min_w(px(18.))
                    .text_right()
                    .font_family(FONT_NUM)
                    .font_features(tabular_features())
                    .text_size(px(TEXT_XS))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .line_height(relative(1.0))
                    .text_color(if active { p.accent_ink } else { p.text3 })
                    .child(count.to_string()),
            );
    }
    item
}

fn settings_item(
    open: bool,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    focus_handle: &FocusHandle,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let height = if rail {
        if compact_h {
            32.
        } else {
            38.
        }
    } else if compact_h {
        32.
    } else {
        34.
    };
    let icon_color = if open { p.accent_ink } else { p.text3 };
    let group_name: SharedString = "nav-settings-item".into();
    let p_tip = *p;
    let mut item = div()
        .id("nav-settings")
        .role(Role::Button)
        .aria_label("设置")
        .aria_description(if open { "设置（已打开）" } else { "打开设置" })
        .track_focus(focus_handle)
        .cursor_pointer()
        .flex()
        .items_center()
        .h(px(height))
        .rounded(px(if rail { 10. } else { 9. }))
        .text_color(if open { p.text } else { p.text2 })
        .when(rail, move |d| {
            d.w(px(44.))
                .justify_center()
                .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                .tooltip(move |_, cx| widgets::tooltip_view("设置", &p_tip, cx))
        })
        .when(!rail, |d| {
            d.w_full().gap(px(9.)).pl(px(10.)).pr(px(10.))
        })
        .when(open, |d| {
            d.bg(p.nav_active)
        })
        .when(!open, move |d| {
            d.hover(move |s| s.bg(p.nav_hover).text_color(p.text))
        })
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(|this, _, window, cx| this.act_open_settings(window, cx)))
        .group(group_name.clone())
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .text_color(icon_color)
                .group_hover(group_name.clone(), move |s| {
                    s.text_color(if open { p.accent_ink } else { p.text2 })
                })
                .child(inherited_icon(IconName::SlidersHorizontal, 16.)),
        );
    if !rail {
        item = item.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(TEXT_SM))
                .font_family(FONT_UI)
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(1.4))
                .child("设置"),
        );
    }
    item
}

#[allow(clippy::too_many_arguments)]
fn boss_practice_item(
    readonly: bool,
    enabled: bool,
    on_disk: bool,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> AnyElement {
    use gpui_kit::base::A11yDisabledExt as _;
    let height = if rail {
        if compact_h { 32. } else { 38. }
    } else if compact_h {
        32.
    } else {
        34.
    };
    let icon = if readonly {
        IconName::ShieldCheck
    } else {
        IconName::Shield
    };
    let icon_color = if readonly { p.accent_ink } else { p.text3 };
    let group_name: SharedString = "nav-boss-practice".into();
    let tip_text: SharedString = if !on_disk {
        "当前存档文件不存在，无法开启只读保护".into()
    } else if rail {
        if readonly {
            "Boss 练习（已开启）：当前存档为只读，练 Boss 时不会被游戏覆盖".into()
        } else {
            "Boss 练习：开启后将存档设为只读，练 Boss 时防止覆盖存档".into()
        }
    } else {
        "开启后会将当前存档设为只读，练 Boss 死亡或失误时无法覆盖存档".into()
    };
    let p_tip = *p;
    let mut item = div()
        .id("nav-boss-practice")
        .role(Role::Switch)
        .aria_label(format!(
            "Boss 练习：{}",
            if readonly { "已开启" } else { "已关闭" }
        ))
        .aria_description("开启后将当前存档设为只读，防止练 Boss 时覆盖存档")
        .aria_toggled(if readonly { Toggled::True } else { Toggled::False })
        .focusable()
        .tab_stop(enabled)
        .flex()
        .items_center()
        .h(px(height))
        .rounded(px(if rail { 10. } else { 9. }))
        .text_color(if readonly { p.text } else { p.text2 })
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(tip_text.clone(), &p_tip, cx))
        .when(rail, |d| {
            d.w(px(44.))
                .justify_center()
                .when(readonly, |d| d.bg(p.accent_soft))
        })
        .when(!rail, |d| {
            d.w_full().gap(px(9.)).pl(px(10.)).pr(px(8.))
        })
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    s.bg(if rail && readonly {
                        p.accent_soft2
                    } else {
                        p.nav_hover
                    })
                    .text_color(p.text)
                })
                .on_click(cx.listener(|this, _, window, cx| this.act_toggle_readonly(window, cx)))
        })
        .when(!enabled, |d| d.opacity(0.55).cursor_default())
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .group(group_name.clone())
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .text_color(icon_color)
                .group_hover(group_name.clone(), move |s| {
                    s.text_color(if readonly { p.accent_ink } else { p.text2 })
                })
                .child(inherited_icon(icon, 16.)),
        );
    if !rail {
        let thumb_shadow = BoxShadow::new(px(0.), px(1.), p.shadow_thumb.into()).blur_radius(px(2.));
        item = item
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(TEXT_SM))
                    .font_family(FONT_UI)
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(relative(1.4))
                    .child("Boss 练习"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .w(px(30.))
                    .h(px(17.))
                    .p(px(2.))
                    .rounded(px(8.5))
                    .bg(if readonly { p.accent } else { p.line_strong })
                    .when(readonly, |d| d.justify_end())
                    .when(!readonly, |d| d.justify_start())
                    .child(
                        div()
                            .size(px(13.))
                            .rounded(px(6.5))
                            .bg(p.surface)
                            .shadow(vec![thumb_shadow]),
                    ),
            );
    }
    item.a11y_disabled(!enabled).into_any_element()
}

/// B5 tool entry (打开存档位置): same visual language as
/// `settings_item`, without a long-lived focus handle. `aria_label` is the
/// visible label so UIA can locate the button by its stable name (also in rail
/// mode, where only the icon is shown).
#[allow(clippy::too_many_arguments)]
fn tool_item(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    description: &'static str,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
    handler: fn(&mut GraceApp, &mut Window, &mut Context<GraceApp>),
) -> Stateful<Div> {
    let height = if rail {
        if compact_h {
            32.
        } else {
            38.
        }
    } else if compact_h {
        32.
    } else {
        34.
    };
    let group_name: SharedString = format!("nav-tool-{id}").into();
    let p_tip = *p;
    let mut item = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .aria_description(description)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .h(px(height))
        .rounded(px(if rail { 10. } else { 9. }))
        .text_color(p.text2)
        .when(rail, move |d| {
            d.w(px(44.))
                .justify_center()
                .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                .tooltip(move |_, cx| widgets::tooltip_view(label, &p_tip, cx))
        })
        .when(!rail, |d| {
            d.w_full().gap(px(9.)).pl(px(10.)).pr(px(10.))
        })
        .hover(move |s| s.bg(p.nav_hover).text_color(p.text))
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(move |this, _, window, cx| handler(this, window, cx)))
        .group(group_name.clone())
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .text_color(p.text3)
                .group_hover(group_name.clone(), move |s| s.text_color(p.text2))
                .child(inherited_icon(icon, 16.)),
        );
    if !rail {
        item = item.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(TEXT_SM))
                .font_family(FONT_UI)
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(1.4))
                .child(label),
        );
    }
    item
}

#[allow(clippy::too_many_arguments)]
fn launch_profile_deck(
    profile: Option<&gracevault_app::model::SaveProfile>,
    profile_line: String,
    launch_sub: String,
    unbound_mod: bool,
    multi_profiles: bool,
    menu_open: bool,
    menu_seq: u64,
    switch_seq: u64,
    game_running: bool,
    launching: bool,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    handle: &FocusHandle,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let launch_title = if launching {
        "正在启动…"
    } else if game_running {
        "游戏运行中"
    } else if unbound_mod {
        "绑定并开始"
    } else {
        "开始游戏"
    };
    let launch_tip: SharedString = if launching {
        "正在启动艾尔登法环…".into()
    } else if game_running {
        "艾尔登法环正在运行中".into()
    } else if unbound_mod {
        "当前 Mod 存档尚未绑定启动程序，点击前往绑定".into()
    } else {
        "按当前存档绑定的启动路径开始游戏".into()
    };
    let switch_tip: SharedString = match profile {
        Some(pr) => format!(
            "{}（{}）· {}（点击切换存档或配置启动路径）",
            pr.display_name, pr.filename, launch_sub
        )
        .into(),
        None => "点击查看档案与配置启动路径".into(),
    };
    let enabled = !launching;
    let p_tip = *p;

    if rail {
        let switch_icon = if multi_profiles {
            IconName::ArrowLeftRight
        } else {
            IconName::SlidersHorizontal
        };
        return div()
            .id("launch-profile-deck")
            .flex()
            .flex_col()
            .items_center()
            .flex_shrink_0()
            .p(px(4.))
            .gap(px(4.))
            .rounded(px(12.))
            .bg(p.profile_bg)
            .border_1()
            .border_color(if unbound_mod { p.warn_border } else { p.line })
            .child(
                div()
                    .id("profile-card")
                    .role(Role::Button)
                    .aria_label(launch_title)
                    .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                    .tooltip(move |_, cx| widgets::tooltip_view(launch_tip.clone(), &p_tip, cx))
                    .focusable()
                    .tab_stop(enabled)
                    .track_focus(handle)
                    .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.bg(p.accent_hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.act_start_game(window, cx)
                            }))
                    })
                    .when(!enabled, |d| d.opacity(0.65).cursor_default())
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(if game_running {
                        p.success_soft
                    } else if unbound_mod {
                        p.warn_soft
                    } else {
                        p.accent
                    })
                    .child(img(app_icon()).size_full().object_fit(ObjectFit::Cover)),
            )
            .child(
                div()
                    .id("sidebar-profile-switcher")
                    .role(Role::Button)
                    .aria_label("档案与启动路径")
                    .aria_keyshortcuts("Ctrl+P")
                    .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                    .tooltip(move |_, cx| {
                        widgets::tooltip_view_with_shortcut(
                            switch_tip.clone(),
                            Some("Ctrl+P".into()),
                            &p_tip,
                            cx,
                        )
                    })
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act_toggle_profile_menu(window, cx)
                    }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(34.))
                    .h(px(26.))
                    .rounded(px(7.))
                    .when(menu_open, |d| d.bg(p.accent_soft))
                    .hover(move |s| s.bg(p.hover))
                    .text_color(if menu_open {
                        p.accent_ink
                    } else if unbound_mod {
                        p.warn
                    } else {
                        p.text2
                    })
                    .child(inherited_icon(switch_icon, 14.)),
            );
    }

    let right_icon_el = if multi_profiles {
        let chevron_color = if menu_open { p.accent_ink } else { p.text3 };
        if menu_seq > 0 {
            svg()
                .path(IconName::ChevronDown.path())
                .flex_shrink_0()
                .size(px(13.))
                .text_color(chevron_color)
                .with_animation(
                    ("side-profile-chevron", menu_seq),
                    Animation::new(Duration::from_millis(180)).with_easing(ease_out_cubic),
                    move |el, delta| {
                        let angle = if menu_open {
                            delta * 0.5
                        } else {
                            (1.0 - delta) * 0.5
                        };
                        el.with_transformation(Transformation::rotate(percentage(angle)))
                    },
                )
                .into_any_element()
        } else {
            svg()
                .path(IconName::ChevronDown.path())
                .flex_shrink_0()
                .size(px(13.))
                .text_color(chevron_color)
                .when(menu_open, |s| {
                    s.with_transformation(Transformation::rotate(percentage(0.5)))
                })
                .into_any_element()
        }
    } else {
        svg()
            .path(IconName::SlidersHorizontal.path())
            .flex_shrink_0()
            .size(px(13.))
            .text_color(if menu_open { p.accent_ink } else { p.text3 })
            .into_any_element()
    };

    let sub_color = if unbound_mod { p.warn } else { p.text3 };
    let sub_el = if switch_seq > 0 {
        div()
            .truncate()
            .text_size(px(TEXT_XS))
            .font_family(FONT_UI)
            .font_weight(if unbound_mod {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .line_height(relative(1.25))
            .text_color(sub_color)
            .child(launch_sub.clone())
            .with_animation(
                ("side-launch-sub-switch", switch_seq),
                Animation::new(Duration::from_millis(200)).with_easing(ease_out_cubic),
                |el, t| el.opacity(0.4 + 0.6 * t),
            )
            .into_any_element()
    } else {
        div()
            .truncate()
            .text_size(px(TEXT_XS))
            .font_family(FONT_UI)
            .font_weight(if unbound_mod {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .line_height(relative(1.25))
            .text_color(sub_color)
            .child(launch_sub.clone())
            .into_any_element()
    };

    let avatar_el = if switch_seq > 0 {
        div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(px(28.))
            .rounded(px(7.))
            .overflow_hidden()
            .child(img(app_icon()).size_full().object_fit(ObjectFit::Cover))
            .with_animation(
                ("side-avatar-switch", switch_seq),
                Animation::new(Duration::from_millis(200)).with_easing(ease_out_cubic),
                |el, t| el.opacity(0.5 + 0.5 * t),
            )
            .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(px(28.))
            .rounded(px(7.))
            .overflow_hidden()
            .child(img(app_icon()).size_full().object_fit(ObjectFit::Cover))
            .into_any_element()
    };

    let switcher_row = div()
        .id("sidebar-profile-switcher")
        .role(Role::Button)
        .aria_label(format!("档案与启动路径，当前：{profile_line}，{launch_sub}"))
        .aria_keyshortcuts("Ctrl+P")
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| {
            widgets::tooltip_view_with_shortcut(
                switch_tip.clone(),
                Some("Ctrl+P".into()),
                &p_tip,
                cx,
            )
        })
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .cursor_pointer()
        .when(menu_open, |d| d.bg(p.accent_soft))
        .hover(move |s| {
            s.bg(if menu_open {
                p.accent_soft2
            } else {
                p.hover
            })
        })
        .on_click(cx.listener(|this, _, window, cx| this.act_toggle_profile_menu(window, cx)))
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .rounded(px(8.))
        .px(px(6.))
        .py(px(5.))
        .child(avatar_el)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .gap(px(1.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(TEXT_XS))
                        .font_family(FONT_UI)
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(relative(1.25))
                        .text_color(p.text)
                        .child(profile_line),
                )
                .child(sub_el),
        )
        .child(right_icon_el);

    let (btn_bg, btn_fg, btn_border, btn_hover) = if game_running {
        (p.success_soft, p.success, Some(p.success_border), p.success_soft)
    } else if unbound_mod {
        (p.warn_soft, p.warn, Some(p.warn_border), p.hover)
    } else {
        (p.accent, p.on_accent, None, p.accent_hover)
    };
    let btn_icon = if launching {
        svg()
            .path(IconName::LoaderCircle.path())
            .flex_shrink_0()
            .size(px(12.))
            .text_color(btn_fg)
            .with_animation(
                "launch-spinner",
                Animation::new(Duration::from_millis(850)).repeat(),
                |el, delta| el.with_transformation(Transformation::rotate(percentage(delta))),
            )
            .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .text_color(btn_fg)
            .child(inherited_icon(IconName::Play, 12.))
            .into_any_element()
    };

    let launch_btn = div()
        .id("profile-card")
        .role(Role::Button)
        .aria_label(launch_title)
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(launch_tip.clone(), &p_tip, cx))
        .focusable()
        .tab_stop(enabled)
        .track_focus(handle)
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(btn_hover))
                .active(|s| s.opacity(0.88))
                .on_click(cx.listener(|this, _, window, cx| this.act_start_game(window, cx)))
        })
        .when(!enabled, |d| d.opacity(0.7).cursor_default())
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .w_full()
        .h(px(if compact_h { 30. } else { 34. }))
        .rounded(px(8.))
        .bg(btn_bg)
        .when_some(btn_border, |d, bc| d.border_1().border_color(bc))
        .shadow(vec![soft_shadow(p)])
        .child(btn_icon)
        .child(
            div()
                .text_size(px(TEXT_SM))
                .font_family(FONT_UI)
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(relative(1.1))
                .text_color(btn_fg)
                .whitespace_nowrap()
                .child(launch_title),
        );

    div()
        .id("launch-profile-deck")
        .flex()
        .flex_col()
        .w_full()
        .flex_shrink_0()
        .rounded(px(12.))
        .bg(p.profile_bg)
        .border_1()
        .border_color(if unbound_mod { p.warn_border } else { p.line })
        .p(px(7.))
        .gap(px(6.))
        .child(switcher_row)
        .child(launch_btn)
}
