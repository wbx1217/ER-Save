pub mod items;
pub mod locations;
pub mod map_table;

use crate::storage::SaveMetadata;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProfile {
    pub steam_id: String,
    pub filename: String,
    pub display_name: String,
    pub full_path: String,
    pub modified_at: u64,
    pub is_readonly: bool,
    pub is_active: bool,
    /// False when this identity exists only in the vault (the on-disk file is gone).
    /// Restore still works — it rebuilds the file at its original path.
    pub on_disk: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterStats {
    pub vigor: u32,
    pub mind: u32,
    pub endurance: u32,
    pub strength: u32,
    pub dexterity: u32,
    pub intelligence: u32,
    pub faith: u32,
    pub arcane: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EquipmentSlot {
    pub slot: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterEquipment {
    pub weapons: Vec<EquipmentSlot>,
    pub armor: Vec<EquipmentSlot>,
    pub talismans: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterSlotInfo {
    pub slot_index: usize,
    pub name: String,
    pub level: u32,
    pub playtime_secs: u32,
    pub death_count: Option<u32>,
    pub runes: Option<u32>,
    pub runes_memory: u32,
    pub stats: Option<CharacterStats>,
    pub equipment: CharacterEquipment,
    pub map_id: String,
    pub location_name: String,
    pub location_aliases: String,
}

/// Return `%APPDATA%\EldenRing` on Windows.
pub fn elden_ring_root() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("EldenRing"))
}

/// Pure display-name derivation shared by on-disk scans and vault-only entries.
/// Kept separate so both paths render a save identity identically.
pub fn save_display_name(filename: &str) -> String {
    let lower = filename.to_ascii_lowercase();
    if lower == "er0000.sl2" {
        "原版存档".to_string()
    } else if lower.ends_with(".co2") {
        "无缝联机 (.co2)".to_string()
    } else {
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_else(|| filename.to_string());
        format!("Mod 存档 ({ext})")
    }
}

/// Scan an injected save root for all 17-digit SteamID64 folders and save files
/// inside them. Tests pass a sandbox directory.
pub fn discover_profiles_in(root: &Path) -> Vec<SaveProfile> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };

    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(folder_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if folder_name.len() != 17 || !folder_name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }

        let Ok(files) = fs::read_dir(&path) else {
            continue;
        };
        for file in files.flatten() {
            let fpath = file.path();
            if !fpath.is_file() {
                continue;
            }
            let Some(fname) = fpath.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = fname.to_ascii_lowercase();
            if lower.ends_with(".bak")
                || lower.ends_with(".vdf")
                || lower.ends_with(".xml")
                || lower.contains(".gvtmp")
                || !lower.starts_with("er")
            {
                continue;
            }
            let Ok(meta) = fpath.metadata() else {
                continue;
            };
            if meta.len() < 1_000_000 {
                continue;
            }

            let modified_at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            profiles.push(SaveProfile {
                steam_id: folder_name.to_string(),
                filename: fname.to_string(),
                display_name: save_display_name(fname),
                full_path: fpath.to_string_lossy().to_string(),
                modified_at,
                is_readonly: meta.permissions().readonly(),
                is_active: false,
                on_disk: true,
            });
        }
    }

    profiles.sort_by(|a, b| {
        b.modified_at.cmp(&a.modified_at).then_with(|| {
            let a_vanilla = a.filename.eq_ignore_ascii_case("ER0000.sl2");
            let b_vanilla = b.filename.eq_ignore_ascii_case("ER0000.sl2");
            b_vanilla.cmp(&a_vanilla)
        })
    });

    if let Some(first) = profiles.first_mut() {
        first.is_active = true;
    }

    profiles
}

/// Validate a save identity before it is used to build a filesystem path.
/// `steam_id` must be a 17-digit SteamID64; `filename` must be a bare file name.
pub fn valid_save_identity(steam_id: &str, filename: &str) -> bool {
    if steam_id.len() != 17 || !steam_id.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    !filename.is_empty()
        && filename.len() <= 128
        && !filename.contains(['/', '\\', ':', '\0'])
        && filename != "."
        && filename != ".."
}

/// Build a placeholder profile for a vault-only identity under `root` (no disk
/// access required). Both fields are strictly validated before reaching a path
/// join so a corrupted vault row cannot become a path traversal.
pub fn historical_profile_in(root: &Path, steam_id: &str, filename: &str) -> Option<SaveProfile> {
    if !valid_save_identity(steam_id, filename) {
        return None;
    }
    Some(SaveProfile {
        steam_id: steam_id.to_string(),
        filename: filename.to_string(),
        display_name: save_display_name(filename),
        full_path: root
            .join(steam_id)
            .join(filename)
            .to_string_lossy()
            .to_string(),
        modified_at: 0,
        is_readonly: false,
        is_active: false,
        on_disk: false,
    })
}

/// Default wait between stability retries in production (milliseconds).
pub const SAVE_STABLE_WAIT_MS: u64 = 90;

/// Safely read a save file while ensuring the game isn't mid-write.
///
/// If the file never stabilises, we return an error instead of falling back to a
/// blind read: storing a half-written save is far worse than skipping one backup.
/// Production uses [`SAVE_STABLE_WAIT_MS`]; tests use
/// [`read_save_stable_with`] with `0` so they never sleep 90 ms.
pub fn read_save_stable(path: &Path) -> std::io::Result<Vec<u8>> {
    read_save_stable_with(path, SAVE_STABLE_WAIT_MS)
}

/// [`read_save_stable`] with a configurable retry wait (`wait_ms = 0` retries
/// immediately without sleeping).
pub fn read_save_stable_with(path: &Path, wait_ms: u64) -> std::io::Result<Vec<u8>> {
    for attempt in 0..4 {
        let m1 = fs::metadata(path)?;
        let len1 = m1.len();
        let t1 = m1.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let bytes = fs::read(path)?;
        let m2 = fs::metadata(path)?;
        let len2 = m2.len();
        let t2 = m2.modified().unwrap_or(SystemTime::UNIX_EPOCH);

        if len1 == len2 && t1 == t2 && bytes.len() as u64 == len1 {
            return Ok(bytes);
        }
        if attempt < 3 && wait_ms > 0 {
            thread::sleep(Duration::from_millis(wait_ms));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::Other,
        "存档文件仍在被写入（重试 4 次后仍不稳定），已放弃本次备份",
    ))
}

/// Set or clear the Windows read-only attribute on a save file.
pub fn set_save_readonly(path: &Path, readonly: bool) -> std::io::Result<bool> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms)?;
    Ok(readonly)
}

fn read_u32_le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(data[off..off + 4].try_into().unwrap_or([0; 4]))
}

/// Parse total deaths for a character slot using the verified Elden Ring
/// `UserDataX` struct layout (`ClayAmore/ER-Save-Lib` & `ER-DeathCounter-Overlay`):
///
/// ```text
/// pos + 0x00: total_deaths_count: u32        (<= 1_000_000)
/// pos + 0x04: character_type: i32            (0xFFFFFFFF = None)
/// pos + 0x08: in_online_session_flag: u8     (0 or 1)
/// pos + 0x09: character_type_online: u32     (8u32 LE = [0x08, 0x00, 0x00, 0x00])
/// pos + 0x0D: last_rested_grace: u32
/// pos + 0x11: not_alone_flag: u8             (0 or 1)
/// pos + 0x12: in_game_countdown_timer: u32
/// pos + 0x16: unk_gamedataman: u32
/// pos + 0x1A: event_flags [0x1BF99F bytes]
/// pos + 0x1A + 0x1BF99F: event_flags_terminator (0x00)
/// ```
///
/// Unlike older heuristics that scanned into `event_flags` looking for a
/// specific early-game zero/0x08 pattern (which fails on late-game and Shadow
/// of the Erdtree DLC saves whose early event flags are populated), this checks
/// the exact `UserDataX` fields and verifies the `event_flags` terminator byte
/// on full `0x280000` character slots.
fn parse_slot_deaths(slot_body: &[u8]) -> Option<u32> {
    const MAX_PLAUSIBLE_DEATHS: u32 = 1_000_000;
    const EVENT_FLAGS_OFF: usize = 0x1A;
    const EVENT_FLAGS_LEN: usize = 0x1BF99F;
    const FULL_SLOT_MIN_LEN: usize = EVENT_FLAGS_OFF + EVENT_FLAGS_LEN + 5;

    let is_full_slot = slot_body.len() >= FULL_SLOT_MIN_LEN;
    let scan_end = if is_full_slot {
        slot_body.len().saturating_sub(EVENT_FLAGS_OFF + EVENT_FLAGS_LEN + 5)
    } else {
        slot_body.len().saturating_sub(0x16)
    };
    let start = 0x3000usize.min(scan_end);
    if start >= scan_end {
        return None;
    }

    let check_at = |pos: usize, allow_online_flag: bool| -> Option<u32> {
        if slot_body[pos + 4..pos + 8] != [0xFF, 0xFF, 0xFF, 0xFF] {
            return None;
        }
        let online_flag = slot_body[pos + 8];
        if allow_online_flag {
            if online_flag > 1 {
                return None;
            }
        } else if online_flag != 0 {
            return None;
        }
        if slot_body[pos + 9..pos + 13] != [0x08, 0x00, 0x00, 0x00] {
            return None;
        }
        if slot_body[pos + 17] > 1 {
            return None;
        }
        if is_full_slot {
            let ef_term = pos + EVENT_FLAGS_OFF + EVENT_FLAGS_LEN;
            if slot_body[ef_term] != 0 {
                return None;
            }
            // FieldArea.size immediately follows event_flags_terminator (i32 >= 0, small).
            let field_area_size = read_u32_le(slot_body, ef_term + 1);
            if field_area_size > 0x40_000 {
                return None;
            }
        }
        let val = read_u32_le(slot_body, pos);
        if val <= MAX_PLAUSIBLE_DEATHS {
            Some(val)
        } else {
            None
        }
    };

    // Pass 1: standard offline/solo save (`in_online_session_flag == 0`).
    for pos in start..scan_end {
        if slot_body[pos + 4] == 0xFF {
            if let Some(val) = check_at(pos, false) {
                return Some(val);
            }
        }
    }
    // Pass 2: fallback for saves captured during an online/co-op session
    // (`in_online_session_flag == 1`), guarded by full-slot structural check.
    if is_full_slot {
        for pos in start..scan_end {
            if slot_body[pos + 4] == 0xFF {
                if let Some(val) = check_at(pos, true) {
                    return Some(val);
                }
            }
        }
    }
    None
}

/// Locate PlayerGameData inside a character's USER_DATA0s block using the exact
/// `(level, runes_memory)` anchor verified by `sum(8 stats) - 79 == level`,
/// then extract stats, runes, and ChrAsm2 equipped weapons/armor/talismans.
fn parse_slot_details(
    slot_slice: &[u8],
    expected_level: u32,
    expected_runes_mem: u32,
) -> (Option<u32>, Option<CharacterStats>, CharacterEquipment) {
    let empty_eq = CharacterEquipment {
        weapons: Vec::new(),
        armor: Vec::new(),
        talismans: Vec::new(),
    };
    if slot_slice.len() < 0x100 || expected_runes_mem == 0 {
        return (None, None, empty_eq);
    }
    let needle = expected_runes_mem.to_le_bytes();
    let mut pos = 0x40;
    while pos + 4 <= slot_slice.len() {
        let Some(rel) = slot_slice[pos..].windows(4).position(|w| w == needle) else {
            break;
        };
        let mem_off = pos + rel;
        if mem_off >= 52 {
            let lv_off = mem_off - 8;
            if read_u32_le(slot_slice, lv_off) == expected_level {
                let vigor = read_u32_le(slot_slice, lv_off - 44);
                let mind = read_u32_le(slot_slice, lv_off - 40);
                let endurance = read_u32_le(slot_slice, lv_off - 36);
                let strength = read_u32_le(slot_slice, lv_off - 32);
                let dexterity = read_u32_le(slot_slice, lv_off - 28);
                let intelligence = read_u32_le(slot_slice, lv_off - 24);
                let faith = read_u32_le(slot_slice, lv_off - 20);
                let arcane = read_u32_le(slot_slice, lv_off - 16);

                let valid = [
                    vigor,
                    mind,
                    endurance,
                    strength,
                    dexterity,
                    intelligence,
                    faith,
                    arcane,
                ]
                .iter()
                .all(|&v| (1..=99).contains(&v));
                if valid
                    && (vigor
                        + mind
                        + endurance
                        + strength
                        + dexterity
                        + intelligence
                        + faith
                        + arcane)
                        == expected_level + 79
                {
                    let runes = read_u32_le(slot_slice, lv_off + 4);
                    let mut eq = CharacterEquipment {
                        weapons: Vec::new(),
                        armor: Vec::new(),
                        talismans: Vec::new(),
                    };

                    // Parse ChrAsm2 equipped weapons, armor, and talismans relative to lv_off
                    if lv_off + 0x2E8 <= slot_slice.len() {
                        let weapon_slots = [
                            ("右手 1", 0x298usize),
                            ("右手 2", 0x2A0usize),
                            ("右手 3", 0x2A8usize),
                            ("左手 1", 0x294usize),
                            ("左手 2", 0x29Cusize),
                            ("左手 3", 0x2A4usize),
                        ];
                        for (label, rel_off) in weapon_slots {
                            let id = read_u32_le(slot_slice, lv_off + rel_off);
                            if let Some(name) = items::resolve_weapon(id) {
                                eq.weapons.push(EquipmentSlot {
                                    slot: label.to_string(),
                                    name,
                                });
                            }
                        }

                        let armor_slots = [
                            ("头", 0x2C4usize),
                            ("身", 0x2C8usize),
                            ("手", 0x2CCusize),
                            ("腿", 0x2D0usize),
                        ];
                        for (label, rel_off) in armor_slots {
                            let id = read_u32_le(slot_slice, lv_off + rel_off);
                            if let Some(name) = items::resolve_armor(id, label) {
                                eq.armor.push(EquipmentSlot {
                                    slot: label.to_string(),
                                    name,
                                });
                            }
                        }

                        for rel_off in [0x2D8usize, 0x2DC, 0x2E0, 0x2E4] {
                            let id = read_u32_le(slot_slice, lv_off + rel_off);
                            if let Some(name) = items::resolve_talisman(id) {
                                eq.talismans.push(name);
                            }
                        }
                    }

                    return (
                        Some(runes),
                        Some(CharacterStats {
                            vigor,
                            mind,
                            endurance,
                            strength,
                            dexterity,
                            intelligence,
                            faith,
                            arcane,
                        }),
                        eq,
                    );
                }
            }
        }
        pos = mem_off + 1;
    }
    (None, None, empty_eq)
}

/// Parse all active character slots + count of previously deleted slots in `ER0000.sl2` / `.co2`.
pub fn parse_all_characters_with_deleted(data: &[u8]) -> (Vec<CharacterSlotInfo>, usize) {
    parse_characters_inner(data, true)
}

fn parse_characters_inner(data: &[u8], include_details: bool) -> (Vec<CharacterSlotInfo>, usize) {
    if data.len() < 0x1903000 || &data[0..4] != b"BND4" {
        return (Vec::new(), 0);
    }

    let entry_10_desc = 0x40 + 10 * 0x20;
    let ud10_offset = read_u32_le(data, entry_10_desc + 0x10) as usize;
    let active_flags_off = ud10_offset.saturating_add(0x1964);
    let summary_base = ud10_offset.saturating_add(0x196E);
    const ENTRY_STRIDE: usize = 0x24C;

    if data.len() < summary_base + 10 * ENTRY_STRIDE {
        return (Vec::new(), 0);
    }

    let mut chars = Vec::new();
    let mut deleted_count = 0usize;

    for slot in 0..10 {
        let base = summary_base + slot * ENTRY_STRIDE;
        let name_bytes = &data[base..base + 34];
        let u16s: Vec<u16> = name_bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&ch| ch != 0)
            .collect();
        let name = String::from_utf16_lossy(&u16s).trim().to_string();

        if data[active_flags_off + slot] == 0 {
            if !name.is_empty() {
                deleted_count += 1;
            }
            continue;
        }
        if name.is_empty() {
            continue;
        }

        let level = read_u32_le(data, base + 0x22);
        let secs = read_u32_le(data, base + 0x26);
        let runes_memory = read_u32_le(data, base + 0x2A);

        if level == 0 || level > 999 || secs > 36_000_000 {
            continue;
        }

        let slot_desc = 0x40 + slot * 0x20;
        let slot_size = u64::from_le_bytes(
            data[slot_desc + 0x08..slot_desc + 0x10]
                .try_into()
                .unwrap_or([0; 8]),
        ) as usize;
        let slot_off = read_u32_le(data, slot_desc + 0x10) as usize;

        let (map_id, location_name, location_aliases) =
            if slot_off.checked_add(0x18).is_some_and(|end| end < data.len()) {
                let area = data[slot_off + 0x17];
                let block = data[slot_off + 0x16];
                let region = data[slot_off + 0x15];
                let index = data[slot_off + 0x14];
                let mid = format!("m{area:02}_{block:02}_{region:02}_{index:02}");
                let (loc_name, aliases) = locations::resolve_location(area, block, region, index);
                (mid, loc_name, aliases)
            } else {
                (String::new(), String::new(), String::new())
            };

        let (runes, stats, equipment, death_count) =
            if include_details
                && slot_off
                    .checked_add(slot_size)
                    .is_some_and(|end| end <= data.len())
            {
                let slot_end = slot_off + slot_size;
                let (r, st, eq) = parse_slot_details(
                    &data[slot_off..slot_off + slot_size.min(0x40000)],
                    level,
                    runes_memory,
                );
                let deaths = if slot_size > 0x10 {
                    slot_off
                        .checked_add(0x10)
                        .and_then(|start| data.get(start..slot_end))
                        .and_then(parse_slot_deaths)
                } else {
                    None
                };
                (r, st, eq, deaths)
            } else {
                (
                    None,
                    None,
                    CharacterEquipment {
                        weapons: Vec::new(),
                        armor: Vec::new(),
                        talismans: Vec::new(),
                    },
                    None,
                )
            };

        chars.push(CharacterSlotInfo {
            slot_index: slot + 1,
            name,
            level,
            playtime_secs: secs,
            death_count,
            runes,
            runes_memory,
            stats,
            equipment,
            map_id,
            location_name,
            location_aliases,
        });
    }

    chars.sort_by(|a, b| b.playtime_secs.cmp(&a.playtime_secs));
    (chars, deleted_count)
}

/// Extract summary metadata for the primary character (plus aggregated location aliases across slots).
pub fn parse_sl2_metadata(data: &[u8]) -> SaveMetadata {
    let (chars, _) = parse_characters_inner(data, false);
    if let Some(primary) = chars.first() {
        let all_aliases = chars
            .iter()
            .map(|c| c.location_aliases.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        SaveMetadata {
            char_name: Some(primary.name.clone()),
            char_level: Some(primary.level),
            playtime_secs: Some(primary.playtime_secs),
            location_name: if primary.location_name.is_empty() {
                None
            } else {
                Some(primary.location_name.clone())
            },
            location_aliases: if all_aliases.is_empty() {
                None
            } else {
                Some(all_aliases)
            },
        }
    } else {
        SaveMetadata {
            char_name: None,
            char_level: None,
            playtime_secs: None,
            location_name: None,
            location_aliases: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_resolve_malenia_and_dlc_bosses() {
        let (loc, aliases) = locations::resolve_location(15, 0, 0, 0);
        assert!(loc.contains("圣树"));
        assert!(aliases.contains("玛莲妮亚") && aliases.contains("女武神"));

        let (dlc_loc, dlc_aliases) = locations::resolve_location(20, 1, 0, 0);
        assert!(dlc_loc.contains("神之门"));
        assert!(dlc_aliases.contains("拉塔恩") && dlc_aliases.contains("米塔恩"));

        let (m_loc, m_aliases) = locations::resolve_location(21, 0, 0, 0);
        assert!(m_loc.contains("幽影城"));
        assert!(m_aliases.contains("梅瑟莫"));
    }

    #[test]
    fn parse_synthetic_bnd4_extracts_stats_runes_location_and_deleted_count() {
        let mut buf = vec![0u8; 0x19603B0];
        buf[0..4].copy_from_slice(b"BND4");

        // Slot 0 offset = 0x300, size = 0x20000
        let slot0_off = 0x300usize;
        let slot0_sz = 0x20000u64;
        let d0 = 0x40;
        buf[d0 + 0x08..d0 + 0x10].copy_from_slice(&slot0_sz.to_le_bytes());
        buf[d0 + 0x10..d0 + 0x14].copy_from_slice(&(slot0_off as u32).to_le_bytes());

        // MapID m15_00_00_00 (Haligtree / Malenia) at slot0 + 0x14..0x18 reversed
        buf[slot0_off + 0x17] = 15;
        buf[slot0_off + 0x16] = 0;
        buf[slot0_off + 0x15] = 0;
        buf[slot0_off + 0x14] = 0;

        // Place PlayerGameData at slot0 + 0x2000:
        // 8 stats summing to 150 + 79 = 229 -> [60, 25, 35, 50, 20, 10, 19, 10]
        let lv_off = slot0_off + 0x2000;
        let stats = [60u32, 25, 35, 50, 20, 10, 19, 10];
        for (i, &val) in stats.iter().enumerate() {
            let o = lv_off - 44 + i * 4;
            buf[o..o + 4].copy_from_slice(&val.to_le_bytes());
        }
        buf[lv_off..lv_off + 4].copy_from_slice(&150u32.to_le_bytes());
        buf[lv_off + 4..lv_off + 8].copy_from_slice(&88888u32.to_le_bytes()); // current runes
        buf[lv_off + 8..lv_off + 12].copy_from_slice(&9999999u32.to_le_bytes()); // runes_mem
                                                                                 // Equip Moonveil +10 in Right 1 (+0x298) and Shard of Alexander (1231) in Talisman 1 (+0x2D8)
        buf[lv_off + 0x298..lv_off + 0x29C].copy_from_slice(&9_020_010u32.to_le_bytes());
        buf[lv_off + 0x2D8..lv_off + 0x2DC].copy_from_slice(&1231u32.to_le_bytes());

        // USER_DATA10 descriptor at entry 10
        let ud10_off = 0x19003A0usize;
        let d10 = 0x40 + 10 * 0x20;
        buf[d10 + 0x10..d10 + 0x14].copy_from_slice(&(ud10_off as u32).to_le_bytes());

        // Active flag for slot 0 = 1, slot 1 = 0 (deleted)
        buf[ud10_off + 0x1964] = 1;
        buf[ud10_off + 0x1964 + 1] = 0;

        // Slot 0 summary
        let s0 = ud10_off + 0x196E;
        let name0: Vec<u8> = "Tarnished"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        buf[s0..s0 + name0.len()].copy_from_slice(&name0);
        buf[s0 + 0x22..s0 + 0x26].copy_from_slice(&150u32.to_le_bytes());
        buf[s0 + 0x26..s0 + 0x2A].copy_from_slice(&36000u32.to_le_bytes());
        buf[s0 + 0x2A..s0 + 0x2E].copy_from_slice(&9999999u32.to_le_bytes());

        // Slot 1 deleted character name still present in summary
        let s1 = ud10_off + 0x196E + 0x24C;
        let name1: Vec<u8> = "OldHero"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        buf[s1..s1 + name1.len()].copy_from_slice(&name1);

        let (chars, deleted) = parse_all_characters_with_deleted(&buf);
        assert_eq!(deleted, 1);
        assert_eq!(chars.len(), 1);
        let c = &chars[0];
        assert_eq!(c.name, "Tarnished");
        assert_eq!(c.level, 150);
        assert_eq!(c.runes, Some(88888));
        assert_eq!(c.runes_memory, 9999999);
        assert!(c.location_name.contains("圣树"));
        assert!(c.location_aliases.contains("女武神"));
        let st = c.stats.as_ref().expect("stats parsed");
        assert_eq!(st.vigor, 60);
        assert_eq!(st.strength, 50);
        assert_eq!(c.equipment.weapons.len(), 1);
        assert_eq!(c.equipment.weapons[0].name, "玛莲妮亚的义手刀 +10");
        assert_eq!(c.equipment.talismans, vec!["亚历山大的碎片"]);
    }

    #[test]
    fn parses_steam_vdf_and_acf_correctly() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"apps"
		{
			"1245620"		"68000000000"
		}
	}
}
"#;
        let libs = parse_vdf_library_paths(vdf);
        assert_eq!(
            libs,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
            ]
        );

        let acf = r#"
"AppState"
{
	"appid"		"1245620"
	"name"		"ELDEN RING"
	"installdir"		"ELDEN RING"
}
"#;
        assert_eq!(parse_acf_installdir(acf).as_deref(), Some("ELDEN RING"));
    }

    #[test]
    fn resolves_game_exe_preferring_eac_launcher() {
        // Keep scratch inside the crate's target/test-tmp so the test never
        // touches the real save root or the shared OS temp directory.
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("gv_steam_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game_dir = dir
            .join("steamapps")
            .join("common")
            .join("ELDEN RING")
            .join("Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        let er = game_dir.join("eldenring.exe");
        std::fs::write(&er, b"er").unwrap();
        assert_eq!(resolve_elden_ring_in_library(&dir).as_ref(), Some(&er));

        let eac = game_dir.join("start_protected_game.exe");
        std::fs::write(&eac, b"eac").unwrap();
        assert_eq!(resolve_elden_ring_in_library(&dir).as_ref(), Some(&eac));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn elden_test_root(tag: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("gv_elden_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set_mtime(path: &Path, secs: u64) {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn discover_profiles_in_injects_save_root_and_filters_files() {
        let root = elden_test_root("discover");
        let steam = root.join("76561198330954970");
        let other = root.join("76561198000000001");
        let bad = root.join("not_a_steamid");
        for d in [&steam, &other, &bad] {
            fs::create_dir_all(d).unwrap();
        }
        let sl2 = steam.join("ER0000.sl2");
        fs::write(&sl2, vec![1u8; 1_100_000]).unwrap();
        let co2 = steam.join("ER0000.co2");
        fs::write(&co2, vec![2u8; 1_100_000]).unwrap();
        // Excluded: backup, temp, tiny, non-save, wrong folder, root-level file.
        fs::write(steam.join("ER0000.sl2.bak"), vec![3u8; 1_100_000]).unwrap();
        fs::write(steam.join("ER0000.sl2.gvtmp.1.2"), vec![4u8; 1_100_000]).unwrap();
        fs::write(steam.join("tiny.sl2"), vec![5u8; 100]).unwrap();
        fs::write(steam.join("notes.txt"), vec![6u8; 1_100_000]).unwrap();
        fs::write(bad.join("ER0000.sl2"), vec![7u8; 1_100_000]).unwrap();
        fs::write(root.join("ER0000.sl2"), vec![8u8; 1_100_000]).unwrap();
        // Explicit mtimes so ordering is deterministic: co2 newest -> active.
        set_mtime(&sl2, 1_000);
        set_mtime(&co2, 2_000);

        let profiles = discover_profiles_in(&root);
        let found: Vec<(&str, &str)> = profiles
            .iter()
            .map(|p| (p.steam_id.as_str(), p.filename.as_str()))
            .collect();
        assert_eq!(
            found,
            vec![
                ("76561198330954970", "ER0000.co2"),
                ("76561198330954970", "ER0000.sl2"),
            ],
            "only valid SteamID folders' save files should be discovered"
        );
        assert_eq!(profiles[0].modified_at, 2_000);
        assert_eq!(profiles[1].modified_at, 1_000);
        assert!(profiles[0].is_active);
        assert!(!profiles[1].is_active);
        assert!(profiles[0].on_disk && profiles[1].on_disk);
        assert_eq!(profiles[0].display_name, "无缝联机 (.co2)");
        assert_eq!(profiles[1].display_name, "原版存档");
        assert_eq!(profiles[1].full_path, sl2.to_string_lossy().to_string());

        // Vault-only placeholder under the injected root; identity is validated.
        let h = historical_profile_in(&root, "76561198330954970", "ER0000.sl2").unwrap();
        assert_eq!(h.full_path, sl2.to_string_lossy().to_string());
        assert_eq!(h.display_name, "原版存档");
        assert!(!h.on_disk);
        assert!(!h.is_active);
        assert_eq!(h.modified_at, 0);
        assert!(historical_profile_in(&root, "../evil", "ER0000.sl2").is_none());
        assert!(historical_profile_in(&root, "76561198330954970", "../ER0000.sl2").is_none());
        assert!(historical_profile_in(&root, "123", "ER0000.sl2").is_none());
        assert!(historical_profile_in(&root, "76561198330954970", "a/b").is_none());

        // Configurable stable read: wait_ms = 0 never sleeps for a stable file.
        let started = std::time::Instant::now();
        let bytes = read_save_stable_with(&sl2, 0).unwrap();
        assert_eq!(bytes.len(), 1_100_000);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(read_save_stable_with(&root.join("missing.sl2"), 0).is_err());
        // Production wrapper still exists with the default 90ms wait.
        assert_eq!(SAVE_STABLE_WAIT_MS, 90);
        assert_eq!(read_save_stable(&sl2).unwrap().len(), 1_100_000);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_slot_deaths_scans_past_300kb_for_late_game_and_dlc_saves() {
        // Full real 0x280000 (2.62 MB) Elden Ring slot with populated/dirty
        // early event_flags (late-game Lv.211 / Shadow of the Erdtree DLC).
        let mut slot = vec![0u8; 0x280000];
        let pos = 0x5A120usize; // ~368 KB (past old 300 KB cap)
        slot[pos..pos + 4].copy_from_slice(&347u32.to_le_bytes());
        slot[pos + 4..pos + 8].copy_from_slice(&[0xFF; 4]); // character_type = -1
        slot[pos + 8] = 0x00; // in_online_session_flag
        slot[pos + 9..pos + 13].copy_from_slice(&8u32.to_le_bytes()); // character_type_online = 8
        slot[pos + 13..pos + 17].copy_from_slice(&11_101_950u32.to_le_bytes()); // Roundtable Hold grace
        slot[pos + 17] = 0x00; // not_alone_flag
        // Populate early event_flags with non-zero bits (would have broken the old heuristic).
        for b in &mut slot[pos + 0x1A..pos + 0x80] {
            *b = 0xAB;
        }
        // event_flags terminator == 0x00 followed by small FieldArea.size
        let ef_term = pos + 0x1A + 0x1BF99F;
        slot[ef_term] = 0x00;
        slot[ef_term + 1..ef_term + 5].copy_from_slice(&0x120u32.to_le_bytes());
        assert_eq!(parse_slot_deaths(&slot), Some(347));

        // Implausible sentinel values (> 1_000_000) are rejected rather than shown as garbage.
        slot[pos..pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_slot_deaths(&slot), None);
    }

    #[test]
    fn parse_slot_details_handles_overflowing_stat_words_without_panic() {
        let mut slot = vec![0u8; 0x100];
        let mem_off = 60usize;
        let lv_off = mem_off - 8;
        slot[mem_off..mem_off + 4].copy_from_slice(&1000u32.to_le_bytes());
        slot[lv_off..lv_off + 4].copy_from_slice(&10u32.to_le_bytes());
        // Fill all 8 preceding stat words with u32::MAX (would overflow in debug if summed before `valid`).
        for i in 0..8 {
            let off = lv_off - 44 + i * 4;
            slot[off..off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        let (runes, stats, _eq) = parse_slot_details(&slot, 10, 1000);
        assert!(runes.is_none());
        assert!(stats.is_none());
    }

    #[test]
    fn parse_characters_handles_overflowing_slot_size_and_metadata_matches() {
        let mut data = vec![0u8; 0x1903000];
        data[0..4].copy_from_slice(b"BND4");
        let ud10_offset = 0x1000usize;
        let entry_10_desc = 0x40 + 10 * 0x20;
        data[entry_10_desc + 0x10..entry_10_desc + 0x14]
            .copy_from_slice(&(ud10_offset as u32).to_le_bytes());
        let active_flags_off = ud10_offset + 0x1964;
        let summary_base = ud10_offset + 0x196E;
        data[active_flags_off] = 1;
        let name: Vec<u8> = "Tarnished"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        data[summary_base..summary_base + name.len()].copy_from_slice(&name);
        data[summary_base + 0x22..summary_base + 0x26].copy_from_slice(&42u32.to_le_bytes());
        data[summary_base + 0x26..summary_base + 0x2A].copy_from_slice(&3600u32.to_le_bytes());

        // Set entry 0 slot_off = 0x300, slot_size = u64::MAX - 0x200 (wraps past data.len() without checked_add).
        let slot_desc = 0x40usize;
        data[slot_desc + 0x08..slot_desc + 0x10]
            .copy_from_slice(&(u64::MAX - 0x200).to_le_bytes());
        data[slot_desc + 0x10..slot_desc + 0x14].copy_from_slice(&0x300u32.to_le_bytes());

        let (chars, deleted) = parse_all_characters_with_deleted(&data);
        assert_eq!(deleted, 0);
        assert_eq!(chars.len(), 1);
        assert_eq!(chars[0].name, "Tarnished");
        assert_eq!(chars[0].level, 42);
        assert_eq!(chars[0].playtime_secs, 3600);
        assert!(chars[0].stats.is_none());

        let meta = parse_sl2_metadata(&data);
        assert_eq!(meta.char_name.as_deref(), Some("Tarnished"));
        assert_eq!(meta.char_level, Some(42));
        assert_eq!(meta.playtime_secs, Some(3600));
    }
}

/// Extract quoted key-value pairs on each line of a Valve VDF/ACF file.
fn parse_vdf_kv_line(line: &str) -> Option<(String, String)> {
    let mut parts = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut buf = String::new();
            let mut escaped = false;
            for ch in chars.by_ref() {
                if escaped {
                    buf.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    break;
                } else {
                    buf.push(ch);
                }
            }
            parts.push(buf);
            if parts.len() == 2 {
                return Some((parts.remove(0), parts.remove(0)));
            }
        }
    }
    None
}

pub fn parse_vdf_library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in vdf.lines() {
        if let Some((k, v)) = parse_vdf_kv_line(line) {
            if k.eq_ignore_ascii_case("path") && !v.trim().is_empty() {
                let p = PathBuf::from(v.trim());
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

pub fn parse_acf_installdir(acf: &str) -> Option<String> {
    for line in acf.lines() {
        if let Some((k, v)) = parse_vdf_kv_line(line) {
            if k.eq_ignore_ascii_case("installdir") && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn resolve_elden_ring_in_library(lib_root: &Path) -> Option<PathBuf> {
    let steamapps = lib_root.join("steamapps");
    let acf_path = steamapps.join("appmanifest_1245620.acf");
    let install_dir = fs::read_to_string(&acf_path)
        .ok()
        .and_then(|s| parse_acf_installdir(&s))
        .unwrap_or_else(|| "ELDEN RING".to_string());

    let game_dir = steamapps.join("common").join(&install_dir).join("Game");
    for candidate in ["start_protected_game.exe", "eldenring.exe"] {
        let p = game_dir.join(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "windows")]
pub fn detect_steam_elden_ring_path() -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let mut steam_roots: Vec<PathBuf> = Vec::new();
    if let Ok(hkcu) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam") {
        if let Ok(p) = hkcu.get_value::<String, _>("SteamPath") {
            if !p.trim().is_empty() {
                steam_roots.push(PathBuf::from(p.replace('/', "\\")));
            }
        }
    }
    for sub in [r"SOFTWARE\WOW6432Node\Valve\Steam", r"SOFTWARE\Valve\Steam"] {
        if let Ok(hklm) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(sub) {
            if let Ok(p) = hklm.get_value::<String, _>("InstallPath") {
                let pb = PathBuf::from(p.replace('/', "\\"));
                if !steam_roots.contains(&pb) {
                    steam_roots.push(pb);
                }
            }
        }
    }

    let mut libraries: Vec<PathBuf> = Vec::new();
    for root in steam_roots {
        if !libraries.contains(&root) {
            libraries.push(root.clone());
        }
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for lib in parse_vdf_library_paths(&text) {
                if !libraries.contains(&lib) {
                    libraries.push(lib);
                }
            }
        }
    }

    for lib in libraries {
        if let Some(found) = resolve_elden_ring_in_library(&lib) {
            return Some(found);
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
pub fn detect_steam_elden_ring_path() -> Option<PathBuf> {
    None
}
