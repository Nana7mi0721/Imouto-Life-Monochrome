# RNG 与随机事件保真度核查修复报告

基准报告：`docs/reviews/rng_and_random_events_fidelity_audit_report.md`

核查基线：`017a1cb6`

状态：已完成源码与文档整改；未发布、未打 `v*` tag、未创建 GitHub Release。

## 1. 核实结论

报告的核心判断成立：

- 零售 `Game.exe 0x4174a0` 是 Park–Miller MINSTD：
  `seed = seed * 16807 % 2_147_483_647`，并拒绝 `> 2_000_000_000` 的结果。
- `op121 bin == 6` 在 `0x455243` 处使用
  `min(a, b) + raw % (abs(a - b) + 1)`，即使 `a == b` 也先推进一次状态。
- `Game.dat` 末尾的 `static_randoms` 是编辑器用 MSVC CRT LCG 生成的元数据；
  两个前导字是生成器输出，不是运行时 seed。
- 零售存档在 `SavePart3` 第一个字保存 seed；本作按报告指定的产品目标保留
  S/L 重随，因此有意不读取该字段。
- 本作 350 个 CommonEvent 对 `Sys110`、`8_000_000+N` 魔数随机和浮点
  `op121 bin == 6` 均为 0 引用，本轮无需扩展 VM。

报告推荐的 `raw % (MODULUS - 1) + 1` 归一化写法与其黄金序列要求
`from_seed(1) -> 16807` 冲突：该公式会把 1 映射成 2。本轮采用
`raw % MODULUS`，仅把 0 映射为 1，既保留 MINSTD 域又满足黄金序列。

## 2. 整改内容

### 2.1 随机源

`crates/wolf-vm/src/rng.rs`：

- 内部状态由 `Vec<u8>` 表 + cursor 改为 `seed: u32`；
- `next_raw()` 实现 MINSTD 步进与 `2_000_000_000` 拒绝采样；
- `range()` 先推进一次，再交换反向边界并计算
  `low + raw % (span + 1)`；
- 保留既有公开入口（`from_game`、`from_game_with_live`、
  `from_game_with_cursor`、`set_cursor*`、`state`、`table_len`、`draws`），
  避免影响 CLI、存档与 GDExtension 调用方；
- `table_len()` 仅作为 `Game.dat` 元数据长度保留，不参与抽取。

确定性模式使用 `Game.dat` 的 `random_a` 作为稳定本地 seed；live 模式混入
纳秒与原子计数器熵。读档按 playtime 派生本地 seed；live 会话每次读档重新
混合新鲜熵。

### 2.2 回归测试

- `crates/wolf-vm/tests/rng_retail.rs`：黄金序列、拒绝采样、确定性分叉、
  大跨度端点覆盖、`0..=99` / `0..=10` / `1..=10` 卡方检验、反向/负数/
  极值边界、零宽推进与元数据语义。
- `crates/wolf-game/tests/m25_live_rng.rs`：环境开关、确定/live 播种、
  cursor 映射、真实 `SaveData01` 读档、`Game::new` / `set_live_rng` /
  `reset_to_title` 与 `live_jitter`。
- `crates/wolf-game/tests/m27_opening_choice_cancel.rs`：移除对旧 7-bit
  表序列的具体分支/金额钉死，保留开场选项数量、Esc 不消耗随机数与职业
  金额公式等不变量。

### 2.3 文档与注释

已同步更新：

- `docs/research/M7_PRNG.md`；
- `docs/research/README.md`；
- `docs/milestones/M25_LIVE_UX.md`；
- `docs/guide/数据定稿/01_变量总表.md`、`04`、`05`、`08`、`09`、`10`、`11`；
- `docs/guide/00_说明与口径.md`、`01_事件逻辑清晰度检查.md`；
- `docs/guide/妹生活超详细攻略_正文.md`；
- `game.rs`、`savegame.rs`、`gamedat.rs`、`GameView.gd` 与相关测试注释。

旧“7-bit 表 / cursor / 固定表抽值”描述已标记为历史或直接替换。

## 3. 验证

通过：

```text
cargo test -q -p wolf-vm
  lib 139 passed
  integration 5 / 3 / 12 passed

WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p wolf-game --test m25_live_rng
  11 passed

WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p wolf-game --test m27_opening_choice_cancel
  5 passed

WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p wolf-game --test m3_newgame_persistence
  2 passed

WOLF_DATA_ROOT="<nonexistent>" cargo test -q --workspace
  all targets passed (data-dependent cases skipped)

bash tools/smoke-godot.sh
  exit 0, 13 checks, pictures=4 sprites=4

cargo fmt --all -- --check
git diff --check
  passed
```

带本作数据运行 `wolf-game` 其余失败已用 detached worktree `017a1cb` 对照：
12 个失败在基线同一夹具状态下逐条复现，当前测试文本与基线一致。它们是既有
`work/Data/Save/SaveData01.sav` 状态漂移（当前约 21:00、周二、58,532 円、
同居 2 日）与旧 UI/时间期望值漂移，不是本轮 PRNG 改动引入。

`work/Data/Save` 为本地玩家数据，本轮未修改、未提交。

## 4. 未做

- 未接入本作未使用的 `Sys110`、`8_000_000+N` 魔数随机或浮点随机；
- 未改为零售“锁存档 seed”的 S/L 行为；
- 未创建/推送 tag、Release 或任何发布资产。
