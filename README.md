# ER-Save · GraceVault 法环存档助手

《艾尔登法环》存档管理桌面应用（Rust + GPUI）。对存档做带 BLAKE3 校验的原子快照、恢复、回收站、自动备份/修剪，并通过原生 Windows 集成提供托盘、全局热键、HUD 与开机自启。

仓库从旧 Tauri 版重构而来；**当前仓库只保留 Rust 核心与 GPUI 桌面壳**，不含旧前端/Tauri/构建产物/二进制测试夹具与历史包袱。

## 仓库结构

```
gracevault-core/     纯 Rust 核心（无 UI/GPUI 依赖）
  src/storage/       SQLite 索引 + zstd 快照 blob + 原子写/备份/索引恢复/迁移/tombstone/GC
  src/service/       打开/保存/还原/回收站/设置/自动备份、desktop 策略、B5 命令（卷宗/导出/位置/启动解析）
  src/elden/         SL2 存档解析、地图/地点/物品中英数据
  src/view_model.rs  列表/详情/状态视图模型
  src/auto_backup.rs 自动备份计划/冷却/修剪策略
  src/desktop.rs     单实例/自启/热键/托盘/关闭等纯策略
  tests/             B1–B5 集成/安全/旧语料测试
gracevault-app/      GPUI 桌面应用（gpui-kit 1.0）
  src/main.rs        启动、参数/路径、窗口、单实例、初始化顺序
  src/model.rs       AppModel 状态机、命令、后台任务/结果、设置/卷宗/导出/启动
  src/app.rs         GPUI 壳、动作分发、模态与快捷键编排
  src/ui/            顶栏/侧栏/列表/详情/模态/控件/主题
  src/platform.rs    DPI/路径/提示音/缩略图采集/系统主题
  src/desktop/       托盘/全局热键/自启/单实例/窗口/日志（Windows API）
  src/b5_platform.rs 原生目录/文件选择框、ShellExecute 启动、资源管理器打开/定位、Steam 探测
  src/hud.rs         HUD 提示/轻提醒窗口
  src/assets.rs      精简嵌入式 SVG 图标源（按需打包，替代全量图标包）
  assets/            应用图标（.ico/.png）
  tests/             model_b2–b5 控制器集成测试
```

## 构建与测试

要求：Windows 10/11 x64、Rust stable（edition 2024，cargo）、Visual Studio MSVC Build Tools + Windows SDK。首次构建需要联网拉取 crates；完整 release 构建在开发机上约数分钟。

```powershell
# 直接在仓库根目录运行（开发构建）
cargo run

# 发布构建 → target\release\gracevault-app.exe
cargo build --release

# 核心测试
cargo test -p gracevault-core

# 应用测试（4 个需要前台沙盒游戏窗口的缩略图用例默认 ignored）
cargo test -p gracevault-app -- --test-threads=1
```

## 运行

```powershell
# 直接运行（生产默认路径）
target\release\gracevault-app.exe

# 隔离沙盒运行（开发/测试推荐，不碰真实数据）
target\release\gracevault-app.exe `
  --vault-dir D:\path\to\sandbox\vault `
  --save-root D:\path\to\sandbox\saves `
  --log-dir D:\path\to\sandbox\logs `
  --autostart-value GraceVaultB4Test-local
```

- 默认 vault：`%LOCALAPPDATA%\GraceVault\vault`（与旧 Tauri 版一致）；存档：`%APPDATA%\EldenRing`；日志：`%LOCALAPPDATA%\GraceVault\logs`。
- 生产自启注册表值：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\GraceVault`。测试/预览务必传 `--autostart-value GraceVaultB4Test-*`，避免触碰真实值。
- **首次用新版打开旧 Tauri vault 会自动迁移**（生成 `index.db.pre-migration-*.bak`），迁移后旧 Tauri 不能再打开同一个库；升级前先备份 `%LOCALAPPDATA%\GraceVault` 并先做副本演练。需要保留旧版可打开性时不要直接对真实库启动。
- 若从受限/沙盒目录复制构建产物运行，请把 exe 复制到普通用户目录（如桌面子目录）后再运行，避免继承 Low Mandatory Level 导致写入真实 `%LOCALAPPDATA%\GraceVault` 报 `拒绝访问 (os error 5)`。

## 当前状态（2026-12-22）

- 功能：B1–B5 已落地（核心/主旅程/自动备份/档案/只读/卷宗/导出/打开位置/启动游戏/设置/托盘热键/HUD 等）；已完成发布级性能优化、后台零空转改造、全局 panic hook、测试钩子隔离与 GitHub Actions CI/Release 流水线。
- 验证：核心与应用自包含单元/集成测试全部通过；debug 默认开启测试钩子便于日常开发测试，release 默认关闭纯测试钩子（可用 `--features test-hooks` 显式开启）。
- **发布/性能指标已达标（US-76 PASS）**：release exe ≈32.93 MiB（目标 ≤33.5 MiB），冷启动首帧 ≈0.20 s（进程拉起到首帧 ≈0.22 s，目标 ≈0.51 s），托盘与热键就绪 ≈0.23 s，+3 s 工作集 ≈65.38 MiB（目标 ≈68.8 MiB）。
- **真实旧 Tauri 迁移/旧 exe 退役/回退演练尚未执行**；需备份、用户明确同意后按 runbook 进行，当前不应直接替换旧版。
- 其他待实机人工验证项：完整无障碍遍历、真实《艾尔登法环》/EAC/HDR 全屏 HUD、物理热键、托盘点击、关机注销、真实开机自启；Windows 二进制代码签名尚未配置。
- 本仓库是核心源码仓库，不含原 `migration/evidence`、设计文档、脚本、原型与历史构建产物。

## License

MIT（见 [LICENSE](LICENSE)）。
