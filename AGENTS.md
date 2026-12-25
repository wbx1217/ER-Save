# AGENTS.md — ER-Save (法环存档管理)

《艾尔登法环》Windows 桌面存档管理工具（Rust + GPUI 1.0）。本仓库为从旧 Tauri 版重构后的纯 Rust 核心与 GPUI 桌面壳，无前端/Tauri 遗留。

---

## 1. 工作区与模块地图

双 crate Workspace（见 `Cargo.toml`，默认成员 `gracevault-app`；目标平台 Windows 10/11 x64）：

| 路径 | 职责 | 关键约束 |
| --- | --- | --- |
| `gracevault-core/` (edition 2021) | 纯 Rust 无头核心：存储、业务、存档解析、纯策略与视图归约 | **严禁引入 UI / GPUI 依赖** |
| `gracevault-core/src/storage/` | `Vault` 模块组（`mod`/`blobs`/`schema`/`recovery`/`maintenance`/`snapshots`/`mutations`）：SQLite (`index.db`) + zstd 关键帧/增量 blob (`blobs/*.zst`) + BLAKE3 + 缩略图 (`thumbs/*.jpg`) + 滚动备份 (`index.db.bak`/`.bak.1`) + `purge-tombstones.jsonl` + 迁移/恢复/GC | 仅用注入的 `Clock`；禁止 `Utc::now()` |
| `gracevault-core/src/service/` | `AppService`（唯一业务门面）：`snapshots`、`restore`、`recycle`、`settings`、`auto_backup`、`b5`（角色详情/导出/位置/启动目标解析） | 全操作经单一 `Mutex<Inner>` 串行化；`b5` 对 vault 只读 |
| `gracevault-core/src/elden/` | SL2/`.co2` 存档扫描、角色/属性/装备解析、地图/地点/物品中英数据 (`items_zh.tsv`) | 扫描入口支持注入 `save_root` (`discover_profiles_in`) |
| `gracevault-core/src/view_model/` | `All`/`Starred`/`Recycle` 三视图过滤、搜索解析 (`query`)、排序、分页（6 条/页）、计数与选中回退纯 reducer (`reducer`) | 纯函数：无 I/O、无时钟 |
| `gracevault-core/src/auto_backup.rs` | 自动备份决策机（进/退游戏、定时、30 s 失败重试与单次提示去重） | 纯逻辑：外部注入探测、时钟与截图 |
| `gracevault-core/src/desktop.rs` | 热键校验、F9 3 秒双击确认、关闭策略、托盘视图模型、自启命令、单实例名、日志脱敏 | 纯逻辑：无 OS/注册表副作用 |
| `gracevault-app/` (edition 2024) | GPUI 单壳桌面应用 (`gpui-kit =1.0.0`) + Win32 原生集成 | `lib.rs` 暴露无头模块供测试；`main.rs` 额外包含 `app`/`ui`/`hud` |
| `gracevault-app/src/model/` | `AppModel` / `AppState` 无头 UI 状态机（`mod`/`format`/`types`/`jobs`/`state`/`data`/`view`/`snapshots`/`restore`/`recycle`/`settings`/`desktop_ops`/`b5`） | **无 GPUI 依赖**，可脱离窗口单测 |
| `gracevault-app/src/app/` | `GraceApp` GPUI 壳（`mod`/`workers`/`desktop_events`/`hotkeys_tray`/`keyboard`/`snapshots`/`settings`/`journal_export`）：输入实体、焦点、快捷键、后台任务、托盘/热键 | 前台主线程运行 |
| `gracevault-app/src/ui/` | 界面渲染：`mod.rs`、`topbar`、`sidebar`、`list`、`inspector/`（`detail`/`confirm`/`success`/`error`）、`modals/`（`settings*`/`journal`/`lightbox`/`purge`/`profile_menu`/`close_confirm`/`shortcuts`/`export_confirm`）、`widgets` | 全部颜色/间距走 `theme::Palette`，禁止硬编码色值 |
| `gracevault-app/src/assets.rs` | `AppAssets` 极简图标源（`icon_assets!` 仅打包实际使用的 28 个 SVG 图标，不引入 `Assets`/`AllAssets` 默认全量包） | 含单测校验全部已用 `IconName` 非空 |
| `gracevault-app/src/theme.rs` | 两层 Design Tokens（温润暖白浅色默认 / 暖黑曜石深色）、5 档标准 Type Ramp、字体回退与 WCAG 2.1 / $\Delta L^*$ / 色相隔离单测 | 由 `lib` 导出，`bin` 直接复用 |
| `gracevault-app/src/hud.rs` | 右上角非激活置顶 HUD (`WS_EX_NOACTIVATE` + 默认穿透，2.2 s 自动隐藏) | 仅限 GPUI 主线程；严禁抢焦点 |
| `gracevault-app/src/platform.rs` | 系统主题、减弱动画、GDI/PrintWindow 缩略图采集、致命错误弹窗、`test_hook_env` 隔离与 `catch_unwind` panic 抑制守卫 | 由 `lib` 导出，`bin` 直接复用（已彻底移除提示音） |
| `gracevault-app/src/desktop/` | Win32 集成：`instance`（单实例）、`hotkeys`、`tray`、`autostart`、`logging`、`window`（含 Win11 DWM 标题栏同色融合） | `TrayController`/`HotkeyManager` 必须在 GPUI 主线程创建/更新/释放 |
| `gracevault-app/src/b5_platform.rs` | 原生目录/文件选择框、`ShellExecuteW` 启动游戏、Explorer 打开/定位文件 | 同步 Win32 调用，单测不得弹出真实窗口或拉起外部进程 |

> 注意：`gracevault-app/src/lib.rs` 导出 `assets`、`b5_platform`、`desktop`、`model`、`platform`、`theme`，`main.rs` 直接复用 `gracevault_app::*`（不再重复声明 `mod platform`/`mod theme`），仅在 `bin` 中包含 `app`、`ui`、`hud`。

---

## 2. 架构数据流与线程模型

1. **单向分层**：`storage::Vault` → `service::AppService` → 无头策略 (`view_model`/`auto_backup`/`desktop`) → `model::AppModel` → `app::GraceApp` & `ui/*`。
2. **后台写任务协议**：`AppModel` 对慢写操作采用 `begin_*`（返回 `Send` Job）→ GPUI 后台执行器调用 `AppService` → 回到主线程 `finish_*` 更新状态并 `cx.notify()`。`state.busy` 保证常规写操作互斥；托盘快捷保存单独通过 `quick_saves_in_flight` 计数以防与退出/F9 竞态。
3. **Win32 事件回流与零空转后台轮询**：热键、托盘与单实例唤醒回调只向无界 `mpsc` 通道发送 `DesktopEvent`，绝不在回调中阻塞；主线程定时器调用 `desktop::drain_events` 统一分发。`start_auto_worker` 与 `start_system_theme_poll` 的进程枚举、盘面档案扫描、SQLite 探测和注册表读取均在 `background_executor` 执行，主线程通过 `apply_background_profiles` 差量比对后按需 `cx.notify()`，静默待机零无效重绘。
4. **启动顺序（`main.rs`，不可随意调换）**：记录 `Instant` 起点 → 解析参数/环境变量 → **最先获取单实例锁 (`acquire_or_wake`)** → 初始化日志并安装全局 panic hook（自动脱敏写日志 + 弹窗，且忽略缩略图采集的 `catch_unwind`）→ `AppModel::open` → 读取真实 HKCU 自启注册表并同步设置 → 启动 GPUI `application().with_assets(AppAssets).run(...)` → `init(cx)` + `hud::init(cx)` → 立即 `open_window` 并把 `InstanceGuard` 移入 `DesktopRuntime` → 首帧渲染完成后（~16 ms 延后，或设置变更时按需懒初始化）在主线程注册全局热键与创建系统托盘。

---

## 3. 核心不变量与安全红线

- **存档身份与路径**：唯一身份为 `{steam_id, filename}`（17 位 SteamID64 + 纯文件名），路径永远由 `save_root.join(steam_id).join(filename)` 校验后拼出，**绝不信任调用方传入的 `full_path`**。
- **存储与恢复安全**：
  - 每个 `(steam_id, filename COLLATE NOCASE)` 至多一个活跃 `pre_restore` 还原点（部分唯一索引约束，同一 `BEGIN IMMEDIATE` 事务内先降级旧还原点再插新的）。
  - 物理删除前必须先将记录 fsync 写入 `purge-tombstones.jsonl`，删除后重写滚动备份 `.bak`/`.bak.1`。
  - `open_recovering` 仅在真正损坏 (`CORRUPT`/`NOTADB`/完整性校验失败) 时回退备份；`BUSY`/`LOCKED`/权限/IO 错误原样报错，绝不丢数据重建。
  - 还原提交点是保留只读属性的原子重命名；`ServiceError` 必须如实携带 `target_written`、`new_restore_point_id`、`demoted_restore_point_ids`，`OutcomeUncertain` 禁止自动重试。
- **零污染真实数据**：
  - 开发运行、手工验证、自动化测试**严禁**触碰真实 `%LOCALAPPDATA%\ER-Save`、`%APPDATA%\EldenRing` 和生产注册表项 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ER-Save`。
  - 必须显式传沙盒路径与 `--autostart-value ERSaveTest-*`。
  - 打开旧 Tauri vault 会触发**不可逆迁移**（虽然会先生成 `index.db.pre-migration-*.bak`），未经用户明确同意不得对真实库启动新版。
- **HUD 与焦点**：HUD 永远是非激活窗口（`WS_EX_NOACTIVATE`），禁止对其调用 `SetForegroundWindow`/`SetFocus`/`activate_window`；主窗口关闭时 `hud.rs` 的 `on_window_closed` 观察者负责清理隐藏 HUD，防止残留后台进程。

---

## 4. 常见改动下手指南

- **新增/修改核心业务能力**：
  1. 在 `gracevault-core/src/storage/`（如需持久化/schema）和 `service/` 实现，并用 `FakeClock` + `ServiceConfig::sandbox` 在 `gracevault-core/tests/` 补测试。
  2. 在 `gracevault-app/src/model/` 对应子模块增加状态/命令（慢写走 `begin_*`/`finish_*`），并在 `gracevault-app/tests/model_b*.rs` 补无头控制器测试。
  3. 在 `gracevault-app/src/app/` 对应子模块接线，在 `ui/*` 渲染并维护 `FocusHandles` 焦点流转。
- **修改列表/搜索/分页/计数/选中规则**：只改 `gracevault-core/src/view_model/`，同步补 `gracevault-core/tests/view_model_b1.rs`。
- **修改自动备份或桌面策略**：纯规则放 `gracevault-core/src/{auto_backup,desktop}.rs`（测试在 `tests/{auto_b3,desktop_b4}.rs`），Win32 副作用放 `gracevault-app/src/desktop/` 或 `platform.rs`。
- **测试套件分层约定**：`b1` 核心存储/服务/迁移/视图模型，`b2` 主界面控制器，`b3` 自动备份/HUD/缩略图，`b4` 桌面集成（托盘/热键/单实例/自启/关闭），`b5` 卷宗/导出/打开位置/启动游戏，`b7` 桌面体验升级（`b7_core` 存储统计/还原进度差，`model_b7` 键盘导航/右键菜单/清理与存储统计状态机）。存储故障注入通过 `storage::__test_fail_next_*` 线程局部钩子完成。

---

## 5. 构建、测试与运行（Windows PowerShell）

```powershell
# 核心测试（纯无头、沙盒化，可并行）
cargo test -p gracevault-core

# 应用测试（必须单线程：desktop/* 含进程级 Win32 路由/日志/自启测试状态）
cargo test -p gracevault-app -- --test-threads=1

# 仅跑无头控制器集成测试（跳过需 Win32 运行环境的 lib/bin 测试）
cargo test -p gracevault-app --test model_b2 --test model_b3 --test model_b4 --test model_b5 --test model_b7

# 构建
cargo build
cargo build --release   # 产物：target\release\er-save.exe（打包复制为 法环存档管理.exe）

# 隔离沙盒运行（推荐，绝不触碰真实存档/vault/注册表）
cargo run -- `
  --vault-dir D:\path\to\sandbox\vault `
  --save-root D:\path\to\sandbox\saves `
  --log-dir D:\path\to\sandbox\logs `
  --autostart-value ERSaveTest-local
```

**已知构建与运行注意点**：
- `Cargo.toml` 中 `[profile.dev]` 面向日常快速调试构建，保留 `libsqlite3-sys`/`zstd-sys` 的 `debug = false` 以规避 MSVC 14.44 + 长路径下的 `D8050` 错误（**不要随意删掉**）；`[profile.release]` 采用 `opt-level = "z"`、`lto = "fat"`、`codegen-units = 1`、`strip = true`，对 `blake3`/`zstd-sys` 保留 `opt-level = 3`，并刻意保留 `panic = "unwind"` 以保证缩略图采集的 `catch_unwind` 生效。
- `gracevault-app/src/platform.rs` 中有 4 个 `#[ignore]` 缩略图测试，需要特定前台沙盒游戏窗口，平时跳过即可。
- 环境变量与测试钩子分级：
  - **正式/运维参数（debug & release 均可用）**：CLI `--vault-dir`/`--save-root`/`--log-dir`/`--autostart-value`/`--theme`/`--size`，以及 `ER_SAVE_VAULT_DIR`、`ER_SAVE_SAVE_ROOT`、`ER_SAVE_LOG_DIR`、`GV_THEME`、`GV_REDUCE_MOTION`、`GV_HUD_CLICK_THROUGH`。
  - **纯测试钩子（仅 debug 或 `--features test-hooks` 生效）**：`GV_B5_EXPORT_DIR`、`GV_HUD_LOG`、`GV_TRAY_AUTOSAVE`、`GV_AUTOSTART_VALUE`（以及 `#[ignore]` 测试中的 `GV_THUMB_TEST_OUT`）。
- 若从受限/沙盒目录复制 exe 到普通目录再手动运行，注意避免继承 Low Mandatory Level 导致写入 `%LOCALAPPDATA%` 报 `os error 5`。

---

## 6. 当前已知待办与维护约定

- **已完成工程优化**：体积/冷启动/内存深度优化已落地（release exe ≈19.64 MiB、LRU 缩略图缓存上限 8 张、隐藏至托盘自动清缓存并裁剪工作集、SQLite 1 MiB 缓存上限），`GV_*` 纯测试钩子已由 `test-hooks` feature 隔离，已补齐全局 panic hook 与 `.github/workflows/{ci,release}.yml`。
- **待人工实机验收项**：真实游戏/EAC/HDR 全屏 HUD 与真实旧 Tauri 库副本迁移/回退演练尚未执行；Windows 代码签名尚未配置。
- **维护约定**：当 crate 边界、核心不变量、启动顺序或测试命令发生变化时，请同步更新本文件；避免在此写入易过时的精确测试数量或代码行号。
