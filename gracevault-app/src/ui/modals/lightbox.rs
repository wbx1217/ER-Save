//! Full-screen snapshot screenshot lightbox overlay.

use super::scrim_layer;
use crate::app::GraceApp;
use crate::ui::inspector::date_weekday_time;
use crate::ui::widgets;
use gracevault_app::model::LightboxState;
use gracevault_app::theme::{FONT_NUM, Palette, TEXT_BASE, TEXT_SM};
use gpui_kit::assets::IconName;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Lightbox
// ---------------------------------------------------------------------------

pub(super) fn render_lightbox(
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
    let overlay_fg = p.media_overlay_fg;
    let overlay_fg2 = p.hud_subtitle_fg;
    let overlay_bg = p.media_overlay_bg;
    let overlay_hover = p.elevated;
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
        .border_color(p.surface.opacity(0.))
        .bg(overlay_bg)
        .cursor_pointer()
        .hover(move |s| s.bg(overlay_hover))
        .focus(move |s| s.border_color(overlay_fg))
        .track_focus(&app.focus.lightbox_close)
        .tab_stop(true)
        .child(widgets::icon_el(
            IconName::X,
            if compact { 14. } else { 16. },
            overlay_fg,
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
                .text_size(px(TEXT_BASE))
                .line_height(px(19.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(overlay_fg)
                .whitespace_nowrap()
                .truncate()
                .child(lb.title.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
                .font_family(FONT_NUM)
                .text_color(overlay_fg2)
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
            .text_size(px(TEXT_SM))
            .text_color(overlay_fg2)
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
        .border_color(p.hud_border)
        .bg(p.scrim_lightbox)
        .overflow_hidden()
        .shadow(vec![
            BoxShadow::new(px(0.), px(24.), p.shadow_dialog.into()).blur_radius(px(80.))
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

