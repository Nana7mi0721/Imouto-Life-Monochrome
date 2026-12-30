# M15 Linux x86_64 与 SteamOS 支持

**2026-12-30 更新：最终独立代码复核已补齐。** 本轮从 `6aabdf9` 补审 Linux 打包、手柄及相关 M16 接线，发现实体鼠标接管残留、Linux 可信程序路径不一致两个 P2；修复复核又确认延后点击坐标覆盖，已继续修复并经原线程关闭。交接点击使用最多 16 项的队列保留独立坐标，同键保留释放边界，失焦清空；普通同帧合并规则不变。最终限定范围无尚存确定 P0/P1/P2，报告为本地 `work/out/m17-checks/review-m15/final-closeout.md`。下文记录 12 月 29 日的实现及审查中断历史，本更新取代其“最终复核待补”状态。Linux / SteamOS 设备项目仍待统一验收，详见 [M17 收尾](M17_OHOS_FEASIBILITY.md) 和[统一准备](../release/COMBINED_ACCEPTANCE.md)。

2026-12-29 从本地提交 `c5c8c5a` 开始，接续[五端发行准备任务书](../release/MULTIPLATFORM_RELEASE_TASKS.md)的 M15。沿用用户“先不构建与验收”的要求，本轮范围为实现、隔离合成回归、开发检查、独立代码审查及代码交接。Linux 原生候选、AppImage 和便携包真实制作、桌面及 Steam Deck 设备验收均不在本轮执行。M15 三项平台验收保持未勾选，仓库版本保持 0.1.5，未发布。

## 分工

通过本机官方 Codex CLI 分别派发 Linux 打包、掌机输入两个执行线程，固定 `firten/gpt-6.3-astra` / `xhigh`，禁止上下文压缩和递归代理，写入范围互斥。主代理维护文件选择器错误处理、Linux 路径回归、集成检查和交接文档，并接手预算停止后的手柄修复。日志与合成夹具仅保存在本地 `work/out/m15-checks/`。

打包线程及同线程修复完成，保守累计 70 轮；手柄线程到 77 轮被保护停止，未再续接。独立审查在 51 轮遭模型服务端 403 拒绝；针对 ELF 修复的新复核线程在 21 轮同样中断。账本核对四个线程实际模型与 effort 均符合要求，压缩次数为零。两次审查都没有形成最终报告，不能宣称完整独立复审通过。

## Linux 打包

目标为 `x86_64-unknown-linux-gnu`。构建与打包使用独立入口；统一五端 TUI 与 CI 扩展仍属于 M16。AppImage 和 `tar.gz` 应保留相同应用载荷、可执行权限、图标、桌面入口和参数转发，资源路径沿用 M12 的程序相对定位规则。文件选择继续使用 `rfd` 的 `xdg-portal` 后端，移动端不引入桌面依赖。

构建身份、版本及完整来源提交、实际所需 glibc 版本和动态依赖由包记录核对。所需符号版本、构建主机版本与最低实测系统是不同证据，不能互相替代。资源遵循现有白名单与固定零售系统档摘要；玩家存档、备份、签名材料及个人日志不得进入应用。

构建入口为 [build-shell-linux.sh](../../tools/build-shell-linux.sh)，原生目标为 `x86_64-unknown-linux-gnu`，`--check-only` 仅执行 Cargo 检查。打包入口 [package-shell-linux.sh](../../tools/package-shell-linux.sh) 调用 [linux_bundle.py](../../tools/package/linux_bundle.py)，需要显式提供可信本机 appimagetool 与静态 Type 2 runtime，不自动下载。两入口均提供不调用外部工具、不写候选的 `--dry-run`。实际构建要求干净来源，构建输出位于本地 `work/out/linux-shell/<完整提交>/<版本>/`，打包输出为 `work/out/dist/linux-shell/<完整提交>/<版本>/`。

包目录包含 AppImage、`tar.gz`、`package.json` 和 `SHA256SUMS.txt`。载荷中程序位于 `usr/bin/wolf-shell`，资源位于 `usr/share/ImoutoLifeMonochrome/Data`；AppRun、桌面入口及程序权限均为 0755。AppRun 依据自身位置启动程序，保留调用者工作目录和全部参数。提交中两个 Shell 入口、AppRun 和桌面文件记录执行位，图标复用仓库 PNG，`.DirIcon` 使用普通文件。

静态检查不执行候选、不使用 `ldd`。ELF 加载段额外检查 4096 字节页偏移同余与地址溢出，入口要求位于映射的可执行 PROGBITS 节并排除头表和只读身份区；runtime 拒绝 `PT_INTERP` 与 `DT_NEEDED`。`GLIBC_ABI_DT_RELR` 将所需 glibc 下限至少提升至 2.36。审计将可信原始程序、构建记录、资源与 runtime 作为独立输入，对照两容器的成员、字节及权限，再核对回执和完整来源；输出采用原子且不覆盖既有目录的发布方式，失败保留现场。

供 M16 接入的 `audit_package(folder, *, expected_build_id, runtime_file, expected_version=None, binary=None, data_root=None, system_save=None)` 成功返回空错误列表，失败返回脱敏错误。审计机需要支持偏移与 pseudo-file 输出的 `unsquashfs`；不能仅凭产物自带摘要证明来源。统一打包 TUI、通用 Linux 审计入口及 CI 扩展留给 M16。

## 手柄输入

沿用右摇杆虚拟光标、十字键、AB、肩键及 Start 设置入口。窗口与手柄共用 `ShellInput` 生产分派，手柄逻辑位及虚拟鼠标与物理 `raw_keys` 分离。确认和取消只传操作边沿；失焦停止轮询，断连及设备切换插入释放边界，恢复后须中立才能重新激活。生产设备选择策略单测核对旧设备持续按住时不会反复抢回控制。

新增桌面参数 `--input-mode mixed|gamepad|keyboard-mouse`，默认 `mixed`。Steam Input Gamepad 模板建议使用 `gamepad`，此模式忽略窗口键鼠事件；使用 Steam Input 的键鼠映射模板时选择 `keyboard-mouse`，此模式不创建原生手柄轮询器。窗口生命周期和触控事件仍保留。无法可靠区分 Steam 合成键鼠与真实键鼠，默认混合模式不宣称自动去重；需要互斥时明确选择匹配模式。移动端不引入桌面依赖。

弹窗类型在分派前后分别同步。槽位菜单切到删除确认后，旧虚拟光标及悬停不能落到新面板的“是”按钮上；隐藏光标、清除虚拟输入并等待摇杆回中，同时保留按键边沿直到释放。合成测试模拟实际窗口的后置悬停更新，覆盖内部及外部弹窗替换、持续按住和再次确认，核对默认取消且原存档字节不变。

## 路径与文件选择

Linux 的资源与写入目录分开解析：随包 Data 只读，存档及备份位于 XDG 用户数据目录，设置与日志位于 XDG 配置目录，缓存及临时材料位于 XDG 缓存目录。通过中文及空格路径、任意工作目录、缺少 HOME 和显式覆盖的隔离回归验证，不访问玩家安装目录。

选择文件前使用现有系统的 `gdbus` 或 `busctl` 对门户属性作有限时长探测；确认不可用时返回可关闭的恢复说明，不启动选择窗口、不改动存档，也不记录 D-Bus 地址。正常取消维持取消语义。两个可选探测工具均不存在时，保留现有 `rfd` 选择流程；这种情况下不能仅凭空结果断言门户缺失。

恢复提示缩短为“请启用 xdg-desktop-portal；关闭提示返回游戏，存档未改动。”，渲染回归带上实际会话的保存/打开对话框前缀，核对完整文字未被省略。

## 开发检查与审查

修复后的格式、Clippy、桌面全目标、macOS 全目标、iOS 库和 Android `--check-only` 检查通过。Rust 离线工作区 2,141 项通过，真实数据模式 shell/render 522 项通过，均无失败或 ignored；离线模式中原有缺数据提前返回的测试仍按仓库既定口径计数。`wolf-cli verify` 为 64 通过、1 项既有 `dxarchive.header` 跳过。真实 `work/Data/Save/` 运行前后摘要一致，仅有固定零售 `System.sav`。

专项回归：Linux 打包 23 项通过，保留原有 19 项并新增四项 ELF 边界测试；手柄生产会话 8 项、原生设备选择策略 3 项、Linux 路径 4 项和文件选择器模块 10 项通过。打包测试使用合成 ELF、零售种子及工具替身；AppImage 夹具不构成可运行的真实 AppImage。两种容器布局的 AppRun/桌面命令以参数探针核对中文空格目录、参数及调用者工作目录。

Python 工具 109 项、打包全量 225 项通过，后者含上述 Linux 23 项；Python 编译、Shell 语法、当前版本及候选版本参数的三端 TUI 预检和仓库审计通过。Linux 两入口的四次预览、AppRun 的 Shell 语法和参数转发检查通过。证据位于本地 `work/out/m15-checks/integration/`，线程账本为 `cli-ledger.json`。独立审查中断前提出的六项具体问题均已实现修复并通过对应回归；主代理完成修复检查。独立最终复核尚缺，服务恢复后仍需补做。

本机没有可用的 Linux 原生 Rust 目标及开发环境，未执行 Linux 原生链接或真实 readelf、appimagetool、SquashFS 和桌面启动联调。Windows 合成测试、macOS/iOS/Android 交叉检查不能证明 Linux 桌面或 SteamOS 可用。

## 后续平台验收

恢复候选构建后，再使用确认提交在 Linux 主机生成 AppImage 和便携包，记录实际 glibc、动态库、图形及音频条件。干净账户分别从文件管理器、任意目录和 Steam 库启动，覆盖 X11、Wayland、只读挂载与无 AppImage 挂载能力时的便携包回退。

Steam Deck 游戏模式仍需记录 Gamescope、Steam Linux Runtime、默认全屏、文件选择器和完整手柄游玩流程。内屏 1280×800、外屏 1280×720 的等比显示、留边、文字和触屏命中，以及 60/90 Hz、帧时间、耗电、休眠唤醒、外接手柄及输入方式切换分别实测。缺测机型明确保留待测，不能从 Windows 合成测试或 Ubuntu CI 推断掌机结论。
