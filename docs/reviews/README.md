# 代码审查与修复报告（docs/reviews）

本目录存放项目历次系统性代码审查（Code Review）、深度审计任务书、修复落地交接与专项问题处置报告。

> **本目录为本地工作区（`.gitignore` 屏蔽 `/docs/reviews/`）**：表内“已入库”文件随仓库分发；
> “本地留存”文件只存在于本机，不随仓库分发，但其结论已在对应已入库报告、CHANGELOG.md
> 或 [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 中留档。历史细节按 AGENTS.md 约定留在本目录，
> 当前实现的权威口径以 [../HANDOFF_M0.md](../HANDOFF_M0.md) 与 [../milestones/](../milestones/README.md) 为准。

## 1. 核心审查事实源与修复交接

| 文件 | 状态 | 范围与内容 |
|---|---|---|
| [CODE_REVIEW_4ROUND.md](CODE_REVIEW_4ROUND.md) | **现行 · 主审查源** | 第一至四轮完整审查（BUG-20..24 基线，第一轮 BUG-25..35，第二轮 BUG-36..40，第三轮 BUG-41..46，第四轮 BUG-47..48 与架构建议） |
| [HANDOFF_DEEP_REVIEW_FIX.md](HANDOFF_DEEP_REVIEW_FIX.md) | **现行 · 完成交接** | 深度审查 BUG-25..48 的 T0–T11 落地细节、反编译证据与最终验证结果 |
| [TASKS_REMAINING_BUGS.md](TASKS_REMAINING_BUGS.md) | 现行 · 执行记录 | 缺陷修复任务卡分工、写作用域与执行状态台账 |
| [GEMINI_FULL_AUDIT_GUIDE.md](GEMINI_FULL_AUDIT_GUIDE.md) | 现行 · 审查指南 | 全量只读审计任务书（需求闭环、正确性、性能、素材封包检查标准） |
| [full_codebase_deep_audit_d82037a.md](full_codebase_deep_audit_d82037a.md) | 现行 · 审计事实源 | 基线 `d82037a` 全仓冷启动审计：P0 存档 OOM、4 个 P1 与 5 个 P2 |
| [full_static_code_review_bedd7a1.md](full_static_code_review_bedd7a1.md) | 历史 · 静态审查原始报告 | `bedd7a1` 全量静态代码审查原始报告（结论已并入同批 `_FIX_REPORT`） |

## 2. 轮次修复报告（Fix Reports）

| 文件 | 状态 | 核心处置内容 |
|---|---|---|
| [AUDIT_2411996_FIX_REPORT.md](AUDIT_2411996_FIX_REPORT.md) | 现行 · 修复 | 基线 `2411996` 审查处置：动作键门控、移动区间、资源缓存与纯档重置 |
| [AUDIT_REBUILD_FIX_REPORT.md](AUDIT_REBUILD_FIX_REPORT.md) | 现行 · 修复 | 重建审计轮：截图缺陷修复、RNG/缓存/键位与文本塑形落地 |
| [GEMINI_REVIEW_1c76dcc_FIX_REPORT.md](GEMINI_REVIEW_1c76dcc_FIX_REPORT.md) | 现行 · 修复 | 基线 `1c76dcc` 审查处置：人名牌缓存 P1、行动力数字对齐与事件闭环 |
| [REVIEW_9a817e4_FIX_REPORT.md](REVIEW_9a817e4_FIX_REPORT.md) | 现行 · 修复 | 基线 `9a817e4` 审查处置：名牌缓存、格子条对齐、夜间点击热区 |
| [LIVE_PLAY_FIX_REPORT.md](LIVE_PLAY_FIX_REPORT.md) | 现行 · 实机 | 实机测试断言修复：开场穿透取消、窗口图标、音频通道管理 |
| [T13_UI_REGRESSION_AUDIT.md](T13_UI_REGRESSION_AUDIT.md) | 现行 · UI专项 | 用户 15 项截图缺陷逐项复核与命中判定测试 |
| [public_release_deep_audit_4f77b128.md](public_release_deep_audit_4f77b128.md) | 现行 · 公开发布审计 | 基线 `4f77b128` 的 P0 构建阻断、存档原子写、输入/Android/隐私缺陷与包体优化方向 |
| [PUBLIC_RELEASE_FIX_REPORT.md](PUBLIC_RELEASE_FIX_REPORT.md) | 现行 · 修复交接 | 上述审计的修复落点、媒体/模板/Rust 瘦身数据与验证基线 |
| [full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md](full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md) | 现行 · 修复交接 | 基线 `37955f8` 全量审计逐项核实：N1–N5、计时器组 N6、11 处注释、诊断/冻结帧性能与打包控制台 |
| [full_codebase_deep_audit_d82037a_FIX_REPORT.md](full_codebase_deep_audit_d82037a_FIX_REPORT.md) | 现行 · 修复交接 | 上述审计的逐项整改、回归测试、实包 delta sweep 与发布状态说明 |
| [code_review_f6881207_m8_ui_ux_FIX_REPORT.md](code_review_f6881207_m8_ui_ux_FIX_REPORT.md) | 现行 · 修复交接 | 基线 `f6881207` M8 首轮验收：4 项 P1 + 3 项 P2 的描边/字重、关闭手势、桌面提示、快捷栏热区、会话镜像与释放保护修补 |
| [code_review_c87462a2_rng_acceptance_FIX_REPORT.md](code_review_c87462a2_rng_acceptance_FIX_REPORT.md) | 现行 · 修复交接 | RNG 验收轮的修复落点（输入报告本地留存：`code_review_c87462a2_rng_acceptance_report.md`） |
| [code_review_fb7cab87_acceptance_FIX_REPORT.md](code_review_fb7cab87_acceptance_FIX_REPORT.md) | 现行 · 修复交接 | 验收轮的修复落点（输入报告本地留存：`code_review_fb7cab87_acceptance_report.md`） |
| [full_static_code_review_bee519fe_FIX_REPORT.md](full_static_code_review_bee519fe_FIX_REPORT.md) | 现行 · 修复交接 | `bee519fe` 静态审查修复（输入报告本地留存：`full_static_code_review_bee519fe_report.md`） |
| [rng_and_random_events_fidelity_audit_FIX_REPORT.md](rng_and_random_events_fidelity_audit_FIX_REPORT.md) | 现行 · 修复交接 | 随机与随机事件保真度审计的修复落点（输入报告本地留存：`rng_and_random_events_fidelity_audit_report.md`） |
| [lossless_delta_v2_media_compression_FIX_REPORT.md](lossless_delta_v2_media_compression_FIX_REPORT.md) | 现行 · 修复交接 | 无损差分 v2 媒体压缩工单的修复落点（工单本地留存：`lossless_delta_v2_media_compression_workorder.md`） |
| [sensor_landscape_investigation_and_workorder_FIX_REPORT.md](sensor_landscape_investigation_and_workorder_FIX_REPORT.md) | 现行 · 修复交接 | 传感器景观勘察工单的修复落点（工单本地留存：`sensor_landscape_investigation_and_workorder_report.md`） |
| [plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md](plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md) | 现行 · 修复交接 | 文本清理与编码整改的修复落点（原始报告本地留存：`plan2_text_cleanup_and_encoding_remediation_report.md`） |
| [huacnlee_cargo_adoption_FIX_REPORT.md](huacnlee_cargo_adoption_FIX_REPORT.md) | 历史 · 环境记录 | `huacnlee/cargo` 本机接入与验证（工单已收口删除） |
| [regression_audit_and_progress_bar_fix_adac9c3.md](regression_audit_and_progress_bar_fix_adac9c3.md) | 历史 · 回归修复 | `adac9c3` 进度条与回归修复记录 |

## 3. 云端只读审查轮次

- 最新现行轮次：[cloud_audit_2026-11-18_e716f08/](cloud_audit_2026-11-18_e716f08/)（基线 `e716f08`）
- 历史已归档轮次：[../archive/reviews/](../archive/reviews/README.md)（含 `cloud_audit_2026-11-17_2411996/`）

## 4. 本地留存的工单与原始输入（不入库）

以下文件只存在于本机，已按类型归拢至本地 `.gitignore` 归档目录（不随仓库分发），用于回溯审计链；结论已登记在已入库报告与进度日志中：

- **已完成/历史审查与审计原始报告** → 本地目录 `docs/reviews/archive/`（共 19 份，不入库）
- **历史工单与任务书** → 本地目录 `work/archive/work_orders/`（含来自 `docs/plans/` 与 `docs/reviews/` 的全部 30 份本地工单，索引见 `work/archive/work_orders/INDEX.md`，不入库）

| 文件 | 本地归档位置 | 主题 | 结论留档位置 |
|---|---|---|---|
| `work_order_003fa458_v015_release_fixpack.md` | `work/archive/work_orders/` | 0.1.5 发包前 14 项整改（Batch A） | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 2026-12-23 条目、CHANGELOG.md |
| `work_order_f38f645f_v015_final_hardening_and_perf.md` | `work/archive/work_orders/` | 0.1.5 加固与性能 Batch B/C | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 2026-12-20 条目、CHANGELOG.md |
| `work_order_d6093022_two_phase.md` | `work/archive/work_orders/` | 两阶段安全纵深加固 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 2026-12-18 条目、CHANGELOG.md |
| `work_order_audit_da945228_remediation.md` | `work/archive/work_orders/` | 审计整改轮 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 2026-12-16 条目、CHANGELOG.md |
| `work_order_round2_audit_397a3828_remediation.md` | `work/archive/work_orders/` | 第二轮审计 22 项整改 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 2026-12-16 条目、CHANGELOG.md |
| `lossless_delta_v2_media_compression_workorder.md` | `work/archive/work_orders/` | 无损差分工单 | [lossless_delta_v2_media_compression_FIX_REPORT.md](lossless_delta_v2_media_compression_FIX_REPORT.md) |
| `work_order_ba979aa_wolf_shell_hardening.md` | `work/archive/work_orders/` | `wolf-shell` 四批加固工单 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `work_order_d707b8a3_quickdock_hidpi_text_high_fps.md` | `work/archive/work_orders/` | `QuickDock`、Pass 2.5 高清文本与高帧率 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `work_order_3b04dde_crossplatform_hardening_and_ohos_fixes.md` | `work/archive/work_orders/` | 全端 P1 加固与鸿蒙实机修复 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `code_review_c87462a2_rng_acceptance_report.md` | `docs/reviews/archive/` | RNG 验收原始报告 | [code_review_c87462a2_rng_acceptance_FIX_REPORT.md](code_review_c87462a2_rng_acceptance_FIX_REPORT.md) |
| `code_review_fb7cab87_acceptance_report.md` | `docs/reviews/archive/` | 验收轮原始报告 | [code_review_fb7cab87_acceptance_FIX_REPORT.md](code_review_fb7cab87_acceptance_FIX_REPORT.md) |
| `code_review_f6881207_m8_ui_ux_acceptance_report.md` | `docs/reviews/archive/` | M8 UI/UX 验收原始报告 | [code_review_f6881207_m8_ui_ux_FIX_REPORT.md](code_review_f6881207_m8_ui_ux_FIX_REPORT.md) |
| `full_static_code_review_bee519fe_report.md` | `docs/reviews/archive/` | 静态审查原始报告 | [full_static_code_review_bee519fe_FIX_REPORT.md](full_static_code_review_bee519fe_FIX_REPORT.md) |
| `rng_and_random_events_fidelity_audit_report.md` | `docs/reviews/archive/` | 随机保真度审计原始报告 | [rng_and_random_events_fidelity_audit_FIX_REPORT.md](rng_and_random_events_fidelity_audit_FIX_REPORT.md) |
| `sensor_landscape_investigation_and_workorder_report.md` | `docs/reviews/archive/` | 传感器勘察原始报告 | [sensor_landscape_investigation_and_workorder_FIX_REPORT.md](sensor_landscape_investigation_and_workorder_FIX_REPORT.md) |
| `plan2_text_cleanup_and_encoding_remediation_report.md` | `docs/reviews/archive/` | 文本/编码整改原始报告 | [plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md](plan2_text_cleanup_and_encoding_remediation_FIX_REPORT.md) |
| `lwsmf_to_monochrome_transferable_features_analysis.md` | `docs/reviews/archive/` | 姊妹作 LWSMF 可迁移特性分析 | [../plans/](../plans/README.md) 路线图、[../HANDOFF_M0.md](../HANDOFF_M0.md) |
| `sharded_code_review_a2f39dd.md` | `docs/reviews/archive/` | `a2f39dd` 六分片独立只读审查总报告 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `shell-audit-S1`..`S5` & `shell-audit-SUMMARY.md` | `docs/reviews/archive/` | `wolf-shell` 五路分片审查与汇总（6 份） | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `wolf_shell_desktop_acceptance_20261225.md` | `docs/reviews/archive/` | `wolf-shell` Win 桌面验收与试打包报告 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `imouto_life_monochrome_stability_audit.md` | `docs/reviews/archive/` | 运行稳定性专项审查报告 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `ilm_multiplatform_static_audit_3b04dde5.md` | `docs/reviews/archive/` | 多端 Rust 引擎 6 切片静态审查 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `ilm_multiplatform_parity_and_release_audit_d4f8fe17.md` | `docs/reviews/archive/` | 多端适配缺漏与发包链路审查 | [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
