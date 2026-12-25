//! Batch 1 `AppService` — the single headless business seam for GraceVault.
//!
//! Everything a shell (B2 GPUI, tray, future worker) needs from the core goes
//! through [`AppService`]: profile discovery/selection, save + undo, note/star,
//! the restore state machine (with restore points), recycle-bin operations,
//! settings validation/preview/apply, and typed DTOs/events.
//!
//! Design rules (see `.scratch/gracevault-completion/issues/b1-service-contract.md`):
//! - All writes are serialized through one `Mutex<Inner>`; reads take the same
//!   lock, so a restore can never interleave with a save/delete.
//! - Time only comes from the injected [`Clock`] (fake clock in tests).
//! - A save identity is strictly `{steam_id, filename}`; paths are always built
//!   as `save_root.join(steam_id).join(filename)` after validation — never from
//!   an on-disk `full_path` supplied by a caller.
//! - The restore commit point is the atomic rename. Failures before the rename
//!   never claim "target unchanged" when it is not true; `ServiceError` carries
//!   `target_written`, `new_restore_point_id` and `demoted_restore_point_ids`.
//!
//! Submodules extend `AppService`:
//! - `snapshots`: `save_current`, `undo_save`, `toggle_star`, `set_note`
//! - `restore`:   `preview_restore`, `restore`, `undo_restore`
//! - `recycle`:   `delete_snapshot`, `undo_delete`, `rescue_snapshot`,
//!                `purge_snapshot`, `cleanup_expired`
//! - `settings`:  `settings`, `validate_settings`, `preview_settings`,
//!                `apply_settings` (+ short aliases `validate`/`preview`/`apply`)
//! - `auto_backup`: `auto_snapshot`, `last_auto_at`, `set_profile_readonly`

mod auto_backup;
mod b5;
mod recycle;
mod restore;
mod settings;
mod snapshots;

pub use b5::{resolve_launch_target_with, ExportOutcome, SaveLocation, SnapshotDetails};
pub use restore::is_restore_target;
pub use auto_backup::AutoSnapshotOutcome;
pub use crate::auto_backup::{AutoAction, AutoBackupKind, AutoStatus};
pub use crate::storage::{is_vanilla_save_filename, profile_launch_key, VaultStorageStats};

use crate::clock::{Clock, SystemClock};
use crate::elden::{self, SaveProfile};
use crate::storage::{AppSettings, SnapshotRecord, StorageError, Vault};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Title stored on snapshots created by `save_current` ("手动保存").
pub const MANUAL_SAVE_TITLE: &str = "手动保存";
/// `ui_state` key holding the last selected profile (`{"steamId","filename"}`).
pub const ACTIVE_PROFILE_UI_KEY: &str = "active_profile";
/// One-time notice shown after a legacy vault migration (meta flag driven).
pub const MIGRATION_NOTICE_TEXT: &str = "检测到旧版存档库数据：已自动迁移到新格式，并在升级前保留了备份。旧版程序不能再打开此保险库；如需回退，请恢复升级前备份。";

const MAX_EVENTS: usize = 512;
const MAX_WARNINGS: usize = 256;
/// Maximum length (Unicode scalars) of a `ui_state` key accepted by the B2
/// additive `ui_state` / `set_ui_state` / `delete_ui_state` methods.
const MAX_UI_STATE_KEY_CHARS: usize = 128;

// ---------------------------------------------------------------------------
// Construction config
// ---------------------------------------------------------------------------

/// Configuration for [`AppService::open`] / [`AppService::open_with_clock`].
#[derive(Clone, Debug)]
pub struct ServiceConfig {
    pub vault_dir: PathBuf,
    pub save_root: PathBuf,
    /// Stable-read retry wait used by `elden::read_save_stable_with`.
    /// Production default: 90 ms. Tests must use 0 (no sleeping).
    pub read_stable_wait_ms: u64,
    /// Global manual-save cooldown in milliseconds (contract: 1500).
    /// Tests drive this with `FakeClock::advance_millis` (or set 0 for other tests).
    pub manual_save_cooldown_ms: u64,
}

impl ServiceConfig {
    /// Production-like configuration: 90 ms stable-read wait, 1500 ms cooldown.
    pub fn new(vault_dir: impl Into<PathBuf>, save_root: impl Into<PathBuf>) -> Self {
        Self {
            vault_dir: vault_dir.into(),
            save_root: save_root.into(),
            read_stable_wait_ms: elden::SAVE_STABLE_WAIT_MS,
            manual_save_cooldown_ms: 1500,
        }
    }

    /// Sandboxed test configuration: stable-read wait is 0 (no sleeping) while
    /// the contract 1500 ms manual-save cooldown is kept (advance a `FakeClock`
    /// in millisecond steps to test it; set the field to 0 for unrelated tests).
    pub fn sandbox(vault_dir: impl Into<PathBuf>, save_root: impl Into<PathBuf>) -> Self {
        Self {
            vault_dir: vault_dir.into(),
            save_root: save_root.into(),
            read_stable_wait_ms: 0,
            manual_save_cooldown_ms: 1500,
        }
    }
}

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

/// Save identity: 17-digit SteamID64 + bare save filename. Never a path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileKey {
    pub steam_id: String,
    pub filename: String,
}

impl ProfileKey {
    pub fn new(steam_id: impl Into<String>, filename: impl Into<String>) -> Self {
        Self {
            steam_id: steam_id.into(),
            filename: filename.into(),
        }
    }
}

/// Current view data for one profile (matches `storage::SnapshotRecord` fields).
#[derive(Clone, Debug)]
pub struct SnapshotData {
    /// Active, non-deleted, non-`pre_restore` snapshots (newest first).
    pub active: Vec<SnapshotRecord>,
    /// The active pinned restore point (0 or 1).
    pub restore_point: Option<SnapshotRecord>,
    /// Everything in the recycle bin (`deleted = 1`), newest-deleted first.
    pub deleted: Vec<SnapshotRecord>,
}

#[derive(Clone, Debug)]
pub struct SaveOutcome {
    pub snapshot: SnapshotRecord,
    /// Whether this save was created as starred ("保存并收藏").
    pub starred: bool,
    pub state_version: u64,
}

/// Confirmation token for `restore` / `undo_restore` (built from a preview).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreConfirm {
    pub target_exists: bool,
    pub state_version: u64,
}

/// Preview of the current save file (comparison data for the confirm page).
#[derive(Clone, Debug)]
pub struct CurrentSavePreview {
    pub char_name: Option<String>,
    pub char_level: Option<u32>,
    pub playtime_secs: Option<u32>,
    pub location_name: Option<String>,
    pub runes: Option<u32>,
    pub death_count: Option<u32>,
    pub modified_at: u64,
}

/// Progress difference (`target - current`) shown on the restore confirmation page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreDelta {
    /// Target character level minus current live save level (negative = rollback).
    pub level_delta: Option<i64>,
    /// Target playtime minus current live save playtime in seconds (negative = rollback).
    pub playtime_delta_secs: Option<i64>,
    /// Target runes minus current live save runes.
    pub runes_delta: Option<i64>,
    /// Target death count minus current live save death count.
    pub death_delta: Option<i64>,
    /// True when both sides have a non-empty parsed location and they differ.
    pub location_changed: bool,
    /// True when restoring rolls back character level (`level_delta < 0`) or
    /// playtime (`playtime_delta_secs < 0`).
    pub is_regression: bool,
}

impl RestoreDelta {
    /// Compute the pure `target - current` delta from parsed summary fields.
    pub fn compute(
        target_level: Option<u32>,
        target_playtime_secs: Option<u32>,
        target_runes: Option<u32>,
        target_deaths: Option<u32>,
        target_location: Option<&str>,
        current: &CurrentSavePreview,
    ) -> Self {
        let diff_u32 = |t: Option<u32>, c: Option<u32>| -> Option<i64> {
            match (t, c) {
                (Some(tv), Some(cv)) => Some(i64::from(tv) - i64::from(cv)),
                _ => None,
            }
        };
        let level_delta = diff_u32(target_level, current.char_level);
        let playtime_delta_secs = diff_u32(target_playtime_secs, current.playtime_secs);
        let runes_delta = diff_u32(target_runes, current.runes);
        let death_delta = diff_u32(target_deaths, current.death_count);
        let location_changed = match (target_location, current.location_name.as_deref()) {
            (Some(t), Some(c)) => !t.is_empty() && !c.is_empty() && t != c,
            _ => false,
        };
        let is_regression = matches!(level_delta, Some(d) if d < 0)
            || matches!(playtime_delta_secs, Some(d) if d < 0);
        Self {
            level_delta,
            playtime_delta_secs,
            runes_delta,
            death_delta,
            location_changed,
            is_regression,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RestorePreview {
    pub target: SnapshotRecord,
    pub target_exists: bool,
    pub target_is_restore_point: bool,
    /// True when the target file is missing: the action is a "重建存档".
    pub is_rebuild: bool,
    pub existing_restore_point: Option<SnapshotRecord>,
    pub current: Option<CurrentSavePreview>,
    /// Why the current save could not be read/parsed for comparison. Only for
    /// display: a restore attempt re-reads and aborts if the current save is
    /// still unreadable/empty (before creating any restore point).
    pub current_error: Option<String>,
    /// Structured progress difference (`target - current`), or `None` when
    /// rebuilding a missing save or when the live save could not be read.
    pub delta: Option<RestoreDelta>,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct RestoreOutcome {
    /// Target record as pre-validated (before any demotion).
    pub target: SnapshotRecord,
    pub target_was_missing: bool,
    pub target_was_restore_point: bool,
    pub rebuilt: bool,
    /// New restore point holding the pre-restore current save; `None` on rebuild.
    pub new_restore_point: Option<SnapshotRecord>,
    /// Old active restore point ids demoted into the recycle bin by this restore.
    pub demoted_restore_point_ids: Vec<i64>,
    /// Active restore point after success (for rebuild: the existing one, if any).
    pub active_restore_point_id: Option<i64>,
    /// Non-fatal post-commit warnings (e.g. read-only attribute not restored).
    pub warnings: Vec<String>,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct DeleteOutcome {
    pub snapshot: SnapshotRecord,
    pub was_restore_point: bool,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct UndoDeleteOutcome {
    pub snapshot: SnapshotRecord,
    /// True when a deleted restore point was restored as a manual snapshot
    /// because a newer active restore point already occupied the slot.
    pub converted_from_restore_point: bool,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct RescueOutcome {
    pub snapshot: SnapshotRecord,
    /// True when an old (deleted) restore point was converted to a manual snapshot.
    pub converted_from_restore_point: bool,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct PurgeOutcome {
    pub purged_id: i64,
    pub blobs_removed: usize,
    pub bytes_freed: u64,
    pub warnings: Vec<String>,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct SettingsPreview {
    /// `(profile, number of unstarred auto/launch/exit snapshots that would be
    /// hard-deleted)` — only profiles with a count > 0 are listed.
    pub prune_counts: Vec<(ProfileKey, usize)>,
    pub total_prune: usize,
    /// Validation errors plus profile-scan errors.
    pub errors: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct PruneSummary {
    pub key: ProfileKey,
    pub removed: usize,
}

#[derive(Clone, Debug)]
pub struct SettingsApplyOutcome {
    pub settings: AppSettings,
    pub pruned: Vec<PruneSummary>,
    pub warnings: Vec<String>,
    pub state_version: u64,
}

#[derive(Clone, Debug)]
pub struct UndoOutcome {
    /// The record that was hard-deleted by `undo_save` (pre-delete state), or
    /// `None` when nothing was deleted.
    pub snapshot: Option<SnapshotRecord>,
    pub state_version: u64,
}

// ---------------------------------------------------------------------------
// Errors / events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    InvalidInput,
    NotFound,
    Conflict,
    IdentityMismatch,
    SnapshotCorrupt,
    BlobMissing,
    CurrentUnreadable,
    RestorePointFailed,
    WriteBeforeCommit,
    RateLimited,
    NeedsReconfirm,
    UndoStale,
    UndoInvalid,
    PruneConfirmationRequired,
    SettingsInvalid,
    /// The vault index was written by a newer GraceVault build
    /// (`user_version > SCHEMA_VERSION`). Additive to the B1 contract's list:
    /// a dedicated kind so the shell can say "此 vault 由更新版本创建，请升级
    /// 应用" instead of a generic storage failure. Never opened, migrated,
    /// downgraded or recovered.
    UnsupportedSchema,
    /// Storage reported a commit whose acknowledgement was lost AND whose
    /// "did it land?" probe also failed (`StorageError::Io` message contains
    /// "提交结果不确定（可能已落盘…）"). The write MAY have landed; the service
    /// therefore never asserts "未改动/未创建/仍置顶" for it. The shell should
    /// refresh / reopen to confirm the actual state before retrying.
    /// Additive to the B1 contract's list.
    OutcomeUncertain,
    Storage,
    Io,
}

/// Typed service error. Messages are human-readable Chinese.
///
/// For restore failures `target_written` is always `Some(false)` when the
/// atomic rename did not commit (`None` would mean "not applicable"). When the
/// new restore point was already committed before a rename failure,
/// `new_restore_point_id` is `Some(id)` and `demoted_restore_point_ids` lists the
/// old restore points that were moved to the recycle bin — the error text says
/// so as well.
#[derive(Debug, Clone)]
pub struct ServiceError {
    pub kind: ErrorKind,
    pub message: String,
    pub target_written: Option<bool>,
    pub new_restore_point_id: Option<i64>,
    pub demoted_restore_point_ids: Vec<i64>,
    pub warnings: Vec<String>,
}

impl ServiceError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            target_written: None,
            new_restore_point_id: None,
            demoted_restore_point_ids: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceEvent {
    SnapshotsChanged {
        profile: ProfileKey,
    },
    ProfilesChanged,
    SettingsChanged,
    /// `tone`: `"info"` | `"success"` | `"error"`.
    Notice {
        title: String,
        message: String,
        tone: String,
    },
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SaveToken {
    key: ProfileKey,
    id: i64,
    title: String,
    starred: bool,
    /// Set when the snapshot changed after the save (delete/rescue/undo-delete/
    /// purge/star/note). A token that was invalidated never becomes valid again,
    /// even if the field is later reverted (e.g. star toggled back, note cleared).
    /// Kept on the token so `undo_save` can explain why the undo is stale.
    invalid_reason: Option<String>,
}

struct Inner {
    config: ServiceConfig,
    vault: Vault,
    clock: Arc<dyn Clock>,
    state_version: u64,
    events: Vec<ServiceEvent>,
    warnings: Vec<String>,
    profiles: Vec<SaveProfile>,
    active: Option<ProfileKey>,
    last_save: Option<SaveToken>,
    last_manual_save_ms: Option<i64>,
    migration_notice: Option<String>,
}

impl Inner {
    fn emit(&mut self, event: ServiceEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
        }
        self.events.push(event);
    }

    fn push_warning(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        eprintln!("[er-save-service] {msg}");
        if self.warnings.len() >= MAX_WARNINGS {
            self.warnings.remove(0);
        }
        self.warnings.push(msg);
    }

    /// Bump `state_version` after a successful change and return the new value.
    fn bump(&mut self) -> u64 {
        self.state_version = self.state_version.saturating_add(1);
        self.state_version
    }

    fn emit_snapshots_changed(&mut self, key: &ProfileKey) {
        self.emit(ServiceEvent::SnapshotsChanged {
            profile: key.clone(),
        });
    }

    /// Invalidate the undo-save token when the snapshot it points at changes
    /// state (delete / undo-delete / rescue / purge / star / note). The token is
    /// kept with the first reason so `undo_save` reports `UndoInvalid` with a
    /// specific message; it can never be resurrected by reverting a field or by
    /// a delete -> rescue round-trip (redteam P2-2).
    fn invalidate_save_token(&mut self, id: i64, reason: &str) {
        if let Some(token) = self.last_save.as_mut() {
            if token.id == id && token.invalid_reason.is_none() {
                token.invalid_reason = Some(reason.to_string());
            }
        }
    }
}

/// The one business entry point. Cheap to clone (`Arc<Mutex<Inner>>`); `Clone`,
/// `Send` and `Sync` are guaranteed by construction.
#[derive(Clone)]
pub struct AppService {
    vault_dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
}

impl fmt::Debug for AppService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppService").finish_non_exhaustive()
    }
}

fn lock_inner(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Validate a `ui_state` key for the B2 additive methods: non-empty
/// (whitespace-only rejected), at most [`MAX_UI_STATE_KEY_CHARS`] Unicode
/// scalars, and no control characters. Keys are used verbatim (never trimmed)
/// so read/write/delete always address the same row.
fn validate_ui_state_key(key: &str) -> Result<(), ServiceError> {
    if key.trim().is_empty() {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            "界面状态 key 不能为空".to_string(),
        ));
    }
    if key.chars().count() > MAX_UI_STATE_KEY_CHARS {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            format!("界面状态 key 过长（最多 {MAX_UI_STATE_KEY_CHARS} 个字符）"),
        ));
    }
    if key.chars().any(|c| c.is_control()) {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            "界面状态 key 不能包含控制字符".to_string(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Construction / lifecycle
// ---------------------------------------------------------------------------

impl AppService {
    /// Open (or create) the vault with the real system clock.
    pub fn open(config: ServiceConfig) -> Result<Self, ServiceError> {
        Self::open_with_clock(config, Arc::new(SystemClock))
    }

    /// Open (or create) the vault with an injected [`Clock`]. Uses
    /// `Vault::open_recovering_with_clock` so a truly corrupt index can fall
    /// back to its rolling backups; the recovery warning is exposed through
    /// [`AppService::take_warnings`].
    pub fn open_with_clock(
        config: ServiceConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ServiceError> {
        let (vault, open_warning) =
            Vault::open_recovering_with_clock(&config.vault_dir, clock.clone())
                .map_err(map_open_error)?;

        let mut warnings = Vec::new();
        if let Some(w) = open_warning {
            warnings.push(w);
        }
        warnings.extend(vault.take_warnings());

        let migration_notice = match vault.pending_migration_notice() {
            Ok(true) => Some(MIGRATION_NOTICE_TEXT.to_string()),
            Ok(false) => None,
            Err(e) => {
                warnings.push(format!("读取迁移提示标记失败：{e}"));
                None
            }
        };

        let vault_dir = config.vault_dir.clone();
        let mut inner = Inner {
            config,
            vault,
            clock,
            state_version: 0,
            events: Vec::new(),
            warnings: Vec::new(),
            profiles: Vec::new(),
            active: None,
            last_save: None,
            last_manual_save_ms: None,
            migration_notice,
        };
        inner.warnings = warnings;

        // Restore the last selected profile from ui_state; fall back to the
        // first usable profile when it is gone (with a Notice).
        let stored: Option<ProfileKey> = match inner.vault.get_ui_state(ACTIVE_PROFILE_UI_KEY) {
            Ok(Some(raw)) => match serde_json::from_str::<ProfileKey>(&raw) {
                Ok(key) => Some(key),
                Err(e) => {
                    inner
                        .push_warning(format!("上次选择的档案记录无法解析，已回退到可用档案：{e}"));
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                inner.push_warning(format!("读取上次选择的档案失败，已回退到可用档案：{e}"));
                None
            }
        };
        inner.active = stored;
        // Initial selection: never announced as a "change" (the shell reads
        // `profiles()`/`active_profile()` after open); a fallback still emits a
        // Notice so the user is told the previous choice is gone.
        let _ = recompute_profiles_locked(&mut inner, false);

        // Spec "30 天边界" startup trigger: purge expired recycle-bin rows once
        // the vault and clock are ready, without any UI call. Best-effort: a
        // failure is only a warning and never fails `open`.
        let cleanup = auto_cleanup_expired(&mut inner);
        if cleanup.purged > 0 {
            inner.push_warning(format!(
                "启动清理：已自动清理 {} 项超过 30 天的已删除快照",
                cleanup.purged
            ));
            for k in &cleanup.affected_profiles {
                inner.emit_snapshots_changed(k);
            }
            inner.emit(ServiceEvent::Notice {
                title: "已自动清理过期回收站快照".to_string(),
                message: format!(
                    "已自动清理 {} 项超过 30 天的已删除快照（未影响活跃快照与还原点）。",
                    cleanup.purged
                ),
                tone: "info".to_string(),
            });
            // Vault-only identities that only had expired rows now disappear.
            let _ = refresh_profiles_locked(&mut inner);
        } else if cleanup.uncertain {
            // The sweep may have purged rows despite returning an error: tell
            // the shell to re-read (SnapshotsChanged + error Notice) and refresh
            // the profile list, without pretending the cleanup succeeded.
            for k in &cleanup.affected_profiles {
                inner.emit_snapshots_changed(k);
            }
            inner.emit(ServiceEvent::Notice {
                title: "过期回收站清理结果不确定".to_string(),
                message: "启动时自动清理过期回收站快照的提交结果不确定（可能已清理部分到期项，也可能未生效）；已重新扫描档案列表，请刷新或重新打开后核对回收站。".to_string(),
                tone: "error".to_string(),
            });
            let _ = refresh_profiles_locked(&mut inner);
        }

        Ok(Self {
            vault_dir,
            inner: Arc::new(Mutex::new(inner)),
        })
    }

    /// Monotonic version of committed state. Bumped on every successful change
    /// (including selecting another profile, which invalidates pending restore
    /// confirmations); background profile refreshes never bump it.
    pub fn state_version(&self) -> u64 {
        lock_inner(&self.inner).state_version
    }

    /// Drain queued events (`SnapshotsChanged`, `ProfilesChanged`,
    /// `SettingsChanged`, `Notice`). Poll from the shell; safe with `&self`.
    pub fn drain_events(&self) -> Vec<ServiceEvent> {
        std::mem::take(&mut lock_inner(&self.inner).events)
    }

    /// Drain warnings: startup / `open_recovering` warnings, service warnings
    /// and any pending storage warnings (backup rewrite, GC, parse failures…).
    pub fn take_warnings(&self) -> Vec<String> {
        let mut inner = lock_inner(&self.inner);
        let mut out = std::mem::take(&mut inner.warnings);
        out.extend(inner.vault.take_warnings());
        out
    }

    /// One-time notice shown after a legacy vault migration, if pending.
    pub fn migration_notice(&self) -> Option<String> {
        lock_inner(&self.inner).migration_notice.clone()
    }

    /// Acknowledge the migration notice (persisted; it will not be shown again).
    pub fn acknowledge_migration_notice(&self) -> Result<(), ServiceError> {
        let mut inner = lock_inner(&self.inner);
        inner
            .vault
            .acknowledge_migration_notice()
            .map_err(|e| map_storage(e, "确认迁移提示失败，提示仍会保留"))?;
        inner.migration_notice = None;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // B2 additive: UI state + thumbnail bytes (read-only / UI-only helpers)
    // -----------------------------------------------------------------------

    /// Read a UI-state value (`theme`, window layout, one-time hints, …) from
    /// the vault's `ui_state` table. B2 additive: read-only — never bumps
    /// `state_version` and emits no events. Unknown keys return `Ok(None)`.
    ///
    /// The reserved key `active_profile` is readable here (it holds the JSON
    /// written by [`AppService::select_profile`]) but is managed only by the
    /// profile-selection API.
    pub fn ui_state(&self, key: &str) -> Result<Option<String>, ServiceError> {
        validate_ui_state_key(key)?;
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .get_ui_state(key)
            .map_err(|e| map_storage(e, "读取界面状态失败"))
    }

    /// Persist a UI-state value. Storage refreshes the rolling index backup
    /// (`.bak`) so UI state survives backup recovery.
    ///
    /// B2 additive: deliberately does **not** bump `state_version` and emits
    /// **no** `SnapshotsChanged` / `ProfilesChanged` / `SettingsChanged` — UI-only
    /// state must not invalidate pending restore confirmations or trigger
    /// snapshot reloads. On storage failure returns `Err` (nothing emitted).
    /// The reserved `active_profile` key is managed by
    /// [`AppService::select_profile`] and rejected with `Conflict`.
    pub fn set_ui_state(&self, key: &str, value: &str) -> Result<(), ServiceError> {
        validate_ui_state_key(key)?;
        if key == ACTIVE_PROFILE_UI_KEY {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                "界面状态 key “active_profile” 由档案选择管理，请使用 select_profile 切换档案".to_string(),
            ));
        }
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .set_ui_state(key, value)
            .map_err(|e| map_storage(e, "保存界面状态失败"))
    }

    /// Delete a UI-state value (idempotent: deleting an unknown key is
    /// `Ok(())`). Storage refreshes the rolling index backup (`.bak`).
    ///
    /// B2 additive: no `state_version` bump and no events. The reserved
    /// `active_profile` key is managed by [`AppService::select_profile`] and
    /// rejected with `Conflict`.
    pub fn delete_ui_state(&self, key: &str) -> Result<(), ServiceError> {
        validate_ui_state_key(key)?;
        if key == ACTIVE_PROFILE_UI_KEY {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                "界面状态 key “active_profile” 由档案选择管理，请使用 select_profile 切换档案".to_string(),
            ));
        }
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .delete_ui_state(key)
            .map_err(|e| map_storage(e, "删除界面状态失败"))
    }

    /// Read the JPEG thumbnail bytes of a snapshot so the GPUI shell can build
    /// an `Image` without touching vault paths. B2 additive: read-only, never
    /// bumps `state_version` and emits no events.
    ///
    /// A snapshot without a thumbnail (manual saves / restore points, or a
    /// thumbnail write that failed) and an unknown snapshot id both return
    /// `Ok(None)`; only real storage/I/O errors are `Err`. Deleted rows in the
    /// recycle bin keep their thumbnail until permanently purged.
    pub fn thumbnail_bytes(&self, snapshot_id: i64) -> Result<Option<Vec<u8>>, ServiceError> {
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .get_thumbnail_bytes(snapshot_id)
            .map_err(|e| map_storage(e, "读取缩略图失败"))
    }

    /// Read-only storage usage statistics for the entire vault.
    ///
    /// Strictly read-only: never modifies SQLite, never bumps `state_version`,
    /// and emits no events.
    pub fn storage_stats(&self) -> Result<VaultStorageStats, ServiceError> {
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .storage_stats()
            .map_err(|e| map_storage(e, "读取保险库存储统计失败"))
    }

    /// Release unused SQLite page cache memory back to the OS.
    pub fn shrink_memory(&self) {
        lock_inner(&self.inner).vault.shrink_memory();
    }

    /// Root directory of the vault (`index.db`, `blobs/`, `thumbs/`).
    ///
    /// Strictly read-only and lock-free: never touches `Mutex<Inner>` or
    /// SQLite, never bumps `state_version`, and emits no events.
    pub fn vault_dir(&self) -> PathBuf {
        self.vault_dir.clone()
    }
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

impl AppService {
    /// Cached, sorted profile list (on-disk newest first, then vault-only by
    /// filename). Call [`AppService::refresh_profiles`] to re-scan the save root.
    pub fn profiles(&self) -> Vec<SaveProfile> {
        lock_inner(&self.inner).profiles.clone()
    }

    /// Currently selected profile, if any.
    pub fn active_profile(&self) -> Option<SaveProfile> {
        let inner = lock_inner(&self.inner);
        let active = inner.active.as_ref()?;
        let mut p = find_profile(&inner.profiles, active)?.clone();
        p.is_active = true;
        Some(p)
    }

    /// Re-scan the save root and the vault, merging on-disk profiles with
    /// vault-only identities (including ones that only have deleted rows or
    /// restore points). Never steals the current selection; if it disappeared,
    /// falls back to the first usable profile and emits a `Notice`.
    pub fn refresh_profiles(&self) -> Vec<SaveProfile> {
        let mut inner = lock_inner(&self.inner);
        refresh_profiles_locked(&mut inner)
    }

    /// Select a profile (must exist in [`AppService::profiles`]). Persists the
    /// choice to `ui_state("active_profile")` and bumps `state_version` so any
    /// open restore confirmation becomes stale.
    pub fn select_profile(&self, key: &ProfileKey) -> Result<SaveProfile, ServiceError> {
        validate_profile_key(key)?;
        let mut inner = lock_inner(&self.inner);
        let canonical = match find_profile(&inner.profiles, key) {
            Some(p) => ProfileKey::new(p.steam_id.clone(), p.filename.clone()),
            None => {
                return Err(ServiceError::new(
                    ErrorKind::NotFound,
                    format!(
                        "档案 {} 不存在或尚未被发现，请先刷新档案列表",
                        key_label(key)
                    ),
                ))
            }
        };
        if inner
            .active
            .as_ref()
            .map(|a| same_profile_key(a, &canonical))
            .unwrap_or(false)
        {
            // Already active: no state change.
            if let Some(mut p) = find_profile(&inner.profiles, &canonical).cloned() {
                p.is_active = true;
                return Ok(p);
            }
        }
        inner.active = Some(canonical.clone());
        apply_active_flags_in_place(&mut inner.profiles, Some(&canonical));
        if let Err(msg) = persist_active(&mut inner, &canonical) {
            inner.push_warning(msg);
        }
        inner.bump();
        inner.emit(ServiceEvent::ProfilesChanged);
        let mut p = find_profile(&inner.profiles, &canonical)
            .cloned()
            .ok_or_else(|| {
                ServiceError::new(ErrorKind::NotFound, "档案在切换后消失，请刷新档案列表")
            })?;
        p.is_active = true;
        Ok(p)
    }

    /// View data for one profile. The profile must be known (on disk or in the
    /// vault); an unknown profile returns `NotFound`.
    pub fn snapshot_data(&self, key: &ProfileKey) -> Result<SnapshotData, ServiceError> {
        validate_profile_key(key)?;
        let inner = lock_inner(&self.inner);
        let canonical = match find_profile(&inner.profiles, key) {
            Some(p) => ProfileKey::new(p.steam_id.clone(), p.filename.clone()),
            None => {
                return Err(ServiceError::new(
                    ErrorKind::NotFound,
                    format!("档案 {} 不存在；请先刷新档案列表", key_label(key)),
                ))
            }
        };
        let active = inner
            .vault
            .list_snapshots(&canonical.steam_id, &canonical.filename)
            .map_err(|e| map_storage(e, "读取快照列表失败"))?;
        let restore_point = inner
            .vault
            .active_restore_point(&canonical.steam_id, &canonical.filename)
            .map_err(|e| map_storage(e, "读取还原点失败"))?;
        let deleted = inner
            .vault
            .list_deleted_snapshots(&canonical.steam_id, &canonical.filename)
            .map_err(|e| map_storage(e, "读取回收站列表失败"))?;
        Ok(SnapshotData {
            active,
            restore_point,
            deleted,
        })
    }

    /// Fetch one snapshot record by id (active, restore point or deleted).
    pub fn get_snapshot(&self, id: i64) -> Result<SnapshotRecord, ServiceError> {
        let inner = lock_inner(&self.inner);
        inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("读取快照 #{id} 失败")))
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Validate a profile key: the storage-layer `elden::valid_save_identity` plus
/// extra Windows hardening (reserved device names, trailing dot/space, control
/// or wildcard characters) that the storage helper does not cover.
fn validate_profile_key(key: &ProfileKey) -> Result<(), ServiceError> {
    if is_valid_save_identity(&key.steam_id, &key.filename) {
        return Ok(());
    }
    Err(ServiceError::new(
        ErrorKind::InvalidInput,
        format!(
            "档案标识无效：{}/{}（需要 17 位数字 SteamID 与不含路径分隔符/保留名/尾随点或空格的合法存档文件名）",
            key.steam_id, key.filename
        ),
    ))
}

/// Service-side save-identity validation. Strictly stronger than
/// `elden::valid_save_identity` (which is still called first): rejects Windows
/// reserved device names (`CON`, `NUL`, `COM1`… even with an extension),
/// trailing dots/spaces and control/wildcard characters.
fn is_valid_save_identity(steam_id: &str, filename: &str) -> bool {
    if !elden::valid_save_identity(steam_id, filename) {
        return false;
    }
    if filename.ends_with('.') || filename.ends_with(' ') {
        return false;
    }
    if filename
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = filename
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    !RESERVED.contains(&stem.as_str())
}

fn key_label(key: &ProfileKey) -> String {
    format!("{}/{}", key.steam_id, key.filename)
}

fn same_profile_key(a: &ProfileKey, b: &ProfileKey) -> bool {
    a.steam_id == b.steam_id && a.filename.eq_ignore_ascii_case(&b.filename)
}

fn same_opt_key(a: Option<&ProfileKey>, b: Option<&ProfileKey>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_profile_key(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Find a profile in the cached list by case-insensitive filename identity.
fn find_profile<'a>(list: &'a [SaveProfile], key: &ProfileKey) -> Option<&'a SaveProfile> {
    list.iter()
        .find(|p| p.steam_id == key.steam_id && p.filename.eq_ignore_ascii_case(&key.filename))
}

/// Use the profile's own spelling when the key matches a known profile.
fn canonical_profile_key(inner: &Inner, key: &ProfileKey) -> ProfileKey {
    find_profile(&inner.profiles, key)
        .map(|p| ProfileKey::new(p.steam_id.clone(), p.filename.clone()))
        .unwrap_or_else(|| key.clone())
}

/// Target path is always rebuilt from the injected save root + validated
/// identity; the `full_path` reported by discovery is never trusted for I/O.
fn target_path_for(inner: &Inner, key: &ProfileKey) -> PathBuf {
    inner
        .config
        .save_root
        .join(&key.steam_id)
        .join(&key.filename)
}

fn apply_active_flags_in_place(list: &mut [SaveProfile], active: Option<&ProfileKey>) {
    for p in list.iter_mut() {
        p.is_active = match active {
            Some(a) => a.steam_id == p.steam_id && p.filename.eq_ignore_ascii_case(&a.filename),
            None => false,
        };
    }
}

fn profile_label(key: &ProfileKey) -> String {
    format!(
        "{}（{}）",
        elden::save_display_name(&key.filename),
        key.filename
    )
}

fn display_label(p: &SaveProfile) -> String {
    format!("{}（{}）", p.display_name, p.filename)
}

fn profiles_equal_ignoring_active(a: &SaveProfile, b: &SaveProfile) -> bool {
    a.steam_id == b.steam_id
        && a.filename == b.filename
        && a.display_name == b.display_name
        && a.modified_at == b.modified_at
        && a.is_readonly == b.is_readonly
        && a.on_disk == b.on_disk
}

fn profile_lists_same(a: &[SaveProfile], b: &[SaveProfile]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| profiles_equal_ignoring_active(x, y))
}

/// Persist the active profile key as `ui_state("active_profile")` JSON
/// `{"steamId","filename"}`. Returns an error message for warnings on failure.
fn persist_active(inner: &mut Inner, key: &ProfileKey) -> Result<(), String> {
    let json = serde_json::to_string(key).map_err(|e| format!("序列化当前档案失败：{e}"))?;
    inner
        .vault
        .set_ui_state(ACTIVE_PROFILE_UI_KEY, &json)
        .map_err(|e| format!("保存当前档案选择失败（本次选择仍生效，但重启后可能回退）：{e}"))
}

/// Verify that the save root — and every SteamID folder directly under it — can
/// actually be listed. `elden::discover_profiles_in` swallows `read_dir` errors
/// and returns whatever it could read; a transiently unreadable root/folder
/// would then look like "all on-disk profiles disappeared", making
/// `refresh_profiles` fall back and persist a new active profile (redteam
/// P2-7). Checking first turns that into a scan failure: keep the cached list
/// and the current selection, and report a warning.
fn ensure_save_root_readable(root: &std::path::Path) -> std::io::Result<()> {
    // A missing save root (fresh install / game never started / root renamed
    // away) is a legitimately EMPTY on-disk set, not a scan failure: vault-only
    // identities must still be listed via `list_known_profiles()` (US-05), and
    // a fresh install must open cleanly with no warning (US-01). Only a root
    // that exists but cannot be listed — or a SteamID entry that exists but is
    // not a readable directory — is a transient scan failure (keep cache+warn).
    match fs::metadata(root) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("存档根路径不是目录：{}", root.display()),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    let entries = fs::read_dir(root)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.len() == 17 && name.chars().all(|c| c.is_ascii_digit()) {
            // A SteamID entry must be a readable directory. A regular file with
            // a SteamID name, or an unreadable folder, makes discovery
            // incomplete -> scan failure (keep cache, warn). A folder that
            // vanished between listing and probing is a harmless race.
            match fs::metadata(entry.path()) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!(
                            "存档目录下的 SteamID 条目不是目录：{}",
                            entry.path().display()
                        ),
                    ))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
            match fs::read_dir(entry.path()) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// Discover on-disk profiles and merge with every identity known to the vault
/// (including identities that only have deleted rows / restore points).
/// Ordering: on-disk first, then `modified_at DESC`, then filename, then steam id.
///
/// Returns `Err` (instead of a silently partial list) when the save root or a
/// SteamID folder cannot be read, so callers keep their previous cache/selection.
fn compute_profiles(inner: &Inner) -> Result<Vec<SaveProfile>, StorageError> {
    ensure_save_root_readable(&inner.config.save_root).map_err(|e| {
        StorageError::Io(std::io::Error::new(
            e.kind(),
            format!(
                "无法完整读取存档目录 {}：{e}",
                inner.config.save_root.display()
            ),
        ))
    })?;
    let on_disk = elden::discover_profiles_in(&inner.config.save_root);
    let known = inner.vault.list_known_profiles()?;
    let mut merged: Vec<SaveProfile> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for mut p in on_disk {
        p.is_active = false;
        let k = (p.steam_id.clone(), p.filename.to_ascii_lowercase());
        if seen.insert(k) {
            merged.push(p);
        }
    }
    for k in known {
        let dedupe = (k.steam_id.clone(), k.filename.to_ascii_lowercase());
        if seen.contains(&dedupe) {
            continue;
        }
        if let Some(mut p) =
            elden::historical_profile_in(&inner.config.save_root, &k.steam_id, &k.filename)
        {
            p.is_active = false;
            seen.insert(dedupe);
            merged.push(p);
        }
    }
    merged.sort_by(|a, b| {
        b.on_disk
            .cmp(&a.on_disk)
            .then_with(|| b.modified_at.cmp(&a.modified_at))
            .then_with(|| {
                a.filename
                    .to_ascii_lowercase()
                    .cmp(&b.filename.to_ascii_lowercase())
            })
            .then_with(|| a.filename.cmp(&b.filename))
            .then_with(|| a.steam_id.cmp(&b.steam_id))
    });
    Ok(merged)
}

/// Recompute profiles in place, preserving the active selection whenever it is
/// still available (never stealing it). Emits `ProfilesChanged` when the list or
/// the active selection actually changed (unless `emit_list_event` is false, as
/// during the initial open), and a `Notice` when a stored active profile had to
/// fall back. Does not bump `state_version`.
fn recompute_profiles_locked(inner: &mut Inner, emit_list_event: bool) -> Vec<SaveProfile> {
    let prev_active = inner.active.clone();
    let prev_list = inner.profiles.clone();
    let mut new_list = match compute_profiles(inner) {
        Ok(l) => l,
        Err(e) => {
            inner.push_warning(format!("刷新档案列表失败：{e}"));
            apply_active_flags_in_place(&mut inner.profiles, inner.active.as_ref());
            return inner.profiles.clone();
        }
    };

    let mut active_key = prev_active
        .as_ref()
        .and_then(|k| find_profile(&new_list, k))
        .map(|p| ProfileKey::new(p.steam_id.clone(), p.filename.clone()));
    let mut fallback_notice: Option<String> = None;
    if active_key.is_none() {
        if let Some(first) = new_list.first() {
            if let Some(prev) = &prev_active {
                fallback_notice = Some(format!(
                    "上次选择的档案「{}」已不可用，已切换到「{}」。",
                    profile_label(prev),
                    display_label(first)
                ));
            }
            active_key = Some(ProfileKey::new(
                first.steam_id.clone(),
                first.filename.clone(),
            ));
        } else if let Some(prev) = &prev_active {
            fallback_notice = Some(format!(
                "上次选择的档案「{}」已不可用，当前没有可用档案。",
                profile_label(prev)
            ));
        }
    }

    let active_changed = !same_opt_key(prev_active.as_ref(), active_key.as_ref());
    let list_changed = !profile_lists_same(&prev_list, &new_list);

    apply_active_flags_in_place(&mut new_list, active_key.as_ref());
    inner.profiles = new_list.clone();
    inner.active = active_key.clone();

    if active_changed {
        if let Some(a) = &active_key {
            if let Err(msg) = persist_active(inner, a) {
                inner.push_warning(msg);
            }
        }
    }
    if emit_list_event && (list_changed || active_changed) {
        inner.emit(ServiceEvent::ProfilesChanged);
    }
    if let Some(msg) = fallback_notice {
        inner.emit(ServiceEvent::Notice {
            title: "已切换档案".to_string(),
            message: msg,
            tone: "info".to_string(),
        });
    }
    new_list
}

/// Recompute profiles after an explicit refresh or a data change that may have
/// added/removed vault-only identities (emits `ProfilesChanged` on change).
fn refresh_profiles_locked(inner: &mut Inner) -> Vec<SaveProfile> {
    recompute_profiles_locked(inner, true)
}

// ---------------------------------------------------------------------------
// Storage error mapping
// ---------------------------------------------------------------------------

/// Marker storage puts at the start of its commit-uncertain `Io` message
/// ("提交结果不确定（可能已落盘，请重新打开或刷新后确认…）").
const COMMIT_UNCERTAIN_MARKER: &str = "提交结果不确定";

fn is_commit_uncertain_io(e: &std::io::Error) -> bool {
    e.to_string().contains(COMMIT_UNCERTAIN_MARKER)
}

/// True when `e` is storage's "commit outcome uncertain" error: the commit
/// acknowledgement was lost AND the landed-probe failed, so the write MAY have
/// landed. Service must not assert "未改动/未创建/仍置顶" for these; it asks the
/// shell to refresh / reopen and confirm instead.
fn is_commit_uncertain(e: &StorageError) -> bool {
    matches!(e, StorageError::Io(io) if is_commit_uncertain_io(io))
}

/// Storage's raw commit-uncertain text ends with "…不会当作未改动处理". Inside a
/// service message that already states "结果不确定", drop that double-negative
/// clause so the service never emits "未改动/未创建/仍置顶" wording for an outcome
/// that may have landed. Display-only; the storage error itself is unchanged.
fn uncertain_cause(e: &StorageError) -> String {
    e.to_string().replace(
        "；已保守保留相关文件，不会当作未改动处理",
        "；已保守保留相关文件",
    )
}

/// Map a storage error to a typed [`ServiceError`] with a Chinese context prefix.
/// Commit-uncertain `Io` errors get their own kind so the shell can prompt
/// "请刷新/重开确认" instead of treating them as an ordinary I/O failure.
fn map_storage(e: StorageError, context: &str) -> ServiceError {
    let uncertain = is_commit_uncertain(&e);
    let kind = match &e {
        StorageError::NotFound(_) => ErrorKind::NotFound,
        StorageError::Conflict(_) => ErrorKind::Conflict,
        StorageError::InvalidInput(_) => ErrorKind::InvalidInput,
        StorageError::BlobMissing { .. } => ErrorKind::BlobMissing,
        StorageError::IntegrityMismatch { .. }
        | StorageError::Zstd(_)
        | StorageError::FilenameMismatch { .. } => ErrorKind::SnapshotCorrupt,
        StorageError::AtomicWriteFailed { .. } => ErrorKind::WriteBeforeCommit,
        StorageError::UnsupportedSchema { .. } => ErrorKind::UnsupportedSchema,
        StorageError::Io(io) => {
            if is_commit_uncertain_io(io) {
                ErrorKind::OutcomeUncertain
            } else {
                ErrorKind::Io
            }
        }
        StorageError::Json(_) | StorageError::Sql(_) | StorageError::CorruptIndex(_) => {
            ErrorKind::Storage
        }
    };
    let message = if uncertain {
        format!("{context}：{}", uncertain_cause(&e))
    } else {
        format!("{context}：{e}")
    };
    ServiceError::new(kind, message)
}

/// Map an error from opening the vault. `UnsupportedSchema` is passed through
/// as its own kind (never downgraded to `Storage`/`Io`, never treated as
/// corruption): the shell can tell the user to upgrade the app. The message
/// keeps the storage facts (`found` / `supported` / "未修改任何数据") and adds
/// the user-facing next step.
fn map_open_error(e: StorageError) -> ServiceError {
    match e {
        StorageError::UnsupportedSchema { found, supported } => ServiceError::new(
            ErrorKind::UnsupportedSchema,
            format!(
                "此保险库由更新版本的 ER-Save 创建（索引版本 {found}，本程序最高支持 {supported}），已拒绝打开，未修改任何数据；请升级应用后再打开。"
            ),
        ),
        other => map_storage(other, "打开保险库失败"),
    }
}

/// For restore-family errors: if no explicit `target_written` was recorded, the
/// rename has not committed, so report `Some(false)` rather than `None`.
fn restore_error_default_not_written(mut e: ServiceError) -> ServiceError {
    if e.target_written.is_none() {
        e.target_written = Some(false);
    }
    e
}

// ---------------------------------------------------------------------------
// Automatic 30-day expiry sweep (startup + after write operations)
// ---------------------------------------------------------------------------

/// Outcome of one best-effort automatic expiry sweep.
#[derive(Default)]
struct CleanupReport {
    /// Number of rows physically purged by this sweep.
    purged: usize,
    /// True when the sweep's commit outcome is uncertain: the write may have
    /// landed even though storage returned an error. Treated like `purged > 0`
    /// for refresh / event purposes, but announced as "结果不确定" (not a
    /// success notice).
    uncertain: bool,
    /// Identities known before the sweep (any may have lost expired rows).
    affected_profiles: Vec<ProfileKey>,
    /// Non-fatal warnings (sweep failure or post-commit cleanup warnings).
    warnings: Vec<String>,
}

/// Every identity currently known: cached profiles plus any identity still
/// present in the vault (so a stale cache can never hide an affected profile).
fn all_known_keys(inner: &Inner) -> Vec<ProfileKey> {
    let mut out: Vec<ProfileKey> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for p in &inner.profiles {
        let k = (p.steam_id.clone(), p.filename.to_ascii_lowercase());
        if seen.insert(k) {
            out.push(ProfileKey::new(p.steam_id.clone(), p.filename.clone()));
        }
    }
    if let Ok(known) = inner.vault.list_known_profiles() {
        for k in known {
            let dedupe = (k.steam_id.clone(), k.filename.to_ascii_lowercase());
            if seen.insert(dedupe) {
                out.push(ProfileKey::new(k.steam_id, k.filename));
            }
        }
    }
    out
}

/// Best-effort purge of deleted rows older than the 30-day retention window.
///
/// Called by the startup path and after every successful write operation (spec
/// "30 天边界": startup, at least hourly via `cleanup_expired`, and after
/// delete/restore/rescue/purge-like writes). It never returns an error: a failed
/// sweep becomes a warning so the main operation still succeeds and the next
/// sweep retries. Rows deleted/demoted by the current operation are stamped
/// `deleted_at = now`, so they are never eligible for this sweep.
fn auto_cleanup_expired(inner: &mut Inner) -> CleanupReport {
    let affected_profiles = all_known_keys(inner);
    match inner.vault.cleanup_expired_deleted() {
        Ok(out) => {
            let purged = out.purged_ids.len();
            let mut warnings = Vec::new();
            if let Some(w) = out.warning {
                let msg = format!("自动清理过期回收站快照后的收尾警告：{w}");
                inner.push_warning(msg.clone());
                warnings.push(msg);
            }
            CleanupReport {
                purged,
                uncertain: false,
                affected_profiles: if purged > 0 {
                    affected_profiles
                } else {
                    Vec::new()
                },
                warnings,
            }
        }
        Err(e) => {
            let uncertain = is_commit_uncertain(&e);
            let msg = if uncertain {
                format!(
                    "自动清理过期回收站快照结果不确定（提交结果不确定，可能已落盘清理了部分到期项，也可能未生效；不影响本次操作）：{}。请刷新或重新打开后确认回收站；下次自动清理会再次尝试。",
                    uncertain_cause(&e)
                )
            } else {
                format!(
                    "自动清理过期回收站快照失败（不影响本次操作，将在下次自动清理/显式清理时重试）：{e}"
                )
            };
            inner.push_warning(msg.clone());
            CleanupReport {
                purged: 0,
                uncertain,
                affected_profiles: if uncertain {
                    affected_profiles
                } else {
                    Vec::new()
                },
                warnings: vec![msg],
            }
        }
    }
}

/// Emit follow-up events for rows purged by an automatic sweep and refresh the
/// profile list when identities may have disappeared (vault-only profiles).
///
/// `main_key` is the profile the main operation already announced with its own
/// `SnapshotsChanged` (skip a duplicate); `force_refresh` is for operations that
/// physically removed rows themselves (`purge_snapshot`, `undo_save`, prune).
fn settle_auto_cleanup(
    inner: &mut Inner,
    main_key: Option<&ProfileKey>,
    report: &CleanupReport,
    force_refresh: bool,
) {
    if report.purged > 0 || report.uncertain {
        for k in &report.affected_profiles {
            let is_main = main_key.map(|m| same_profile_key(m, k)).unwrap_or(false);
            if !is_main {
                inner.emit_snapshots_changed(k);
            }
        }
    }
    if report.purged > 0 || report.uncertain || force_refresh {
        let _ = refresh_profiles_locked(inner);
    }
}
