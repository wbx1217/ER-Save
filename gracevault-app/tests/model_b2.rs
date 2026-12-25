//! Batch 2 headless controller tests (`gracevault_app::model`).
//!
//! Pure Rust, no GPUI window: every test builds an isolated sandbox under
//! `<crate>/target/test-tmp/b2-model-<tag>-<pid>-<n>` (never the OS temp dir),
//! uses `FakeClock` (no sleeps) and `ServiceConfig::sandbox` (read wait 0).
//! Nothing here touches a real vault, save root or the registry. Sandboxes are
//! removed on drop (including read-only files, if any).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_app::model::*;
use gracevault_core::clock::FakeClock;
use gracevault_core::storage::{SaveMetadata, Vault};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const FILE2: &str = "ER0001.sl2";
const T0: i64 = 2_000_000_000;
const DAY: i64 = 86_400;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn base_tmp() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    fs::create_dir_all(&base).expect("create target/test-tmp");
    base
}

fn clear_readonly_tree(p: &Path) {
    if let Ok(meta) = fs::metadata(p) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(p, perms);
        }
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    clear_readonly_tree(&e.path());
                }
            }
        }
    }
}

/// Deterministic pseudo-random payload (small save).
fn small_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 8192];
    let mut x = seed
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(0x85EB_CA6B)
        .wrapping_add(1);
    for b in out.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    out
}

/// A save >= 1_000_000 bytes so `elden::discover_profiles_in` recognizes it as
/// an on-disk profile. Mostly zeros so zstd stays fast.
fn big_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 1_000_256];
    out[..4].copy_from_slice(b"GVT1");
    out[4..8].copy_from_slice(&seed.to_le_bytes());
    let tail = small_save(seed ^ 0xA5A5_5A5A);
    out[8..8 + 512].copy_from_slice(&tail[..512]);
    out
}

struct Harness {
    root: PathBuf,
    vault_dir: PathBuf,
    save_root: PathBuf,
    clock: FakeClock,
    config: ServiceConfig,
    model: Option<AppModel>,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("b2-model-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0);
        let config = ServiceConfig::sandbox(&vault_dir, &save_root);
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            config,
            model: None,
        }
    }

    /// Sandbox with one on-disk profile (big save) and an open model; no
    /// snapshots yet. `open` selects the profile, so saving works immediately.
    fn with_profile(tag: &str) -> Self {
        let mut h = Self::new(tag);
        h.write_big(&Self::key(), 1);
        h.open();
        h
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    fn key2() -> ProfileKey {
        ProfileKey::new(SID2, FILE2)
    }

    fn open(&mut self) -> &mut AppModel {
        if self.model.is_none() {
            let m = AppModel::open(self.config.clone(), Arc::new(self.clock.clone()))
                .expect("AppModel::open");
            self.model = Some(m);
        }
        self.model.as_mut().unwrap()
    }

    fn reopen(&mut self) {
        self.model = None;
        let _ = self.open();
    }

    fn m(&self) -> &AppModel {
        self.model.as_ref().expect("model is open")
    }

    fn mm(&mut self) -> &mut AppModel {
        self.model.as_mut().expect("model is open")
    }

    fn save_path(&self, key: &ProfileKey) -> PathBuf {
        self.save_root.join(&key.steam_id).join(&key.filename)
    }

    fn write_save(&self, key: &ProfileKey, bytes: &[u8]) -> PathBuf {
        let path = self.save_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create save parent");
        }
        if let Ok(meta) = fs::metadata(&path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
        }
        fs::write(&path, bytes).expect("write save");
        path
    }

    fn write_big(&self, key: &ProfileKey, seed: u32) {
        self.write_save(key, &big_save(seed));
    }

    fn remove_save(&self, key: &ProfileKey) {
        let _ = fs::remove_file(self.save_path(key));
    }

    fn read_save(&self, key: &ProfileKey) -> Vec<u8> {
        fs::read(self.save_path(key)).expect("read save")
    }

    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let v = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&v);
        drop(v);
        out
    }

    fn seed_snapshot(
        &self,
        key: &ProfileKey,
        title: &str,
        category: &str,
        starred: bool,
        bytes: &[u8],
        thumb: Option<&[u8]>,
    ) -> SnapshotRecord {
        self.with_vault(|v| {
            v.create_snapshot(
                &key.steam_id,
                &key.filename,
                title,
                category,
                starred,
                bytes,
                &SaveMetadata::default(),
                thumb,
                false,
            )
            .expect("seed create_snapshot")
            .expect("seed snapshot created")
        })
    }

    /// Advance the fake clock past the manual-save cooldown, write `small_save(seed)`
    /// to the default save path, and save it through the model (begin + finish).
    /// Returns the new snapshot id (which is selected).
    fn model_save(&mut self, seed: u32, starred: bool) -> i64 {
        self.clock.advance_millis(1500);
        self.write_save(&Self::key(), &small_save(seed));
        let job = self.mm().begin_save(starred).expect("begin_save");
        let result = self.m().service().save_current(&job.key, job.starred);
        assert!(
            self.mm().finish_save(job, result),
            "finish_save should succeed"
        );
        self.m().selected_id().expect("selected after save")
    }

    /// Create an active restore point via the service directly (current save
    /// becomes the new RP, file is rewritten to `target_id`), then reload the
    /// model so its data is current. Returns the new RP id.
    fn seed_restore_point(&mut self, target_id: i64) -> i64 {
        let key = self.m().active_key().expect("active key");
        let out = self
            .m()
            .service()
            .restore(&key, target_id, None)
            .expect("seed restore point");
        let rp = out.new_restore_point.expect("new restore point").id;
        let _ = self.mm().reload();
        rp
    }

    /// Run the preview phase through the model and return a ready RestoreJob
    /// (does not run `service.restore`).
    fn preview_and_confirm(&mut self, target_id: i64) -> RestoreJob {
        let job = self
            .mm()
            .begin_restore_preview(target_id)
            .expect("begin_restore_preview");
        let result = self
            .m()
            .service()
            .preview_restore(&job.key, job.target_id);
        assert!(
            self.mm().finish_restore_preview(job, result),
            "preview should succeed"
        );
        self.mm()
            .begin_restore_confirm()
            .expect("begin_restore_confirm")
    }

    fn run_restore(&mut self, target_id: i64) -> RestoreFinish {
        let job = self.preview_and_confirm(target_id);
        let result = match job.mode {
            RestoreMode::Restore => {
                self.m()
                    .service()
                    .restore(&job.key, job.target_id, job.confirm.as_ref())
            }
            RestoreMode::Undo { bound_rp_id } => {
                self.m()
                    .service()
                    .undo_restore(&job.key, bound_rp_id, job.confirm.as_ref())
            }
        };
        self.mm().finish_restore(job, result)
    }

    fn run_restore_inject(&mut self, target_id: i64, inject: impl FnOnce()) -> RestoreFinish {
        let job = self.preview_and_confirm(target_id);
        inject();
        let result = self
            .m()
            .service()
            .restore(&job.key, job.target_id, job.confirm.as_ref());
        self.mm().finish_restore(job, result)
    }

    fn run_undo_restore(&mut self) -> RestoreFinish {
        let job = self.mm().begin_undo_restore().expect("begin_undo_restore");
        let bound = job.bound_rp_id().expect("undo job bound id");
        let result = self
            .m()
            .service()
            .undo_restore(&job.key, bound, job.confirm.as_ref());
        self.mm().finish_restore(job, result)
    }

    fn success(&self) -> &SuccessState {
        self.m().success_state().expect("success state")
    }

    fn error(&self) -> &ErrorState {
        self.m().error_state().expect("error state")
    }

    fn confirm(&self) -> &ConfirmState {
        self.m().confirm_state().expect("confirm state")
    }

    fn toast(&self) -> &ToastState {
        self.m().state.toast.as_ref().expect("toast")
    }

    fn active_ids(&self) -> Vec<i64> {
        self.m()
            .state
            .view_inputs
            .active
            .iter()
            .map(|s| s.id)
            .collect()
    }

    fn deleted_ids(&self) -> Vec<i64> {
        self.m()
            .state
            .view_inputs
            .deleted
            .iter()
            .map(|s| s.id)
            .collect()
    }

    fn visible_ids(&self) -> Vec<i64> {
        self.m()
            .state
            .output
            .items
            .iter()
            .map(|i| i.snapshot.id)
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.model.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ===========================================================================
// Startup / empty state / view-model wiring
// ===========================================================================

#[test]
fn open_without_profiles_is_empty_and_save_is_rejected() {
    let mut h = Harness::new("empty");
    h.open();
    assert!(h.m().state.profiles.is_empty());
    assert!(h.m().state.active_profile.is_none());
    assert!(h.m().state.snapshots.is_empty());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::NoData));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.selected_id, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.settings.auto_backup_enabled);
    assert!(h.m().state.settings_modal.is_none());
    assert!(h.m().state.migration_notice.is_none());
    assert!(h.m().state.startup_warnings.is_empty());
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.toast, None);

    // No active profile: begin_save returns None + error toast, stays Idle.
    assert!(h.mm().begin_save(false).is_none());
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert!(t.text.contains("尚未选择档案"), "toast: {}", t.text);
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.mm().begin_save(true).is_none());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(!h.mm().perform_undo_save(1));
    assert!(!h.mm().perform_toast_action(ToastAction::UndoDelete(1)));
    assert!(h.mm().begin_undo_restore().is_none());
    assert!(h.mm().reload());
    assert!(h.m().state.output.is_empty());

    // Refresh keeps the clean empty state.
    assert!(h.mm().refresh());
    assert!(h.m().state.profiles.is_empty());
    assert!(h.m().state.output.is_empty());

    // View switching on an empty dataset.
    h.mm().set_view(ViewKind::Recycle);
    assert_eq!(
        h.m().state.output.empty_reason(),
        Some(EmptyReason::EmptyRecycle)
    );
    h.mm().set_view(ViewKind::Starred);
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::NoData));
    h.mm().set_view(ViewKind::All);
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::NoData));

    // Settings still opens with defaults and no profile.
    assert!(h.mm().open_settings());
    let modal = h.m().state.settings_modal.as_ref().expect("settings modal");
    assert!(modal.draft.auto_backup_enabled);
    assert!(modal.initial_auto_backup);
    assert!(!modal.is_dirty());
    assert_eq!(modal.preview.as_ref().map(|p| p.total_prune), Some(0));
    assert!(h.mm().close_settings());
    assert!(h.m().state.settings_modal.is_none());
}

#[test]
fn default_view_selects_newest_and_three_views_work() {
    let mut h = Harness::with_profile("views");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, true);
    let s3 = h.model_save(3, false);
    // Delete s3 -> recycle bin `已删除`; restore s2 -> active restore point.
    assert!(h.mm().delete_snapshot(s3));
    let rp = h.seed_restore_point(s2);
    // Fresh open: default view All/All/empty/page 0; reducer selects newest.
    h.reopen();
    assert_eq!(h.m().state.profiles.len(), 1);
    assert_eq!(h.m().state.active_profile.as_ref().unwrap().filename, FILE);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.filter, Some(TypeFilter::All));
    assert_eq!(h.m().state.output.selected_id, Some(s2), "newest active is s2");
    assert_eq!(h.visible_ids(), vec![s2, s1]);
    assert_eq!(h.m().state.output.title_count, 2);
    assert_eq!(h.m().state.output.counts.sidebar.all, 2);
    assert_eq!(h.m().state.output.counts.sidebar.starred, 1);
    assert_eq!(h.m().state.output.counts.sidebar.recycle, 2);
    assert_eq!(h.m().state.output.counts.types.all, 2);
    assert_eq!(h.m().state.output.counts.types.manual, 2);
    assert_eq!(h.m().state.output.counts.types.auto, 0);
    assert_eq!(h.m().state.output.counts.types.launch_or_exit, 0);
    assert_eq!(h.m().state.output.has_restore_point, true);
    assert_eq!(h.m().state.output.restore_point_id, Some(rp));

    // Starred view: only the starred row; sidebar counts stay dataset-wide.
    assert!(h.mm().set_view(ViewKind::Starred));
    assert_eq!(h.visible_ids(), vec![s2]);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.m().state.output.counts.sidebar.all, 2);
    assert_eq!(h.m().state.output.counts.types.all, 1);
    assert_eq!(h.m().state.output.counts.types.manual, 1);

    // Recycle: pinned RP first, then deleted (newest deleted first).
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.visible_ids(), vec![rp, s3]);
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    assert_eq!(h.m().state.output.filter, None);
    assert_eq!(h.m().state.output.title_count, 2);
    assert_eq!(h.m().state.output.counts.types.all, 0);
    assert_eq!(
        h.m().state.output.items[0].section,
        ItemSection::RestorePoint
    );
    assert_eq!(h.m().state.output.items[1].section, ItemSection::Deleted);
    assert_eq!(h.m().state.output.items[0].snapshot.category, "pre_restore");
    assert_eq!(h.m().state.output.items[1].snapshot.id, s3);
    assert_eq!(h.m().state.output.has_restore_point, true);

    // Back to All: old selection (rp) is not visible -> first row (s2).
    assert!(h.mm().set_view(ViewKind::All));
    assert_eq!(h.visible_ids(), vec![s2, s1]);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    // Selecting a visible row.
    assert!(h.mm().select(s1));
    assert_eq!(h.m().state.output.selected_id, Some(s1));
}

#[test]
fn search_filter_and_pagination_follow_reducer() {
    let mut h = Harness::with_profile("search");
    let mut ids = Vec::new();
    for i in 0..8u32 {
        ids.push(h.model_save(i + 1, false));
    }
    // Newest first: ids[7] .. ids[0].
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.page_info.page_count, 2);
    assert_eq!(h.m().state.output.page_info.total, 8);
    assert_eq!(h.m().state.output.items.len(), 6);
    assert_eq!(h.m().state.output.selected_id, Some(ids[7]));

    // next / prev page.
    assert!(h.mm().next_page());
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.visible_ids(), vec![ids[1], ids[0]]);
    assert_eq!(h.m().state.output.selected_id, Some(ids[1]));
    assert!(h.mm().prev_page());
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(ids[7]));

    // Out-of-range page clamps to the last page.
    assert!(h.mm().set_page(99));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.visible_ids(), vec![ids[1], ids[0]]);
    assert!(!h.mm().set_page(1), "already on page 1");
    assert!(h.mm().set_page(0));
    assert_eq!(h.m().state.output.page_info.page, 0);

    // Search: title/category text matches all manual snapshots.
    assert!(h.mm().set_query("手动"));
    assert_eq!(h.m().state.output.title_count, 8);
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.query, "手动");
    assert_eq!(h.m().state.output.items.len(), 6);
    assert_eq!(h.m().state.output.counts.sidebar.all, 8, "counts ignore query");

    // Search with no results: distinct empty reason, counts unchanged.
    assert!(h.mm().set_query("绝对不存在的关键词zzz"));
    assert!(h.m().state.output.is_empty());
    assert_eq!(
        h.m().state.output.empty_reason(),
        Some(EmptyReason::NoSearchResults)
    );
    assert!(h.m().state.output.is_empty_due_to_search());
    assert_eq!(h.m().state.output.title_count, 0);
    assert_eq!(h.m().state.output.counts.sidebar.all, 8);
    assert_eq!(h.m().state.output.selected_id, None);

    // `#seq` matches the sequence number of the first snapshot.
    let seq0 = h.m().record(ids[0]).unwrap().seq_num;
    assert!(seq0 > 0);
    assert!(h.mm().set_query(format!("#{seq0}")));
    assert_eq!(h.visible_ids(), vec![ids[0]]);
    assert!(h.mm().clear_search());
    assert_eq!(h.m().state.output.title_count, 8);
    assert_eq!(h.m().state.output.query, "");

    // Type filter: Auto has no rows -> NoFilterMatches; Manual has all 8.
    assert!(h.mm().set_type_filter(TypeFilter::Auto));
    assert!(h.m().state.output.is_empty());
    assert_eq!(
        h.m().state.output.empty_reason(),
        Some(EmptyReason::NoFilterMatches)
    );
    assert_eq!(h.m().state.output.title_count, 0);
    assert_eq!(h.m().state.output.counts.sidebar.all, 8);
    assert!(h.mm().set_type_filter(TypeFilter::Manual));
    assert_eq!(h.m().state.output.title_count, 8);
    assert_eq!(h.m().state.output.filter, Some(TypeFilter::Manual));

    // Put the view into a non-trivial state: filter Manual, query "手动", page 1.
    assert!(h.mm().set_query("手动"));
    assert!(h.mm().set_page(1));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().state.output.filter, Some(TypeFilter::Manual));

    // Entering the recycle bin clears query + type filter and resets page 0.
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.filter, None);
    assert_eq!(h.m().state.output.query, "");
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::EmptyRecycle));
    // Recycle has no type tabs: set_type_filter is ignored there.
    assert!(!h.mm().set_type_filter(TypeFilter::Manual));
    assert_eq!(h.m().state.view.filter, TypeFilter::All);

    // Back to All: still cleared (query/filter not resurrected).
    assert!(h.mm().set_view(ViewKind::All));
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.output.title_count, 8);
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(ids[7]));
}

#[test]
fn selection_helpers_navigation_and_transient_clearing() {
    let mut h = Harness::with_profile("select");
    let mut ids = Vec::new();
    for i in 0..8u32 {
        ids.push(h.model_save(i + 1, false));
    }
    // A thumbnail-bearing auto row to exercise the lightbox.
    let thumb = h.seed_snapshot(
        &Harness::key(),
        "定时备份",
        "auto",
        false,
        &small_save(99),
        Some(b"fake-jpeg-thumb-bytes"),
    );
    h.mm().reload();
    assert!(h.m().record(thumb.id).unwrap().has_thumb);
    assert_eq!(
        h.m()
            .service()
            .thumbnail_bytes(thumb.id)
            .unwrap()
            .as_deref(),
        Some(&b"fake-jpeg-thumb-bytes"[..])
    );
    assert!(h.mm().reset_empty());
    assert_eq!(h.m().state.output.selected_id, Some(thumb.id), "newest row");
    assert_eq!(h.visible_ids(), vec![thumb.id, ids[7], ids[6], ids[5], ids[4], ids[3]]);

    // select() only accepts rows on the visible page.
    assert!(h.mm().select(ids[4]));
    assert_eq!(h.m().state.output.selected_id, Some(ids[4]));
    assert!(!h.mm().select(ids[1]), "ids[1] lives on page 1");
    assert_eq!(h.m().state.output.selected_id, Some(ids[4]));
    assert!(!h.mm().select(999_999));
    assert_eq!(h.m().state.output.selected_id, Some(ids[4]));

    // reveal() jumps to the row's page and selects it.
    assert!(h.mm().reveal(ids[1]));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().state.output.selected_id, Some(ids[1]));
    assert!(!h.mm().reveal(999_999));
    assert_eq!(h.m().state.output.selected_id, Some(ids[1]));

    // show_saved() -> All/All/clear/page of id/selected.
    assert!(h.mm().show_saved(ids[4]));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(ids[4]));

    // Delete ids[0] so the recycle bin has a deleted row (not selected).
    assert!(h.mm().delete_snapshot(ids[0]));
    assert_eq!(h.deleted_ids(), vec![ids[0]]);
    assert!(h.mm().show_in_recycle(ids[0]));
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(ids[0]));
    assert_eq!(h.m().state.output.selected_item().unwrap().section, ItemSection::Deleted);
    assert!(h.mm().reveal(ids[0]));
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(ids[0]));

    // reset_empty -> All/All/""/page 0/first item.
    assert!(h.mm().reset_empty());
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(thumb.id));

    // Lightbox requires a thumbnail; title/meta come from the record.
    assert!(!h.mm().open_lightbox(ids[7]), "manual save has no thumbnail");
    assert!(h.m().state.lightbox.is_none());
    assert!(h.mm().open_lightbox(thumb.id));
    let lb = h.m().state.lightbox.clone().expect("lightbox");
    assert_eq!(lb.snapshot_id, thumb.id);
    assert_eq!(lb.title, "定时备份");
    assert!(lb.meta.contains("定时备份"), "meta: {}", lb.meta);
    assert!(
        lb.meta.starts_with(&format_timestamp(thumb.created_at)),
        "meta: {}",
        lb.meta
    );
    // begin_note_edit closes the lightbox.
    assert!(h.mm().begin_note_edit(thumb.id));
    assert!(h.m().state.note_editing == Some(thumb.id));
    assert!(h.m().state.lightbox.is_none());
    assert!(h.mm().close_lightbox() == false);

    // Opening a preview and then selecting another row clears the inspector and
    // discards the pending preview (a late preview result is ignored).
    let pj = h.mm().begin_restore_preview(thumb.id).unwrap();
    assert!(h.m().confirm_state().is_some());
    assert!(h.m().state.note_editing.is_none());
    assert!(h.mm().select(ids[7]));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(!h.mm().finish_restore_preview(
        pj,
        Err(ServiceError::new(ErrorKind::Conflict, "stale preview"))
    ));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));

    // Pagination clears the inline note editor.
    assert!(h.mm().begin_note_edit(ids[7]));
    assert!(h.mm().next_page());
    assert!(h.m().state.note_editing.is_none());
    assert!(h.m().state.note_error.is_none());
    assert!(h.mm().begin_note_edit(ids[7]));
    assert!(h.mm().set_query("手动"));
    assert!(h.m().state.note_editing.is_none());
    assert!(h.mm().begin_note_edit(ids[7]));
    assert!(h.mm().select(ids[4]));
    assert!(h.m().state.note_editing.is_none());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));

    // Clicking the selected row again also closes transient UI.
    assert!(h.mm().begin_note_edit(ids[4]));
    assert!(h.mm().select(ids[4]));
    assert!(h.m().state.note_editing.is_none());
}

// ===========================================================================
// Save / undo save
// ===========================================================================

#[test]
fn save_success_selects_new_snapshot_and_binds_undo_toast() {
    let mut h = Harness::with_profile("save-ok");
    // Put the view in a non-default state to prove save resets it.
    h.mm().set_view(ViewKind::Starred);
    h.mm().set_type_filter(TypeFilter::Manual);
    h.mm().set_query("nothing-matches");
    assert!(h.m().state.output.is_empty());

    let job = h.mm().begin_save(false).expect("begin_save");
    assert_eq!(h.m().state.busy, Busy::Saving);
    assert_eq!(job.starred, false);
    assert_eq!(job.key, Harness::key());
    assert_eq!(job.prev.kind, ViewKind::Starred);
    assert_eq!(job.prev.filter, TypeFilter::Manual);
    assert_eq!(job.prev.query, "nothing-matches");
    // A second begin while busy is rejected (None) and stays Saving.
    assert!(h.mm().begin_save(true).is_none());
    assert_eq!(h.m().state.busy, Busy::Saving);
    assert_eq!(h.m().state.toast.as_ref().unwrap().tone, ToastTone::Error);

    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    let new_id = h.m().selected_id().expect("selected new snapshot");
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.filter, Some(TypeFilter::All));
    assert_eq!(h.m().state.output.query, "");
    assert_eq!(h.m().state.output.selected_id, Some(new_id));
    assert_eq!(h.m().state.output.items.len(), 1);
    assert_eq!(h.m().state.output.title_count, 1);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(h.m().state.note_editing.is_none());
    assert!(h.m().state.lightbox.is_none());
    let rec = h.m().record(new_id).expect("new record").clone();
    assert_eq!(rec.title, "手动保存");
    assert_eq!(rec.category, "manual");
    assert!(!rec.starred);
    assert_eq!(rec.note, "");

    // Undo binding + toast.
    let undo = h.m().state.undo_save.clone().expect("undo_save");
    assert_eq!(undo.id, new_id);
    assert!(!undo.starred);
    assert_eq!(undo.prev.kind, ViewKind::Starred);
    assert_eq!(undo.prev.query, "nothing-matches");
    let t = h.toast().clone();
    assert_eq!(t.text, "已保存当前存档");
    assert_eq!(t.action, Some(ToastAction::UndoSave(new_id)));
    assert_eq!(t.action.unwrap().label(), "撤销");
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().toast_action(), Some(ToastAction::UndoSave(new_id)));

    // "保存并收藏": toast says so and the snapshot is starred.
    h.clock.advance_millis(1500);
    let job = h.mm().begin_save(true).expect("begin_save starred");
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    let starred_id = h.m().selected_id().unwrap();
    assert_ne!(starred_id, new_id);
    assert!(h.m().record(starred_id).unwrap().starred);
    let t = h.toast().clone();
    assert_eq!(t.text, "已保存并收藏当前存档");
    assert_eq!(t.action, Some(ToastAction::UndoSave(starred_id)));
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);
    let undo = h.m().state.undo_save.clone().expect("undo_save starred");
    assert_eq!(undo.id, starred_id);
    assert!(undo.starred);
    assert_eq!(h.m().state.output.selected_id, Some(starred_id));
    assert_eq!(h.m().state.output.title_count, 2);
    assert_eq!(h.m().state.output.items[0].snapshot.id, starred_id);
}

#[test]
fn save_undo_restores_previous_view_and_hard_deletes() {
    let mut h = Harness::with_profile("save-undo");
    let mut ids = Vec::new();
    for i in 0..8u32 {
        ids.push(h.model_save(i + 1, false));
    }
    // Previous view: All / Manual / "手动" / page 1 / ids[1] selected.
    assert!(h.mm().set_type_filter(TypeFilter::Manual));
    assert!(h.mm().set_query("手动"));
    assert!(h.mm().set_page(1));
    assert!(h.mm().select(ids[1]));
    let prev = h.m().state.view.clone();
    assert_eq!(prev.page, 1);
    assert_eq!(prev.selected_id, Some(ids[1]));
    // Move past the manual-save cooldown (the last save was < 1.5 s ago).
    h.clock.advance_millis(1500);

    let job = h.mm().begin_save(false).expect("begin_save");
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    let new_id = h.m().selected_id().unwrap();
    // Save success went back to All/All/clear/page 0/selected new.
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(new_id));
    assert_eq!(h.m().state.output.items[0].snapshot.id, new_id);
    assert_eq!(h.m().toast_action(), Some(ToastAction::UndoSave(new_id)));

    // Undo via the toast action.
    assert!(h.mm().perform_toast_action(ToastAction::UndoSave(new_id)));
    assert_eq!(h.m().state.busy, Busy::Idle);
    // Previous view/filter/query/page/selection restored.
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::Manual);
    assert_eq!(h.m().state.view.query, "手动");
    assert_eq!(h.m().state.output.filter, Some(TypeFilter::Manual));
    assert_eq!(h.m().state.output.query, "手动");
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().state.output.selected_id, Some(ids[1]));
    assert_eq!(h.visible_ids(), vec![ids[1], ids[0]]);
    // Hard delete: not in recycle bin, gone from the service.
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().toast_action(), None);
    assert!(h.m().state.toast.is_some(), "已撤销这次保存 toast is showing");
    assert!(h.m().record(new_id).is_none());
    assert!(!h.m().state.snapshots.iter().any(|s| s.id == new_id));
    assert!(h.m().service().get_snapshot(new_id).is_err());
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.active.len(), 8);
    assert!(data.deleted.is_empty(), "undo save never enters the recycle bin");
    let t = h.toast().clone();
    assert_eq!(t.text, "已撤销这次保存");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().toast_action(), None);
    // Save file is untouched by undo-save.
    assert_eq!(h.read_save(&Harness::key()), small_save(8));
}

#[test]
fn undo_save_reconciles_when_previous_selection_is_gone() {
    let mut h = Harness::with_profile("save-undo-reconcile");
    let mut ids = Vec::new();
    for i in 0..8u32 {
        ids.push(h.model_save(i + 1, false));
    }
    h.mm().set_query("手动");
    h.mm().set_page(1);
    assert!(h.mm().select(ids[1]));
    h.clock.advance_millis(1500);
    let job = h.mm().begin_save(false).unwrap();
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    let new_id = h.m().selected_id().unwrap();
    // Remove the previously selected row behind the model's back.
    h.m().service().delete_snapshot(ids[1]).unwrap();
    assert!(h.mm().perform_undo_save(new_id));
    // The previous page/query is restored; the missing selection falls back to
    // the first row of that page (reconcile).
    assert_eq!(h.m().state.view.query, "手动");
    assert_eq!(h.m().state.output.query, "手动");
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().state.output.selected_id, Some(ids[0]));
    assert_eq!(h.visible_ids(), vec![ids[0]]);
    assert_eq!(h.toast().text, "已撤销这次保存");
    assert!(h.m().service().get_snapshot(new_id).is_err());
}

#[test]
fn save_failure_rate_limited_and_unreadable_keep_view_and_selection() {
    let mut h = Harness::with_profile("save-fail");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    h.mm().set_type_filter(TypeFilter::Manual);
    h.mm().set_query("手动");
    h.mm().select(s2);
    let view_before = h.m().state.view.clone();
    let visible_before = h.visible_ids();

    // 1) Rate limited: the clock did not advance after the previous save.
    let job = h.mm().begin_save(false).expect("begin_save");
    assert_eq!(h.m().state.busy, Busy::Saving);
    let result = h.m().service().save_current(&job.key, job.starred);
    let err = result.as_ref().expect_err("cooldown must reject").clone();
    assert_eq!(err.kind, ErrorKind::RateLimited);
    assert!(!h.mm().finish_save(job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);
    // View and selection unchanged.
    assert_eq!(h.m().state.view, view_before);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.visible_ids(), visible_before);
    assert_eq!(h.active_ids(), vec![s2, s1]);
    // Error toast with the service's "操作太频繁" wording; no undo bound.
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert!(t.text.contains("操作太频繁"), "toast: {}", t.text);
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.last_error.as_deref(), Some(err.message.as_str()));

    // 2) Current save unreadable (file removed): no partial snapshot, view kept.
    h.clock.advance_millis(1500);
    h.remove_save(&Harness::key());
    let job = h.mm().begin_save(false).expect("begin_save");
    let result = h.m().service().save_current(&job.key, job.starred);
    let err = result.as_ref().expect_err("missing save must fail");
    assert_eq!(err.kind, ErrorKind::CurrentUnreadable);
    assert!(!h.mm().finish_save(job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.view, view_before);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.active_ids(), vec![s2, s1]);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert!(t.text.contains("保存失败"), "toast: {}", t.text);
    assert!(t.text.contains("无法稳定读取当前存档"), "toast: {}", t.text);
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().service().snapshot_data(&Harness::key()).unwrap().active.len(), 2);
}

#[test]
fn busy_blocks_concurrent_writes_but_not_reads() {
    let mut h = Harness::with_profile("busy");
    let s1 = h.model_save(1, false);
    let job = h.mm().begin_save(false).expect("begin_save");
    assert_eq!(h.m().state.busy, Busy::Saving);
    // A second write of any kind is rejected while Saving.
    assert!(h.mm().begin_save(true).is_none());
    assert_eq!(h.m().state.toast.as_ref().unwrap().tone, ToastTone::Error);
    assert!(h.mm().begin_restore_preview(s1).is_none());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(!h.mm().delete_snapshot(s1));
    assert!(!h.mm().toggle_star(s1));
    assert!(!h.mm().begin_note_edit(s1));
    assert!(!h.mm().open_settings());
    assert!(h.mm().open_purge_confirm(s1) == false);
    assert!(h.mm().begin_undo_restore().is_none());
    // Read-only operations still work while a write is in flight.
    assert!(h.mm().set_view(ViewKind::Starred));
    assert!(h.mm().set_view(ViewKind::All));
    assert_eq!(h.m().state.busy, Busy::Saving);
    // Complete the save (advance past the cooldown first).
    h.clock.advance_millis(1500);
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.undo_save.is_some());
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().cancel_note_edit());
}

// ===========================================================================
// Star
// ===========================================================================

#[test]
fn toggle_star_updates_and_preserves_selection_with_toasts() {
    let mut h = Harness::with_profile("star");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let _s3 = h.model_save(3, false);
    assert!(h.mm().select(s2));
    assert_eq!(h.m().state.output.selected_id, Some(s2));

    assert!(h.mm().toggle_star(s2));
    assert!(h.m().record(s2).unwrap().starred);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.counts.sidebar.starred, 1);
    let t = h.toast().clone();
    assert_eq!(t.text, "已收藏这个时刻");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);

    // Starred view shows it; unstarring removes it and reconciles to empty.
    assert!(h.mm().set_view(ViewKind::Starred));
    assert_eq!(h.visible_ids(), vec![s2]);
    assert!(h.mm().toggle_star(s2));
    assert!(!h.m().record(s2).unwrap().starred);
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::EmptyStarred));
    assert_eq!(h.m().state.output.selected_id, None);
    assert_eq!(h.toast().text, "已取消收藏");
    assert_eq!(h.toast().duration_ms, TOAST_DURATION_MS);
    assert_eq!(h.m().state.output.counts.sidebar.starred, 0);

    // Restore points and deleted rows cannot be starred.
    assert!(h.mm().set_view(ViewKind::All));
    let rp = h.seed_restore_point(s2);
    assert!(!h.mm().toggle_star(rp));
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("还原点不能收藏"));
    assert!(h.m().record(rp).unwrap().category == "pre_restore");
    assert!(!h.m().record(rp).unwrap().starred);

    assert!(h.mm().delete_snapshot(s1));
    assert!(!h.mm().toggle_star(s1));
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("已删除"), "toast: {}", h.toast().text);
    assert!(h.m().record(s1).unwrap().deleted);
    assert!(!h.m().record(s1).unwrap().starred);
    // Failed star toggles never bind undo records.
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.undo_delete, None);
}

// ===========================================================================
// Notes
// ===========================================================================

#[test]
fn note_edit_validation_unicode_trim_and_clear() {
    let mut h = Harness::with_profile("note");
    let s1 = h.model_save(1, false);

    assert!(h.mm().begin_note_edit(s1));
    assert_eq!(h.m().state.note_editing, Some(s1));
    assert_eq!(h.m().state.note_error, None);

    // 41 Unicode scalars -> rejected, nothing written, editor stays open.
    let forty_one = "字".repeat(41);
    assert!(!h.mm().commit_note(&forty_one));
    assert_eq!(h.m().state.note_error.as_deref(), Some("备注最多 40 个字"));
    assert_eq!(h.m().state.note_editing, Some(s1));
    assert_eq!(h.m().record(s1).unwrap().note, "");
    // The failed commit pushes no toast; the previous save toast stays live.
    assert_eq!(h.toast().action, Some(ToastAction::UndoSave(s1)));

    // 41 emoji -> 41 scalars (not bytes) -> rejected too.
    assert!(!h.mm().commit_note(&"😀".repeat(41)));
    assert_eq!(h.m().state.note_error.as_deref(), Some("备注最多 40 个字"));
    assert_eq!(h.m().record(s1).unwrap().note, "");

    // 40 emoji -> 40 scalars, 160 bytes -> accepted (scalar count, not bytes).
    let forty = "😀".repeat(40);
    assert!(h.mm().commit_note(&forty));
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.m().state.note_error, None);
    assert_eq!(h.m().record(s1).unwrap().note, forty);
    assert_eq!(h.toast().text, "备注已保存");
    assert_eq!(h.toast().tone, ToastTone::Success);
    assert_eq!(h.toast().action, None);
    // Display title prefers the note; the detail record carries the note.
    assert_eq!(h.m().state.output.selected_item().unwrap().display_title, forty);
    assert_eq!(h.m().state.output.items[0].snapshot.note, forty);
    assert_eq!(h.m().state.output.selected_item().unwrap().snapshot.title, "手动保存");

    // Search matches the note text.
    assert!(h.mm().set_query(forty.clone()));
    assert_eq!(h.visible_ids(), vec![s1]);
    assert_eq!(h.m().state.output.selected_item().unwrap().display_title, forty);
    assert!(h.mm().set_query("绝对不存在的关键词"));
    assert!(h.m().state.output.is_empty());
    assert!(h.mm().clear_search());

    // Trim on write: surrounding whitespace is not stored.
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().commit_note("  新名字  "));
    assert_eq!(h.m().record(s1).unwrap().note, "新名字");
    assert_eq!(h.m().state.output.selected_item().unwrap().display_title, "新名字");
    assert_eq!(h.toast().text, "备注已保存");

    // Unchanged (only whitespace differs) -> no write, "备注未改变", editor closed.
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().commit_note("  新名字 "));
    assert_eq!(h.m().record(s1).unwrap().note, "新名字");
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.toast().text, "备注未改变");
    assert_eq!(h.toast().tone, ToastTone::Info);
    assert_eq!(h.toast().action, None);

    // Clear via commit_note("   ") -> trimmed empty -> "已清除备注".
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().commit_note("   "));
    assert_eq!(h.m().record(s1).unwrap().note, "");
    assert_eq!(h.m().state.output.selected_item().unwrap().display_title, "手动保存");
    assert_eq!(h.toast().text, "已清除备注");
    assert_eq!(h.m().state.note_editing, None);

    // clear_note() == commit_note("").
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().commit_note("临时"));
    assert_eq!(h.toast().text, "备注已保存");
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().clear_note());
    assert_eq!(h.m().record(s1).unwrap().note, "");
    assert_eq!(h.toast().text, "已清除备注");

    // 40 ASCII chars accepted; 41 rejected.
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().commit_note(&"a".repeat(40)));
    assert_eq!(h.m().record(s1).unwrap().note, "a".repeat(40));
    assert!(h.mm().begin_note_edit(s1));
    assert!(!h.mm().commit_note(&"a".repeat(41)));
    assert_eq!(h.m().state.note_error.as_deref(), Some("备注最多 40 个字"));
    assert_eq!(h.m().record(s1).unwrap().note, "a".repeat(40));
    assert!(h.mm().cancel_note_edit());
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.m().state.note_error, None);
}

#[test]
fn note_edit_on_restore_point_and_deleted_rows() {
    let mut h = Harness::with_profile("note-rp");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let rp = h.seed_restore_point(s2);
    assert!(h.mm().delete_snapshot(s1));
    let deleted = s1;
    assert_eq!(h.deleted_ids(), vec![deleted]);

    // Restore points may be named.
    assert!(h.mm().begin_note_edit(rp));
    assert!(h.mm().commit_note(" 安全点 "));
    assert_eq!(h.m().record(rp).unwrap().note, "安全点");
    assert_eq!(h.toast().text, "备注已保存");
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    assert_eq!(h.m().state.output.selected_item().unwrap().display_title, "安全点");
    assert_eq!(h.m().state.output.items[0].section, ItemSection::RestorePoint);

    // Deleted rows cannot be edited: rejected before touching the service.
    assert!(!h.mm().begin_note_edit(deleted));
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("已删除的存档不能改备注"), "toast: {}", h.toast().text);

    // A stale edit: the row is deleted behind the model's back. The service
    // rejects it; the editor stays open with the service message as note_error.
    assert!(h.mm().set_view(ViewKind::All));
    assert!(h.mm().begin_note_edit(s2));
    h.m().service().delete_snapshot(s2).unwrap();
    assert!(!h.mm().commit_note("x"));
    assert_eq!(h.m().state.note_editing, Some(s2));
    let err = h.m().state.note_error.clone().expect("note_error");
    assert!(err.contains("已删除"), "note_error: {err}");
    assert_eq!(h.m().record(s2).unwrap().note, "");
    assert!(h.mm().cancel_note_edit());
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.m().state.note_error, None);
}

// ===========================================================================
// Restore: preview
// ===========================================================================

#[test]
fn restore_preview_loading_success_failure_and_retry() {
    let mut h = Harness::with_profile("preview");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let sv = h.m().service().state_version();

    // Loading state: Confirm { loading: true }, Busy stays Idle.
    let pj = h.mm().begin_restore_preview(s1).expect("preview job");
    assert_eq!(h.m().state.busy, Busy::Idle);
    let c = h.confirm();
    assert_eq!(c.target_id, s1);
    assert!(c.loading);
    assert!(c.preview.is_none());
    assert!(c.preview_error.is_none());
    assert!(c.confirm.is_none());
    assert!(!c.can_confirm());
    assert!(h.m().confirm_state().unwrap().loading);

    // Synthetic failure: degraded confirm page, never fabricated comparison.
    assert!(!h.mm().finish_restore_preview(
        pj,
        Err(ServiceError::new(ErrorKind::Conflict, "临时预览失败"))
    ));
    let c = h.confirm();
    assert!(!c.loading);
    assert!(c.preview.is_none());
    assert_eq!(c.preview_error.as_deref(), Some("临时预览失败"));
    assert!(c.confirm.is_none());
    assert!(!c.can_confirm());
    assert_eq!(c.current_error(), None);
    assert!(h.mm().begin_restore_confirm().is_none());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.last_error.as_deref(), Some("临时预览失败"));

    // retry_preview re-enters loading and succeeds with the real preview.
    let pj = h.mm().retry_preview().expect("retry preview job");
    assert!(h.confirm().loading);
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    assert!(h.mm().finish_restore_preview(pj, result));
    let c = h.confirm();
    assert!(!c.loading);
    assert!(c.preview_error.is_none());
    let preview = c.preview.clone().expect("preview");
    assert_eq!(preview.target.id, s1);
    assert!(!preview.is_rebuild);
    assert!(preview.target_exists);
    assert!(!preview.target_is_restore_point);
    assert!(preview.current.is_some(), "comparison data present");
    assert!(preview.current_error.is_none());
    assert!(preview.existing_restore_point.is_none());
    assert_eq!(preview.state_version, sv);
    let token = c.confirm.clone().expect("confirm token");
    assert!(token.target_exists);
    assert_eq!(token.state_version, sv);
    assert!(c.can_confirm());
    assert!(c.current_error().is_none());
    assert_eq!(h.m().state.last_error, None);

    // Cancel discards the pending preview; a late result is ignored.
    let pj_stale = h.mm().begin_restore_preview(s2).expect("preview s2 stale");
    assert!(h.mm().cancel_confirm());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(!h.mm().finish_restore_preview(
        pj_stale,
        Err(ServiceError::new(ErrorKind::Conflict, "late"))
    ));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));

    // Real preview failure: target deleted between begin and finish.
    let pj = h.mm().begin_restore_preview(s2).expect("preview s2");
    h.m().service().delete_snapshot(s2).unwrap();
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    let err = result.as_ref().expect_err("deleted target preview must fail");
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(!h.mm().finish_restore_preview(pj, result));
    let c = h.confirm();
    assert!(!c.loading);
    assert!(c.preview.is_none(), "no fabricated preview");
    assert!(c.confirm.is_none());
    let pe = c.preview_error.clone().expect("preview_error");
    assert!(pe.contains("回收站"), "preview_error: {pe}");
    assert!(!c.can_confirm());
    // After reload the target is no longer a valid restore target: retry
    // produces an Error page (not a confirm page with fake data).
    assert!(h.mm().reload());
    assert!(h.mm().retry_preview().is_none());
    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::Conflict));
    assert!(e.message.contains("回收站"), "message: {}", e.message);
    assert_eq!(e.target_id, s2);
    assert!(!e.retryable);
    assert!(!e.from_undo);
    assert!(matches!(h.m().state.inspector, Inspector::Error(_)));
}

// ===========================================================================
// Restore: success paths
// ===========================================================================

#[test]
fn restore_normal_success_builds_success_state_and_view_rp() {
    let mut h = Harness::with_profile("restore-ok");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    let _s3 = h.model_save(3, false);
    let s1_rec = h.m().record(s1).unwrap().clone();
    let before_bytes = h.read_save(&Harness::key());
    assert_eq!(before_bytes, small_save(3));

    let finish = h.run_restore(s1);
    assert!(matches!(finish, RestoreFinish::Success));
    assert_eq!(h.m().state.busy, Busy::Idle);
    let s = h.success().clone();
    let rp = s.new_restore_point_id.expect("new restore point id");
    assert_eq!(s.target_id, s1);
    assert_eq!(s.target_created_at, s1_rec.created_at);
    assert_eq!(s.target_category, "manual");
    assert_eq!(s.target_title, "手动保存");
    assert!(!s.rebuilt);
    assert!(!s.target_was_rp);
    assert_eq!(s.bound_rp_id, Some(rp));
    assert_eq!(s.existing_rp_id, None);
    assert_eq!(s.demoted_ids, Vec::<i64>::new());
    assert!(s.warnings.is_empty());
    assert!(s.can_undo_restore());
    assert_eq!(s.view_rp_id(), Some(rp));
    assert!(matches!(h.m().state.inspector, Inspector::Success(_)));

    // No undo-save-style toast; old undo records are cleared.
    assert_eq!(h.m().state.toast, None);
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.note_editing, None);
    assert_eq!(h.m().state.lightbox, None);
    assert_eq!(h.m().state.last_error, None);

    // Real state: file written, new pinned RP created, no demotions.
    assert_eq!(h.read_save(&Harness::key()), small_save(1));
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    let active_rp = data.restore_point.expect("active RP");
    assert_eq!(active_rp.id, rp);
    assert_eq!(active_rp.category, "pre_restore");
    assert_eq!(active_rp.created_at, h.clock.now_secs());
    assert_eq!(active_rp.title, "还原前自动保护");
    assert!(data.deleted.is_empty());
    assert_eq!(data.active.len(), 3);
    assert!(h.m().record(rp).is_some());
    assert!(h.m().is_restore_point(rp));
    assert!(!h.m().can_toggle_star(rp));
    assert!(h.m().can_restore(rp));

    // 查看还原点 -> recycle bin, select the bound new RP, back to Detail.
    assert!(h.mm().success_view_rp());
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    assert_eq!(h.m().state.output.items[0].section, ItemSection::RestorePoint);
    assert_eq!(h.m().state.output.restore_point_id, Some(rp));
    assert_eq!(h.deleted_ids(), Vec::<i64>::new());
    // success_view_rp is a no-op outside Success.
    assert!(!h.mm().success_view_rp());
}

#[test]
fn restore_normal_demotes_old_rp_and_done_stays_on_target() {
    let mut h = Harness::with_profile("restore-demote");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let _s3 = h.model_save(3, false);
    let rp1 = h.seed_restore_point(s2);
    // After seeding: file = v2, rp1 active. Select s1 (visible on page 0).
    assert!(h.mm().select(s1));
    assert_eq!(h.m().state.output.selected_id, Some(s1));

    let finish = h.run_restore(s1);
    assert!(matches!(finish, RestoreFinish::Success));
    let s = h.success().clone();
    let rp2 = s.new_restore_point_id.expect("new RP");
    assert_ne!(rp2, rp1);
    assert_eq!(s.demoted_ids, vec![rp1], "old active RP demoted");
    assert_eq!(s.bound_rp_id, Some(rp2));
    assert_eq!(s.existing_rp_id, None);
    assert!(!s.target_was_rp);
    assert!(!s.rebuilt);

    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2));
    assert_eq!(
        data.deleted.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![rp1]
    );
    assert_eq!(data.deleted[0].category, "pre_restore");
    assert_eq!(data.deleted[0].title, "还原前自动保护");
    assert!(h.m().record(rp1).unwrap().deleted);
    assert_eq!(h.read_save(&Harness::key()), small_save(1));

    // 完成: target s1 is still in the current view -> stay in All and select it.
    assert!(h.mm().success_done());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.selected_id, Some(s1));
    assert_eq!(h.m().state.output.selected_item().unwrap().snapshot.id, s1);
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert!(h.visible_ids().contains(&s1));
}

#[test]
fn restore_restore_point_target_success_and_done_selects_target_in_recycle() {
    let mut h = Harness::with_profile("restore-rp");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let _s3 = h.model_save(3, false);
    let rp1 = h.seed_restore_point(s2);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert_eq!(h.deleted_ids(), Vec::<i64>::new());

    let finish = h.run_restore(rp1);
    assert!(matches!(finish, RestoreFinish::Success));
    let s = h.success().clone();
    let rp2 = s.new_restore_point_id.expect("new RP");
    assert_ne!(rp2, rp1);
    assert_eq!(s.target_id, rp1);
    assert!(s.target_was_rp);
    assert_eq!(s.target_category, "pre_restore");
    assert_eq!(s.target_title, "还原前自动保护");
    assert!(!s.rebuilt);
    assert_eq!(s.bound_rp_id, Some(rp2));
    assert_eq!(s.existing_rp_id, None);
    assert_eq!(s.demoted_ids, vec![rp1], "the restored RP itself is demoted");
    assert!(s.can_undo_restore());

    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2));
    assert!(data.deleted.iter().any(|r| r.id == rp1));
    // rp1 held v3 (the save current when it was created); restoring it writes
    // v3 back, and the pre-restore file (v2) becomes rp2.
    assert_eq!(h.read_save(&Harness::key()), small_save(3));

    // 完成: target was an RP -> recycle bin, select the target (now in 已删除).
    assert!(h.mm().success_done());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    let item = h.m().state.output.selected_item().unwrap();
    assert_eq!(item.snapshot.id, rp1);
    assert_eq!(item.section, ItemSection::Deleted);
    assert!(item.snapshot.deleted);
    assert_eq!(h.m().state.output.restore_point_id, Some(rp2));
}

#[test]
fn rebuild_success_preserves_existing_rp_and_has_no_undo() {
    let mut h = Harness::with_profile("rebuild");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let rp1 = h.seed_restore_point(s2);
    h.remove_save(&Harness::key());
    assert!(h.mm().reload());
    assert!(h.m().state.active_profile.is_some());

    // Preview: target file missing -> rebuild, no comparison, existing RP shown.
    let pj = h.mm().begin_restore_preview(s1).expect("preview rebuild");
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    assert!(h.mm().finish_restore_preview(pj, result));
    let c = h.confirm().clone();
    assert!(c.is_rebuild());
    assert!(!c.target_is_restore_point());
    let preview = c.preview.clone().expect("preview");
    assert!(preview.is_rebuild);
    assert!(!preview.target_exists);
    assert!(preview.current.is_none());
    assert!(preview.current_error.is_none());
    assert_eq!(preview.existing_restore_point.as_ref().map(|r| r.id), Some(rp1));
    let token = c.confirm.clone().expect("confirm token");
    assert!(!token.target_exists);

    let job = h.mm().begin_restore_confirm().expect("confirm rebuild");
    assert_eq!(h.m().state.busy, Busy::Restoring);
    let result = h.m().service().restore(&job.key, job.target_id, job.confirm.as_ref());
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Success));

    let s = h.success().clone();
    assert!(s.rebuilt);
    assert!(!s.target_was_rp);
    assert_eq!(s.target_id, s1);
    assert_eq!(s.new_restore_point_id, None);
    assert_eq!(s.bound_rp_id, None);
    assert!(!s.can_undo_restore());
    assert_eq!(s.existing_rp_id, Some(rp1));
    assert_eq!(s.view_rp_id(), Some(rp1));
    assert!(s.demoted_ids.is_empty());
    assert_eq!(h.read_save(&Harness::key()), small_save(1), "file rebuilt");
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp1));
    assert!(data.deleted.is_empty());
    assert_eq!(data.active.len(), 2);
    assert_eq!(h.m().state.toast, None);

    // 查看还原点 -> the preserved existing RP.
    assert!(h.mm().success_view_rp());
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));

    // Second rebuild: no 撤销还原 button; begin_undo_restore refuses.
    h.remove_save(&Harness::key());
    assert!(h.mm().reload());
    assert!(matches!(h.run_restore(s1), RestoreFinish::Success));
    assert!(h.success().rebuilt);
    assert_eq!(h.success().bound_rp_id, None);
    assert!(h.mm().begin_undo_restore().is_none());
    assert_eq!(h.m().state.busy, Busy::Idle);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert!(t.text.contains("没有可撤销的还原"), "toast: {}", t.text);
    // Still on the success page; 完成 goes back to All and selects the target.
    assert!(matches!(h.m().state.inspector, Inspector::Success(_)));
    assert!(h.mm().success_done());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.selected_id, Some(s1));
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp1));
    assert_eq!(data.active.len(), 2);
}

#[test]
fn undo_restore_success_rebinds_and_can_toggle_again() {
    let mut h = Harness::with_profile("undo-restore");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    let _s3 = h.model_save(3, false);

    assert!(matches!(h.run_restore(s1), RestoreFinish::Success));
    let rp2 = h.success().bound_rp_id.expect("first bound RP");
    assert_eq!(h.read_save(&Harness::key()), small_save(1));

    // begin_undo_restore: job bound to rp2, Success page stays, Busy phase set.
    let job = h.mm().begin_undo_restore().expect("begin undo restore");
    assert_eq!(h.m().state.busy, Busy::UndoingRestore);
    assert!(matches!(h.m().state.inspector, Inspector::Success(_)));
    assert!(job.is_undo());
    assert!(job.from_undo);
    assert_eq!(job.bound_rp_id(), Some(rp2));
    assert_eq!(job.target_id, rp2);
    assert_eq!(job.confirm, None);
    assert_eq!(job.mode, RestoreMode::Undo { bound_rp_id: rp2 });
    // A second write while undoing is rejected.
    assert!(h.mm().begin_undo_restore().is_none());
    assert!(h.mm().begin_restore_preview(s1).is_none());
    assert!(!h.mm().back_to_detail());

    let result = h.m().service().undo_restore(&job.key, rp2, job.confirm.as_ref());
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Success));
    let s = h.success().clone();
    let rp3 = s.new_restore_point_id.expect("new RP after undo");
    assert_ne!(rp3, rp2);
    assert_eq!(s.target_id, rp2, "target is the previously bound RP");
    assert!(s.target_was_rp);
    assert_eq!(s.target_category, "pre_restore");
    assert_eq!(s.bound_rp_id, Some(rp3), "new page rebinds undo");
    assert_eq!(s.demoted_ids, vec![rp2]);
    assert_eq!(s.existing_rp_id, None);
    assert!(!s.rebuilt);
    assert_eq!(h.read_save(&Harness::key()), small_save(3), "back to pre-restore state");
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp3));
    assert!(data.deleted.iter().any(|r| r.id == rp2));

    // Toggle again (redo): target is rp3, new bound rp4; file goes back to v1.
    assert!(matches!(h.run_undo_restore(), RestoreFinish::Success));
    let s = h.success().clone();
    let rp4 = s.new_restore_point_id.expect("new RP after second undo");
    assert_ne!(rp4, rp3);
    assert_eq!(s.target_id, rp3);
    assert_eq!(s.bound_rp_id, Some(rp4));
    assert_eq!(s.demoted_ids, vec![rp3]);
    assert_eq!(h.read_save(&Harness::key()), small_save(1));
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp4));
    let deleted: Vec<i64> = data.deleted.iter().map(|r| r.id).collect();
    assert!(deleted.contains(&rp2));
    assert!(deleted.contains(&rp3));
    assert!(!deleted.contains(&rp4));

    // 完成 after undo: target rp3 is an RP -> recycle selects it (now deleted).
    assert!(h.mm().success_done());
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(rp3));
    assert_eq!(h.m().state.output.restore_point_id, Some(rp4));
}

#[test]
fn success_done_falls_back_to_bound_rp_when_target_is_no_longer_visible() {
    let mut h = Harness::with_profile("done-fallback");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    assert!(matches!(h.run_restore(s1), RestoreFinish::Success));
    let bound = h.success().bound_rp_id.expect("bound RP");

    // The target disappears behind the success page's back (another entry
    // point / external change) and the data is refreshed; the success page
    // stays until 完成.
    h.m().service().delete_snapshot(s1).unwrap();
    assert!(h.mm().reload());
    assert!(h.m().success_state().is_some());
    assert!(!h.visible_ids().contains(&s1));

    // 完成: target is not in the current view -> recycle bin, bound RP selected.
    assert!(h.mm().success_done());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.m().state.output.selected_id, Some(bound));
    assert_eq!(h.m().state.output.restore_point_id, Some(bound));
    assert_eq!(h.m().state.output.items[0].section, ItemSection::RestorePoint);
    assert!(h.visible_ids().contains(&s1), "deleted target is in 已删除");
}

#[test]
fn success_done_keeps_current_view_and_follows_target_to_its_page() {
    let mut h = Harness::with_profile("done-page");
    let mut ids = Vec::new();
    for i in 0..8u32 {
        ids.push(h.model_save(i + 1, false));
    }
    let target = ids[0];
    // Current view: All page 0 with the newest row selected; the restore
    // target (the oldest snapshot) lives on page 1.
    assert_eq!(h.m().state.output.selected_id, Some(ids[7]));
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert!(matches!(h.run_restore(target), RestoreFinish::Success));
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(ids[7]));

    // 完成: target is still in the current view (page 1) -> stay in All,
    // jump to its page and select it (not the recycle fallback).
    assert!(h.mm().success_done());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().state.output.selected_id, Some(target));
    assert_eq!(h.m().state.output.selected_item().unwrap().snapshot.id, target);
    assert!(h.m().state.output.restore_point_id.is_some());
}

// ===========================================================================
// Restore: failure paths
// ===========================================================================

#[test]
fn restore_failure_write_before_commit_reports_real_state_and_retry_works() {
    let mut h = Harness::with_profile("restore-wbc");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let rp1 = h.seed_restore_point(s2);
    // File is v2; rp1 is active.
    let before_bytes = h.read_save(&Harness::key());
    assert_eq!(before_bytes, small_save(2));

    let finish = h.run_restore_inject(s1, || {
        gracevault_core::storage::__test_fail_next_tmp_write();
    });
    assert!(matches!(finish, RestoreFinish::Error));
    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::WriteBeforeCommit));
    assert_eq!(e.target_id, s1);
    assert_eq!(e.target_written, Some(false));
    let rp2 = e.new_rp_id.expect("new RP committed before the failed write");
    assert_ne!(rp2, rp1);
    assert_eq!(e.demoted_ids, vec![rp1]);
    assert!(e.message.contains("目标文件字节未改动"), "message: {}", e.message);
    assert!(e.message.contains("新还原点"), "message: {}", e.message);
    assert!(!e.from_undo);
    assert!(e.retryable, "target is still an active snapshot");
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.toast, None);
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.last_error.as_deref(), Some(e.message.as_str()));

    // Real post-failure state: target bytes unchanged, new RP pinned, old one
    // demoted; the list was reloaded so the UI shows the truth.
    assert_eq!(h.read_save(&Harness::key()), before_bytes);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2));
    assert_eq!(data.deleted.iter().map(|r| r.id).collect::<Vec<_>>(), vec![rp1]);
    assert_eq!(data.active.len(), 2);
    assert!(h.m().record(rp2).is_some());
    assert!(h.m().record(rp1).unwrap().deleted);

    // retry_restore -> fresh preview -> confirm -> succeeds (fault consumed).
    let pj = h.mm().retry_restore().expect("retry preview job");
    assert!(h.confirm().loading);
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    assert!(h.mm().finish_restore_preview(pj, result));
    assert!(h.confirm().can_confirm());
    let job = h.mm().begin_restore_confirm().expect("confirm retry");
    let result = h.m().service().restore(&job.key, job.target_id, job.confirm.as_ref());
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Success));
    let s = h.success().clone();
    let rp3 = s.new_restore_point_id.expect("new RP on retry");
    assert_eq!(s.target_id, s1);
    assert_eq!(s.demoted_ids, vec![rp2]);
    assert_eq!(s.bound_rp_id, Some(rp3));
    assert_eq!(h.read_save(&Harness::key()), small_save(1));
}

#[test]
fn restore_failure_current_unreadable_before_restore_point() {
    let mut h = Harness::with_profile("restore-unreadable");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    // 0-byte current save: preview shows the degraded comparison note, the
    // restore attempt aborts before creating any restore point.
    h.write_save(&Harness::key(), &[]);
    let pj = h.mm().begin_restore_preview(s1).expect("preview");
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    assert!(h.mm().finish_restore_preview(pj, result));
    let c = h.confirm().clone();
    assert!(!c.is_rebuild());
    let preview = c.preview.clone().expect("preview");
    assert!(preview.current.is_none());
    let ce = preview.current_error.clone().expect("current_error");
    assert!(ce.contains("当前存档为空"), "current_error: {ce}");
    assert!(c.can_confirm(), "the confirm button is not blocked by degraded comparison");

    let job = h.mm().begin_restore_confirm().expect("confirm");
    let result = h.m().service().restore(&job.key, job.target_id, job.confirm.as_ref());
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Error));
    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::CurrentUnreadable));
    assert_eq!(e.target_id, s1);
    assert_eq!(e.target_written, Some(false), "service defaults restore errors to not-written");
    assert_eq!(e.new_rp_id, None);
    assert!(e.demoted_ids.is_empty());
    assert!(e.retryable);
    assert!(!e.from_undo);
    assert!(e.message.contains("当前存档为空"), "message: {}", e.message);
    assert!(e.message.contains("未创建还原点"), "message: {}", e.message);
    assert!(!e.message.contains("已保留"), "must not claim the RP was kept");

    // Nothing changed: file still 0 bytes, no RP, no deleted rows.
    assert_eq!(h.read_save(&Harness::key()).len(), 0);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert!(data.restore_point.is_none());
    assert!(data.deleted.is_empty());
    assert_eq!(data.active.len(), 2);
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.toast, None);
}

#[test]
fn restore_failure_blob_missing_aborts_before_restore_point() {
    let mut h = Harness::with_profile("restore-blob");
    let s1 = h.model_save(1, false);
    // Remove s1's blob (it is the only blob so far).
    let blobs_dir = h.vault_dir.join("blobs");
    let blob_files: Vec<PathBuf> = fs::read_dir(&blobs_dir)
        .expect("read blobs dir")
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(blob_files.len(), 1, "one blob after the first save");
    for p in &blob_files {
        fs::remove_file(p).expect("remove blob");
    }
    let _s2 = h.model_save(2, false);
    let before_bytes = h.read_save(&Harness::key());
    assert_eq!(before_bytes, small_save(2));

    // Preview succeeds (it does not read the target bytes); restore fails at
    // target pre-validation with BlobMissing, before any restore point.
    let finish = h.run_restore(s1);
    assert!(matches!(finish, RestoreFinish::Error));
    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::BlobMissing));
    assert_eq!(e.target_id, s1);
    assert_eq!(e.target_written, Some(false), "service defaults restore errors to not-written");
    assert_eq!(e.new_rp_id, None);
    assert!(e.demoted_ids.is_empty());
    assert!(e.retryable, "the row is still active; retrying will re-validate");
    assert!(!e.from_undo);
    assert!(e.message.contains("blob 文件不存在"), "message: {}", e.message);
    assert!(e.message.contains("未创建还原点"), "message: {}", e.message);
    assert_eq!(h.read_save(&Harness::key()), before_bytes);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert!(data.restore_point.is_none());
    assert!(data.deleted.is_empty());
    assert_eq!(data.active.len(), 2);
    assert_eq!(h.m().state.busy, Busy::Idle);
}

#[test]
fn restore_needs_reconfirm_auto_repreviews_then_succeeds() {
    let mut h = Harness::with_profile("restore-reconfirm");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    let before_bytes = h.read_save(&Harness::key());

    let job = h.preview_and_confirm(s1);
    let old_token = job.confirm.clone().expect("confirm token");
    // Change the world after the preview: state_version bumps.
    h.m().service().toggle_star(s3).unwrap();
    let result = h.m().service().restore(&job.key, job.target_id, job.confirm.as_ref());
    let err = result.as_ref().expect_err("stale confirm must be rejected");
    assert_eq!(err.kind, ErrorKind::NeedsReconfirm);
    let finish = h.mm().finish_restore(job, result);
    let pj = match finish {
        RestoreFinish::Repreview(pj) => pj,
        other => panic!("expected Repreview, got {other:?}"),
    };
    assert_eq!(pj.target_id, s1);
    // Inspector is back on Confirm loading; no stale token; info toast.
    assert_eq!(h.m().state.busy, Busy::Idle);
    let c = h.confirm();
    assert!(c.loading);
    assert!(c.preview.is_none());
    assert!(c.confirm.is_none());
    assert!(c.preview_error.is_none());
    assert!(!c.busy);
    assert_eq!(c.target_id, s1);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Info);
    assert!(t.text.contains("确认已失效"), "toast: {}", t.text);
    assert_eq!(t.action, None);
    // The rejected attempt changed nothing.
    assert_eq!(h.read_save(&Harness::key()), before_bytes);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert!(data.restore_point.is_none());
    assert!(data.deleted.is_empty());
    assert!(old_token.state_version < h.m().service().state_version());

    // Run the re-preview job: the new confirm token carries the new version.
    let result = h.m().service().preview_restore(&pj.key, pj.target_id);
    assert!(h.mm().finish_restore_preview(pj, result));
    let c = h.confirm().clone();
    assert!(c.can_confirm());
    let token = c.confirm.clone().expect("new confirm token");
    assert_eq!(token.state_version, h.m().service().state_version());
    assert_ne!(token.state_version, old_token.state_version);
    assert!(token.target_exists);

    // Re-confirm succeeds.
    let job = h.mm().begin_restore_confirm().expect("re-confirm");
    let result = h.m().service().restore(&job.key, job.target_id, job.confirm.as_ref());
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Success));
    assert_eq!(h.success().target_id, s1);
    assert_eq!(h.read_save(&Harness::key()), small_save(1));
}

#[test]
fn restore_outcome_uncertain_reloads_and_keeps_error() {
    let mut h = Harness::with_profile("restore-uncertain");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let rp1 = h.seed_restore_point(s2);
    let before_bytes = h.read_save(&Harness::key());
    assert_eq!(before_bytes, small_save(2));

    let finish = h.run_restore_inject(s1, || {
        gracevault_core::storage::__test_fail_next_commit_report();
        gracevault_core::storage::__test_fail_next_commit_probe();
    });
    assert!(matches!(finish, RestoreFinish::Error));
    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::OutcomeUncertain));
    assert_eq!(e.target_id, s1);
    assert_eq!(e.target_written, Some(false));
    assert_eq!(e.new_rp_id, None, "unknown: the RP id is not asserted");
    assert!(e.demoted_ids.is_empty());
    assert!(!e.retryable, "never auto-retry an uncertain outcome");
    assert!(!e.from_undo);
    assert!(e.message.contains("提交结果不确定"), "message: {}", e.message);
    assert!(e.message.contains("可能已落盘"), "message: {}", e.message);
    assert!(
        e.message.contains("请刷新") || e.message.contains("重新打开"),
        "message: {}",
        e.message
    );
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.toast, None, "no automatic retry / no undo toast");
    assert_eq!(h.m().state.last_error.as_deref(), Some(e.message.as_str()));
    assert!(matches!(h.m().state.inspector, Inspector::Error(_)));

    // Data was reloaded: the RP transaction actually landed (new RP pinned,
    // old RP demoted) while the target bytes are untouched.
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    let rp2 = data.restore_point.expect("landed RP visible after reload");
    assert_ne!(rp2.id, rp1);
    assert_eq!(rp2.category, "pre_restore");
    assert!(data.deleted.iter().any(|r| r.id == rp1));
    assert!(h.m().record(rp2.id).is_some(), "model reloaded the landed RP");
    assert!(h.m().record(rp1).unwrap().deleted);
    assert_eq!(h.read_save(&Harness::key()), before_bytes);
    // No automatic preview/retry was started.
    assert!(h.m().confirm_state().is_none());
    assert!(h.m().state.toast.is_none());
}

#[test]
fn undo_restore_stale_shows_error_without_fallback_to_current_pin() {
    let mut h = Harness::with_profile("undo-stale");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    assert!(matches!(h.run_restore(s1), RestoreFinish::Success));
    let bound = h.success().bound_rp_id.expect("bound RP");
    assert_eq!(h.read_save(&Harness::key()), small_save(1));

    // Replace the active restore point behind the success page's back: rp_new
    // is now pinned and holds v1; `bound` is demoted. The file is v3.
    let out = h
        .m()
        .service()
        .restore(&Harness::key(), s3, None)
        .expect("replace RP");
    let rp_new = out.new_restore_point.expect("new RP").id;
    assert_ne!(rp_new, bound);
    assert_eq!(h.read_save(&Harness::key()), small_save(3));
    let file_before_undo = h.read_save(&Harness::key());

    let job = h.mm().begin_undo_restore().expect("begin undo");
    assert_eq!(job.bound_rp_id(), Some(bound));
    let result = h.m().service().undo_restore(&job.key, bound, job.confirm.as_ref());
    let err = result.as_ref().expect_err("stale bound RP must be rejected");
    assert_eq!(err.kind, ErrorKind::UndoStale);
    assert!(matches!(h.mm().finish_restore(job, result), RestoreFinish::Error));

    let e = h.error().clone();
    assert_eq!(e.kind, Some(ErrorKind::UndoStale));
    assert!(e.from_undo);
    assert!(!e.retryable);
    assert_eq!(e.target_id, bound);
    assert_eq!(e.target_written, Some(false), "service defaults restore errors to not-written");
    assert_eq!(e.new_rp_id, None);
    assert!(e.demoted_ids.is_empty());
    assert!(e.suggests_recycle());
    assert!(e.message.contains("还原点已变化，请到回收站选择"), "message: {}", e.message);
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.toast, None);
    assert_eq!(h.m().state.last_error.as_deref(), Some(e.message.as_str()));

    // No fallback: the file was NOT restored to the current pin (rp_new).
    assert_eq!(h.read_save(&Harness::key()), file_before_undo);
    // Data reloaded: rp_new is the active RP, `bound` is in 已删除.
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp_new));
    assert!(data.deleted.iter().any(|r| r.id == bound));
    assert!(h.m().record(rp_new).is_some());
    assert!(h.m().record(bound).unwrap().deleted);

    // 去回收站: switch to recycle, inspector back to Detail, pin visible.
    assert!(h.mm().go_to_recycle());
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.output.restore_point_id, Some(rp_new));
    assert_eq!(h.m().state.output.selected_id, Some(rp_new));
    assert!(h.visible_ids().contains(&bound));
}

// ===========================================================================
// Delete / undo delete / rescue / purge
// ===========================================================================

#[test]
fn delete_moves_to_recycle_selects_next_and_undo_restores_view() {
    let mut h = Harness::with_profile("delete");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    let s4 = h.model_save(4, false);
    h.mm().set_type_filter(TypeFilter::Manual);
    h.mm().set_query("手动");
    assert!(h.mm().select(s3));
    let prev = UiViewSnapshot::from_view(&h.m().state.view);
    assert_eq!(prev.page, 0);
    assert_eq!(prev.selected_id, Some(s3));

    assert!(h.mm().delete_snapshot(s3));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::Manual);
    assert_eq!(h.m().state.view.query, "手动");
    assert_eq!(h.m().state.output.page_info.page, 0);
    // Next row after s3 in [s4, s3, s2, s1] is s2.
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.visible_ids(), vec![s4, s2, s1]);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(h.m().state.note_editing.is_none());
    assert!(h.m().state.lightbox.is_none());
    // Data: s3 moved to recycle bin 已删除, not purged.
    assert_eq!(h.active_ids(), vec![s4, s2, s1]);
    assert_eq!(h.deleted_ids(), vec![s3]);
    let rec = h.m().record(s3).expect("deleted row still known").clone();
    assert!(rec.deleted);
    assert!(rec.deleted_at > 0);
    assert_eq!(h.m().state.output.counts.sidebar.all, 3);
    assert_eq!(h.m().state.output.counts.sidebar.recycle, 1);
    assert_eq!(h.m().state.output.title_count, 3);

    // Toast + undo binding.
    let t = h.toast().clone();
    assert_eq!(t.text, "已删除存档");
    assert_eq!(t.action, Some(ToastAction::UndoDelete(s3)));
    assert_eq!(t.action.unwrap().label(), "撤销");
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().toast_action(), Some(ToastAction::UndoDelete(s3)));
    let undo = h.m().state.undo_delete.clone().expect("undo_delete");
    assert_eq!(undo.id, s3);
    assert_eq!(undo.prev, prev);
    assert!(!undo.was_rp);
    assert_eq!(h.m().state.undo_save, None);

    // Undo from toast: back to the pre-delete view + selection.
    assert!(h.mm().perform_toast_action(ToastAction::UndoDelete(s3)));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::Manual);
    assert_eq!(h.m().state.view.query, "手动");
    assert_eq!(h.m().state.output.selected_id, Some(s3));
    assert_eq!(h.visible_ids(), vec![s4, s3, s2, s1]);
    assert_eq!(h.active_ids(), vec![s4, s3, s2, s1]);
    assert!(h.deleted_ids().is_empty());
    assert!(!h.m().record(s3).unwrap().deleted);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.undo_save, None);
    let t = h.toast().clone();
    assert_eq!(t.text, "已撤销删除");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().state.output.counts.sidebar.recycle, 0);
}

#[test]
fn delete_last_item_selects_previous_page_last_and_undo_returns_to_page() {
    let mut h = Harness::with_profile("delete-last");
    let mut ids = Vec::new();
    for i in 0..7u32 {
        ids.push(h.model_save(i + 1, false));
    }
    // Page 1 holds only ids[0] (the oldest); select it and delete it.
    assert!(h.mm().set_page(1));
    assert_eq!(h.visible_ids(), vec![ids[0]]);
    assert_eq!(h.m().state.output.selected_id, Some(ids[0]));
    assert!(h.mm().delete_selected());
    assert_eq!(h.m().state.output.page_info.page, 0, "empty page clamps to previous");
    assert_eq!(h.m().state.output.items.len(), 6);
    assert_eq!(h.m().state.output.selected_id, Some(ids[1]), "last row of previous page");
    assert_eq!(h.visible_ids(), vec![ids[6], ids[5], ids[4], ids[3], ids[2], ids[1]]);
    assert_eq!(h.toast().text, "已删除存档");
    assert_eq!(h.m().toast_action(), Some(ToastAction::UndoDelete(ids[0])));

    // Undo: the pre-delete view (page 1, selected ids[0]) is restored.
    assert!(h.mm().undo_delete_from_toast(ids[0]));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.visible_ids(), vec![ids[0]]);
    assert_eq!(h.m().state.output.selected_id, Some(ids[0]));
    assert_eq!(h.toast().text, "已撤销删除");
    assert_eq!(h.active_ids().len(), 7);
}

#[test]
fn delete_restore_point_and_undo_promotes_back_to_pin() {
    let mut h = Harness::with_profile("delete-rp");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    let rp = h.seed_restore_point(s2);
    // Put s3 in the recycle bin so deleting the RP has a "next" row.
    assert!(h.mm().delete_snapshot(s3));
    assert_eq!(h.deleted_ids(), vec![s3]);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.visible_ids(), vec![rp, s3]);
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    let prev = UiViewSnapshot::from_view(&h.m().state.view);

    assert!(h.mm().delete_selected());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.toast().text, "已删除还原点");
    assert_eq!(h.m().toast_action(), Some(ToastAction::UndoDelete(rp)));
    let undo = h.m().state.undo_delete.clone().expect("undo_delete");
    assert_eq!(undo.id, rp);
    assert!(undo.was_rp);
    assert_eq!(undo.prev, prev);
    // The RP is now a deleted row; no active restore point remains. The row
    // stays in the recycle list (now in 已删除, newest deleted first), so the
    // reducer's after_removal keeps the selection on it.
    assert!(!h.m().state.output.has_restore_point);
    assert_eq!(h.m().state.output.restore_point_id, None);
    assert_eq!(h.visible_ids(), vec![rp, s3]);
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    assert_eq!(h.m().state.output.items[0].section, ItemSection::Deleted);
    assert!(h.m().state.output.items[0].snapshot.deleted);
    assert!(h.m().record(rp).unwrap().deleted);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert!(data.restore_point.is_none());
    let deleted: Vec<i64> = data.deleted.iter().map(|r| r.id).collect();
    assert!(deleted.contains(&rp));
    assert!(deleted.contains(&s3));

    // Undo: slot is free -> the RP is promoted back to the pinned restore point.
    assert!(h.mm().undo_delete_from_toast(rp));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.toast().text, "已撤销删除");
    assert_eq!(h.toast().action, None);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.visible_ids(), vec![rp, s3]);
    assert_eq!(h.m().state.output.selected_id, Some(rp));
    assert_eq!(h.m().state.output.items[0].section, ItemSection::RestorePoint);
    assert!(h.m().state.output.has_restore_point);
    assert_eq!(h.m().state.output.restore_point_id, Some(rp));
    let rec = h.m().record(rp).unwrap();
    assert!(!rec.deleted);
    assert_eq!(rec.category, "pre_restore");
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp));
    assert_eq!(data.deleted.iter().map(|r| r.id).collect::<Vec<_>>(), vec![s3]);
}

#[test]
fn undo_delete_converted_when_a_new_rp_occupies_the_slot() {
    let mut h = Harness::with_profile("undo-delete-convert");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    let rp1 = h.seed_restore_point(s2);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert!(h.mm().delete_selected());
    assert_eq!(h.m().state.undo_delete.as_ref().map(|u| u.id), Some(rp1));
    assert_eq!(h.m().state.output.restore_point_id, None);

    // A newer RP takes the pinned slot (created out-of-band, e.g. another entry
    // point); the undo toast is still live.
    let out = h
        .m()
        .service()
        .restore(&Harness::key(), s3, None)
        .expect("new RP takes the slot");
    let rp2 = out.new_restore_point.expect("rp2").id;
    assert_ne!(rp2, rp1);

    assert!(h.mm().undo_delete_from_toast(rp1));
    assert_eq!(h.m().state.busy, Busy::Idle);
    // Converted to a manual snapshot; All/All/clear/page 0, selected rp1.
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    let rec = h.m().record(rp1).expect("converted record").clone();
    assert!(!rec.deleted);
    assert_eq!(rec.category, "manual");
    assert!(!rec.starred);
    assert_eq!(rec.title, "还原前自动保护");
    assert!(h.active_ids().contains(&rp1));
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2), "still one pin");
    assert!(data.deleted.is_empty());
    assert_eq!(h.m().state.undo_delete, None);
    // Toast: converted wording + 查看 action.
    let t = h.toast().clone();
    assert_eq!(t.text, "已恢复为普通存档（已有新的还原点）");
    assert_eq!(t.action, Some(ToastAction::ViewSaved(rp1)));
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().toast_action(), Some(ToastAction::ViewSaved(rp1)));

    // 查看 -> All selected rp1, toast consumed.
    assert!(h.mm().perform_toast_action(ToastAction::ViewSaved(rp1)));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert_eq!(h.m().state.toast, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
}

#[test]
fn delete_failure_reloads_and_toasts_error() {
    let mut h = Harness::with_profile("delete-fail");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    // Deleted behind the model's back: the model still believes s1 is active.
    h.m().service().delete_snapshot(s1).unwrap();
    assert!(!h.mm().delete_snapshot(s1));
    assert_eq!(h.m().state.busy, Busy::Idle);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert!(t.text.contains("已在回收站中"), "toast: {}", t.text);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.undo_save, None);
    // Reload happened: s1 is now shown in the recycle bin, s2 stays selected.
    assert!(h.m().record(s1).unwrap().deleted);
    assert_eq!(h.deleted_ids(), vec![s1]);
    assert_eq!(h.active_ids(), vec![s2]);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert!(h.visible_ids() == vec![s2]);
}

#[test]
fn rescue_normal_keeps_recycle_selects_next_and_view_saved_action() {
    let mut h = Harness::with_profile("rescue");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    assert!(h.mm().delete_snapshot(s3));
    assert!(h.mm().delete_snapshot(s2));
    // Both deleted at the same fake-clock second: ordering is deleted_at DESC,
    // id DESC -> [s3, s2] (s3 has the larger id).
    assert_eq!(h.deleted_ids(), vec![s3, s2]);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.visible_ids(), vec![s3, s2]);
    assert_eq!(h.m().state.output.selected_id, Some(s3));

    assert!(h.mm().rescue_selected());
    assert_eq!(h.m().state.busy, Busy::Idle);
    // Stays in the recycle bin and selects the next row (s2).
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.visible_ids(), vec![s2]);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.deleted_ids(), vec![s2]);
    assert!(h.active_ids().contains(&s3));
    assert!(!h.m().record(s3).unwrap().deleted);
    assert_eq!(h.m().state.undo_delete, None);
    // Toast + 查看.
    let t = h.toast().clone();
    assert_eq!(t.text, "已恢复到「全部存档」");
    assert_eq!(t.action, Some(ToastAction::ViewSaved(s3)));
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().toast_action(), Some(ToastAction::ViewSaved(s3)));

    // 查看 -> All, select the rescued snapshot, toast consumed.
    assert!(h.mm().perform_toast_action(ToastAction::ViewSaved(s3)));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.selected_id, Some(s3));
    assert_eq!(h.m().state.toast, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert!(h.visible_ids().contains(&s3));

    // A non-deleted row cannot be rescued.
    assert!(!h.mm().rescue_snapshot(s3));
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("只能恢复回收站中的存档"));
    assert!(h.m().record(s3).is_some());
    let _ = s1;
}

#[test]
fn rescue_old_restore_point_converts_to_manual_and_is_viewable() {
    let mut h = Harness::with_profile("rescue-rp");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let rp1 = h.seed_restore_point(s2);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.visible_ids(), vec![rp1]);
    assert!(h.mm().delete_selected());
    assert_eq!(h.deleted_ids(), vec![rp1]);
    assert!(h.m().state.output.restore_point_id.is_none());
    // The RP row is still visible in 已删除, so selection stays on it.
    assert_eq!(h.visible_ids(), vec![rp1]);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert_eq!(h.m().state.output.items[0].section, ItemSection::Deleted);

    // Rescue the selected (deleted) old RP: the service always converts it to
    // manual. The deleted RP row stayed selected in the recycle bin.
    assert!(h.mm().rescue_selected());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.empty_reason(), Some(EmptyReason::EmptyRecycle));
    assert_eq!(h.m().state.output.selected_id, None);
    let rec = h.m().record(rp1).expect("converted row").clone();
    assert!(!rec.deleted);
    assert_eq!(rec.category, "manual");
    assert_eq!(rec.seq_num, 0, "old RP converted to manual keeps seq 0");
    assert!(!rec.starred);
    let data = h.m().service().snapshot_data(&Harness::key()).unwrap();
    assert!(data.restore_point.is_none(), "no second pin created");
    assert!(data.deleted.is_empty());
    assert!(data.active.iter().any(|r| r.id == rp1));
    let t = h.toast().clone();
    assert_eq!(t.text, "已恢复到「全部存档」");
    assert_eq!(t.action, Some(ToastAction::ViewSaved(rp1)));
    assert_eq!(t.duration_ms, TOAST_ACTION_DURATION_MS);

    // 查看 -> All, the converted manual snapshot is selected and visible.
    assert!(h.mm().perform_toast_action(ToastAction::ViewSaved(rp1)));
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.output.selected_id, Some(rp1));
    assert_eq!(h.m().state.output.selected_item().unwrap().snapshot.category, "manual");
    assert!(h.m().can_toggle_star(rp1), "now an ordinary active snapshot");
    assert!(h.m().can_restore(rp1));
    assert_eq!(h.m().state.toast, None);
}

#[test]
fn rescue_failure_reloads_and_toasts_error() {
    let mut h = Harness::with_profile("rescue-fail");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    assert!(h.mm().delete_snapshot(s1));
    // Rescued behind the model's back.
    h.m().service().rescue_snapshot(s1).unwrap();
    assert!(h.m().is_deleted(s1), "model data is stale");
    assert!(!h.mm().rescue_snapshot(s1));
    assert_eq!(h.m().state.busy, Busy::Idle);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert!(t.text.contains("不在回收站中"), "toast: {}", t.text);
    assert_eq!(h.m().state.undo_delete, None);
    // Reload happened: s1 is active again and no longer in 已删除.
    assert!(!h.m().record(s1).unwrap().deleted);
    assert!(h.deleted_ids().is_empty());
    assert!(h.active_ids().contains(&s1));
}

#[test]
fn undo_save_service_invalid_reports_message_and_keeps_snapshot() {
    let mut h = Harness::with_profile("undo-save-invalid");
    let s1 = h.model_save(1, false);
    assert!(h.m().state.undo_save.is_some());
    // Star the saved snapshot behind the model's back: the service invalidates
    // the save-undo token (a changed snapshot must not be hard-deleted).
    h.m().service().toggle_star(s1).unwrap();
    assert!(!h.mm().perform_undo_save(s1));
    let m = h.m();
    assert_eq!(m.state.busy, Busy::Idle);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert!(t.text.contains("撤销保存失败"), "toast: {}", t.text);
    assert!(t.text.contains("无法撤销保存"), "toast: {}", t.text);
    assert!(t.text.contains("本次未删除任何内容"), "toast: {}", t.text);
    assert_eq!(m.state.undo_save, None);
    assert_eq!(m.state.undo_delete, None);
    assert_eq!(m.state.last_error.as_deref(), Some(t.text.as_str()));
    // Reloaded: the snapshot still exists and carries the star; nothing was
    // hard-deleted and nothing entered the recycle bin.
    let rec = m.record(s1).expect("snapshot kept after invalid undo-save");
    assert!(rec.starred);
    assert!(!rec.deleted);
    assert!(m.service().get_snapshot(s1).is_ok());
    assert!(h.active_ids().contains(&s1));
    assert!(h.deleted_ids().is_empty());
    assert_eq!(m.state.output.selected_id, Some(s1));
}

#[test]
fn undo_delete_service_invalid_reports_message_and_reloads() {
    let mut h = Harness::with_profile("undo-delete-invalid");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    assert!(h.mm().delete_snapshot(s1));
    assert_eq!(h.m().state.undo_delete.as_ref().map(|u| u.id), Some(s1));
    // The deleted row is purged behind the model's back (expiry / another
    // entry point): undo-delete can no longer succeed.
    h.m().service().purge_snapshot(s1).unwrap();
    assert!(!h.mm().undo_delete_from_toast(s1));
    let m = h.m();
    assert_eq!(m.state.busy, Busy::Idle);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert!(t.text.contains("撤销删除失败"), "toast: {}", t.text);
    assert!(t.text.contains("已不存在"), "toast: {}", t.text);
    assert_eq!(m.state.undo_delete, None);
    assert_eq!(m.state.undo_save, None);
    assert!(m.record(s1).is_none());
    assert!(h.deleted_ids().is_empty());
    assert_eq!(m.state.output.selected_id, Some(s2));
    assert_eq!(h.active_ids(), vec![s2]);
}

#[test]
fn purge_confirm_modal_cancel_and_success() {
    let mut h = Harness::with_profile("purge");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    assert!(h.mm().delete_snapshot(s3));
    assert!(h.mm().delete_snapshot(s2));
    assert_eq!(h.deleted_ids(), vec![s3, s2]);
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().state.output.selected_id, Some(s3));
    let s3_rec = h.m().record(s3).unwrap().clone();

    // Modal opens with id/title/time; cancel closes it.
    assert!(h.mm().open_purge_confirm(s3));
    let pc = h.m().state.purge_confirm.clone().expect("purge confirm");
    assert_eq!(pc.id, s3);
    assert_eq!(pc.title, "手动保存");
    assert_eq!(pc.created_at, s3_rec.created_at);
    assert_eq!(pc.deleted_at, s3_rec.deleted_at);
    assert!(!pc.busy);
    assert!(h.mm().cancel_purge_confirm());
    assert!(h.m().state.purge_confirm.is_none());
    assert!(!h.mm().cancel_purge_confirm());
    // Active rows cannot be purged.
    assert!(!h.mm().open_purge_confirm(s1));
    assert!(h.m().state.purge_confirm.is_none());
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("只能彻底删除回收站中的存档"));

    // Confirm -> job -> service -> finish.
    assert!(h.mm().open_purge_confirm(s3));
    let job = h.mm().confirm_purge().expect("purge job");
    assert_eq!(h.m().state.busy, Busy::Purging);
    assert!(h.m().state.purge_confirm.as_ref().unwrap().busy);
    assert_eq!(job.snapshot_id, s3);
    assert!(h.mm().confirm_purge().is_none(), "no double purge");
    assert!(!h.mm().cancel_purge_confirm(), "cannot cancel while purging");
    let result = h.m().service().purge_snapshot(job.snapshot_id);
    assert!(h.mm().finish_purge(job, result));

    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.purge_confirm.is_none());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    // Stays in the recycle bin; the next row (s2) is selected.
    assert_eq!(h.m().state.view.kind, ViewKind::Recycle);
    assert_eq!(h.deleted_ids(), vec![s2]);
    assert_eq!(h.visible_ids(), vec![s2]);
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    // Permanently gone from the model and the service.
    assert!(h.m().record(s3).is_none());
    assert!(h.m().service().get_snapshot(s3).is_err());
    let t = h.toast().clone();
    assert_eq!(t.text, "已彻底删除存档");
    assert_eq!(t.action, None, "permanent delete has no undo");
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(h.m().state.undo_delete, None);
    assert_eq!(h.m().state.undo_save, None);
    assert_eq!(h.m().state.last_error, None);
}

#[test]
fn purge_failure_and_uncertain_refresh_and_toast() {
    // --- stale failure: the row vanished before the service purge -----------
    let mut h = Harness::with_profile("purge-fail");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    assert!(h.mm().delete_snapshot(s2));
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert!(h.mm().open_purge_confirm(s2));
    let job = h.mm().confirm_purge().expect("purge job");
    h.m().service().purge_snapshot(s2).unwrap();
    let result = h.m().service().purge_snapshot(job.snapshot_id);
    assert!(result.is_err());
    assert!(!h.mm().finish_purge(job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.purge_confirm.is_none());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.action, None);
    assert!(t.text.contains("彻底删除失败") || t.text.contains("读取快照"), "toast: {}", t.text);
    // Reloaded: recycle is empty, nothing selected, no record.
    assert!(h.deleted_ids().is_empty());
    assert!(h.m().record(s2).is_none());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);

    // --- OutcomeUncertain: the purge may have landed ------------------------
    let mut h = Harness::with_profile("purge-uncertain");
    let _s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    assert!(h.mm().delete_snapshot(s2));
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert!(h.mm().open_purge_confirm(s2));
    let job = h.mm().confirm_purge().expect("purge job");
    gracevault_core::storage::__test_fail_next_commit_report();
    gracevault_core::storage::__test_fail_next_commit_probe();
    let result = h.m().service().purge_snapshot(job.snapshot_id);
    let err = result.as_ref().expect_err("commit uncertain");
    assert_eq!(err.kind, ErrorKind::OutcomeUncertain);
    assert!(!h.mm().finish_purge(job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.purge_confirm.is_none());
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert!(t.text.contains("结果不确定"), "toast: {}", t.text);
    let banner = h.m().state.banner.clone().expect("persistent uncertainty banner");
    assert_eq!(banner.tone, BannerTone::Error);
    assert_eq!(banner.title, "彻底删除结果不确定");
    assert!(banner.message.contains("可能已落盘"), "banner: {}", banner.message);
    // Reloaded: the purge actually landed -> row gone, recycle empty.
    assert!(h.deleted_ids().is_empty());
    assert!(h.m().record(s2).is_none());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);
}

// ===========================================================================
// Settings v0
// ===========================================================================

#[test]
fn settings_open_dirty_discard_and_cancel() {
    let mut h = Harness::with_profile("settings-discard");
    assert!(h.mm().open_settings());
    {
        let modal = h.m().state.settings_modal.as_ref().expect("modal");
        assert!(modal.draft.auto_backup_enabled);
        assert!(modal.initial_auto_backup);
        assert!(!modal.is_dirty());
        assert!(modal.errors.is_empty());
        assert!(modal.preview.is_some());
        assert!(modal.confirm_prune.is_none());
        assert!(!modal.busy);
        assert!(!modal.confirm_discard);
    }
    assert!(!h.m().is_settings_dirty());
    // Not dirty -> closes immediately.
    assert!(h.mm().close_settings());
    assert!(h.m().state.settings_modal.is_none());
    assert!(!h.mm().close_settings());

    // Dirty -> close asks for confirmation and keeps the modal open.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.m().is_settings_dirty());
    assert!(h.m().state.settings_modal.as_ref().unwrap().is_dirty());
    assert!(!h.mm().close_settings());
    {
        let modal = h.m().state.settings_modal.as_ref().expect("still open");
        assert!(modal.confirm_discard);
        assert!(modal.is_dirty());
        assert_eq!(modal.draft.auto_backup_enabled, false);
    }
    // "留在设置" cancels the discard prompt.
    assert!(h.mm().cancel_discard_settings());
    assert!(!h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    // Explicit confirm discards the draft and closes; nothing was saved.
    assert!(h.mm().force_close_settings());
    assert!(h.m().state.settings_modal.is_none());
    assert!(h.m().state.settings.auto_backup_enabled);
    assert!(h.m().service().settings().unwrap().auto_backup_enabled);
    assert_eq!(h.m().state.busy, Busy::Idle);

    // Toggling back to the initial value clears dirty -> close without prompt.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.mm().set_auto_backup_draft(true));
    assert!(!h.m().is_settings_dirty());
    assert!(h.mm().close_settings());
    assert!(h.m().state.settings_modal.is_none());

    // No modal: all settings actions are harmless.
    assert!(!h.mm().set_auto_backup_draft(false));
    assert!(!h.mm().close_settings());
    assert!(!h.mm().force_close_settings());
    assert!(!h.mm().cancel_settings_prune());
    assert!(h.mm().settings_preview().is_none());
    assert!(matches!(h.mm().save_settings(), SettingsSaveOutcome::NoModal));
    assert!(matches!(h.mm().confirm_settings_prune(), SettingsSaveOutcome::NoModal));
}

#[test]
fn settings_save_updates_settings_and_toast() {
    let mut h = Harness::with_profile("settings-save");
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    let out = h.mm().save_settings();
    let saved = match out {
        SettingsSaveOutcome::Saved(o) => o,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert!(!saved.settings.auto_backup_enabled);
    assert!(saved.pruned.is_empty());
    assert!(saved.warnings.is_empty());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.settings_modal.is_none());
    assert!(!h.m().state.settings.auto_backup_enabled);
    assert!(!h.m().service().settings().unwrap().auto_backup_enabled);
    assert_eq!(h.m().state.last_error, None);
    let t = h.toast().clone();
    assert_eq!(t.text, "设置已保存");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert!(h.m().state.banner.is_none(), "no warnings -> no banner");

    // Reopen reads the persisted value: clean draft with initial_auto_backup=false.
    assert!(h.mm().open_settings());
    {
        let modal = h.m().state.settings_modal.as_ref().unwrap();
        assert!(!modal.draft.auto_backup_enabled);
        assert!(!modal.initial_auto_backup);
        assert!(!modal.is_dirty());
    }
    assert!(h.mm().force_close_settings());

    // Persisted across a model reopen.
    h.reopen();
    assert!(!h.m().state.settings.auto_backup_enabled);
    assert!(!h.m().service().settings().unwrap().auto_backup_enabled);
    // Only the edited field changes: everything else stays as before.
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.max_keep, 30);
    assert_eq!(cur.interval_minutes, 10);
    assert_eq!(cur.close_behavior, "ask");
    assert_eq!(cur.hotkey_save, "F8");
}

#[test]
fn settings_prune_confirm_flow_and_toast() {
    let mut h = Harness::with_profile("settings-prune");
    // Current settings: max_keep = 3 (no auto rows yet, so nothing is pruned).
    let base = AppSettings {
        max_keep: 3,
        ..AppSettings::default()
    };
    h.m().service().apply_settings(&base, false).expect("set max_keep=3");
    // Seed 5 unstarred auto snapshots: saving settings would prune 2 of them.
    for i in 0..5u32 {
        h.seed_snapshot(
            &Harness::key(),
            "定时备份",
            "auto",
            false,
            &small_save(100 + i),
            None,
        );
    }
    assert!(h.mm().reload());
    assert_eq!(h.active_ids().len(), 5);

    assert!(h.mm().open_settings());
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().preview.as_ref().map(|p| p.total_prune),
        Some(2)
    );
    assert!(h.mm().set_auto_backup_draft(false));

    // First save: needs confirmation, nothing saved.
    let out = h.mm().save_settings();
    let preview = match out {
        SettingsSaveOutcome::NeedsPruneConfirm(p) => p,
        other => panic!("expected NeedsPruneConfirm, got {other:?}"),
    };
    assert_eq!(preview.total_prune, 2);
    assert_eq!(preview.errors, Vec::<String>::new());
    {
        let modal = h.m().state.settings_modal.as_ref().expect("modal stays open");
        assert!(modal.confirm_prune.is_some());
        assert_eq!(modal.confirm_prune.as_ref().unwrap().total_prune, 2);
        assert!(modal.is_dirty());
        assert_eq!(modal.draft.auto_backup_enabled, false);
        assert_eq!(h.m().state.busy, Busy::Idle);
        assert_eq!(h.m().state.toast, None, "nothing saved -> no toast");
        assert_eq!(h.m().state.settings.auto_backup_enabled, true);
        assert_eq!(h.m().state.settings.max_keep, 3, "open_settings synced current settings");
    }
    assert!(h.m().service().settings().unwrap().auto_backup_enabled);
    assert_eq!(h.active_ids().len(), 5, "nothing pruned before confirmation");
    assert!(h.deleted_ids().is_empty());

    // Esc while the prune confirm is showing: cancel the nested confirm only.
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.is_some());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_prune.is_none());
    // Saving again asks again; cancel_settings_prune leaves the modal/draft.
    assert!(matches!(h.mm().save_settings(), SettingsSaveOutcome::NeedsPruneConfirm(_)));
    assert!(h.mm().cancel_settings_prune());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_prune.is_none());
    assert!(h.m().state.settings_modal.as_ref().unwrap().is_dirty());
    assert!(matches!(h.mm().save_settings(), SettingsSaveOutcome::NeedsPruneConfirm(_)));

    // Confirm: apply_settings(draft, true), then prune; toast includes count.
    let out = h.mm().confirm_settings_prune();
    let saved = match out {
        SettingsSaveOutcome::Saved(o) => o,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(saved.pruned.len(), 1);
    assert_eq!(saved.pruned[0].removed, 2);
    assert_eq!(saved.pruned[0].key, Harness::key());
    assert!(saved.warnings.is_empty());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.settings_modal.is_none());
    assert!(!h.m().state.settings.auto_backup_enabled);
    assert_eq!(h.m().state.settings.max_keep, 3);
    let cur = h.m().service().settings().unwrap();
    assert!(!cur.auto_backup_enabled);
    assert_eq!(cur.max_keep, 3);
    let t = h.toast().clone();
    assert_eq!(t.text, "设置已保存，并清理 2 条旧自动存档");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    // 2 unstarred auto rows were hard-deleted (not moved to the recycle bin).
    assert_eq!(h.active_ids().len(), 3);
    assert!(h.deleted_ids().is_empty(), "pruned rows never enter recycle bin");
    let autos = h
        .m()
        .state
        .view_inputs
        .active
        .iter()
        .filter(|s| s.category == "auto")
        .count();
    assert_eq!(autos, 3);
    assert_eq!(h.m().state.output.counts.sidebar.all, 3);
    assert_eq!(h.m().state.profiles.len(), 1);
    assert!(h.m().state.banner.is_none());
}

#[test]
fn settings_invalid_draft_keeps_modal_and_errors() {
    let mut h = Harness::with_profile("settings-invalid");
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    h.mm()
        .state
        .settings_modal
        .as_mut()
        .unwrap()
        .draft
        .max_keep = 0;

    let out = h.mm().save_settings();
    let err = match out {
        SettingsSaveOutcome::Failed(e) => e,
        other => panic!("expected Failed, got {other:?}"),
    };
    assert_eq!(err.kind, ErrorKind::SettingsInvalid);
    assert!(err.message.contains("最多保留"), "message: {}", err.message);
    assert_eq!(h.m().state.busy, Busy::Idle);
    let modal = h.m().state.settings_modal.as_ref().expect("modal stays open");
    assert!(!modal.busy);
    assert!(!modal.errors.is_empty());
    assert!(modal.errors.iter().any(|e| e.contains("最多保留")), "errors: {:?}", modal.errors);
    assert_eq!(modal.draft.auto_backup_enabled, false, "draft preserved");
    assert_eq!(modal.draft.max_keep, 0);
    assert!(modal.confirm_prune.is_none());
    assert_eq!(h.m().state.settings.max_keep, 30, "current settings unchanged");
    assert_eq!(h.m().state.settings.auto_backup_enabled, true);
    assert_eq!(h.m().service().settings().unwrap().max_keep, 30);
    assert_eq!(h.m().state.toast, None, "modal shows the inline error; no toast");
    assert_eq!(h.m().state.last_error.as_deref(), Some(err.message.as_str()));

    // Fixing the draft clears the error on the next save and succeeds.
    h.mm()
        .state
        .settings_modal
        .as_mut()
        .unwrap()
        .draft
        .max_keep = 30;
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Saved(_)));
    assert!(h.m().state.settings_modal.is_none());
    assert!(!h.m().state.settings.auto_backup_enabled);
    assert_eq!(h.m().state.settings.max_keep, 30);
    assert_eq!(h.toast().text, "设置已保存");
}

// ===========================================================================
// Toast lifecycle
// ===========================================================================

#[test]
fn toast_tokens_dismiss_and_replace_clears_undo() {
    let mut h = Harness::with_profile("toast");
    let s1 = h.model_save(1, false);
    let t1 = h.toast().clone();
    assert_eq!(t1.action, Some(ToastAction::UndoSave(s1)));
    assert_eq!(t1.duration_ms, TOAST_ACTION_DURATION_MS);
    assert!(h.m().state.undo_save.is_some());

    // Wrong/stale token does nothing.
    assert!(!h.mm().dismiss_toast(t1.token.wrapping_add(100)));
    assert!(h.m().state.toast.is_some());
    assert!(h.m().state.undo_save.is_some());

    // Matching token dismisses the toast and its undo record.
    assert!(h.mm().dismiss_toast(t1.token));
    assert!(h.m().state.toast.is_none());
    assert!(h.m().state.undo_save.is_none());
    assert!(h.m().state.undo_delete.is_none());
    assert!(!h.mm().dismiss_toast(t1.token), "second dismiss is a no-op");
    // After dismissal the undo action is no longer available.
    assert!(!h.mm().perform_undo_save(s1));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert!(t.text.contains("撤销保存已失效"), "toast: {}", t.text);
    assert!(h.m().service().get_snapshot(s1).is_ok(), "snapshot was not deleted");
    assert!(h.mm().dismiss_toast(t.token));

    // Normal (action-less) toast: 2.6 s, no undo binding.
    assert!(h.mm().toggle_star(s1));
    let t2 = h.toast().clone();
    assert_eq!(t2.text, "已收藏这个时刻");
    assert_eq!(t2.action, None);
    assert_eq!(t2.duration_ms, TOAST_DURATION_MS);
    assert_ne!(t2.token, t1.token);
    assert!(h.m().state.undo_save.is_none());
    // Old token cannot dismiss the new toast.
    assert!(!h.mm().dismiss_toast(t1.token));
    assert_eq!(h.m().state.toast.as_ref().map(|t| t.token), Some(t2.token));

    // A new save replaces the old toast + undo binding.
    h.clock.advance_millis(1500);
    let job = h.mm().begin_save(false).unwrap();
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    let s2 = h.m().selected_id().unwrap();
    let t3 = h.toast().clone();
    assert_eq!(t3.action, Some(ToastAction::UndoSave(s2)));
    assert!(t3.token != t2.token);
    assert_eq!(h.m().state.undo_save.as_ref().map(|u| u.id), Some(s2));
    // Another toast (star) replaces it and clears the undo binding.
    assert!(h.mm().toggle_star(s2));
    let t4 = h.toast().clone();
    assert_eq!(t4.text, "已收藏这个时刻");
    assert_eq!(t4.action, None);
    assert_eq!(t4.duration_ms, TOAST_DURATION_MS);
    assert!(h.m().state.undo_save.is_none());
    assert!(!h.mm().dismiss_toast(t3.token), "replaced toast token is stale");
    assert_eq!(h.m().state.toast.as_ref().map(|t| t.token), Some(t4.token));
    assert!(!h.mm().perform_undo_save(s2), "undo binding was replaced");
    assert!(h.m().service().get_snapshot(s2).is_ok());

    // clear_toast clears the current toast + any undo record.
    assert!(h.mm().clear_toast());
    assert!(h.m().state.toast.is_none());
    assert!(!h.mm().clear_toast());
}

// ===========================================================================
// Refresh / profiles / reload failure / warnings
// ===========================================================================

#[test]
fn refresh_preserves_selection_and_keeps_vault_only_profile() {
    let mut h = Harness::with_profile("refresh");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let s3 = h.model_save(3, false);
    assert!(h.mm().select(s2));
    assert_eq!(h.m().state.output.selected_id, Some(s2));

    // New snapshot appears (background save): refresh must not steal selection.
    h.clock.advance_millis(1500);
    h.write_save(&Harness::key(), &small_save(9));
    let s4 = h
        .m()
        .service()
        .save_current(&Harness::key(), false)
        .expect("background save")
        .snapshot
        .id;
    assert!(h.mm().refresh());
    assert_eq!(h.m().state.profiles.len(), 1);
    assert_eq!(h.m().state.output.selected_id, Some(s2), "selection preserved");
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.active_ids().len(), 4);
    assert!(h.active_ids().contains(&s4));
    assert!(h.active_ids().contains(&s1));
    assert_eq!(h.m().state.output.page_info.page, 0);

    // The save file disappears: the identity stays selectable as vault-only.
    h.remove_save(&Harness::key());
    assert!(h.mm().refresh());
    assert_eq!(h.m().state.profiles.len(), 1, "vault-only profile is kept");
    assert!(!h.m().state.profiles[0].on_disk);
    assert!(h.m().state.active_profile.is_some());
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.m().state.output.selected_id, Some(s2), "selection still preserved");
    assert_eq!(h.active_ids().len(), 4);
    assert!(!h.m().state.output.is_empty());
    assert!(h.m().state.banner.is_none(), "vault-only refresh is not an error");
    let _ = s3;
}

#[test]
fn refresh_falls_back_when_active_profile_disappears() {
    let mut h = Harness::new("refresh-fallback");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    let active_before = h.m().active_key().expect("active at open");
    assert_eq!(h.m().state.profiles.len(), 2);
    let other = if active_before == Harness::key() {
        Harness::key2()
    } else {
        Harness::key()
    };
    // The active profile had no snapshots; remove its file -> it disappears.
    h.remove_save(&active_before);
    assert!(h.mm().refresh());
    assert_eq!(h.m().state.profiles.len(), 1);
    assert_eq!(h.m().state.active_key(), Some(other.clone()));
    assert_eq!(h.m().state.active_profile.as_ref().unwrap().filename, other.filename);
    // View reset to the default for the new profile.
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert!(h.m().state.snapshots.is_empty());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    // The service's fallback notice becomes a persistent banner.
    let banner = h.m().state.banner.clone().expect("fallback notice banner");
    assert!(banner.title.contains("已切换档案"), "banner: {banner:?}");
    assert!(banner.message.contains("已不可用"), "banner: {:?}", banner.message);
    assert_eq!(h.m().state.toast, None);
}

#[test]
fn select_profile_switches_data_and_closes_transient_state() {
    let mut h = Harness::new("select-profile");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert!(h.mm().select_profile(&Harness::key()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    let s1 = h.model_save(1, false);
    assert!(h.mm().begin_note_edit(s1));

    // Switching profile resets the view, data, note editor and feedback.
    // B3/US-53: a note editor was open, so the switch is still performed and
    // an info toast explains that the editor was closed (not silent).
    assert!(h.mm().select_profile(&Harness::key2()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key2()));
    assert_eq!(h.m().state.profiles.len(), 2);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert!(h.m().state.snapshots.is_empty());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);
    assert!(h.m().state.note_editing.is_none());
    assert!(h.m().state.note_error.is_none());
    assert!(h.m().state.undo_save.is_none());
    let explain = h.toast().clone();
    assert_eq!(explain.tone, ToastTone::Info);
    assert!(explain.text.contains("已切换档案"), "toast: {}", explain.text);
    assert!(explain.text.contains("备注编辑已关闭"), "toast: {}", explain.text);
    assert_eq!(explain.action, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.busy, Busy::Idle);

    // Switching back loads that profile's snapshots and selects the newest.
    assert!(h.mm().select_profile(&Harness::key()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.active_ids(), vec![s1]);
    assert_eq!(h.m().state.output.selected_id, Some(s1));

    // Unknown profile: rejected with an error toast, active unchanged.
    let bogus = ProfileKey::new("76561198000000009", "ER9999.sl2");
    assert!(!h.mm().select_profile(&bogus));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(
        h.toast().text.contains("不存在") || h.toast().text.contains("未"),
        "toast: {}",
        h.toast().text
    );
    assert_eq!(h.m().state.busy, Busy::Idle);
}

#[test]
fn reload_failure_sets_banner_and_empty_state_without_panic() {
    let mut h = Harness::with_profile("reload-fail");
    let s1 = h.model_save(1, false);
    let real_active = h.m().state.active_profile.clone().expect("active");
    // Point the model at an identity the service cache does not know: reload
    // fails (NotFound) and must degrade to banner + empty state, not panic.
    h.mm().state.active_profile = Some(SaveProfile {
        steam_id: "76561198000000009".to_string(),
        filename: "ER9999.sl2".to_string(),
        display_name: "原版存档".to_string(),
        full_path: String::new(),
        modified_at: 0,
        is_readonly: false,
        is_active: true,
        on_disk: false,
    });
    assert!(!h.mm().reload());
    assert!(h.m().state.snapshots.is_empty());
    assert!(h.m().state.view_inputs.is_empty());
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    let banner = h.m().state.banner.clone().expect("reload error banner");
    assert_eq!(banner.tone, BannerTone::Error);
    assert_eq!(banner.title, "无法读取存档列表");
    assert!(banner.message.contains("不存在"), "banner: {}", banner.message);
    assert!(h.m().state.last_error.is_some());
    // No panic; dismissing the banner works.
    assert!(h.mm().dismiss_banner());
    assert!(h.m().state.banner.is_none());
    // Recover: the real profile reloads and clears the error banner.
    h.mm().state.active_profile = Some(real_active);
    assert!(h.mm().reload());
    assert_eq!(h.m().state.output.selected_id, Some(s1));
    assert!(!h.m().state.snapshots.is_empty());
    assert!(h.m().state.banner.is_none());
    assert_eq!(h.m().state.last_error, None);
    assert!(h.mm().dismiss_banner() == false);
}

#[test]
fn startup_warnings_from_expired_cleanup_are_surfaced() {
    let mut h = Harness::with_profile("startup-warn");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    assert!(h.mm().delete_snapshot(s1));
    assert_eq!(h.deleted_ids(), vec![s1]);
    // 30 days later: opening the service runs the startup expiry sweep.
    h.clock.advance(30 * DAY);
    h.reopen();
    assert!(
        h.m().state.startup_warnings.iter().any(|w| w.contains("启动清理")),
        "startup_warnings: {:?}",
        h.m().state.startup_warnings
    );
    assert!(h.m().state.startup_warnings.iter().any(|w| w.contains("1 项")));
    let banner = h.m().state.banner.clone().expect("startup banner");
    assert!(
        banner.message.contains("启动清理") || banner.message.contains("已自动清理"),
        "banner: {banner:?}"
    );
    // The expired row is gone; the active snapshot is untouched.
    assert!(h.deleted_ids().is_empty());
    assert!(h.m().record(s1).is_none());
    assert_eq!(h.m().state.output.selected_id, Some(s2));
    assert_eq!(h.active_ids(), vec![s2]);
    assert_eq!(h.m().state.profiles.len(), 1);
    // Warnings were consumed at open; a refresh does not repeat them.
    assert!(h.m().state.runtime_warnings.is_empty());
    assert!(h.mm().refresh());
    assert!(h.m().state.runtime_warnings.is_empty());
}

#[test]
fn jobs_are_send_and_model_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<SaveJob>();
    assert_send::<PreviewJob>();
    assert_send::<RestoreJob>();
    assert_send::<PurgeJob>();
    assert_send::<AppModel>();
    assert_send::<AppState>();
    assert_send::<ToastAction>();
    assert_send::<RestoreFinish>();
    // Real background pattern: the job's cloned data + a cloned AppService run
    // on a worker thread; the result is applied back on the model's thread.
    let mut h = Harness::with_profile("send");
    let s1 = h.model_save(1, false);
    let job = h.preview_and_confirm(s1);
    let svc = h.m().service().clone();
    let key = job.key.clone();
    let target = job.target_id;
    let confirm = job.confirm.clone();
    let handle = std::thread::spawn(move || {
        svc.restore(&key, target, confirm.as_ref())
    });
    let result = handle.join().expect("worker thread");
    assert!(matches!(
        h.mm().finish_restore(job, result),
        RestoreFinish::Success
    ));
    assert_eq!(h.success().target_id, s1);
    assert_eq!(h.read_save(&Harness::key()), small_save(1));
}

#[test]
fn view_navigation_is_blocked_during_active_restore() {
    let mut h = Harness::with_profile("nav-blocked-restore");
    let s1 = h.model_save(1, false);
    let s2 = h.model_save(2, false);
    let _job = h.preview_and_confirm(s1);
    assert_eq!(h.m().state.busy, Busy::Restoring);
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));

    assert!(!h.mm().select(s2));
    assert!(!h.mm().set_view(ViewKind::Recycle));
    assert!(!h.mm().set_type_filter(TypeFilter::Manual));
    assert!(!h.mm().set_query("foo"));
    assert!(!h.mm().clear_search());
    assert!(!h.mm().set_page(1));
    assert!(!h.mm().next_page());
    assert!(!h.mm().prev_page());
    assert!(!h.mm().select_adjacent(1));
    assert!(!h.mm().select_page_edge(false));
    assert!(!h.mm().reveal(s2));
    assert!(!h.mm().reset_empty());
    assert!(!h.mm().show_saved(s2));
    assert!(!h.mm().show_in_recycle(s2));
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));
}
