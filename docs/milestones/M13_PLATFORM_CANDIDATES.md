# M13 Windows、Android 与 iOS 候选包准备

2026-12-29 接续 [M12](M12_STARTUP_SAVES_BUILDS.md)，推进[五端任务书](../release/MULTIPLATFORM_RELEASE_TASKS.md)的 M13。当前仍在开发验证阶段，任务书的六项验收保持未勾选。仓库版本仍为 0.1.5，未发布。

## 分工与证据

Windows、Android、iOS 分别由独立执行代理处理，另设集成审查和原工作区门禁验证。子代理使用 `firten/gpt-6.3-astra`、`xhigh`，按文件划分写入范围。执行线程随后均收到服务端累计 100 次调用上限错误，新建接手线程也立即返回相同错误；主代理接手收尾和验证，独立集成审查未完成。接手时已有改动的快照保存在本地 `work/out/m13-checks/orchestrator-start/`，不包含无关归档。

本仓库验证日志位于 `work/out/m13-checks/final/`，分平台证据位于其上级目录。合成夹具、离线检查、真实数据检查、正式候选包和设备验收分别记录。

## Windows

M13-01 的 NSIS 安装与卸载共用明确的发行文件清单，不再递归移走存档或删除 Data。旧系统档保留原位，缺少系统档但存在恢复残留时停止安装。逐文件检查错误，拒绝目录联接重定向，避免后续资源写入或删除继续发生。安装版写入 `.imouto-installed`，便携 ZIP 不含该标记。测试使用临时目录与合成数据，移除真实注册表、开始菜单和桌面集成。

M13-02 修复副屏断开后缩小窗口会使标题栏消失的恢复位置判断，增加显示器移除、缩放和物理点击映射回归。物理多屏和混合 DPI 仍待测。

Windows ZIP 和 NSIS 候选包及干净账户验收结果待补充。混合 DPI、多屏、驱动、音频切换、锁屏和休眠结果待测。

## Android

M13-03 新增 APK 独立核验，核对 Release 正式签名、应用身份、版本号、API 26、arm64、媒体存储方式、本地 ZIP 头的真实 16 KB 偏移和每份原生库的 ELF LOAD 对齐。拒绝调试证书、重复或异常归档路径及资源内容不一致，验证成功前不复制候选 APK。暂存目录只清理本次创建的内容。

Android 资源更新先使旧完成标记失效，复制长度不符或中途失败时不提交新标记。已有系统档、四槽和配置保持原字节，重试后再确认完整资源。

本机已有 SDK、NDK、JDK 和受控签名配置。只读复核历史正式包为构建号 105、API 24、签名匹配；已有 shell 样本为构建号 106、API 26，但为调试包，不能作为正式升级证据。连接设备运行 Android 15 / API 35、4 KB 页，当前安装 106。未进行安装、卸载或清除数据，不能据此认定隔离副本升级已经通过。正式候选包、真实空间不足和 M13-04 触控及生命周期结果待测。

## iOS

M13-05 强制检查当前提交和完整候选版本对应的唯一内嵌来源，保留预发布后缀；核对 arm64 真机 Mach-O、入口与段边界、0755 权限、版本、图标、横屏及文件共享设置。注入后比对主程序、plist 和资源目录摘要，最终审计通过后原子替换，失败保留旧 IPA。内部壳不能作为用户交付物。

Metal 日志按四组 GPU 测试逐项核对真实后端、完成、忽略和提前返回，空测试或跳过不能当成功。静态库构建后追加 arm64 检查。修复中断改动中的调用参数不一致、过期夹具和 Windows 测试原地恢复环境变量导致空 Git 配置丢失的问题。

Windows 主机已安装 iOS Rust 目标，并配置既有 Actions 构建入口及本地字体。macOS 真实链接、同提交远程构建、本地完整包注入和 M13-06 的 iPhone、iPad 验收结果待测。

## 开发检查

Rust、Python 和脚本检查均在平台实现收尾后复跑。

| 项目 | 结果 | 本地证据 |
|---|---|---|
| 格式、桌面全目标检查、工作区 Clippy | 通过 | `final/{format,desktop,clippy}.log` |
| 离线工作区测试 | 2,100 项通过 | `final/workspace.log` |
| 真实数据 shell 与 render 测试 | 481 项通过 | `final/real.log` |
| iOS 和 Android 交叉检查 | 通过 | `final/{ios,android}.log` |
| CLI 构建及基线 | 64 项通过，`dxarchive.header` 既有跳过 1 项 | `final/{cli-build,verify}.log` |
| 真实存档目录 | 前后文件名和 SHA-256 一致 | `final/saves-{before,after}.json` |
| Python 工具与打包回归 | 93 与 143 项通过，0 失败 | `final/python-{tools,package}.log` |
| Python 编译、Shell 语法 | 通过 | `final/{compile,shell}.log` |
| 现行版本与 0.2.0 三端预检、仓库审计 | 通过，仓库泄漏数 0 | `final/{dry-current,dry-candidate,audit}.log` |

Windows NSIS 合成安装器回归 8 项覆盖中文路径安装、升级、卸载、重装、恢复残留、只读和被占用文件、目录联接重定向，逐文件核对保留内容。iOS 注入 11 项、iOS 打包 6 项、Android 打包 31 项均纳入上述完整打包回归。

原始 Godot 工作区只读门禁由独立代理执行，13 组命令均退出 0。Converter、工具、移动工具分别 71、95、85 项；C# 317 项；Android 插件 76 项；Godot 总门禁与 `ClockTest` 11 项检查通过。引擎退出有 4 个 ObjectDB 实例泄漏警告，未改动该仓库。证据在其本地 `work/out/m13-workspace-gates/`。

## 剩余验收

完整开发门禁通过后提交并推送实现，随后从同一提交生成 `0.2.0-rc1` 本地候选，日志位于 `work/out/m13-checks/candidate-build/`。候选包与设备结果尚未取得时保持待测，独立集成复审仍需补充。提交与推送仅用于代码交接，不能代替用户验收或授权发布。
