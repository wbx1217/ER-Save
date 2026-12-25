//! Storage usage metrics and manual recycle cleanup tab for Settings.

use crate::app::GraceApp;
use crate::ui::inspector::format_bytes;
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::{SettingsModal, VaultStorageStats};
use gracevault_app::theme::{FONT_NUM, Palette, TEXT_BASE, TEXT_LG, TEXT_SM, TEXT_XS};
use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::*;

fn render_storage_metrics(stats: &VaultStorageStats, p: &Palette) -> Div {
    let total_disk = format_bytes(stats.total_disk_bytes());
    let raw_total = format_bytes(stats.raw_total_bytes);
    let savings = stats.savings_percent();
    let recycle_note = if stats.restore_point_count > 0 {
        format!(
            "回收站 {} 项 · 还原点 {}",
            stats.recycle_count, stats.restore_point_count
        )
    } else {
        format!("回收站 {} 项", stats.recycle_count)
    };
    let disk_sub_text = if stats.raw_total_bytes > 0 {
        format!("原始 {raw_total}")
    } else {
        "暂无存档数据".to_string()
    };

    let mut disk_head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(15.))
                .text_color(p.text3)
                .child("磁盘占用"),
        );
    if stats.raw_total_bytes > 0 && savings > 0 {
        disk_head = disk_head.child(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(p.success_soft)
                .border_1()
                .border_color(p.success_border)
                .font_family(FONT_NUM)
                .text_size(px(TEXT_XS))
                .line_height(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.success)
                .whitespace_nowrap()
                .child(format!("节省 {savings}%")),
        );
    }

    let disk_tile = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .flex_1()
        .min_w(px(0.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(disk_head)
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(total_disk),
        )
        .child(
            div()
                .text_size(px(TEXT_XS))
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
        .px(px(14.))
        .py(px(12.))
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(15.))
                .text_color(p.text3)
                .child("存档数量"),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .text_size(px(TEXT_LG))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(format!("{} 条", stats.active_count)),
        )
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(15.))
                .text_color(p.text3)
                .whitespace_normal()
                .child(recycle_note),
        );

    div()
        .flex()
        .items_stretch()
        .gap(px(8.))
        .w_full()
        .child(disk_tile)
        .child(count_tile)
}

pub(super) fn render_storage_tab(
    cx: &mut Context<GraceApp>,
    p: &Palette,
    modal: &SettingsModal,
    locked: bool,
    cleaning: bool,
    row_btn_h: f32,
) -> Div {
    let mut head = div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text2)
                .child("空间占用"),
        );

    if modal.storage_stats_loading && modal.storage_stats.is_some() {
        head = head.child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .flex_shrink_0()
                .child(widgets::icon_el(IconName::LoaderCircle, 12., p.text3))
                .child(
                    div()
                        .text_size(px(TEXT_XS))
                        .text_color(p.text3)
                        .child("刷新中…"),
                ),
        );
    }

    let mut overview = div()
        .id("settings-storage")
        .role(Role::Group)
        .aria_label("存储空间占用")
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(head);

    if let Some(stats) = modal.storage_stats.as_ref() {
        overview = overview.child(render_storage_metrics(stats, p));
    } else if modal.storage_stats_loading {
        overview = overview.child(
            div()
                .id("settings-storage-loading")
                .role(Role::Status)
                .aria_label("正在统计保险库空间")
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .px(px(14.))
                .py(px(12.))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(widgets::icon_el(IconName::LoaderCircle, 13., p.text3))
                .child(
                    div()
                        .text_size(px(TEXT_SM))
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
        overview = overview.child(
            div()
                .id("settings-storage-error")
                .role(Role::Alert)
                .aria_label(format!("读取存储统计失败：{err}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(10.))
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
                                .text_size(px(TEXT_XS))
                                .line_height(px(16.))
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
        "打开目录",
        Some(IconName::FolderOpen),
        ButtonVariant::Soft,
        p,
        row_btn_h,
        !locked,
        cx.listener(|this, _, window, cx| this.act_open_vault_location(window, cx)),
    )
    .focusable()
    .tab_stop(!locked)
    .a11y_disabled(locked);

    let cleanup_enabled = !locked && !modal.storage_stats_loading;
    let cleanup_label = if cleaning { "正在清理…" } else { "立即清理" };
    let cleanup = widgets::button(
        "settings-cleanup-expired",
        cleanup_label,
        Some(IconName::Trash),
        ButtonVariant::Soft,
        p,
        row_btn_h,
        cleanup_enabled,
        cx.listener(|this, _, window, cx| this.act_cleanup_expired_now(window, cx)),
    )
    .focusable()
    .tab_stop(cleanup_enabled)
    .a11y_disabled(!cleanup_enabled);

    let actions_card = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(10.))
        .bg(p.surface2)
        .border_1()
        .border_color(p.line)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(14.))
                .py(px(11.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(TEXT_BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("保险库目录"),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_XS))
                                .text_color(p.text3)
                                .child("在资源管理器中查看备份文件"),
                        ),
                )
                .child(open_vault),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(14.))
                .py(px(11.))
                .border_t_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(TEXT_BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("清理过期回收站"),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_XS))
                                .text_color(p.text3)
                                .child("立即永久删除到期的回收站项"),
                        ),
                )
                .child(cleanup),
        );

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .w_full()
        .child(overview)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text2)
                        .child("管理"),
                )
                .child(actions_card),
        )
}
