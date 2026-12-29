# M14 macOS Apple Silicon 应用与桌面支持

2026-12-29 从 `94792a6` 接续[五端发行准备任务书](../release/MULTIPLATFORM_RELEASE_TASKS.md)的 M14。本轮范围是实现、合成回归、独立代码审查及代码交接。沿用用户“先不构建与验收”的要求，不执行真实候选构建、签名、公证、DMG 挂载或设备验收，不触发远程候选构建。M14 两项任务保持未勾选。仓库版本仍为 0.1.5，未发布。

## 分工与证据

通过本机 Codex CLI 以 `firten/gpt-6.3-astra`、`xhigh` 分别派发打包与桌面行为，限定互斥写入范围，禁止递归代理、切换模型和压缩上下文。主代理维护共享审计入口、集成检查及交接文档；实现完成后另行独立 review。CLI 会话与检查证据仅保存在本地 `work/out/m14-checks/`，不提交合成包或商业数据。

三个线程均已结束，实际模型与 effort 经本地会话元数据核对，压缩次数均为零；打包、桌面、独立审查的保守累计轮数分别为 65、75、72。首轮独立审查发现 2 项 P1、4 项 P2，修复后复核再发现 1 项 P2；最终七项全部关闭，当前审查范围内无尚存确定 P0/P1/P2。报告保存在本地 `work/out/m14-checks/review/closeout-report.md`。

## 应用与 DMG 打包

新增独立入口 `tools/build-shell-macos.sh`、`tools/package-shell-macos.sh` 与 `tools/package/macos_bundle.py`。目标为 `aarch64-apple-darwin`，声明最低 macOS 11.0；这是部署目标，尚非最低实测系统。标准布局为 `ImoutoLife.app/Contents/MacOS/ImoutoLife`、`Contents/Resources/Data/`、`Info.plist` 和 icns 图标。资源及存档路径沿用 M12 的约定，程序自带资源只读，存档和配置位于当前用户的 `Library/Application Support/ImoutoLifeMonochrome/`。

可用 `--dry-run` 预览 build 或 package，不执行外部工具、不写候选输出。build 的 `--check-only` 运行目标平台的 `cargo check`。真实 build 要求 macOS 和 Xcode；package 使用预先构建且身份匹配的程序，通过 `--bin` 指定或使用同提交、同版本的默认输出，独立设置 `--build-number`。真实打包入口目前仅在合成测试中运行。

独立打包入口负责先完成资源组装与校验，再执行所选签名方式，最后生成 DMG 和包摘要。版本、构建号、完整提交及程序、资源摘要必须可核对；内部无签名或 ad-hoc 模式不能记作 Developer ID、公证或 Gatekeeper 验收通过。五端 TUI 与统一候选清单扩展仍归 M16。

签名、公证和 Gatekeeper 检查对应的应用完整文件清单及摘要、DMG 摘要在检查时固定，发布前再次核对。制镜前后均要求卷根目录仅有应用和准确指向 `/Applications` 的链接；回执复核重新读取实际资源与固定零售系统档，并位于最终来源检查之后。输出目录通过独占重命名发布，已有目录不覆盖；失败现场和仍含文件的临时目录保留在 `work/out/`，不做递归清理。

签名和公证顺序参考 Apple 的[公证准备](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)、[自定义公证流程](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)及[公证问题处理](https://developer.apple.com/documentation/security/resolving-common-notarization-issues)说明。它们是实现依据，不能代替本项目的真实工具执行结果。

## 桌面行为

沿用 winit 的 macOS 默认菜单，在平台模块中按当前布局的逻辑字符识别 Command+逗号和 Command+Q，薄接入现有事件循环。重复事件、已有模态框或已打开设置时消费设置命令，避免切回游戏或落入自定义确认键。默认 Quit 菜单及键盘退出经 `ApplicationHandler::exiting()` 复用现有会话清理，保存设置、释放存档锁，排空并释放渲染器。其他平台仍走原有分支。

原生菜单到退出回调的路径来自本机 winit 0.30.13 源码核对；Windows 合成会话验证设置及系统档落盘、模板不变、自定义确认键不穿透、锁释放、二次退出幂等性及错误原因保留。源码核对和直接调用清理函数不能证明真实 AppKit 或 GPU 行为已通过。默认菜单、Retina 与外屏、Spaces、文件选择器、合盖和音频重连的真实结果待测。

## 审计与开发检查

现有 `tools/release_audit.py` 新增 `--platform macos-shell --dist <.app>` 入口，调用独立 Bundle 校验器，并执行载荷隐私和禁入文件检查。它不挂载 DMG；直接传入 DMG 会失败，避免把容器存在或校验和正确当成内部应用已检查。XML 与二进制 plist 中的嵌套字符串都需检查，错误摘要不回显私人路径或邮箱。Bundle 校验失败后停止后续文件扫描。

应用同级存在 `package.json` 时，入口自动核对回执、`SHA256SUMS.txt`、原 DMG 及应用实际字节。单独挂载或复制的应用可用 `--macos-receipt <原输出目录/package.json>` 指定原回执，原目录中的 DMG 和校验清单仍须可读。没有同级回执且未显式指定时，结果仅覆盖应用结构、身份字段、资源一致性及载荷隐私，不证明它对应某次已记录打包。回执中的签名状态是本地打包记录，离线审计不重新调用 Apple 验签工具。应用及回执路径在规范化前拒绝 `..`，访问异常统一脱敏。

| 检查 | 结果 | 本地证据 |
|---|---|---|
| macOS 审计入口、隐私与打包联通 | 16 项针对性测试通过 | `tools/test_release_audit_macos.py` |
| 打包及 Bundle 合成回归 | 18 项通过 | `work/out/m14-checks/packaging/` |
| macOS 桌面行为与路径回归 | 新增 7 项通过 | `work/out/m14-checks/desktop/` |
| 格式、桌面全目标、工作区 Clippy | 通过 | `work/out/m14-checks/integration/{format,desktop,clippy}.log` |
| 离线工作区 | 2,121 项通过 | `work/out/m14-checks/integration/workspace.log` |
| 真实数据模式 shell/render | 502 项通过 | `work/out/m14-checks/integration/real.log` |
| macOS 全目标、iOS 和 Android 交叉检查 | 通过；无原生链接 | `work/out/m14-checks/integration/{macos,ios,android}.log` |
| CLI verify 与真实存档基线 | 64 通过、1 既有跳过，存档前后哈希不变 | `work/out/m14-checks/integration/` |
| Python 工具与打包完整回归 | 109 + 202 项通过 | `work/out/m14-checks/integration/python-{tools,package}.log` |
| Python 编译、Shell 语法、三端预检与仓库审计 | 通过 | `work/out/m14-checks/integration/` |
| macOS 入口 build/package 预览及 build 检查模式 | 通过；无候选输出 | `work/out/m14-checks/integration/macos-entry-results.json` |
| 独立代码复审 | 原六项及新增 P2 全部关闭；最终独立内存对照 6/6 通过 | `work/out/m14-checks/review/closeout-report.md` |
| 真实 macOS 构建、签名、公证、DMG 与设备验收 | 按用户要求暂停 | 未执行 |

## 后续构建及验收

用户恢复构建后，再从确认的提交生成新候选。真实 Apple 工具链、Developer ID 与公证条件、Apple Silicon 机型及系统、arm64 进程与 Metal 后端均需单独记录。干净账户从 DMG 复制至“应用程序”、弹出镜像后 Finder 启动、只读应用内容与可写用户目录、升级与卸载保档、Command 菜单及快捷键、Retina/Spaces/外屏、音频和恢复继续待测。代码检查或 Windows 合成测试均不能代替这些结果。
