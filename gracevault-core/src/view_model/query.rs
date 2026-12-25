//! Search query parsing and date/time matching for `view_model`.

use super::{ItemSection, ViewSnapshot};
use chrono::{Datelike, Local, TimeZone, Timelike, Weekday};

// ---------------------------------------------------------------------------
// Search helpers
// ---------------------------------------------------------------------------

/// A parsed query: trimmed, lowercased, plus the precomputed date/time field
/// specification (if the query parses as a date/time expression). A query that
/// does not parse has no date/time interpretation; bare short numbers (`12`,
/// `18`) fail to parse and stay sequence-only.
pub(super) struct Query<'a> {
    pub(super) trimmed: &'a str,
    lower: String,
    date_spec: Option<DateSpec>,
}

impl<'a> Query<'a> {
    pub(super) fn new(raw: &'a str) -> Self {
        let trimmed = raw.trim();
        let lower = trimmed.to_lowercase();
        let date_spec = parse_date_query(&lower);
        Self {
            trimmed,
            lower,
            date_spec,
        }
    }

    pub(super) fn matches(&self, snapshot: &ViewSnapshot, section: ItemSection) -> bool {
        if self.lower.is_empty() {
            return true;
        }
        // 1. Text fields + category/state labels.
        if text_haystack(snapshot, section).contains(&self.lower) {
            return true;
        }
        // 2. `#seq` / bare sequence number.
        if seq_matches(snapshot.seq_num, &self.lower) {
            return true;
        }
        // 3. Local date/time fields (when the query parses as a date/time).
        if let Some(spec) = self.date_spec.as_ref() {
            if date_matches(snapshot, section, spec) {
                return true;
            }
        }
        false
    }
}

/// All searchable text for a row, lowercased. `title` and `note` are both
/// present even when the note wins the display name, so old titles stay
/// searchable after adding a note (US-24).
fn text_haystack(snapshot: &ViewSnapshot, section: ItemSection) -> String {
    let mut haystack = String::with_capacity(96);
    haystack.push_str(&snapshot.title);
    haystack.push(' ');
    haystack.push_str(&snapshot.note);
    haystack.push(' ');
    haystack.push_str(snapshot.display_title());
    haystack.push(' ');
    if let Some(value) = &snapshot.char_name {
        haystack.push_str(value);
        haystack.push(' ');
    }
    if let Some(value) = &snapshot.location_name {
        haystack.push_str(value);
        haystack.push(' ');
    }
    if let Some(value) = &snapshot.location_aliases {
        haystack.push_str(value);
        haystack.push(' ');
    }
    for term in category_terms(&snapshot.category) {
        haystack.push_str(term);
        haystack.push(' ');
    }
    match section {
        ItemSection::Snapshot => {}
        ItemSection::RestorePoint => haystack.push_str("还原点 "),
        ItemSection::Deleted => haystack.push_str("已删除 已删除的存档 已删除的快照 "),
    }
    haystack.to_lowercase()
}

/// Searchable category/state labels for a category. Covers the visible labels
/// (`手动保存`, `定时备份`, `进游戏时`, `退游戏时`, `还原前保护`) and the
/// shorter/alias forms users type (`手动`, `定时`, `启动`, `退出`, `还原点`).
fn category_terms(category: &str) -> &'static [&'static str] {
    match category {
        "manual" => &["manual", "手动", "手动保存", "手动存档", "手动快照"],
        "auto" => &["auto", "自动", "自动备份", "定时", "定时备份"],
        "launch" => &["launch", "启动", "启动时", "进游戏", "进游戏时"],
        "exit" => &["exit", "退出", "退出时", "退游戏", "退游戏时"],
        "pre_restore" => &[
            "pre_restore",
            "还原点",
            "还原前保护",
            "还原前自动保护",
            "保护",
        ],
        _ => &[],
    }
}

/// `#<digits>` prefix match on `#seq_num`; bare digits exact-match `seq_num`.
/// `seq_num == 0` never matches (historical restore points are unnumbered).
fn seq_matches(seq_num: i64, query_lower: &str) -> bool {
    if seq_num <= 0 || query_lower.is_empty() {
        return false;
    }
    if let Some(rest) = query_lower.strip_prefix('#') {
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        return format!("#{seq_num}").starts_with(query_lower);
    }
    if query_lower.chars().all(|c| c.is_ascii_digit()) {
        return seq_num.to_string() == query_lower;
    }
    false
}

/// Parsed local date/time query. Every `Some` field must equal the row's local
/// timestamp field; `None` means "not specified". Field-by-field comparison is
/// what makes short forms boundary-safe: `12-1` is (month 12, day 1), so it
/// can never match day 10..19; `1月5日` is (month 1, day 5), so it can never
/// match November or the 15th; `2026-1` is (year 2026, month 1), so it can
/// never match October-December.
#[derive(Debug, Clone, Copy, Default)]
struct DateSpec {
    year: Option<i32>,
    month: Option<u32>,
    day: Option<u32>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    weekday: Option<Weekday>,
}

impl DateSpec {
    pub(super) fn is_empty(&self) -> bool {
        self.year.is_none()
            && self.month.is_none()
            && self.day.is_none()
            && self.hour.is_none()
            && self.minute.is_none()
            && self.second.is_none()
            && self.weekday.is_none()
    }
}

#[derive(Debug, Clone, Copy)]
struct TimeParts {
    hour: u32,
    minute: u32,
    second: Option<u32>,
}

fn all_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_digits(text: &str) -> Option<u32> {
    if all_ascii_digits(text) {
        text.parse::<u32>().ok()
    } else {
        None
    }
}

fn in_range(value: Option<u32>, min: u32, max: u32) -> Option<u32> {
    value.filter(|v| (min..=max).contains(v))
}

fn parse_weekday(text: &str) -> Option<Weekday> {
    match text {
        "周一" | "星期一" => Some(Weekday::Mon),
        "周二" | "星期二" => Some(Weekday::Tue),
        "周三" | "星期三" => Some(Weekday::Wed),
        "周四" | "星期四" => Some(Weekday::Thu),
        "周五" | "星期五" => Some(Weekday::Fri),
        "周六" | "星期六" => Some(Weekday::Sat),
        "周日" | "星期日" => Some(Weekday::Sun),
        _ => None,
    }
}

/// Parse a Chinese date form: `Y年M月D日`, `Y年M月`, `Y年`, `M月D日`, `M月`.
fn parse_chinese_date(text: &str) -> Option<DateSpec> {
    let mut spec = DateSpec::default();
    if let Some(rest) = text.strip_suffix('日') {
        // `Y年M月D日` or `M月D日`.
        let (year_part, month_day) = match rest.split_once('年') {
            Some((year, month_day)) => (Some(year), month_day),
            None => (None, rest),
        };
        let (month_part, day_part) = month_day.split_once('月')?;
        if let Some(year_part) = year_part {
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
        }
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
        spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
        return Some(spec);
    }
    if let Some(rest) = text.strip_suffix('月') {
        // `Y年M月` or `M月`.
        let (year_part, month_part) = match rest.split_once('年') {
            Some((year, month)) => (Some(year), month),
            None => (None, rest),
        };
        if let Some(year_part) = year_part {
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
        }
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
        return Some(spec);
    }
    if let Some(year_part) = text.strip_suffix('年') {
        if year_part.len() != 4 {
            return None;
        }
        let year = parse_digits(year_part)? as i32;
        if !(1..=9999).contains(&year) {
            return None;
        }
        spec.year = Some(year);
        return Some(spec);
    }
    None
}

/// Parse separator-based numeric date forms with one consistent separator:
/// `Y-M-D`, `Y/M/D`, `Y.M.D`, `Y-M`, `M-D` (zero-padded or unpadded parts).
fn parse_separated_date(text: &str) -> Option<DateSpec> {
    let separator = ['-', '/', '.']
        .into_iter()
        .find(|sep| text.contains(*sep))?;
    // Mixed separators (`2026-12/18`) are not a supported form.
    if text
        .chars()
        .any(|c| matches!(c, '-' | '/' | '.') && c != separator)
    {
        return None;
    }
    let parts: Vec<&str> = text.split(separator).collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || !all_ascii_digits(part))
    {
        return None;
    }
    let mut spec = DateSpec::default();
    match parts.as_slice() {
        [year_part, month_part, day_part] => {
            // Only `Y-M-D` (4-digit year first) is supported.
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
            spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
            spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
        }
        [first, second] => {
            if first.len() == 4 {
                // `Y-M`: year-month.
                let year = parse_digits(first)? as i32;
                if !(1..=9999).contains(&year) {
                    return None;
                }
                spec.year = Some(year);
                spec.month = Some(in_range(parse_digits(second), 1, 12)?);
            } else {
                // `M-D`: month-day.
                spec.month = Some(in_range(parse_digits(first), 1, 12)?);
                spec.day = Some(in_range(parse_digits(second), 1, 31)?);
            }
        }
        _ => return None,
    }
    Some(spec)
}

/// Compact numeric forms: `YYYY` (year), `YYYYMM` (year-month), `YYYYMMDD`.
/// Other lengths (e.g. `12`, `18`, `123`) are not dates -> sequence-only.
fn parse_compact_date(text: &str) -> Option<DateSpec> {
    if !all_ascii_digits(text) {
        return None;
    }
    let (year_part, month_part, day_part) = match text.len() {
        4 => (&text[..4], None, None),
        6 => (&text[..4], Some(&text[4..6]), None),
        8 => (&text[..4], Some(&text[4..6]), Some(&text[6..8])),
        _ => return None,
    };
    let year = parse_digits(year_part)? as i32;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let mut spec = DateSpec {
        year: Some(year),
        ..DateSpec::default()
    };
    if let Some(month_part) = month_part {
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
    }
    if let Some(day_part) = day_part {
        spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
    }
    Some(spec)
}

/// Parse the date part of a query (anything before the time). An empty part
/// means "time only"; a weekday label is also accepted here (`周五 12:34`).
fn parse_date_part(part: &str) -> Option<DateSpec> {
    let part = part.trim();
    if part.is_empty() {
        return Some(DateSpec::default());
    }
    if let Some(weekday) = parse_weekday(part) {
        return Some(DateSpec {
            weekday: Some(weekday),
            ..DateSpec::default()
        });
    }
    if part.contains('年') || part.contains('月') || part.contains('日') {
        return parse_chinese_date(part);
    }
    if part.contains('-') || part.contains('/') || part.contains('.') {
        return parse_separated_date(part);
    }
    parse_compact_date(part)
}

/// Extract the trailing `H:MM[:SS]` time from a normalized query (the first
/// `:` starts it). Returns the date prefix (trimmed of trailing spaces / ISO
/// `t`) and the time fields. Only whitespace may follow the time.
fn extract_time(query: &str) -> Option<(&str, TimeParts)> {
    let colon = query.find(':')?;
    let bytes = query.as_bytes();
    let mut start = colon;
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let hour_digits = colon - start;
    if hour_digits == 0 || hour_digits > 2 {
        return None;
    }
    let hour = parse_digits(&query[start..colon])?;
    if hour > 23 {
        return None;
    }
    let mut pos = colon + 1;
    let minute_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let minute_digits = pos - minute_start;
    if minute_digits == 0 || minute_digits > 2 {
        return None;
    }
    let minute = parse_digits(&query[minute_start..pos])?;
    if minute > 59 {
        return None;
    }
    // Optional `:SS` seconds.
    let mut second = None;
    if pos < bytes.len() && bytes[pos] == b':' {
        let second_start = pos + 1;
        let mut end = second_start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let second_digits = end - second_start;
        if second_digits == 0 || second_digits > 2 {
            return None;
        }
        let value = parse_digits(&query[second_start..end])?;
        if value > 59 {
            return None;
        }
        second = Some(value);
        pos = end;
    }
    if !query[pos..].trim().is_empty() {
        return None;
    }
    let date_part = query[..start].trim_end_matches([' ', 't']);
    Some((
        date_part,
        TimeParts {
            hour,
            minute,
            second,
        },
    ))
}

/// Parse a lowercased query into a [`DateSpec`], or `None` when it is not a
/// supported date/time expression (then text/sequence matching still applies).
/// Full-width colons are folded into `:`. Nothing here reads the clock.
fn parse_date_query(query: &str) -> Option<DateSpec> {
    let normalized = query.trim().replace('：', ":");
    let normalized = normalized.as_str();
    if normalized.is_empty() {
        return None;
    }
    if let Some(weekday) = parse_weekday(normalized) {
        return Some(DateSpec {
            weekday: Some(weekday),
            ..DateSpec::default()
        });
    }
    if let Some((date_part, time)) = extract_time(normalized) {
        let mut spec = parse_date_part(date_part)?;
        spec.hour = Some(time.hour);
        spec.minute = Some(time.minute);
        spec.second = time.second;
        if spec.is_empty() {
            None
        } else {
            Some(spec)
        }
    } else {
        let spec = parse_date_part(normalized)?;
        if spec.is_empty() {
            None
        } else {
            Some(spec)
        }
    }
}

fn local_datetime(ts: i64) -> Option<chrono::DateTime<Local>> {
    if ts <= 0 {
        return None;
    }
    Local.timestamp_opt(ts, 0).single()
}

/// Compare a parsed date/time spec field-by-field with the row's local
/// timestamp. Every specified field must match; unspecified fields are free.
fn spec_matches_ts(spec: &DateSpec, ts: i64) -> bool {
    let Some(dt) = local_datetime(ts) else {
        return false;
    };
    if let Some(year) = spec.year {
        if dt.year() != year {
            return false;
        }
    }
    if let Some(month) = spec.month {
        if dt.month() != month {
            return false;
        }
    }
    if let Some(day) = spec.day {
        if dt.day() != day {
            return false;
        }
    }
    if let Some(hour) = spec.hour {
        if dt.hour() != hour {
            return false;
        }
    }
    if let Some(minute) = spec.minute {
        if dt.minute() != minute {
            return false;
        }
    }
    if let Some(second) = spec.second {
        if dt.second() != second {
            return false;
        }
    }
    if let Some(weekday) = spec.weekday {
        if dt.weekday() != weekday {
            return false;
        }
    }
    true
}

/// Match a parsed date/time spec against a row's local timestamp(s). Deleted
/// rows are matched against both `created_at` and `deleted_at` (the latter only
/// in the recycle bin's deleted section); invalid/non-positive timestamps never
/// match a date query.
fn date_matches(snapshot: &ViewSnapshot, section: ItemSection, spec: &DateSpec) -> bool {
    if spec_matches_ts(spec, snapshot.created_at) {
        return true;
    }
    if section == ItemSection::Deleted
        && snapshot.deleted_at > 0
        && spec_matches_ts(spec, snapshot.deleted_at)
    {
        return true;
    }
    false
}

/// Local calendar `(YYYY-MM-DD, YYYY年M月D日)` for a timestamp; empty strings
/// for non-positive/invalid timestamps. Never reads the clock.
pub(super) fn date_key_label(ts: i64) -> (String, String) {
    if ts <= 0 {
        return (String::new(), String::new());
    }
    match Local.timestamp_opt(ts, 0).single() {
        Some(dt) => (
            format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day()),
            format!("{}年{}月{}日", dt.year(), dt.month(), dt.day()),
        ),
        None => (String::new(), String::new()),
    }
}

