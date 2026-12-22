# Batch 9 (B9) Spec — 核心玩家深度能力扩展

## Problem Statement

对于长期游玩的《艾尔登法环》重度玩家（多周目、全收集、无伤练 Boss、Mod 玩家），随着快照数量增长到数十甚至上百条，现有功能存在四个实用瓶颈：
1. 仅靠 40 字备注和单一“收藏”维度，难以对不同目的的节点（如“女武神练招”、“DLC 入口”、“一周目全支线前”）做分组归类与快速过滤。
2. 保险库默认固定在系统盘 `%LOCALAPPDATA%\GraceVault\vault`，普通玩家无法在界面里将其切换或迁移到其他磁盘或云同步目录（只能用晦涩的命令行参数）。
3. 列表固定按每页 6 条分页，当快照积累到几十上百条时，翻页浏览效率远低于原生桌面软件的平滑连续滚动。
4. 遇到问题需要排查或反馈时，缺少统一的“关于与诊断”入口查看应用版本、保险库健康摘要并一键复制脱敏诊断信息。

## Solution

依托 B8 重构后的清晰模块与统一组件，面向重度玩家补齐四项高频深度能力：
1. **轻量标签系统**：支持为任意快照添加/移除多个短标签（含常用预设与自定义输入），支持在主视图按标签快速筛选，并与搜索、类型筛选和计数语义清晰协同。
2. **UI 内切换/迁移保险库目录**：允许玩家在设置中查看当前保险库路径，并通过现代目录选择器选择新的目标目录，提供“迁移现有数据到新目录”或“直接切换到已有保险库”两种清晰模式（带磁盘空间/权限预检、事务性复制校验与安全回退，绝不丢失原数据）。
3. **大列表平滑连续滚动体验**：将主视图快照列表升级为按日期分组的连续滚动列表（支持平滑滚动与大数量下的高性能渲染），同时保留清晰的总数统计、选中自动滚入视野与键盘导航体验。
4. **关于与一键复制诊断信息**：在设置中提供清晰的关于/诊断区块，展示版本号、核心路径、保险库状态摘要，并提供“复制脱敏诊断信息”一键按钮（自动脱敏 SteamID 与敏感路径片段）。

## User Stories

1. As a player practicing multiple bosses, I want to attach one or more short tags (e.g., `女武神`, `拉塔恩`, `DLC`, `一周目`) to any snapshot, so that I can group practice saves by boss or run without cluttering the snapshot title.
2. As a player editing tags on a snapshot, I want autocomplete suggestions from my existing tags plus quick creation of new tags, so that tagging stays fast and consistent.
3. As a player viewing the "全部" or "收藏" list, I want a tag filter bar/selector to filter snapshots by tag (combinable with search and type tabs), so that I can instantly isolate all snapshots for a specific boss or questline.
4. As a player searching snapshots, I want the search box to also match tag names, so that typing a tag keyword finds matching moments immediately.
5. As a player deleting or rescuing snapshots, I want a snapshot's tags to be preserved through recycle-bin round-trips and cleanly removed on permanent purge, so that tag data stays consistent with snapshot lifecycle.
6. As a player who wants to keep backups on a secondary drive or cloud-synced folder, I want to change the vault directory from Settings using the modern Windows folder picker, so that I never have to edit shortcuts or pass CLI flags.
7. As a player migrating my existing vault to a new folder, I want GraceVault to verify write permissions and disk space first, copy and verify the vault cleanly, persist the configured vault path in a small local pointer config, and keep my original vault untouched as a fallback until verification succeeds.
8. As a player pointing GraceVault to a folder that already contains a valid vault, I want the option to open/switch to that existing vault without overwriting it, so that I can restore my backup vault on a freshly installed PC effortlessly.
9. As a player running GraceVault with explicit `--vault-dir` CLI or `GRACEVAULT_VAULT_DIR` env override, I want explicit overrides to always take precedence over the saved pointer config (and clearly note this in Settings), so that sandbox testing remains 100% isolated.
10. As a player with 100+ snapshots, I want to scroll continuously through date-grouped snapshots using my mouse wheel or scrollbar instead of clicking next-page repeatedly, so that browsing my history feels like a native desktop app.
11. As a player navigating a long scrollable snapshot list with keyboard arrows (`↑`/`↓`), I want the newly selected row to scroll smoothly into view automatically, so that my selection never disappears off-screen.
12. As a player troubleshooting an issue or filing a GitHub bug report, I want an About & Diagnostics section in Settings showing app version, vault health summary, and a one-click "复制诊断信息" button that copies a SteamID-redacted system/vault summary to the clipboard.

## Implementation Decisions

- **Schema Upgrade (`SCHEMA_VERSION` 2 → 3)**:
  - Add normalized `tags` / `snapshot_tags` tables (or indexed tag column + join table) in `storage` with an automatic forward migration from schema v2 that creates a pre-migration index backup first, matching the established migration safety protocol.
  - Enforce tag length limits, trimming, case-insensitive deduplication, and maximum tags per snapshot in core validation.
- **View-Model Extension**: Extend `ViewInputs` and `ViewState` in the pure `view_model` reducer with optional active tag filter and available tag counts, preserving deterministic filtering, search matching, and selection-fallback rules without adding I/O or clocks.
- **Vault Location Pointer Config**:
  - Store the user-selected custom vault path in a tiny, atomic JSON pointer file under the default app config directory; CLI `--vault-dir` and `GRACEVAULT_VAULT_DIR` always override it.
  - Implement vault directory validation, copy-and-verify migration, and switch logic as a dedicated operation in `service` with explicit preflight checks (reject pointing inside the active save root, reject non-writable targets, reject migrating a folder into itself/subdirectory).
- **Continuous Scrollable List**:
  - Update the view model and list renderer to support continuous date-grouped scrolling across all matching snapshots (keeping total count, active selection, and scroll-to-selection synchronization), while ensuring large lists remain fast via lightweight row construction or windowed rendering.
- **Redacted Diagnostics Builder**: Implement a pure diagnostics formatter in `desktop` (core) that produces a structured, SteamID-redacted plain-text summary (app version, Windows build, vault stats, active profile count, recent error count) and copies it via clipboard in the app shell.

## Testing Decisions

- **Good test philosophy**: Test schema migration, tag filtering, vault migration safety, and diagnostics redaction strictly through public contracts and real temporary sandboxes.
- **Modules tested & seams**:
  1. `Vault` & `AppService` seam (sandbox + `FakeClock`): v2 → v3 migration preserves all rows/backups; tag CRUD, validation limits, recycle/purge cleanup; vault migration preflight rejections (self/subdir/save-root/read-only), verified copy migration, and switch-to-existing-vault.
  2. `view_model::reduce` seam: tag filtering combined with `All`/`Starred`/type tabs/search, tag counts, selection fallback, and continuous list ordering.
  3. `AppModel` seam: tag editing/filtering UI flows, vault-change confirmation/busy/error/rollback states, and diagnostics summary generation.
  4. `desktop` core seam: verify diagnostics output strictly redacts all 17-digit SteamIDs.
- **Prior art**: Mirror `migration_b1.rs`, `view_model_b1.rs`, `service_b1.rs`, and `model_b2`–`b5` integration harnesses.

## Out of Scope

- Cloud sync engine built directly into GraceVault (users can point their vault to OneDrive/Dropbox/Syncthing folders, but GraceVault does not bundle cloud OAuth/sync clients).
- Multi-machine real-time conflict resolution beyond existing SQLite locking and corruption recovery.
- Windows Graphics Capture (WGC) and installer/updater packaging (covered by Batch 10).

## Further Notes

- Any vault directory migration must refuse to delete the old vault automatically until the user confirms or leaves cleanup to the user (prefer "copy + switch, keep old folder as backup with one-click open" for maximum data safety).
