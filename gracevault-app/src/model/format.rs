//! Display formatting helpers and storage-to-view-model mapping.

use super::{SnapshotData, SnapshotRecord, ViewInputs, ViewSnapshot};
use chrono::{Local, TimeZone};

// ---------------------------------------------------------------------------
// Small display helpers
// ---------------------------------------------------------------------------

/// Display title of a record: non-empty trimmed `note` wins, otherwise `title`.
pub fn display_title(record: &SnapshotRecord) -> &str {
    let note = record.note.trim();
    if note.is_empty() {
        record.title.as_str()
    } else {
        note
    }
}

/// Human label of a snapshot category.
pub fn category_label(category: &str) -> &'static str {
    match category {
        "manual" => "手动保存",
        "auto" => "定时备份",
        "launch" => "进游戏时自动备份",
        "exit" => "退游戏时自动备份",
        "pre_restore" => "还原点",
        _ => "存档",
    }
}

/// Local `YYYY-MM-DD HH:MM` for a UTC-seconds timestamp (empty when invalid).
pub fn format_timestamp(secs: i64) -> String {
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

/// Local `HH:MM` for a UTC-seconds timestamp (`--:--` when invalid). Used by
/// the automatic-backup status line (`上次 HH:MM`, US-07).
pub fn format_hhmm(secs: i64) -> String {
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%H:%M").to_string(),
        None => "--:--".to_string(),
    }
}

/// `H:MM:SS` playtime (hours are not wrapped at 24).
pub fn format_playtime(secs: u32) -> String {
    format!(
        "{}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Signed integer delta formatted with an explicit leading `+` / `-` sign
/// (`0` carries no sign). Handles `i64::MIN` without overflow.
pub fn format_signed_i64(n: i64) -> String {
    if n > 0 {
        format!("+{n}")
    } else if n < 0 {
        format!("-{}", n.unsigned_abs())
    } else {
        "0".to_string()
    }
}

/// Signed playtime delta formatted in idiomatic Chinese for the restore
/// confirmation page (`+1 小时 30 分`, `-2 分钟`, `+45 秒`, `0 秒`).
/// When the magnitude is at least one hour, sub-minute seconds are truncated
/// to match the rest of the inspector UI.
pub fn format_signed_playtime(delta_secs: i64) -> String {
    if delta_secs == 0 {
        return "0 秒".to_string();
    }
    let sign = if delta_secs > 0 { "+" } else { "-" };
    let abs = delta_secs.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let seconds = abs % 60;
    if hours > 0 && minutes > 0 {
        format!("{sign}{hours} 小时 {minutes} 分")
    } else if hours > 0 {
        format!("{sign}{hours} 小时")
    } else if minutes > 0 && seconds > 0 {
        format!("{sign}{minutes} 分 {seconds} 秒")
    } else if minutes > 0 {
        format!("{sign}{minutes} 分钟")
    } else {
        format!("{sign}{seconds} 秒")
    }
}

/// One-line meta used by the lightbox header: time · category · character/level
/// · playtime · location (only the parts that exist).
pub fn snapshot_meta(record: &SnapshotRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    let time = format_timestamp(record.created_at);
    if !time.is_empty() {
        parts.push(time);
    }
    parts.push(category_label(&record.category).to_string());
    let mut who = String::new();
    if let Some(name) = record
        .char_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        who.push_str(name);
    }
    if let Some(level) = record.char_level {
        if !who.is_empty() {
            who.push(' ');
        }
        who.push_str(&format!("Lv.{level}"));
    }
    if !who.is_empty() {
        parts.push(who);
    }
    if let Some(secs) = record.playtime_secs {
        parts.push(format_playtime(secs));
    }
    if let Some(loc) = record
        .location_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(loc.to_string());
    }
    parts.join(" · ")
}


// ---------------------------------------------------------------------------
// View-model mapping
// ---------------------------------------------------------------------------

/// `SnapshotRecord` -> reducer input (all 20 fields).
pub fn to_view_snapshot(record: &SnapshotRecord) -> ViewSnapshot {
    ViewSnapshot {
        id: record.id,
        seq_num: record.seq_num,
        steam_id: record.steam_id.clone(),
        filename: record.filename.clone(),
        title: record.title.clone(),
        note: record.note.clone(),
        category: record.category.clone(),
        starred: record.starred,
        created_at: record.created_at,
        raw_size: record.raw_size,
        stored_size: record.stored_size,
        raw_hash: record.raw_hash.clone(),
        char_name: record.char_name.clone(),
        char_level: record.char_level,
        playtime_secs: record.playtime_secs,
        location_name: record.location_name.clone(),
        location_aliases: record.location_aliases.clone(),
        has_thumb: record.has_thumb,
        deleted: record.deleted,
        deleted_at: record.deleted_at,
    }
}

/// `SnapshotData` -> reducer inputs (active + restore point + deleted).
pub fn view_inputs_from_data(data: &SnapshotData) -> ViewInputs {
    ViewInputs {
        active: data.active.iter().map(to_view_snapshot).collect(),
        restore_point: data.restore_point.as_ref().map(to_view_snapshot),
        deleted: data.deleted.iter().map(to_view_snapshot).collect(),
    }
}

