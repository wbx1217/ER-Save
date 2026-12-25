//! Batch 7 headless controller tests (`gracevault_app::model`).
//!
//! Pure Rust, no GPUI window: every test builds an isolated sandbox under
//! `<crate>/target/test-tmp/b7-model-<tag>-<pid>-<n>` using `FakeClock` and
//! `ServiceConfig::sandbox`. Nothing here touches real user data or registry.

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
        let root = base_tmp().join(format!("b7-model-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0);
        let mut config = ServiceConfig::sandbox(&vault_dir, &save_root);
        config.manual_save_cooldown_ms = 0;
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            config,
            model: None,
        }
    }

    fn with_profile(tag: &str) -> Self {
        let mut h = Self::new(tag);
        h.write_big(&Self::key(), 1);
        h.open();
        h
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    fn remove_save(&self, key: &ProfileKey) {
        let _ = fs::remove_file(self.save_path(key));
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
        seed: u32,
    ) -> SnapshotRecord {
        self.clock.advance(60);
        let bytes = small_save(seed);
        let meta = SaveMetadata {
            char_name: Some("褪色者".to_string()),
            char_level: Some(100 + seed),
            playtime_secs: Some(3600 * (seed + 1)),
            location_name: Some("宁姆格福".to_string()),
            location_aliases: None,
        };
        self.with_vault(|v| {
            v.create_snapshot(
                &key.steam_id,
                &key.filename,
                title,
                category,
                starred,
                &bytes,
                &meta,
                None,
                false,
            )
            .expect("create_snapshot")
            .expect("snapshot created")
        })
    }

    fn seed_restore_point(&self, key: &ProfileKey, seed: u32) -> SnapshotRecord {
        self.clock.advance(60);
        let bytes = small_save(seed);
        let meta = SaveMetadata {
            char_name: Some("褪色者".to_string()),
            char_level: Some(150),
            playtime_secs: Some(7200),
            location_name: Some("王城罗德尔".to_string()),
            location_aliases: None,
        };
        self.with_vault(|v| {
            v.create_restore_point(&key.steam_id, &key.filename, &bytes, &meta)
                .expect("create_restore_point")
        })
    }

    fn soft_delete(&self, id: i64) {
        self.clock.advance(60);
        self.with_vault(|v| v.soft_delete_snapshot(id).expect("soft_delete"));
    }

    #[allow(dead_code)]
    fn advance_days(&self, days: i64) {
        self.clock.advance(days * DAY);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.model = None;
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ===========================================================================
// Slice 1: Re-exports & Keyboard Navigation
// ===========================================================================

#[test]
fn b7_model_reexports_storage_stats_and_restore_delta() {
    let stats = VaultStorageStats::default();
    assert_eq!(stats.total_disk_bytes(), 0);
    let delta = RestoreDelta::default();
    assert!(!delta.is_regression);
}

#[test]
fn b7_keyboard_nav_empty_list_returns_false_without_bumping_revision() {
    let mut h = Harness::with_profile("nav-empty");
    let rev0 = h.m().state.revision;
    assert!(!h.mm().select_adjacent(1));
    assert!(!h.mm().select_adjacent(-1));
    assert!(!h.mm().select_adjacent(0));
    assert!(!h.mm().select_page_edge(true));
    assert!(!h.mm().select_page_edge(false));
    assert_eq!(h.m().state.revision, rev0);
}

#[test]
fn b7_keyboard_nav_crosses_page_boundaries_in_all_view_and_clamps() {
    let mut h = Harness::with_profile("nav-all-pages");
    let key = Harness::key();
    // Seed 8 snapshots => newest first: ids[7], ids[6], ..., ids[0]
    // Page 0: ids[7..=2] (6 items), Page 1: ids[1], ids[0] (2 items)
    let mut ids = Vec::new();
    for i in 0..8u32 {
        let rec = h.seed_snapshot(&key, &format!("快照 {i}"), "manual", false, i + 1);
        ids.push(rec.id);
    }
    h.mm().reload();

    // Initially on page 0, newest (ids[7]) selected.
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().selected_id(), Some(ids[7]));

    // Moving up at very first item clamps and returns false without bumping revision.
    let rev = h.m().state.revision;
    assert!(!h.mm().select_adjacent(-1));
    assert_eq!(h.m().selected_id(), Some(ids[7]));
    assert_eq!(h.m().state.revision, rev);

    // Step down across page 0 (5 steps to reach last item of page 0: ids[2]).
    for expected in [ids[6], ids[5], ids[4], ids[3], ids[2]] {
        assert!(h.mm().select_adjacent(1));
        assert_eq!(h.m().state.output.page_info.page, 0);
        assert_eq!(h.m().selected_id(), Some(expected));
    }

    // Moving down past last item of page 0 advances to page 1, first item (ids[1]).
    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().selected_id(), Some(ids[1]));

    // Move down to very last item (ids[0]).
    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().selected_id(), Some(ids[0]));

    // Moving down at very last item clamps and returns false.
    let rev = h.m().state.revision;
    assert!(!h.mm().select_adjacent(1));
    assert_eq!(h.m().selected_id(), Some(ids[0]));
    assert_eq!(h.m().state.revision, rev);

    // Move up from ids[0] -> ids[1] (still page 1), then up again -> page 0, last item (ids[2]).
    assert!(h.mm().select_adjacent(-1));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().selected_id(), Some(ids[1]));

    assert!(h.mm().select_adjacent(-1));
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().selected_id(), Some(ids[2]));
}

#[test]
fn b7_keyboard_nav_crosses_pages_in_starred_view() {
    let mut h = Harness::with_profile("nav-starred");
    let key = Harness::key();
    let mut starred_ids = Vec::new();
    for i in 0..7u32 {
        let rec = h.seed_snapshot(&key, &format!("收藏 {i}"), "manual", true, i + 1);
        starred_ids.push(rec.id);
    }
    // Add an unstarred snapshot to ensure Starred filtering is respected.
    let _unstarred = h.seed_snapshot(&key, "普通", "manual", false, 99);
    h.mm().reload();
    h.mm().set_view(ViewKind::Starred);

    // Page 0: starred_ids[6..=1], Page 1: starred_ids[0].
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().selected_id(), Some(starred_ids[6]));

    // End jumps to last item of page 0 (starred_ids[1]).
    assert!(h.mm().select_page_edge(false));
    assert_eq!(h.m().selected_id(), Some(starred_ids[1]));
    // Calling End again when already on last item returns false.
    assert!(!h.mm().select_page_edge(false));

    // Down crosses to page 1 (starred_ids[0]).
    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().state.output.page_info.page, 1);
    assert_eq!(h.m().selected_id(), Some(starred_ids[0]));

    // Up returns to page 0 last item (starred_ids[1]), then Home jumps to page 0 first item (starred_ids[6]).
    assert!(h.mm().select_adjacent(-1));
    assert_eq!(h.m().state.output.page_info.page, 0);
    assert_eq!(h.m().selected_id(), Some(starred_ids[1]));

    assert!(h.mm().select_page_edge(true));
    assert_eq!(h.m().selected_id(), Some(starred_ids[6]));
    // Calling Home again when already on first item returns false.
    assert!(!h.mm().select_page_edge(true));
}

#[test]
fn b7_keyboard_nav_linear_in_recycle_and_closes_note_editor() {
    let mut h = Harness::with_profile("nav-recycle");
    let key = Harness::key();
    let rp = h.seed_restore_point(&key, 10);
    let d1 = h.seed_snapshot(&key, "旧删除", "manual", false, 11);
    let d2 = h.seed_snapshot(&key, "新删除", "manual", false, 12);
    h.soft_delete(d1.id);
    h.soft_delete(d2.id);
    h.mm().reload();
    h.mm().set_view(ViewKind::Recycle);

    // Recycle order: pinned RP, then newest deleted (d2), then older deleted (d1).
    assert_eq!(h.m().selected_id(), Some(rp.id));

    // Open inline note editor on RP; moving selection must close it.
    assert!(h.mm().begin_note_edit(rp.id));
    assert_eq!(h.m().state.note_editing, Some(rp.id));

    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().selected_id(), Some(d2.id));
    assert_eq!(h.m().state.note_editing, None);

    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().selected_id(), Some(d1.id));
    assert!(!h.mm().select_adjacent(1));

    // Home jumps back to RP; End jumps to d1.
    assert!(h.mm().select_page_edge(true));
    assert_eq!(h.m().selected_id(), Some(rp.id));
    assert!(h.mm().select_page_edge(false));
    assert_eq!(h.m().selected_id(), Some(d1.id));
}

// ===========================================================================
// Slice 2: Context Menu State & Action Eligibility Matrix
// ===========================================================================

#[test]
fn b7_context_menu_open_selects_target_and_close_clears() {
    let mut h = Harness::with_profile("ctx-open-close");
    let key = Harness::key();
    let s1 = h.seed_snapshot(&key, "较早", "manual", false, 1);
    let s2 = h.seed_snapshot(&key, "最新", "manual", false, 2);
    h.mm().reload();

    // Initially s2 is selected and no context menu is open.
    assert_eq!(h.m().selected_id(), Some(s2.id));
    assert_eq!(h.m().state.context_menu, None);

    // Right-clicking unselected visible row s1 selects s1 and opens menu at (x, y).
    let rev0 = h.m().state.revision;
    assert!(h.mm().open_context_menu(s1.id, 320, 180));
    assert_eq!(h.m().selected_id(), Some(s1.id));
    assert_eq!(
        h.m().state.context_menu,
        Some(ContextMenuState {
            snapshot_id: s1.id,
            x_px: 320,
            y_px: 180,
        })
    );
    assert!(h.m().state.revision > rev0);

    // Closing clears it; closing again is a no-op returning false.
    assert!(h.mm().close_context_menu());
    assert_eq!(h.m().state.context_menu, None);
    let rev1 = h.m().state.revision;
    assert!(!h.mm().close_context_menu());
    assert_eq!(h.m().state.revision, rev1);
}

#[test]
fn b7_context_menu_rejects_off_page_unknown_and_modal_blocked() {
    let mut h = Harness::with_profile("ctx-reject");
    let key = Harness::key();
    let mut ids = Vec::new();
    for i in 0..7u32 {
        ids.push(h.seed_snapshot(&key, &format!("S{i}"), "manual", false, i + 1).id);
    }
    h.mm().reload();

    // Page 0 shows ids[6..=1]; ids[0] is on page 1.
    let current_sel = h.m().selected_id();
    let rev0 = h.m().state.revision;
    assert!(!h.mm().open_context_menu(ids[0], 100, 100));
    assert!(!h.mm().open_context_menu(999_999, 100, 100));
    assert_eq!(h.m().state.context_menu, None);
    assert_eq!(h.m().selected_id(), current_sel);
    assert_eq!(h.m().state.revision, rev0);

    // Opening settings modal blocks context menu.
    assert!(h.mm().open_settings());
    assert!(!h.mm().open_context_menu(ids[6], 100, 100));
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().close_settings());

    // Opening profile menu blocks context menu.
    assert!(h.mm().open_profile_menu());
    assert!(!h.mm().open_context_menu(ids[6], 100, 100));
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().close_profile_menu());

    // Opening restore confirm blocks context menu.
    let _pj = h.mm().begin_restore_preview(ids[6]).expect("preview");
    assert!(!h.mm().open_context_menu(ids[6], 100, 100));
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().cancel_confirm());
}

#[test]
fn b7_context_menu_auto_closes_on_view_filter_search_page_nav_and_modal() {
    let mut h = Harness::with_profile("ctx-autoclose");
    let key = Harness::key();
    let key2 = Harness::key2();
    h.write_big(&key2, 2);
    let mut ids = Vec::new();
    for i in 0..7u32 {
        ids.push(h.seed_snapshot(&key, &format!("条目 {i}"), "manual", i == 6, i + 1).id);
    }
    h.mm().refresh();

    // View change clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    h.mm().set_view(ViewKind::Starred);
    assert_eq!(h.m().state.context_menu, None);
    h.mm().set_view(ViewKind::All);

    // Filter change clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    h.mm().set_type_filter(TypeFilter::Manual);
    assert_eq!(h.m().state.context_menu, None);
    h.mm().set_type_filter(TypeFilter::All);

    // Search change clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    h.mm().set_query("条目");
    assert_eq!(h.m().state.context_menu, None);
    h.mm().clear_search();

    // Page change clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().next_page());
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().prev_page());

    // Keyboard navigation clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().select_adjacent(1));
    assert_eq!(h.m().state.context_menu, None);

    // Opening a modal (e.g. settings, shortcut help, close confirm, profile menu, note edit) clears it.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().open_settings());
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().close_settings());

    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().open_shortcut_help());
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().close_shortcut_help());

    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().begin_note_edit(ids[6]));
    assert_eq!(h.m().state.context_menu, None);
    assert!(h.mm().cancel_note_edit());

    // Profile switch clears context menu.
    assert!(h.mm().open_context_menu(ids[6], 10, 20));
    assert!(h.mm().select_profile(&key2));
    assert_eq!(h.m().state.context_menu, None);
}

#[test]
fn b7_context_menu_items_matrix_active_restore_point_and_deleted() {
    let mut h = Harness::with_profile("ctx-matrix");
    let key = Harness::key();
    let unstarred = h.seed_snapshot(&key, "普通快照", "manual", false, 1);
    let starred = h.seed_snapshot(&key, "收藏快照", "manual", true, 2);
    let rp = h.seed_restore_point(&key, 3);
    let del = h.seed_snapshot(&key, "待删快照", "manual", false, 4);
    h.soft_delete(del.id);
    h.mm().reload();

    // 1. Active unstarred snapshot.
    let items = h.m().context_menu_items(unstarred.id);
    assert_eq!(
        items,
        vec![
            ContextMenuItem {
                action: ContextMenuAction::Restore,
                label: "还原此存档",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::ToggleStar,
                label: "收藏",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::EditNote,
                label: "编辑备注",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::InspectJournal,
                label: "查看角色详情",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::Export,
                label: "导出副本",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::Delete,
                label: "移入回收站",
                enabled: true,
                danger: true,
                separator_before: true,
            },
        ]
    );

    // 2. Active starred snapshot flips ToggleStar label to 取消收藏.
    let starred_items = h.m().context_menu_items(starred.id);
    let star_item = starred_items
        .iter()
        .find(|i| i.action == ContextMenuAction::ToggleStar)
        .expect("ToggleStar item");
    assert_eq!(star_item.label, "取消收藏");

    // 3. Pinned active restore point: no star, no export.
    let rp_items = h.m().context_menu_items(rp.id);
    assert_eq!(
        rp_items,
        vec![
            ContextMenuItem {
                action: ContextMenuAction::Restore,
                label: "还原此还原点",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::EditNote,
                label: "编辑备注",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::InspectJournal,
                label: "查看角色详情",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::Delete,
                label: "移入回收站",
                enabled: true,
                danger: true,
                separator_before: true,
            },
        ]
    );

    // 4. Deleted row in recycle bin: rescue, disabled edit note, journal, purge (danger).
    let del_items = h.m().context_menu_items(del.id);
    assert_eq!(
        del_items,
        vec![
            ContextMenuItem {
                action: ContextMenuAction::Rescue,
                label: "恢复存档",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::EditNote,
                label: "编辑备注",
                enabled: false,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::InspectJournal,
                label: "查看角色详情",
                enabled: true,
                danger: false,
                separator_before: false,
            },
            ContextMenuItem {
                action: ContextMenuAction::Purge,
                label: "彻底删除",
                enabled: true,
                danger: true,
                separator_before: true,
            },
        ]
    );

    // 5. Unknown snapshot id yields empty menu.
    assert!(h.m().context_menu_items(999_999).is_empty());

    // 6. Inspecting a deleted row via open_journal_for works cleanly.
    h.mm().set_view(ViewKind::Recycle);
    let jjob = h.mm().open_journal_for(del.id).expect("open_journal_for deleted");
    assert_eq!(jjob.snapshot_id, del.id);
    assert!(h.mm().close_journal());
}

#[test]
fn b7_context_menu_items_respects_busy_and_export_in_flight() {
    let mut h = Harness::with_profile("ctx-busy");
    let key = Harness::key();
    let active = h.seed_snapshot(&key, "活跃", "manual", false, 1);
    h.mm().reload();

    // While an export job is in flight (not busy): Export and InspectJournal are
    // both disabled, and has_blocking_overlay() blocks opening a new context menu.
    let pick = h.mm().begin_export_select().expect("begin_export_select");
    let export_dir = h.root.join("out");
    let target_path = export_dir.join(&pick.filename);
    let ExportStart::Started(ejob) =
        h.mm()
            .begin_export_target(&pick, export_dir, target_path, false)
    else {
        panic!("expected ExportStart::Started");
    };
    assert!(h.m().state.has_blocking_overlay());
    assert!(!h.mm().open_context_menu(active.id, 100, 100));
    let items_exporting = h.m().context_menu_items(active.id);
    let export_item = items_exporting
        .iter()
        .find(|i| i.action == ContextMenuAction::Export)
        .unwrap();
    let journal_item = items_exporting
        .iter()
        .find(|i| i.action == ContextMenuAction::InspectJournal)
        .unwrap();
    assert!(!export_item.enabled);
    assert!(!journal_item.enabled);
    // Finish export to clean up.
    h.mm().finish_export(
        &ejob,
        Err(ServiceError::new(ErrorKind::Io, "cancelled")),
    );
    assert!(!h.m().state.has_blocking_overlay());

    // While a write operation is busy (Busy::Saving): mutating actions & export disabled.
    let _sjob = h.mm().begin_save(false).expect("begin_save");
    assert!(h.m().is_busy());
    let items_busy = h.m().context_menu_items(active.id);
    for item in &items_busy {
        assert!(
            !item.enabled,
            "expected {:?} to be disabled while busy",
            item.action
        );
    }
}

// ===========================================================================
// Slice 3: Restore Delta on ConfirmState & Chinese Formatting Helpers
// ===========================================================================

#[test]
fn b7_format_signed_i64_and_playtime_chinese_helpers() {
    assert_eq!(format_signed_i64(0), "0");
    assert_eq!(format_signed_i64(42), "+42");
    assert_eq!(format_signed_i64(-42), "-42");
    assert_eq!(format_signed_i64(i64::MIN), format!("{}", i64::MIN));

    assert_eq!(format_signed_playtime(0), "0 秒");
    assert_eq!(format_signed_playtime(45), "+45 秒");
    assert_eq!(format_signed_playtime(-45), "-45 秒");
    assert_eq!(format_signed_playtime(120), "+2 分钟");
    assert_eq!(format_signed_playtime(-120), "-2 分钟");
    assert_eq!(format_signed_playtime(150), "+2 分 30 秒");
    assert_eq!(format_signed_playtime(-150), "-2 分 30 秒");
    assert_eq!(format_signed_playtime(3600), "+1 小时");
    assert_eq!(format_signed_playtime(-3600), "-1 小时");
    assert_eq!(format_signed_playtime(5400), "+1 小时 30 分");
    assert_eq!(format_signed_playtime(-5430), "-1 小时 30 分");
}

#[test]
fn b7_confirm_state_exposes_restore_delta_for_regression_advancement_and_degraded_modes() {
    let mut h = Harness::with_profile("confirm-delta");
    let key = Harness::key();
    let target = h.seed_snapshot(&key, "目标快照", "manual", false, 1);
    h.mm().reload();

    // 1. Loading state has no delta yet.
    let pjob = h.mm().begin_restore_preview(target.id).expect("preview job");
    assert_eq!(h.m().confirm_state().unwrap().delta(), None);
    assert!(!h.m().confirm_state().unwrap().is_regression());

    // 2. Regression preview (target behind live save).
    let live_ahead = CurrentSavePreview {
        char_name: Some("褪色者".to_string()),
        char_level: Some(150),
        playtime_secs: Some(14_400),
        location_name: Some("王城罗德尔".to_string()),
        runes: Some(50_000),
        death_count: Some(25),
        modified_at: 1_700_000_000,
    };
    let reg_delta = RestoreDelta::compute(
        Some(101),
        Some(7200),
        Some(12_000),
        Some(10),
        Some("宁姆格福"),
        &live_ahead,
    );
    assert!(reg_delta.is_regression);
    let reg_preview = RestorePreview {
        target: target.clone(),
        target_exists: true,
        target_is_restore_point: false,
        is_rebuild: false,
        existing_restore_point: None,
        current: Some(live_ahead),
        current_error: None,
        delta: Some(reg_delta.clone()),
        state_version: 1,
    };
    assert!(h.mm().finish_restore_preview(pjob, Ok(reg_preview)));
    let cs = h.m().confirm_state().unwrap();
    assert_eq!(cs.delta(), Some(&reg_delta));
    assert!(cs.is_regression());
    assert_eq!(cs.delta().unwrap().level_delta, Some(-49));
    assert_eq!(cs.delta().unwrap().playtime_delta_secs, Some(-7200));
    assert_eq!(cs.delta().unwrap().runes_delta, Some(-38_000));
    assert_eq!(cs.delta().unwrap().death_delta, Some(-15));
    assert!(cs.delta().unwrap().location_changed);
    assert!(h.mm().cancel_confirm());

    // 3. Advancement preview (target ahead of live save -> not regression).
    let pjob = h.mm().begin_restore_preview(target.id).expect("preview job");
    let live_behind = CurrentSavePreview {
        char_name: Some("褪色者".to_string()),
        char_level: Some(80),
        playtime_secs: Some(3600),
        location_name: Some("宁姆格福".to_string()),
        runes: Some(5000),
        death_count: Some(8),
        modified_at: 1_700_000_000,
    };
    let adv_delta = RestoreDelta::compute(
        Some(101),
        Some(7200),
        Some(12_000),
        Some(10),
        Some("宁姆格福"),
        &live_behind,
    );
    let adv_preview = RestorePreview {
        target: target.clone(),
        target_exists: true,
        target_is_restore_point: false,
        is_rebuild: false,
        existing_restore_point: None,
        current: Some(live_behind),
        current_error: None,
        delta: Some(adv_delta.clone()),
        state_version: 1,
    };
    assert!(h.mm().finish_restore_preview(pjob, Ok(adv_preview)));
    let cs = h.m().confirm_state().unwrap();
    assert_eq!(cs.delta(), Some(&adv_delta));
    assert!(!cs.is_regression());
    assert!(h.mm().cancel_confirm());

    // 4. Unreadable (0-byte) live save degrades cleanly via real service.preview_restore.
    h.write_save(&key, &[]);
    let pjob = h.mm().begin_restore_preview(target.id).expect("preview job");
    let res = h.m().service().preview_restore(&pjob.key, pjob.target_id);
    assert!(h.mm().finish_restore_preview(pjob, res));
    let cs = h.m().confirm_state().unwrap();
    assert!(cs.current_error().is_some());
    assert_eq!(cs.delta(), None);
    assert!(!cs.is_regression());
    assert!(h.mm().cancel_confirm());

    // 5. Missing live save (rebuild mode) degrades cleanly via real service.preview_restore.
    h.remove_save(&key);
    let pjob = h.mm().begin_restore_preview(target.id).expect("preview job");
    let res = h.m().service().preview_restore(&pjob.key, pjob.target_id);
    assert!(h.mm().finish_restore_preview(pjob, res));
    let cs = h.m().confirm_state().unwrap();
    assert!(cs.is_rebuild());
    assert_eq!(cs.delta(), None);
    assert!(!cs.is_regression());
}

// ===========================================================================
// Slice 4: Async Storage Stats & Manual Expired Cleanup
// ===========================================================================

#[test]
fn b7_storage_stats_async_lifecycle_error_and_stale_tokens() {
    let mut h = Harness::with_profile("storage-stats");
    let key = Harness::key();
    let _a1 = h.seed_snapshot(&key, "活跃1", "manual", false, 1);
    let _a2 = h.seed_snapshot(&key, "活跃2", "manual", false, 2);
    let _rp = h.seed_restore_point(&key, 3);
    let del = h.seed_snapshot(&key, "待删", "manual", false, 4);
    h.soft_delete(del.id);
    h.mm().reload();

    // Closed settings modal rejects begin_storage_stats.
    assert_eq!(h.mm().begin_storage_stats(), None);

    // Opening settings starts with empty, non-loading storage stats.
    assert!(h.mm().open_settings());
    {
        let sm = h.m().state.settings_modal.as_ref().unwrap();
        assert_eq!(sm.storage_stats, None);
        assert!(!sm.storage_stats_loading);
        assert_eq!(sm.storage_stats_error, None);
    }

    // Begin load -> loading = true -> finish with real service.storage_stats().
    let t1 = h.mm().begin_storage_stats().expect("token 1");
    assert!(h.m().state.settings_modal.as_ref().unwrap().storage_stats_loading);

    let real_stats = h.m().service().storage_stats().expect("service storage_stats");
    assert_eq!(real_stats.active_count, 2);
    assert_eq!(real_stats.restore_point_count, 1);
    assert_eq!(real_stats.recycle_count, 1);
    assert!(real_stats.raw_total_bytes > 0);
    assert!(real_stats.stored_blob_bytes > 0);

    assert!(h.mm().finish_storage_stats(t1, Ok(real_stats.clone())));
    {
        let sm = h.m().state.settings_modal.as_ref().unwrap();
        assert!(!sm.storage_stats_loading);
        assert_eq!(sm.storage_stats, Some(real_stats.clone()));
        assert_eq!(sm.storage_stats_error, None);
    }

    // Error result populates storage_stats_error; next begin clears error.
    let t2 = h.mm().begin_storage_stats().expect("token 2");
    assert!(!h.mm().finish_storage_stats(
        t2,
        Err(ServiceError::new(ErrorKind::Storage, "读取磁盘统计失败"))
    ));
    {
        let sm = h.m().state.settings_modal.as_ref().unwrap();
        assert!(!sm.storage_stats_loading);
        assert_eq!(sm.storage_stats_error.as_deref(), Some("读取磁盘统计失败"));
    }

    // Starting a newer load clears error and supersedes older tokens.
    let t3 = h.mm().begin_storage_stats().expect("token 3");
    assert_eq!(h.m().state.settings_modal.as_ref().unwrap().storage_stats_error, None);
    let t4 = h.mm().begin_storage_stats().expect("token 4");
    assert!(!h.mm().finish_storage_stats(t3, Ok(real_stats.clone())));
    assert!(h.m().state.settings_modal.as_ref().unwrap().storage_stats_loading);
    assert!(h.mm().finish_storage_stats(t4, Ok(real_stats.clone())));
    assert!(!h.m().state.settings_modal.as_ref().unwrap().storage_stats_loading);

    // Closing and reopening settings invalidates any in-flight token from before close.
    let t5 = h.mm().begin_storage_stats().expect("token 5");
    assert!(h.mm().close_settings());
    assert!(!h.mm().finish_storage_stats(t5, Ok(real_stats.clone())));

    assert!(h.mm().open_settings());
    assert!(!h.mm().finish_storage_stats(t5, Ok(real_stats)));
    assert_eq!(h.m().state.settings_modal.as_ref().unwrap().storage_stats, None);
}

#[test]
fn b7_begin_and_finish_manual_cleanup_write_protocol_locks_and_reloads() {
    let mut h = Harness::with_profile("manual-cleanup");
    let key = Harness::key();
    let _keep = h.seed_snapshot(&key, "保留", "manual", false, 1);
    let d1 = h.seed_snapshot(&key, "过期1", "manual", false, 2);
    let d2 = h.seed_snapshot(&key, "过期2", "manual", false, 3);
    h.soft_delete(d1.id);
    h.soft_delete(d2.id);
    h.mm().reload();

    // 1. Before 30 days: begin_manual_cleanup sets Busy::CleaningExpired,
    // locks settings modal, refuses concurrent cleanup/save/close, and ignores stale tokens.
    assert!(h.mm().open_settings());
    let job0 = h.mm().begin_manual_cleanup().expect("cleanup job 0");
    assert_eq!(h.m().state.busy, Busy::CleaningExpired);
    assert_eq!(Busy::CleaningExpired.label(), "正在清理过期存档…");
    assert!(h.m().is_busy());
    assert!(h.m().state.settings_modal.as_ref().unwrap().busy);
    // Duplicate cleanup, settings edit, settings close, and save are all refused while busy.
    assert!(h.mm().begin_manual_cleanup().is_none());
    assert!(!h.mm().set_auto_backup_draft(false));
    assert!(!h.mm().close_settings());
    assert!(!h.mm().force_close_settings());
    assert!(matches!(
        h.mm().save_settings(),
        SettingsSaveOutcome::Failed(_)
    ));
    // Stale token is ignored and leaves Busy::CleaningExpired intact.
    assert!(!h.mm().finish_manual_cleanup(CleanupJob { token: job0.token + 999 }, Ok(0)));
    assert_eq!(h.m().state.busy, Busy::CleaningExpired);
    assert!(h.m().state.settings_modal.as_ref().unwrap().busy);

    let res0 = h.m().service().cleanup_expired();
    assert_eq!(res0.as_ref().ok().copied(), Some(0));
    assert!(h.mm().finish_manual_cleanup(job0, res0));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(!h.m().state.settings_modal.as_ref().unwrap().busy);
    let toast = h.m().state.toast.as_ref().expect("info toast");
    assert_eq!(toast.text, "回收站中没有已过期的存档");
    assert_eq!(toast.tone, ToastTone::Info);
    assert_eq!(h.m().state.view_inputs.deleted.len(), 2);

    // 2. Advance 31 days -> both deleted rows expire.
    h.advance_days(31);
    let job2 = h.mm().begin_manual_cleanup().expect("cleanup job 2");
    assert_eq!(h.m().state.busy, Busy::CleaningExpired);
    let res2 = h.m().service().cleanup_expired();
    assert_eq!(res2.as_ref().ok().copied(), Some(2));
    assert!(h.mm().finish_manual_cleanup(job2, res2));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(!h.m().state.settings_modal.as_ref().unwrap().busy);
    let toast = h.m().state.toast.as_ref().expect("success toast");
    assert_eq!(toast.text, "已清理 2 项超过 30 天的回收站存档");
    assert_eq!(toast.tone, ToastTone::Success);
    assert_eq!(h.m().state.view_inputs.deleted.len(), 0);
    assert_eq!(h.m().state.output.counts.sidebar.recycle, 0);

    // Refreshing storage stats while Settings stays open reflects 0 recycle rows.
    let tok = h.mm().begin_storage_stats().expect("stats token");
    let stats_res = h.m().service().storage_stats();
    assert!(h.mm().finish_storage_stats(tok, stats_res));
    let sm = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(sm.storage_stats.as_ref().unwrap().recycle_count, 0);
    assert_eq!(sm.storage_stats.as_ref().unwrap().active_count, 1);

    // 3. Regular error clears busy/settings lock, pushes Error toast and updates last_error.
    let job_err = h.mm().begin_manual_cleanup().expect("cleanup job err");
    assert!(!h.mm().finish_manual_cleanup(
        job_err,
        Err(ServiceError::new(
            ErrorKind::Storage,
            "清理过期回收站快照失败：数据库锁定"
        ))
    ));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(!h.m().state.settings_modal.as_ref().unwrap().busy);
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert_eq!(toast.tone, ToastTone::Error);
    assert!(toast.text.contains("数据库锁定"));
    assert_eq!(
        h.m().state.last_error.as_deref(),
        Some("清理过期回收站快照失败：数据库锁定")
    );

    // 4. OutcomeUncertain sets an error banner and unlocks cleanly.
    let job_unc = h.mm().begin_manual_cleanup().expect("cleanup job uncertain");
    assert!(!h.mm().finish_manual_cleanup(
        job_unc,
        Err(ServiceError::new(
            ErrorKind::OutcomeUncertain,
            "清理过期回收站快照结果不确定"
        ))
    ));
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(!h.m().state.settings_modal.as_ref().unwrap().busy);
    assert!(h.m().state.banner.is_some());
    assert_eq!(h.m().state.banner.as_ref().unwrap().tone, BannerTone::Error);
    assert!(h.mm().close_settings());

    // 5. Mutual exclusion: refused while export_busy, Busy::Saving, or readonly_busy.
    let pick = h.mm().begin_export_select().expect("begin_export_select");
    let export_dir = h.root.join("out");
    let target_path = export_dir.join(&pick.filename);
    let ExportStart::Started(ejob) =
        h.mm()
            .begin_export_target(&pick, export_dir, target_path, false)
    else {
        panic!("expected ExportStart::Started");
    };
    assert!(h.mm().begin_manual_cleanup().is_none());
    h.mm().finish_export(&ejob, Err(ServiceError::new(ErrorKind::Io, "cancelled")));

    let sjob = h.mm().begin_save(false).expect("begin_save");
    assert!(h.mm().begin_manual_cleanup().is_none());
    h.mm().finish_save(sjob, Err(ServiceError::new(ErrorKind::Io, "cancelled")));

    let rjob = h.mm().toggle_readonly().expect("toggle_readonly");
    assert!(h.m().state.profile_menu.readonly_busy);
    assert!(h.mm().begin_manual_cleanup().is_none());
    h.mm()
        .finish_toggle_readonly(rjob, Err(ServiceError::new(ErrorKind::Io, "cancelled")));
    assert!(!h.m().state.profile_menu.readonly_busy);
}
