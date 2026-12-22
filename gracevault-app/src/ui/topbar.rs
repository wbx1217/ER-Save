//! Batch 2 content bar: page title + count, search field, and the two save
//! buttons. Layout follows review 5: 34 px tall (32 compact), title 20/19 px,
//! search 220x32 (190 rail, 176 at <= 900, 180x30 compact), quiet "保存并收藏"
//! and accent "保存当前存档" buttons.
//!
//! The B2 bar intentionally has no automatic-backup controls, no journal and no
//! launch-game action. Save buttons never turn green: success is reported by
//! the toast / undo affordance in the root shell.

use crate::app::GraceApp;
use crate::ui::widgets;
use gracevault_app::model::{Busy, ViewKind};
use gracevault_app::theme::{FONT_MONO, FONT_UI, Palette};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

fn focus_ring(color: impl Into<Hsla>) -> Vec<BoxShadow> {
    let color: Hsla = color.into();
    vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.))]
}

fn keycap(label: &'static str, p: &Palette, on_accent: bool, quiet: bool) -> Div {
    let (bg, border, fg) = if on_accent {
        (p.kbd_accent_bg, p.kbd_accent_border, p.on_accent)
    } else if quiet {
        (p.surface, p.kbd_border, p.kbd_text)
    } else {
        (p.kbd_bg, p.kbd_border, p.kbd_text)
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(px(19.))
        .px(px(5.))
        .rounded(px(5.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .font_family(FONT_MONO)
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .line_height(relative(1.0))
        .whitespace_nowrap()
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn save_button(
    id: &'static str,
    label: String,
    aria_label: String,
    description: String,
    keyshortcuts: &'static str,
    icon: IconName,
    icon_size: f32,
    primary: bool,
    height: f32,
    enabled: bool,
    kbd_label: &'static str,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if primary { p.on_accent } else { p.text2 };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria_label)
        .aria_description(description)
        .aria_keyshortcuts(keyshortcuts)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(height))
        .px(px(11.))
        .rounded(px(9.))
        .border_1()
        .text_size(px(12.))
        .font_family(FONT_UI)
        .font_weight(if primary {
            FontWeight::SEMIBOLD
        } else {
            FontWeight(550.)
        })
        .line_height(relative(1.0))
        .whitespace_nowrap()
        .flex_shrink_0()
        .when(primary, |d| {
            d.bg(p.accent)
                .border_color(p.accent)
                .text_color(p.on_accent)
                .shadow(vec![BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.08)).blur_radius(px(2.))])
        })
        .when(!primary, |d| d.border_color(p.line).text_color(p.text2))
        .when(enabled, move |d| {
            d.cursor_pointer()
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .hover(move |s| {
                    if primary {
                        s.bg(p.accent_hover).border_color(p.accent_hover)
                    } else {
                        s.bg(p.surface2).border_color(p.line_strong).text_color(p.text)
                    }
                })
                .active(move |s| {
                    if primary {
                        s.opacity(0.86)
                    } else {
                        s.bg(p.hover)
                    }
                })
                .on_click(on_click)
        })
        .when(!enabled, |d| d.opacity(0.5))
        .child(widgets::icon_el(icon, icon_size, fg))
        .child(label)
        .child(
            keycap(kbd_label, p, primary, !primary).when(primary, |d| d.ml(px(2.))),
        )
}

pub fn render(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact_w: bool,
    compact_h: bool,
) -> AnyElement {
    let kind = app.model.state.view.kind;
    let title = match kind {
        ViewKind::All => "全部快照",
        ViewKind::Starred => "已收藏",
        ViewKind::Recycle => "回收站",
    };
    let total = app.model.state.output.title_count;
    let count_text = match kind {
        ViewKind::Recycle => format!("{total} 项"),
        _ => format!("{total} 个时刻"),
    };

    let viewport_w = window.viewport_size().width;
    let narrow = viewport_w <= px(900.);
    let title_size = if compact_h || narrow { 19. } else { 20. };

    // Review 5 breakpoints: compact height (<= 680 outer) wins over the rail
    // and <= 900 rules; rail uses 190, <= 900 uses 176, wide uses 220.
    let search_w = if compact_h {
        180.
    } else if narrow {
        176.
    } else if compact_w {
        190.
    } else {
        220.
    };
    let search_h = if compact_h { 30. } else { 32. };
    let tools_gap = if compact_h {
        6.
    } else if compact_w {
        7.
    } else {
        8.
    };
    let bar_gap = if narrow { 10. } else { 16. };
    let bar_h = if compact_h { 32. } else { 34. };
    let btn_h = if compact_h { 32. } else { 34. };

    // --- title ---------------------------------------------------------
    let title_el = div()
        .id("page-title-wrap")
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(format!("{title}，{count_text}"))
        .flex()
        .items_baseline()
        .gap(px(8.))
        .min_w(px(0.))
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(title_size))
                .font_family(FONT_UI)
                .font_weight(FontWeight(650.))
                .line_height(relative(1.35))
                .text_color(p.text)
                .child(title),
        )
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                // Contains Chinese (`个时刻`); keep the UI family rather than
                // the digits-only display face.
                .font_family(FONT_UI)
                .text_size(px(11.))
                .font_weight(FontWeight(450.))
                .line_height(relative(1.5))
                .text_color(p.text3)
                .child(count_text),
        );

    // --- search --------------------------------------------------------
    let query = app.model.state.view.query.clone();
    let has_query = !query.is_empty();
    let search_focused = app.search_input.read(cx).focus_handle(cx).is_focused(window);

    let mut search = div()
        .id("search-box")
        .flex()
        .items_center()
        .gap(px(7.))
        .flex_shrink_0()
        .w(px(search_w))
        .h(px(search_h))
        .pl(px(10.))
        .pr(px(8.))
        .rounded(px(9.))
        .bg(p.field)
        .border_1()
        .border_color(if search_focused { p.accent } else { p.line })
        .shadow(vec![
            BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.025)).blur_radius(px(1.))
        ])
        .when(search_focused, move |d| {
            d.shadow(vec![
                BoxShadow::new(px(0.), px(0.), p.focus_ring.into()).spread_radius(px(3.))
            ])
        })
        .when(!search_focused, move |d| {
            d.hover(move |s| s.border_color(p.line_strong))
        })
        .child(widgets::icon_el(IconName::Search, 15., p.text3))
        .child(
            Input::new(&app.search_input)
                .appearance(false)
                .bordered(false)
                .aria_label("搜索时刻、地点或角色")
                .text_color(p.text)
                .font_family(FONT_UI)
                .text_size(px(12.5))
                .font_weight(FontWeight(450.))
                .flex_1()
                .min_w(px(0.))
                .h(px(if compact_h { 24. } else { 26. })),
        );
    if has_query {
        let p_tip = *p;
        search = search.child(
            div()
                .id("search-clear")
                .role(Role::Button)
                .aria_label("清除搜索")
                .tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                .tooltip(move |_, cx| {
                    widgets::tooltip_view_with_shortcut(
                        "清除搜索",
                        Some("Esc".into()),
                        &p_tip,
                        cx,
                    )
                })
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(20.))
                .rounded(px(5.))
                .text_color(p.text3)
                .hover(move |s| s.bg(p.hover).text_color(p.text))
                .focus_visible(move |s| s.shadow(focus_ring(p.focus)))
                .on_click(cx.listener(|this, _, window, cx| this.act_search_clear(window, cx)))
                .child(widgets::icon_el(IconName::X, 13., p.text3)),
        );
    } else {
        search = search.child(widgets::kbd("/", p, false));
    }

    // --- save buttons --------------------------------------------------
    let busy = app.model.state.busy;
    let active = app.model.state.active_profile.as_ref();
    let has_profile = active.is_some();
    let on_disk = active.map(|profile| profile.on_disk).unwrap_or(false);
    let can_save = has_profile && on_disk && busy.is_idle();
    let saving = busy == Busy::Saving;
    let save_label = if saving {
        "正在保存…".to_string()
    } else {
        "保存当前存档".to_string()
    };
    let disabled_reason = if !has_profile {
        "尚未发现存档，无法保存"
    } else if !on_disk {
        "原存档文件不存在，无法保存当前存档"
    } else if !busy.is_idle() {
        busy.label()
    } else {
        ""
    };

    let star_description = if disabled_reason.is_empty() {
        "保存当前存档并收藏 (Shift+F8)".to_string()
    } else {
        format!("保存当前存档并收藏 (Shift+F8)：{disabled_reason}")
    };
    let save_description = if disabled_reason.is_empty() {
        "保存当前存档 (F8)".to_string()
    } else {
        format!("保存当前存档 (F8)：{disabled_reason}")
    };
    let star_aria = if disabled_reason.is_empty() {
        "保存并收藏".to_string()
    } else {
        format!("保存并收藏（不可用：{disabled_reason}）")
    };
    let save_aria = if disabled_reason.is_empty() {
        save_label.clone()
    } else if saving {
        // While saving, the visible label already is the progress message.
        save_label.clone()
    } else {
        format!("{save_label}（不可用：{disabled_reason}）")
    };

    let star_button = save_button(
        "save-star-btn",
        "保存并收藏".to_string(),
        star_aria,
        star_description,
        "Shift+F8",
        IconName::Star,
        16.,
        false,
        btn_h,
        can_save,
        "Shift+F8",
        p,
        cx.listener(|this, _, window, cx| this.act_save(true, window, cx)),
    );
    let save_button = save_button(
        "save-btn",
        save_label,
        save_aria,
        save_description,
        "F8",
        IconName::Plus,
        14.,
        true,
        btn_h,
        can_save,
        "F8",
        p,
        cx.listener(|this, _, window, cx| this.act_save(false, window, cx)),
    );
    // Keep disabled save buttons discoverable (role + name + reason) while
    // telling assistive technology they are not actionable.
    let star_el = if can_save {
        star_button.into_any_element()
    } else {
        let p_tip = *p;
        let reason: SharedString = disabled_reason.into();
        star_button
            .when(!reason.is_empty(), move |d| {
                let r = reason.clone();
                d.tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                    .tooltip(move |_, cx| widgets::tooltip_view(r.clone(), &p_tip, cx))
            })
            .a11y_disabled(true)
            .into_any_element()
    };
    let save_el = if can_save {
        save_button.into_any_element()
    } else {
        let p_tip = *p;
        let reason: SharedString = disabled_reason.into();
        save_button
            .when(!reason.is_empty(), move |d| {
                let r = reason.clone();
                d.tooltip_show_delay(widgets::TOOLTIP_SHOW_DELAY)
                    .tooltip(move |_, cx| widgets::tooltip_view(r.clone(), &p_tip, cx))
            })
            .a11y_disabled(true)
            .into_any_element()
    };

    div()
        .id("content-bar")
        .flex()
        .items_center()
        .justify_between()
        .gap(px(bar_gap))
        .w_full()
        .h(px(bar_h))
        .flex_shrink_0()
        .child(title_el)
        .child(
            div()
                .id("content-tools")
                .flex()
                .items_center()
                .gap(px(tools_gap))
                .flex_shrink_0()
                .min_w(px(0.))
                .child(search)
                .child(star_el)
                .child(save_el),
        )
        .into_any_element()
}
