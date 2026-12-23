# `fb7cab87` 验收报告整改记录（REV-01..REV-04）

- **输入**：`code_review_fb7cab87_acceptance_report.md`（`docs/reviews/` 为本地工作区，未入库）
- **基线**：`fb7cab87`（方案二显示文本清洗与三端接入）
- **结论**：1 项 P1 与 3 项 P2 已收口；未重建 0.1.3 候选包，未创建
  tag/Release

## 1. REV-01：奇数 `0xA1` 扫描的 GBK 标点边界错位

`crates/wolf-format/src/bytes.rs` 的 `strip_odd_a1_before_ascii()` 在
遇到 A1 标点（`。` = `A1 A3`、`…` = `A1 AD`）时，原实现只把首个
`0xA1` 写入输出，没有把紧随其后的合法 GBK trail 一并消费。下一轮扫描
会把该 trail 当作新首字节，导致后续所有汉字两两错位；如果错位后又出现
奇数 `0xA1` + 空格，修复会静默失效。

修复：奇数 A1 run 进入 `else` 分支且下一字节是合法 GBK trail 时，一并
输出该 trail 并推进游标；奇数 run >= 3 且下一字节为 ASCII 的既有
“去掉落单 A1”行为保持不变。

回归：

- `bytes::tests::strip_odd_a1_before_ascii_preserves_gbk_punctuation_boundaries`
  直接锁定 `。…哑铃 + 7×A1 + 空格` 的修复结果；
- `m3_string_decode::odd_a1_repair_keeps_leading_gbk_punctuation` 走完整
  `decode_wolf_str()`；修复前得到
  `"｡｣｡ｭﾑﾆﾁ蝪｡｡｡｡｡｡ 20000υ"`，修复后为
  `"。…哑铃\u{3000}\u{3000}\u{3000} 20000円"`；
- 带本作数据全量回归仍为 82,485 条字符串 `U+FFFD=0`，自动修复仍只命中
  已审计的 5 个 payload，`op250` 0 变化。

## 2. REV-02：打包脚本不再复用陈旧 `wolf-cli`

`tools/package-godot.sh`、`tools/package-android.sh`、`tools/package-ios.sh`
与 `tools/inject-ios-data.sh` 的 `ensure_clean_cli()` 统一为：

1. 显式 `WOLF_CLI_BIN`：校验可执行且 `clean-data --help` 返回 0；
2. 未显式指定且未传 `--skip-build`：总是执行
   `cargo build -q --release -p wolf-cli`，再定位
   `target/release/wolf-cli(.exe)`；
3. `--skip-build`：复用现有二进制，但同样执行 `clean-data --help`；
   缺失或旧版时明确提示去掉 `--skip-build` 或设置 `WOLF_CLI_BIN`。

`inject-ios-data.sh` 新增 wrapper 专用 `--skip-build`，不会透传给
`ios_inject_data.py`。真实 release 二进制已验证 `clean-data --help`，并在
已清洗 staging 上二次 `--dry-run` 得到 `already_clean=7`、修复数 0。

## 3. REV-03：`smoke-godot.sh` 脱敏与 Android 空重算

- `tools/smoke-godot.sh` 改为 `GODOT_BIN`、`PATH` 与仓库相邻目录探测，
  删除 `/e/Study/...` 本机路径；找不到 Godot 时打印可操作错误并退出 2。
- `tools/package-android.sh` 的 `refresh-manifest` 只在
  `CLEAN_TEXT=1` 时执行；`--no-clean-text` 保留 staging 阶段生成的
  manifest，不再对全包重复扫盘计算 SHA-256。

## 4. REV-04：`clean-data` 端到端测试

`crates/wolf-cli/src/clean_data.rs` 的测试模块新增 5 条数据门控用例：

- `clean_command_file_is_idempotent_and_counts_already_clean`
- `blob_suffix_reads_and_writes_physical_files`
- `rules_cannot_target_non_display_strings`（`op250` / `op103`）
- `command_rule_hash_mismatch_aborts_without_writing`
- `clean_database_is_idempotent_on_real_database_copy`

所有数据用例只把 `work/Data` 的 `CommonEvent.dat` / `DataBase.dat` 复制到
`target/test-scratch/clean_data_e2e/` 下的临时目录，`Drop` 自动清理；
数据缺失时打印 skipping 并返回，默认 workspace 测试保持 exit 0。

## 5. 验证

- `WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p wolf-format`：全绿，
  lib 47 passed；`m3_string_decode` 6 passed；`display_text_spans`
  3 passed。
- `cargo test -q -p wolf-cli --bin wolf-cli clean_data::tests`：9 passed；
  无数据根时 5 条数据用例 skipping，仍 9 passed。
- 已清洗 Windows staging 二次 dry-run：`already_clean=7`，mapped/auto/
  database repairs 均为 0。
- `bash tools/smoke-godot.sh` 全 13 项通过：`pictures=4 sprites=4`、
  `load_save pictures=55`、`save_unchanged=ok`；新的 `GODOT_BIN` /
  PATH / 仓库相邻目录探测实际找到本机 4.7.2。
- `cargo fmt --all -- --check`、`git diff --check`、四个打包脚本及
  `tools/smoke-godot.sh` 的 `bash -n` 全通过。

## 6. 未完成与边界

- 0.1.3 Windows/Android/iOS 最终候选包尚未用本轮修复重建；无
  `v0.1.3` tag/Release，GitHub latest 仍为 `v0.1.2`。
- 完整 workspace 仍受既有 `SaveData01` 夹具状态漂移影响，本轮未重跑
  全量，避免继续改写本机 `work/Data/Save`。
- Android 签名继续使用用户已确认的新 0.1.3 证书；不采纳验收报告中
  “找回 0.1.2 keystore”的建议。
