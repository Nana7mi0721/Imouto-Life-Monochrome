# M12 启动、保档与版本管理

2026-12-28 在 Windows x64 上验证提交 `3c86ec1d335ef602ea66eea41667c9e1e1c1da19`。本轮完成[任务书](../release/MULTIPLATFORM_RELEASE_TASKS.md)中的共用开发工作。仓库版本保持 0.1.5。0.2.0 仅做打包预检，未生成候选包、触发 iOS 远程构建或发布。

## 启动与升级

**M12-01**　[路径解析器](../../crates/wolf-shell/src/platform/paths.rs)按命令行、`WOLF_DATA_ROOT`、程序随包资源的顺序查找数据。调试构建找不到随包目录时再查工作目录的 `Data` 和 `work/Data`。指定资源无效会报告缺失路径。Windows 便携版沿用 `Data/Save`，安装版由 `.imouto-installed` 标记切换到当前用户本地数据目录。五端位置见[玩家指南](../../PLAYER_GUIDE.md#51-各平台存档位置与升级卸载影响)。

路径测试（原 `crates/wolf-shell/tests/platform_paths.rs`，后续里程碑已并入内联单测）8 项通过。隔离子进程从程序目录、空目录和含同名 Data 的目录打开真实会话，覆盖中文空格、参数覆盖、旧配置迁移、便携版锁文件只读和安装版源系统档只读。没有改动真实安装目录的权限。其余平台验证目录规则，设备启动待测。

**M12-02**　启动先取得目标目录的独占锁，再恢复未完成导入、核对旧档和初始化系统档。Windows 使用独占文件句柄。Unix 沿用锁文件，通过现有依赖树中的 `rustix` 调用 `flock`，兼容工作区 Rust 1.87。进程退出后锁随句柄释放。只读离屏会话在确认写操作前也要取得锁。

迁移测试（原 `crates/wolf-shell/tests/upgrade_paths.rs`，后续里程碑已并入内联单测）4 项和模拟空间不足的单测通过。旧设置及四槽逐文件比对。仅有零售模板时允许迁入旧设置，只有旧槽时保留目标模板。两边进度冲突时保留双方并提示选择。中断时保留待迁移清单和源文件，重试会核对来源与已复制内容。覆盖同目录竞争、不同目录并行、退出释放、重复启动及目标被修改。

## 导入与恢复

**M12-03**　预检测试（原 `crates/wolf-shell/tests/import_validation.rs`，后续里程碑已并入内联单测）3 项通过。单档和 ZIP 检查游戏标识，已验证的 `0x80` 版本还检查变量表、进度档数据库结构和地图尺寸。明确不兼容时拒绝写入。来源或版本未确认时显示风险，校验和异常需要额外确认。预览列出新增、覆盖、保留、删除和备份位置，默认取消。最终写入的字节在预览时固定。

**M12-04**　会话恢复测试（原 `crates/wolf-shell/tests/import_recovery.rs`，后续里程碑已并入内联单测）4 项和[故障注入单测](../../crates/wolf-shell/src/save_transfer.rs)通过。导入前验证同级备份，写入后核对文件名、长度和 CRC。操作记录由 `.imouto-import-v1` 改名为 `.imouto-import-committed-v1` 时提交。在此之前中断会还原旧档，之后中断会保留新档并重试清理后台快照。备份缺失或损坏时保留记录并阻止加载。

覆盖备份后、首槽写入后、删除过程中、提交前和提交后清理中断，另测短写、删除无效、取消、重复导入、挂起和立即退出。导入成功后重建会话内的游戏状态，旧设置不会覆盖新系统档。

## 构建与分发

**M12-05**　[打包入口](../release/PACKAGE_TUI.md#候选包清单)按平台递增构建号并记录完整提交、资源摘要、架构和包哈希。通过合成包测试和本机 NSIS 编译，核对 PE、ZIP 注释和安装器内的对应 ZIP 摘要。旧包、错版、错误架构、过期媒体和改动后的包均被拒绝。实际输入预检读到 15 个共用文件，Windows、Android、iOS 分别有 2、1、2 份字体。0.2.0 计划构建号均为 200，未占用编号。

**M12-06**　[工作流](../../.github/workflows/ios-shell-unsigned.yml)核对请求提交。[本地助手](../../tools/package/ios_actions.py)按请求、版本、构建号、工作流和提交精确匹配，续跑核对原运行记录及摘要。模拟同分支并发、延迟、旧提交、摘要不符及中断续跑通过。真实 Actions 和 iPhone、iPad 验收待测。

**M12-07**　[分发清单](../release/ASSETS.md)登记了资源来源、所缺声明和本机历史包核查。旧版正式 APK 的构建号为 105，同版本开发样本 106 有调试标志，被候选包检查拒绝。尚未确认可公开交付的内容，正式候选包需再次逐项审核。iOS 完整包未获准交付时暂缓发布。

## 验证记录

复跑命令见[开发期检查](../release/MULTIPLATFORM_RELEASE_TASKS.md#开发期检查)。证据保存在本地 `work/out/m12-checks/final/`。测试数按顶层结果统计，跳过数据的离线测试与真实数据测试分开计数，子进程不重复计数。

| 项目 | 结果 | 日志或记录 |
|---|---|---|
| 格式、桌面检查、全工作区 Clippy、调试构建 | 通过 | `rust.status` |
| 离线工作区 | 163 组，2,097 项通过，0 失败 | `workspace.log` |
| 真实数据 wolf-shell 和 wolf-render | 472 项通过，0 失败 | `real.log` |
| iOS arm64 检查与 Clippy、Android arm64 Clippy | 通过 | `ios.log`、`ios-lint.log`、`android.log` |
| 数据基线 | 64 通过，跳过 `dxarchive.header`。测试前后仅有零售系统档，SHA-256 一致 | `verify.log`、`baseline.txt` |
| Python 工具与打包 | 89 和 126 项通过，0 失败 | `py-tools.log`、`py-package.log` |
| 三端 release 预检、仓库扫描 | 通过，扫描泄漏数 0 | `dry.log`、`dry-candidate.log`、`plan-only.json`、`audit.log` |
| 旧包外层清单 | 复核旧版交付目录和三份历史样本 | `v015-inventory.json`、上级目录 `inventory.json` |
| 离屏基准 | 4 项通过，标题场景 WARN | `bench/bench_summary.md` |

基准使用调试构建、OpenGL 和 RTX 5060 Laptop GPU。标题峰值 93.1 MiB，超过理想值 80 MiB，低于警戒上限 120 MiB。日常场景峰值 131.8 MiB。五个场景的 1% Low 均为 60 FPS，均无尖峰。候选包需重新测量。

下一步为 M13。优先验证 NSIS 升级和卸载对旧目录、同级备份及中断残留的保护，再做签名 APK 与 iOS 完整包的设备升级测试。macOS、Linux 和 SteamOS 实机结果待测。
