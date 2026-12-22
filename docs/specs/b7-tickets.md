# Batch 7 (B7) Tickets — Task Graph

Spec: [b7-ux-polish.md](./b7-ux-polish.md)

## Dependency Graph

```text
B7-1 (Core: Storage Stats + Restore Progress Delta) ──┐
                                                      ├──► B7-3 (Model: Nav + ContextMenu + Stats + Delta) ──┬──► B7-4 (UI: Tooltips + ContextMenu + Key Nav)
B7-2 (Win32: Modern IFileOpenDialog Folder Picker) ───┘                                                      └──► B7-5 (UI: Restore Delta Badges + Settings Storage Card)
```

---

### B7-1 · Core: Vault Storage Stats & Restore Progress Delta
- **Blocked by**: None
- **Spec coverage**: User Stories #21–#26
- **Scope**:
  - `gracevault-core/src/storage/mod.rs`: Add `VaultStorageStats` struct (`active_count`, `recycle_count`, `restore_point_count`, `raw_total_bytes`, `stored_blob_bytes`, `thumb_bytes`, `index_bytes`, plus `total_disk_bytes()` & `savings_percent()` helpers) and read-only `Vault::storage_stats()`.
  - `gracevault-core/src/service/mod.rs` & `restore.rs`:
    - Expose `AppService::storage_stats() -> Result<VaultStorageStats, ServiceError>` (strictly read-only, never bumps `state_version`).
    - Extend `CurrentSavePreview` with `runes: Option<u32>` and `death_count: Option<u32>`, and add pure `RestoreDelta` (`level_delta: Option<i64>`, `playtime_delta_secs: Option<i64>`, `runes_delta: Option<i64>`, `death_delta: Option<i64>`, `location_changed: bool`, `is_regression: bool`) computed onto `RestorePreview` from live save vs target snapshot bytes/metadata (gracefully `None`/neutral when live save is missing or unparseable).
- **Acceptance & TDD**:
  - Integration tests in `gracevault-core/tests/` (sandbox `AppService` + `FakeClock`) verifying `storage_stats` accuracy across saves/thumbs/deletes/purges and `RestoreDelta` across regression, advancement, equal, and rebuild/missing-save cases.

---

### B7-2 · Win32 Platform: Modern `IFileOpenDialog` Export Folder Picker
- **Blocked by**: None
- **Spec coverage**: User Stories #1–#3
- **Scope**:
  - `gracevault-app/src/b5_platform.rs`:
    - Implement modern Windows Vista+/Win11 `IFileOpenDialog` folder picker (`FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST`, preselecting initial folder via `SHCreateItemFromParsingName` + `SetFolder`, returning `Ok(None)` on `ERROR_CANCELLED` `0x800704C7`).
    - Use minimal COM vtable interop (zero new external crate dependencies) and proper STA COM init/uninit.
    - Automatically fall back to the existing `SHBrowseForFolderW` implementation if `CoCreateInstance` fails (never falling back on user cancellation!).
- **Acceptance & TDD**:
  - Unit tests in `b5_platform.rs` covering HRESULT classification (`S_OK` vs `ERROR_CANCELLED` vs error), fallback decision helper, and initial folder resolution without popping any real dialog.

---

### B7-3 · Headless Model: Keyboard Nav, Context Menu, Restore Delta & Storage Stats
- **Blocked by**: B7-1
- **Spec coverage**: User Stories #7–#26
- **Scope**:
  - `gracevault-app/src/model.rs`:
    - Keyboard selection methods: `select_adjacent(delta: isize) -> bool` (cross-page in `All`/`Starred`, linear in `Recycle`), `select_page_edge(first: bool) -> bool` (`Home`/`End`).
    - Context menu state & eligibility: `ContextMenuState { snapshot_id, x, y }`, `ContextMenuAction`, `ContextMenuItem`, `open_context_menu(id, x, y) -> bool` (selects target row first), `close_context_menu()`, `context_menu_items(id)` enforcing exact rules per view (`All`/`Starred`/`Recycle` + active restore point vs deleted) & busy gating.
    - Storage stats async state on `AppState` / `SettingsModal`: `storage_stats: Option<VaultStorageStats>`, `storage_stats_loading: bool`, `storage_stats_error: Option<String>`, `begin_storage_stats()`, `finish_storage_stats(...)`.
    - Expose `RestoreDelta` cleanly on `ConfirmState` with formatted Chinese summary helpers.
- **Acceptance & TDD**:
  - New integration test suite `gracevault-app/tests/model_b7.rs` testing every navigation edge case, context menu action matrix, restore delta state, and async storage stats transitions through `AppModel`.

---

### B7-4 · GPUI UI & Shell: Tooltips, Context Menu & Keyboard Navigation
- **Blocked by**: B7-3
- **Spec coverage**: User Stories #4–#20
- **Scope**:
  - `gracevault-app/src/app.rs`, `ui/mod.rs`, `ui/widgets.rs`, `ui/sidebar.rs`, `ui/list.rs`, `ui/topbar.rs`, `ui/inspector.rs`:
    - Reusable Tooltip overlay (with viewport clamping, hover tracking, and clean dismissal on click/scroll/overlay/focus loss) on 68 px folded sidebar icons, icon-only buttons, theme cycle, search clear, preview expand, and read-only badges.
    - Reusable Context Menu overlay (clamped inside window viewport, dismissed on outside click / `Esc` / scroll / modal open) opened via right-click on any snapshot row in `ui/list.rs`, dispatching directly to existing `GraceApp` action handlers.
    - Keyboard routing in `GraceApp::handle_key`: `ArrowUp`/`ArrowDown`, `Home`/`End`, `F2` (inline note edit), `Delete` (soft-delete in main views / open purge confirm on deleted row in recycle bin), strictly suppressed when any text input is focused, any modal is open, or busy.
- **Acceptance & TDD**:
  - Clean compilation with 0 warnings; existing `model_b2`–`b5` + `model_b7` + `assets` tests green.

---

### B7-5 · GPUI UI: Restore Progress Delta Highlights & Settings Storage Usage Panel
- **Blocked by**: B7-3
- **Spec coverage**: User Stories #21–#26
- **Scope**:
  - `gracevault-app/src/ui/inspector.rs`: Render structured progress delta pills/rows on the Restore Confirmation page (`等级`、`时长`、`卢恩`、`死亡次数`、`地点变化`) with clear warning tone when restoring rolls back playtime or levels; degrade gracefully in rebuild/unparseable mode.
  - `gracevault-app/src/ui/modals.rs` & `gracevault-app/src/app.rs`: Trigger async background `storage_stats` load when opening Settings; render a **存储空间占用** card inside Settings showing active/recycle counts, raw vs compressed bytes + savings %, thumbnail size, "打开保险库目录" button, and "立即清理过期回收站" action (refreshing stats after cleanup).
- **Acceptance & TDD**:
  - Clean compilation with 0 warnings; full `gracevault-core` + `gracevault-app -- --test-threads=1` test suites green.
