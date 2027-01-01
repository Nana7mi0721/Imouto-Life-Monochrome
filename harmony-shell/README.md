# HarmonyOS NEXT 正式宿主与 `release-dist` 闭环

当前已实现完整的 HarmonyOS NEXT（`aarch64-unknown-linux-ohos`）纯 Rust 引擎宿主与 `release-dist` 未签名 `.hap` 打包/审计闭环：`OH_NativeVSync`（60 Hz 逻辑限频 + `OH_NativeVSync_SetExpectedFrameRateRange` + 定时器回退）、`librawfile.z.so` 首次启动原子资源暂存、真实 `ShellSession` + `OhosAudioBackend`（含无锁音频中断状态机 `on_interrupt`）、`notifyMemoryLevel` 内存分级回调、`onBackPress` 返回键路由、`mobile_touch::MobileTouchController` 共享移动端触控状态机、`HarmonySandbox` 显式沙盒路径校验、ArkTS `DocumentViewPicker` 存档导入导出桥接，以及 `release_audit.py --platform ohos-shell` / `artifact_verify.py` 验真与 `.github/workflows/ci.yml` 的 `ohos-check` 门禁。原生宿主未提供显式沙箱路径前，仍拒绝回落到桌面 `HOME`/`XDG_*` 目录。

## 使用

在仓库内用 Bash 执行以下命令。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
export PYTHONUTF8=1
bash tools/build-shell-ohos.sh --help
bash tools/build-shell-ohos.sh --dry-run
bash tools/build-shell-ohos.sh --check-only
bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist --dry-run
bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist
bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist --game-data /path/to/Data
```

省略参数时执行 `--check-only`。`--build-unsigned-hap`（可选 `--profile debug|release|release-dist`，默认 `release`，其中 `release-dist` 映射到 `hvigor` `buildMode=release`；可选 `--game-data <path>`、`--media-pak <file>`、`--no-media-pak`、`--keep-extra-fonts`、`--allow-empty-data`、`--keep-staged-rawfile`、`--dry-run`）会先执行离线探针，再将只读游戏资产暂存到 `harmony-shell/entry/src/main/resources/rawfile/wolf_data/`（自动生成 `_wolf_manifest.txt` 与无前导点的 `_wolf_stamp.txt` 内容摘要，避免 `hvigor` 资源编译器跳过 dotfile，并剔除玩家 `SaveData*.sav`），交叉构建 `libwolf_shell.so` 并拷入 `harmony-shell/entry/libs/arm64-v8a/`，最后调用 `hvigorw` 产出未签名 `.hap`（规范发布归档位置为 `work/out/dist/shell-ohos/<version>/ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap`），并可经 `release_audit.py --platform ohos-shell`（或 `--ohos-hap <file>`）与 `tools/package/artifact_verify.py`（`verify_ohos_hap`）完成包体与结构审计。

使用 Command Line Tools（例如 `D:\Program\Huawei\command-line-tools`）时建议同时导出：
```bash
export DEVECO_SDK_HOME="/d/Program/Huawei/command-line-tools/sdk"
export OHOS_SDK_HOME="/d/Program/Huawei/command-line-tools/sdk/default/openharmony"
export HVIGOR_HOME="/d/Program/Huawei/command-line-tools/hvigor"
source tools/env.sh >/dev/null 2>&1
```
`tools/env.sh` 会自动将存在的 `hvigor/bin`、`tool/node`、`ohpm/bin` 与 `toolchains` 转为 msys 路径并去重追加到 `PATH`。

注意：首次运行 `hvigorw` 需要下载 `pnpm@10.28.2` 至用户缓存（可配合 `HTTP_PROXY` / `HTTPS_PROXY`）。

### 正式宿主与 `release-dist` 闭环清单
- 应用图标统一由 `ios-shell/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png` 生成 512×512 不透明 RGB PNG（`app_icon.png` / `icon.png` / `startIcon.png`），`tools/test_ohos_platform.py` 强制校验尺寸与零透明通道。
- HarmonyOS Stage 模型：`EntryAbility` 双横屏锁枚举 `"auto_rotation_landscape"`，`compileSdkVersion` / `targetSdkVersion` 为 `"26.0.1"`，`compatibleSdkVersion` 为 `"6.0.0(20)"`。
- 首次启动由 `crates/wolf-shell/src/ohos/staging.rs` 经 `librawfile.z.so` 在后台线程原子解压到 `<filesDir>/data/`，完成后原子写入 `<filesDir>/data/.staging_stamp`；`Save/System.sav` 采用 `preserve_if_exists = true`，绝不覆盖玩家存档。
- 主循环由 `OH_NativeVSync`（60 Hz 逻辑限频 + `OH_NativeVSync_SetExpectedFrameRateRange` 帧率区间请求 + 100 ms 看门狗/16 ms 定时器回退）驱动 `ShellSession` + `OhosAudioBackend`（`on_interrupt` 仅执行无锁原子状态转移与静音标记，配合 `request_resume_after_interruption` 恢复）+ 共享 `mobile_touch::MobileTouchController`。
- 系统生命周期桥接：`EntryAbility.ets` 转发 `wolfShell.notifyMemoryLevel(level)` 至原生层；`Index.ets` 实现 `onBackPress(): boolean` 统一返回键交互；`DocumentViewPicker` 经 `MobileHostBridge` 复用 `save_transfer.rs` 校验与原子导入导出。
- 审计与 CI 门禁：`tools/release_audit.py` 支持 `--platform ohos-shell`（及 `--ohos-hap`），`tools/package/artifact_verify.py` 提供 `verify_ohos_hap` 验真，`tools/package_tui.py` 覆盖 `ohos` profile；`.github/workflows/ci.yml` 的 `ohos-check` job 持续执行 `cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib --locked`。
- 人工在 HarmonyOS 7.0 虚拟机安装带游戏数据的未签名 HAP 验收：桌面图标、标题画面与字体/BGM/点击音效、音频中断恢复、标题与存档滑动预选、4 页存档（1–16 槽）翻页、返回键、新建/读取存档、导入导出与前后台切换。

省略参数时执行 `--check-only`。帮助和预览只用 Bash 内建命令。检查结果写到标准输出，可重定向到本地日志。退出码 0 表示本次预检没有命中已知阻塞，1 表示存在阻塞或证据不足，2 表示参数无效。通过预检仅说明可继续开发验证。

- 检查模式使用本地 Python 3，可用 `PYTHON_BIN` 指定解释器。优先用 `rustup which` 取得当前工具链的 rustc 和 Cargo。没有 rustup 时从 PATH 查找。检查目标列表、实际 cfg 和目标库目录中的 `libstd-*.rlib`。
- 可通过 `DEVECO_HOME` 指定安装根目录，通过 `DEVECO_SDK_HOME` 或 `OHOS_SDK_HOME` 指定 SDK 根目录。支持直接包含 `ets/` 和 `native/` 的目录、`default/openharmony/`、`openharmony/` 和数字 API 子目录。在同一 SDK 内检查 ArkTS、clang、arm64 sysroot 及 N-API、XComponent、NativeWindow、OHAudio 头文件。hvigor 或 hvigorw 可放在 PATH、`HVIGOR_HOME/bin` 或 DevEco 的 `tools/hvigor/bin`。DevEco 启动器和 hdc 仅报告可见性。
- `tools/env.sh` 仅透传已显式设置的 `DEVECO_HOME`、`DEVECO_SDK_HOME`、`OHOS_SDK_HOME`、`HVIGOR_HOME`（不写死私有默认路径，未安装时不报错）；在 Git Bash 中会通过 `cygpath -u` 将存在目录的 `tools/hvigor/bin`、`bin` 与 `toolchains` 转为 msys 路径并去重追加到 `PATH`。例如：
  ```bash
  export DEVECO_HOME="/d/Program/Huawei/DevEco Studio"
  source tools/env.sh >/dev/null 2>&1
  bash tools/build-shell-ohos.sh --check-only
  ```
- 通过 `cargo tree --offline --frozen` 检查目标普通依赖，使用现有锁文件和本地缓存。缓存不全时报告失败。探针禁用 rustup 自动安装，不调用 hvigor、包管理器安装命令或设备工具，不编译、不签名、不生成候选。发现启动器和 SDK 文件也不能证明插件、链接或设备可用。

## 继续条件

1. 先确认目标标准库、匹配的 SDK 与构建工具齐备。保持桌面文件对话框和手柄依赖隔离，并检查所有直接引用的源码 cfg。依赖树无法证明 Rust 调用点均可编译。
2. Phase 1 架构解耦方向为在 `wolf-render` 中解耦 `winit`（OHOS 锁定 `wgpu` GLES/EGL，不拉入 Vulkan）、在 `wolf-audio` 中抽离 `cpal`，并在 `wolf-shell` 的 OHOS 依赖树中移除 `winit` / `cpal` 及其 X11 / Wayland / ALSA 传递依赖（以实际 `cargo tree` 与 `cargo check --lib` 结果为准）。Phase 2 再通过自建薄 ArkTS / `OH_NativeXComponent` 宿主接入 UIAbility 生命周期、窗口表面、触控事件与 OHAudio 后端。
3. 使用 OHAudio 验证合成 PCM、暂停与重建；用 ResourceManager 读取合成资源，在应用私有目录验证写入和重启回读；文件选择器按系统授予的 URI 访问，覆盖取消和授权失效。
4. 达到原生链接和打包条件后，再在获准的设备阶段依次验证 HAP 安装、首帧、触摸、音频、持久化和后台恢复。上述六项均未验证。

## 本地回归

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
export PYTHONUTF8=1 CARGO_NET_OFFLINE=true RUSTUP_AUTO_INSTALL=0
export WOLF_DATA_ROOT="$PWD/work/out/no-data-for-tests" WOLF_GAME_DIR="$PWD/work/out/no-such-game"
python -B -m unittest discover -s tools -p 'test_build_shell_ohos.py' -v
python -B -m unittest discover -s tools -p 'test_ohos_platform.py' -v
cargo test --offline --frozen -q -p wolf-shell --lib platform::
```

第一组使用合成目录和模拟工具输出。第二组需要本地 Rust 工具和六个目标的依赖缓存，工具环境中的跳过项不能算作通过。最后一条在开发机的本机目标运行平台单元测试。
