# docs/research — 调研与实证资料

这里放**一手/二手调研资料**，不是当前实现的事实源。

> **本目录已屏蔽（`.gitignore` 屏蔽 `/docs/research/`）**：除下面两份已入库的权威实证文档外，
> 本目录的新增调研材料只保留在本机，不随仓库分发。

## 已入库（现行权威）

- [M7_PRNG.md](M7_PRNG.md) — PRNG 实证：零售 `Game.exe 0x4174a0` 是 Park–Miller MINSTD（含 `> 2_000_000_000` 拒绝采样），`op121 bin=6` 用闭区间取模；`Game.dat` 的 static-random 块只是编辑器生成的 MSVC CRT 元数据，不参与运行时抽取。现行实现、播种策略与测试见文内。`crates/wolf-game/src/game.rs` 与 `crates/wolf-cli/src/main.rs` 的随机源注释以此为准。
- [media_delta_compression_standard_feasibility.md](media_delta_compression_standard_feasibility.md) — `WOLFDLT1` 标准包实测：严格无损档把 `media.pak` 从 100.77 MB 降到 82.95 MB（-17.69%，像素 0 差异）；含 JPEG Q90 档 79.11 MB（-21.50%，有非零误差）。运行时/打包/mod 风险与 opt-in 路径见文内。该路径后续已落地 runtime 与 `--delta`。

## 本地留存（不入库）

| 文件 | 主题 | 结论留档位置 |
|---|---|---|
| `gpt-reports/`（6 份深度调研报告 + `GPT_RESEARCH_GROUPS.md`） | 二手攻略与世代引擎考据，多为推测 | **采信/推翻清单见 [../HANDOFF_M0.md](../HANDOFF_M0.md) §7**；文件名的 `(1)`…`(5)` 只是下载批次序号 |
| `media_delta_compression_guide.md` | 用户提供的 `WOLFDLT1` 差分压缩输入方案 | 实测结论见上一节的可行性文档；接入记录见 [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
