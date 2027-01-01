# 文档索引地图（docs/README.md）

本文件是《妹！生活 ～単色～》Rust 重构工程的**唯一全局文档导航中心**。所有文档按功能领域进行模块化收归：

> **状态（2027-01-01，基线 `a65a12a`）**　主干为 9 个 crate 的纯 Rust `wolf-shell` 六端架构（Workspace `0.2.0`，Windows / Android / iOS / HarmonyOS NEXT / Linux x86_64 / macOS arm64）；历史 Godot 前端与 `wolf-gdext` 已归档至本地 `work/backup/godot-legacy-c98fc04/`。
> 最新已发布的 [v0.1.5](../CHANGELOG.md) 为升级测试起点，`v0.2.0` 尚未创建 tag / Release。六端统一发包入口已重构为 `tools/package/tui/`（`release-six`），CI 7/7 全绿（`caf1ae2` run `53141465282`）。
> 需要“现在是什么状态”时，先读 [HANDOFF_M0.md](HANDOFF_M0.md) §11.1，再按下面的索引下钻。

```mermaid
graph LR
    Root["docs/"] --> Core["核心交接与基线"]
    Root --> Plans["plans/ (架构与演进方案)"]
    Root --> Engine["engine/ (核心引擎规范)"]
    Root --> Frontend["frontend/ (纯 Rust wolf-shell)"]
    Root --> Release["release/ (三端打包与资产)"]
    Root --> Reviews["reviews/ (审查与修复台账)"]
    Root --> Milestones["milestones/ (M0-M17 研发记录)"]
    Root --> RE["re/ (逆向工程底稿)"]
    Root --> Research["research/ (调研与前置实验)"]
    Root --> Translations["translations/ (多语言 TSV)"]
    Root --> Guide["guide/ & wiki/ (攻略与数值百科)"]
    Root --> Archive["archive/ (历史归档区)"]
```

---

## 0.1 本地工作区（不入库）

以下目录被 `.gitignore` 屏蔽，只存在于本机：**新增文件不入库**，但目录里**已入库的现行文档仍随仓库分发**，
历史细节也按 AGENTS.md 约定留在本地。引用它们时写明"本地留存"，不要让读者以为克隆后能看到。

| 目录 | 性质 | 入库内容 |
|---|---|---|
| `plans/` | 方案与工单工作区 | 现行设计方案（3 篇） |
| `reviews/` | 审查与修复台账工作区 | 主审查源、修复交接、历轮 FIX_REPORT |
| `research/` | 调研与实证工作区 | `M7_PRNG.md`、`media_delta_compression_standard_feasibility.md` |
| `攻略文档/` | 网友攻略原始素材 | 无（结论已折算进 `guide/`） |
| `相关链接.txt` | 外部链接清单 | 无（私密链接表） |

---

## 0. 状态约定

| 状态标签 | 说明 |
|---|---|
| **现行 · 先读** | 现行且必须优先阅读的入口或核心规范 |
| **现行 · 权威** | 核心架构与逻辑事实来源，结论与数据可直接引用 |
| **现行 · 记录** | 现行的任务进度台账或执行日志 |
| **历史研发** | 研发攻坚阶段的历史备忘与推导过程（以现行规范为准） |
| **已归档** | 已被新设计或总报告取代，移入 `docs/archive/` 作为证据链保留 |

---

## 1. 核心交接与协作规范（先读）

| 文档 | 状态 | 内容与定位 |
|---|---|---|
| [HANDOFF_M0.md](HANDOFF_M0.md) | **现行 · 先读** | 全局交接总览：基线 `a65a12a`、六端架构地图、实测硬事实、世代差异、陷阱指南、当前状态摘要（历史 §11.1–§11.3 已归档） |
| [HANDOFF_PROGRESS.md](HANDOFF_PROGRESS.md) | 现行 · 记录 | 活跃进度日志（M17–M20 / 2026-12-30 起；M0–M16 完整历史见 [archive/HANDOFF_PROGRESS_M0_M16.md](archive/HANDOFF_PROGRESS_M0_M16.md)） |
| [BASELINE.json](BASELINE.json) | **现行 · 权威** | 自动化测试与一致性校验基线（包含 Game.dat 字段、公共事件、地图事件及 DXArchive 统计） |
| [REFERENCE.md](REFERENCE.md) | 现行 · 参考 | 日文原版资源路径、攻略参考链接、10 张实机截图与存档样本索引 |
| [../AGENTS.md](../AGENTS.md) | **现行 · 必读** | 自动化开发与协作约定（写作用域隔离、测试路径要求、不抢前台、内容安全） |
| [../CONTRIBUTING.md](../CONTRIBUTING.md) | 现行 · 指南 | 开发者贡献指南（环境准备、源码编译、测试流程、规范约束） |
| [../CHANGELOG.md](../CHANGELOG.md) | 现行 · 历史 | 版本发布与变更日志（语义化版本控制） |
| [../DISCLAIMER.md](../DISCLAIMER.md) | 现行 · 法律 | 原作知识产权与非商业研究免责声明、纯代码与商业资产隔离原则 |

---

## 2. 架构方案与演进规划（[plans/](plans/README.md)，本地工作区）

存放重大架构重构、功能演进、移动端移植及交互优化方案（RFC/Plan）：

- [plans/README.md](plans/README.md) — 方案目录索引
- [plans/android_ui_and_interaction_optimization_plan.md](plans/android_ui_and_interaction_optimization_plan.md) — 安卓端触控交互优化与缺陷修复方案（OPT-01~05, BUG-06）
- [plans/new_features_ui_ux_design_spec.md](plans/new_features_ui_ux_design_spec.md) — 五项新增前端的验收契约（Backlog / QuickDock / QuickSettingsPanel / 显示辅助 / 触控反馈）
- [plans/code_review_167841a8_and_creative_optimization_roadmap.md](plans/code_review_167841a8_and_creative_optimization_roadmap.md) — 无损差分 v2 验收报告 + 10 维度优化路线图

---

## 3. 核心引擎规范与行为契约（[engine/](engine/README.md)）

收拢游戏字节码解释器、指令集及底层系统行为的权威规范：

- [engine/README.md](engine/README.md) — 引擎规范导航
- [engine/ENGINE_BEHAVIOR.md](engine/ENGINE_BEHAVIOR.md) — **引擎行为全局规范**（Sys 变量寻址、Magic 地址、并发调度、定屏视口与音频语义）
- [engine/RE_GAME_EXE.md](engine/RE_GAME_EXE.md) — 原版 Game.exe 静态反编译与逆向分析记录
- [engine/OPCODE_122.md](engine/OPCODE_122.md) — Opcode 122（变量操作/算术运算/字符串指针）解码规范
- [engine/OPCODE_220_SAVE.md](engine/OPCODE_220_SAVE.md) — Opcode 220（存读档/校验和/路径注入）契约与无损往返

---

## 4. 前端与跨平台宿主架构（[frontend/](frontend/README.md)）

纯 Rust `wolf-shell`（9-crate workspace，`crates/wolf-shell/src/platform/` 覆盖桌面 `rfd`/`gilrs` 与移动零依赖适配）与原生宿主契约；历史 Godot 4.7.2 文档（`GODOT_MIGRATION.md`、`GODOT_DEBUGGING.md`）已归档至本地 `work/backup/godot-legacy-c98fc04/`：

- [frontend/README.md](frontend/README.md) — 前端架构总览、平台适配层与快速构建
- [v0.1.5 与 Rust 前端行为对照](frontend/GODOT_015_PARITY.md) — F4 恢复、其他已复现操作与待核实的差异
- [frontend/rust_shell_rfc.md](frontend/rust_shell_rfc.md) — **纯 Rust `wolf-shell` 架构 RFC**（桌面单文件 / Android `GameActivity` / iOS Metal 壳）
- [IOS_METAL_SHELL.md](IOS_METAL_SHELL.md) — iOS Metal 壳宿主与 ProMotion `CADisplayLink` 契约
- [../android-shell/README.md](../android-shell/README.md) — Android `GameActivity` 宿主、纯 release 正式签名与 `shortEdges` 刘海屏适配
- [../harmony-shell/README.md](../harmony-shell/README.md) — HarmonyOS NEXT ArkTS Stage 宿主、`auto_rotation_landscape` 双横屏与未签名 HAP 构建
- [frontend/MCP_AUDIT_PROBE.md](frontend/MCP_AUDIT_PROBE.md) — 早期 Godot 阶段 MCP 运行时探针记录（历史参考）

---

## 5. 发布流水线与资产管理（[release/](release/README.md)）

纯 Rust `wolf-shell` 六端发包（`release-six`）、安装器构建、签名审计与仓库资产清单；历史 Godot 打包文档与脚本（`GODOT_TEMPLATE.md` 等）已归档至本地 `work/backup/godot-legacy-c98fc04/`：

- [release/README.md](release/README.md) — 发布流水线总览
- [release/MULTIPLATFORM_RELEASE_TASKS.md](release/MULTIPLATFORM_RELEASE_TASKS.md) — M12–M17 多端发行准备、实机验收与 HarmonyOS NEXT 预研
- [release/PACKAGING.md](release/PACKAGING.md) — **全平台打包指南**（Windows 流式 ZIP/NSIS、Android 纯 release 正式签名 APK、iOS 注入流水线、OHOS/Linux/macOS 入口与历史 0.1.0–0.1.5 台账）
- [release/IOS_PRIVATE_BUILD.md](release/IOS_PRIVATE_BUILD.md) — iOS 未签名 shell IPA：`ios-shell-unsigned.yml`、流式 Data 注入与 Sideloadly 安装
- [release/PACKAGE_TUI.md](release/PACKAGE_TUI.md) — 六端统一打包 TUI（`tools/package/tui/`：`release-six`、`linux-ci`、`macos-ci`、`ohos`、`--matrix`）
- [../tools/package/linux-packager/README.md](../tools/package/linux-packager/README.md) — Linux x86_64 离线容器封装（Actions → Docker `AppImage`/`.tar.gz`）
- [release/ASSETS.md](release/ASSETS.md) — 素材导出工具 `wolf-cli assets`、媒体清单与数据库资源提取规范
- [release/PROJECT_ASSETS.md](release/PROJECT_ASSETS.md) — 仓库资产盘点与清理台账

---

## 6. 代码审查与修复总台账（[reviews/](reviews/README.md)，本地工作区）

系统性代码审查（Code Review）与缺陷闭环跟踪：

- [reviews/README.md](reviews/README.md) — 审查台账总览
- [reviews/CODE_REVIEW_4ROUND.md](reviews/CODE_REVIEW_4ROUND.md) — **第一至四轮审查总报告**（BUG-20..48 全量台账与架构建议）
- [reviews/HANDOFF_DEEP_REVIEW_FIX.md](reviews/HANDOFF_DEEP_REVIEW_FIX.md) — 深度审查修复完成交接（T0–T11 落地证据与验证结果）
- [reviews/TASKS_REMAINING_BUGS.md](reviews/TASKS_REMAINING_BUGS.md) — 缺陷任务卡分工与执行记录
- [reviews/GEMINI_FULL_AUDIT_GUIDE.md](reviews/GEMINI_FULL_AUDIT_GUIDE.md) — 全量只读审计任务书
- **分轮次修复报告**：
  - [AUDIT_2411996_FIX_REPORT.md](reviews/AUDIT_2411996_FIX_REPORT.md)
  - [AUDIT_REBUILD_FIX_REPORT.md](reviews/AUDIT_REBUILD_FIX_REPORT.md)
  - [GEMINI_REVIEW_1c76dcc_FIX_REPORT.md](reviews/GEMINI_REVIEW_1c76dcc_FIX_REPORT.md)
  - [REVIEW_9a817e4_FIX_REPORT.md](reviews/REVIEW_9a817e4_FIX_REPORT.md)
  - [LIVE_PLAY_FIX_REPORT.md](reviews/LIVE_PLAY_FIX_REPORT.md)
  - [T13_UI_REGRESSION_AUDIT.md](reviews/T13_UI_REGRESSION_AUDIT.md)
  - [code_review_c87462a2_rng_acceptance_FIX_REPORT.md](reviews/code_review_c87462a2_rng_acceptance_FIX_REPORT.md)
  - [code_review_f6881207_m8_ui_ux_FIX_REPORT.md](reviews/code_review_f6881207_m8_ui_ux_FIX_REPORT.md)
  - [code_review_fb7cab87_acceptance_FIX_REPORT.md](reviews/code_review_fb7cab87_acceptance_FIX_REPORT.md)
  - [full_static_code_review_bee519fe_FIX_REPORT.md](reviews/full_static_code_review_bee519fe_FIX_REPORT.md)
  - [full_codebase_deep_audit_d82037a_FIX_REPORT.md](reviews/full_codebase_deep_audit_d82037a_FIX_REPORT.md)
  - [full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md](reviews/full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md)
  - [lossless_delta_v2_media_compression_FIX_REPORT.md](reviews/lossless_delta_v2_media_compression_FIX_REPORT.md)
  - [plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md](reviews/plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md)
  - [rng_and_random_events_fidelity_audit_FIX_REPORT.md](reviews/rng_and_random_events_fidelity_audit_FIX_REPORT.md)
  - [sensor_landscape_investigation_and_workorder_FIX_REPORT.md](reviews/sensor_landscape_investigation_and_workorder_FIX_REPORT.md)
  - [huacnlee_cargo_adoption_FIX_REPORT.md](reviews/huacnlee_cargo_adoption_FIX_REPORT.md)
- **云端审计轮次**：[reviews/cloud_audit_2026-11-18_e716f08/](reviews/cloud_audit_2026-11-18_e716f08/)

---

## 7. 历次里程碑研发记录（[milestones/](milestones/README.md)）

收纳 M0~M17（含 M25 实机 UX）历次研发攻坚的一手技术备忘录：

- [milestones/README.md](milestones/README.md) — 里程碑总览
- **日常与运行时（M2~M3）**：[M2_SLICE.md](milestones/M2_SLICE.md)、[M25_LIVE_UX.md](milestones/M25_LIVE_UX.md)、[M3_RUNTIME.md](milestones/M3_RUNTIME.md)、[M3_EVENT_GRAPH.md](milestones/M3_EVENT_GRAPH.md)、[M3_EVENT_MAP.md](milestones/M3_EVENT_MAP.md)、[M3_MAP_EVENTS.md](milestones/M3_MAP_EVENTS.md)、[M3_EVENT_INPUTS.md](milestones/M3_EVENT_INPUTS.md)、[M3_ENDINGS.md](milestones/M3_ENDINGS.md)、[M3_TITLE_UX.md](milestones/M3_TITLE_UX.md)、[M3_STRING_DECODE.md](milestones/M3_STRING_DECODE.md)、[M3_ASSET_REFS.md](milestones/M3_ASSET_REFS.md)、[M3_VARDB_BUG.md](milestones/M3_VARDB_BUG.md)、[M3_MANUAL_ALIGNMENT.md](milestones/M3_MANUAL_ALIGNMENT.md)
- **对等与调优（M4）**：[M4_PARITY.md](milestones/M4_PARITY.md)、[M4_HUD.md](milestones/M4_HUD.md)、[M4_SETTINGS_UI.md](milestones/M4_SETTINGS_UI.md)、[M4_PERF.md](milestones/M4_PERF.md)、[M4_V8_AUDIT.md](milestones/M4_V8_AUDIT.md)
- **超越与扩展（M5~M7）**：[M5_BEYOND.md](milestones/M5_BEYOND.md)、[M6_INPUT.md](milestones/M6_INPUT.md)、[M7_I18N.md](milestones/M7_I18N.md)、[M7_PATCH.md](milestones/M7_PATCH.md)、[M7_HOTKEYS.md](milestones/M7_HOTKEYS.md)
- **前端与发包（M8~M11）**：[M8_FRONTEND_UX.md](milestones/M8_FRONTEND_UX.md)、[M9_PACKAGE_0.1.4.md](milestones/M9_PACKAGE_0.1.4.md)、[M10_PERF_0.1.5.md](milestones/M10_PERF_0.1.5.md)、[M10_QUICKDOCK_HIDPI_HFR.md](milestones/M10_QUICKDOCK_HIDPI_HFR.md)、[M11_IOS_RUST_METAL_SHELL.md](milestones/M11_IOS_RUST_METAL_SHELL.md)
- **发行准备与鸿蒙适配（M12~M17）**：[M12_STARTUP_SAVES_BUILDS.md](milestones/M12_STARTUP_SAVES_BUILDS.md)、[M13_PLATFORM_CANDIDATES.md](milestones/M13_PLATFORM_CANDIDATES.md)、[M14_MACOS_APP_DMG.md](milestones/M14_MACOS_APP_DMG.md)、[M15_LINUX_STEAMOS.md](milestones/M15_LINUX_STEAMOS.md)、[M16_RELEASE_ACCEPTANCE.md](milestones/M16_RELEASE_ACCEPTANCE.md)、[M17_OHOS_FEASIBILITY.md](milestones/M17_OHOS_FEASIBILITY.md)

---

## 8. 专项专题索引

- **逆向工程底稿**：[re/README.md](re/README.md)；[EVENT_REACHABILITY.md](re/EVENT_REACHABILITY.md)（事件可达性）、[LAYOUT_METRICS.md](re/LAYOUT_METRICS.md)（布局与缩放几何）、[RUNTIME_CONSTANTS.md](re/RUNTIME_CONSTANTS.md)（运行时常量）、[SCREENSHOT_METRICS.md](re/SCREENSHOT_METRICS.md)（实机截图标定）、[TEXT_METRICS.md](re/TEXT_METRICS.md)（文本度量）、[TRANSITION.md](re/TRANSITION.md)（过渡与掩膜几何）
- **调研与实验**：[research/README.md](research/README.md)（本地工作区）：入库部分为 [M7_PRNG.md](research/M7_PRNG.md)（零售 PRNG 实证）与 [media_delta_compression_standard_feasibility.md](research/media_delta_compression_standard_feasibility.md)（`WOLFDLT1` 标准包实测）；GPT 调研报告原文仅本机留存，采信/推翻清单见 [HANDOFF_M0.md](HANDOFF_M0.md) §7
- **多语言数据**：[translations/README.md](translations/README.md)（TSV 机制与中/英/日语言包）
- **攻略叙述与数据定稿**：[guide/README.md](guide/README.md)（14 章叙述与数据定稿层）
- **百科数据手册**：[wiki/README.md](wiki/README.md)（原百科层数据手册，九册制）
- **外部参考实现**：[vendor/uberwolf-ref/LICENSE](vendor/uberwolf-ref/LICENSE)（DXLib 与解包参考工具）
- **历史归档区**：[archive/README.md](archive/README.md)（含 [HANDOFF_PROGRESS_M0_M16.md](archive/HANDOFF_PROGRESS_M0_M16.md)、[HANDOFF_M0_HISTORICAL_M0_M16.md](archive/HANDOFF_M0_HISTORICAL_M0_M16.md) 与已取代审查/交接快照）
