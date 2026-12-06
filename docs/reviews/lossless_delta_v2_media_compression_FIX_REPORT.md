# 真无损媒体包深度压缩修复报告

**基线**：`67426597`（`feat(release): trim background caches and gate releases`）
**范围**：`WOLFDLT1` Mode 3、深度 ≤3 差分树、JPG 无损 WebP、三端统一
`standard-lossless` 入口与真实数据实测。
**结论**：全量 733 个媒体文件、671 张图像严格 `T=0`；最终 `media.pak`
`69,887,520 B`，比旧 `82,949,312 B` 少 `13,061,792 B`（`15.75%`）。

## 1. 实现变更

- `crates/wolf-game/src/assets.rs`
  - 新增 `DELTA_MODE_MASKED_PATCH = 3`：仅覆盖 `patch.a == 255` 的像素，
    `patch.a == 0` 保留底图；非 `0/255` alpha 直接判损坏。
  - `MAX_DELTA_DEPTH = 3`；递归中检测 `visited` 环，缓存中间还原帧，
    并在缓存命中后重新校验最终深度与逐层底图 provenance。
  - Mode 1/2 语义、外部 overlay/松散文件/字节补丁的安全拦截保持不变。
- `crates/wolf-game/src/bin/media-raw.rs`
  - 新增打包期工具：用运行时同款 `image::load_from_memory(...).to_rgba8()`
    批量输出 `WOLFRAW1 + width + height + RGBA8`。
  - 严格校验 manifest 路径、重复项、非 UTF-8 与符号链接逃逸。
- `tools/package/delta_media.py`
  - 完整 VP8L、JPG 元数据剥离、Mode 1/2/3 自动择优；同尺寸桶内最多
    12 个底图候选，实际编码最多 4 个。
  - 有界深度树自动拒绝环与 Depth 4；跨目录同尺寸复用。
  - 以 `media-raw` 输出为唯一像素基准，写完 staging 后递归还原全部图像，
    断言 `max_channel_diff == 0`。Mode 2 仅在透明画布逐字节还原原图时启用，
    避免丢失透明像素下的隐藏 RGB；Mode 3 仅用于不透明目标与底图。
  - 媒体集含 JPG 时强制要求 `--raw-decoder`，否则直接失败，避免退回
    Pillow IDCT 后产生“假 T=0”。
  - `--verify-only` 复用同一递归规则复核既有 staging。
  - `--dry-run` 只校验 manifest/源路径并打印计划，不再重复全量编码或依赖
    `media-raw`；真实打包仍强制 T=0。
- `tools/package/lossless_media.py`
  - JPG 纳入 `lossless=True, exact=True, method=6` 的 VP8L 候选，并在
    原字节、APP1/APP13/COM 剥离体、VP8L 三者中取最小；JPEG 编码字节不重编码。
- 三端入口统一为 `standard-lossless`；移除 `--delta` / `DELTA=0` 分支，
  保留 `--delta-src` 复用并重新执行严格校验。iOS 注入要求已有 `media.pak`，
  拒绝散落媒体目录。
- 新 staging 报告写入 `schema: "wolf-lossless-media-v2"`；
  `tools/package_tui.py` 只复用带该 schema 的报告对应目录，旧 `0.1.3`
  Mode 1 staging 不再被误用。

## 2. 体积对照

| 阶段 | 字节 | 相对原始媒体 |
| --- | ---: | ---: |
| 原始媒体（733 文件） | 113,002,637 | — |
| 旧 PNG-only lossless staging | 96,848,117 | -14.30% |
| JPG 全量 VP8L + 元数据剥离估算 | 81,856,822 | -27.56% |
| **新 staging（VP8L + Modes 1–3）** | **70,907,383** | **-37.25%** |
| 原始媒体直接打包（baseline pack） | 100,773,072 | -10.82% |
| 旧 `media.pak`（0.1.3） | 82,949,312 | -26.59% |
| **新 `media.pak`（zstd level 9）** | **69,887,520** | **-38.15%** |

- staging 比旧 lossless staging 少 `25,940,734 B`（`26.79%`）。
- 新 `media.pak` 比旧 `media.pak` 少 `13,061,792 B`（`15.75%`）。
- 新 `media.pak` 比“原始媒体直接打包”少 `30,885,552 B`（`30.65%`）。
- 671 张图像 staged 为 `12,289,513 B`；62 条音频仍为原始字节
  `58,617,870 B`。
- `media-pack` 的 auto 模式只在确实更小时写 zstd：新包 733 条中 123 条
  zstd，610 条原样存储；已压缩格式没有被负压缩惩罚。

## 3. 模式与深度

| 表示 | 数量 | 完整 VP8L 字节 | 实际 patch 字节 | 相对完整 VP8L 节省 |
| --- | ---: | ---: | ---: | ---: |
| 完整 VP8L | 261 | — | — | — |
| Mode 1 稠密矩形 | 287 | 6,066,248 | 3,912,191 | 2,154,057 |
| Mode 2 透明裁切 | 10 | 87,194 | 86,912 | 282 |
| Mode 3 稀疏掩码 | 113 | 10,431,980 | 1,634,292 | 8,797,688 |
| **合计差分** | **410** | **16,585,422** | **5,633,395** | **10,952,027** |

- 全部 671 张图像均命中完整 VP8L 或差分，无原字节直拷图像。
- 深度分布（含 62 条非图像）：`depth 0 = 323`、`depth 1 = 191`、
  `depth 2 = 141`、`depth 3 = 78`，最大深度 3。Mode 1 为
  `138/96/53`，Mode 2 为 `10`（仅 depth 1），Mode 3 为 `43/45/25`。
- 跨目录复用 2 条：`Picture/circle_w.png -> cg/bg_003_s01.png`、
  `cg/bg_005_01.jpg -> Picture/stats.png`，均为 Mode 1。
- 每组图像独立编码；Mode 3 贡献了差分收益的 `80.3%`。
- Mode 2 本身算一层差分。全量中 3 条 Mode 1
  （`Picture/item_icon00/02/03.png`）以 `Picture/item_icon01.png` 的
  Mode 2 为底图，按统一链深函数为 depth 2；这 4 张图的真实子集重跑
  验证 `max_depth=2` 且严格 T=0。

## 4. 严格 T=0 验证

- `delta_media.py` 写盘后全量递归还原：733 个文件 / 671 张图像，
  `max_channel_diff == 0`，无缺失、无多余项。
- Rust 真实包 sweep：
  `WOLF_DELTA_MEDIA_PAK=<new.pak> WOLF_BASELINE_MEDIA_PAK=<baseline.pak>`
  下 `media_delta` 用运行时 `Assets` 逐张还原，结果
  `images=671 patches=410 max_channel_diff=0`。
- 62 条 OGG/MP3/WAV 原字节直拷，未做任何音频重编码。
- JPG 的打包像素来自 Rust 解码器，而非 Pillow；全量 sweep 不再保留
  `max_channel_diff <= 2` 的 JPEG 特例。

## 5. 额外探索与舍弃

| 候选 | 实测结果 | 结论 |
| --- | --- | --- |
| zstd level 19 | `69,775,472 B`，仅省 `112,048 B`（`0.16%`） | 舍弃：低于 1 MiB 门槛，增加压缩耗时 |
| zstd level 22 | `69,775,376 B`，比 level 19 仅再省 `96 B` | 舍弃：收益可忽略 |
| 灰度 JPG 单通道预处理 | 抽样 5 张严格灰度 JPG，L 与 RGBA 的 VP8L 字节数完全相同 | 舍弃：Pillow WebP 编码器无额外收益 |
| `cwebp -z 9` | 本机无可用 `cwebp`，新增依赖违反仓库约束 | 舍弃：不引入外部依赖 |
| 透明像素 RGB 清零 | 会改变 `alpha == 0` 下的隐藏 RGB，违反严格 T=0 | 舍弃；Mode 2 仅在逐字节可还原时启用 |
| 全像素重复跨路径复用 | 仅 1 组 18×18 透明图，理论上限 100 B | 舍弃：远低于 1 MiB，且 Mode 3 不适用于透明目标 |

## 6. 验证与门禁

已完成：

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test -q -p wolf-game --test media_delta --test media_raw_cli --test public_release_lossless_media`
  （`11 + 6 + 4` passed）
- Python：`test_lossless_media.py`、`test_delta_media.py`、
  `test_android_icons.py`、`test_run_godot_headless.py`、
  `test_release_audit.py`，共 23 tests passed
- `git diff --check`、`bash -n`（三端打包脚本与 iOS 注入脚本）、Python
  `py_compile`
- `python tools/release_audit.py --repo-scan`：`REPO_AUDIT_OK leaks=0`
  （同时修正了 `tools/test_release_audit.py` 中假邮箱字面量导致的基线自检误报）
- `bash tools/smoke-godot.sh`：exit 0，
  `smoke: pictures=4 sprites=4`，全部 Godot 验证脚本通过。
- `bash tools/package-godot.sh --dry-run`：
  Windows 导出/NSIS/SHA 计划通过。
- `bash tools/package-android.sh --dry-run`：
  Android 模板、JDK、NDK、Gradle 与 APK 计划通过。
- `WOLF_DATA_ROOT=<abs>/work/Data ./target/debug/wolf-cli.exe verify`：
  `PASS — 64 check(s) matched baseline, 1 pending`。

`cargo test -q --workspace` 在真实 `work/Data` 下仍命中 HANDOFF 已记录的
既有夹具/旧 UI 期望失败：`m17_ui_regressions` 1 条、`m18_t18_regressions`
1 条、`m25_save_slot` 若干条；并行运行时另有 `wolf-audio` 共用
`work/out/audio_bug17_<pid>` 的 scratch 竞态。上述用例均不读取本轮媒体包，
单独重跑也稳定复现，属于既有数据夹具问题。完整 workspace 运行被这些既有
失败阻断；已执行到的其余用例（含 `386` 个 `wolf-game` 库用例）在串行模式下
通过。

临时 staging、4 个测试 pack、smoke/探针目录与 `target/release` 已清理；
保留 `work/out/dist` 与 `work/Data`。清理后 `du -sh .` 为 2.3 GB
（work 1.8 GB，其中 Data 183 MB；target 389 MB）。

`delta_media.py --dry-run` 只校验 manifest 与源路径并打印计划，不重新编码；
严格 T=0 由实跑、`--verify-only` 与上面的 Rust 671 图 sweep 保证。

## 7. 兼容与发布边界

- `WOLFDLT1` 头、Mode 1/2 编号与语义保持兼容；Mode 3 与深度 3 只扩展
  运行时能力，不改变旧包读取。
- `media.pak` v2 容器格式未变。
- 历史硬契约未触碰：`mouse_consumed_bits`、`CE279 v90`、Opcode 122
  `0xFF00`、CP932 veto `U+FF64`、`TextQuadKey`、`orientation=4` 与已验收
  UI 布局均未修改。
- 本报告对应的提交只完成代码交接；未创建 tag、未创建或编辑 GitHub
  Release、未上传发布资产。
