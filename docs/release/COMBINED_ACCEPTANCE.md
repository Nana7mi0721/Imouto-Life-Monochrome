# M12–M17 统一候选与验收准备

2026-12-30。M12–M16 的实现、开发检查及既有独立复核待办已收尾；M17 的平台隔离通过开发复核，最小宿主预研形成暂缓完整移植的结论。本文集中登记下一批候选和实测条件，各阶段不再分别询问打包。当前未构建本轮真实候选、未冻结包哈希，版本仍为 0.1.5，0.2.0 及其 rc 仅是候选参数。

## 同批来源

以包含 [M17 收尾](../milestones/M17_OHOS_FEASIBILITY.md)与本文件的本轮代码提交作为准备基线。实际启动构建前，记录干净工作树的完整 `git rev-parse HEAD`；所有交付包使用同一提交，旧 rc1 不能视为本轮修复后的包。构建号须按现有清单重新分配，不能把早期计划中的 201 当作当前已占用或已验证值。

本地证据目录使用 `work/out/acceptance/<完整提交>/`，包含来源、实际版本与构建号、逐包 SHA-256、构建回执、只读审计和设备步骤。未取得真实证据的字段保持空值或待测，不为旧包补写本轮身份。

## 准备条件与交付范围

| 对象 | 预期候选 | 当前条件与待办 |
|---|---|---|
| Windows x64 | ZIP 与 NSIS | 本机开发检查及既有合成安装器测试通过；待同提交候选构建、升级与干净账户验收 |
| Android arm64 | 正式签名 Release APK | NDK 开发检查通过；本机 Kotlin 已有 JDK 21 记录，CI JDK 17 及同签名隔离升级仍待记录 |
| iOS arm64 | 仅 full IPA | 同提交 macOS 工作流、精确请求身份、Metal 实测与完整链接待执行；内部 engine-only IPA 不作为交付物 |
| macOS arm64 | .app 与 DMG | 需 Apple Silicon 主机完成原生链接、选定签名/公证及同提交回执；11.0 仍为声明目标 |
| Linux x86_64 | AppImage 与 tar.gz | 需原生 glibc 主机、可信 appimagetool 与静态 runtime、readelf、unsquashfs；最低实测系统待定 |
| SteamOS | 使用同一 Linux 包 | Steam Deck 游戏模式、Steam Input、60/90 Hz、休眠与功耗待测 |
| HarmonyOS NEXT | 本批不纳入候选 | 缺目标标准库及 SDK，winit / cpal 后端未适配；[预研](../milestones/M17_OHOS_FEASIBILITY.md)不能代替可运行 HAP |

Windows 上的 `release-all` 会先严格核对并复用同提交 macOS / Linux 产物，之后执行原三端并最终复验五端。因此缺少原生候选时只能获得缺件记录，不能直接生成完整五端批次。开发检查未代替原生构建。当前没有通过发布闸门的可下载清单。

## 集中执行顺序

1. 记录同提交远端 CI 与可用原生主机结果；补齐 macOS / Linux 构建条件，保持真实 Data、零售种子和签名材料在受控本地位置。
2. 在原生主机生成 macOS / Linux 候选及独立可信回执，连同可信 binary、Data、runtime 同步到统一审计位置。按实际产物记录签名模式和原生依赖，不能只信包自身的校验和。
3. 用[统一入口](PACKAGE_TUI.md)预检五端；缺件或来源不一致先修复。来源提交、版本与构建号核对通过后集中执行 Windows、Android、iOS 的候选构建及五端终审。
4. 将同一批候选交给设备和干净账户验证，填写[任务书第 8 节](MULTIPLATFORM_RELEASE_TASKS.md#8-如何验证和交接)：安装、四槽、跨端 ZIP / 单档往返、升级卸载保档、输入与显示、音频恢复、稳定性和性能。真实失败保持失败，缺测设备单列待测。
5. 全部交付平台满足条件后，冻结提交和每包哈希，形成 M16-06 报告。验收与发布分别处理；发布仍需用户当轮明示授权。

以下仅是无构建的集中预检入口。实际路径及可信输入按 [PACKAGE_TUI.md](PACKAGE_TUI.md) 配置，不把模板路径当作存在的产物。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
python tools/package_tui.py --profile release-all --dry-run
```

本轮开发证据在 `work/out/m17-checks/integration/`，包含 Rust 2,174 项、真实数据模式 555 项、工具 162 项（1 平台跳过）、打包 230 项、交叉检查与存档摘要。真实候选、设备和性能项目仍待执行。
