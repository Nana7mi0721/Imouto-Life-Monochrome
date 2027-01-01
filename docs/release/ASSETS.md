# 发行资产清单与素材摆放目录

## M12-07 分发范围

2026-12-28 对照[原作说明记录](../HANDOFF_M0.md#L56)、[仓库声明](../../DISCLAIMER.md)、[发行输入清单](../../tools/package/release-data.manifest)和本机旧包逐项复核。**当前公开交付清单为空**。本表登记来源与缺口。未核实的文件不进入公开包，含这些文件的整包也暂缓。私有授权证明由维护者在受控资料库保管，仓库只登记脱敏索引。本轮没有取得可登记的授权证明。

| 类别 | 来源与核对依据 | 分发依据、随附声明与当前处置 |
|---|---|---|
| 数据库、事件、地图、初始系统档 | 本地零售数据与本地化文本，按发行输入清单筛选。初始档取零售副本 | 原作说明禁止二次发布及商业利用。未见另行授权及本地化许可，暂停公开交付。任何玩家进度、配置、导入记录和备份均排除 |
| 图像、音乐、音效等媒体 | 零售资源经本地工具整理到 `media.pak` | 同上。封包后仍包含原作内容。需按来源逐项留存授权范围、署名与随附声明 |
| `Lolita.ttf` 子集 | 本机原字体备份与字符集，旧包及当前输入 SHA-256 前缀均为 `0d9ff8880edfae40` | 字体 name 表未列许可。原作者、子集修改与再分发依据待核实，暂不公开 |
| `◆GenJyuuGothicX-P-Bold.ttf` | 零售数据附带，版本 1.001.20150116，摘要前缀 `7be46e2a309afdcf` | name 表列有 Adobe 版权和 Apache License 2.0。待核对该派生版本来源、完整许可证、修改说明和上游声明，暂不公开 |
| `07やさしさゴシックボールド.ttf` | 零售数据附带，当前输入清单未选入 | 未核实许可，继续排除 |
| `NotoSansCJKsc-Bold.otf` | iOS 本地可选输入，版本 2.004，摘要前缀 `b5f0d1a190a7f9b4` | name 表列有 SIL Open Font License 1.1。需核实文件来源并随件提供版权声明与完整许可，暂不公开。系统字体仅在设备上查找 |
| 桌面、Android 与 iOS 图标 | [桌面图标](../../crates/wolf-shell/assets/icons/)沿用原作图像裁切，见[历史记录](../HANDOFF_PROGRESS.md#L1877)。另核对 [Android 资源](../../platforms/android/app/src/main/res/)及 [iOS 图标](../../platforms/ios/Assets.xcassets/AppIcon.appiconset/) | 各尺寸及嵌入应用的版本均需确认原图来源、改编和分发范围。未取得可核验声明，暂不公开 |
| 引擎、宿主与第三方组件 | 工作区代码、[Cargo.lock](../../Cargo.lock)、Android Gradle 依赖、安装器及其插件。参考实现另有[上游许可](../vendor/uberwolf-ref/LICENSE) | 按目标、特性和实际静态链接或随包文件生成依赖清单，核对各版本的版权、许可全文及适用的 NOTICE。参考源码、构建工具和随包组件分别统计。未完成逐包核对前暂不公开 |

### 旧包抽样

以下是本机历史构建，不能替代候选包验收。按包 SHA-256 定位后读取 ZIP 条目及字体元数据。三包均含游戏数据、零售 `System.sav`（`aaf62fc5…`）和相同的 `media.pak`（`829416767c7771fb…`）。均未找到独立的许可证或第三方声明文件。

| 历史文件 | 包 SHA-256 前缀 | 字体 | 文本附件 |
|---|---|---|---|
| `ImoutoLife-0.2.0-dev-shell-windows-amd64.zip` | `324a6cd5faa23871` | Lolita、Gen Jyuu | 玩家指南、README |
| `ImoutoLife-0.1.5-shell-android-arm64.apk` | `d6d5509ca577a009` | Lolita | 暂存清单 |
| `ImoutoLife-0.1.5-shell-ios-arm64-full.ipa` | `230917bf1f68647d` | Lolita、Gen Jyuu、Noto Sans CJK SC | 未发现独立文本附件 |

完整哈希和条目摘要见本地 `work/out/m12-checks/inventory.json`。复核发现上表的 APK 是开发样本，`aapt2` 读到构建号 106 和调试标志，候选包校验会拒绝该文件。上表的 iOS 样本也与当前输入有差异，包括两份数据库和 Gen Jyuu 字体。

另查旧版交付目录 `work/out/release-upload-v0.1.5/`，记录见本地 `work/out/m12-checks/final/v015-inventory.json`。Windows ZIP（`32c993e29dba3d62`）和 iOS IPA（`e0e3f8d533219de0`）带有相同的初始系统档与媒体包，字体与上表对应平台一致。Android APK（`e03008bf0cda1559`）的版本为 0.1.5、构建号 105，作为升级起点。三个压缩包都未见独立许可证文件。旧 APK 未在 ZIP 层列出独立字体及媒体包，只能确认外层条目。旧 Windows 安装器（`8e7354a9ca10404b`）仅复核了文件摘要。

候选包需重新核对字体筛选规则、应用图标、安装器及依赖声明。macOS、Linux 和 SteamOS 尚无候选包实测结果。iOS 只允许在完整包通过核对并获发布批准后交付，禁止以内部壳包替代。

## 目的

重构版要还原原版的每一个画面，最费时的是「每个立绘/背景/表情分层画在哪个层槽、什么坐标、
缩放多少、混合/不透明度多少」。这些信息**本来就写在 WOLF 明文脚本里**（opcode 150 的
参数与字符串），不需要逆向 exe。`wolf-cli assets` 把它一次性导出成可检索的目录，供摆放、
对拍与自动化核对使用。

## 用法

```
wolf-cli assets [--root <DIR>] [--include-maps] [--coords] [--db-defaults]
                [--format tsv|json] [--filter <TEXT>] [--out <FILE>]
```

- 默认：按文件聚合，一行一个资产，按绘制点数量降序。
- `--coords`：逐绘制点输出（每个 op150 一行），精确定位用。
- `--include-maps`：同时扫描 `MapData/*.mps` 的事件页（默认只扫 `CommonEvent.dat`）。
- `--db-defaults`：切换成**数据库层**导出（不混资产行，保证 JSON 合法），见下节「DB 默认值导出」。
- `--format tsv|json`：输出编码，默认 tsv。
- `--filter <TEXT>`：只保留路径包含该子串的资产（大小写不敏感）。
- `--event <ID>`：只保留该事件 id 内的绘制点（按 CE 场景重建绘制顺序时用）。
- `--out <FILE>`：写入文件（否则打印到 stdout；摘要行始终打到 stderr）。

示例：

```
./target/debug/wolf-cli.exe assets --root "$PWD/work/Data" --include-maps --out work/out/assets.tsv
./target/debug/wolf-cli.exe assets --root "$PWD/work/Data" --coords --filter bg_001_01 --format json
./target/debug/wolf-cli.exe assets --root "$PWD/work/Data" --event 245 --coords
```

## 输出列

聚合（默认）：

| 列 | 含义 |
|---|---|
| asset | 图片路径（相对数据根的路径，如 `cg/bg_001_01.jpg`） |
| category | 顶层目录归桶：cg / Picture / SystemFile / other |
| draw_sites | 该图被绘制的总点数 |
| distinct_placements | 去重后的摆法数（action,anchor,layer,opacity,x,y,scale,blend） |
| scopes | 出现的事件集合，形如 `CE:245`、`SampleMapA:0` |
| first_placement | 首次出现的一处摆法，逗号分隔 |

逐点（`--coords`）：

| 列 | 含义 |
|---|---|
| asset / category | 同上 |
| scope / event / slot | 来源（CE 或地图名）、事件 id、命令槽序号 |
| action | Draw / Move / Erase / Hide / Set（head 低 4 位） |
| anchor | 锚点（topleft / centre / 0x2000..0x6000） |
| layer | 图片层槽号（`number`，arg1） |
| opacity / x / y / scale / blend | 长形式参数：不透明度(0..255)、坐标、缩放百分比、混合模式 |

## 字段解码依据

op150 参数布局：arg0 = head（`kind=(head>>4)&7`、`anchor=(head>>12)&7`、`action=head&0x0F`），
arg1 = 图片层槽号，长形式值为 `[flag, win_w, win_h, 1, opacity, x, y, scale%, blend, ...]`。
与 `crates/wolf-vm/src/exec.rs`（decode_picture）和 `crates/wolf-game/src/picture.rs` 的字段表一致。

## DB 默认值导出（`--db-defaults`）

`--db-defaults` 不去枚举绘制点，而是导出**引擎从数据里读取的数据库层**——即此前「边界」里
列为数据可得的三块内容。输出同样支持 `--format tsv|json` 与 `--out`，且与资产行**互斥**
（单独成一份 JSON，避免两种记录混进同一文件）。

JSON 结构：

| 键 | 含义 |
|---|---|
| `screen` | 画面尺寸 `{w,h}`，取自 Game.dat；缺省 1024×576 |
| `coordinate_scale` | 坐标步进 `{x,y}` = (`w/32`, `h/24`)（crates/wolf-game/src/db.rs） |
| `window_skin` | 默认窗口皮肤文件，当前为 `SystemFile/WindowBase.png` |
| `message_window` | 由 CE63 的布局规则从 scale 推导的消息窗矩形 `{x,y,w,h}`：`x=2*sx`、`w=sw-2*sx`、`h=7*sy`、`y=sh-h` |
| `tables` | 三套数据库的表清单：`container`(Sys/Data/CData)/`type`/`type_name`/`rows`/`fields` |
| `cells` | 每格取值：`container`/`type`/`row`/`row_name`/`col`/`field`/`value` |

- Sys 侧**全部**单元格都会导出；名称型表（`文字列変数名`/`システム変数名`/`通常変数名` 等
  `fields=0`）的标签存在行名里，此时输出一条 `field="name"`、`value=行名` 的单元格，
  于是「每个槽位叫什么」也能查。
- Data/CData 是可变游戏数据、体量大，**默认只导出表清单**；传 `--filter` 时才对命中的表展开单元格。
- `--filter` 按表名（编辑器标签）或类型索引的子串匹配。
- 当前快照：**98 张表 / 1381 个单元格**。Sys 6（システム変数名）直接给出消息窗/选择窗坐标、
  姿势游标、基础字号、消息速度等引擎变量的槽位名，可作为对齐原版的客观依据。

示例：

```
./target/debug/wolf-cli.exe assets --db-defaults --format json --out work/out/db.json
./target/debug/wolf-cli.exe assets --db-defaults --filter 6      # 只列类型 6 及其单元格
```

## 覆盖与边界

- 覆盖：`CommonEvent.dat` 350 公共事件里所有 op150 文件绘制；`--include-maps` 再并入 8 张地图事件。
- DB 默认值已由 `--db-defaults` 导出（见上节）；不再属于「不含」。
- 不含：地图 tile 层（占位示例 chip，见 HANDOFF 闪烁修复）、以及一切**引擎几何**
  （九宫格窗口布局、文本度量、choice 越界回退、1/10 UI 缩放、淡入/过渡、present/swapchain）。
  这些在代码里，不在数据里。
- kind 1/4 是字符串变量引用（目标文件运行时才知），无法静态定位，故跳过；kind 2 是文本绘制。
- 数值随 `work/Data` 版本变化，以下为当前数据的一次快照：CE 侧 561 资产 / 2162 绘制点；
  并入 8 张地图后 660 资产 / 2431 绘制点。

## 与实机截图对拍

`ptr_sc/` 是原版（zh-CN 2.03）实机截图。拿到某场景截图后，可用 `--filter` 查该场景用到的
背景/立绘，再用 `--coords` 核对层槽与坐标，作为渲染是否对齐的客观依据。

## 字体资产与子集

`wolf-cli assets` 导出的是**图像素材目录**；随包分发的**字体**走另一条链路，记录如下，
避免与 `Game.dat` 的 `font_main`（"Microsoft Yahei UI Bold"）与原版日文字体混淆。

| 字体 | 位置 | 大小 | 说明 |
|---|---|---:|---|
| `Lolita.ttf` | 数据根及旧包 `Data/Lolita.ttf` | 778,848 B | 当前子集含 2,277 个字形，最佳 cmap 覆盖 2,272 个码位 |
| `NotoSansCJKsc-Bold.otf` | iOS 本地注入输入 | 17,002,248 B | 可选中文字体（见 [iOS 构建说明](IOS_PRIVATE_BUILD.md)） |

- **早期子集记录**：原字体 11,949,844 B / 35,893 glyphs → 子集 **772,332 B / 2,254 glyphs**
  （2,248 个字符，约 **-93.5%**）。字符集按 `CommonEvent` / `MapData` 文本、`Game.dat`
  字符串、数据库默认值与第一方 GDScript/场景中的非 ASCII 字符扫描生成，保留 ASCII、
  `汉/妹`、`◆★♪`、箭头与中文标点；原字体备份与字符集分别留在
  `work/out/font_subset_backup/Lolita.full.ttf` 与 `work/out/font_subset_backup/charset.txt`。
- **当前实现**见 [Rust 字体加载器](../../crates/wolf-shell/src/font_loader.rs)。候选包按平台分别核对字体文件和哈希，移动端过滤规则见 [android_data.py](../../tools/package/android_data.py) 与 [ios_inject_data.py](../../tools/package/ios_inject_data.py)。
