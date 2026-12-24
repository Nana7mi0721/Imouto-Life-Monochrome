# M10 — 0.1.5 性能与加固线

- **记录日期**：2026-12-23（收尾基线 `b0ee5bb`；2026-12-24 版本号与发版热修补齐）
- **基线提交**：`b0ee5bb`（Batch A 收尾）、`003fa45`（图集同步与空闲重传优化）、`c2e410b`（干净 0.1.5 包与计分 v2）、`5ed2203`（桌面缓存回退）、`85d07d6`（字体子集包记录）、`a952fab`（图集内存与 Android CJK 字体）、`50fa53b`（空闲降帧开关）、`efcea25`（iOS 注入干净 Data）、`5164993`（`WolfText` 按字体实例分键）、`3590f72`（iOS engine-only 审计）、`99b742a`（三端模板重建记录）、`f9fea8f`（Phase 1–3 性能改造）、`cdfe3ef`（tar 成员校验）、`80aaa46`（`PERF-06` 模板瘦身）、`ced588d`（Batch D：`PagedAtlas` / 缓存上限 / 性能埋点）、`27123ce`（Batch C）、`48b9f2c`（Batch B）、`e0b2891`（Batch A）
- **规格来源**：`docs/release/PACKAGING.md` §8.20、`docs/release/PACKAGE_TUI.md`、`docs/frontend/GODOT_DEBUGGING.md`
- **发布状态（已发布）**：`v0.1.5` 已正式发布至 GitHub Release
  <https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.5>（Release id `496328595`，
  非草稿、非预发布、`latest`）；注解标签 `v0.1.5` 指向 `9913657`（出包二进制源码为 `e59f152`，含移动端
  图集 24 页上限/独占页复用/尺寸缓存热修；`9913657` 相对 `e59f152` 仅改两份发版文档）。三端正式包为
  2026-12-24 23:43–23:52 基于 `e59f152` 重打版本（iOS 来自 Actions run #23 `51617419600`，`head_sha=e59f152`），
  Android `versionCode=105` / `0.1.5`（证书 `568b54bb…`），iOS `0.1.5` / build `105`。Release 上仅 4 个
  安装包加 `SHA256SUMS.txt`（精确字节数与 SHA-256 见 `CHANGELOG.md` `[0.1.5]` 发布段），5 项资产服务端
  `digest` 均已核对与本地一致，未上传任何 engine-only IPA。

## 1. 范围

0.1.5 不是功能版本，而是**性能 + 加固**版本：目标是降低图集/内存/打包体积峰值、
消除渲染与解码尖刺，并把发布前的安全、隐私与打包链路缺陷一次收口。玩法与存档语义
保持与 0.1.4 一致，**`docs/BASELINE.json` 未变**。

## 2. 安全与稳定性加固（Batch A/B/C）

三分片 **8 P1 + 25 P2** 全部合入并推送：

| 分片 | 提交 | 范围 |
|---|---|---|
| Batch A | `e0b2891` | `wolf-format` / `wolf-save` / `wolf-vm` / `wolf-audio` 解析加固、展开上限、媒体包原子写、音频边界 |
| Batch B | `48b9f2c` | `wolf-game` / `wolf-render` / `wolf-gdext` / `wolf-cli` / `wolf-launcher` 沙箱原子替换、缓存与句柄上限、目录包含性收紧 |
| Batch C | `27123ce` | Godot / tools / CI：Actions SHA 固定、剥离开发期 addon、RayBurst 下载与审计、模态处理加固 |

发包前 14 项整改（`b0ee5bb`）覆盖 UI 交互（图集失败不再提交 generation、异步
BGM/BGS 后台取消恢复实际曲目、前台低内存立即恢复渲染而后台仍只 trim、Android
`Lolita.ttf` 缺字时才懒挂系统 fallback、GPU `UPDATE_ONCE` 冻屏抓帧临时隐藏三层浮屏、
Backlog 只由主滚动触点驱动并在 100 ms 停顿后清惯性）、状态一致性（Rust 读档停旧
BGS、命令单路径消费、回标题补齐缓存/侧栏/CE258/自动存档/SE 清理）、iOS 大存档导出
复制移到后台队列并迁移 iOS 14+ 导出 API，以及打包审计强制 iOS Data 验证、delta 媒体
staging 校验后原子替换、下载重定向强制 HTTPS。

## 3. 性能与内存

- **图集分页与回收**：`PagedAtlas` 引入空闲页回收
  （`IDLE_RECLAIM_MIN_ACTIVE_PAGES = 12`、`IDLE_RECLAIM_AFTER_FRAMES = 900`）、
  空槽复用与 `scene_epoch` 场景代际回收；桌面 `set_max_pages(24)`。
- **图集固定纹理档**：普通页固定为 `1024×512` / `1024×1024` 两档 GPU 纹理，同档内容
  增长只走 `ImageTexture.update`，跨 512 行才重建一次；全部页面共享一个临时 `Image`。
- **稳态早退**：`_sync_atlas()` 以 total revision 做 `O(1)` 提前返回，稳态不再逐页查询
  页 revision（`003fa45`）。
- **缓存上限**：桌面资产缓存 `DESKTOP_ASSET_CACHE_BYTES = 64 MiB`（可用
  `WOLF_ASSET_CACHE_MB` 覆盖），音频缓存 `AUDIO_CACHE_LIMIT = 64` /
  `AUDIO_CACHE_MAX_BYTES = 24 MiB`（`godot/scripts/GameView.gd:623-624`）。
  曾把桌面缓存试降到 24 MiB，S3b 随即从 60.00 FPS 退化到 3.45–3.47 FPS
  （night UI 844–1015 ms），已回退 **64 MiB** 并加约束注释；24 MiB 那 3 轮无效数据
  已移入 `raw_data/retired_m5_s3b_cache24_regression/`。
- **空闲降帧**：`IDLE_THROTTLE_ENTER_FRAMES = 180`（3 s），桌面默认关闭、移动端默认
  开启，配置只写 `user://frontend.cfg`；`--idle-throttle` / `--no-idle-throttle` 与
  `WOLF_IDLE_THROTTLE` 覆盖，`QuickSettingsPanel` 扩为 5 行新增「静止降帧」。
- **性能埋点**：`--log-perf` 输出超过 16 ms 的 `perf-spike` 明细
  （`wolf_us` / `sync_copy_us` / `sync_upload_us` / `upload_rebuilds` / `page_resizes` /
  `draw_us`），夜间 UI 的 top-2 归因留给真实 GL 窗口探针，不在离线轮伪造数值。

## 4. 字体子集与 CJK 回退

`Lolita.ttf` 从 **11,949,844 B / 35,893 glyphs** 裁剪到 **772,332 B / 2,254 glyphs**
（2,248 字符，约 **-93.5%**），随发行包以 `Data/Lolita.ttf` 分发。原字体备份与字符集
留在 `work/out/font_subset_backup/`。Android 优先加载数据目录字体，两个字重共用同一
`FontFile`、粗体用零拷贝 `FontVariation`（`embolden = 0.22`）并保留系统 fallback；
子集缺字时才懒挂 regular/bold 系统字体并清空 `WolfText` 段落缓存。
门禁为 `godot/tests/text_probe.gd -- --mode=check` 输出 `bundled Lolita.ttf PASS`
与 Android CJK gate。

## 5. 打包与模板瘦身

`PERF-06` 让 `tools/build-godot-template.sh` 的 `aggressive_flags()` 切 `text_server_fb`
并裁剪 13 项 2D 零依赖模块，三端 `4.7.2-aggressive` 模板重编结果：

| 平台 | 模板 | 旧 | 新 | 变化 |
|---|---|---:|---:|---:|
| Windows | `godot_windows_template_release_x86_64.exe` | 52,120,576 B | 40,628,224 B | -22.1% |
| Android | `android_release.apk` | 21,775,866 B | 17,673,150 B | -18.8% |
| iOS | `ios.zip` | 245,850,610 B | 226,600,724 B | -7.8% |

0.1.5 Windows 干净重打（2026-12-21）：`ImoutoLife-0.1.5-windows-amd64.zip`
93,703,769 B / `5b3e1ffb…`，`ImoutoLife-0.1.5-windows-amd64-setup.exe`
88,206,363 B / `9636abd4…`；包内 `Imouto Life.exe` 41,098,648 B、
`bin/wolf_gdext.dll` 2,671,616 B、`Data/Lolita.ttf` 772,332 B，`Data/Save` 仅
`System.sav`。Android 子集候选包 91,713,408 B（`Lolita.ttf.blob = 772,332 B`）。
iOS engine-only IPA 20,873,770 B（run #19 `50591517847`），**仅作本地注入输入，
禁止上传任何发布资产**；对外只发 full IPA。详见
[`docs/release/PACKAGING.md`](../release/PACKAGING.md) §8.20。

## 6. 基准与计分

ImoutoBench 保持采集 `spec_version = 1.1`，新增独立 `scoring_version = 2.0`
（`[25, 400]` 对称边界与三种模式）。PC v2 实测：ILM S1 59.99 FPS / 1% Low 57.72，
S2 60.00 / 57.32，S3a 60.00 / 55.28，S3b 60.00 / 55.58，WOLF S1–S3b 约 62.3 FPS，
**综合分 98.10**（load 123.61 / smoothness 101.13 / efficiency 74.77）。
冻结 26 轮 PC 原始数据零修改复算为 **112.65**（load 115.25 / smoothness 125.17 /
efficiency 95.67）；v1.1 报告的 **97.23** 保留为历史口径。
S2 存在离散计数器/尾部尖刺告警并在报告中披露（单次 524.12 ms 尖刺保留）。
235 MB / 300 MB / 100+ 三个原定目标**均未达到**。

## 7. 验证

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`：零警告。
- 隔离数据根的 `cargo test -q --workspace`：全绿（`wolf-game --lib` 458、
  `wolf-gdext` 22/22、`wolf-format --lib` 89/89、`wolf-vm --lib` 155/155）。
- `bash tools/smoke-godot.sh`：**27 套**全绿 exit 0，`pictures=4 sprites=4`。
- `WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`：**PASS 64 / 1 SKIP**。
- `python tools/release_audit.py --repo-scan`：`leaks=0`。
- `python -m unittest discover -s tools -p "test_*.py"`：49/49；
  `tools/package` 套件：71/71。
- 打包产物：`release_audit --dist --platform windows` 输出 `RELEASE_AUDIT_OK files=23`；
  子集字体门禁输出 `CJK gate PASS` 与 `bundled Lolita.ttf PASS`。

## 8. 未完成 / needs-runtime

- **实机指标未验**：PC 侧 S3a/S3b 1% Low（≥57.5–58.5 FPS）、P99（≤17.2 ms）、
  夜间 UI ≤50 ms 仍需真实 GL 窗口 10 秒探针；固定纹理档使累计上传字节高于旧
  7.0 MiB，是否仍满足 S3b Peak `+5 MB` 门必须实机确认。
- **Android**：已安装手机仍是旧全量字体包；子集 APK 未安装复验，标题/恢复弹窗截图与
  TTI/PSS 需重新核对，旧包数字不能当最终值。
- **iOS**：仍为无签名 IPA，未做真机/模拟器启动与 180 帧验收。
- **未执行 ADB / PresentMon / 实机输入测试**；LWSMF 与 Steam 原版基准未执行。
- **发版动作未做**：0.1.5 **未创建 tag / Release、未上传资产**；发布须取得用户当轮
  明示授权，且 iOS 只发 full IPA。

## 9. 空间清理

删除项：可重建的 `target/`、`godot/.godot`、模板源码/构建缓存
（`work/out/godot-template/{src,pyenv,gradle-home,tmp}`）、`work/out` 下的
`portable` / `delta` / `nsis` / `package-logs` / `media-pack-tests` 暂存、临时
roundtrip 存档与 `tools/**/__pycache__`。

保留项：`work/Data`、`work/out/dist`（0.1.5 产物）、`work/out/godot-template/out`
（定制模板成品）、字体备份、零售存档模板与 Android 发布材料。
仓库由 **8.4 G → 1.7 G**（`work` 1.6 G / `work/Data` 184 M / `work/out` 1.4 G /
`target` 24 M）。
