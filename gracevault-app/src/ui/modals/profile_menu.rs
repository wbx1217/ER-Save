//! Profile switcher overlay (方案 A: shown on demand when ≥2 save profiles exist).
//!
//! Each profile card pairs its save identity with its own independent launch
//! executable/script binding so Mod saves (e.g. `.co2`) and vanilla saves
//! (`.sl2`) never launch the wrong binary.

use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::{action_button, icon_only_button};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{is_vanilla_save_filename, ProfileKey, SaveProfile};
use gracevault_app::theme::{
    FONT_MONO, FONT_NUM, FONT_UI, Palette, TEXT_BASE, TEXT_LG, TEXT_SM, TEXT_XS,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn profile_kind_icon(_filename: &str) -> IconName {
    IconName::Gamepad2
}

fn path_basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

fn steam_suffix(steam_id: &str) -> String {
    let chars: Vec<char> = steam_id.chars().collect();
    if chars.len() > 4 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("Steam …{tail}")
    } else {
        format!("Steam {steam_id}")
    }
}

fn render_profile_card(
    pi: usize,
    profile: &SaveProfile,
    is_current: bool,
    multi_steam_ids: bool,
    bound_path: Option<String>,
    display_path: Option<String>,
    browsing: bool,
    busy: bool,
    p: &Palette,
    cx: &mut Context<GraceApp>,
) -> Stateful<Div> {
    let key = ProfileKey::new(profile.steam_id.clone(), profile.filename.clone());
    let vanilla = is_vanilla_save_filename(&profile.filename);
    let unbound_mod = !vanilla && bound_path.is_none();
    let has_custom = display_path.is_some();
    let kind_icon = profile_kind_icon(&profile.filename);
    let actions_locked = browsing || busy;

    let badge_bg = if is_current { p.accent } else { p.surface };
    let badge_fg = if is_current {
        p.on_accent
    } else if unbound_mod {
        p.warn
    } else if vanilla {
        p.accent_ink
    } else {
        p.gold
    };

    let mut title_row = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .min_w(px(0.))
        .flex_wrap()
        .child(
            div()
                .text_size(px(TEXT_BASE))
                .font_family(FONT_UI)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(profile.display_name.clone()),
        );
    if profile.is_readonly && profile.on_disk {
        title_row = title_row.child(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(p.gold_soft)
                .border_1()
                .border_color(p.gold_border)
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.gold)
                .child("只读"),
        );
    }
    if !profile.on_disk {
        title_row = title_row.child(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(p.warn_soft)
                .border_1()
                .border_color(p.warn_border)
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.warn)
                .child("仅备份"),
        );
    }

    let mut info_col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .gap(px(2.))
        .child(title_row);
    if multi_steam_ids {
        info_col = info_col.child(
            div()
                .text_size(px(TEXT_XS))
                .font_family(FONT_NUM)
                .text_color(p.text3)
                .child(steam_suffix(&profile.steam_id)),
        );
    }

    let group_name: SharedString = format!("profile-card-switch-{pi}").into();
    let right_state = if is_current {
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .rounded(px(9.))
                    .bg(p.accent)
                    .child(widgets::icon_el(IconName::Check, 11., p.on_accent)),
            )
            .child(
                div()
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_ink)
                    .child("当前"),
            )
    } else {
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .text_size(px(TEXT_XS))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text3)
            .group_hover(group_name.clone(), move |s| s.text_color(p.accent_ink))
            .child("切换")
            .child(widgets::icon_el(IconName::ChevronRight, 12., p.text3))
    };

    let key_switch = key.clone();
    let upper_row = div()
        .id(("profile-row", pi))
        .role(Role::Button)
        .aria_label(format!(
            "{}{}，{}",
            if is_current { "当前档案：" } else { "切换到：" },
            profile.display_name,
            profile.filename
        ))
        .focusable()
        .tab_stop(!actions_locked)
        .group(group_name)
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .px(px(12.))
        .py(px(11.))
        .rounded_tl(px(10.))
        .rounded_tr(px(10.))
        .when(!actions_locked, |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    s.bg(if is_current {
                        p.accent_soft2
                    } else {
                        p.hover
                    })
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act_choose_profile(key_switch.clone(), window, cx)
                }))
        })
        .when(actions_locked, |d| d.cursor_default())
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(34.))
                .rounded(px(9.))
                .bg(badge_bg)
                .when(!is_current, |d| d.border_1().border_color(p.line))
                .child(widgets::icon_el(kind_icon, 16., badge_fg)),
        )
        .child(info_col)
        .child(right_state)
        .a11y_disabled(actions_locked);

    // Lower launch-path binding bar (stops click propagation so picking never switches accidentally).
    let (launch_icon_color, launch_text, launch_text_color, launch_mono, launch_tip) =
        if let Some(full) = display_path.as_deref() {
            (
                p.accent_ink,
                path_basename(full).to_string(),
                p.text2,
                true,
                SharedString::from(format!("启动路径：{full}")),
            )
        } else if vanilla {
            (
                p.text3,
                "启动：Steam 自动探测".to_string(),
                p.text3,
                false,
                SharedString::from("未手动指定路径时，将自动探测 Steam 版法环"),
            )
        } else {
            (
                p.warn,
                "未绑定启动程序".to_string(),
                p.warn,
                false,
                SharedString::from("Mod 存档必须绑定对应的启动器或脚本，避免误启动原版"),
            )
        };
    let p_tip = *p;
    let mut launch_left = div()
        .id(("profile-launch-info", pi))
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_1()
        .min_w(px(0.))
        .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| widgets::tooltip_view(launch_tip.clone(), &p_tip, cx))
        .child(widgets::icon_el(IconName::Play, 11., launch_icon_color));
    let mut launch_label = div()
        .flex_1()
        .min_w(px(0.))
        .truncate()
        .text_size(px(TEXT_XS))
        .text_color(launch_text_color)
        .child(launch_text);
    if launch_mono {
        launch_label = launch_label.font_family(FONT_MONO);
    } else if unbound_mod {
        launch_label = launch_label.font_weight(FontWeight::SEMIBOLD);
    }
    launch_left = launch_left.child(launch_label);

    let key_browse = key.clone();
    let (bind_label, bind_variant) = if has_custom {
        ("更换", ButtonVariant::Quiet)
    } else if unbound_mod {
        ("绑定启动程序", ButtonVariant::Soft)
    } else {
        ("指定路径", ButtonVariant::Quiet)
    };
    let mut launch_actions = div().flex().items_center().gap(px(4.)).flex_shrink_0().child(
        action_button(
            format!("profile-bind-launch-{pi}"),
            bind_label,
            None,
            bind_variant,
            p,
            24.,
            !actions_locked,
            cx.listener(move |this, _, window, cx| {
                this.act_browse_profile_launch_path(key_browse.clone(), window, cx)
            }),
        )
        .focusable()
        .tab_stop(!actions_locked)
        .a11y_disabled(actions_locked),
    );
    if vanilla {
        let key_detect = key.clone();
        launch_actions = launch_actions.child(
            action_button(
                format!("profile-detect-launch-{pi}"),
                "探测",
                None,
                ButtonVariant::Quiet,
                p,
                24.,
                !actions_locked,
                cx.listener(move |this, _, window, cx| {
                    this.act_detect_profile_launch_path(key_detect.clone(), window, cx)
                }),
            )
            .focusable()
            .tab_stop(!actions_locked)
            .a11y_disabled(actions_locked),
        );
    }
    if has_custom {
        let key_clear = key;
        launch_actions = launch_actions.child(
            action_button(
                format!("profile-clear-launch-{pi}"),
                "清除",
                None,
                ButtonVariant::Quiet,
                p,
                24.,
                !actions_locked,
                cx.listener(move |this, _, window, cx| {
                    this.act_clear_profile_launch_path(key_clear.clone(), window, cx)
                }),
            )
            .focusable()
            .tab_stop(!actions_locked)
            .a11y_disabled(actions_locked),
        );
    }

    let launch_bar = div()
        .id(("profile-launch-bar", pi))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .w_full()
        .px(px(12.))
        .py(px(7.))
        .rounded_bl(px(10.))
        .rounded_br(px(10.))
        .bg(p.surface)
        .border_t_1()
        .border_color(if is_current { p.accent_soft2 } else { p.line })
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(launch_left)
        .child(launch_actions);

    div()
        .id(("profile-card-item", pi))
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(11.))
        .bg(if is_current { p.accent_soft } else { p.surface2 })
        .border_1()
        .border_color(if is_current {
            p.accent
        } else if unbound_mod {
            p.warn_border
        } else {
            p.line
        })
        .overflow_hidden()
        .child(upper_row)
        .child(launch_bar)
}

/// Shared grouped card listing every save profile's independent launch path,
/// reused directly inside Settings → 常规 → 游戏启动.
pub(super) fn render_all_profile_launch_rows(
    app: &GraceApp,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    locked: bool,
    row_btn_h: f32,
) -> Stateful<Div> {
    let profiles = &app.model.state.profiles;
    let active_key = app.model.state.active_key();
    let settings = &app.model.state.settings;
    let distinct_steam_ids: HashSet<&str> = profiles.iter().map(|pr| pr.steam_id.as_str()).collect();
    let multi_steam_ids = distinct_steam_ids.len() >= 2;

    let mut card = div()
        .id("settings-all-profile-launch")
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line);

    for (idx, profile) in profiles.iter().enumerate() {
        let key = ProfileKey::new(profile.steam_id.clone(), profile.filename.clone());
        let is_current = active_key.as_ref().is_some_and(|k| k == &key);
        let vanilla = is_vanilla_save_filename(&profile.filename);
        let bound = settings.launch_path_for_profile(&profile.steam_id, &profile.filename);
        let display = settings
            .display_launch_path_for_profile(&profile.steam_id, &profile.filename)
            .map(str::to_string);
        let unbound_mod = !vanilla && bound.is_none();
        let has_custom = display.is_some();
        let kind_icon = profile_kind_icon(&profile.filename);
        let icon_color = if unbound_mod {
            p.warn
        } else if vanilla {
            p.accent_ink
        } else {
            p.gold
        };

        let mut title_line = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_wrap()
            .child(widgets::icon_el(kind_icon, 13., icon_color))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .font_family(FONT_UI)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(profile.display_name.clone()),
            );
        if is_current {
            title_line = title_line.child(
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(p.accent_soft)
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_ink)
                    .child("当前"),
            );
        }
        if multi_steam_ids {
            title_line = title_line.child(
                div()
                    .font_family(FONT_NUM)
                    .text_size(px(TEXT_XS))
                    .text_color(p.text3)
                    .child(steam_suffix(&profile.steam_id)),
            );
        }

        let (sub_text, sub_color, sub_mono, sub_tip) = if let Some(full) = display.as_deref() {
            (
                path_basename(full).to_string(),
                p.text2,
                true,
                SharedString::from(format!("启动路径：{full}")),
            )
        } else if vanilla {
            (
                "Steam 自动探测".to_string(),
                p.text3,
                false,
                SharedString::from("留空时自动探测 Steam 版艾尔登法环"),
            )
        } else {
            (
                "未绑定启动程序".to_string(),
                p.warn,
                false,
                SharedString::from("Mod 存档需绑定对应的启动器或脚本"),
            )
        };
        let p_tip = *p;
        let mut sub_label = div()
            .flex_1()
            .min_w(px(0.))
            .truncate()
            .text_size(px(TEXT_XS))
            .text_color(sub_color)
            .child(sub_text);
        if sub_mono {
            sub_label = sub_label.font_family(FONT_MONO);
        } else if unbound_mod {
            sub_label = sub_label.font_weight(FontWeight::SEMIBOLD);
        }
        let sub_row = div()
            .id(("settings-profile-launch-info", idx))
            .flex()
            .items_center()
            .gap(px(5.))
            .min_w(px(0.))
            .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
            .tooltip(move |_, cx| widgets::tooltip_view(sub_tip.clone(), &p_tip, cx))
            .child(widgets::icon_el(
                IconName::Play,
                10.,
                if unbound_mod {
                    p.warn
                } else if has_custom {
                    p.accent_ink
                } else {
                    p.text3
                },
            ))
            .child(sub_label);

        let key_browse = key.clone();
        let (browse_label, browse_variant) = if unbound_mod {
            ("绑定", ButtonVariant::Soft)
        } else if has_custom {
            ("更换", ButtonVariant::Quiet)
        } else {
            ("浏览", ButtonVariant::Soft)
        };
        let mut actions = div().flex().items_center().gap(px(4.)).flex_shrink_0().child(
            action_button(
                format!("settings-profile-browse-{idx}"),
                browse_label,
                None,
                browse_variant,
                p,
                row_btn_h,
                !locked,
                cx.listener(move |this, _, window, cx| {
                    this.act_browse_profile_launch_path(key_browse.clone(), window, cx)
                }),
            )
            .focusable()
            .tab_stop(!locked)
            .a11y_disabled(locked),
        );
        if vanilla {
            let key_detect = key.clone();
            actions = actions.child(
                action_button(
                    format!("settings-profile-detect-{idx}"),
                    "探测",
                    None,
                    ButtonVariant::Quiet,
                    p,
                    row_btn_h,
                    !locked,
                    cx.listener(move |this, _, window, cx| {
                        this.act_detect_profile_launch_path(key_detect.clone(), window, cx)
                    }),
                )
                .focusable()
                .tab_stop(!locked)
                .a11y_disabled(locked),
            );
        }
        if has_custom {
            let key_clear = key;
            actions = actions.child(
                action_button(
                    format!("settings-profile-clear-{idx}"),
                    "清除",
                    None,
                    ButtonVariant::Quiet,
                    p,
                    row_btn_h,
                    !locked,
                    cx.listener(move |this, _, window, cx| {
                        this.act_clear_profile_launch_path(key_clear.clone(), window, cx)
                    }),
                )
                .focusable()
                .tab_stop(!locked)
                .a11y_disabled(locked),
            );
        }

        let row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .px(px(14.))
            .py(px(10.))
            .when(idx > 0, |d| d.border_t_1().border_color(p.line))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .flex_1()
                    .min_w(px(0.))
                    .child(title_line)
                    .child(sub_row),
            )
            .child(actions);
        card = card.child(row);
    }

    card
}

pub(super) fn render_profile_menu(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
) -> AnyElement {
    let profiles = app.model.state.profiles.clone();
    let active_key = app.model.state.active_key();
    let settings = app.model.state.settings.clone();
    let browsing = app.game_path_browsing;
    let busy = app.model.is_busy();
    let menu_seq = app.profile_menu_seq;
    let first_handle = app.focus.profile_first.clone();
    let viewport_h = f32::from(window.viewport_size().height);
    let max_dialog_h = (viewport_h - 64.).clamp(300., 560.);

    let distinct_steam_ids: HashSet<&str> = profiles.iter().map(|pr| pr.steam_id.as_str()).collect();
    let multi_steam_ids = distinct_steam_ids.len() >= 2;

    let mut list = div()
        .id("profile-list")
        .role(Role::Group)
        .aria_label("档案列表")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .gap(px(10.))
        .w_full()
        .px(px(16.))
        .py(px(14.));

    if profiles.is_empty() {
        list = list.child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(18.))
                .text_color(p.text2)
                .child("未发现存档。请检查存档位置，或启动游戏后再试。"),
        );
    } else {
        for (pi, profile) in profiles.iter().enumerate() {
            let key = ProfileKey::new(profile.steam_id.clone(), profile.filename.clone());
            let is_current = active_key.as_ref().is_some_and(|k| k == &key);
            let bound = settings
                .launch_path_for_profile(&profile.steam_id, &profile.filename)
                .map(str::to_string);
            let display = settings
                .display_launch_path_for_profile(&profile.steam_id, &profile.filename)
                .map(str::to_string);
            list = list.child(render_profile_card(
                pi,
                profile,
                is_current,
                multi_steam_ids,
                bound,
                display,
                browsing,
                busy,
                p,
                cx,
            ));
        }
    }

    let header = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .px(px(18.))
        .pt(px(15.))
        .pb(px(11.))
        .border_b_1()
        .border_color(p.line)
        .child(widgets::icon_el(IconName::ArrowLeftRight, 15., p.accent_ink))
        .child(
            div()
                .text_size(px(TEXT_LG))
                .font_weight(FontWeight(650.))
                .text_color(p.text)
                .child("档案与启动路径"),
        )
        .child(
            div()
                .px(px(7.))
                .py(px(1.))
                .rounded(px(999.))
                .bg(p.surface2)
                .font_family(FONT_NUM)
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text3)
                .child(format!("共 {} 个", profiles.len())),
        )
        .child(div().flex_1())
        .child(
            icon_only_button(
                "profile-menu-close-x",
                IconName::X,
                "关闭",
                p,
                26.,
                13.,
                !browsing,
                cx.listener(|this, _, window, cx| this.act_close_profile_menu(window, cx)),
            )
            .tab_stop(!browsing)
            .a11y_disabled(browsing),
        );

    let close_h = if compact { 28. } else { 30. };
    let footer = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .w_full()
        .px(px(18.))
        .py(px(10.))
        .border_t_1()
        .border_color(p.line)
        .rounded_bl(px(11.))
        .rounded_br(px(11.))
        .bg(p.chrome)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_XS))
                .text_color(p.text3)
                .child("每个存档独立绑定启动程序，切换后左下角自动联动"),
        )
        .child(
            action_button(
                "profile-menu-close",
                "关闭",
                None,
                ButtonVariant::Quiet,
                p,
                close_h,
                !browsing,
                cx.listener(|this, _, window, cx| this.act_close_profile_menu(window, cx)),
            )
            .focusable()
            .tab_stop(!browsing)
            .a11y_disabled(browsing),
        );

    let dialog = div()
        .id("profile-dialog")
        .role(Role::Dialog)
        .aria_label("档案与启动路径")
        .aria_description("选择当前存档档案，并为每个存档独立绑定启动程序。")
        .track_focus(&first_handle)
        .flex()
        .flex_col()
        .w_full()
        .max_w(px(500.))
        .max_h(px(max_dialog_h))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .overflow_hidden()
        .shadow(dialog_shadow(p))
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(header)
        .child(list)
        .child(footer)
        .with_animation(
            ("profile-dialog-in", menu_seq),
            Animation::new(Duration::from_millis(160)).with_easing(ease_out_cubic),
            |el, t| el.opacity(0.25 + 0.75 * t).mt(px((1.0 - t) * 10.)),
        );

    scrim_layer("profile-layer", p, 24.)
        .when(!browsing, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.act_close_profile_menu(window, cx)))
        })
        .child(dialog)
        .into_any_element()
}
