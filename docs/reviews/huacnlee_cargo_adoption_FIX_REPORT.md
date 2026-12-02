# `huacnlee/cargo` 本机接入与验证报告

**执行日期**：2026-12-02
**工具版本**：`huacnlee/cargo 0.103.0-2`（内置 Cargo `1.102.0`）
**边界**：仅修改当前 Windows 用户的 Cargo 安装与 `~/.cargo/config.toml`；
未修改 `.github/workflows/*`，未向仓库提交任何 Cargo 配置。

## 1. 环境基线

| 项目 | 接入前 |
|---|---|
| `cargo -V` | `cargo 1.100.1 (3acc79c0c 2026-11-05)` |
| `rustc -Vv` | `rustc 1.100.1 (20ddd0171 2026-11-25)`，host `x86_64-pc-windows-msvc` |
| 活动工具链 | `stable-x86_64-pc-windows-msvc`，由仓库 `rust-toolchain.toml` 覆盖 |
| C: 可用空间 | 155.58 GiB |
| 用户 Cargo 配置 | USTC sparse 镜像、`git-fetch-with-cli=true`、`[http] proxy=""` |

安装前已备份：

- `~/.cargo/config.toml.bak`
- 原 Cargo 由安装器保存为 `~/.cargo/bin/cargo.rustup.exe`

最新 release 查询被 GitHub 未认证限流拦截一次，未修改任何文件；随后按已核实
的 release `v0.103.0-2` 显式安装，安装器下载包的 SHA-256 校验通过。

## 2. 接入结果

```text
$ cargo -V
cargo 1.102.0 (b5c018a28 2026-12-01)
  (huacnlee/cargo 0.103.0-2, https://huacnlee.github.io/cargo/)
```

`cargo.rustup.exe` 保留为官方 `1.100.1` 回滚副本；rustup 自身代理
`rustup.exe` 未被覆盖。`rustup set auto-self-update disable` 已生效，
`~/.rustup/settings.toml` 中为 `auto_self_update = "disable"`。

为锁定工具版本，已设置用户环境变量：

```text
CARGO_FORK_AUTO_UPDATE=0
```

该变量对新开的终端/Agent 进程生效。`~/.cargo/config.toml` 保留原 USTC
镜像与 `[http] proxy=""`，并追加：

```toml
[build.gc]
enabled = true
frequency = "1 hour"
max-size = "auto"
shared-max-size = "50 GiB"
projects-max-size = "50 GiB"
max-unused = "1 day"
shared-max-unused = "7 days"
```

## 3. 验证结果

| 验证项 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 |
| `WOLF_DATA_ROOT=<不存在路径> cargo test --workspace` | 通过（数据用例按约定跳过） |
| `cargo build --release -p wolf-cli -p wolf-gdext` | 通过 |
| `target/release/wolf-cli.exe` | 存在，13,330,432 B |
| `target/release/wolf_gdext.dll` | 存在，4,107,264 B |
| `tools/package-godot.sh --dry-run` | 通过（补 `--godot` 本机路径） |
| `tools/package-android.sh --dry-run` | 通过（补 `--godot` / `--ndk` 本机路径） |
| `tools/build-android.sh --release` | 通过 |
| `tools/build-android.sh --dist` | 通过，最终 `libwolf_gdext.so` 2,272,104 B / `d20084af...` |

Clippy 首次运行触发 GC：

```text
Cleaned 13 stale build units, 11.7GiB freed (build.gc)
```

本机未安装 `cargo-ndk`，`build-android.sh` 走的是既有 NDK LLVM 直连分支；
该分支正是本机打包脚本实际使用路径。`--release` 与 `--dist` 两个 profile
均成功产出 `.so`，后者已恢复到 `godot/bin/android/arm64-v8a/`。

注意：fork 重建的本地 `.so` 与已发布 v0.1.3 APK 内由官方 Cargo 构建的
2,271,696 B 文件不是逐字节相同（2,272,104 B），但编译、链接、strip 与
产物落盘均通过；本轮没有重新发布 Android 包。

## 4. 磁盘与仓库状态

- C: 可用空间：155.58 GiB → 147.09 GiB，减少 8.49 GiB，主要是
  `~/.cargo/targets` 首次建立共享缓存。
- `~/.cargo/targets`：7.8 GiB（含 `shared-deps` 与
  `Imouto_Life_Monochrome-26bb33d3`）。
- 仓库 `target/`（E:）：418 MiB。
- `.github/workflows/*` 无改动；仓库内没有 `.cargo/config.toml`。
- `git status` 仅显示用户已有未跟踪报告，没有本轮本机配置进入仓库。

## 5. 回滚

若以后需要恢复官方 Cargo：

```powershell
& ([scriptblock]::Create((irm https://huacnlee.github.io/cargo/install.ps1))) -Uninstall
```

再用 `~/.cargo/config.toml.bak` 恢复原配置。当前未触发回滚，全部验证通过。
