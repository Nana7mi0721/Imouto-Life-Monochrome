# 方案二落地记录：构建期显示文本清洗 + 运行时解码兜底

- **依据**：`docs/reviews/plan2_text_cleanup_and_encoding_remediation_report.md`
- **范围**：显示指令 `101` / `102` / `122` / `150` 文本模式、`DataBase.dat`
  白名单单元格；不修改 `.project`、`op250` 标签、事件/地图结构元数据与 `work/Data`
- **结论**：运行时兜底、构建期清洗、三端打包接入均已实现并完成离线与 staging 验证；
  尚未重建 0.1.3 最终候选包，也未创建 tag/Release

## 1. 运行时解码兜底

`crates/wolf-format/src/bytes.rs` 新增 `repair_wolf_str()`：

- 仅在严格 GBK 解码失败时尝试；
- 仅接受“原 CP932 读法含 `U+FF61`”的候选；
- 两种高特异性修复：字符边界上的奇数 `0xA1` 剥离、末尾孤立 GBK lead 剥离；
- 修复文本必须严格 GBK、无非法控制字符，且得分高于 CP932 `+2`；
- 不改变 `U+FF65` 上界与合法日文标签的原有分支。

全语料结果（82,485 条字符串）：

- `U+FFFD == 0`；
- 修复命中仅 5 个唯一 payload：`CE247 pc373`、`CE250 pc287/pc439`、
  `CE257 pc58`、`CE259 pc2542`；
- `op250` 10,776 条命中 0；
- 8 张 `MapData/*.mps` 显示串命中 0；
- `CE141`、`CE163` 的合法日文错误提示未被误修。

## 2. 构建期 `clean-data`

新增：

- `crates/wolf-format/src/display_text.rs`：记录命令 `t_str` 的精确长度字偏移与
  整段长度；
- `crates/wolf-format/src/command.rs`：`Slot::read_with_spans()`；
- `crates/wolf-cli/src/clean_data.rs`：`wolf-cli clean-data`；
- `tools/package/text_cleanup_map.toml`：按位置 + SHA-256 锁定的显式规则。

行为：

- 自动修复显示层奇数 `0xA1` 与截断尾部 lead；
- 显式规则补全 `CE247/CE259`、修复 `CE301/CE303/CE280` 与
  `DataBase 25:1:9`；
- 改动一律写 UTF-8 `t_str`；
- 写回后重解析，核对事件/指令统计、非目标字符串和全部 `op250` 标签；
- 已清洗的 staging 可重复执行：规则若命中“原文哈希或 replacement 本身”则跳过并计入
  `already clean`；
- 支持 Android staging 的 `.blob` 后缀。

`M3_STRING_DECODE.md:170` 的“漏翻日文”示例经定位是 `op103` 作者注释，不是显示
指令；按报告的范围约定不纳入显示文本清洗，避免误改脚本注释。

## 3. 三端接入

- **Windows**：`tools/package-godot.sh` 在 plaintext Data staging 后、media 包装前执行
  `clean-data`；支持 `--no-clean-text`。
- **Android**：`tools/package-android.sh` 在 `.blob` staging 后执行
  `clean-data --blob-suffix .blob`，随后由新增的
  `android_data.py refresh-manifest` 重算 `total_bytes` 与 staging digest。
- **iOS**：`tools/package-ios.sh` 在注入前复制到临时 Data 并清洗；
  Windows 的 `tools/inject-ios-data.sh` 同样在临时副本上清洗，不污染源目录；
  两者支持 `--no-clean-text`。
- **TUI**：`tools/package_tui.py` 默认跟随清洗，新增 `--no-clean-text` 对照开关，
  并在预检输出清洗映射状态。

## 4. 验证记录

- `cargo test -q -p wolf-format`：通过；
- 带本作数据：`WOLF_DATA_ROOT=$PWD/work/Data cargo test -q -p wolf-format
  --test m3_string_decode --test display_text_spans`：通过；
- `cargo test -q -p wolf-cli --bin wolf-cli clean_data::tests`：4 条通过；
- Windows staging：16 个文件清洗后 `release_data.py verify` 精确匹配；
- Android staging：15 个 `.blob` payload 清洗后 manifest 与磁盘字节数一致，
  `op250=11,096` 未变；
- iOS 注入：engine-only IPA + 清洗后 Data 重建 full IPA，归档内目标字符串与
  `DataBase` 文本均正确，临时 staging 自动清理；
- `work/Data/BasicData` 与 `MapData` 清洗前后逐文件 SHA-256 完全一致；
- `cargo fmt --all -- --check`、`git diff --check`、Python `compileall`、
  `bash -n` 通过。
- 完整 `cargo test -q --workspace --no-fail-fast` 退出 101，24 个
  `wolf-game`/`wolf-save` target 因既有 `SaveData01` 夹具状态漂移失败
  （当前 21:00 / 55 pictures，非基线 19:30 / 50 pictures），与本轮未
  改动的文本清洗源码无关；该次运行后 `work/Data/Save` 时间戳变为
  23:50，目录被 gitignore，未纳入提交，后续需恢复/重建夹具。

## 5. 未完成事项

- 0.1.3 Windows/Android/iOS 最终候选包尚未用本轮清洗链路重建；
- iOS 仍无真机/模拟器启动验收；
- 未创建 `v0.1.3` tag 或 GitHub Release。
