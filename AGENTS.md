# AGENTS.md — 协作与工程约定（《妹！生活 ～単色～》Rust 重写）

本文件是每个 agent（Lead / 子代理 / teammate）开工前必读的操作约定。项目总览、数据勘察结论、代际差异与陷阱见 docs/HANDOFF_M0.md；动代码前先读它。

## 0. 最高优先级：多用子代理并行

- **模型额度有期限，尽量把可并行的任务拆开并行推进**：能独立完成的调研、测试编写、某个 crate/文件的实现，优先交给子代理/teammate 同时做，Lead 负责拆分、去冲突、验收与文档。
- **写作用域必须互不重叠**：拆任务时把「要改的文件/目录」写进共享任务的 write_scopes；一个文件同一时间只允许一个 owner 改。新增测试文件天然适合并行（每人一个 tests/xxx.rs）。
- 依赖关系用 blocked_by：例如「依赖鼠标输入的菜单测试」必须等输入桥接任务完成后再跑。
- 每完成一个任务就向 lead send_message 汇报：改了什么文件、跑了什么命令、测试输出、坑；不要各自 commit。

## 1. 每次 bash 的固定开头

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
```

- 路径优先使用脚本自动推导的仓库根目录；PowerShell 路径只在 env.ps1 等 Windows 脚本里用。
- 保持 `$HOME/.cargo/config.toml` 里的 `[http] proxy=''`；不要开 sccache（会破坏 MSVC 链接）。
- 临时输出放 work/out/，不要用 /tmp（Windows 上 bash 子进程写 /tmp 会 PermissionDenied）。
- Python 补丁脚本写 newline='' 并先写 .new 再 os.replace。

## 2. 数据与测试

- 数据根是 **work/Data**（已解包的本作数据，175MB，已 gitignore）。不要把它提交进 git。
- 默认 `cargo test -q --workspace` 会跳过需要数据的用例（缺数据就 eprintln skipping 后 return），必须保持 exit 0。**两个例外**：① 少数用例（如 `m18_t18_regressions`）按 `CARGO_MANIFEST_DIR` 自解析仓库根的 `work/Data`，本机存在 `work/Data` 时它们会真的跑起来；`m18_t18_regressions::hidden_and_transparent_pictures_do_not_report_hover`（1 vs 0）、`db::tests::sysdatabase_decodes_the_face_graphic_type` 等是长期记录的既有差异（见 docs/HANDOFF_PROGRESS.md），不是回归。② **玩家游玩会覆盖 `work/Data/Save/`**（`System.sav` + `SaveData*.sav`），此后默认 workspace 跑分会额外红一批依赖存档的用例；把 `work/out/retail_saves/System.sav` 拷回 `work/Data/Save/System.sav` 并移走 `SaveData*.sav` 即可回到基线口径（拷回前先备份玩家存档）。
- **`work/Data/Save/` 的干净基线**：只保留 `System.sav`（零售 sha256 `aaf62fc5…`，同
  `work/out/retail_saves/System.sav`），不放 `SaveData*.sav` / `.prev`；玩家存档一律先备份到
  `work/out/player_saves_backup/<日期>/` 再动。**真实数据根下跑测试会往 `work/Data/Save/` 写新存档**，
  跑完请恢复干净基线；离线门禁用隔离根
  `WOLF_DATA_ROOT="$PWD/work/out/no-data-for-tests" WOLF_GAME_DIR="$PWD/work/out/no-such-game" cargo test -q --workspace`，
  既跳过数据用例又不污染开发期数据根。
- `crates/wolf-save/tests/typed.rs` 无视 `WOLF_DATA_ROOT`，只读 `WOLF_GAME_DIR`（缺省指 Steam 实机安装目录）
  的实机存档；玩家实况值与零售期望值不同，`the_tables_hold_the_numbers_the_game_ships` 属长期记录的既有差异，
  **不要**为了让用例变绿去改玩家 Steam 存档。
- 真正跑本作数据测试用：`WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate>`。**必须绝对路径**——`cargo test` 以各 crate 根为工作目录，`work/Data` 这类相对路径会被解析到 crate 目录而静默 skip（于是假「全绿」）；已知本作数据上跑整套 `-p wolf-game` 会有若干姊妹作期望值/事件语义差异用例失败（长期记录于 docs/HANDOFF_PROGRESS.md），不是缺陷。
- 每个里程碑结束跑：`cargo test -q --workspace`、`cargo check -p wolf-shell --all-targets`、`cargo check --target aarch64-apple-ios -p wolf-shell --lib`（已安装 target 时）、`cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib`（已安装 target 时）、`WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`（PASS 64 / 1 SKIP 为 M0 基线）、`python tools/package_tui.py --profile release-six --dry-run`（或 `--profile release --dry-run`）、`python tools/release_audit.py --repo-scan` 与 `python -m unittest discover -s tools -p "test_*.py"` / `tools/package`，需要时再跑 `verify --wolf <安装目录>/Data.wolf`。
- 本作自己的期望值在 docs/BASELINE.json；**不要照抄姊妹作 imoto life 的 BASELINE.json**（那是第一部游戏的数值）。

## 3. 纯 Rust `wolf-shell` / 截图 / 前台

- **不要用 PowerShell 抢前台或模拟按键截图**（用户明令会打断他操作电脑）。原版游戏的截图只能由用户按游戏内 PrintScreen（Game.ini ScreenShotFlag=1，产物在安装目录，1024x576 原生）。
- 纯 Rust 前端（`wolf-shell`，`wgpu` + `winit`）直接运行：`cargo run -p wolf-shell -- --data-root="$PWD/work/Data"`；离屏/自动验证优先走 `wolf-cli` 或 `wolf-shell` 自身参数，不抢前台。
- 原 Godot 4.7.2 / `wolf-gdext` 前端、脚本与文档已归档到本地 gitignore 备份 `work/backup/godot-legacy-c98fc04/`，仓库主干不再包含 `godot/`、`wolf-gdext` 或 `smoke-godot.sh`。
- 需要视觉核对时优先用已有实机截图（docs/REFERENCE.md 有 10 张目录）或离线 `capture` 基线。

## 4. 本作特有的“不要做”

- 不要为 Sys 变量 104/105 建 player/camera/滚动模型：本作 5 张注册地图全是定屏，脚本不读写这两个变量，引擎只需输出常量。
- 不要把 opcode 104（本作没有）或战斗模板当待实现功能；战斗表/ BattleEffect 资产是可标死的模板残留。
- 不要把 .wolf 解密当难题（VER6 已解开、verify --wolf 1,361/1,361 逐字节通过）。
- 没读官方说明书/实机截图前，不要凭调研报告臆造 UI 数值。

## 5. 代码与提交

- **M12–M17 统一验收安排（用户约定）**：先连续完成各阶段的实现、开发检查、代码复核及 M17 可行性结论，再统一准备候选包和整体验收；不要在每个里程碑结束时询问是否打包、构建候选或开始验收。阶段内继续必要的开发编译、单元测试、合成打包测试和 dry-run，真实候选构建、设备及玩家验收统一后置。汇总未完成项与外部阻塞，不以开发测试代替验收结果。统一验收与发布授权分别处理，仍遵守下文发布闸门。
- 仓库是 Cargo workspace，**9 个 crate**：`wolf-format` / `wolf-save` / `wolf-vm` / `wolf-render` / `wolf-audio` / `wolf-game` / `wolf-cli` / `wolf-launcher` / `wolf-shell`。`crates/wolf-shell/src/platform/` 是编译期单态化平台抽象层（`PlatformServices`：`desktop` / `windows` / `macos` / `linux` / `mobile` / `android` / `ios` / `harmony`）。六端宿主架构：`windows`/`macos`/`linux` 桌面端直连 `winit` + `wgpu`（Linux/macOS 打包封装位于 `platforms/linux/` 与 `platforms/macos/`）；`platforms/android/`（Gradle，`GameActivity` + `sensorLandscape`）；`platforms/ios/`（XcodeGen + ObjC Metal，`UIInterfaceOrientationLandscapeLeft/Right`）；`platforms/harmony/`（ArkTS Stage + `XComponent`/GLES + `OHAudio` + `OH_NativeVSync` + `DocumentViewPicker`，`auto_rotation_landscape` 禁竖屏）。HarmonyOS 未注入显式沙盒路径前仍须拒绝回落到 Linux XDG 目录。
- CI（`.github/workflows/ci.yml`）为 **7-job 门禁**：`check-and-test`（Windows `--locked` fmt/clippy/test）、`linux-check`（GTK-free `xdg-portal` + 合成打包）、`macos-check`（arm64 + 合成打包）、`android-check`、`ios-check`、`ohos-check`、`tooling-and-audit`（含三端移动红线：Android `sensorLandscape`、iOS 双横屏/`CADisableMinimumFrameDurationOnPhone`、OHOS `auto_rotation_landscape` 且三端均禁竖屏）。
- 打包控制台已模块化为 `tools/package/tui/`（9 个模块：`model`/`env`/`matrix`/`planner`/`runner`/`verify`/`ui`/`menu`/`cli` + 薄门面 `tools/package_tui.py`），支持 `release-six`（`windows + android + ios + ohos + linux-ci + macos-ci`，可配 `--platforms` 与 `--reuse-latest`）与 `--matrix` 六端状态与跨提交 SHA 告警矩阵。
- `unsafe` 边界（硬性）：`wolf-render`、`wolf-save`、`wolf-audio` 保持 `#![forbid(unsafe_code)]`；`wolf-shell` 保持 `#![deny(unsafe_code)]`（`platform_dialog.rs` 与 `gamepad.rs` 零 `unsafe`）。
- `platforms/android/`（Gradle，`GameActivity` + `shortEdges` 刘海屏主题）、`platforms/ios/`（XcodeGen + ObjC 薄宿主，链接 `wolf-shell` staticlib，禁提交 `.xcodeproj`，已开启 `UIFileSharingEnabled` / `LSSupportsOpeningDocumentsInPlace`）与 `platforms/harmony/`（ArkTS Stage，`XComponent`/GLES + `OHAudio` + `OH_NativeVSync` + `DocumentViewPicker`，`auto_rotation_landscape` 双横屏锁）分别是三端移动端纯 Rust `wolf-shell` 宿主工程。Android 打包脚本 `tools/package-shell-android.sh` 为 **release-only**（`:app:assembleRelease`，必须正式签名，拒绝 `--debug`）；iOS 宿主契约见 `docs/IOS_METAL_SHELL.md`，`main.m` 只调 `wolf_shell_ios_main()`，绝不自行调用 `UIApplicationMain`；HarmonyOS 未签名 HAP 由 `tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist` 构建。六端构建产物统一归档于顶层 `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`（已 gitignore）。
- 不新增外部依赖，除非有充分理由并先问 lead。桌面端文件对话框与手柄依赖（`rfd` `0.17` 仅启用 `xdg-portal` 无 `gtk3`，`gilrs` `0.11`）及全部直接引用必须限定在 Windows、macOS 或 `all(target_os = "linux", not(target_env = "ohos"))` 的桌面条件下；Android、iOS、OHOS 均不得选择这些依赖。OHOS 实际报告 Linux OS 和 OHOS 环境，不能仅按 `target_os = "linux"` 判断桌面能力。
- **Lead 每轮改动完成后自主提交并推送**：该轮适用的验证通过后，Lead 直接 `git add` 本轮相关文件，完成 commit 后执行 `git -c http.proxy= -c https.proxy= push origin master`，不再等待用户逐次确认。子代理仍只汇报、不自行 commit/push。提交前检查 `git status`，只纳入本轮相关文件；工作区里用户已有且不属于本轮的改动不要擅自带上。提交信息使用仓库本地维护者身份。推送失败时保留提交并报告具体错误，不静默跳过。
- **发布闸门（硬性）**：自主 commit/push 只代表代码交接，不等于发版。未经用户明确确认“已验收、可以发布”，禁止创建或推送 `v*` tag、创建或编辑 GitHub Release、上传任何发布资产；每次发布都必须取得用户当轮明示授权。发布包必须先在本地完成构建并由用户验收；误发布时应立即撤下，并如实报告已产生的下载或外链影响。
- **iOS 发布资产规则（硬性）**：禁止把 iOS engine-only IPA 上传到 GitHub Release 或任何面向用户的发布资产；发布只提供已注入 Data 的 full IPA。Actions 内部 engine-only artifact 仅用于构建注入，不得挂到 Release。
- 提交身份使用仓库本地已配置的维护者身份；不要把个人邮箱写进脚本、文档或示例命令。不要把提交身份配置成共享占位账号。
- push：本机**直连 github.com:443 不通**（`git -c http.proxy= -c https.proxy= push` 会报 "Could not connect to server"），而全局配置的本地代理 `http://127.0.0.1:7890` **可用**：用 `git -c http.proxy=http://127.0.0.1:7890 -c https.proxy=http://127.0.0.1:7890 push origin master`。推送后必须核对 `git status -sb` 显示 `master...origin/master`（无 ahead/behind）。
- 不要提交 `work/`、`dist/`、tools/bin|cmake|ffmpeg、*.exe、*.wolf、*.keystore、*.jks、*.p12、*.mobileprovision、prt sc/、docs/相关链接.txt。
- `docs/plans/`、`docs/reviews/`、`docs/research/`、`docs/攻略文档/` 是**纯本地工作区**（`.gitignore` 屏蔽，**全目录不入库、不追踪**）：历史文档仅保留在本机，不要靠 `git add -f` 重新入库。
- 图标资源统一维护在 `crates/wolf-shell/assets/icons/`；`platforms/ios/*.xcodeproj` 等生成物禁止提交。
- 每推进一步在 docs/HANDOFF_PROGRESS.md 末尾追加一条进度（历史日志），并把当前状态同步到 docs/HANDOFF_M0.md §11.1（方便下次交接）；里程碑结束写对应的 docs/M*_*.md 说明。
- 源码注释只保留约束型信息：不可违背的调用顺序、原版字节码/编码硬边界、平台 OS 限制与 `unsafe` 不变量。删除复述代码、历史排障日记、旧编号（`BUG-xx` / `T12` / `previous port`）和已下线机制名（如 `tenths UI`）；历史细节留在 `docs/reviews/`。原生菜单文本统一称 `12xxx save-grid`。


## 6. 内容安全

- 面向用户的说明与代码注释避免露骨性词汇，保持中性技术描述（否则可能触发 Provider content_filter）。

## 7. 里程碑收尾与空间清理

每完成一个里程碑（测试全绿、HANDOFF 进度已更新）后，必须做一次空间清理，避免 target/ 与临时探针无限堆积（本项目曾一度到 9.4 GB）。

- 常规清理（保留可运行的 debug 产物）：
  ```bash
  cd "$(git rev-parse --show-toplevel)"
  rm -rf target/debug/incremental target/release target/ver6 work/out/saveprobe
  find work/out -maxdepth 1 -type f \( -name '*.pdb' -o -name '*_probe.exe' -o -name '*probe*.pdb' \) -delete
  du -sh . work work/Data target 2>/dev/null
  ```
- 彻底清理（交付/换机前；删除整个 target，下一次验证前重新 `cargo build -q --workspace`）：
  ```bash
  rm -rf target work/out/saveprobe
  ```
- 永远不要删除：`work/Data`（175 MB 本作解包数据）、`dist/`（统一发布产物目录）、`docs/`、`crates/`、`prt sc/`（用户实机截图）。
- 临时探针只放 `work/out/` 或未跟踪的 `*.rs`，里程碑收尾时删除；不要把探针、`*.pdb`、`*_probe.exe` 提交。
- 每次清理后把 `du -sh .` 的数字和删除项记进 `docs/HANDOFF_PROGRESS.md` 的进度日志（并在 `docs/HANDOFF_M0.md` §11.1 更新现状数字）。
