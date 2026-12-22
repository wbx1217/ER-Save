# Batch 7 (B7) Spec — 桌面原生体验与效率升级

## Problem Statement

GraceVault 当前的核心存档保护与性能表现已达到较高水准，但在日常高频桌面使用中，仍有几处明显拉低“一流原生桌面软件”质感的体验短板：
1. 导出快照选择目录时弹出的是 Windows XP 风格的树状目录选择框，无法像 Windows 11 资源管理器一样直接粘贴路径、使用快速访问或快速新建文件夹。
2. 窗口缩窄为 68 px 侧边图标栏后，或悬停在纯图标按钮、状态图标上时，缺乏悬停提示（Tooltip），新用户需要靠猜才能理解按钮含义。
3. 快照列表交互偏保守：缺少桌面软件最直觉的右键快捷菜单与键盘效率操作（如方向键快速浏览、`F2` 快速改备注、`Delete` 快速移入回收站），每次操作都要把鼠标来回挪到右侧详情栏。
4. 还原确认页虽然列出了当前盘面存档与目标快照的基本字段，但没有直接算出并高亮关键进度差（如等级倒退、游戏时长增减、卢恩或死亡数变化），玩家仍需自行心算对比，存在误还原旧档的心理负担。
5. 玩家无法直观看到保险库总共占用了多少磁盘空间、快照本体与缩略图各占多少、增量压缩节省了多少空间，也缺少直接触发空间清理或打开保险库目录的透明入口。

## Solution

在不改动底层存档格式与数据安全不变量的前提下，从交互细节、效率操作与信息透明度三个维度完成桌面体验升级：
1. **现代 Windows 11 目录选择器**：导出目录选择升级为 Windows 现代通用项对话框（文件夹选择模式），支持地址栏粘贴路径、侧边栏快速访问与现代外观；若极少数系统 COM 环境不可用，自动平滑回退到既有文件夹对话框。
2. **全站一致的悬停提示（Tooltip）**：为折叠侧栏导航、工具按钮、主题切换、纯图标按钮、只读标识与状态徽章提供统一的轻量延迟悬停提示（同时展示快捷键提示，遵循减弱动画偏好）。
3. **列表右键快捷菜单 & 键盘效率导航**：
   - 在快照列表条目上右键弹出贴合指针位置（并自动避让窗口边缘）的快捷菜单，按当前视图（全部 / 收藏 / 回收站 / 活跃还原点）动态提供对应操作（还原、收藏/取消收藏、编辑备注、查看卷宗、导出、移入回收站、救回、彻底删除）。
   - 在列表聚焦/主窗口无弹窗无输入框聚焦时，支持 `↑`/`↓` 上下切换选中项（到达页尾/页首时顺畅跨页）、`Home`/`End` 跳首尾、`F2` 立即编辑选中项备注、`Delete` 将选中项移入回收站（或回收站中触发彻底删除确认）、`Enter` 打开/确认主操作（如查看详情/进入还原预览）。
4. **还原确认页进度差异高亮**：对比当前盘面存档与目标快照的解析摘要，醒目呈现“等级变化”、“游戏时长增减”、“卢恩变化”、“死亡次数变化”及“地点变化”，当目标进度明显落后于当前盘面时给出清晰的风险高亮徽章。
5. **保险库空间占用面板**：在核心服务层提供只读的存储空间汇总能力，在设置页展示“活跃快照数 / 回收站项数”、“原始总大小 vs 压缩后实际磁盘占用（含压缩率）”、“缩略图占用”与“打开保险库目录 / 立即清理过期回收站”入口。

## User Stories

1. As a Windows 11 player, I want clicking "导出" to open the modern Windows folder picker dialog instead of the legacy tree-view dialog, so that I can paste paths directly, use Quick Access, and create folders naturally.
2. As a player on a restricted or unusual Windows environment, I want the export folder picker to fall back gracefully if the modern COM folder dialog fails to initialize, so that snapshot export never becomes unusable.
3. As a player exporting a snapshot, I want the modern folder picker to stay non-blocking with respect to the app UI thread, so that background timers never cause crashes or window freezing while I browse folders.
4. As a player using GraceVault in a narrow window (folded 68 px sidebar), I want hovering over any sidebar icon to show a clear Chinese tooltip with its label and shortcut, so that I never have to guess what an icon does.
5. As a player browsing the main workspace, I want hovering over icon-only buttons (star toggle, close button, clear search, preview expand, theme cycle, read-only badge) to show concise tooltips, so that every icon control is self-explanatory.
6. As a keyboard-first player, I want tooltips to avoid obscuring active modals or staying stuck after a click, scroll, or window deactivation, so that the UI always stays clean.
7. As a player managing dozens of snapshots, I want to right-click any snapshot row to open a contextual action menu at the cursor, so that I can star, rename, inspect, export, restore, or delete without moving my mouse across the window.
8. As a player right-clicking a snapshot row that is not currently selected, I want the row to become selected before showing its context menu, so that it is unmistakable which snapshot the menu acts upon.
9. As a player in the "全部" or "收藏" view, I want the context menu to offer: 还原此快照, 收藏/取消收藏, 编辑备注, 查看角色与卷宗, 导出副本, and 删除到回收站, with unavailable actions cleanly disabled when busy or ineligible.
10. As a player in the "回收站" view, I want the context menu on the pinned active restore point to offer 还原此还原点, 编辑备注, 查看角色与卷宗, and 删除到回收站 (never offering export if ineligible, and never bypassing safety rules).
11. As a player in the "回收站" view, I want the context menu on a deleted snapshot to offer 救回快照, 编辑备注, 查看角色与卷宗, and 彻底删除 (which opens the existing irreversible purge confirmation dialog).
12. As a player opening a context menu near the bottom or right edge of the window, I want the menu to flip or clamp inside the window viewport, so that menu items are never clipped off-screen.
13. As a player with an open context menu, I want pressing `Esc`, clicking outside the menu, scrolling the list, or opening another dialog to dismiss the menu immediately without side effects.
14. As a player reviewing my snapshot timeline, I want to press `↑` and `↓` arrow keys to move the selection up and down through visible snapshots, so that I can inspect thumbnails and metadata rapidly without touching the mouse.
15. As a player pressing `↓` on the last item of a page (or `↑` on the first item), I want selection to advance cleanly to the first item of the next page (or last item of the previous page), so that keyboard browsing spans the whole timeline seamlessly.
16. As a player browsing snapshots with the keyboard, I want `Home` and `End` to jump to the first and last snapshot of the current page, so that navigation is effortless.
17. As a player with a snapshot selected, I want pressing `F2` to enter inline note editing immediately, so that renaming a snapshot matches standard Windows Explorer muscle memory.
18. As a player with a snapshot selected, I want pressing `Delete` in active views to move it to the recycle bin (with the existing undo toast), and pressing `Delete` on a deleted row in the recycle bin to open the irreversible purge confirmation dialog (never purging without confirmation).
19. As a player typing inside the search input, note editor, or settings text field, I want `↑`/`↓`/`F2`/`Delete`/`Home`/`End` to behave as normal text-editing keys and never hijack list navigation or delete snapshots.
20. As a player with any modal dialog open or a write operation busy, I want list keyboard shortcuts (`F2`, `Delete`, `↑`/`↓`) to be safely suppressed or gated so no unintended background mutations occur.
21. As a player about to restore a snapshot, I want the restore confirmation view to show explicit progress deltas between my live save and the target snapshot (level difference, playtime difference, rune difference, death count difference, and location change), so that I immediately understand what I am rolling back or advancing.
22. As a player about to restore an older snapshot that loses playtime or character levels compared to my current live save, I want the negative progress delta highlighted with a clear warning tone, so that I never accidentally lose hours of progress without realizing it.
23. As a player restoring when the live save is missing (rebuild mode) or unreadable/unparseable, I want the restore confirmation view to degrade gracefully without crashing or displaying misleading zero deltas.
24. As a player who accumulates many manual and automatic backups over months, I want to view my vault's storage usage breakdown inside Settings (total active/recycle snapshots, raw logical size, actual compressed blob size, compression savings percentage, and thumbnail storage size), so that I know how much disk space GraceVault uses.
25. As a player inspecting storage usage in Settings, I want a button to open the vault directory in Windows Explorer and a button to run expired recycle-bin cleanup immediately, so that I can audit or reclaim disk space transparently.
26. As a player inspecting storage stats, I want the calculation to be read-only and never slow down startup or block UI rendering, so that opening Settings remains instantaneous.

## Implementation Decisions

- **Modern Windows Folder Picker**: Upgrade the Windows export folder picker adapter in the platform layer to use COM `IFileOpenDialog` configured with folder-picking options (`FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST`), initial folder preselection, and proper STA COM lifecycle on the dedicated picker thread; fall back automatically to the existing legacy folder picker if `CoCreateInstance` fails.
- **Storage Stats Service Contract**: Add a read-only `VaultStorageStats` query on `AppService` (backed by a read-only summary query in `storage` plus filesystem size summation of blobs and thumbnails inside the vault directory). It never modifies SQLite, never bumps `state_version`, and returns accurate counts and byte totals even when thumbnails or optional directories do not yet exist.
- **Restore Progress Comparison Contract**: Extend the existing `CurrentSavePreview` and `RestorePreview` DTOs in `service` with parsed character summary comparison fields (runes, death count, and structured delta computation helper) derived purely from the already-parsed live save bytes and target snapshot record/bytes — zero extra disk writes and no change to restore commit semantics.
- **Headless Controller State for Context Menu, Keyboard Navigation & Storage Stats**:
  - Manage keyboard selection movement (next/previous item with cross-page wrapping, first/last on page) and context-menu eligibility/actions inside `AppModel` so all view/busy/modal gating rules remain headless and unit-testable.
  - Load `VaultStorageStats` asynchronously on a background executor when opening Settings (and refresh after manual expired-cleanup) so Settings open latency stays instant.
- **Tooltip & Context Menu Presentation**:
  - Implement a single reusable Tooltip overlay and Context Menu overlay in the GPUI UI layer with viewport-edge clamping, hover delay, keyboard-safe dismissal, and semantic `Palette` tokens (no raw hex).
  - Context menu actions reuse the exact existing `GraceApp` action handlers (`act_restore_preview`, `act_star`, `act_note_start`, `act_open_journal`, `act_export_selected`, `act_delete`, `act_rescue`, `act_purge_open`) so there is zero duplicated business logic.
- **Input & Modal Precedence**: Keyboard shortcuts (`↑`, `↓`, `Home`, `End`, `F2`, `Delete`) are strictly ignored whenever any text input is focused, any modal/overlay is open, or hotkey capture is active.

## Testing Decisions

- **Good test philosophy**: Verify external observable behavior through public contracts — never assert internal UI pixel coordinates or private helper internals.
- **Modules tested & seams**:
  1. `AppService` seam (sandbox + `FakeClock`): verify `VaultStorageStats` counts, raw vs compressed bytes, thumbnail bytes, and updates after save/delete/purge; verify `preview_restore` exposes accurate character comparison fields and gracefully handles missing/unreadable live saves.
  2. `AppModel` seam (headless controller integration tests): verify keyboard navigation (`next`/`prev` across page boundaries, `All`/`Starred`/`Recycle` views, empty lists), `F2`/`Delete` gating under busy/modal/recycle states, context-menu action availability matrix per view & row type (active, pinned restore point, deleted), restore-delta model presentation (loss warning vs gain vs missing live save), and async storage-stats loading & refresh.
  3. `b5_platform` seam: verify pure initial-folder resolution, path normalization, and error mapping without popping any real Win32 modal dialog during `cargo test`.
- **Prior art**: Follow the exact sandbox harness conventions in existing B1–B5 core and app controller test suites.

## Out of Scope

- Splitting large monolithic source files into submodules (covered by Batch 8).
- Custom tags / Boss grouping or UI vault directory migration (covered by Batch 9).
- Replacing fixed 6-item pagination with virtualized infinite scroll (covered by Batch 9).
- Windows Graphics Capture (WGC) or auto-updater / installer packaging (covered by Batch 10).

## Further Notes

- All manual verification during B7 development uses fast `debug` builds (`cargo build`); final verification at the end of the batch also verifies `cargo build --release` stays within US-76 size and cold-start budgets.
- Real Windows 11 visual verification should explicitly check: modern `IFileOpenDialog` appearance & cancel/select flow, Tooltip placement in both wide and 68 px rail mode, right-click menu clamping near window edges, and restore confirmation delta badges in both Light and Dark themes.
