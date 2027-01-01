# 六端发行准备任务书（M12–M17，含 HarmonyOS NEXT）

> **当前版本口径（`0.2.0` 开发主干）**　最新已发布的 GitHub Release 仍为 `v0.1.5`；当前 `master` 为 `0.2.0` 开发主干。六端（含 HarmonyOS NEXT）统一入口已升级为 `tools/package_tui.py`（`--profile release-six`，支持 `--platforms`、`--reuse-latest`），补齐 `linux-shell-build.yml` + 本地 `linux-packager` 极简 Docker、`macos-shell-build.yml` + 本地离线 `.app.zip`，以及 `release_audit.py --platform ohos-shell` / `artifact_verify.verify_ohos_hap`。各端原生宿主位于 `platforms/{android,harmony,ios,linux,macos}/`，统一产物输出至顶层 gitignored `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`。设备验收与发布闸门均尚未完成，**未获用户当轮明示授权前不得发布 `v0.2.0`**。
>
> 交互主菜单按 `1`（默认回车）进入六端 `release-six`，按 `2` 单平台选择，按 `3` 六端产物校验，按 `5` 进入高级菜单（含 `release`、`release-four`、`release-all`）。

**状态**　M12–M16 开发检查与既有代码复核待办收尾，M17 平台隔离通过开发复核，可行性结论为暂缓完整宿主移植；进入[统一候选与验收准备](COMBINED_ACCEPTANCE.md)，三端真实候选已构建并通过只读复验，Linux 暂缓，实机项目仍待测　｜　**审查基线**　`660d7d8`（2026-12-28）　｜　**升级起点**　已发布的 `v0.1.5`

目标是让玩家从系统入口启动游戏，保留旧进度，正常完成一轮游玩，并在中断后继续。Windows x64、Android arm64-v8a、iOS arm64、macOS Apple Silicon、Linux x86_64 各自验收。Steam Deck 另测 SteamOS 游戏模式。HarmonyOS NEXT 单独预研。

`0.2.0` 是本轮候选版本。本文不改版本、不触发构建或发布。勾选任务时附上提交、验证结果和证据路径。尚未取得的实机结果一律填“待测”。

**统一验收安排（用户约定）**　先连续完成 M12–M17 的实现、开发检查和代码复核，包括已有复核待办与 M17 可行性结论；各阶段结束时不再询问是否打包或开展平台验收。开发编译、单元测试、合成打包与 dry-run 随阶段执行。全部开发工作完成后，汇总同一批候选包、缺测平台和外部条件，统一准备打包与整体验收。下文分平台验收项目统一后置，保持待测，不反过来阻塞 M17 的开发或预研。验收完成后仍按发布闸门单独取得发布授权。

**本轮范围（用户最新安排）**　先行 Windows x64（ZIP + NSIS）、Android arm64-v8a（正式签名 Release APK）、iOS arm64（注入 Data/字体的 full IPA），使用 `--profile release --version 0.2.0`。Linux x86_64（AppImage + `tar.gz`）因本机 Docker Desktop 暂不可用暂缓，`--profile release-four` 保留待恢复后补齐四端。macOS、SteamOS、HarmonyOS NEXT 未纳入本轮，保持待测。三端真实候选已构建并通过只读复验，设备验收保持待测，发布仍受发布闸门约束。

## 1. 先做什么

| 里程碑 | 交付物 | 排期建议 |
|---|---|---|
| M12 | 资源与存档路径、升级与恢复、构建身份 | 开发检查已通过，实机结果随各端验收补充 |
| M13 | Windows、Android、iOS 可供验收的候选包 | Windows 安装器保护可先做，移动端按各自依赖推进 |
| M14 | macOS arm64 应用及 DMG | 路径约定确定后与 M15 并行 |
| M15 | Linux 便携包、AppImage 和 Steam Deck 操作验证 | 单独记录 Linux 桌面与 SteamOS 结论 |
| M16 | 六端（含 HarmonyOS NEXT）打包入口、持续集成、性能记录和验收表 | 测试与工具随平台开发，最后复核同一批候选包 |
| M17 | OHOS 依赖隔离及可行性报告 | 统一验收前完成开发与预研结论，记录第三方阻塞；设备结果随统一验收登记 |

**优先级**　P0 涉及玩家数据、启动或产物可信度，出现问题先修复。P1 在对应平台交付前完成。P2 为可选优化或预研。只交付部分平台时，在验收表中列出范围，未测平台保留待测状态。

**分工**　每项任务的负责人认领 `write_scopes` 内的文件。空依赖记作 `—`。依赖项完成后再做相应集成验证。同一文件只允许一位负责人同时编辑。跨任务的公共接口由原负责人合并，新增测试尽量独立成文件。下文中 `S/` 指 `crates/wolf-shell/src/`，`T/` 指 `crates/wolf-shell/tests/`，花括号列出同目录文件，拟新增文件也列入范围。

## 2. M12 · 启动、保档与版本管理

2026-12-28 在 `3c86ec1` 完成以下七项开发检查。[逐项结果和证据](../milestones/M12_STARTUP_SAVES_BUILDS.md)对应本地 `work/out/m12-checks/final/`。勾选范围包括 Windows 隔离会话、跨平台路径测试、故障注入、离线构建验证与分发范围审查。正式候选包、远程构建和各端设备验收仍待测。公开交付清单为空。

### 2.1 路径与迁移

**已修复**　Windows 原先切换到无 Data 的工作目录后启动失败。[路径解析器](../../crates/wolf-shell/src/platform/paths.rs)现以程序位置查找随包资源，隔离会话回归通过。

- [x] **M12-01 · P0 · 运行时负责人 · 统一路径解析**
  - `blocked_by` —　`write_scopes` `S/platform/`、`S/{session,config}.rs`、`T/platform_paths.rs`
  - 在现有 `PlatformServices` 上集中解析资源、存档、备份、配置、日志、缓存及临时目录。保留显式命令行参数优先级与 `WOLF_DATA_ROOT` 兼容性。发行模式优先找应用自带资源，开发时保留 `./Data` 和 `./work/Data`。程序缺资源时给出可操作的错误提示。
  - 验收时分别从包内、空目录、含另一份 Data 的目录和含中文空格的路径启动。核对所读数据、所写存档、显式覆盖及缺资源提示。只读资源目录下可正常存读档，便携模式遇到只读位置时明确提示。

| 模式 | 资源位置 | 建议的玩家数据位置与兼容策略 |
|---|---|---|
| Windows ZIP | EXE 同级 `Data/` | 保留 `Data/Save/`，复制整包可换机 |
| Windows NSIS | 安装目录 `Data/` | 用安装标记区分便携版，迁入当前用户本地数据目录，保留旧目录 |
| Android | APK Assets 与私有暂存目录 | 沿用 `files/Save/`，更新资源时保护玩家文件 |
| iOS | 应用 Bundle 内 `Data/` | 沿用 `Documents/Save/`，保留文件共享与独立配置目录 |
| macOS | `Contents/Resources/Data/` | 用户 `Library/Application Support/ImoutoLifeMonochrome/` 下的 Save |
| Linux / SteamOS | 程序包内只读资源 | 使用 `XDG_DATA_HOME`，缺省回退到用户 `.local/share/`。配置沿用 XDG 配置目录 |

- [x] **M12-02 · P0 · 运行时负责人 · 迁移旧版并防止多实例抢写**
  - `blocked_by` M12-01　`write_scopes` `S/{session,config}.rs`、`S/platform/`、`T/upgrade_paths.rs`
  - 以隔离的旧版副本核对实际存档和配置目录。先发现旧数据，再决定是否写入初始 `System.sav`。迁移时复制、校验、记录完成状态，保留来源。两边都有进度时保留双方并提示选择。相同存档目录的第二个写入实例应被拦截或转为只读。
  - 验收覆盖首次安装、旧版升级、二次启动、迁移中断、空间不足、同目录双开和不同目录并行。比对系统设置及四个槽位，迁移重试不得改写已确认的进度。

### 2.2 导入与恢复

**已验证**　[导入校验与恢复](../../crates/wolf-shell/src/save_transfer.rs)对单档和 ZIP 使用同一套预检、备份及恢复流程。校验和异常时需在预览中明确确认。

- [x] **M12-03 · P0 · 存档负责人 · 导入预检和差异清单**
  - `blocked_by` —　`write_scopes` `S/save_transfer.rs`、`T/import_validation.rs`
  - 根据已验证的游戏标识、版本及存档结构判断兼容性，保留已支持的原版存档。检查系统档与进度档是否匹配目标。无法可靠判断时提示风险。结果列明新增、覆盖、保留和将删除的槽位。
  - 用单档、完整 ZIP、缺槽 ZIP、其他游戏存档、校验和异常及截断文件验证。明确不兼容的文件不可写入。异常校验和需明确确认，取消或校验失败后目录内容不变。

- [x] **M12-04 · P0 · 存档负责人 · 防止导入中断造成混合存档**
  - `blocked_by` M12-02、M12-03　`write_scopes` `S/{save_transfer,session,ui_state,ui_render}.rs`、`T/import_recovery.rs`
  - 确认框显示具体槽位和备份位置，默认取消。导入期间协调读写、后台快照、退出落盘和重复导入。保留可恢复的操作记录，重启时先处理未完成导入，再加载进度。
  - 分别在备份后、写入首个槽后、删除旧槽时和完成前中断。重启后只能得到完整旧档或完整新档。检查原有设置不会反向覆盖新导入的 `System.sav`。回滚失败时保留备份及恢复提示。

### 2.3 构建身份与分发范围

- [x] **M12-05 · P0 · 打包负责人 · 统一候选包版本和来源**
  - `blocked_by` —　`write_scopes` `tools/{package_tui,test_package_tui}.py`、`tools/package/{build_manifest,test_build_manifest}.py`
  - 生成本地发行清单，记录版本、平台构建号、完整 Git SHA、目标架构、资源清单摘要、各包 SHA-256。由打包入口传同一版本，各平台构建号按升级规则递增。区分共用媒体和平台专用字体等差异。
  - 核对文件名、包内版本、实际架构与清单。混入旧包、错误版本、错误架构或过期资源时验证失败。Android 覆盖升级以旧版 `versionCode=105` 为起点，随后对照上次实际出包记录。

- [x] **M12-06 · P0 · iOS 构建负责人 · 精确匹配远程构建**
  - `blocked_by` M12-05　`write_scopes` `tools/package/{ios_actions,test_ios_actions}.py`、`.github/workflows/ios-shell-unsigned.yml`、`tools/test_ios_shell_workflow.py`
  - [精确匹配工作流运行](../../tools/package/ios_actions.py)，核对工作流、请求 ID、运行 ID、`head_sha`、版本和产物摘要。无法唯一匹配时停止并提示，重试沿用已验证的运行 ID。
  - 用模拟响应验证同分支并发、请求延迟、旧提交、摘要错误和断点续跑。只有与候选清单匹配的构建可用于本地注入。

- [x] **M12-07 · P0 · 交付负责人 · 逐项确认可分发内容**
  - `blocked_by` —　`write_scopes` `docs/release/ASSETS.md`、`DISCLAIMER.md`
  - 对照 [原作说明记录](../HANDOFF_M0.md#L56) 与 [仓库声明](../../DISCLAIMER.md)，列出游戏数据、媒体、字体子集、图标和第三方组件的来源、分发依据及随附声明。私有证明只记受控位置。
  - 验收时逐项对照实际包内容。公开分发依据未确认的内容不进入公开交付清单。若 iOS 完整包因此无法交付，暂缓该端发布，禁止改发内部壳包。

## 3. M13 · Windows、Android 与 iOS

历史记录（2026-12-29）。接续已有改动，分平台执行并通过 Codex CLI 完成独立代码审查及修复后复核。已关闭审查范围内的确定 P0/P1/P2 缺陷，[开发检查与候选包记录](../milestones/M13_PLATFORM_CANDIDATES.md)区分合成测试、真实数据、正式包和设备验收。`883d792` 的旧 `0.2.0-rc1` 已生成 Windows ZIP/NSIS 和正式签名 APK；iOS Metal 集成 20 项执行、0 跳过，静态库编译后因架构校验参数顺序失败，未生成完整 IPA。旧候选不含本轮修复。当时按用户安排暂停后续候选构建与验收，六项任务保持未勾选。当前已接续本文开头的三端候选构建，代码复审通过仍不等于设备验收通过。

- [ ] **M13-01 · P0 · Windows 打包负责人 · 修复升级和卸载保档**
  - `blocked_by` —　`write_scopes` `tools/package-shell.sh`、`tools/package/test_package_shell.py`、`tools/package/test_nsis_preservation.py`
  - [备份代码](../../crates/wolf-shell/src/save_transfer.rs) 将 `Save-backup-*` 放在 Save 同级。[NSIS 模板](../../tools/package-shell.sh) 已改为按发行清单逐文件安装和卸载，保留存档及同级备份，并补齐旧版目录发现、安全卸载器、祖先路径检查与旧登记退役。24 项合成安装器实测通过，真实 Windows 用户环境升级仍待测。
  - 保留旧路径下的 Save、全部备份和待恢复文件。复制、改名或还原失败时停止破坏性步骤，保留源文件并提示位置。安装版写入 M12-01 约定的模式标记。
  - 在一次性 Windows 用户环境中安装、升级、卸载、重装。覆盖已有备份、上次中断残留、文件被占用、无写权限。逐文件比对哈希。可先写模板测试，最终迁移联测等待 M12-02。

- [ ] **M13-02 · P1 · Windows 负责人 · 验证 ZIP 和 NSIS 两条入口**
  - `blocked_by` M12-04、M12-05、M13-01　`write_scopes` `S/window_polish.rs`、`T/windows_startup.rs`、`tools/package/test_windows_artifacts.py`
  - 分别验证 x64 ZIP、NSIS 安装器的版本、图标、快捷方式、中文路径和跨目录启动。双屏混合 DPI 下移动、全屏切换、拔掉副屏后重启，窗口仍可见且点击对齐。
  - 记录 Intel、AMD、NVIDIA 可用设备与 OpenGL 初始化结果。测试锁屏、休眠和默认音频切换。只有发现可复现的驱动缺口时，再评估备用后端的兼容收益与体积成本。

- [ ] **M13-03 · P0 · Android 负责人 · 验证正式签名与升级**
  - `blocked_by` M12-04、M12-05　`write_scopes` `platforms/android/`、`S/{android_entry,android_staging}.rs`、`tools/package-shell-android.sh`、`tools/package/test_package_shell_android.py`
  - 保持 `:app:assembleRelease` 和正式签名，拒绝调试包。核对应用 ID、证书指纹、构建号、`arm64-v8a`、最低 API 26、媒体包未压缩、APK 的 16 KB 对齐与每个原生库的 ELF LOAD 段对齐。签名密钥留在受控本机。
  - 使用同签名旧版的隔离设备副本，先建档再覆盖安装。核对资源已更新，系统设置与四槽完整。分别测干净安装、二次启动、首次复制中断及空间不足。已有调试包的对齐检查不能代替正式包复核。

- [ ] **M13-04 · P1 · Android 测试负责人 · 设备兼容与触控**
  - `blocked_by` M13-03　`write_scopes` `work/out/acceptance/<提交>/android/`（仅本地记录）
  - 覆盖最低支持系统和较新系统，列出可用的 Adreno、Mali、16 KB 页环境、平板或折叠屏。分别记录 Vulkan、强制 GL 及 Vulkan 初始化失败后的回退结果。
  - 两侧横屏核对安全区和边缘命中，系统返回只退一层。测试长按、双击、双指、文件选择器取消和重开、低内存回收、切换音频输出。对话或选项不能因双击误退，后台恢复无黑屏、无粘键、无进度倒退。

- [ ] **M13-05 · P0 · iOS 负责人 · 同提交构建与本地注入**
  - `blocked_by` M12-04、M12-06　`write_scopes` `platforms/ios/`、`S/{ios_entry,ios_display}.rs`、`tools/{build-shell-ios,package-shell-ios}.sh`、`tools/package/{ios_inject_data,test_ios_inject_data,test_package_shell_ios}.py`
  - 在 macOS 上跑 Metal 测试，构建 arm64 staticlib，执行 Xcode 链接和内部壳审计。核对实际运行提交，记录真实 GPU 测试执行与跳过数。旧提交 `5fcdb1e` 的成功记录只作为历史参考。
  - 本地注入干净 Data 和字体。分别审计内部无数据壳及完整 IPA。确认可执行文件权限、架构、版本、图标、方向和共享配置，注入前后主程序哈希一致。面向用户仅允许已验收的 full IPA。

- [ ] **M13-06 · P1 · iOS 测试负责人 · 生命周期与真机回归**
  - `blocked_by` M13-05　`write_scopes` `work/out/acceptance/<提交>/ios/`（仅本地记录）
  - 在 iPhone 和 iPad 上测试重签安装、同应用身份升级和文件共享。对比 60 Hz 与 ProMotion 设备，检查冷启动、旋转后四角点击、刘海及灵动岛避让。保留 60/80/120 档位策略。
  - 建议循环 30 次“存档 → 退后台 → 锁屏 → 恢复 → 音频中断或换路由 → 文件选择器取消 → 再次导入”。检查后台无 GPU 提交、前台无补帧快进、音频按系统恢复意图工作。记录内存警告后的峰值和是否出现持续增长。

## 4. M14 · macOS Apple Silicon

2026-12-29 从 `94792a6` 开始实现，[专题记录](../milestones/M14_MACOS_APP_DMG.md)分别登记打包、桌面行为、审计及开发检查。实现和独立复审已通过，2 项 P1、5 项 P2 均修复并复核关闭。沿用用户暂停候选构建与验收的要求，本轮仅做实现、合成回归、代码审查和交接，不以开发结果勾选平台验收。

- [ ] **M14-01 · P1 · macOS 打包负责人 · 构建原生应用和 DMG**
  - `blocked_by` M12-01、M12-05　`write_scopes` `platforms/macos/`、`tools/{build-shell-macos,package-shell-macos}.sh`、`tools/package/{macos_bundle,test_package_shell_macos}.py`、`tools/{release_audit,test_release_audit_macos}.py`
  - 生成 `aarch64-apple-darwin` 可执行文件，组装 `Contents/MacOS/`、`Contents/Resources/Data/`、`Info.plist` 与 icns 图标。验证架构、Bundle ID、版本和资源位置。资源组装完成后再签名，按分发方式验证 Developer ID、公证及 Gatekeeper，记录未具备的条件。
  - 在干净账户挂载 DMG，复制到“应用程序”，弹出镜像后从 Finder 双击启动。确认存读档、配置和日志写入用户目录，应用包内容未改变。未完成公证时如实标注分发限制。

- [ ] **M14-02 · P1 · macOS 负责人 · 窗口、菜单及输入**
  - `blocked_by` M12-04、M14-01　`write_scopes` `S/platform/macos.rs`、`S/app.rs`（仅 macOS 薄接入）、`T/macos_desktop.rs`、`work/out/acceptance/<提交>/macos/`
  - 验证 Retina 与外屏切换、Spaces 全屏、菜单栏、Command+Q 安全退出、Command+逗号打开设置、触控板滚动和辅助点击。检查原生文件选择器取消、中文字体回退、合盖恢复及蓝牙音频重连。
  - 记录 Apple Silicon 机型、系统、arm64 进程、Metal 后端和实测结果。需修改共享事件循环的缺陷交给 M16-01 处理后复测。

## 5. M15 · Linux x86_64 与 SteamOS

2026-12-29 从本地 `c5c8c5a` 开始，[专题记录](../milestones/M15_LINUX_STEAMOS.md)登记打包、手柄输入、路径回归及开发检查。初轮独立审查曾因服务端 403 中断；2026-12-30 已补齐最终独立复核，关闭虚拟按钮接管残留、相邻延后点击坐标覆盖及 Linux 可信程序路径不一致，限定范围内无尚存确定 P0/P1/P2。Linux 原计划纳入本轮四端候选，因本机 Docker Desktop 暂不可用而暂缓；SteamOS 仍未纳入本轮。Linux、SteamOS 的实机验收保持未勾选，不以代码复核代替实机结果。

- [ ] **M15-01 · P1 · Linux 打包负责人 · AppImage 与便携包**
  - `blocked_by` M12-01、M12-05　`write_scopes` `platforms/linux/`、`tools/{build-shell-linux,package-shell-linux}.sh`、`tools/package/{linux_bundle,test_package_shell_linux}.py`、`S/platform_dialog.rs`、`T/linux_desktop.rs`
  - 产出 AppImage 与 `tar.gz`，提供图标、`.desktop` 入口和可执行权限。记录最低验证过的 glibc、动态库依赖和启动参数。保留 xdg-portal 文件选择，检查缺少门户时有可理解的提示和退出方式。
  - Linux 审计可通过 `IMOUTO_LINUX_AUDIT_IMAGE` 指定本机预先准备的镜像，执行断网只读 `unsquashfs` 检查。镜像需在运行前准备，工具只读审计，不下载，也不启动构建。
  - 在干净用户环境分别从文件管理器、任意目录及 Steam 游戏库启动。覆盖 X11、Wayland 和只读挂载。确认 XDG 路径、中文字体、音频和存档正常。记录缺依赖或 AppImage 无法挂载时便携包能否运行。

- [ ] **M15-02 · P1 · 输入负责人 · 掌机全手柄流程**
  - `blocked_by` M12-04　`write_scopes` `S/{gamepad,input}.rs`、`S/{app,cli}.rs`（仅输入模式和共享分派薄接入）、`T/deck_controls.rs`
  - 沿用右摇杆虚拟光标、十字键、AB、肩键和 Start 设置入口。测试 Steam Input 与原生输入组合，防止同一操作执行两次。断连、失焦和手柄切换后清除按住状态。移动端不引入 `gilrs` 或 `rfd`。
  - 无外接键鼠完成“标题 → 新游戏 → 对话和选择 → 保存 → 返回标题 → 读取 → 设置 → 退出”。每一步可返回，弹窗默认焦点安全。模拟输入测试先行，实际游戏模式复核交 M15-03。

- [ ] **M15-03 · P1 · SteamOS 测试负责人 · 游戏模式专项验收**
  - `blocked_by` M15-01、M15-02　`write_scopes` `work/out/acceptance/<提交>/steamos/`（仅本地记录）
  - 在 Steam Deck 游戏模式检查 Gamescope、Steam Linux Runtime、默认全屏和文件选择器，复跑 M15-02 全流程。按内屏 1280×800 和外接 1280×720 检查 16:9 等比显示、留边、触屏命中和提示文字。内屏最小字高以 9 像素为检查线，目标 12 像素。
  - 在可用的 60/90 Hz 设备上记录帧时间与耗电。测试短按电源休眠、唤醒、外接手柄重连以及触控板、触屏和摇杆切换。单独记录缺测机型，不以 Ubuntu CI 推断掌机结论。

## 6. M16 · 共用体验、打包与最终验收

本轮开发证据与局限见 [M16 专题](../milestones/M16_RELEASE_ACCEPTANCE.md)。以下任务包含平台、干净账户或性能验收，因此开发测试通过后仍保持未勾选。M16-06 尚未冻结候选。实际执行通过官方 Codex CLI 固定模型和 effort，线程分工及预算停止记录登记在专题中；公共 `session.rs` 接线由主代理统一负责。

- [ ] **M16-01 · P1 · 前端负责人 · 输入、高清显示与设备恢复**
  - `blocked_by` M12-04、M15-02　`write_scopes` `S/{app,audio_bridge,input,recovery,session,ui_render,ui_state,quick_dock,font_loader,lib}.rs`、`crates/wolf-render/src/{renderer,text,lib}.rs`、`T/device_resume.rs`
  - 开发实现与恢复、输入、裁切布局、字体合成回归已落盘；实际设备移除、窗口重建、音频和各端显示复测待验收。
  - 集中处理各端共用事件循环的缺陷。测试键鼠、手柄、触控切换，确保一次操作只触发一次。检查字体缺字、长文本、宿主 UI 缩放、四向安全区和弹窗焦点。保留原版逻辑坐标及 12xxx save-grid 的命中范围。
  - 模拟音频设备移除、图形设备丢失和窗口重建。恢复后应继续当前进度，不能持续重试或重复播放音频。无法恢复时给出诊断和可用退出路径。凡共享代码改变，受影响平台都要复测。

- [ ] **M16-02 · P1 · 性能负责人 · 帧率、续航与诊断**
  - `blocked_by` M16-01　`write_scopes` `S/{frame_pacing,perf_stats,flight_recorder}.rs`、`S/{app,session}.rs`（仅主代理维护诊断接线）、`tools/{bench-shell,test_bench_shell}.py`、`T/long_session.rs`
  - 逻辑与呈现耗时、窗口事件唤醒延迟、来源与退出原因及隐私过滤已实现；两小时合成时钟模拟不代表真实长测，设备帧率、内存和耗电仍待测。
  - 保持逻辑 60 Hz。对比静止降帧、均衡 60 帧、高刷三种场景，记录输入唤醒延迟、帧时间 P95/P99、峰值内存及可用的耗电数据。诊断报告包含版本、提交、平台、图形后端和退出原因，剔除用户路径、存档内容与设备标识。
  - 使用第 8 节场景复测，区分离屏与真机结果。同机相同设置复现性能恶化时，记录原因和复测结果再确认。

- [ ] **M16-03 · P1 · 工具负责人 · 扩展打包入口与最终审计**
  - `blocked_by` M12-05、M13-01、M13-03、M13-05、M14-01、M15-01　`write_scopes` `tools/{package_tui,release_audit,test_package_tui,test_release_audit,test_package_multiplatform,test_release_audit_linux}.py`、`tools/package/{artifact_verify,test_artifact_verify}.py`
- macOS/Linux 独立入口、Actions CI 封装入口（`linux-shell-build.yml` + `linux-packager` Docker、`macos-shell-build.yml` + 本地离线 `.app.zip`）、六端组合 `release-six`（含 HarmonyOS NEXT 与 `release_audit.py --platform ohos-shell` / `artifact_verify.verify_ohos_hap`）、旧四端/五端组合和严格只读复验已实现。
  - 在 [统一入口](../../tools/package_tui.py)（薄外观 + `tools/package/tui/` 10 模块）增加 `ohos`、`linux-ci`、`macos-ci` 与 `release-six`（支持 `--platforms`、`--reuse-latest`），保留已有 CLI 兼容性。按实际选定平台列出拟构建、复用、缺失及校验失败的产物。预检不触发远程构建。
  - 严格校验结构、架构、来源提交、资源清单、签名状态及逐包 SHA-256。缺件、错版、调试 APK、内部 IPA、个人存档、密钥或用户日志混入均须失败。测试中使用合成夹具，禁止将真实游戏数据和签名材料放入仓库。

- [ ] **M16-04 · P1 · CI 负责人 · 扩大持续验证范围**
  - `blocked_by` M12-06、M14-01、M15-01　`write_scopes` `.github/workflows/ci.yml`、`tools/test_ci_platforms.py`
  - 已配置六端（含 HarmonyOS NEXT）开发与构建检查，CI 契约及本地可用检查通过；同提交远端 Actions、macOS/Linux 原生开发链接和 CI 的 JDK 17 编译结果尚待运行记录。
  - 保留 Windows 工作区测试和工具审计。增加 Android NDK 交叉检查、Kotlin 编译、iOS Rust 检查及 macOS arm64、Linux x86_64 原生构建。原生脚本就绪后接入 M14-01、M15-01 的无私有数据打包测试。iOS 完整链接走独立 macOS 工作流。
  - 用同一提交记录各任务链接及结果。缺少驱动或数据的跳过项单列。CI 不接入正式签名私钥，不自动发布。Android 正式签名仍在受控环境完成。

- [ ] **M16-05 · P1 · 文档负责人 · 校准玩家指南和恢复说明**
  - `blocked_by` M16-03　`write_scopes` `README.md`、`README_EN.md`、`PLAYER_GUIDE.md`、`docs/release/{README,PACKAGE_TUI,PACKAGING,IOS_PRIVATE_BUILD}.md`、`docs/IOS_METAL_SHELL.md`
  - 玩家入口和六端（含 HarmonyOS NEXT）打包接口已按实际实现校准；干净账户安装、导出恢复及卸载操作仍待测，文档不列未经验证的下载候选。
  - 按实际包更正 Android API 26、Start 设置键、Windows 启动程序、iOS 完整包命名及存档位置。补充 macOS、Linux、SteamOS 安装和卸载说明、恢复备份、最低实测系统与已知限制。核对中英文入口一致。
  - 使用干净账户仅按指南安装、建档、导出、恢复和卸载，检查每个可下载文件名、配置路径和手柄提示。

- [ ] **M16-06 · P1 · 验收负责人 · 冻结候选包并汇总证据**
  - `blocked_by` M12-07、M13-02、M13-04、M13-06、M14-02、M15-03、M16-02、M16-04、M16-05　`write_scopes` `work/out/acceptance/<提交>/final/`、`docs/milestones/M16_RELEASE_ACCEPTANCE.md`
  - 按统一验收安排，在 M12–M17 开发与复核完成后集中执行；本项不阻塞 M17 预研，不逐阶段询问打包。
  - 按第 8 节登记最终候选提交与包哈希，填完每个交付平台的验收记录。早期设备测试如与最终包不一致，须在最终包上复测。报告明确通过、失败、待测、未纳入和剩余风险。包含安装失败、存档丢失、无法继续游戏等阻断项的包不进入交付清单。
  - 此任务结束于本地候选包和验收报告。提交与推送代码不等同于授权发布。未经用户当轮明确确认“已验收、可以发布”，禁止创建或推送版本标签、创建或编辑 Release、上传发布资产。

### 可独立延期的体验改进

| 方向 | 备选改动 | 验证重点 |
|---|---|---|
| 存档管理 | 查看、导出、恢复与手动清理备份 | 恢复前再备份，取消后不写盘 |
| 引导与设置 | 首次手势说明、动态提示、一键恢复默认设置 | 可跳过，重置不改变存档 |
| 触控 | 可调长按阈值、工具栏缩放、可关闭震动、防息屏 | 真实操作无误触，暂停后释放常亮 |
| 手柄 | 左摇杆方向映射、A/B 互换、掌机放大模式 | 提示与实际按键一致，可恢复默认 |
| 显示与阅读 | 对话历史字号、宿主 UI 缩放、快进速度 | 不破坏固定布局与事件时序 |
| 后续专题 | 云存档、更多语言、Windows 备用后端 | 另行评估，不计入本轮完成度 |

## 7. M17 · HarmonyOS NEXT 预研（P2）

- [x] **M17-01 · P2 · 平台负责人 · 隔离 OHOS 与桌面 Linux**
  - `blocked_by` M12-02、M15-02　`write_scopes` `crates/wolf-shell/Cargo.toml`、`S/platform/{mod,linux,harmony}.rs`、`S/{gamepad,platform_dialog}.rs`
  - 2026-12-30 完成源码隔离、六目标实际依赖比较与独立复核，补齐 `S/platform/paths.rs` 迁移对话框条件及原生沙箱未接入前拒绝启动；5 项平台回归无跳过。勾选仅表示本项目边界检查通过，第三方窗口及音频依赖仍阻塞 OHOS。[完整结果](../milestones/M17_OHOS_FEASIBILITY.md)。
  - 对 `aarch64-unknown-linux-ohos` 先检查 `rustc --print cfg` 和 `cargo tree`。该目标同时匹配 `target_os = "linux"` 与 `target_env = "ohos"`。核对平台选择、桌面依赖和调用点，列出 ALSA、libudev、X11、Wayland 等传递依赖的来源。
  - 验收时比较改动前后依赖树，确认本项目的桌面对话框、手柄依赖不再误选，普通 Linux 和移动端无回归。尚未解决的第三方窗口、图形或音频限制单列，避免用空实现宣告可用。

- [ ] **M17-02 · P2 · 原型负责人 · 验证最小可运行宿主**
  - `blocked_by` M17-01　`write_scopes` `platforms/harmony/`、`tools/build-shell-ohos.sh`、`docs/milestones/M17_OHOS_FEASIBILITY.md`
  - 预研与离线探针已交付，8 项合成回归通过。实际首个阻塞为未安装 OHOS 目标标准库，另缺完整 SDK / hvigor，winit 与 cpal 尚未接入 OHOS 原生后端。建议暂缓完整移植，后续先做独立 GLES 首帧；最小可运行宿主和六项设备验证未完成，保持未勾选，本批不纳入 OHOS 候选。
  - 评估 ArkTS 与 Rust 桥接、原生 Surface、触控、音频、资源读取、沙箱、文件选择器和 HAP 打包。先用自有测试图形和合成数据验证。
  - 记录工具链版本及设备。依次验证安装、首帧、触摸响应、音频、持久化、后台恢复。无法完成时记录首个失败步骤与依赖，给出继续或暂缓的建议。

## 8. 如何验证和交接

### 开发期检查

遵循 [AGENTS.md](../../AGENTS.md)。以下为现有命令，适用于 Windows Git Bash。离线检查与真实数据测试分开记录。仅在已配置对应工具链时执行交叉检查，缺失项写明原因。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
cargo fmt --all -- --check
cargo check -p wolf-shell --all-targets
WOLF_DATA_ROOT="$PWD/work/out/no-data-for-tests" WOLF_GAME_DIR="$PWD/work/out/no-such-game" cargo test -q --workspace
cargo check --target aarch64-apple-ios -p wolf-shell --lib
bash tools/build-shell-android.sh --check-only
PYTHONUTF8=1 python -m unittest discover -s tools -p "test_*.py"
PYTHONUTF8=1 python -m unittest discover -s tools/package -p "test_*.py"
python tools/package_tui.py --profile release --dry-run
python tools/package_tui.py --profile release --version 0.2.0 --dry-run
python tools/package_tui.py --profile release-four --version 0.2.0 --dry-run
python tools/release_audit.py --repo-scan
```

真实数据检查使用绝对路径。先确认零售基线，仅使用隔离存档和配置。若遇到玩家存档，依仓库约定先备份，不得改动 Steam 实机存档。以下 `wolf-shell` 测试自身使用临时存档，基准脚本使用独立目录。基准显式指定候选程序，避免自动选中其他构建。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
WOLF_DATA_ROOT="$PWD/work/Data" WOLF_GAME_DIR="$PWD/work/out/no-such-game" cargo test -q -p wolf-shell -p wolf-render
WOLF_DATA_ROOT="$PWD/work/Data" WOLF_GAME_DIR="$PWD/work/out/no-such-game" WOLF_SAVE_DIR="$PWD/work/out/retail_saves" ./target/debug/wolf-cli.exe verify
python tools/bench-shell.py --bin "${CANDIDATE_EXE:?请指定待验收程序的绝对路径}" --data-root "$PWD/work/Data" --capture --strict
```

运行前将 `CANDIDATE_EXE` 设为待验收 Windows 程序的绝对路径，确认已构建本次 `wolf-cli`。基线 `verify` 为 64 项通过、1 项跳过，记录实际跳过原因。不得抢前台或模拟按键截图。检查完成后复核 `work/Data/Save/` 与运行前一致。打包预检只验证计划，六端（含 HarmonyOS NEXT）使用 `release-six`（支持 `--platforms`），`release` / `release-four` / `release-all` 宏保留。

### 候选包实机检查

1. **安装和启动**　从各系统默认入口启动，核对版本、资源、图标、分辨率、字体和音频。记录安装、首次资源准备和再次冷启动的独立耗时。
2. **游玩与升级**　从标题开始，推进对话并执行一次选择，保存四槽，退出重启逐槽读取。已有发行版的平台加测覆盖升级。模拟错误配置、写入失败和强制中断，验证恢复提示与可用进度。
3. **跨端传档**　本轮用隔离样本完成 Windows → Android → iOS → Linux → Windows 的 ZIP 往返，每跳再导入一个单槽 `.sav`；以后扩展 macOS、SteamOS 时补测对应链路。核对四槽、游戏进度与系统设置。未经过重新保存的文件逐字节比较，重存后比较语义。保存原始副本用于定位差异。
4. **稳定性**　建议每端连续运行 2 小时，覆盖返回标题 100 次、存读档 100 次、菜单开关 500 次、密集图片切换、低内存回收及输入设备重连。可用离屏测试覆盖重复操作，真机另测休眠和设备切换。记录实际完成次数与失败轮次。
5. **性能**　相同设备、分辨率、刷新率与场景下对比。建议桌面和移动端冷启动到标题分别以 2 秒和 3 秒为初始目标，标题内存 120/160 MiB，常规游玩 180/220 MiB。分开记录 RSS、工作集或物理占用。以上数值待样机校准，不能替代现有脚本预算或直接用于跨系统排名。

### 证据表（每批复制一份）

将明细放在 `work/out/acceptance/<提交>/<平台>/`，仓库只记录脱敏结论。每条记录附任务编号、测试日期、测试人、完整 SHA、构建号、文件名和哈希、设备与系统、渲染后端、步骤、预期、实测、日志位置及复测结果。填“失败”时附关联工单，填“不适用”时写理由。

| 验收对象 | 包及设备 | 安装与升级 | 四槽与跨端传档 | 输入与显示 | 音频与恢复 | 性能与长测 | 最终审计 |
|---|---|---|---|---|---|---|---|
| Windows x64 | ZIP、NSIS 分别记录 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| Android arm64-v8a | 正式签名 Release APK | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| iOS arm64 | full IPA，iPhone 与 iPad | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| macOS arm64 | 未纳入本批 / 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| Linux x86_64 | AppImage、`tar.gz` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| SteamOS | 未纳入本批 / 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| HarmonyOS NEXT | 未纳入本批 / 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |

每项完成后向负责人汇报改动范围、执行命令、通过与跳过数、剩余问题和证据位置。负责人复核后勾选，按仓库约定更新 [当前状态](../HANDOFF_M0.md) 和 [进度日志](../HANDOFF_PROGRESS.md)。里程碑完成后记录对应专题报告和清理结果。
