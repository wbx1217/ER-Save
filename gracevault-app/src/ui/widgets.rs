//! Shared review-5 widgets. All colors/sizes come from `theme`; callbacks are
//! supplied by the shell so these stay presentation-only.

use std::time::Duration;

use gracevault_app::theme::{FONT_MONO, FONT_UI, Palette, TEXT_BASE, TEXT_SM, TEXT_XS};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Default tooltip hover delay (snappy native desktop feel).
pub const TOOLTIP_SHOW_DELAY: Duration = Duration::from_millis(320);

struct TooltipView {
    text: SharedString,
    shortcut: Option<SharedString>,
    p: Palette,
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.p;
        let mut pill = div()
            .id("gv-tooltip")
            .role(Role::Tooltip)
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(7.))
            .bg(p.toast_bg)
            .shadow(vec![
                BoxShadow::new(px(0.), px(4.), p.shadow_toast.into()).blur_radius(px(12.)),
            ])
            .text_size(px(TEXT_SM))
            .font_family(FONT_UI)
            .font_weight(FontWeight::MEDIUM)
            .line_height(relative(1.3))
            .text_color(p.toast_text)
            .whitespace_nowrap()
            .child(self.text.clone());

        if let Some(shortcut) = self.shortcut.clone() {
            pill = pill.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(18.))
                    .px(px(5.))
                    .rounded(px(4.))
                    .bg(p.kbd_accent_bg)
                    .text_color(p.toast_text)
                    .font_family(FONT_MONO)
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(relative(1.0))
                    .child(shortcut),
            );
        }

        // Small breathing margin around the pill so cursor-anchored or
        // edge-flipped tooltips never crowd the pointer or viewport edge.
        div().p(px(6.)).child(pill)
    }
}

/// Build a semantic tooltip `AnyView` for GPUI's native `.tooltip(...)`.
pub fn tooltip_view(text: impl Into<SharedString>, p: &Palette, cx: &mut App) -> AnyView {
    tooltip_view_with_shortcut(text, None, p, cx)
}

/// Build a semantic tooltip `AnyView` with an optional trailing shortcut keycap.
pub fn tooltip_view_with_shortcut(
    text: impl Into<SharedString>,
    shortcut: Option<SharedString>,
    p: &Palette,
    cx: &mut App,
) -> AnyView {
    let text: SharedString = text.into();
    let p = *p;
    cx.new(|_| TooltipView { text, shortcut, p }).into()
}

pub fn icon_el(name: IconName, size: f32, color: impl Into<Hsla>) -> AnyElement {
    Icon::new(name)
        .with_size(px(size))
        .text_color(color)
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Quiet,
    Soft,
    DangerOutline,
    DangerFill,
}

/// A compact button matching review 5 (12 px / 550, radius 9, height 34 or
/// compact 32). Single-layer rounded element so hover, active press, border,
/// and focus ring share the exact same 9 px corners.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    variant: ButtonVariant,
    p: &Palette,
    height: f32,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let (bg, hover_bg, fg, hover_fg, border, hover_border, weight) = match variant {
        ButtonVariant::Primary => (
            p.accent,
            p.accent_hover,
            p.on_accent,
            p.on_accent,
            p.accent,
            p.accent_hover,
            FontWeight::SEMIBOLD,
        ),
        ButtonVariant::Quiet => (
            p.surface,
            p.surface2,
            p.text2,
            p.text,
            p.line,
            p.line_strong,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::Soft => (
            p.surface2,
            p.hover,
            p.text2,
            p.text,
            p.line,
            p.line_strong,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::DangerOutline => (
            p.surface,
            p.danger_soft,
            p.danger,
            p.danger,
            p.danger_border,
            p.danger,
            FontWeight::MEDIUM,
        ),
        ButtonVariant::DangerFill => (
            p.danger_fill,
            p.danger_fill_hover,
            p.danger_on,
            p.danger_on,
            p.danger_fill,
            p.danger_fill_hover,
            FontWeight::SEMIBOLD,
        ),
    };
    let is_quiet = matches!(variant, ButtonVariant::Quiet);
    let needs_border = matches!(variant, ButtonVariant::Quiet | ButtonVariant::DangerOutline);
    let active_quiet_bg = p.hover;
    let focus_c = p.focus;
    let effective_fg = if enabled { fg } else { p.text3 };
    let mut btn = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_string())
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(height))
        .px(px(11.))
        .rounded(px(9.))
        .when(needs_border, |d| {
            d.border_1()
                .border_color(if enabled { border } else { p.line })
        })
        .bg(if enabled { bg } else { p.surface2 })
        .text_size(px(TEXT_SM))
        .font_family(FONT_UI)
        .font_weight(weight)
        .text_color(effective_fg)
        .flex_shrink_0()
        .when(enabled, move |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    let s = s.bg(hover_bg).text_color(hover_fg);
                    if needs_border {
                        s.border_color(hover_border)
                    } else {
                        s
                    }
                })
                .active(move |s| {
                    if is_quiet {
                        s.bg(active_quiet_bg)
                    } else {
                        s.opacity(0.84)
                    }
                })
                .focus_visible(move |s| {
                    s.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), focus_c.into()).spread_radius(px(2.)),
                    ])
                })
                .on_click(on_click)
        })
        .when(!enabled, |d| d.opacity(0.6).cursor_default());
    if let Some(icon) = icon {
        btn = btn.child(icon_el(icon, 14., effective_fg));
    }
    btn.child(div().whitespace_nowrap().child(label))
}

#[allow(dead_code)]
pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: &'static str,
    p: &Palette,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let p_tip = *p;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .tooltip_show_delay(TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| tooltip_view(label, &p_tip, cx))
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(px(7.))
        .text_color(if enabled { p.text3 } else { p.text3.opacity(0.45) })
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(p.hover).text_color(p.text))
                .on_click(on_click)
        })
        .child(icon_el(
            name,
            15.,
            if enabled { p.text3 } else { p.text3.opacity(0.45) },
        ))
}

#[allow(dead_code)]
pub fn link_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_string())
        .cursor_pointer()
        .px(px(5.))
        .py(px(3.))
        .rounded(px(6.))
        .text_size(px(TEXT_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.accent_ink)
        .hover(move |s| s.bg(p.accent_soft))
        .child(label)
        .on_click(on_click)
}

/// Keycap pill: 19 px high, mono TEXT_XS, radius 5 (borderless surface elevation).
pub fn kbd(label: impl Into<SharedString>, p: &Palette, on_accent: bool) -> Div {
    let label: SharedString = label.into();
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(19.))
        .px(px(5.))
        .rounded(px(5.))
        .bg(if on_accent {
            p.kbd_accent_bg
        } else {
            p.kbd_bg
        })
        .text_color(if on_accent { p.on_accent } else { p.kbd_text })
        .font_family(FONT_MONO)
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}

/// A hairline divider (`design .rule`).
pub fn rule(p: &Palette) -> Div {
    div().w_full().h(px(1.)).bg(p.line)
}

/// Small section label used by settings.
#[allow(dead_code)]
pub fn caption(text: impl Into<SharedString>, p: &Palette, color: Option<Rgba>) -> Div {
    div()
        .text_size(px(TEXT_XS))
        .font_family(FONT_UI)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color.unwrap_or(p.text3))
        .child(text.into())
}

/// Pill-shaped small count used in settings/prune confirmations.
#[allow(dead_code)]
pub fn badge(text: impl Into<SharedString>, fg: Rgba, bg: Rgba) -> Div {
    div()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(bg)
        .text_color(fg)
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

/// A centered empty-state block (list or inspector).
pub fn empty_block(
    icon: IconName,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    p: &Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .w_full()
        .h_full()
        .min_h(px(180.))
        .px(px(20.))
        .py(px(28.))
        .text_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(20.))
                .bg(p.surface2)
                .text_color(p.text3)
                .child(icon_el(icon, 20., p.text3)),
        )
        .child(
            div()
                .text_size(px(TEXT_BASE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(p.text3)
                .child(body.into()),
        )
}
