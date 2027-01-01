# 贡献指南（Contributing Guide）

感谢对本项目（2D 游戏数据级纯 Rust 重构运行时与 `wolf-shell` 跨平台宿主）的关注与支持！为了保持仓库的代码质量、结构规范与协作效率，请遵循以下流程与约定。

---

## 1. 架构总览

本仓库采用 **9-crate Cargo Workspace** 纯 Rust 多模块结构：

- `crates/wolf-format`：WOLF RPG 格式解析（Game.dat、数据库、字节码、DXArchive VER6）
- `crates/wolf-save`：`.sav` 存档双向序列化与变量映射（`#![forbid(unsafe_code)]`）
- `crates/wolf-vm`：字节码虚拟机调度器与执行引擎
- `crates/wolf-render`：离屏渲染、wgpu 管线与文字排版（`#![forbid(unsafe_code)]`）
- `crates/wolf-audio`：无锁安全 SPSC 环形缓冲混音与音效调度（`#![forbid(unsafe_code)]`）
- `crates/wolf-game`：游戏业务层（地图逻辑、UI 状态机、交互判定、设置与相册）
- `crates/wolf-cli`：命令行工具（验证 `verify`、预编译 `precompile`、回放、严格参数检查与 `--allow-bad-checksum`）
- `crates/wolf-launcher`：Windows 无控制台启动引导器（符号链接/重解析点防护、参数白名单、`PerMonitorV2` DPI 清单）
- `crates/wolf-shell`：纯 Rust 跨平台宿主壳（`#![deny(unsafe_code)]`），内置 `platform/` 编译期平台抽象层（`desktop`/`windows`/`macos`/`linux`/`mobile`/`android`/`ios`/`harmony`），桌面端通过 `rfd`（Linux 仅 `xdg-portal` 无 `gtk3`）与 `gilrs` 提供原生文件对话框与手柄支持，移动端（Android / iOS / OHOS）零泄漏

原生宿主与平台封装工程（统一收归至 [`platforms/`](platforms/README.md)，非 Cargo crate）：
- `platforms/android/`：Gradle 工程（`GameActivity`、`shortEdges` 刘海屏主题，release-only 正式签名 APK，见 [platforms/android/README.md](platforms/android/README.md)）
- `platforms/ios/`：XcodeGen + ObjC 薄 Metal 宿主（链接 `wolf-shell` 静态库，契约见 [docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md)，禁提交 `.xcodeproj`）
- `platforms/harmony/`：HarmonyOS NEXT ArkTS Stage 薄宿主（`XComponent`/GLES、`OHAudio`、`OH_NativeVSync`、`DocumentViewPicker`、`auto_rotation_landscape`，详见 [platforms/harmony/README.md](platforms/harmony/README.md)）
- `platforms/linux/` / `platforms/macos/`：Linux AppImage 封装（`AppRun` / `ImoutoLife.desktop`）与 macOS `.app` Bundle 模板（`Info.plist`）

---

## 2. 环境准备

1. **Rust 语言工具链**：Rust Stable（以 [rust-toolchain.toml](rust-toolchain.toml) 为准，`rust-version = "1.87"`）。
2. **构建环境**：
   - Windows 环境推荐在 Git-Bash 中执行构建与测试脚本。
   - Linux 环境仅需 `libasound2-dev libudev-dev pkg-config`（**无需** `libgtk-3-dev`）。
   - 每次会话开始时载入环境配置：
     ```bash
     source tools/env.sh
     ```
3. **移动端可选工具**：Android 打包需 NDK / JDK / Gradle 及正式 release keystore；iOS 构建需 macOS + Xcode + XcodeGen（或通过 `.github/workflows/ios-shell-unsigned.yml` 在 CI 构建 engine-only IPA 后本地注入 Data）；HarmonyOS NEXT 打包需 Command Line Tools（`ohos` SDK / `hvigor`）与 `aarch64-unknown-linux-ohos` target。

---

## 3. 开发与测试流程

### 3.1 本地编译与运行
```bash
cargo build -q --workspace
cargo run -p wolf-shell -- --data-root="$PWD/work/Data"
```

### 3.2 运行测试
- **离线工作区测试**（跳过需原始游戏数据的用例；可用隔离数据根避免污染 `work/Data/Save/`）：
  ```bash
  cargo test -q --workspace
  ```
- **完整数据验证测试**（需设置原始数据绝对路径）：
  ```bash
  WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>
  ```
  > `cargo test` 以各 crate 根为工作目录，相对数据路径会被解析到 crate 目录，需数据用例**静默跳过**，形成"假全绿"。真实数据下仍有已知的姊妹作期望值/事件语义差异用例（如 `-p wolf-game`，见 [AGENTS.md](AGENTS.md) §2），不是缺陷。
- **数据一致性校验**：
  ```bash
  WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
  ```

### 3.3 跨平台壳检查
```bash
cargo check -p wolf-shell --all-targets
cargo test -p wolf-shell --lib
cargo check --target aarch64-apple-ios -p wolf-shell --lib            # 已安装 target 时
cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib   # 已安装 target 时
```

CI（[.github/workflows/ci.yml](.github/workflows/ci.yml)）会自动运行全部 **7 个 job**：`check-and-test`（Windows `--locked`）、`linux-check`（无 `libgtk-3-dev` + 合成打包）、`macos-check`（arm64 + 合成打包）、`android-check`、`ios-check`、`ohos-check` 与 `tooling-and-audit`。

---

## 4. 提交前验证闸门

一轮改动收尾时，至少跑完下列闸门：

```bash
cargo fmt --all -- --check
cargo clippy -q --workspace --all-targets -- -D warnings
cargo test -q --workspace
cargo check -p wolf-shell --all-targets
cargo check --target aarch64-apple-ios -p wolf-shell --lib           # 已安装 target 时
cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib  # 已安装 target 时
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify   # 基线 PASS 64 / 1 SKIP
python tools/package_tui.py --profile release-six --dry-run          # 演练六端宏（或 --profile release --dry-run）
python tools/release_audit.py --repo-scan                            # leaks=0
python -m unittest discover -s tools -p "test_*.py"
python -m unittest discover -s tools/package -p "test_*.py"
```

需要真实数据时，按 crate 逐个跑：`WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>`。

---

## 5. 发布闸门（硬性）

- 未经用户当轮明示授权"已验收、可以发布"，**禁止**创建或推送 `v*` tag、创建或编辑 GitHub Release、上传任何发布资产。自主 commit/push 只代表代码交接，不等于发版。
- Android 打包脚本 `tools/package-shell-android.sh` 为 **release-only**（`:app:assembleRelease` + 正式签名，拒绝 `--debug`）。
- iOS 只发布**已注入 Data 的 full IPA**；engine-only IPA 属构建中间产物，**禁止**上传 GitHub Release 或任何面向用户的资产（Actions 内部 artifact 仅用于构建注入）。
- 发布包必须先在本地完成构建并由用户验收；误发布时立即撤下并如实报告影响。

---

## 6. 协作约定与代码准则

1. **写作用域隔离**：在并行开发或多模块重构时，各任务涉及的文件范围需明确界定，避免修改冲突。
2. **`unsafe` 与依赖边界**：
   - `wolf-render`、`wolf-save`、`wolf-audio` 保持 `#![forbid(unsafe_code)]`；`wolf-shell` 保持 `#![deny(unsafe_code)]`。
   - 桌面专用依赖（`rfd`、`gilrs`）严禁泄漏到 Android / iOS / OHOS 目标。
3. **数据与敏感文件保护**：
   - 绝对不要提交原始受限游戏解包资产（`work/Data/`）、`*.wolf` 或签名凭据（`*.keystore`/`*.jks`/`*.p12`/`*.mobileprovision`）。
   - 构建生成物、`.xcodeproj`、临时分析探针与私有截图切勿提交至版本库。
4. **提交规范**：
   - 提交信息应简明准确，描述修改动机、涉及模块与验证方式。
   - 保持中性、客观的工程化技术描述。
5. **深入阅读**：
   - 详细工程协作规则见 [AGENTS.md](AGENTS.md)。
   - 历史进度与里程碑日志见 [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)。
   - 全量文档导航见 [docs/README.md](docs/README.md)。
