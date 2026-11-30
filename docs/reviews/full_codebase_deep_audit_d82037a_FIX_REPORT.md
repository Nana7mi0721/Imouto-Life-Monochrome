# `d82037a` 全仓深度审计整改交接

- 审计基线：`d82037ac1ba6d6ff225b6c681980c9ea08b400ea`
- 审计报告：[full_codebase_deep_audit_d82037a.md](full_codebase_deep_audit_d82037a.md)
- 整改范围：`AUD-01`..`AUD-10`；本轮只整改源码，未重打包任何平台包
- 结论：1 个 P0、4 个 P1 与 4 个 P2 已完成；`AUD-10` 的重复解码已优化，
  Windows/iOS/TUI 的 standard-delta 对齐按当前 Android 候选范围暂缓

## 逐项状态

| 编号 | 状态 | 落地内容 |
|---|---|---|
| AUD-01 | 完成 | `VariableType::parse` 对空 config 限制 65,536 行；非空 config 按每字段至少 4 字节校验；行向量预分配上限 4,096 |
| AUD-02 | 完成 | `APP_VERSION_FALLBACK="0.1.3"`；Godot smoke 校验 Cargo workspace 版本；TUI 版本解析失败直接报错 |
| AUD-03 | 完成（无格式变更） | `Assets` 记录 `AssetSource`；pack delta 的 base 被 overlay、散文件或 byte patch 覆盖时返回 `Delta` 错误 |
| AUD-04 | 完成 | GDExtension `load_save()` 改调 `resume_loaded_map_with_fallback()` |
| AUD-05 | 完成（含补充清理） | 删除 TUI 中两处本机私人 Godot 路径；另清除 `setpath.ps1`、Android JDK/NDK 探测、parity Godot 路径、Ghidra 脚本、`env.sh` 与 Ghidra README 的私人盘符，改用脚本根、环境变量和通用探测 |
| AUD-06 | 完成（按 F-05） | 注释改为“结构有效”；坏 checksum 仍允许导入并告警，不改变既有契约 |
| AUD-07 | 完成 | `delta_names` 与来源映射统一使用 ASCII 小写 key |
| AUD-08 | 完成 | `blit_rect` 增加跨行、行宽、目标长度与加法溢出检查 |
| AUD-09 | 完成 | `set_bgs_voice_volume()` + Engine 同曲早退更新当前 BGS 音量且不重启 |
| AUD-10 | 部分完成 | 删除 delta 分组阶段多余 `opened.load()`；三端 standard-delta profile 对齐暂缓 |

### AUD-05 补充清理

复扫在 TUI 之外发现以下残留，均已在同一轮清除：

- `tools/setpath.ps1` 改用 `$PSScriptRoot`，无法解析脚本目录时明确失败；
- `tools/package-android.sh` 删除固定 JDK 路径与私人盘符 glob，改为
  `JAVA_HOME` / `JAVA21_HOME`、标准 JDK 安装根目录和 `PATH` 探测；
- `tools/build-android.sh` 与 `tools/package-android.sh` 删除固定 NDK
  路径，保留 `ANDROID_NDK_HOME`、SDK、`LOCALAPPDATA` 与仓库内探测；
- `tools/parity-godot.sh` 删除固定 Godot 路径，改为 `GODOT_BIN` 或 `PATH`；
- `tools/re/ghidra/run_ghidra.sh` 与 `tools/env.sh` 改由
  `GHIDRA_HOME` / `GHIDRA_INSTALL_DIR`、`GHIDRA_JAVA_HOME` / `JAVA_HOME`
  提供工具链路径，缺失时明确报错；
- `tools/re/ghidra/README.md` 改为通用环境变量示例与仓库根目录命令。

## 关键设计

### 外部存档 OOM

`ensure_fits(count, item)` 在 `item == 0` 时恒通过，原来的
`numeric * 4` 正好落入该分支。修复同时覆盖两种情况：

- 空 config：没有字段可消费字节，直接限制行数；
- 纯字符串 config：每行至少包含每个字段的 4 字节长度前缀；
- 所有路径的 `Vec::with_capacity` 最多预分配 4,096 行，其余由实际输入
  字节继续约束。

新增两条不依赖真实数据的回归，分别覆盖空 config 与 `[2000]` 字符串
config 的 `u32::MAX` 行数。

### WOLFDLT1 底图来源

不改变 `WOLFDLT1` 二进制格式。`read_one` / `read_bytes` 现在返回私有
`AssetSource`：

- 命中 overlay、根目录散文件或发生 byte patch -> `External`；
- 直接来自只读 `media.pak` -> `MediaPack`。

来源映射按 normalize 后的小写路径保留到 LRU 淘汰之后，并在 `clear()`
清空。`media.pak` 内 delta 只接受 `media.pak` 内 base；散文件 delta 仍可
使用散文件 base，因此既有测试夹具不受影响。

本方案不引入 `base_crc32`，不能识别“同名但内容已替换的另一个
media.pak”；如需强绑定应新增 `WOLFDLT2`。

### GDExtension 读档

裸 `load_save` 与帧内 `220 SaveLoad` 现在都走：

```rust
game.resume_loaded_map_with_fallback()
```

快照无法匹配时回退 `SampleMapA` 并写入诊断，避免读档后只有画面、没有
活动地图事件。

### 音频与渲染防御

- 同路径 BGS 指令更新当前 voice 增益，不重置采样位置或 fade-in；
- `blit_rect` 使用 checked 运算并显式限制
  `x_offset + row_bytes <= dst_stride`。

## 验证记录

已执行：

```text
cargo fmt --all -- --check
cargo clippy -q --workspace --all-targets -- -D warnings
WOLF_DATA_ROOT="$PWD/work/__no_data__" cargo test -q --workspace
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
cargo test -q -p wolf-game --test media_delta
cargo test -q -p wolf-game --lib assets::tests
python tools/package_tui.py --profile android --dry-run --yes
GODOT_BIN=... bash tools/smoke-godot.sh
```

结果：

- workspace 无数据测试全绿；`media_delta` 8/8，assets lib 11/11；
- `wolf-cli verify`：PASS 64 / 1 pending；
- 重新生成基线 `media.pak` 后，733 张图 delta sweep 通过：
  PNG 逐字节一致；JPEG 已知 145,077 像素差、最大通道差 2；
- Android TUI dry-run 正确显示 `0.1.3` 与 delta 之外的现有打包计划；
- 完整 Godot headless smoke 通过，包含
  `app_version_fallback=0.1.3`、save transfer 与全部既有交互断言。
- 所有跟踪的 shell 脚本通过 `bash -n`；`python -m compileall -q tools`
  通过；`tools/setpath.ps1` 通过 PowerShell 语法解析；`tools/` 私有盘符
  扫描为 0；Android JDK 探测用临时 `ProgramW6432` 夹具验证通过。

## 发布状态

本轮整改未重新打包。现有 0.1.3 Android APK 构建于整改之前，不包含这些
修复；它仅是本地候选，尚未经用户实机验收。

此前误操作曾创建 `v0.1.3` tag 与 GitHub Release `463134201`，现已全部
撤下。撤下前 APK、`README_ANDROID.txt`、`SHA256SUMS.txt` 各有 1 次下载
（共 3 次），该影响无法回收。当前 GitHub latest 仍为 `v0.1.2`，仓库不存在
`v0.1.3` tag/Release。

未取得用户明确验收与发布授权前，不得重新创建 tag/Release 或上传资产。
若验收后需要发布，应从当前 master 重新构建并递增 `versionCode`，不得复用
或替换本次误发布的构建。
