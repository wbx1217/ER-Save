//! Settings validation, preview and apply.
//!
//! B1 only persists/validates settings and performs the post-commit `max_keep`
//! pruning. OS side effects (global hotkeys, auto-start, tray) belong to
//! later batches / the platform shell; this module never touches the registry
//! or the OS.

use crate::storage::AppSettings;

use super::{
    auto_cleanup_expired, find_profile, is_commit_uncertain, lock_inner, map_storage,
    settle_auto_cleanup, uncertain_cause, AppService, ErrorKind, Inner, ProfileKey, PruneSummary,
    ServiceError, ServiceEvent, SettingsApplyOutcome, SettingsPreview,
};

impl AppService {
    /// Current persisted settings (defaults when nothing was saved yet).
    pub fn settings(&self) -> Result<AppSettings, ServiceError> {
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .get_settings()
            .map_err(|e| map_storage(e, "读取设置失败"))
    }

    /// Validate a settings draft. Returns a list of human-readable Chinese
    /// errors (empty = valid). Pure: never saves anything.
    ///
    /// Rules: `interval_minutes` 1..=180; `max_keep` 1..=500; `close_behavior`
    /// in `ask|tray|exit`; the four hotkeys must be non-empty and pairwise
    /// distinct ignoring case and whitespace. `game_launch_path` (may be empty)
    /// is not restricted.
    pub fn validate_settings(&self, draft: &AppSettings) -> Vec<String> {
        validate_settings_impl(draft)
    }

    /// Preview which automatic snapshots would be hard-deleted by
    /// `draft.max_keep` (unstarred `auto`/`launch`/`exit` rows beyond the keep
    /// count, per profile). Includes validation and profile-scan errors.
    pub fn preview_settings(&self, draft: &AppSettings) -> SettingsPreview {
        let inner = lock_inner(&self.inner);
        preview_settings_impl(&inner, draft)
    }

    /// Apply a settings draft.
    ///
    /// 1. Invalid draft -> `SettingsInvalid`, nothing saved.
    /// 2. `total_prune > 0` and `!confirm_prune` -> `PruneConfirmationRequired`,
    ///    nothing saved.
    /// 3. Save settings; a save failure rolls back to the previous settings.
    /// 4. After the settings are committed, prune automatic snapshots per
    ///    profile. Prune failures NEVER roll back the new settings: they are
    ///    reported in `warnings` and the setting stays in effect.
    pub fn apply_settings(
        &self,
        draft: &AppSettings,
        confirm_prune: bool,
    ) -> Result<SettingsApplyOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        apply_settings_locked(&mut inner, draft, confirm_prune)
    }

    /// Short alias for [`AppService::validate_settings`].
    pub fn validate(&self, draft: &AppSettings) -> Vec<String> {
        self.validate_settings(draft)
    }

    /// Short alias for [`AppService::preview_settings`].
    pub fn preview(&self, draft: &AppSettings) -> SettingsPreview {
        self.preview_settings(draft)
    }

    /// Short alias for [`AppService::apply_settings`].
    pub fn apply(
        &self,
        draft: &AppSettings,
        confirm_prune: bool,
    ) -> Result<SettingsApplyOutcome, ServiceError> {
        self.apply_settings(draft, confirm_prune)
    }

    /// B4 additive: validate and persist **only** `close_behavior`
    /// (`ask` | `tray` | `exit`, case-insensitive and trimmed; stored in its
    /// canonical lowercase form).
    ///
    /// Used by the close-confirmation dialog's `以后都这样（可在设置改回）`
    /// checkbox and by the app when the setting itself changes without a full
    /// settings draft. It is deliberately narrower than
    /// [`AppService::apply_settings`]:
    ///
    /// - validates only `close_behavior`; invalid input fails with
    ///   [`ErrorKind::SettingsInvalid`] and changes nothing;
    /// - **never** computes or runs `max_keep` pruning, never asks for prune
    ///   confirmation and never runs the 30-day recycle-bin sweep;
    /// - never touches any other field (hotkeys, `auto_start`, `max_keep`,
    ///   `interval_minutes`, `game_launch_path`, …), and
    ///   never emits `SnapshotsChanged` / `ProfilesChanged`;
    /// - on success bumps `state_version` and emits
    ///   [`ServiceEvent::SettingsChanged`] (the existing settings convention);
    ///   on validation or save failure the persisted settings are unchanged,
    ///   nothing is emitted and `state_version` is not bumped.
    ///
    /// `apply_settings` keeps its existing semantics; this method is purely
    /// additive.
    pub fn set_close_behavior_only(&self, behavior: &str) -> Result<AppSettings, ServiceError> {
        let parsed = crate::desktop::CloseBehavior::parse(behavior).ok_or_else(|| {
            ServiceError::new(
                ErrorKind::SettingsInvalid,
                format!(
                    "关闭行为无效，未保存：只能是 ask（每次询问）/ tray（最小化到托盘）/ exit（直接退出）（当前 \"{}\"）",
                    behavior.trim()
                ),
            )
        })?;
        let mut inner = lock_inner(&self.inner);
        let old = inner
            .vault
            .get_settings()
            .map_err(|e| map_storage(e, "读取旧设置失败，未保存"))?;
        let mut next = old.clone();
        next.close_behavior = parsed.as_str().to_string();
        commit_single_field_settings(&mut inner, &old, &next)
    }

    /// B4 additive: persist **only** `auto_start` (no validation needed).
    ///
    /// Used by the shell to (a) sync the stored setting to the real registry
    /// state read back at startup (US-68: the real registry value wins until
    /// the user changes the switch) and (b) record a successfully applied
    /// auto-start toggle. Like [`AppService::set_close_behavior_only`] it
    /// never prunes, never asks for prune confirmation, never touches any other
    /// field, and only bumps `state_version` + emits
    /// [`ServiceEvent::SettingsChanged`] on success. It does **not** touch the
    /// registry itself: that is the platform adapter's job, orchestrated by the
    /// shell. On save failure the persisted settings are unchanged.
    pub fn set_auto_start_only(&self, enabled: bool) -> Result<AppSettings, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let old = inner
            .vault
            .get_settings()
            .map_err(|e| map_storage(e, "读取旧设置失败，未保存"))?;
        let mut next = old.clone();
        next.auto_start = enabled;
        commit_single_field_settings(&mut inner, &old, &next)
    }
    /// Persist a single-profile game launch path override without pruning.
    ///
    /// Clearing a vanilla `ER0000.sl2` binding also clears the legacy global
    /// `game_launch_path` so the profile genuinely reverts to Steam auto-detect.
    pub fn set_profile_launch_path(
        &self,
        key: &ProfileKey,
        path: &str,
    ) -> Result<AppSettings, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let old = inner
            .vault
            .get_settings()
            .map_err(|e| map_storage(e, "读取旧设置失败，未保存"))?;
        let mut next = old.clone();
        next.set_launch_path_for_profile(&key.steam_id, &key.filename, path.to_string());
        if next
            .launch_path_for_profile(&key.steam_id, &key.filename)
            .is_none()
            && crate::storage::is_vanilla_save_filename(&key.filename)
        {
            next.game_launch_path.clear();
        }
        commit_single_field_settings(&mut inner, &old, &next)
    }
}

/// Persist a single-field settings change with the same save/rollback and
/// event convention as `apply_settings`, but without any prune planning,
/// pruning, expiry sweep or warning bookkeeping.
fn commit_single_field_settings(
    inner: &mut Inner,
    old: &AppSettings,
    next: &AppSettings,
) -> Result<AppSettings, ServiceError> {
    if let Err(e) = inner.vault.save_settings(next) {
        return match inner.vault.save_settings(old) {
            Ok(()) => Err(ServiceError::new(
                ErrorKind::Storage,
                format!("保存设置失败，已回滚到旧设置，未做任何更改：{e}"),
            )),
            Err(rollback_err) => Err(ServiceError::new(
                ErrorKind::Storage,
                format!(
                    "保存设置失败，且回滚旧设置也失败：{e}；回滚错误：{rollback_err}。请重新打开设置并手动恢复旧值。"
                ),
            )),
        };
    }
    inner.bump();
    inner.emit(ServiceEvent::SettingsChanged);
    Ok(next.clone())
}

fn validate_settings_impl(draft: &AppSettings) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();
    if draft.interval_minutes < 1 || draft.interval_minutes > 180 {
        errors.push(format!(
            "自动备份间隔必须在 1–180 分钟之间（当前 {}）",
            draft.interval_minutes
        ));
    }
    if draft.max_keep < 1 || draft.max_keep > 500 {
        errors.push(format!(
            "最多保留数量必须在 1–500 之间（当前 {}）",
            draft.max_keep
        ));
    }
    if !matches!(draft.close_behavior.as_str(), "ask" | "tray" | "exit") {
        errors.push(format!(
            "关闭行为无效：只能是 ask（每次询问）/ tray（最小化到托盘）/ exit（直接退出）（当前 \"{}\"）",
            draft.close_behavior
        ));
    }

    let hotkeys: [(&str, &str); 4] = [
        ("保存当前存档", draft.hotkey_save.as_str()),
        ("保存并收藏", draft.hotkey_star_save.as_str()),
        ("还原", draft.hotkey_restore.as_str()),
        ("显示/隐藏窗口", draft.hotkey_toggle_window.as_str()),
    ];
    let normalize = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_lowercase()
    };
    for (label, value) in hotkeys {
        if value.trim().is_empty() {
            errors.push(format!("快捷键「{label}」不能为空"));
        }
    }
    for i in 0..hotkeys.len() {
        for j in (i + 1)..hotkeys.len() {
            let (li, vi) = hotkeys[i];
            let (lj, vj) = hotkeys[j];
            let ni = normalize(vi);
            let nj = normalize(vj);
            if !ni.is_empty() && ni == nj {
                errors.push(format!(
                    "快捷键重复：「{li}」与「{lj}」不能绑定为同一按键 {}（忽略大小写与空白后相同）",
                    vi.trim()
                ));
            }
        }
    }
    errors
}

/// Every profile for which automatic snapshots might exist: cached profiles
/// (on-disk + vault-only) plus any other identity still known to the vault, so
/// a stale profile cache can never hide prune candidates.
fn settings_profile_keys(inner: &Inner) -> Result<Vec<ProfileKey>, crate::storage::StorageError> {
    let mut out: Vec<ProfileKey> = Vec::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for p in &inner.profiles {
        let k = (p.steam_id.clone(), p.filename.to_ascii_lowercase());
        if seen.insert(k) {
            out.push(ProfileKey::new(p.steam_id.clone(), p.filename.clone()));
        }
    }
    for k in inner.vault.list_known_profiles()? {
        let dedupe = (k.steam_id.clone(), k.filename.to_ascii_lowercase());
        if seen.insert(dedupe) {
            out.push(ProfileKey::new(k.steam_id, k.filename));
        }
    }
    Ok(out)
}

/// Number of unstarred `auto`/`launch`/`exit` snapshots of one profile beyond
/// `max_keep` (i.e. how many `prune_auto_snapshots` would hard-delete now).
fn auto_overage(
    inner: &Inner,
    key: &ProfileKey,
    max_keep: u32,
) -> Result<usize, crate::storage::StorageError> {
    let rows = inner.vault.list_snapshots(&key.steam_id, &key.filename)?;
    let candidates = rows
        .iter()
        .filter(|s| {
            !s.starred && !s.deleted && matches!(s.category.as_str(), "auto" | "launch" | "exit")
        })
        .count();
    Ok(candidates.saturating_sub(max_keep as usize))
}

fn preview_settings_impl(inner: &Inner, draft: &AppSettings) -> SettingsPreview {
    let mut errors = validate_settings_impl(draft);
    let mut prune_counts: Vec<(ProfileKey, usize)> = Vec::new();
    let mut total_prune = 0usize;
    match settings_profile_keys(inner) {
        Ok(keys) => {
            for key in keys {
                match auto_overage(inner, &key, draft.max_keep) {
                    Ok(n) => {
                        if n > 0 {
                            total_prune += n;
                            prune_counts.push((key, n));
                        }
                    }
                    Err(e) => errors.push(format!(
                        "档案「{}」读取自动快照失败，无法计算修剪数量：{e}",
                        profile_label(inner, &key)
                    )),
                }
            }
        }
        Err(e) => errors.push(format!("读取档案列表失败，无法计算修剪数量：{e}")),
    }
    SettingsPreview {
        prune_counts,
        total_prune,
        errors,
    }
}

fn profile_label(inner: &Inner, key: &ProfileKey) -> String {
    find_profile(&inner.profiles, key)
        .map(|p| format!("{}（{}）", p.display_name, p.filename))
        .unwrap_or_else(|| format!("{}/{}", key.steam_id, key.filename))
}

fn apply_settings_locked(
    inner: &mut Inner,
    draft: &AppSettings,
    confirm_prune: bool,
) -> Result<SettingsApplyOutcome, ServiceError> {
    // 1) Validation.
    let errors = validate_settings_impl(draft);
    if !errors.is_empty() {
        return Err(ServiceError::new(
            ErrorKind::SettingsInvalid,
            format!("设置无效，未保存：{}", errors.join("；")),
        ));
    }

    // 2) Compute the prune plan; a scan error means we cannot know how many
    //    rows would be hard-deleted, so refuse to save rather than surprise the
    //    user with unconfirmed permanent deletions.
    let preview = preview_settings_impl(inner, draft);
    let scan_errors: Vec<String> = preview
        .errors
        .into_iter()
        .filter(|e| !errors.contains(e))
        .collect();
    if !scan_errors.is_empty() {
        return Err(ServiceError::new(
            ErrorKind::Storage,
            format!(
                "无法计算将修剪的自动快照数量，设置未保存（未做任何更改）：{}",
                scan_errors.join("；")
            ),
        ));
    }
    let plan = preview.prune_counts;
    let total_prune: usize = plan.iter().map(|(_, n)| *n).sum();
    if total_prune > 0 && !confirm_prune {
        return Err(ServiceError::new(
            ErrorKind::PruneConfirmationRequired,
            format!(
                "将永久删除 {total_prune} 条旧自动快照（不进回收站、不可撤销）；请确认后再保存设置。设置尚未保存。"
            ),
        ));
    }

    // 3) Save settings; on failure roll back to the old settings.
    let old = inner
        .vault
        .get_settings()
        .map_err(|e| map_storage(e, "读取旧设置失败，设置未保存"))?;
    if let Err(e) = inner.vault.save_settings(draft) {
        return match inner.vault.save_settings(&old) {
            Ok(()) => Err(ServiceError::new(
                ErrorKind::Storage,
                format!("保存设置失败，已回滚到旧设置，未做任何更改：{e}"),
            )),
            Err(rollback_err) => Err(ServiceError::new(
                ErrorKind::Storage,
                format!(
                    "保存设置失败，且回滚旧设置也失败：{e}；回滚错误：{rollback_err}。请重新打开设置并手动恢复旧值。"
                ),
            )),
        };
    }

    // 4) Settings are committed from here on. Post-commit pruning failures are
    //    warnings only and never roll the settings back.
    let mut pruned: Vec<PruneSummary> = Vec::new();
    let mut prune_uncertain_keys: Vec<ProfileKey> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for (key, _expected) in &plan {
        let label = profile_label(inner, key);
        match inner
            .vault
            .prune_auto_snapshots(&key.steam_id, &key.filename, draft.max_keep)
        {
            Ok(out) => {
                if let Some(w) = out.warning {
                    warnings.push(format!("档案「{label}」修剪后的收尾警告：{w}"));
                }
                let removed = out.removed_ids.len();
                if removed > 0 {
                    pruned.push(PruneSummary {
                        key: key.clone(),
                        removed,
                    });
                }
            }
            Err(e) if is_commit_uncertain(&e) => {
                // P2-1: pruning may have landed even though storage returned an
                // error. Settings are already saved; announce a possible change
                // and ask the shell to refresh — never "修剪失败/未改动".
                prune_uncertain_keys.push(key.clone());
                warnings.push(format!(
                    "档案「{label}」修剪旧自动快照结果不确定（提交结果不确定，可能已落盘修剪了部分旧自动快照，也可能未生效）；新设置已保存、不会回滚；请刷新或重新打开后确认快照列表。原因：{}",
                    uncertain_cause(&e)
                ));
            }
            Err(e) => {
                warnings.push(format!(
                    "档案「{label}」修剪旧自动快照失败（新设置已保存、不会回滚；将在下次自动备份/修剪时重试）：{e}"
                ));
            }
        }
    }

    for w in &warnings {
        inner.push_warning(w.clone());
    }
    // Spec "30 天边界": applying settings is a relevant write; sweep expired
    // recycle-bin rows too (best-effort, failures only become warnings and
    // never roll back the already-saved settings).
    let cleanup = auto_cleanup_expired(inner);
    warnings.extend(cleanup.warnings.iter().cloned());
    let sv = inner.bump();
    inner.emit(ServiceEvent::SettingsChanged);
    for p in &pruned {
        inner.emit_snapshots_changed(&p.key);
    }
    for k in &prune_uncertain_keys {
        inner.emit_snapshots_changed(k);
    }
    // Profiles whose last row was pruned away (vault-only) drop out; the expiry
    // sweep may also have dropped other expired-only profiles. Refresh the
    // cached list without bumping state_version (already bumped above).
    settle_auto_cleanup(
        inner,
        None,
        &cleanup,
        !pruned.is_empty() || !prune_uncertain_keys.is_empty(),
    );

    Ok(SettingsApplyOutcome {
        settings: draft.clone(),
        pruned,
        warnings,
        state_version: sv,
    })
}
