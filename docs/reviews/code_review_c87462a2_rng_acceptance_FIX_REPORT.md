# `c87462a2` RNG 验收报告修复报告

基准报告：`code_review_c87462a2_rng_acceptance_report.md`（`docs/reviews/` 为本地工作区，未入库）

审查基线：`6774791`

状态：P0/P1/P2 已修复，CI Clippy 门槛已通过；未发布、未打 tag、未创建 Release。

## 1. 核实结果

报告的核心判断成立：

- `crates/wolf-format/src/bytes.rs` 的 `#[cfg(test)] mod tests` 位于生产辅助函数之前，
  `cargo clippy --workspace --all-targets -- -D warnings` 在 HEAD 上退出 `101`。
- 根 `Cargo.toml` 的 `[workspace.package] authors` 无成员 crate 继承，产生未使用字段警告。
- `WolfRng::from_game(...)` 会读取 `WOLF_LIVE_RNG`，但 4 个确定性测试中有 5 处直接调用它；
  在 `WOLF_LIVE_RNG=1` 环境下会失败。
- Clippy 还发现上一轮新增的
  `rng::tests::extreme_bounds_do_not_overflow` 含恒真比较：
  3 条 `manual_range_contains` / `absurd_extreme_comparisons` 诊断。

## 2. 整改内容

- 将 `bytes.rs` 的测试模块从生产辅助函数之前移动到文件末尾（`score_chars` 之后），
  不使用 `#[allow]` 掩盖。
- 删除根 `Cargo.toml` 中未使用的 `authors` 字段。
- 将 `rng.rs` 与 `rng_retail.rs` 中 5 处确定性测试调用改为
  `from_game_with_live(..., false)`；生产路径的 `from_game` 行为不变。
- 将 `extreme_bounds_do_not_overflow` 的恒真上下界断言改为 100 次调用计数断言，
  保留“全 i32 范围不 panic / 不溢出”的测试目的。

没有改变 RNG 生产算法、区间映射、播种策略或 Godot/CLI 行为。

## 3. 验证

通过：

```text
cargo fmt --all -- --check
git diff --check

cargo clippy --workspace --all-targets -- -D warnings
  exit 0

WOLF_LIVE_RNG=1 cargo test -q -p wolf-vm
  lib 139 passed; integration 5 / 3 / 12 passed

cargo test -q -p wolf-vm
  lib 139 passed; integration 5 / 3 / 12 passed

WOLF_DATA_ROOT="<nonexistent>" cargo test -q --workspace
  all targets passed (data-dependent cases skipped)
```

带本作数据的 `wolf-game` 全量仍有既有 `SaveData01` 夹具漂移；该 12 项失败已在
`017a1cb` detached worktree 逐条复现，本轮未改生产代码，不重复改写玩家存档。

## 4. 未做

- 未重打包 Windows/Android/iOS；
- 未创建/推送 `v*` tag、GitHub Release 或发布资产；
- 未提交 `work/Data/Save` 或用户未跟踪的报告文件。
