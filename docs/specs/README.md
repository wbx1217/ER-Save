# GraceVault (ER-Save) 演进规范索引（B7–B10）

本目录沉淀从“功能完工（B1–B6）”迈向“精品 Windows 原生桌面软件”的 4 个分批规范（遵循 `/to-spec` 模板，后续可直接导入 GitHub Issues 或由 `/implement-spec` 逐批推进）。

| 批次 | 规范文档 | 核心目标 | 依赖关系 | 当前状态 |
| --- | --- | --- | --- | --- |
| **B7** | [b7-ux-polish.md](./b7-ux-polish.md) | 桌面原生体验速赢：Win11 现代选框、Tooltip、右键菜单与键盘效率导航、还原进度差异高亮、保险库空间占用统计 | 独立（基于当前 B1–B6 + 性能优化基线） | 已完成（分支 `feat/b7-ux-polish`） |
| **B8** | [b8-modular-architecture.md](./b8-modular-architecture.md) | 架构模块化拆分 & 统一 UI 原子组件库（零行为回归） | 建议在 B7 后、B9 前落地 | 已规划 |
| **B9** | [b9-player-features.md](./b9-player-features.md) | 核心玩家深度能力：轻量标签系统、UI 切换/迁移保险库目录、大列表连续滚动、关于页与诊断摘要 | 依赖 B8 清晰模块边界 | 已规划 |
| **B10** | [b10-capture-and-release.md](./b10-capture-and-release.md) | 真机图形采集（WGC + GDI 兜底）与正式分发闭环（更新检查、便携包/安装器、签名预留） | 独立于 B9（可在真机实测后实施） | 已规划 |
