//! One-screen character detail modal (角色详情, US-55).

use super::{dialog_shadow, scrim_layer};
use crate::app::GraceApp;
use crate::ui::inspector::{action_button, date_weekday_time, format_bytes, icon_only_button, playtime_zh};
use crate::ui::widgets::{self, ButtonVariant};
use gracevault_app::model::JournalModal;
use gracevault_app::theme::{
    FONT_MONO, FONT_NUM, Palette, TEXT_BASE, TEXT_LG, TEXT_SM, TEXT_XS, tabular_features,
};
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Batch 5 — US-55 character detail modal (角色详情)
// ---------------------------------------------------------------------------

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
        .text_size(px(TEXT_SM))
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
        .gap(px(1.5))
        .min_w(px(86.))
        .flex_1()
        .px(px(9.))
        .py(px(5.5))
        .rounded(px(8.))
        .bg(p.surface)
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(14.))
                .text_color(p.text3)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .font_family(FONT_NUM)
                .font_features(tabular_features())
                .text_size(px(TEXT_BASE))
                .line_height(px(17.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tone)
                .whitespace_nowrap()
                .truncate()
                .child(value),
        )
}

/// Clean, harmonious equipment slot card:
/// - Filled slots share a unified `p.surface` card + crisp 1 px `p.line` border
///   (no jarring yellow-filled talisman boxes). Talismans use a restrained 4 px
///   gold dot beside the slot label for subtle visual hierarchy.
/// - Empty slots recede softly into the outer `p.surface2` container with a
///   low-contrast `—` instead of creating dark muddy cutouts.
fn journal_slot_card(
    slot_label: &'static str,
    item_name: Option<&str>,
    gold_accent: bool,
    p: &Palette,
) -> Div {
    let filled = item_name.is_some_and(|n| !n.trim().is_empty());
    let label_row = div()
        .flex()
        .items_center()
        .gap(px(4.))
        .when(filled && gold_accent, |d| {
            d.child(
                div()
                    .size(px(4.5))
                    .rounded(px(2.25))
                    .flex_shrink_0()
                    .bg(p.gold),
            )
        })
        .child(
            div()
                .text_size(px(TEXT_XS))
                .line_height(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if filled && gold_accent { p.accent_ink } else { p.text3 })
                .when(!filled, |d| d.opacity(0.72))
                .whitespace_nowrap()
                .child(slot_label),
        );
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .min_w(px(0.))
        .px(px(8.5))
        .py(px(5.))
        .rounded(px(7.))
        .bg(if filled { p.surface } else { p.surface2 })
        .border_1()
        .border_color(if filled { p.line } else { p.line.opacity(0.65) })
        .child(label_row)
        .child(
            div()
                .text_size(px(TEXT_SM))
                .line_height(px(16.))
                .font_weight(if filled {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if filled { p.text } else { p.text3 })
                .when(!filled, |d| d.opacity(0.45))
                .truncate()
                .child(if let Some(name) = item_name.filter(|n| !n.trim().is_empty()) {
                    name.trim().to_string()
                } else {
                    "—".to_string()
                }),
        )
}

pub(super) fn render_journal(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    compact: bool,
    journal: &JournalModal,
) -> AnyElement {
    let focus_color = p.focus_ring;
    let viewport = window.viewport_size();
    let viewport_h = f32::from(viewport.height);
    let viewport_w = f32::from(viewport.width);
    let wide_sheet = viewport_w >= 820.;
    let max_dialog_h = (viewport_h - 32.).max(340.);

    // Load optional snapshot thumbnail for the top hero band (0 px when absent).
    let thumb_image = if app.ensure_thumb(journal.snapshot_id) {
        app.image(journal.snapshot_id)
    } else {
        None
    };

    let close_x = icon_only_button(
        "journal-x",
        IconName::X,
        "关闭 (Esc)",
        p,
        28.,
        15.,
        true,
        cx.listener(|this, _, window, cx| this.act_close_journal(window, cx)),
    )
    .track_focus(&app.focus.journal_close)
    .tab_stop(true)
    .focus_visible(move |s| {
        s.shadow(vec![BoxShadow::new(px(0.), px(0.), focus_color.into())
            .blur_radius(px(0.))
            .spread_radius(px(2.))])
    });

    let subtitle = format!(
        "{} · {}",
        if journal.snapshot_title.trim().is_empty() {
            "存档"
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
                .items_end()
                .gap(px(10.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .child(widgets::icon_el(IconName::BookOpen, 16., p.accent_ink))
                        .child(
                            div()
                                .text_size(px(TEXT_LG))
                                .line_height(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("角色详情"),
                        ),
                )
                .child(
                    div()
                        .id("journal-subtitle")
                        .role(Role::Label)
                        .aria_label(subtitle.clone())
                        .flex_1()
                        .min_w(px(0.))
                        .pb(px(1.))
                        .truncate()
                        .font_family(FONT_NUM)
                        .font_features(tabular_features())
                        .text_size(px(TEXT_SM))
                        .line_height(px(15.))
                        .text_color(p.text3)
                        .child(subtitle),
                ),
        )
        .child(close_x);

    let body: AnyElement = if journal.loading {
        journal_status_block(
            "journal-loading",
            Role::Status,
            "正在解析角色详情…".to_string(),
            "正在解析角色详情…".to_string(),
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
        .aria_label("重试加载角色详情")
        .focusable()
        .tab_stop(true);
        div()
            .id("journal-error")
            .role(Role::Alert)
            .aria_label(format!("读取角色详情失败：{err}"))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .w_full()
            .py(px(24.))
            .child(
                div()
                    .text_size(px(TEXT_BASE))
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
            let selected_index = journal.selected_character.min(chars.len() - 1);

            // --- 1. Multi-character switcher (only shown when >1 slot) ------
            let rail_header: Option<Div> = if chars.len() > 1 {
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
                        playtime_zh(ch.playtime_secs)
                    );
                    let hover_bg = p.hover;
                    let btn = div()
                        .id(format!("journal-char-{i}"))
                        .role(Role::Button)
                        .aria_label(label)
                        .aria_description(if selected {
                            "当前选中的角色"
                        } else {
                            "切换到该角色"
                        })
                        .focusable()
                        .tab_stop(true)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .h(px(26.))
                        .px(px(9.))
                        .rounded(px(7.))
                        .when(selected, |d| d.border_1().border_color(p.accent))
                        .bg(if selected { p.accent_soft } else { p.surface2 })
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if selected { p.accent_ink } else { p.text2 })
                        .hover(move |s| s.bg(hover_bg))
                        .active(|s| s.opacity(0.84))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.act_journal_select_character(i, window, cx)
                        }))
                        .child(div().max_w(px(140.)).truncate().child(char_display))
                        .child(
                            div()
                                .font_family(FONT_NUM)
                                .font_features(tabular_features())
                                .text_size(px(TEXT_XS))
                                .text_color(if selected { p.accent_ink } else { p.text3 })
                                .child(format!("Lv.{}", ch.level)),
                        );
                    rail = rail.child(btn);
                }
                Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .w_full()
                        .child(rail)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(TEXT_XS))
                                .text_color(p.text3)
                                .whitespace_nowrap()
                                .child(format!("共 {} 个角色", chars.len())),
                        ),
                )
            } else {
                None
            };

            // --- 2. Top Hero Band: Optional 16:9 Screenshot + Identity/KPIs -
            let ch = &chars[selected_index];
            let char_name = if ch.name.trim().is_empty() {
                "未命名角色".to_string()
            } else {
                ch.name.trim().to_string()
            };
            let location = ch.location_name.trim().to_string();

            let mut title_line = div()
                .flex()
                .items_center()
                .gap(px(7.))
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(TEXT_LG))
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
                        .bg(p.gold_soft)
                        .border_1()
                        .border_color(p.gold_border)
                        .font_family(FONT_NUM)
                        .font_features(tabular_features())
                        .text_size(px(TEXT_SM))
                        .font_weight(FontWeight(700.))
                        .text_color(p.gold)
                        .child(format!("Lv.{}", ch.level)),
                );
            if let Some(st) = ch.stats.as_ref() {
                title_line = title_line.child(
                    div()
                        .px(px(7.))
                        .py(px(1.5))
                        .rounded(px(6.))
                        .bg(p.accent_soft)
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.accent_ink)
                        .child(build_archetype_label(st)),
                );
            }

            // Concise single meta line: `<地点> · 槽位 N` (no raw map_id code).
            let loc_meta = if location.is_empty() {
                format!("槽位 {}", ch.slot_index)
            } else {
                format!("{location} · 槽位 {}", ch.slot_index)
            };
            let loc_line = div()
                .flex()
                .items_center()
                .text_size(px(TEXT_SM))
                .line_height(px(17.))
                .text_color(p.text2)
                .child(loc_meta);

            let mut kpis = div()
                .flex()
                .items_stretch()
                .gap(px(6.))
                .w_full()
                .child(journal_kpi_tile(
                    "游玩时长",
                    playtime_zh(ch.playtime_secs),
                    p.text,
                    p,
                ))
                .child(journal_kpi_tile(
                    "持有卢恩",
                    ch.runes
                        .map(format_thousands)
                        .unwrap_or_else(|| "—".to_string()),
                    p.gold,
                    p,
                ))
                .child(journal_kpi_tile(
                    "累计卢恩",
                    format_thousands(ch.runes_memory),
                    p.text,
                    p,
                ));
            // Only display 死亡次数 when actually parsed from the save slot.
            if let Some(deaths) = ch.death_count {
                kpis = kpis.child(journal_kpi_tile(
                    "死亡次数",
                    format_thousands(deaths),
                    if deaths > 0 { p.danger } else { p.text },
                    p,
                ));
            }

            let hero_right = div()
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(7.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(title_line)
                        .child(loc_line),
                )
                .child(kpis);

            let mut summary = div()
                .id("journal-summary")
                .role(Role::Group)
                .aria_label(format!(
                    "角色信息：{}，槽位 {}，等级 {}，游玩时长 {}，地点 {}",
                    char_name,
                    ch.slot_index,
                    ch.level,
                    playtime_zh(ch.playtime_secs),
                    if location.is_empty() { "—" } else { &location },
                ))
                .flex()
                .items_stretch()
                .gap(px(12.))
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(p.surface2);

            if let Some(thumb) = thumb_image {
                summary = summary.child(
                    div()
                        .w(px(if wide_sheet { 188. } else { 150. }))
                        .h(px(if wide_sheet { 106. } else { 84. }))
                        .flex_shrink_0()
                        .rounded(px(8.))
                        .bg(p.thumb_bg)
                        .overflow_hidden()
                        .child(img(thumb).size_full().object_fit(ObjectFit::Cover)),
                );
            }
            summary = summary.child(hero_right);

            // --- 3. Left Column: Compact 8-Stat Bars ------------------------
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
                .pb(px(5.))
                .border_b_1()
                .border_color(p.line)
                .child(
                    div()
                        .text_size(px(TEXT_BASE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("基础属性"),
                );
            if let Some(sum) = total_stats {
                stats_head = stats_head.child(
                    div()
                        .font_family(FONT_NUM)
                        .font_features(tabular_features())
                        .text_size(px(TEXT_XS))
                        .text_color(p.text3)
                        .child(format!("总计 {sum}")),
                );
            }

            let mut stats_rows = div()
                .id("journal-stats")
                .role(Role::Group)
                .aria_label("角色八维属性".to_string())
                .flex()
                .flex_col()
                .gap(px(6.))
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
                        .gap(px(7.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(4.))
                                .w(px(68.))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_size(px(TEXT_SM))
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
                                        .text_size(px(TEXT_XS))
                                        .text_color(p.text3)
                                        .child(abbr),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(5.5))
                                .rounded(px(3.))
                                .bg(p.surface)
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
                                .w(px(24.))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(FONT_NUM)
                                .font_features(tabular_features())
                                .text_size(px(TEXT_BASE))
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
                .gap(px(8.))
                .when(wide_sheet, |d| d.w(px(252.)).flex_shrink_0())
                .when(!wide_sheet, |d| d.w_full())
                .px(px(12.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(p.surface2)
                .border_1()
                .border_color(p.line)
                .child(stats_head)
                .child(stats_rows);

            // --- 4. Right Column: Compact 1-Screen Equipment Grid -----------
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
                .gap(px(4.))
                .flex_1()
                .min_w(px(0.))
                .child(journal_slot_card("右手 1", find_weapon("右手 1"), false, p))
                .child(journal_slot_card("右手 2", find_weapon("右手 2"), false, p))
                .child(journal_slot_card("右手 3", find_weapon("右手 3"), false, p));
            let left_hand = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(0.))
                .child(journal_slot_card("左手 1", find_weapon("左手 1"), false, p))
                .child(journal_slot_card("左手 2", find_weapon("左手 2"), false, p))
                .child(journal_slot_card("左手 3", find_weapon("左手 3"), false, p));

            let weapons_grid = div()
                .flex()
                .items_start()
                .gap(px(5.))
                .w_full()
                .child(right_hand)
                .child(left_hand);

            // Armor: 4 columns in a single horizontal row
            let armor_row = div()
                .flex()
                .items_stretch()
                .gap(px(5.))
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
                )))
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

            // Talismans: 4 columns in a single horizontal row
            let talismans = &ch.equipment.talismans;
            let talisman_row = div()
                .flex()
                .items_stretch()
                .gap(px(5.))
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
                )))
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
                    .text_size(px(TEXT_XS))
                    .line_height(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text3)
                    .child(text)
            };

            let equip_card = div()
                .id("journal-equipment")
                .role(Role::Group)
                .aria_label("角色装备：武器、防具、护符".to_string())
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_1()
                .min_w(px(0.))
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
                        .w_full()
                        .pb(px(5.))
                        .border_b_1()
                        .border_color(p.line)
                        .child(
                            div()
                                .text_size(px(TEXT_BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child("装备构筑"),
                        )
                        .child(
                            div()
                                .font_family(FONT_NUM)
                                .font_features(tabular_features())
                                .text_size(px(TEXT_XS))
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
                .child(armor_row)
                .child(section_label("护符"))
                .child(talisman_row);

            let main_grid = if wide_sheet {
                div()
                    .flex()
                    .items_stretch()
                    .gap(px(10.))
                    .w_full()
                    .child(stats_card)
                    .child(equip_card)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .child(stats_card)
                    .child(equip_card)
            };

            // --- 5. Sleek Single-Line Technical Metadata Strip --------------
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
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .px(px(4.))
                .pt(px(2.))
                .text_size(px(TEXT_XS))
                .text_color(p.text3)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .flex_shrink_0()
                        .font_family(FONT_NUM)
                        .font_features(tabular_features())
                        .child(format!("文件 {}", details.filename))
                        .child(format!("原档 {}", format_bytes(details.raw_size)))
                        .child(format!("存储 {}", format_bytes(details.stored_size))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .flex_1()
                        .min_w(px(0.))
                        .justify_end()
                        .child(div().flex_shrink_0().child("BLAKE3"))
                        .child(
                            div()
                                .min_w(px(0.))
                                .font_family(FONT_MONO)
                                .text_color(p.text3)
                                .truncate()
                                .child(details.raw_hash.clone()),
                        ),
                );

            let mut content = div()
                .id("journal-content")
                .flex()
                .flex_col()
                .gap(px(9.))
                .w_full();
            if let Some(rail) = rail_header {
                content = content.child(rail);
            }
            content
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

    let dialog = div()
        .id("journal-dialog")
        .role(Role::Dialog)
        .aria_label("角色详情")
        .aria_description("当前存档的角色详情：截图、角色、等级、游玩时长、地点、八维属性与装备构筑；Esc 或关闭返回主窗口。")
        .flex()
        .flex_col()
        .gap(px(if compact { 8. } else { 10. }))
        .w_full()
        .max_w(px(940.))
        .max_h(px(max_dialog_h))
        .p(px(if compact { 12. } else { 14. }))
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
                .child(body),
        );

    scrim_layer("journal-layer", p, 16.)
        .on_click(cx.listener(|this, _, window, cx| this.act_close_journal(window, cx)))
        .child(dialog)
        .into_any_element()
}

