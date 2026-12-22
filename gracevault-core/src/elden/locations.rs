//! Resolve a save-file MapID into a Chinese place name plus search aliases.
//!
//! Two layers, kept deliberately separate:
//!   * Dungeons / boss arenas are hand-curated (small in number, rich in aliases).
//!   * Overworld tiles come from the generated authoritative table in `map_table`.
//!     A corrected rectangle fallback only runs for tiles the table does not name.

use super::map_table;

/// Authoritative English region key -> (display name, search aliases).
/// Aliases keep the player-facing Boss / NPC vocabulary used by the original tool.
fn region_label(key: &str) -> (&'static str, &'static str) {
    match key {
        // --- Lands Between -------------------------------------------------
        "Weeping Peninsula" => ("啜泣半岛", "啜泣半岛 摩恩城 狮子混种 朝圣教堂"),
        "Limgrave" => (
            "宁姆格福",
            "宁姆格福 关卡前方 大树守卫 艾雷教堂 亚基尔湖 雾林",
        ),
        "Stormhill" => ("风暴山丘 · 宁姆格福", "风暴山丘 史东薇尔城入口 商队 马"),
        "Liurnia of the Lakes" | "Liurnia of the Lake" | "Liurnia" => (
            "湖之利耶尼亚",
            "利耶尼亚 湖区 卡利亚城寨 菈妮魔法师塔 魔法学院外",
        ),
        "Moonlight Altar" => ("月光祭坛 · 利耶尼亚", "月光祭坛 菈妮 暗月 大卢恩"),
        "Bellum Highway" => ("贝卢姆古道", "贝卢姆 古道 利耶尼亚 亚坛高原 迪可达斯"),
        "Caelid" => ("盖利德", "盖利德 红狮子城 碎星 拉塔恩 腐败病教堂 涅利亚"),
        "Greyoll's Dragonbarrow" => ("桂奥尔龙墓", "桂奥尔龙墓 龙墓 古龙 桂奥尔 法朗 兽人 群星"),
        "Altus Plateau" => ("亚坛高原", "亚坛高原 王城外围 大道 风车村 日荫城 迪可达斯"),
        "Capital Outskirts" => ("王城外围", "王城外围 罗德尔 城墙 黄金树 小黄金树"),
        "Leyndell" => ("王城罗德尔", "王城 罗德尔 黄金树 恶兆王"),
        "Mt. Gelmir" => (
            "格密尔火山",
            "格密尔火山 火山 沸腾河 火山官邸 坠星成兽 亚人女王",
        ),
        "Flame Peak" => ("火焰峰 · 巨人山顶", "火焰峰 火焰巨人 巨人火焰大锅 烧树"),
        "Mountaintops of the Giants" => ("巨人山顶", "巨人山顶 火焰巨人 索尔城 仪典镇 雪原 巨人"),
        "Consecrated Snowfield" => ("化圣雪原", "化圣雪原 雪原 奥缇娜 圣树入口 白银"),

        // --- Realm of Shadow (DLC) -----------------------------------------
        "Gravesite Plain" => (
            "墓地平原",
            "墓地平原 幽影之地 塔之镇贝瑞特 城堡前方 丘殇 DLC",
        ),
        "Cerulean Coast" => ("蔚蓝海岸", "蔚蓝海岸 卡罗隐藏墓地 融泥骑士 托莉娜 DLC"),
        "Charo's Hidden Grave" => ("卡罗隐藏墓地", "卡罗隐藏墓地 蔚蓝海岸 融泥骑士 DLC"),
        "Foot of the Jagged Peak" => ("尖刺山麓", "尖刺山麓 谷底 龙墓 埃贡 DLC"),
        "Jagged Peak" => ("尖刺山", "尖刺山 狂龙 贝勒 埃贡 DLC"),
        "Scadu Altus" => (
            "幽影亚坛",
            "幽影亚坛 幽影城前 大道十字记号 黄金河马 梅瑟莫 DLC",
        ),
        "Rauh Base" => ("劳弗麓地", "劳弗麓地 劳弗古遗迹 罗米娜 DLC"),
        "Ancient Ruins of Rauh" => ("劳弗古遗迹", "劳弗古遗迹 花蕾圣女 罗米娜 DLC"),
        "Scaduview" => ("幽影谷地", "幽影谷地 幽影树下 幽影城后门 指头山 高地 DLC"),
        "Finger Ruins of Rhia" | "Finger Ruins of Dheo" => {
            ("指头遗迹", "指头遗迹 莉娅 德欧 手指 DLC")
        }
        "Abyssal Woods" => ("深渊森林", "深渊森林 米德拉 癫火 荒村 DLC"),
        _ => ("交界地", "交界地 艾尔登法环"),
    }
}

/// Resolve an Elden Ring MapID `(area, block, region, index)` into:
/// `(display_location_zh, searchable_boss_and_nickname_aliases)`.
pub fn resolve_location(area: u8, block: u8, region: u8, index: u8) -> (String, String) {
    match (area, block) {
        // Legacy dungeons & major boss arenas (base game)
        (10, 0) => (
            "史东薇尔城".into(),
            "史东薇尔城 接肢 葛瑞克 恶兆 玛尔基特 宁姆格福".into(),
        ),
        (10, 1) => ("候王礼拜堂".into(), "候王礼拜堂 接肢贵族 初始".into()),
        (11, 0) => (
            "王城罗德尔".into(),
            "王城 罗德尔 恶兆王 蒙格特 蒙葛特 初始之王 葛孚雷 黄金树".into(),
        ),
        (11, 5) => (
            "灰城罗德尔".into(),
            "灰城 罗德尔 荷莱露 葛孚雷 战士 烧树后 结局".into(),
        ),
        (11, 10) => ("圆桌厅堂".into(), "圆桌厅堂 大赐福 铁匠 洗点".into()),
        (12, 1) => ("希芙拉河".into(), "希芙拉河 祖灵 地下".into()),
        (12, 2) => (
            "永恒之城诺克隆恩".into(),
            "诺克隆恩 永恒之城 仿身泪滴 大哥 英雄石像鬼 双石像鬼".into(),
        ),
        (12, 3) => ("深根底层".into(), "深根底层 死龙 弗尔桑克斯 菲雅".into()),
        (12, 4) => (
            "安瑟尔河 · 腐败湖".into(),
            "安瑟尔河 腐败湖 诺克史黛拉 黑暗弃子 艾丝缇 菈妮".into(),
        ),
        (12, 5) => (
            "蒙格温王朝".into(),
            "蒙格温王朝 鲜血君王 蒙格 鲜血王朝 刷魂 乌鸦 DLC入口".into(),
        ),
        (13, 0) => (
            "逐渐崩毁的法姆·亚兹拉".into(),
            "天空城 法姆亚兹拉 黑剑 玛利喀斯 龙王 普拉顿桑克斯 神皮双人组 神皮".into(),
        ),
        (14, 0) => (
            "雷亚卢卡利亚魔法学院".into(),
            "魔法学院 雷亚卢卡利亚 满月女王 蕾娜菈 洗点 红狼".into(),
        ),
        (15, 0) => (
            "米凯拉的圣树 · 艾布雷菲尔".into(),
            "圣树 艾布雷菲尔 圣树底层 玛莲妮亚 女武神 罗蕾塔 米凯拉".into(),
        ),
        (16, 0) => (
            "火山官邸".into(),
            "火山官邸 亵渎君王 拉卡德 大蛇 神皮贵族 格密尔".into(),
        ),
        (18, 0) => ("候王断崖".into(), "候王断崖 接肢贵族".into()),
        (19, 0) => (
            "艾尔登宝座 · 黄金树内部".into(),
            "艾尔登宝座 黄金树 拉达冈 艾尔登之兽 最终Boss 结局 群星 癫火".into(),
        ),

        // Legacy dungeons & major boss arenas (DLC)
        (20, 0) => (
            "塔之镇贝瑞特".into(),
            "塔之镇 贝瑞特 神兽舞狮 舞狮 DLC 幽影之地".into(),
        ),
        (20, 1) => (
            "艾尼尔-伊利姆 · 神之门".into(),
            "艾尼尔伊利姆 神之门 约定之王 拉塔恩 米塔恩 米凯拉 DLC最终Boss 蕾妲".into(),
        ),
        (21, 0) => (
            "幽影城 · 物种保藏库".into(),
            "幽影城 物种保藏库 穿刺者 梅瑟莫 黄金河马 DLC".into(),
        ),
        (21, 1) => (
            "幽影城教区 · 幽影树下".into(),
            "幽影城教区 幽影树化身 向日葵 老将盖乌斯 盖乌斯 DLC".into(),
        ),
        (21, 2) => (
            "恩希斯城".into(),
            "恩希斯城 双月骑士 蕾拉娜 双月 DLC".into(),
        ),
        (22, 0) => (
            "米德拉府邸 · 谷底森林".into(),
            "米德拉府邸 谷底森林 癫火之王 米德拉 癫火老头 DLC".into(),
        ),
        (25, 0) => ("尖刺山".into(), "尖刺山 狂龙 贝勒 狂龙贝勒 埃贡 DLC".into()),
        (28, 0) => (
            "劳弗古遗迹".into(),
            "劳弗古遗迹 花蕾圣女 罗米娜 蝎子 烧幽影树 DLC".into(),
        ),

        // Minor dungeons (catacombs, caves, tunnels, hero's graves)
        (30, _) => ("地下墓地".into(), "地下墓地 墓地 地牢".into()),
        (31, _) => ("洞窟".into(), "洞窟 地牢".into()),
        (32, _) => ("坑道".into(), "坑道 矿洞 锻造石".into()),
        (34, _) => ("英雄墓地".into(), "英雄墓地 泥头车 地牢".into()),
        (35, _) => (
            "王城下水道 · 弃置恶兆的地底".into(),
            "下水道 弃置恶兆 癫火封印 蒙格 恶兆之子".into(),
        ),
        (39, _) => ("神授塔".into(), "神授塔 大卢恩".into()),
        (40..=43, _) => (
            "幽影之地地牢".into(),
            "幽影之地 地下墓地 锻造遗迹 牢狱 DLC".into(),
        ),

        // Overworld: authoritative tile table, with a corrected rectangle fallback.
        (60, _) | (61, _) => resolve_overworld(area, block, region, index),

        _ => (
            format!("交界地 (m{area:02}_{block:02})"),
            format!("m{area:02}_{block:02}"),
        ),
    }
}

fn resolve_overworld(area: u8, block: u8, region: u8, index: u8) -> (String, String) {
    // `_02` big tiles cover 4x4 small tiles; `_01` medium cover 2x2;
    // `_00` is the small tile itself. Normalize before consulting the table.
    let scale = match index {
        2 => 4,
        1 => 2,
        _ => 1,
    };
    let x = block.saturating_mul(scale);
    let y = region.saturating_mul(scale);

    if let Some((key, extra)) = map_table::lookup(area, x, y) {
        let (name, aliases) = region_label(key);
        if extra.is_empty() {
            return (name.into(), aliases.into());
        }
        // Border tile: keep the display name short, but merge every adjacent
        // region's keywords so searching either name still finds this snapshot.
        let mut all = String::from(aliases);
        for extra_key in extra.split(';') {
            let (_, extra_aliases) = region_label(extra_key);
            all.push(' ');
            all.push_str(extra_aliases);
        }
        return (name.into(), all);
    }
    fallback(area, x, y)
}

/// Only reached for unnamed tiles. Boundaries are taken from the same
/// authoritative source, unlike the old hand-guessed thresholds.
fn fallback(area: u8, x: u8, y: u8) -> (String, String) {
    let key = if area == 60 {
        if x >= 46 {
            if y >= 54 && x <= 50 {
                "Consecrated Snowfield"
            } else if y >= 51 {
                if x >= 51 && y <= 54 {
                    "Flame Peak"
                } else {
                    "Mountaintops of the Giants"
                }
            } else if y >= 39 {
                "Greyoll's Dragonbarrow"
            } else {
                "Caelid"
            }
        } else if x <= 39 {
            if y >= 52 {
                "Mt. Gelmir"
            } else if y >= 40 {
                "Liurnia of the Lakes"
            } else if y >= 35 {
                "Limgrave"
            } else {
                "Weeping Peninsula"
            }
        } else if y >= 50 {
            "Altus Plateau"
        } else if y >= 38 {
            "Stormhill"
        } else if y <= 34 {
            "Weeping Peninsula"
        } else {
            "Limgrave"
        }
    } else if x >= 53 && y <= 41 {
        "Jagged Peak"
    } else if y <= 39 && x <= 50 {
        "Cerulean Coast"
    } else if y <= 45 && x <= 49 {
        "Gravesite Plain"
    } else if y >= 48 {
        "Scaduview"
    } else if y >= 45 {
        "Rauh Base"
    } else if x >= 50 && y <= 43 {
        "Abyssal Woods"
    } else {
        "Scadu Altus"
    };
    let (name, aliases) = region_label(key);
    (name.into(), aliases.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_grace_is_limgrave_not_weeping_peninsula() {
        let (name, _) = resolve_location(60, 42, 36, 0);
        assert!(name.contains("宁姆格福"), "got {name}");
    }

    #[test]
    fn southern_liurnia_is_no_longer_swallowed_by_limgrave() {
        let (name, _) = resolve_location(60, 37, 44, 0); // Church of Vows
        assert!(name.contains("利耶尼亚"), "got {name}");
    }

    #[test]
    fn gelmir_at_y52_is_not_liurnia() {
        let (name, _) = resolve_location(60, 37, 52, 0); // Seethewater River
        assert!(name.contains("格密尔"), "got {name}");
    }

    #[test]
    fn real_save_tiles_resolve_correctly() {
        let (base, _) = resolve_location(60, 38, 54, 0);
        assert!(base.contains("格密尔"), "got {base}");
        let (dlc, _) = resolve_location(61, 51, 45, 0);
        assert!(dlc.contains("幽影亚坛"), "got {dlc}");
    }

    #[test]
    fn coarse_tile_levels_are_normalized_to_small_grid() {
        // big tile m60_10_09_02 covers x40..43 / y36..39 (West Limgrave)
        let (big, _) = resolve_location(60, 10, 9, 2);
        assert!(big.contains("宁姆格福"), "got {big}");
        // medium tile m60_21_18_01 covers x42..43 / y36..37
        let (medium, _) = resolve_location(60, 21, 18, 1);
        assert!(medium.contains("宁姆格福"), "got {medium}");
    }

    #[test]
    fn border_tile_aliases_cover_both_regions() {
        let (name, aliases) = resolve_location(61, 47, 45, 0);
        assert!(name.contains("墓地平原"), "got {name}");
        assert!(aliases.contains("幽影亚坛"), "got {aliases}");
    }

    #[test]
    fn dungeon_and_boss_aliases_are_preserved() {
        let (loc, aliases) = resolve_location(15, 0, 0, 0);
        assert!(loc.contains("圣树"));
        assert!(aliases.contains("女武神"));
        let (dlc_loc, dlc_aliases) = resolve_location(20, 1, 0, 0);
        assert!(dlc_loc.contains("神之门"));
        assert!(dlc_aliases.contains("米塔恩"));
        let (belurat, _) = resolve_location(20, 0, 0, 0);
        assert!(belurat.contains("塔之镇贝瑞特"));
    }

    #[test]
    fn every_dlc_region_resolves_from_table() {
        // One authoritative representative tile per region in the source table.
        for (x, y, want) in [
            (46, 35, "蔚蓝海岸"),
            (45, 39, "卡罗隐藏墓地"),
            (44, 41, "墓地平原"),
            (44, 45, "劳弗古遗迹"),
            (45, 45, "劳弗麓地"),
            (47, 46, "幽影亚坛"),
            (49, 39, "指头遗迹"),
            (49, 40, "尖刺山麓"),
            (50, 42, "深渊森林"),
            (48, 49, "幽影谷地"),
            (53, 39, "尖刺山"),
            (53, 45, "指头遗迹"),
        ] {
            let (name, _) = resolve_location(61, x, y, 0);
            assert!(
                name.contains(want),
                "m61_{x:02}_{y:02}: got {name}, want {want}"
            );
        }
    }

    #[test]
    fn every_base_game_region_resolves_from_table() {
        for (x, y, want) in [
            (43, 31, "啜泣半岛"),
            (42, 36, "宁姆格福"),
            (41, 38, "风暴山丘"),
            (35, 50, "利耶尼亚"),
            (33, 40, "月光祭坛"),
            (36, 48, "贝卢姆"),
            (51, 36, "盖利德"),
            (51, 40, "龙墓"),
            (42, 51, "王城外围"),
            (41, 54, "亚坛高原"),
            (47, 51, "王城罗德尔"),
            (36, 54, "格密尔"),
            (52, 53, "火焰峰"),
            (50, 54, "巨人山顶"),
            (48, 56, "化圣雪原"),
        ] {
            let (name, _) = resolve_location(60, x, y, 0);
            assert!(
                name.contains(want),
                "m60_{x:02}_{y:02}: got {name}, want {want}"
            );
        }
    }
}
