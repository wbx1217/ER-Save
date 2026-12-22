# Batch 8 (B8) Spec — 代码架构模块化拆分与统一 UI 组件库

## Problem Statement

随着 B1–B7 功能陆续落地，核心代码在数个单文件内持续膨胀（状态机控制器近 6,000 行、主窗口壳近 3,800 行、存储引擎 3,600 行、弹窗渲染 3,400 行、详情栏渲染 2,600 行），同时 UI 层在多次迭代中演化出多套各自手写的按钮、遮罩弹窗、表单行和提示条样式。这导致：
1. 新增功能或修改一处交互时极易遗漏分散在数千行之外的联动逻辑或文案；
2. 样式与交互状态（圆角、Hover、Active、Focus 环、禁用态）难以全局保持一致；
3. 增量编译粒度粗、代码导航与评审成本高。

## Solution

在不改变任何对外功能契约、数据格式或用户体验的前提下，完成一次彻底的纯结构治理：
1. 将超大型单文件按清晰业务域拆分为高内聚的子模块目录，控制各子模块体积与职责单一；
2. 抽取并统一一套 UI 原子组件层（按钮、图标按钮、堆叠弹窗容器、表单行、开关、步进器、徽章、提示条、右键菜单、Tooltip），让所有界面模块共享同一套视觉与交互原语；
3. 清理全部历史测试与编译告警，建立零告警维护基线。

## User Stories

1. As a maintainer of GraceVault, I want the storage engine split by responsibility (schema/migrations, blob/delta compression, recovery/backups, tombstones/GC, query/mutations), so that modifying backup or migration code never requires scrolling through thousands of unrelated lines.
2. As a maintainer of GraceVault, I want the headless UI controller split by domain (state types, snapshot/recycle commands, restore flow, settings/auto-backup/desktop state, B5 journal/export/launch), so that each feature area has a small, obvious home.
3. As a maintainer of GraceVault, I want the GPUI shell split by concern (lifecycle/bootstrap, background workers/timers, keyboard/desktop event routing, action handlers), so that threading and focus bugs are easy to audit.
4. As a maintainer of GraceVault, I want overlay modals split by dialog (settings, discard/prune confirmations, purge, close confirmation, shortcut help, journal, export confirmation, lightbox, profile menu), so that each modal is self-contained and easy to review.
5. As a maintainer of GraceVault, I want the inspector panel split by mode (detail view, restore confirmation, restore success, restore error), so that restore UX changes are isolated cleanly.
6. As a player using GraceVault, I want every button, icon button, switch, stepper, dialog card, and badge across the entire app to share identical hover, press, disabled, and keyboard focus styling, so that the whole application feels like one cohesive flagship desktop product.
7. As a maintainer adding new dialogs or settings in Batch 9+, I want a shared modal-stacking container and shared form-row primitives, so that stacked dialogs automatically dim/lock underlying controls and match spacing/typography without copy-pasting boilerplate.
8. As a contributor running `cargo test` and `cargo clippy`, I want zero compiler warnings across all library, binary, and integration test targets, so that newly introduced issues stand out immediately.
9. As a player upgrading across this refactor, I want 100% behavioral parity with all existing B1–B7 features, hotkeys, accessibility semantics, and vault data, so that nothing regresses.

## Implementation Decisions

- **Zero-behavior-change discipline**: Public APIs exported from `gracevault_core` and `gracevault_app` remain backward-compatible (using module re-exports where needed) so all existing integration test suites run unchanged as the regression safety net.
- **Storage modularization**: Split the storage core into focused internal submodules (schema & migration, blob & zstd delta store, rolling backup & recovery, tombstone ledger & GC, CRUD queries) while preserving the single `Vault` public type and all transaction/fsync invariants.
- **Headless model modularization**: Split `AppModel` / `AppState` into cohesive domain submodules (types/state, snapshot & recycle flows, restore state machine, settings & profiles, B5 journal/export/launch, background sync).
- **GPUI shell & UI modularization**:
  - Split `GraceApp` into focused `impl GraceApp` submodules by concern (startup/runtime, background workers, event & key routing, snapshot/restore actions, settings/desktop actions, B5 actions).
  - Split overlays and inspector into per-dialog / per-mode submodules.
  - Consolidate shared UI primitives (buttons, icon buttons, modal stack & scrim, switches, steppers, badges, tooltips, context menus) into one authoritative UI primitives module, removing duplicate hand-rolled copies across topbar/inspector/modals/widgets.
- **Warning cleanup**: Eliminate residual dead-code and unused-import warnings in test targets while preserving every test assertion.

## Testing Decisions

- **Good test philosophy**: Refactoring is proven safe when the entire existing external-behavior test suite passes unmodified without relaxing any assertion.
- **Modules tested & seams**:
  1. Existing `AppService` and `Vault` integration/unit suites (full core regression).
  2. Existing `AppModel` integration suites B2–B5 + B7 tests (full headless controller regression).
  3. Existing `desktop`, `b5_platform`, `platform`, and `assets` unit tests.
  4. `cargo clippy --workspace --all-targets` and `cargo clippy -p gracevault-app --features test-hooks --all-targets` verified clean.
- **Prior art**: All existing `b1`–`b5` and `b7` test suites serve directly as the refactoring oracle.

## Out of Scope

- Adding new user-facing features or altering vault SQLite schema (deferred to Batch 9).
- Replacing `gpui-kit` with raw `gpui` or changing rendering backend.
- Altering release profile or CI workflows beyond keeping them green.

## Further Notes

- Completing B8 before B9 ensures that tags, vault migration UI, and virtualized lists are built cleanly on modular files and shared UI components rather than compounding technical debt.
