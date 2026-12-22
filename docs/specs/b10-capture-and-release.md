# Batch 10 (B10) Spec — 真机图形采集升级与正式分发闭环

## Problem Statement

在真实玩家电脑与《艾尔登法环》实战环境下，当前仍存在三个“产品最终交付”层面的短板：
1. 现有游戏缩略图采集仅依赖 GDI `PrintWindow`/`BitBlt`，在《艾尔登法环》的 Direct3D 12 独占全屏、Flip Model 或 HDR 模式下容易抓到纯黑画面而退化为无缩略图。
2. 当前发布产物只是一个裸可执行文件，没有非侵入式版本更新提示，玩家无法得知新版本修复与改进。
3. 缺少面向普通玩家的清晰分发形态（便携压缩包 + Windows 标准安装程序）与代码签名接入位，直接下载裸 exe 容易触发 Windows SmartScreen 拦截并提高使用门槛。

## Solution

围绕真实游戏兼容性与公开软件交付，完成最后一公里闭环：
1. **Windows Graphics Capture (WGC) 缩略图采集 + GDI 兜底**：优先通过 Windows 10/11 原生 Graphics Capture API 单帧抓取前景 `eldenring.exe` 窗口画面（兼容 D3D12 / 无边框 / HDR 色调映射），失败或系统不支持时无缝降级回现有 GDI 路径，仍严格保持“绝不阻塞、绝不抢焦点、绝不因抓帧失败影响备份、1.5 s 超时保护”不变量。
2. **非侵入式版本更新检查**：提供可选的“检查更新”能力（手动触发 + 可在设置关闭的启动后低优先级异步检查），对接 GitHub Releases 元数据，仅在发现新版且未被用户“忽略此版本”时于应用内轻提示展示更新日志与跳转链接；离线或网络失败完全静默，绝不影响任何本地存档功能。
3. **标准化打包与发布流水线**：扩展 Release 工作流同时产出便携版 ZIP 与 Windows 安装程序（含开始菜单快捷方式、干净卸载不误删用户 vault），预留可选 Authenticode 代码签名步骤（通过 CI Secrets 自动启用），并附带 SHA-256 校验和与发布说明。

## User Stories

1. As a player running ELDEN RING in Direct3D 12 fullscreen or HDR mode, I want automatic timed snapshots to reliably capture a clear 960×540 game thumbnail via Windows Graphics Capture, so that my snapshot timeline is visually recognizable instead of blank.
2. As a player on an older Windows build or environment where WGC is unavailable or blocked by anti-cheat, I want thumbnail capture to automatically fall back to GDI and ultimately degrade cleanly to no thumbnail without delaying, failing, or retrying the save backup itself.
3. As a player playing ELDEN RING with EAC enabled, I want thumbnail capture to remain strictly read-only, non-activating, and bounded by a strict timeout, so that it never interferes with gameplay, frame pacing, or anti-cheat.
4. As a player, I want GraceVault to optionally check GitHub Releases in the background (well after first frame) and let me know gently when a newer version is available, so that I don't miss important bug fixes or compatibility updates.
5. As a privacy-conscious or offline player, I want to disable automatic update checks in Settings and still trigger manual "检查更新" whenever I wish, with offline failures handled quietly when automatic and clearly when manual.
6. As a player notified about a new version, I want to view the release version and summary, open the official download page in my browser, or choose "忽略此版本" so I am not nagged repeatedly.
7. As a player downloading GraceVault for the first time, I want a choice between a clean portable ZIP (extract and run) and a standard Windows installer (with Start Menu shortcut and clean uninstaller that preserves my backup vault by default), so that installation matches my preference.
8. As a release maintainer tagging a new version, I want GitHub Actions to automatically run all checks, build both portable ZIP and installer packages, optionally sign binaries when signing secrets are configured, enforce binary size budgets, and publish checksums to GitHub Releases.

## Implementation Decisions

- **Pluggable Capture Pipeline with Strict Fallback**:
  - Define a minimal internal thumbnail-capture backend trait in the platform layer with two ordered backends: WGC single-frame capture (Windows 10 1903+ WinRT Graphics Capture, borderless capture flag where supported, non-blocking timeout) followed by the existing GDI `PrintWindow`/`BitBlt` backend.
  - Reuse the existing foreground `eldenring.exe` process check, uniform/black-frame rejection heuristic, 16:9 center crop, 960×540 resize, JPEG encoding, and `catch_unwind` panic suppression guard across both backends.
- **Update Checker Contract**:
  - Keep version parsing, semantic version comparison, ignored-version persistence (stored in `settings` or `ui_state`), and release-info DTOs as pure core logic; keep HTTP fetching isolated in a tiny async adapter invoked strictly off the main thread and delayed well after startup so cold start and idle working set are unaffected.
  - Never auto-download or self-execute unsigned binaries from the internet; open the official release URL in the system browser only on explicit user click.
- **Packaging & Signing Pipeline**:
  - Add installer definition (e.g., Inno Setup or NSIS script) that installs per-user by default (no forced UAC elevation required), registers clean uninstall metadata, and explicitly preserves `%LOCALAPPDATA%\GraceVault` on uninstall unless the user opts in.
  - Extend the GitHub Actions release workflow to package both `GraceVault-vX.Y.Z-windows-x64-portable.zip` and `GraceVault-vX.Y.Z-windows-x64-setup.exe`, run optional `signtool` signing when certificate secrets exist, and publish `SHA256SUMS.txt`.

## Testing Decisions

- **Good test philosophy**: Isolate OS graphics APIs and network HTTP behind minimal injectable seams so fallback logic, frame validation, and semver/ignore policies are 100% deterministic in automated CI without needing a live game or live GitHub API.
- **Modules tested & seams**:
  1. `platform` capture seam: inject fake capture backends (WGC succeeds; WGC fails → GDI succeeds; WGC returns blank/black frame → GDI succeeds; both fail → `None`; backend panics → `None` with panic hook suppressed) and verify final JPEG output & invariants.
  2. Core update-policy seam + `AppModel` seam: test semver comparison (newer/same/older/prerelease), ignored-version suppression, auto-check toggle, manual check loading/error/up-to-date states, and silent failure on background auto-check using injected fake release metadata.
  3. Packaging verification: verify installer script builds cleanly in Windows CI and release workflow passes size/checksum checks.
- **Prior art**: Extend existing `platform.rs` thumbnail tests and `model_b4`/`b5` controller tests; keep real-game WGC + EAC + HDR checks in the manual verification checklist.

## Out of Scope

- Silent in-place self-updating executable replacement (browser download of official GitHub Release keeps security model simple and transparent).
- DirectX hook / DLL injection into `eldenring.exe` (strictly forbidden due to Easy Anti-Cheat safety).
- macOS or Linux packaging (GraceVault targets Windows 10/11 x64).

## Further Notes

- Before enabling WGC by default, verify on a real Windows 11 machine running《艾尔登法环》with EAC + HDR that WGC captures cleanly without triggering any yellow capture border flash (using `IsBorderRequired = false` on Windows 11 / Win10 2104+) and without impacting game frame pacing.
