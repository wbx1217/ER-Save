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
use gracevault_app::theme::{self, FONT_NUM, FONT_UI, Palette, ThemeChoice};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::component::theme::{ActiveTheme as _, Theme as ComponentTheme, ThemeMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::{Arc, OnceLock};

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

fn theme_icon(choice: ThemeChoice) -> IconName {
    match choice {
        ThemeChoice::System => IconName::Monitor,
        ThemeChoice::Light => IconName::Sun,
        ThemeChoice::Dark => IconName::Moon,
    }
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
    BoxShadow::new(
        px(0.),
        px(1.),
        hsla(0., 0., 0., if p.dark { 0.24 } else { 0.05 }),
    )
    .blur_radius(px(2.))
}

fn card_shadow(p: &Palette) -> BoxShadow {
    BoxShadow::new(
        px(0.),
        px(1.),
        hsla(0., 0., 0., if p.dark { 0.18 } else { 0.03 }),
    )
    .blur_radius(px(2.))
}

fn thumb_shadows(p: &Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(
            px(0.),
            px(1.),
            hsla(0., 0., 0., if p.dark { 0.30 } else { 0.08 }),
        )
        .blur_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), hsla(0., 0., 0., 0.04)).spread_radius(px(1.)),
    ]
}

fn side_label(text: &'static str, compact_h: bool, p: &Palette) -> Div {
    div()
        .flex_shrink_0()
        .pt(px(if compact_h { 2. } else { 4. }))
        .pb(px(if compact_h { 6. } else { 8. }))
        .px(px(10.))
        .text_size(px(11.))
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
    let theme_choice = app.theme_choice;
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
            "全部快照",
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
    tools_nav = tools_nav
        .child(tool_item(
            "nav-journal",
            "角色与卷宗",
            IconName::BookOpen,
            "查看当前快照的角色、属性与装备",
            rail,
            compact_h,
            p,
            cx,
            GraceApp::act_open_journal,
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
        .child(tool_item(
            "nav-start-game",
            "启动游戏",
            IconName::Play,
            "启动已配置或自动探测到的艾尔登法环",
            rail,
            compact_h,
            p,
            cx,
            GraceApp::act_start_game,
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

    if rail {
        bottom = bottom.child(theme_cycle_button(theme_choice, p, cx));
    } else {
        bottom = bottom.child(appearance_row(theme_choice, compact_h, p, cx));
    }

    bottom = bottom.child(profile_card(
        active_profile.as_ref(),
        rail,
        compact_h,
        p,
        &app.focus.profile_card,
        cx,
    ));

    if !rail {
        let (dot, halo, label) = match active_profile.as_ref() {
            Some(profile) if profile.on_disk => (
                p.success,
                p.success_soft,
                if app.model.game_running() {
                    "已就绪 · 游戏运行中"
                } else {
                    "已就绪 · 游戏未运行"
                },
            ),
            Some(_) => (p.gold, p.gold_soft, "仅存于备份"),
            None => (p.text3, p.hover, "未就绪"),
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
                        .text_size(px(11.))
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
                    .text_size(px(10.5))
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
            d.bg(p.nav_active)
                .border_1()
                .border_color(p.nav_active_border)
                .shadow(vec![soft_shadow(p)])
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
                    .text_size(px(12.5))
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
                    .text_size(px(11.))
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
            d.bg(p.seg_strong_bg)
                .border_1()
                .border_color(p.line)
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
                .text_size(px(12.))
                .font_family(FONT_UI)
                .font_weight(FontWeight(450.))
                .line_height(relative(1.4))
                .child("设置"),
        );
    }
    item
}

/// B5 tool entry (角色与卷宗 / 打开存档位置 / 启动游戏): same visual language as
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
                .text_size(px(12.))
                .font_family(FONT_UI)
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(1.4))
                .child(label),
        );
    }
    item
}

fn appearance_row(
    choice: ThemeChoice,
    compact_h: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let _ = compact_h;
    div()
        .id("appearance-row")
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .min_h(px(28.))
        .pl(px(8.))
        .pr(px(2.))
        .pb(px(2.))
        .child(
            div()
                .text_size(px(11.5))
                .font_family(FONT_UI)
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text3)
                .line_height(relative(1.4))
                .child("外观"),
        )
        .child(
            div()
                .id("theme-seg")
                .role(Role::Group)
                .aria_label("外观模式")
                .flex()
                .items_center()
                .h(px(28.))
                .p(px(2.))
                .rounded(px(8.))
                .bg(p.seg_strong_bg)
                .child(theme_button(ThemeChoice::System, choice, p, cx))
                .child(theme_button(ThemeChoice::Light, choice, p, cx))
                .child(theme_button(ThemeChoice::Dark, choice, p, cx)),
        )
}

fn theme_button(
    choice: ThemeChoice,
    current: ThemeChoice,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let selected = choice == current;
    let fg = if selected { p.text } else { p.text3 };
    let tip: SharedString = format!("外观：{}", choice.label()).into();
    let p_tip = *p;
    div()
        .id(format!("theme-choice-{}", choice.as_str()))
        .role(Role::Button)
        .aria_label(tip.clone())
        .aria_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        })
        .aria_description("外观模式")
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .w(px(28.))
        .h(px(24.))
        .rounded(px(6.))
        .text_color(fg)
        .when(selected, |d| {
            d.bg(p.seg_thumb).shadow(thumb_shadows(p))
        })
        .when(!selected, move |d| d.hover(move |s| s.text_color(p.text)))
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.act_theme(choice, window, cx)
        }))
        .child(inherited_icon(theme_icon(choice), 14.))
}

fn theme_cycle_button(
    choice: ThemeChoice,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let tip: SharedString = format!("切换外观（当前：{}）", choice.label()).into();
    let p_tip = *p;
    div()
        .id("theme-cycle")
        .role(Role::Button)
        .aria_label(tip.clone())
        .aria_description(format!("外观：{}（点击切换）", choice.label()))
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .size(px(38.))
        .rounded(px(10.))
        .text_color(p.text2)
        .hover(move |s| s.bg(p.nav_hover).text_color(p.text))
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .on_click(cx.listener(|this, _, window, cx| this.act_theme_cycle(window, cx)))
        .child(inherited_icon(theme_icon(choice), 16.))
}

fn profile_card(
    profile: Option<&gracevault_app::model::SaveProfile>,
    rail: bool,
    compact_h: bool,
    p: &Palette,
    handle: &FocusHandle,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let (name, file, has_profile) = match profile {
        Some(profile) => {
            let display = profile.display_name.trim();
            let name = if display.is_empty() {
                "艾尔登法环存档".to_string()
            } else {
                display.to_string()
            };
            let file = if profile.on_disk {
                profile.filename.clone()
            } else {
                format!("仅在备份中 · {}", profile.filename)
            };
            (name, file, true)
        }
        None => ("未发现存档".to_string(), "—".to_string(), false),
    };
    let aria = if has_profile {
        format!("当前档案：{name}，{file}")
    } else {
        format!("当前档案：{name}")
    };

    let readonly = profile.map(|pr| pr.is_readonly).unwrap_or(false);
    let tip: SharedString = if has_profile {
        if readonly {
            format!("档案：{name} · 只读练 Boss（点击切换或调整）").into()
        } else {
            format!("档案：{name}（点击切换档案或开启只读练 Boss）").into()
        }
    } else {
        "未发现存档（点击查看档案）".into()
    };
    let p_tip = *p;

    if rail {
        return div()
            .id("profile-card")
            .role(Role::Button)
            .aria_label(format!("{aria}，打开档案切换"))
            .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
            .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
            .focusable()
            .tab_stop(true)
            .track_focus(handle)
            .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| this.act_toggle_profile_menu(window, cx)))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(px(42.))
            .rounded(px(12.))
            .bg(p.profile_bg)
            .border_1()
            .border_color(p.line)
            .shadow(vec![card_shadow(p)])
            .child(
                img(app_icon())
                    .size(px(30.))
                    .rounded(px(7.))
                    .when(!has_profile, |d| d.opacity(0.55)),
            );
    }

    let avatar_size = if compact_h { 28. } else { 32. };
    let img_size = if compact_h { 23. } else { 26. };
    div()
        .id("profile-card")
        .role(Role::Button)
        .aria_label(format!("{aria}，打开档案切换"))
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(tip.clone(), &p_tip, cx))
        .focusable()
        .tab_stop(true)
        .track_focus(handle)
        .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .on_click(cx.listener(|this, _, window, cx| this.act_toggle_profile_menu(window, cx)))
        .flex()
        .items_center()
        .gap(px(9.))
        .w_full()
        .flex_shrink_0()
        .rounded(px(10.))
        .bg(p.profile_bg)
        .border_1()
        .border_color(p.line)
        .px(px(if compact_h { 8. } else { 9. }))
        .py(px(if compact_h { 6. } else { 8. }))
        .shadow(vec![card_shadow(p)])
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(avatar_size))
                .rounded(px(if compact_h { 8. } else { 9. }))
                .bg(p.avatar_bg)
                .border_1()
                .border_color(p.avatar_border)
                .overflow_hidden()
                .child(
                    img(app_icon())
                        .size(px(img_size))
                        .rounded(px(5.))
                        .when(!has_profile, |d| d.opacity(0.55)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .font_family(FONT_UI)
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(relative(1.25))
                        .text_color(p.text)
                        .child(name),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(10.5))
                        .font_family(FONT_UI)
                        .font_weight(FontWeight(450.))
                        .line_height(relative(1.25))
                        .text_color(p.text3)
                        .child(file),
                ),
        )
}
