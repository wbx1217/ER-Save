use std::collections::HashMap;
use std::sync::OnceLock;

const ITEMS_ZH_TSV: &str = include_str!("items_zh.tsv");

struct ItemDb {
    weapons: HashMap<u32, &'static str>,
    armors: HashMap<u32, &'static str>,
    talismans: HashMap<u32, &'static str>,
}

fn db() -> &'static ItemDb {
    static DB: OnceLock<ItemDb> = OnceLock::new();
    DB.get_or_init(|| {
        let mut weapons = HashMap::with_capacity(600);
        let mut armors = HashMap::with_capacity(800);
        let mut talismans = HashMap::with_capacity(180);

        for line in ITEMS_ZH_TSV.lines() {
            let mut parts = line.split('\t');
            let (Some(kind), Some(id_s), Some(name)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(id) = id_s.parse::<u32>() else {
                continue;
            };
            match kind {
                "W" => {
                    weapons.entry(id).or_insert(name);
                }
                "A" => {
                    armors.entry(id).or_insert(name);
                }
                "T" => {
                    talismans.entry(id).or_insert(name);
                }
                _ => {}
            }
        }

        ItemDb {
            weapons,
            armors,
            talismans,
        }
    })
}

/// Resolve an Elden Ring weapon ID (including infusion & +1..+25 upgrade level) into official Simplified Chinese.
pub fn resolve_weapon(raw_id: u32) -> Option<String> {
    if raw_id == 0 || raw_id == u32::MAX || raw_id == 110_000 {
        return None;
    }

    let base_id = (raw_id / 10_000) * 10_000;
    let infusion_code = (raw_id % 10_000) / 100;
    let upgrade = raw_id % 100;

    let infusion = match infusion_code {
        1 => "厚重 ",
        2 => "锋利 ",
        3 => "优质 ",
        4 => "火焰 ",
        5 => "焰术 ",
        6 => "雷电 ",
        7 => "神圣 ",
        8 => "魔力 ",
        9 => "寒冷 ",
        10 => "毒 ",
        11 => "血 ",
        12 => "神秘 ",
        _ => "",
    };

    let base_name = db()
        .weapons
        .get(&base_id)
        .or_else(|| db().weapons.get(&raw_id))
        .copied()
        .map(str::to_string)
        .unwrap_or_else(|| format!("武器 #{base_id}"));

    let upg_str = if upgrade > 0 && upgrade <= 25 {
        format!(" +{upgrade}")
    } else {
        String::new()
    };

    Some(format!("{infusion}{base_name}{upg_str}"))
}

/// Resolve an Elden Ring armor ID into official Simplified Chinese.
pub fn resolve_armor(raw_id: u32, slot_label: &str) -> Option<String> {
    if raw_id == 0 || raw_id == u32::MAX || matches!(raw_id, 10_000 | 10_100 | 10_200 | 10_300) {
        return None;
    }

    if let Some(&name) = db().armors.get(&raw_id) {
        return Some(name.to_string());
    }
    Some(format!("{slot_label}防具 #{raw_id}"))
}

/// Resolve an Elden Ring talisman ID into official Simplified Chinese.
pub fn resolve_talisman(raw_id: u32) -> Option<String> {
    if raw_id == 0 || raw_id == u32::MAX {
        return None;
    }
    if let Some(&name) = db().talismans.get(&raw_id) {
        return Some(name.to_string());
    }
    Some(format!("护符 #{raw_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_official_base_dlc_and_tarnished_items_accurately() {
        assert_eq!(resolve_weapon(3_140_010).as_deref(), Some("亵渎圣剑 +10"));
        assert_eq!(resolve_weapon(31_510_024).as_deref(), Some("狼徽章盾 +24"));
        assert_eq!(
            resolve_weapon(1_030_125).as_deref(),
            Some("厚重 慈悲短剑 +25")
        );
        assert_eq!(resolve_armor(5_370_000, "头").as_deref(), Some("钢铁头盔"));
        assert_eq!(
            resolve_armor(201_100, "身").as_deref(),
            Some("失乡骑士铠甲（轻装）")
        );
        assert_eq!(resolve_talisman(1231).as_deref(), Some("亚历山大的碎片"));
        assert_eq!(resolve_talisman(5050).as_deref(), Some("染红凶刀"));
        assert_eq!(resolve_talisman(7100).as_deref(), Some("火龙徽护符＋３"));
    }
}
