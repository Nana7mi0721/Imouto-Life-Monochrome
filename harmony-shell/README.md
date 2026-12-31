# HarmonyOS NEXT 宿主预检

目前可以在开发机上离线检查工具链、交叉链接 `aarch64-unknown-linux-ohos` 的 `libwolf_shell.so`，并通过 Stage ArkTS 宿主工程打包未签名 `.hap`（`entry-default-unsigned.hap`）。`aarch64-unknown-linux-ohos` 由 Rust 报告为 `target_os = "linux"` 和 `target_env = "ohos"`。该组合选择 Harmony 移动平台，启动时在解析运行目录前返回错误。原生宿主提供沙箱之前，不应使用桌面 XDG、当前目录或命令行路径代替沙箱（Phase 2 宿主仅点亮 GLES 诊断帧、`avoidArea` 安全区、触控光标与 `OHAudio` 440 Hz 测试音，尚未接入 `ShellSession` / `ResourceManager` / 沙盒存档）。

## 使用

在仓库内用 Bash 执行以下命令。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
export PYTHONUTF8=1
bash tools/build-shell-ohos.sh --help
bash tools/build-shell-ohos.sh --dry-run
bash tools/build-shell-ohos.sh --check-only
bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release --dry-run
bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release
```

省略参数时执行 `--check-only`。`--build-unsigned-hap`（可选 `--profile debug|release`，默认 `release`）会先执行离线探针，再用 SDK 内置 `clang` / `ld.lld` 交叉构建 `libwolf_shell.so` 并拷入 `harmony-shell/entry/libs/arm64-v8a/`，最后调用 `hvigorw assembleHap --mode module -p product=default -p buildMode=debug --no-daemon` 产出 `harmony-shell/entry/build/default/outputs/default/entry-default-unsigned.hap`（打印路径、大小与 SHA-256，并校验 `work/Data/Save/System.sav` 未变）。

使用 Command Line Tools（例如 `D:\Program\Huawei\command-line-tools`）时建议同时导出：
```bash
export DEVECO_SDK_HOME="/d/Program/Huawei/command-line-tools/sdk"
export OHOS_SDK_HOME="/d/Program/Huawei/command-line-tools/sdk/default/openharmony"
export HVIGOR_HOME="/d/Program/Huawei/command-line-tools/hvigor"
source tools/env.sh >/dev/null 2>&1
```
`tools/env.sh` 会自动将存在的 `hvigor/bin`、`tool/node`、`ohpm/bin` 与 `toolchains` 转为 msys 路径并去重追加到 `PATH`。

注意：首次运行 `hvigorw` 需要下载 `pnpm@10.28.2` 至用户缓存（可配合 `HTTP_PROXY` / `HTTPS_PROXY`）。

### Phase 2 产物与虚拟机验证清单
- HarmonyOS Stage 模型：`EntryAbility` 横屏锁定枚举为 `"auto_rotation_landscape"`（API 26 Schema 要求，支持双横屏且禁竖屏），`compileSdkVersion` / `targetSdkVersion` 为 `"26.0.1"`，`compatibleSdkVersion` 为 `"6.0.0(20)"`。
- 诊断首帧由 `crates/wolf-shell/src/ohos/diag_frame.rs` 以纯 SDF 原语绘制（动态棋盘格、青色安全区边框、移动心跳条与触控十字准星），零资产依赖。
- `OHAudio` 原型通过 `wolf_audio::Engine::with_backend` 驱动（优先 `F32LE`，回退 `S16LE`；实时回调零堆分配、`try_lock()`、`catch_unwind`；`Stop -> Release -> drop(ctx)`）。
- 人工在 HarmonyOS 7.0 虚拟机安装未签名 `.hap` 验证：启动横屏锁、GLES 刷新、触控对齐与安全区框、`onBackground ↔ onForeground` 切换 5 次不崩、`440Hz Tone ON/OFF` 播放与后台暂停恢复。
- Phase 3 交接：在当前桥接之上接入 `ShellSession`、`OH_NativeVSync`、`ResourceManager` 与应用私有沙盒 / URI 存档选择器。

```bash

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
