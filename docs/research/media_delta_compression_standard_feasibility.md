# 标准包媒体差分压缩可行性实测（WOLFDLT1）

- **日期**：2026-11-29
- **输入报告**：`docs/research/media_delta_compression_guide.md`（本轮用户提供，尚未纳入 git）
- **范围**：只处理 manifest 剪枝后的**标准包原版媒体**；不改 `-slim` 的整图 WebP 媒体源
- **结论**：技术可行，但不能按原报告的“只改 `assets.rs`、标准包不变”直接落地。严格档可省 **17.82 MB / 17.69%** 的最终 `media.pak`；其中 PNG 逐字节一致，JPEG 仅因解码器 IDCT 差异产生最大 2 的通道舍入。接受 JPEG Q90 差分可省 **21.66 MB / 21.50%**，但有更明显的可测非零误差。

## 1. 当前基线

当前标准包的媒体入口是：

```text
tools/package/release-data.manifest
  -> tools/package/release_data.py stage（排除 7 个媒体前缀）
  -> target/release-dist/media-pack.exe（按前缀重新加入媒体）
  -> Data/media.pak（WOLFMPK2，逐条 zstd）
```

关键代码位置：

- `tools/package-godot.sh:253`：标准包 `PACK_SOURCE_ROOT="$DATA_ROOT"`；
- `tools/package-godot.sh:646-679`：从 `PACK_SOURCE_ROOT` 生成 `Data/media.pak`；
- `tools/package-android.sh:242,729-747`：Android 使用同一份媒体源，再复制为 APK 内的 `media.pak.blob.cfb`；
- `tools/package/release_data.py:29-96,279-368`：manifest 白名单、复制和最终文件集合校验；
- `crates/wolf-format/src/bin/media-pack.rs:49-93`：只按 manifest + include-prefix 选文件，不识别图片格式；
- `crates/wolf-format/src/media_pack.rs`：v2 索引只记录逻辑路径、offset、size、CRC、codec；媒体 body 原样存储或 zstd。

本轮实测基线（`media-pack --compression auto --zstd-level 9`）：

| 项目 | 数值 |
|---|---:|
| manifest 总数 | 748 files |
| 媒体条目 | 733 files / 113,002,637 B |
| 其中图片 | 671 files / 54,384,767 B |
| 其中 BGM/SE/WAV | 62 files / 58,617,870 B |
| 标准 `media.pak` | 100,773,072 B |
| 图像目录子集 pack（Picture/cg/CharaChip/BalloonBase，666 files） | 42,841,953 B |

音频占标准媒体源的 **51.9%**，已经是压缩格式，差分无法处理；因此总包收益上限远低于报告里“单张图 60%~85%”的数字。

## 2. 实测方法

使用 manifest 的 7 个媒体前缀选出 733 条，保持逻辑路径不变，生成两种候选树后交给现有 `media-pack`：

- 非图片原样复制；
- 未差分图片原样复制；
- 差分图片写成 `WOLFDLT1`；
- JPEG 源图先解码为 RGB 再比较；PNG 源图按 RGBA 比较；
- 分组键为 `(父目录, 文件名前缀族, 宽, 高, 是否有 alpha, 是否 JPEG)`；
- 每组按文件名排序，底图池只放“完整原图”，禁止 delta 作为底图；
- 矩形差分经过 4 px 外扩和 8 px 对齐；
- 仅当差分体相对原始文件足够小且至少省 2048 B 时采用。

本轮还比较了四个质量档：

1. **exact**：JPEG/PNG 都用无损 WebP；JPEG 差异阈值 0；关闭稀疏裁剪；
2. **lossless-8**：JPEG 用无损 WebP，但差异阈值 8；包含稀疏裁剪；
3. **png-only**：只对 PNG 做差分，JPEG 原样保留；
4. **lossy-q90**：JPEG 差分用 Q90 WebP；包含稀疏裁剪。

## 3. 最终 `media.pak` 结果

所有数值均为现有 packer 实际压缩后的文件大小，不是候选源树大小。

| 方案 | `media.pak` | 相对基线 | 节省 | 质量 |
|---|---:|---:|---:|---|
| 基线 | 100,773,072 B | — | — | 原版 |
| **exact（推荐严格档）** | **82,949,312 B** | **-17.69%** | **17,823,760 B** | PNG 逐字节一致；JPEG 最大通道差 2 |
| lossless-8 + sparse | 81,738,496 B | -18.89% | 19,034,576 B | JPEG 最大残差 5，非严格一致 |
| lossless-8，无 sparse | 82,680,528 B | -17.95% | 18,092,544 B | 同上 |
| lossy-q90 + sparse | 79,108,512 B | -21.50% | 21,664,560 B | JPEG 有极小非零误差；稀疏区隐藏 RGB 不保留 |
| png-only + sparse | 97,166,496 B | -3.58% | 3,606,576 B | PNG 无损 |
| png-only，无 sparse | 97,735,056 B | -3.01% | 3,038,016 B | PNG 无损 |

`release-dist` 的 `media-pack` 重打 exact 档得到相同的
82,949,312 B 与相同 SHA-256
`8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`，
因此上述大小不是 debug 二进制差异。

图像目录子集（不含音频）的对照：

| 方案 | 图像 pack | 相对基线 |
|---|---:|---:|
| 基线 | 42,841,953 B | — |
| exact | 25,018,193 B | -41.60% |
| lossy-q90 | 21,177,393 B | -50.57% |

结论：

- **只做 PNG 差分不值得**：最终总包只省 3 MB 左右，远低于接入运行时解码和新测试的成本。
- **严格无损全图差分有明确收益**：17.82 MB；PNG 完全一致，JPEG 最大通道差 2。代价是 342 个 patch、无损 WebP 编码较慢。
- **JPEG Q90 多省约 3.84 MB**，但标准包不再是逐字节原版；是否接受应作为独立质量决策。
- **稀疏裁剪对总包收益很小**：与关闭 sparse 的严格档相比，只多省约 0.57~0.94 MB，却会丢失透明像素下的隐藏 RGB，并增加 mode 2 语义。

## 4. 正确性实测

严格 exact 档共 342 个矩形差分：

- 146 个 JPEG 源、196 个 PNG 源；
- 打包器侧 342/342 个 patch 还原后与源图一致；
- 在真实 `WOLFDLT1` 实包上通过 Rust `Assets::load` 复核：196 个 PNG
  patch 逐字节一致；146 个 JPEG patch 因 Pillow 与 Rust `image` 的 IDCT
  实现不同，共 145,077 个像素位置不同，最大通道差 **2**（最差
  `cg/scene9_02.jpg`）。因此不能宣称 JPEG 路径在运行时逐字节一致；
- 所有 base 都是完整原图，未发现嵌套 `WOLFDLT1`。

lossy-q90 档：

- 247 个矩形差分（147 JPEG + 100 PNG）+ 164 个稀疏裁剪；
- 100 个 PNG 矩形差分逐字节一致；
- 稀疏裁剪的可见区域一致，但透明像素下的隐藏 RGB 被清零；
- JPEG 差分在 94,434,332 个可见像素中有 **6,595 个像素通道差 > 8**，最大差 19，最差 MSE 约 0.5；
- 因此 lossy-q90 适合“体积优先”，不适合承诺标准包原版像素不变。

## 5. 运行时接入边界

报告说“只改 `crates/wolf-game/src/assets.rs`”，实际影响范围更大：

- `Assets::load()` 目前直接 `image::load_from_memory`（`crates/wolf-game/src/assets.rs:590-637`）；需要先 sniff `WOLFDLT1`，再递归加载 base 并合成。
- `texture_size()` 目前走 `load()`（`assets.rs:669-690`）。不要按指南改成直接读 pack 头：
  - 每帧读 pack 会重复读取 + zstd 解压 + CRC；
  - 绕过 `load()` 会丢掉 LRU touch；
  - 坏 delta 不会进入现有 `missing` 集合，可能每帧重试。
  第一版保持 `texture_size()` 走 `load()`。
- `alpha_bounds_in()` 和 `Assets::crop()` 依赖完整 canvas；只要 delta 还原成完整 `ImageData`，语义不变。
- base 被 LRU 逐出不会破坏正确性，因为合成期间 `Arc<ImageData>` 持有 base；但 base + 最终图会同时占用峰值内存。当前上限是 256 MiB（`assets.rs:39`），需要补 eviction 测试。
- `read_raw()` 的公共契约会变化：图片名可能返回 `WOLFDLT1` 而不是 PNG/JPEG。当前图片路径都经过 `Assets::load`，但 mod/诊断调用方需要明确。
- `crates/wolf-game/tests/public_release_slim_media.rs:60-88` 直接对 pack body 调 `image::load_from_memory`；如果未来用标准 delta pack 跑该测试，会因 `WOLFDLT1` 失败。需要新增/改写为通过 `Assets` 加载的实包测试。
- `GameView.gd`/`wolf-gdext` 只消费 atlas 的 RGBA，不需要图片格式改动；这是报告判断正确的部分。

### 5.1 必须先解决 base 身份

`media.pak` 的 CRC 只校验 delta body，不校验 base 内容。当前读取优先级是：

```text
最新 mod overlay -> 旧 overlay -> 根目录 loose 文件 -> media.pak
```

如果 overlay 提供了一个同尺寸但不同像素的 base，运行时可能静默合成错误画面。指南的 `WOLFDLT1` 没有 base 哈希，因此不能宣称完全零冲突。建议二选一：

1. 第一版禁止 base 被 overlay/patch 覆盖；检测到就拒绝 delta 并给明确诊断；
2. 升级为带 `base_crc32` 或尺寸指纹的 `WOLFDLT2`，加载 base 后校验。

另外，`depth > 0` 的递归护栏不能只依赖 `load()` 的缓存，因为 base 可能已经以缓存 delta 的形式存在；需要额外维护 delta 名集合，或在递归入口先识别 magic。

## 6. 对原指南的修正

1. **RGBA `getbbox()` 陷阱**：Pillow 对 RGBA 的 `getbbox()` 会按 alpha 语义处理；指南示例里的
   `ImageChops.difference(img, base).getbbox()` 会把“RGB 不同但 alpha 相同”的 PNG 误判为完全相同。
   本轮修正为逐通道取最大差值后，才得到正确的 342/196 个 patch。生产实现必须逐通道比较。
2. **标准包不是不变**：指南第 3 行只适用于 `-slim`；若接入标准包，旧二进制不认识 `WOLFDLT1`，必须升级运行时。建议做 opt-in 的 `standard-delta` 包线，不静默改变现有 `standard` 语义。
3. **不是只改 `assets.rs`**：还要改打包 staging、实包测试、mod/base 策略、LRU 测试；如果改 `texture_size`，还会影响 HUD 几何。
4. **mode 2 不省最终 atlas 内存**：`Atlas` 仍按完整 `1024x576` 画布切图；稀疏裁剪只省磁盘和解码源，不省最终 `ImageData`/atlas。
5. **总收益被音频稀释**：标准媒体 113.0 MB 中 58.6 MB 是音频；图片全零也只能少约 48% 的媒体 payload。不要把单张图 60%~85% 当成整包收益。
6. **分组前缀族没有严格定义**：报告只写“前缀族”，实际会影响 base 池和节省量；生产工具需要固定、可复现的规则和报告。

## 7. 打包落地路径

推荐顺序：

1. **先做只读报告工具**：新增 `tools/package/delta_media.py --report-json`，只输出候选数、patch 数、源/差分字节和依赖检查；不接 `package-godot.sh`/`package-android.sh`。
2. **新增 opt-in `standard-delta`**：生成完整的 733 条媒体 staging 树；音频原样，未差分图片原样，差分图片写 `WOLFDLT1`；Windows/Android 共用同一份 staging，避免 Pillow/libwebp 版本差异导致三端 `media.pak` 哈希不一致。
3. **只改 `PACK_SOURCE_ROOT`**：`package-godot.sh` 在 `:585` 后、`:646` 前分支；`package-android.sh` 在 `:727` 后、`:729` 前分支。manifest、`release_data.py`、`media-pack`、Android `.blob.cfb`、iOS 注入都不改。
4. **运行时实现**：在 `Assets::load()` 识别 `WOLFDLT1`，严格限制 1 层 base、canvas/矩形/尺寸、payload 解码尺寸和内存上限；保留 `texture_size()` 的 `load()` 语义。
5. **补测试**：mode 1 逐像素、base 缺失/嵌套/overlay 覆盖、LRU 逐出、实包 sweep、标准-delta smoke。
6. **最后决定 lossy JPEG**：严格档先以 exact 为准；只有用户明确接受非零误差，才开放 Q90。

建议不把所有图片都塞进一个“万能差分表”。打包报告应至少输出：

- 每个 patch 的源/差分字节、base、矩形、面积比；
- full/patch 数量与依赖闭包检查；
- 最终 `media.pak` 大小和 SHA-256；
- 与基线相比的字节差、像素差/PSNR（PNG patch 应为 0；JPEG patch 需报告
  解码舍入后的差异像素与最大通道差）。

## 8. 风险排序

1. **P0 契约**：标准包不再是原版字节，旧 binary 不能读新包；必须新包线 + 版本升级。
2. **P0 mod/base**：base 被 overlay 替换时可能静默错图；需要 base 指纹或禁用覆盖。
3. **P1 校验假绿**：`release_data.py`、Android/iOS 校验、`package_tui` 都不解析 `media.pak` body；必须用 `Assets::load` 做实包 sweep。
4. **P1 内存**：base + 最终 canvas 同时驻留；256 MiB 下需测试切图和逐出抖动。
5. **P1 可重现**：Pillow/libwebp 版本会影响 WebP body；必须集中生成一次 staging。
6. **P2 构建时间**：无损 JPEG patch 编码明显慢于 Q90；本轮 342 个 exact patch 的生成是分钟级，需在 CI 预留时间。
7. **P2 分组质量**：前缀族/base 选择会影响收益；需要固定算法和报告，不能手工维护。

## 9. 结论

**可以实施，但应作为标准包的可选新包线，而不是直接替换现有标准包。**

如果目标是“剪枝后原版素材的 PNG 保持逐字节不变、JPEG 仅有不可见
解码舍入”，选 **exact**：

- 最终 `media.pak` 82,949,312 B；
- 省 17,823,760 B（17.69%）；
- PNG patch 逐字节一致；JPEG patch 最大通道差 2；
- 不启用稀疏裁剪，避免隐藏 RGB 和 atlas 语义问题。

如果目标是“尽量小”，lossy-q90 可再省约 3.84 MB，但必须接受 JPEG 差分的微小非零误差，并单独做视觉验收。

## 10. 生产接入结果（0.1.3）

exact 档已经接入生产链路：

- `crates/wolf-game/src/assets.rs` 的 `Assets::load()` 识别 `WOLFDLT1`，
  支持 mode 1 矩形覆写和 mode 2 稀疏画布；拒绝嵌套/自引用 delta，
  校验 base 路径、画布/矩形边界、payload 尺寸和像素上限，并复用现有
  256 MiB LRU。`texture_size()` 仍走 `load()`，不改变 HUD 几何契约。
- `tools/package/delta_media.py` 生成可复现的 exact staging；
  `tools/package-android.sh` 与 `tools/package-godot.sh` 均提供
  `--delta/--delta-src`，将其作为 `standard-delta` 包线；standard/slim
  入口仍保留。`tools/package_tui.py` 的 Windows/Android 标准 profile
  默认使用同一份 `media-src`，并自动选择 aggressive 定制模板。
- 实包 `media.pak`：82,949,312 B，SHA-256
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`；
  733 个媒体文件，342 个 patch（146 JPEG + 196 PNG）。
- Rust 实包 sweep：PNG patch 逐字节一致；JPEG patch 因 Pillow 与
  Rust `image` 的 IDCT 舍入不同，共有 145,077 个像素位置差异，
  最大通道差 2。该差异已在研究记录中如实标注，不宣称 JPEG 逐字节一致。
- Android 0.1.3 最终候选已从当前 master 以 `versionCode=5`、
  `versionName=0.1.3` 重打：APK 107,977,033 B / SHA-256
  `a2cda522...`，使用本轮 Godot 4.7.2 aggressive 模板与新 release
  证书；包含上述 delta `media.pak`，且 `libwolf_gdext.so`、v2/v3
  签名、zipalign 和 `verify-apk --require-so` 通过。早期
  `versionCode=4` 测试 APK 仅作历史记录，已作废。
- Windows 0.1.3 本地候选已使用同一份 delta staging 重打：Windows
  aggressive 模板、stdout 为 `custom_build`，`media.pak` 与 Android
  完全同哈希；headless 启动 180 帧返回 0。iOS 的完整 IPA 通过
  `tools/inject-ios-data.sh` 复用该 `media.pak`，因此三端不需要分别生成
  delta 源。

**签名决策（2026-11-30）**：0.1.2 的 release keystore
`work/out/android/private/imouto-life-release.keystore` 已不在工作区，
全盘/历史会话/回收站/归档检索均未找到副本。在“必须与 0.1.2 同签名”
的前提下，debug 或新 keystore 不能作为覆盖升级的 0.1.3 正式产物；用户随后
确认 0.1.3 改用新 release 证书。本地候选 APK 已用新 keystore 重打并通过
v2/v3 校验，但尚未经用户验收或发布；若验收后发布，0.1.2 及更早版本必须
先备份存档并卸载旧版再安装。证书与产物详见
`docs/release/PACKAGING.md` §8.12。
