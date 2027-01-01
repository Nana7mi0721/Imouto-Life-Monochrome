# Imouto! Life ～単色～ Rust 重写 — 新会话交接

本文件写给**下一个接手的会话**（agent 或人）。读完这一份就能继续，不需要翻聊天记录。
仓库：本仓库根目录（**撰写时仅有 docs/**，后续已完成 Rust workspace 与 Godot 前端）。
撰写时状态：2025-10-30；上一作（续作）仓库使用独立工作目录，HEAD `c6d8ea7`，`wolf-cli verify` = PASS 70 checks。

> **现行冷启动速览（基线 `a65a12a`，Workspace `0.2.0`，最新已发布 `v0.1.5`）**
> - **架构**：9-crate 纯 Rust `wolf-shell`（`wolf-format` / `wolf-save` / `wolf-vm` / `wolf-render` / `wolf-audio` / `wolf-game` / `wolf-cli` / `wolf-launcher` / `wolf-shell`），Godot 前端已归档至本地 `work/backup/godot-legacy-c98fc04/`。
> - **六端支持**：Windows x64、Android arm64-v8a、iOS arm64、HarmonyOS NEXT arm64、Linux x86_64（Actions→Docker）、macOS arm64（Actions→离线 `.app.zip`）；各端原生宿主与封装统一收归 `platforms/{android,harmony,ios,linux,macos}/`，统一产物输出至 `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`，统一发包控制台为 `tools/package/tui/`（`release-six`）。
> - **六条引擎红线**：① `wolf-render`/`wolf-save`/`wolf-audio` 保持 `#![forbid(unsafe_code)]`，`wolf-shell` 保持 `#![deny(unsafe_code)]`；② 不为 Sys 104/105 建相机/滚动模型；③ 桌面端依赖 `rfd`/`gilrs` 严限桌面 cfg（排除 Android/iOS/OHOS）；④ Android/OHOS/iOS 均锁双横屏；⑤ iOS Release 禁上传 engine-only IPA；⑥ 未获当轮授权禁创建 `v*` tag 或 Release。
> - **常用命令**：
>   - 离线测试：`WOLF_DATA_ROOT="$PWD/work/out/no-data-for-tests" WOLF_GAME_DIR="$PWD/work/out/no-such-game" cargo test -q --workspace`
>   - 六端矩阵：`python tools/package_tui.py --matrix --dry-run`
>   - 仓库扫描：`python tools/release_audit.py --repo-scan`
> - **历史档案**：下文 §3–§10 保留 M0 勘察与核心硬事实；原 L337–L1947 的 M0–M16 历史 §11.1–§11.3 已无损归档至 [archive/HANDOFF_M0_HISTORICAL_M0_M16.md](archive/HANDOFF_M0_HISTORICAL_M0_M16.md)。

---

## 0. 直接复制给新会话的提示词

```text
接手一个进行中的项目：用 Rust 数据级重写《妹！生活 ～単色～》（いぬすく 2019，WOLF RPG Editor 制作，手上是 zh-CN 汉化 2.03）。
仓库：本仓库根目录（撰写时只有 docs/，没有 .git、没有代码）。
姊妹项目（已完成的续作重写，代码在这里复用）：独立仓库目录，HEAD c6d8ea7，wolf-cli verify PASS 70/70。

第一步，按顺序读这些文件（都在 Imouto Life/docs/ 下）：
1. HANDOFF_M0.md ← 本文件，全部结论与陷阱都在里面
2. GPT_RESEARCH_GROUPS.md（附 B 有里程碑表与数据勘察结论）
3. docs/research/gpt-reports/ 下 deep-research-report*.md 共 6 份 + GPT_RESEARCH_GROUPS.md（GPT 调研报告，其中若干条已被数据实测推翻，HANDOFF_M0.md §7 有采信/推翻清单）。**注意：`docs/research/` 为本地工作区（`.gitignore` 屏蔽，未入库），新克隆的仓库里没有这批原始报告；§7 的采信/推翻清单是唯一入库口径。**

然后：
- 在 Imouto Life 建 git 仓库 + Cargo workspace（7 个 crate 从 imoto life 复制），按 HANDOFF_M0.md §5 的 M0 清单逐条做；
- 数据根用 work/Data（HANDOFF_M0.md §5 有复制命令；原始 Data.wolf 的解包方式已验证，§3.2）；
- 每完成一项就跑 `./target/debug/wolf-cli.exe verify` 和 `cargo test -q --workspace`，并以本作自己的 docs/BASELINE.json 为准。

硬性要求：
- 不要重做已完成的工作（数据勘察、格式解密、6 份调研报告都已完成）；
- 不要照抄上一作的 docs/BASELINE.json（那是第一部游戏的期望值）；
- 不要为 Sys 变量 104/105 建 player/camera/滚动模型（本作 5 张注册地图都是定屏，§3.7）；
- 不要用 PowerShell 抢前台/模拟按键截图；截图只能让用户按游戏内 PrintScreen；
- 环境初始化：先 `source tools/env.sh`（从上一作复制并改两处绝对路径，§8）；
- 每推进一步就更新 HANDOFF_M0.md 的「进度」段，方便下一次交接。
```

---

## 1. 一句话现状

**数据层已经全部勘完、引擎层几乎不用写新东西**：本作有 350 个公共事件（其中 212..303 是本作自有 92 个，0..211 是 WOLF 自带「基本システム Ver2.20」模板）、8 张地图（注册 5 张）、46+35 个 opcode **全部**已在续作的解释器里实现过；真正要做的是「把续作的 7 个 crate 搬过来 + 加一张 WOLF 2.00 世代常量表 + 修 CP932 的 .project 读取 + 补一个 DXArchive VER6 解包分支」，然后才是内容/演出（日常循环、妹妹状态、H 场景、相册）。

**本作没有战斗、没有公会/任务/探索。** 这是内容与演出项目，不是代码量项目。

---

## 2. 两个仓库

| 仓库 | 路径 | 状态 |
| --- | --- | --- |
| 本作（第二作，Imouto! Life ～単色～） | 本仓库根目录 | 撰写时只有 docs/（7 个 md + docs/vendor/uberwolf-ref/） |
| 姊妹作（续作 Living With Sister: Monochrome Fantasy，已完成到 M6） | 独立仓库目录 | HEAD `c6d8ea7`；`verify` PASS 70/70；507 个 #[test]；7 个 crate 共 47,417 行 |

上一作的未跟踪 scratch（**不要提交**）：`crates/wolf-format/examples/opscan.rs`、`crates/wolf-format/tests/_scratch_cdata.rs`、`crates/wolf-format/tests/_scratch_event.rs`。

本作安装目录：合法的本地零售安装根目录（12 个文件：Config.exe 299,008 B / **Data.wolf 176,347,260 B** / Game.exe 6,365,184 B / Game.ini 156 B / GuruguruSMF4.dll 147,456 B / manual01..06.jpg 1000x1415 / readme.txt 1,142 B）。

`readme.txt`（UTF-16LE）要点：(C) いぬすく《妹！生活 ～単色～》2019/8/11；inusuku@inusuku.dojin.com；<https://ci-en.jp/creator/64>；「本作品使用 SmokingWOLF 的 WOLF RPG Editor 制作」<http://www.silversecond.net/>；**需要鼠标**；Z/ENTER/左键=决定，X/BS/右键=取消；禁止二次发布与商业利用。
`Game.ini`：`Start=0 SoftModeFlag=0 WindowModeFlag=1 SEandBGM=3 FrameSkip=0 Proxy= ProxyPort= ScreenShotFlag=1 F12_Reset=1 Display_Number=0 Old_DirectX_Use=0`（`ScreenShotFlag=1` ⇒ 游戏内 PrintScreen 会往安装目录写 1024x576 原生帧，这是唯一允许的截图取证方式）。
`manual01..06.jpg` 是官方说明书（一手 UI 资料）；读具体术语前必须重开图看，不要凭记忆引用。

---

## 3. 已实测确认的硬事实

### 3.1 Data.wolf 已解开（头号成果，可复现）

* 文件 176,347,260 B，首 8 字节 `83 5D CC 7D 49 D4 DC F1` —— **不是明文 `DX`**，因为整包（含 64/48 字节头）被 key 循环 XOR。
* 本作是**老世代 DXArchive VER6** 归档（不是现代 VER8，也不是 WolfCrypt/WolfProt，不需要 Game.exe 里的任何材料；Game.exe 只被 UberWolfCli 用来定位游戏目录，内容无关，已用 1000 字节随机文件复验）。
* 固定 key（UberWolf `DEFAULT_CRYPT_MODES` 里 "Wolf RPG v2.20" 那条，12 字节）：`38 50 40 28 72 4f 21 70 3b 73 35 38`，经 `KeyCreate` 变换后得实际 XOR 流 **`c7 05 ca 7d 8d e3 de f1 d9 0c 85 f4`**（12 字节循环）。
* 解出的头（48 字节 `<HHIQQQQQ`）：`Head 0x5844 Version 6 HeadSize 145348 DataStart 48 NameStart 176201912 FileStart 56708 DirStart 144836 CodePage 932`。
* 结构：`DARC_HEAD_VER6` 48 B / `DARC_FILEHEAD_VER6` 64 B / `DARC_DIRECTORY_VER6` 32 B；**文件数据地址相对 DataStart，子目录地址相对 DirectoryTableStart，文件表与目录表相对 NameP**；文件名 = `NameP + NameAddress` 处 `u16 n` 然后 `+ n*4 + 4` 取到 NUL 的 CP932（名字表里同名并列 UPPERCASE 与原始大小写两份，n 就是跳过多少个 4 字节组）；数据 XOR 的 position 基准是 **DataSize**（不是数据偏移）。
* 解压分支（22 个条目用到）：`u32 destsize / u32 srcsize(=字段值-9) / u8 keycode`，之后 `keycode` 为转义、`code>keycode` 要 `-1`、`conbo=(code>>3)+(code&4? *sp<<5 : 0)+4`、`index` 1..3 字节可变宽 +1、复制走「倍增 memcpy」逻辑；权威实现 `docs/vendor/uberwolf-ref/DXLib/DXArchiveVer6.cpp:1343`。
* **验证：1,361 个条目 / 179,877,496 B，逐字节比对 100% 相同（verified 1361 / bad 0）**，其中 1,339 个未压缩、22 个压缩（全部是 `BasicData/*.dat|.project`、8 张 `.mps`、`BasicData/EncodedIconList.xxxxx` 和一个 2,355,728 B 的 TTF）。
* 复现脚本（在上一作仓库 `work/` 下，已 gitignore）：`_dw8.py`（全量校验，**已复制到本仓库 docs/vendor/uberwolf-ref/dw8_verify.py**）、`_dw2.py`（头+目录树）、`_dw5.py`/`_dw6.py`/`_dw7.py`（未压缩/压缩清单与解压）。
* 参考实现：`docs/vendor/uberwolf-ref/`（`DXLib/DXArchive.h, DXArchiveVer6.h, DXArchiveVer6.cpp, Huffman.h, Huffman.cpp` + `UberWolfLib/WolfDec.cpp, WolfDec.h` + LICENSE）。完整 UberWolf 源码在上一作 `work/uw/UberWolf-main/`（gitignore）。下载方式：`curl -sSL 'https://codeload.github.com/Sinflower/UberWolf/tar.gz/refs/heads/main' -o uw.tgz`（codeload 可用；api.github.com/contents 必须带 `?ref=main`）。

**⇒ 结论：Rust 侧自举解包是明确可移植的工作，不是研究课题。** 顺序：VER6 头 → 12 字节 KeyCreate/KeyConv → 目录表遍历 → VER6 的 Huffman/LZ。

### 3.2 已解包的数据树（直接开工用）

**已复制进本仓库：`work/Data`（1,361 文件 / 179,877,496 B = 171.5 MiB，已核对与解包树一致）**；原件在上一作仓库 `work/imouto/Data`，与 UberWolfCli 全新解包 `diff -rq` 完全一致。
资产分布：BGM 69.2 MB、cg 47.9 MB、BattleEffect 15.4 MB、根目录 13.3 MB（两份 TTF）、SE 10.6 MB、Picture 9.5 MB（330 个 `album_000..` 相册图）、BasicData 2.9 MB、MapChip 0.7 MB（102 个 pipo 系列）、SystemFile 0.6 MB（22）、MapData 0.6 MB、SystemGraphic 0.5 MB（21，含 `WindowBase.png`/`CursorBase.png`/`TitleGraphic.png`）、Fog_BackGround/BalloonBase_CafeLatte/CharaChip（11）/FIcon 各 ~0.1 MB；cg 393 文件（`bg_NNN_MM.jpg` / `bg_NNN_sNN.png`）。
字型：Data 根下有 `07やさしさゴシックボールド.ttf`（2,355,728 B）与 `◆GenJyuuGothicX-P-Bold.ttf`（11,575,152 B）；但 Game.dat 用的是系统字体 `Microsoft Yahei UI Bold`（`C:/Windows/Fonts/msyhbd.ttc` 16,883,552 B 存在）。

### 3.3 Game.dat（29,172 B，版本 2.00）

`version_header 0x00`；`u8_len 22`，`u8_settings [16,8,8,1,60,0,1,3,0,0,0,6,14,0,0,4,9,4,0,1,1,1]`；9 个字符串：`Imouto! Life ~Monochrome~ zh-CN Ver.` / `0000-0000` / 第 3 个是敏感字段（占位遮蔽，勿复述、勿猜测） / `Microsoft Yahei UI Bold` / 5 个空串 / `Ver2.03`；recorded_size 29,171 = filesize-1 ✓；`unknown_size 11`（续作为 0，**新字段，解析要容忍**）；`u16_len 19`，`u16_settings [38218,2,1,4,2,8,4,16,8,32,16,64,32,128,64,10000,1024,576,222]`（续作前 15 项相同，第 16 项 325、后段 `(1024,576,0,0,0,21569)`）；static-random 前导字 **22507 / 23301**（编辑器生成器输出，非运行时 seed）；static random 28,942 B，最大值 **251**（续作 28,936 / 127）；footer **0xC2**。分辨率同为 1024x576、tile 16、60 fps。

### 3.4 CommonEvent.dat（2,227,358 B，**格式与续作完全一致，只有版本/脚注不同**）

magic 7 B + `version_header 0x00` + 类型后缀 `FC\0` + `version 0x8F` + u32 事件数 **350** + 事件记录 + footer **0x8F**。
350 事件全部按续作的字段顺序（unknown4 → memo → SEP_1 0x8F → arg_names → arg pages → value pages → defaults → SEP_2 0x90 + colour + 100 self names → SEP_3 0x91 → SEP_4 0x92 + return_name + return_id）走完，零结构意外。
规模：**63,506 槽，空行 9,890，实体 53,616**；regular opcode 直方图（46 种，含 0）：
`0:9890, 99:62, 101:2113, 102:163, 103:7050, 105:4, 106:75, 107:1, 111:4271, 112:101, 121:8442, 122:448, 123:93, 124:197, 125:70, 126:6, 130:1, 140:168, 150:5433, 160:1, 170:194, 171:94, 172:445, 174:9, 175:1, 176:54, 179:687, 180:1426, 201:55, 210:2869, 211:4, 212:267, 213:612, 220:2, 221:8, 222:1, 250:2699, 270:5, 281:3, 290:249, 300:1158, 401:7562, 420:1012, 421:85, 498:881, 499:4535`。
**没有 opcode 104**（续作才有）。`raw_condition` 只有 32/34/35/18/99 五种 ⇒ `run_condition = raw & 0x0F` 得 0/2/3。
事件分区（`work/imouto/ce_titles.txt` 有全文）：
* **0..211 = WOLF「基本システム Ver2.20」模板**（前缀 ○ / ▲ / ◆ / X[共] / X[移] / X[戦]，208 号就叫「【基本ｼｽﾃﾑVer2.20説明書】」）——续作已实现过同类，可复用。
* **212..303 = 本作自有 92 个**（含槽数）：212 フキダシ会話文表示 169、213 アイコン表示長い 61、214 応援会話リコ 166、216 性興味監視 16、219 ■事後処理中断 784、220 ■事後処理 783、221 ぴぽや感情・状態ｱｲｺﾝ表示 61、222 画面拡大 22、223 ウィンドウ処理 666、224 フィールド上処理 262、225/226 深夜1吐息A/B 30、227 深夜1表示 392、228 深夜1衣服 842、229 深夜1アニメ 54、230 深夜1 157、231 文字エフェクトみぎ 959、232 文字エフェクトひだり 1285、233 文字エフェクトセリフ 385、234 文字エフェクト挿入 385、235 文字エフェクト例外 169、237 Hステータス 112、238 ステータス 78、239 アイテムリスト 55、240 立ち絵表示 257、241 ┗立ち絵瞬き 54、242 ステータス表示 44、243 時刻表示 68、244 行動力変動 28、245 夜コマンド 1016、246 ┣コミュニケーション 288、247 ┣ＴＶ視聴 1210、248 ┣ゲーム 450、**249 ┣お風呂 3912（全库最大）**、250 ┣ネットショップ 594、251 ┗就寝 1250、252..255 日中処理 学生/フリーター/社会人/ダメ人間 15/13/33/20、256 日中メニュー 977、257 帰宅メニュー 325、258 晩ごはん処理 1726、259 休日メニュー 2670、260 ┗休日ゲーム 441、261 ×◆座標変数初期化 52、262 ▲先頭空白削除 48、263 ▲文字列数値判定 57、**270 ┣[ﾒｯｾｰｼﾞ]表示処理 2744**、271 オートスキップ 157、273 お風呂タイマー2 668、274 お風呂タイマー1 1993、275 カットイン呼び出しお風呂 192、276 カットイン顔表示 107、**277 ┣警戒度メータ 237**、279 実行バー表記 96、280 カットイン呼び出し 27、281 カットインタイマー右 1119、282 カットインタイマー左 690、283 カットイン呼び出し夜 880、284 射精 358、285..288 文字エフェクト ローター/電マ/バイブ/アナルバイブ 82/46/58/46、290 コマンドカットイン 127、293 カットイン呼び出しトイレ 107、294 トイレタイマー1 666、295 トイレ処理 816、296 ■プレイ傾向 263、297 スタッフロール 36、298 素股処理 192、299 素股タイマー 378、300 カットイン呼び出し素股 73、301 アルバム表示 471、302 クレジット 249、303 アルバム画面呼び出し 905。
* **304..349 全是 1 槽空占位。**

### 3.5 数据库三件套 + .project 编码（**第 5 处世代差异**）

| 文件 | 大小 | version | footer | 类数 / 行数 |
| --- | --- | --- | --- | --- |
| DataBase.dat | 102,901 | 0xC1 | 0xC1 | 40 / 756 |
| CDataBase.dat | 84,203 | 0xC1 | 0xC1 | 30 / 649 |
| SysDatabase.dat | 11,614 | 0xC1 | 0xC1 | 28 / 1,074（**type 6 系統変数名只有 135 行**，续作 150） |
| SysDataBaseBasic.dat | 438 | 0xC0 | 0xC0 | 与续作**逐字节相同** |
| TileSetData.dat | 59,770 | **0xD1 (209)** | 0xCF | 续作是 0xD2，我们的 loader 两个都收 |
| MapTree.dat | 416 | 0x90 | 0xBC | 与续作同形（子节点顺序不同） |
| MapTreeOpenStatus.dat | 75 | — | 0x26 | 同形 |

`.project` 伴生文件：**本作是 CP932，续作是 UTF-8**。`SysDatabase.project` 21,025 B 首字节 `1C 00 00 00 0B 00 00 00 83 7D 83 62 83 76 90 DD 92 E8 00`（= cp932「マップ設定」）；续作同名文件 35,972 B 是 `E3 83 9E…`（UTF-8）。
上一作 `crates/wolf-format/src/database.rs:533-545 fn name_at` 只试 UTF-8，会在第一个名字上失败 ⇒ **整份名字表返回 0 条**。修法：UTF-8 失败后回退 CP932（`dxarchive/sjis.rs` / `cp932.rs` 已有解码器）。
`.project` 记录格式（两代都逐字节走到末尾，imoto SysDatabase 35,972/35,972、imouto 21,025/21,025）：`u32 type_count` → 每类：t_str 类名 / u32 字段数 + t_str×n / u32 行数 + t_str×n / t_str 描述 / u32 byte_len + byte_len 字节（字段类型码）/ 块1 u32 n + n×t_str（字段注释）/ 块2 u32 n + n×(u32 k + k×t_str)（字符串参数）/ 块3 u32 n + n×(u32 k + 4k 字节)（数值参数）/ 块4 u32 n + 4n 字节（默认值）。

### 3.6 地图：磁盘 8 张，**注册 5 张**

`SysDatabase` type 0（マップ設定，field positions `[2000,1000,1001,1002,1003,2001,2002,2003]`）注册：
row 0 `MapData/TitleMap.mps` 53x30（タイトル）、row 1 `MapData/SampleMapA.mps` 64x36（自宅1）、row 3 `MapData/Map003.mps` 70x170（ニューゲーム処理）、row 24 `MapData/Map024.mps` 53x30（ロード処理）、row 31 `MapData/Map031.mps` 53x30（セーブ）。
未注册的是引擎示例：Dungeon 40x30、Map002 100x30、SampleMapB 30x30。
所有 `.mps` 都是 `version 0x65` / footer 0x66 / `version_header 0x00` —— **续作的 mps loader 原样兼容**（`crates/wolf-format/src/mps.rs:76 VERSIONS [0x65,0x66]`）。
地图事件总计 **56 事件 / 102 页 / 12,266 槽 / 空行 2,188 / 实体 10,078 / 35 种 opcode**：
`{0:2188, 101:767, 102:31, 103:351, 111:1033, 112:4, 121:2522, 122:6, 123:61, 124:76, 125:3, 126:17, 130:8, 140:79, 150:622, 151:7, 161:1, 162:1, 172:56, 174:1, 179:2, 180:127, 201:73, 210:855, 212:18, 213:46, 221:2, 250:80, 270:3, 290:72, 401:1849, 420:222, 421:13, 498:2, 499:1068}`。
逐图：Dungeon 5/6/79、Map002 5/13/416、Map003 2/15/47、Map024 1/16/3、Map031 1/17/63、**SampleMapA 35/95/11,558**、SampleMapB 6/101/36、TitleMap 1/102/64。
SampleMapA 重点事件（M2 目标）：ev0 ニューゲーム処理 @(30,0) trigger1 367 槽；ev1 妹寝そべる 6 页；ev9 日中メニュー 2 页；ev15 コマンドリスト表示 9 页（槽 116/68/70/139/62/66/56/70/42）；ev16 コマンド選択判定 458；**ev17 コマンド実行 7 页（4980 槽为主）**；ev18 カーソル切り替え 1567；ev19 当たり判定描画 209；ev20 例外処理監視 101；ev23 深夜表情自動変更 654；ev26 アイテムクリック監視 352；ev30 スタッツ 323；ev31 パンツ詳細 302；ev35 アルバム起動判定 2 页。

### 3.7 全局变量表 = 状态模型的权威命名（SysDatabase type 14，302 行）

`14 妹位置、20 妹信頼度、21 妹性興味、22 妹感度、23 妹機嫌、24 妹快感、25 妹不愉快、26 媚薬効果、4 時、5 分、6 曜日、7 所持金、8 就寝時間、18/19 睡眠深さ/最大、32 日中メニュー、33..41 物品、42 スタミナ消費、50 ダンベル、51 トレーニングマシン、52 コンドーム、56 深夜終了、59 嫌悪感割合値、60 基礎行動力、61 ボーナス行動力、62 精力、63 嫌悪感最大値、64 嫌悪感、65 テンション、66 射精感、70 深夜パート、74/75 スタミナ量/MAX、77 安眠茶、78 アフターピル、97 休日メニュー、99 経過日数、100 深夜1、115 拡大率X、119 就寝兄、122 中出し、127 妊娠、129 妹欲求不満度、138 リビングに居る、143/144/145 電マ/バイブ/アナルバイブ、150 アナル開発度、`**154 警戒度**`、155 お風呂タイマー1、160 お風呂タイマー2、163 はじめから、170 トイレタイマー、175 立ち絵表示位置、176 スタッツ表示中、177 フリー乱数、178 素股タイマー、180 射精回数、187 イカせた回数、189 総射精量、199 クリア、200 妊娠エンド、201 100日到達、202 パンツコンプリート、203 エンディング、205 処女、209 安全日、210..229 パンツ1..20、230 祭り、231 旅行、232 クリスマス、234 正月、235 バレンタイン、237 アルバムアイコン表示、238 アルバム表示中、244/245/246 各开放、247 アルバム回想実行中、248 クレジット中、249/250 お花見、260 コマンド実行中、299 サークルロゴ`。
Sys 变量（type 6，135 行）中 row 104 = `Ｘスクロール値`、row 105 = `Ｙスクロール値`（与续作逐字相同），row 1/2 = メッセージウィンドウ X/Y、3/4 = 選択肢ウィンドウ X/Y、110 = 乱数シード、111 = [読]画面アクティブ状態、115 = [Read]Game.exe version(x100)、116/117/118 = Screen size X/Y + Tile size。
**⇒ M3 的结论可直接沿用：104/105 是引擎维护的相机滚动输出，没有脚本读写；本作 5 张注册地图都是定屏（无行走图事件页），不要建 player/camera 跟随模型。**
完整名字表已落盘：上一作 `work/out/imouto_var_names.txt`（10,189 B），含 SysDatabase type 4/5/6/14、type 0/7/8/13 的全部行名。

### 3.8 数据库类型清单（判断「模板残留」用）

`DataBase` 40 类（0 技能 37 字段/44 行、2 アイテム 21/25、3 武器 35/40、4 防具 40/40、6 戦闘コマンド 4/19、8 状態設定 46/24、9 敵個体 26/42、10 敵行動AI 48/40、11/12 属性/状態耐性 100、13 敵グループ 12/41、15 用語設定 32/1、17 システム設定 35/1、20 吹き出しアイコン 4/11、21 EXスキル 4/40、22 吹き出し会話 20/10、23 サポートキャラ 4/10、24 立ち絵設定用 5/10、25 ランダム肩書 20/21、26 メッセージウィンドウ種類 35/9、30 アニメ設定 1/100、31 統計テキスト 4/4）。
`CDataBase` 30 类（0 主人公ステータス 60/17、3 属性耐性 100/40、6 パーティー情報 7/1、7/8/9 所持個数 1/10、18 基本ｼｽﾃﾑ用変数 2/100、19 万能ｳｨﾝﾄﾞｳ一時DB 11/200、25/26/27 キーコンフィグ系）。
**战斗相关表（DataBase 9/10/11/12/13/21）与 `BattleEffect/` 15.4 MB 资产都是 WOLF 模板残留**，本作无战斗玩法（地图事件里也没有战斗事件）——M0 资产审计可标死资产。

---

## 4. 世代表：需要改的常量（**只此 4 处 + 1 处编码**）

上一作硬编码的是续作（2.10）的常量。**不要改成「两代都接受」的硬编码**：改用「按容器头 `version_header` / version 字节选一套常量表」的 `WolfGeneration`（2.00 → `version_header 0x00`；2.10 → `0x55`），保证两作的 verify 基线互不污染。

| 位置（上一作路径） | 现值（2.10） | 本作（2.00） | 说明 |
| --- | --- | --- | --- |
| `crates/wolf-format/src/gamedat.rs:41` | `FOOTER = 0xC3` | **0xC2** | 校验点在 `:93` |
| `crates/wolf-format/src/commonevent.rs:102` | `FOOTER = 0x90` | **0x8F** | `version 0x8F` **不校验**（`parse` 只读不判，见 `:123`），`version_header 0x00` 也不校验；只需放宽 footer |
| `crates/wolf-format/src/database.rs:40,42` | `VERSION = FOOTER = 0xC2` | **0xC1 / 0xC1** | 闸门在 `:65`，三个 .dat 一致 |
| `crates/wolf-format/src/tileset.rs:44-48` | `VERSION_210 0xD2 / VERSION_209 0xD1 / FOOTER 0xCF` | **0xD1 已在白名单** | 无需改 |
| `crates/wolf-format/src/mps.rs:76,95` | `VERSIONS [0x65,0x66] / FOOTER 0x66` | **0x65 已支持** | 无需改 |
| `crates/wolf-format/src/maptree.rs:63,65,145` | `0x90 / 0xBC / 0x26` | 完全相同 | 无需改 |
| `crates/wolf-format/src/database.rs:533-545` `fn name_at` | 只试 UTF-8 | **需 CP932 回退** | 否则 `.project` 名字表全丢 |
| `crates/wolf-format/src/dxarchive/mod.rs:29,32` | `HEADER_SIZE 64 / VERSION 8` | **VER6 分支**（48 B 头 / u64 地址 / 12 字节 key） | 新增，勿改现有 VER8 路径 |

`wolf-cli verify` 对 `work/imouto/Data` 的现状（放宽前）：15 项 FAIL = game.parse footer 0xC2、ce.parse footer 0x8F、database.parse ×3（`unsupported database version 0xC1`，`database.rs:65`）、maptree.children_of_0 顺序（3,24,31 vs 3,31,24，只是顺序）、mps 七项（全是按续作算的期望值：maps 8 vs 9、events 56 vs 73、pages 102 vs 134、slots 12,266 vs 37,610、blank 2,188 vs 7,052、real 10,078 vs 30,558、opcodes 34 vs 40、empty_maps 0 vs 2；`mps.parse 0 parse errors`）、tileset.version（210 vs 209）。`save.*`/`dxarchive.*` 全 ok（save 读的是续作存档）。

---

## 5. M0 开工清单（按顺序，每步可验证）

1. **建仓库**：在仓库根目录执行 `git init`；复制上一作的 `.gitignore`（含 `/target`、`/work/`、`*.exe`、`/tools/{bin,cmake,ffmpeg}/`）、`rust-toolchain.toml`（channel stable + rustfmt + clippy）、`tools/env.sh`、`tools/env.ps1`/`setpath.ps1`。
2. **搬 crate**：从姊妹仓库复制 `crates/` 到本仓库，并复制根 `Cargo.toml`（7 成员、resolver 2、`workspace.package` version 0.1.0 / edition 2021 / rust-version 1.87 / publish false、profile.dev opt-level 1 debug 1、dev.package."*" opt-level 2、release opt-level 3 + lto thin + codegen-units 1）。`cargo build -q` 必须绿。
3. **数据已就位**：`work/Data` 已含 1,361 文件 / 179,877,496 B（无需再复制；需要重建时从合法安装副本导入）。`work/` 要进 `.gitignore`。`wolf-cli` 的 `WOLF_DATA_ROOT` 默认指向 `./work/full`（`crates/wolf-cli/src/main.rs:580`，默认值在 `:517`），本作要改成 `./work/Data`。
4. **WolfGeneration**：按上表加两代常量表 + 用 `version_header`/`version` 选表；`gamedat`/`commonevent`/`database`/`tileset` 的解析都改成「读表拿常量」。
5. **.project CP932**：`name_at` 加 CP932 回退，然后确认 `SysDatabase.project` 能出 28 个类名、`DataBase.project` 40 个、`CDataBase.project` 30 个。
6. **本作基线**：写 `docs/BASELINE.json`（**不要照抄上一作**），先落这些键：`game_dat`（25 个游戏参数、static-random 前导字 22507/23301、分辨率 1024x576）、`common_events`（350 / 63,506 / 9,890 / 53,616 / 46 opcodes）、`map_events`（56 / 102 / 12,266 / 10,078 / 35 opcodes）、`precompile`、`tileset_data`（版本 209）、`file_versions`（各 .dat 的 version+footer）、`wolf_archives`（1,361 条目 / 179,877,496 B；若实现 VER6 解包，再加 `dxarchive_ver6` 键：key、1,339 未压缩 + 22 压缩、逐字节校验计数）。
7. **wolf-cli 子命令**：`verify / precompile / list / capture / play / run` 沿用；`capture` 的 `--map` / `--map-run` / `--boot` 要改成本作注册地图名（TitleMap / SampleMapA / Map003 / Map024 / Map031）。
8. **（可选但推荐先做）VER6 解包分支**：把 `work/_dw8.py` 的逻辑移植到 `crates/wolf-format/src/dxarchive/ver6.rs`，让 `wolf-cli verify --wolf` 直接读 `Data.wolf` 并与磁盘树逐字节比对 —— **验收标准就是 1,361/1,361 全等**，这是整条数据链的自证。
9. 跑 `cargo test -q --workspace` + `verify` 全绿后提交（`git -c user.name=... -c user.email=... commit -F work/_commit.txt`）。

---

## 6. 上一作代码地图（复用时的定位表）

| 关注点 | 位置 |
| --- | --- |
| wolf-cli 子命令分发 | `crates/wolf-cli/src/main.rs:311-412`；`play.rs` 为交互播放 |
| 数据根 `WOLF_DATA_ROOT` | `crates/wolf-cli/src/main.rs:580`（默认 `./work/full`，见 `:517`） |
| 游戏安装目录探测 | `crates/wolf-cli/src/main.rs:1874 fn game_dir` |
| Game.dat 解析 | `crates/wolf-format/src/gamedat.rs`（`FOOTER` `:41`，校验 `:93`） |
| CommonEvent 解析 | `crates/wolf-format/src/commonevent.rs`（字段序列 `parse_event`，footer `:102`） |
| 数据库 + .project | `crates/wolf-format/src/database.rs`（`ProjectNames::parse` `:415`，`name_at` `:533`，`project_type_at` `:554`） |
| mps / tileset / maptree | `crates/wolf-format/src/{mps,tileset,maptree}.rs` |
| DXArchive VER8 | `crates/wolf-format/src/dxarchive/{mod,key,huffman,lz,crc32,sjis,cp932}.rs`（VER6 新分支加在这里） |
| VM 解释器 | `crates/wolf-vm/src/{exec,program,magic,rng}.rs`；`exec.rs` 的 match 臂覆盖 0/99/101../121/150/210/250/270/290/300/401/420/498/499 等，**本作 46+35 种全部在内** |
| 渲染 | `crates/wolf-render/src/{lib,text,diff}.rs`（wgpu 30 + glyphon 0.12）与 `examples/imgdiff.rs` |
| 游戏层 | `crates/wolf-game/src/{game,map_runtime,picture,tilemap,choice,window,assets,db,key}.rs` |
| 像素对照工具 | `cargo run -p wolf-render --example imgdiff -- A.png B.png [--out diff.png]` |

---

## 7. 6 份 GPT 调研报告 vs 数据实测（采信 / 推翻）

报告在 `docs/research/gpt-reports/deep-research-report.md`..` (5).md`（7,485 / 10,513 / 7,360 / 6,822 / 9,865 / 10,418 B），前置问题组同目录 `GPT_RESEARCH_GROUPS.md`。**总体质量参差：多为二手攻略，凡与数据冲突一律以数据为准。**

> **存放位置**：`docs/research/` 已被 `.gitignore` 屏蔽，这 6 份原始报告只保留在本机，不随仓库分发；
> 下表的采信/推翻判定是入库后的唯一权威口径。

| 结论 | 判定 |
| --- | --- |
| 正式日文名 `妹！せいかつ ～モノクローム～`，作者 いぬすく，2019 年 8 月（readme 写 08-11，报告写 08-22） | 采信（日期取 readme） |
| 本作**无官方中/英文版、无 Steam 版**；我们这份 zh-CN 是民间汉化（改了标题串与字体为 Microsoft Yahei UI Bold） | 采信，且被 Game.dat 的两个字符串直接证实 |
| 四种身份基础值：学生 行動力 60 / 金钱 3000–6000 / 就寝 24:00；フリーター 40 / 8000–12000 / 23:00；社会人 30 / 30000–50000 / 23:00；ダメ人間 25 / 1000 / 24:00；行動力上限 99（ダンベル +5、筋トレ机 +15） | **高价值，待与事件 252..255、244、251 交叉核对后入基线** |
| 道具：お茶 +10、玉露 +20、紅茶 +5 且就寝 +1h、コーヒー 就寝 +2h（至凌晨 2 点）、精力剤 精力上限 +1（上限 9）+2 精力 +20 行動力、媚薬 感度最大 + 快感 50%、安眠茶 浅眠→熟睡、アフターピル 3 天内清怀孕 | 待核对（事件 250 ネットショップ / 33..41 物品变量） |
| 妹妹四项 = 信頼（数）/ 興味（数）/ 感度（%）/ キゲン（五档：爆発寸前 / 不機嫌 / 普通 / 上機嫌 / 兄Love），興味 每日自动下降 | 采信（对应全局 20/21/22/23） |
| 阈值：信頼≥150 且上機嫌 ⇒ 共浴；≥200 ⇒ 新选项；≥250 ⇒ 帮洗身；興味≥150 ⇒「我也想做」；≥200 ⇒ 口交取代手交；信頼≥300 ⇒ 额外 H/CG；同居 100 天 ⇒ HappyEnd；所持金≥100000 且「産めばいい」⇒ TrueEnd；共 3 个结局 | 待核对（全局 199/200/201/202/203/127/209） |
| **报告称「警戒度」在任何资料里都没出现** | **推翻**：全局变量 **154 = 警戒度**，事件 **277 ┣警戒度メータ** 236 槽在实现它 |
| 报告 3（UI/操作）：方向键移动、Z/Enter 确认、长按加速、F12 退出；Config.exe 选项名与默认值「未找到」 | 低价值，只能靠说明书（manual01..06）与实机截图补 |
| 报告 1（引擎世代）：2.00≈2011-07-19、2.02a 2012-06-10、2.10 2013-08-09、2.20 2017-03-22（内部又写 2016-11-22，自相矛盾）、3.00 2022-11-22；「Ver2.10 起改了数据加密方式」 | 部分采信；**本作实测是 DXArchive VER6 + WOLF v2.20 固定 key，与「2.10 改加密」的说法不矛盾但也不能据此推世代，一律以容器头字节为准** |
| 报告 0 称未公开 CG/结局/BGM 数量 | 采信；但数据里可直接数：cg 393 文件、Picture 相册 330 张、BGM 目录 69.2 MB |

**报告没覆盖、但数据已给的**：注册地图只有 5 张；事件分区（0..211 模板 / 212..303 自有）；opcode 全覆盖；Data.wolf 已解；`.project` 是 CP932；SysDatabase type6 只有 135 行。

---

## 8. 环境与协作陷阱（血泪，别重踩）

1. **每条 bash 命令开头**：`cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1`（env.sh 提供工具 PATH + rustup 镜像 + `CARGO_NET_GIT_FETCH_WITH_CLI`）。
2. 用户级 `$HOME/.cargo/config.toml` 必须保留 `[http] proxy = ''`：注册表代理（127.0.0.1:7890）会被 cargo/libcurl 采用而 curl 不采用，症状是「curl 能连镜像、cargo 不能」。
3. **sccache 会破坏 MSVC 链接**（LNK1104 lnk{GUID}.tmp）——不要开。
4. **GitHub 直连下载只有 ~2 KB/s**：源码包走 `codeload.github.com`（已验证可用），普通文件用 `ghfast.top` 前缀；`api.github.com` 可读元数据，但读文件内容要带 `?ref=main` 并检查 `.message`（限流）。`cargo-binstall` 不可用（os error 5），用 `cargo install --locked`。
5. **不要用 PowerShell 抢前台/模拟按键截图**（用户明令：会造成他无法操作电脑）。截图只能由用户按游戏内 PrintScreen（`ScreenShotFlag=1`），产物落在安装目录，1024x576 原生。
6. **Python 补丁脚本必须写 `newline=''` 且「写 .new 再 `os.replace`」**：曾因 `io.open(newline='\\n')`（C 层先截断文件再报非法 newline）把 `game.rs` 截成 0 字节。引用锚点要先 `assert` 存在。
7. **临时输出放 `work/out/`**：`/tmp` 在 Windows 上映射到系统临时目录，bash 派生的子进程写它会 `PermissionDenied (os error 5)`；测试临时目录用 `target/test-scratch` + `env!(CARGO_MANIFEST_DIR)`。
8. 交互式截图/报告都落到 `work/out/`；`work/` 与 `/tools/{bin,cmake,ffmpeg}/` 已 gitignore。
9. 团队规模上限 8 人（lead + 7）；共享任务板用 `team_task_*`；写作用域按文件/目录切分。
10. 提交身份使用仓库本地已配置的维护者身份；不要把个人邮箱写进脚本、文档或示例命令。`git add` 的 CRLF 警告无害。
11. **`wolf-render` 单测在 Windows 独显 + 虚拟显示器环境下必须单线程跑**：使用 `cargo test -p wolf-render --lib -- --test-threads=1`，避免多线程并发创建 `wgpu::Instance`/`Device` 触发驱动/后端锁争用导致用例偶发挂起（纯逻辑测试同样会被卡在 GPU 初始化后的调度拖累）。

---

## 9. 不要做的事

* 不要为 Sys 104/105 建玩家坐标/相机跟随/滚动模型（§3.7）。
* 不要把 opcode 104（本作没有）或战斗模板当成待实现功能。
* 不要照抄上一作的 `docs/BASELINE.json`（期望值属于第一部游戏）。
* 不要把 `.wolf` 解密当成「未解难题」——已解开（§3.1），也不要引入 WolfCrypt/WolfProt 的复杂路径（那是 2.225+ 世代）。
* 不要在没读说明书/实机截图的情况下凭 GPT 报告写 UI 数值。
* 不要提交 `work/`（175 MB 数据 + 探针脚本）、`tools/bin|cmake|ffmpeg`、`*.exe`。

---

## 10. 恢复后的第一条命令

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh 2>/dev/null || echo 'run M0 step 1 first (copy tools/env.sh)'
git status --short 2>/dev/null | head
cat docs/HANDOFF_M0.md | head -60
```

若 M0 已开工，接着跑：

```bash
cargo build -q --workspace && cargo test -q --workspace 2>&1 | tail -20
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify | tail -20
```

---

## 11. 进度

> 完整的按时间顺序进度日志（M0–M7 与 C 任务，每一步的改动、验证数字与坑）已拆到
> **[HANDOFF_PROGRESS.md](HANDOFF_PROGRESS.md)**。本节只保留**当前状态摘要**；
> 新会话判断“现在是什么状态”以本节 + 各专题文档为准，查历史细节再翻日志。

### 11.1 当前状态（2027-01-01，基线 `a65a12a`）

> **Workspace `0.2.0` · 最新已发布 `v0.1.5` · CI `7/7` 全绿（`caf1ae2` run `53141465282`） · 未创建 `v0.2.0` tag / Release**
> M0–M16 历史 §11.1 台账（原 L337–L1929，逐字零删减）已归档至 [archive/HANDOFF_M0_HISTORICAL_M0_M16.md](archive/HANDOFF_M0_HISTORICAL_M0_M16.md)。

| 平台 | 现行产物 / 通道 | 状态 | 说明 |
| --- | --- | --- | --- |
| Windows x64 | `dist/0.2.0/windows/ImoutoLife-0.2.0-shell-windows-amd64.zip` + NSIS | 本地候选已构建 | `2d68ffe`，`verify-only` 与离屏 5/5 场景 PASS |
| Android arm64-v8a | `dist/0.2.0/android/` 正式签名 Release APK | 本地候选已构建 | `2d68ffe`，16 KB zipalign/ELF 对齐通过 |
| iOS arm64 | `dist/0.2.0/ios/` full IPA | 本地候选已构建 | `2d68ffe`，Actions `52941180782` 注入 Data/字体 |
| HarmonyOS NEXT arm64 | `dist/0.2.0/ohos/ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap` | `release-dist` 未签名 HAP 已归档 | `WO-M19` 闭环，79.25 MiB，`release_audit` 通过 |
| Linux x86_64 | `dist/0.2.0/linux/` AppImage + `.tar.gz` | Actions→Docker 实包已验证 | run `53136553847`，`glibc 2.35`，零 GTK |
| macOS arm64 | `dist/0.2.0/macos/` 未签名 `.app.zip` | Actions→离线组装已验证 | run `53139558365`，未公证/非 `.dmg` |

* **2027-01-01 M21 仓库目录收拢（`platforms/`）、统一产物树（`dist/`）与验收加固（`WO-M21`）**　将根目录原 5 个平台宿主/封装目录经 `git mv` 统一迁移至 `platforms/{android,harmony,ios,linux,macos}/`（新增总览 [platforms/README.md](../platforms/README.md)），同步修正深度敏感路径（`build_unsigned_hap.py` / `probe.py` / `project.yml`）与 `.gitignore`；将六端/CLI/清单发布产物树统一迁至顶层 gitignored `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`（取消 Linux/macOS `<sha>` 目录层级，元数据 JSON 保留 `git_sha` 并通过 `--matrix` 跨提交告警验证），本地既有六端 0.2.0 产物与清单已归位至 `dist/0.2.0/`。合并收口 `c3917f71` 验收加固 12 项（`N-01`/`N-12` `Dockerfile` 锁定 `debian:bookworm-slim@sha256`、`appimagetool 1.9.1`、`type2-runtime 20251108` 与强制 SHA-256 及合层；`N-02`/`N-05` `ohos/lifecycle.rs` 根标题无浮层返回放行与 VSync 失败档位去重；`N-03` `verify_ohos_hap` 对齐零售 `System.sav` 哈希与 `mainElement`/禁竖屏校验；`N-04`/`N-11` workflow 表达式迁 `env:` 与三处版本正则统一；`N-06` `busctl --timeout=750ms`；`N-09` `GAMESCOPE_REFRESH_RATE` 外层兜底；`P-01`/`P-09` `build_manifest.py` 与 `tui/verify.py` 六端清单覆盖；`P-06` 移除 `package-shell-android.sh` 个人路径回退；明确保持 `D-02` `.desktop` 第 4 行与 `M-06` `AndroidManifest.xml:26` 字节级零改动）。全仓现行受追踪 `.md`（110 篇，382 链接）`BROKEN=0`，活跃区旧路径残留 `0`，本地 `docs/{plans,reviews,research}/` 整理归档完成（不入库）。门禁：`fmt`、`clippy -D warnings`、离线 `--workspace`（`2,313 passed / 0 failed`）、iOS/OHOS `--lib` check、Android/OHOS `--check-only`、Gradle `:app:compileDebugKotlin`、OHOS `--dry-run`、`tools`（209/209，1 skip）、`tools/package`（287/287）、`package_tui --matrix`、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/System.sav` 保持 `aaf62fc5…`，未创建 tag 或 Release。


* **2027-01-01 发包控制台全面模块化重构为六端统一 TUI（`tools/package/tui/`）**　原 2,937 行单体 `tools/package_tui.py` 拆分为 9 个职责模块（`model` / `env` / `matrix` / `planner` / `runner` / `verify` / `ui` / `menu` / `cli`）+ 薄门面 `tools/package_tui.py`（~195 行，经 `set_host()` 保留既有 `mock.patch.object` 与 CLI 兼容），同时接入 `linux-ci`（Actions→Docker）、`macos-ci`（Actions→离线 `.app.zip`）、`release-six`（Windows 一机六端，支持 `--platforms` 与 `--reuse-latest`）、`--matrix` 六端状态与跨提交 SHA 差异告警表，以及修复原 `interactive_options("ohos")` 粘贴遗留的 `NameError`。`test_tui_six.py`（5/5）、`test_package_tui.py`（37/37）、`test_package_release_four.py`（12/12）、`test_package_multiplatform.py`（15/15）与 `release_audit --repo-scan`（`leaks=0`）全绿。

* **2027-01-01 Linux（Actions → Docker）与 macOS（Actions → 离线 `.app.zip`）双端实包落地**　无 WSL 发行版、无 Mac 主机条件下分别补齐纯引擎 Actions 构建与本地离线封装链路，均**不上传 `work/Data`**、**不改动 `work/Data/Save/System.sav`（`aaf62fc5…`）**、**未创建 tag 或 Release**：
  - **Linux x86_64 正式双包**（`caac6d4` / `b288b87` / `4a2e0d0` / `d69ad14` / `3e2e462` / `ce491f9`）：新增 `.github/workflows/linux-shell-build.yml`（`ubuntu-22.04` / `glibc 2.35`，无 GTK + `xdg-portal` + `cargo tree` 守卫）、`tools/package/linux_actions.py`、`tools/package-shell-linux-ci.sh`、`tools/package/linux-packager/{Dockerfile,package-in-container.sh,README.md}`（`debian:bookworm-slim` 多阶段镜像 `imouto-linux-packager:latest` 压缩 **97.8 MB**，含非符号链接 `appimagetool`、静态 Type 2 `runtime-x86_64` 与 `file`），并在 `linux_bundle.py` 兼容 Cargo 新版 `build/wolf-shell*/<hash>/out/wolf_shell` 硬链接布局。Actions run #4（`53136553847`，`sha=3e2e462`）实测通过，本地容器封装并双重校验 `SHA256SUMS.txt`：
    - 输出：`work/out/dist/linux-shell/3e2e462999f0239081cd19229e037ea2583a67dc/0.2.0/`
    - `ImoutoLife-0.2.0-shell-linux-x86_64.AppImage`（`111,876,600` B / 106.69 MiB，SHA-256 `7a2448a99d6193dab96c84c8ce3d4e8f9fcf9d6777ca62189642113ac188ebe8`）
    - `ImoutoLife-0.2.0-shell-linux-x86_64.tar.gz`（`112,186,789` B / 106.99 MiB，SHA-256 `0d18f89db597e94316f4148dab96b48e8cba329ec7616749277d657d6984b998`）
    - `package.json`（`2,139` B，SHA-256 `a767d5ef0bf01cbe38ab0cdd492a13442b3f32adab49f403838dcd9cf9e49f2d`）；`wolf-shell` `12,283,136` B（`glibc_required=2.35`，零 GTK，`dt_needed` 仅 5 项），`payload_files=755`。`ce491f9` 的 `CI`（`53137614563`，含修复 macOS 标题栏单测 `959be04` 与 `ohos-check`）7 job 全绿。
  - **macOS arm64 未签名 `.app.zip` 测试包**（`b0007b4` + 补 Linux CI `0755` 权限修复）：新增 `.github/workflows/macos-shell-build.yml`（`macos-15` 编译 `release-dist` arm64 `wolf-shell` + `build.json` + `SHA256SUMS.txt`）、`tools/package/macos_actions.py`、`tools/package-shell-macos-ci.sh`、`tools/package/test_macos_actions.py`。Actions run #1（`53139558365`，`sha=b0007b4`）一次成功（6m27s），本机复用 `macos_bundle.assemble` / `check_binary` / `release_audit.py --platform macos-shell`（`RELEASE_AUDIT_OK files=753 bytes=137055792`）并保留 Unix `0755` 封装：
    - 输出：`work/out/dist/macos-shell/b0007b42be24109238f60bb1691aae9d51d9ccef/0.2.0/`
    - `ImoutoLife-0.2.0-shell-macos-arm64-unsigned.app.zip`（`124,063,095` B / 118.32 MiB，SHA-256 `aa3f505519a4439ed6567e65d8f77fccddaddf7da40a31cf0a3bd6f84ad47c31`）
    - `build-info.json`（`858` B，SHA-256 `80e9fb9fec75b27822a91a639dd891b8b968c7be22d06f8d07705270995bc8ab`）；`wolf-shell` `7,817,296` B（`host_macos=15.8.3`、`sdk_version=15.5`、`minimum_macos=11.0`、`linker_signed=true`，SHA-256 `d291b4c3…`）。仅属未签名测试包（非 `.dmg`/公证），Apple Silicon Mac 首次运行需 `xattr -cr /Applications/ImoutoLife.app`。
  - **待运行态验收（`needs-runtime`）**：Linux/SteamOS（X11/Wayland/FUSE/`xdg-portal`/音频/XDG 存档）、macOS Apple Silicon（启动/Metal/Cmd 快捷键/音频/`Library/Application Support`）、HarmonyOS 7.0 虚拟机及 Android/iOS 真机。

* **2027-01-01 WO-M19-PARITY-AND-OHOS-RELEASE-CLOSURE 多端适配补齐与 HarmonyOS 全端发包闭环（基线 `d4f8fe1` 之上）**　完成工单 Wave 1–4 全部 21 项（及同步更新 `tools/test_ci_platforms.py`），零新增外部 crate、零新增桌面/核心 `unsafe`、`Cargo.toml`/`Cargo.lock` 零改动、`ImoutoLife.desktop` 第 4 行 `Exec=` 转义零改动：
  - **Wave 1（HarmonyOS 运行期核心）**：`ohos/audio.rs` 在 `on_write_data` 入口 `Acquire` 读取 `interrupt_muted`/`interrupt_state`（Mute/Pause/Stop 静音且不推进混音，Duck 乘 `0.25`）；`ohos/mod.rs` 导出 `notifyMemoryLevel` 接通 `EntryAbility.onMemoryLevel` 与 `notify_memory_warning`+`Wake`；`Index.ets` 与 `ohos/lifecycle.rs` 在取消/异常/消费后按严格前缀与非 symlink 校验立即清理 `import_tmp` 残留；新增 `RefreshPlatform::Harmony` 并在 `ohos/vsync.rs` 接入 API 10/20 的 `OH_NativeVSync_GetPeriod`/`OH_NativeVSync_SetExpectedFrameRateRange` 档位同步；导出 `notifyBackPressed(): boolean` 并在 `Index.ets:onBackPress` 去重（80 ms）映射游戏取消键；新增 `HARMONY_CJK_CANDIDATES`（优先 `HarmonyOS_Sans_SC*`）；`OhosHostRuntime::spawn` 调 `install_panic_hook()`。
  - **Wave 2（OHOS 发包与 CI 闭环）**：`build_unsigned_hap.py` 与 `tools/build-shell-ohos.sh` 支持 `--profile release-dist`（`buildMode=release`）；`release_audit.py` 新增 `--platform ohos-shell`/`--ohos-hap`（校验 AArch64 `.so`、`auto_rotation_landscape`、零售 `System.sav` 哈希、`SaveData*.sav` 拦截及 `_wolf_manifest.txt`/`_wolf_stamp.txt`）；`artifact_verify.py` 新增 `verify_ohos_hap` 与 `ohos`/`harmony` 分支；`package_tui.py` 接入 `ohos`/`harmony` 目标（高级菜单 `[h]`）；`.github/workflows/ci.yml` 新增 `ohos-check` job、鸿蒙 `auto_rotation_landscape` 红线检查及 Windows `clippy`/`test` 的 `--locked`。
  - **Wave 3（Android/iOS 一致性）**：`WolfIosHostBridge.m` 的 `WolfSweepStalePickerTempFiles` 支持安全清理 >24h 的非 symlink `ImoutoLife-export-*` 临时目录；`android_entry.rs`/`ios_entry.rs` 启动早期调 `install_panic_hook()`；`WolfIosFilePicker.mm` 保留已有 `.sav`/`.zip` 扩展名；`ios_display.rs` 用 `AtomicU32` 缓存主线程 `query_max_refresh_hz` 正值；`app.rs` 内存裁剪日志改用 `CurrentPlatform::NAME`。
  - **Wave 4（桌面体验与工具链清理）**：`platform_dialog.rs` 精细化 portal 探测（800 ms 超时、有界 stderr 仅认 `ServiceUnknown`/`NameHasNoOwner`/`UnknownObject` 为 `Some(false)`、缓存 `Some(true)`）并新增零 `unsafe` `pick_file_with_parent`/`with_parent_window`；`ImoutoLife.desktop` 仅补 `StartupWMClass=wolf-shell`；`app.rs` 用 `usable_bounds(&m)` 恢复窗口位置、Wayland `outer_position` 失败保留旧坐标、解析 `GAMESCOPE_REFRESH_RATE`、创建后 `set_ime_allowed(false)`；`macos-shell/Info.plist` 补 `LSMinimumSystemVersion=11.0`（保留 `macos_bundle.py` 版本注入契约，不破坏 `test_package_shell_macos.py`），`platform/macos.rs`+`app.rs` 支持 `Cmd+H`（`hide_application` 零 `unsafe`）/`Cmd+M`/`Cmd+W`/`Cmd+Ctrl+F` 并去除 macOS 标题栏 Windows `F5`/`F8` 提示；删除废弃 Godot 模板 `tools/package/ImoutoLife.nsi.in` 并更新 `tools/README.md`/`docs/release/PACKAGING.md`；移除 `tools/build-shell-android.sh` 个人硬编码 NDK 路径。
  - **实测与产物**：实编 `release-dist` 鸿蒙未签名 HAP（`CompileArkTS` 一次通过），`libwolf_shell.so` 缩至 **`8,408,256` B**（8.02 MiB），归档 `work/out/dist/shell-ohos/0.2.0/ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap`（**`83,096,952` B / 79.25 MiB**，SHA-256 `61ca83f06124be37d7c45b673ad01a069a71627eb29330c163ba0b6095e13057`），经 `release_audit.py --platform ohos-shell --dist`、`--ohos-hap` 与 `artifact_verify.verify_ohos_hap` 全部通过。
  - **门禁**：`fmt --check`、workspace `clippy -D warnings`、`wolf-audio --no-default-features`（131/0）、隔离 `--workspace`（**2,311/0**）、OHOS/iOS `--lib` check（0 警告）、Android `clippy -D warnings`、OHOS `--check-only`、`bash -n`、`tools`（204/204）、`tools/package`（265/265）、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/System.sav` 哈希不变（`aaf62fc5…`）。iOS ObjC 编译、桌面 Wayland/macOS 实机交互及 OHOS 模拟器运行态（音频打断/内存警告/返回手势/90Hz 帧率同步/导入清理）标 `needs-runtime`。未创建 tag 或 Release。

* **2027-01-01 WO-M18-P2-HARDENING-CI-FIX 全端 P2/P3 加固与 Linux CI 单测修复（基线 `45a864b` 之上）**　完成工单全部 Wave 0–4 共 1 项 CI 阻塞修复 + 35 项 P2/P3 加固（`CI-01`、`[S1-04..08]`、`[S2-06..09,12,13]`、`[S3-05..09]`、`[S4-06..10,12,13,15]`、`[S5-09,11,12,13,20,21]`、`[S6-08,10,11,13,14,15]`）：
  - **CI 修复**：`tools/test_build_shell_ohos.py` 不再在 `os.name="nt"` mock 块内构造 `Path`，Linux Runner 不再抛 `WindowsPath` `NotImplementedError`。
  - **核心/渲染/音频**：`dxarchive` 64 KiB 原地分块解密；`MediaPackWriter` 单句柄 `.take(limit+1)` 有界读取；VM `MAX_CALL_DEPTH=256` 父链深度截断；图片存活槽位 `MAX_PICTURES=8192`、图集缺失缓存 `MAX_MISS_ENTRIES=2048`；回读尺寸按 `max_texture_dimension_2d` 钳位且步长/总字节 `checked_mul`/`checked_add` 校验（512 MiB 上限）；`SurfaceError::Timeout` 仅限频记录跳过本帧不触发 `surface_lost`；`rebuild_paged_plan` 溢出仅尾截断精灵保留文本/SDF；音频多声道均值下混（立体声转单声道 `(L+R)*0.5`）与采样率切换按新旧比例缩放 fade/delay 剩余帧。
  - **外壳与宿主**：Linux portal 探测超时/失败返回 `None` 回退 `rfd`；`export_save_zip_bounded` 持 `SaveDirLock`（session 已持锁走 unlocked 内部入口避免自锁）+ 有界流式 ZIP 临时文件写出超限即删且不动原目标；`shutdown_clean_with_reason` 显式 `join` 导入线程后再清理释放锁；Quick Dock 子按钮按面板实际位移增量同步；`flight_recorder` 全面 `symlink_metadata` 拒链接；Android SAF `DISPLAY_NAME` 清洗、`stagedFilePath` canonical 限 `filesDir` 内与删除前校验、先 untrack 再 JNI 回调及 `onDestroy` 释放音频焦点/注销 noisy receiver；Android 暂存有界流式 + `create_new`/`O_NOFOLLOW` + rename 前后 fsync、`android_main` `catch_unwind` 走 `android_log_error`、iOS `DISPLAY_LINK` 非零才缓存；OHOS `surface_abort` 原子中止标志、严格 `\u00XX` JSON 控制字符转义（`json_util.rs`）、单帧命令上限 64/spawn 失败 `stage="error"`/attach 50–500ms 退避；ArkTS `EntryAbility` generation 防销毁竞态 + `onMemoryLevel` 告警；iOS picker `O_NOFOLLOW`+`fstat`+64 MiB 流式拷贝并清理沙盒 `Inbox` 副本、非法 UTF-8 与源缺失区分 `status=3/4`、`WolfIosHostBridge` `NSFileTypeRegular`+非 symlink 校验。
  - **工具链**：`build-shell-ohos.sh` 保持 `--game-data=` 拒绝并补测、`harmony-shell/build_unsigned_hap.py` 按 `--profile` 映射 `buildMode`；`env.sh`/`env.ps1` 镜像源仅在未设置时赋默认值；`package-shell.sh` `ZIP_HASH` 改 1 MiB 分块流式哈希；`package_tui.py` 脱敏补 3 个 Rayburst 密钥变量；`ios_actions.py` `request_json` 严格锁 `https://api.github.com/` 并拦截外域重定向；`windows_version_language.py` 加 256 MiB 上限与全段边界校验（保持 `struct.error`/`SystemExit` 与 `build_manifest` 捕获兼容）；`package-shell-ios.sh` 移除 `0.1.5` 回退改 `die`。
  - **门禁**：`fmt --check`、workspace `clippy -D warnings`、音频 `--no-default-features`（131/0）、离线隔离 `--workspace`（`WOLF_DATA_ROOT` 空目录口径，**2,303/0**）全绿；OHOS/iOS `--lib` check（0 警告）、Android `check-only`、OHOS `check-only`（配本机 `DEVECO_SDK_HOME`/`HVIGOR_HOME`）与 Kotlin `compileReleaseKotlin` 通过；`tools/package` 264/264 OK、`release_audit` `leaks=0`、CI 双横屏红线通过。`tools` 199 项在本机中文 Windows 下剩 2 个未改动基线 `test_bench_shell` 的 GBK 控制台解码 ERROR（已在纯净 `45a864b` worktree 复现同样 2 错，基线远端 Linux CI 这 20 项全过且当时唯一失败为 CI-01）；未隔离直跑 `--workspace` 因本机 `work/Data` 缺 `SaveData01.sav` 及既有 `m18_t18` 差异会跑真实数据用例，离线门禁按 `AGENTS.md` 隔离口径执行。`work/Data/Save` 仅零售 `System.sav`（`aaf62fc5…`）。iOS ObjC/Xcode、ArkTS hvigor 完整 assemble 与三端真机 SAF/OHOS surface 生命周期运行项标 `needs-runtime`。未创建 tag 或 Release。仓库体积约 22G（cargo 自动 GC 清理 4.8 GiB 陈旧单元）。

* **2026-12-31 WO-021 全端 30 项 P1 加固、鸿蒙实机 2 Bug 修复与剪枝媒体包 HAP 对齐（待提交）**　完成 `WO-021-CROSSPLATFORM-HARDENING-OHOS-FIX` 全部 30 项 P1 与 2 项实机缺陷修复：
  - **鸿蒙实机修复**：`Index.ets` `DocumentViewPicker` 省略 `fileSuffixFilters`（保留 `FILE` 模式与 `maxSelectNumber: 1`）修复 `.sav` 置灰无法选中；`crates/wolf-game/src/choice.rs` 为粗体全角字宽预留 `1.12x` 余量、`size_for` 钳位 `SCREEN_W`、`TextQuad` 边框内 `+5 px` 防折行，12 字选项「看起来还有很长的路要走啊」框宽 `260 → 289 px`（`choice` 单测 `23 + 10` 全绿）。
  - **全端 P1 收口**：覆盖 OHOS 沙盒前置校验/`O_NOFOLLOW`/音频中断无锁状态与 `NaN` 过滤/90Hz `FrameStepClock` 累加器/`SafeAreaPixels` 校验/`Index.ets` `64 MiB` 导入上限与错误态停轮询/`build_unsigned_hap.py` 去 `shell=True`（`[S5-01..08, 14, 15]`）、核心防 OOM（`[S1-01..03]`：`media_pack` zstd 512×、`assets` `128 MiB` 有界读、`paged_atlas` 移动 8 页/64 MiB 字节预算）、渲染与音频（`[S2-01..05]`：Windows `x86_64`/`aarch64` 双启 `["dx12", "gles"]` + `ReusableSurfaceTarget`、`blit`/`eyecare` sRGB 一致性、流式 `PatchedWavMediaSource`、`reconfigure` 生命周期守卫）、跨端宿主与符号链接防线（`[S3-01..04]`、`[S4-01..05]`）、打包审计流式化与 `.gitignore` 19 项规则补全（`[S6-01..07]`）。`Cargo.lock` 零改动。
  - **剪枝媒体包 HAP 对齐 Android / iOS**：`build_unsigned_hap.py` 与 `tools/build-shell-ohos.sh` 默认走 `release-data.manifest` + `release_data.py stage` 并嵌入 `work/out/android/media.pak`（`69,887,520` B，SHA-256 `82941676…`，与 Android APK / iOS IPA 逐字节一致），仅保留 `Lolita.ttf` 与 16 个非媒体文件（共 19 项 rawfile，全部 `compress=0`），并自动归档至 `work/out/dist/shell-ohos/0.2.0/ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap` + `SHA256SUMS.txt`（`84,020,467` B / 80.13 MiB，SHA-256 `2dd58de3e69d1beaf666ca160ef596627fb61c2e71ba2b192c717e918a2d866f`）。
  - **门禁**：`fmt`、`clippy -D warnings`、离线 `--workspace`（`2,258 passed / 0 failed`）、`wolf-audio --no-default-features`（`123 passed`）、OHOS `--lib`（**0 error / 0 warning**）、iOS `--lib`、Android `clippy -D warnings`、OHOS `--check-only`、`bash -n`、`test_build_shell_ohos.py` + `test_ohos_platform.py`（23/23）、`tools`（185/185）、`tools/package`（252/252）、`release_audit`（`leaks=0`）全绿，`work/Data/Save/System.sav` 不变。待 HarmonyOS 7.0 虚拟机实机复测。

* **2026-12-31 M17 OHOS Phase 3 完整游戏接入、沙盒存档、资产打包与图标修正（`3b04dde`）**　在 Phase 2（`d42a377`）实机通关的基础上完成完整可玩闭环：
  - **图标与沙盒/音频基础**：以 `AppIcon-1024.png` 生成 512×512 不透明 RGB 图标（`app_icon.png`/`icon.png`/`startIcon.png`，`test_ohos_platform.py` 强制校验尺寸与零透明）；`.gitignore` 忽略 `/harmony-shell/entry/src/main/resources/rawfile/`。`AudioBridge::new_with_pack_source_and_backend` 复用 `Engine::with_backend`；`platform/harmony.rs` 新增 `HarmonySandbox`/`register_sandbox`，`platform/paths.rs` 仅在显式合法沙盒路径内解析为 `SaveLocation::Sandbox`，继续拒绝隐式桌面 `HOME`/`XDG_*` 回退；`CurrentPlatform::runtime_paths` 已转发至 `ActivePlatform`。
  - **共享触控与原生桥接**：抽离零 `unsafe` 无 `winit` 的 `crates/wolf-shell/src/mobile_touch.rs` 供 `app.rs` 与 `ohos/lifecycle.rs` 共用，清理全部 5 条既有 OHOS `dead_code` 警告；`ohos/vsync.rs` 封装 `OH_NativeVSync`（60 Hz 逻辑限频 + 100 ms 看门狗/16 ms 定时器回退）；`ohos/staging.rs` 经 `librawfile.z.so` 后台流式 64 KiB + `.staging.tmp` 原子替换（`Save/*` 强制 `preserve_if_exists = true`，完成原子写 `<filesDir>/data/.staging_stamp`）；`session.rs` 开放 OHOS `PendingSafAction`；ArkTS `Index.ets` 移除调试浮层与 440Hz 按钮，改为居中加载进度页与 `DocumentViewPicker` 导入导出桥接。**打包期修复**：规避 `hvigor` 静默丢弃 `rawfile/` 下 dotfile，包内印记改为 `_wolf_stamp.txt` 并在 `build_unsigned_hap.py` 增加包内 ZIP 存在性断言。
  - **产物与门禁**：带游戏数据未签名 HAP `harmony-shell/entry/build/default/outputs/default/entry-default-unsigned.hap`（`197,678,729` B，SHA-256 `1069d8af7f1ee1505edf6b7a5e5072d54d0328334840d341846eccfdc35ab37a`；内含 1,379 游戏文件 / 178.90 MiB + `_wolf_manifest.txt` + `_wolf_stamp.txt`）。`fmt`、`clippy -D warnings`、OHOS `--lib`（**0 error / 0 warning**）、iOS `--lib`、Android `--check-only`、OHOS `--check-only`（6 头文件全过）、`wolf-audio --no-default-features`（120）、离线 `--workspace`（`2,258 passed / 0 failed`）、`test_build_shell_ohos.py` + `test_ohos_platform.py`（15/15）、`bash -n`、`release_audit`（`leaks=0`）全绿；`work/Data/Save/System.sav` 哈希不变。待 HarmonyOS 7.0 虚拟机实机验收。

* **2026-12-31 M17 OHOS Phase 2 最小原生宿主与未签名 HAP 闭环（`d42a377`）**　已在 `D:\Program\Huawei\command-line-tools` 解压 HarmonyOS Command Line Tools 26.0.1.470（API 26，`hvigor 6.26.24`、`ohpm 26.0.1.220`），`bash tools/build-shell-ohos.sh --check-only` 转绿（`PROBE_EXIT=0`）。在 `harmony-shell/` 补齐 Stage ArkTS 工程（`EntryAbility` 使用 `"auto_rotation_landscape"` 锁双横屏 + 沉浸全屏 + `avoidAreaChange`；`Index.ets` 全屏 `XComponent` + 诊断浮层与 `440Hz Tone` 开关，全部 JSON5/JSON 通过官方 AJV Schema 校验），在 `crates/wolf-shell/src/ohos/` 实现零第三方 crate 的最小 FFI 桥接（`ffi.rs`、`log.rs`、`native_window.rs`、`diag_frame.rs`、`audio.rs`、`lifecycle.rs`、`mod.rs`），并新增 `tools/ohos-clang-linker.sh`、`harmony-shell/build_unsigned_hap.py` 与 `tools/build-shell-ohos.sh --build-unsigned-hap`。
  - **产物**：`harmony-shell/entry/build/default/outputs/default/entry-default-unsigned.hap`（`6,128,062` B，SHA-256 `bec79088fe52e6a5ec44f88be2516713bbbe7ed038092a99648a840d4517a94f`）；内含 strip 后未压缩 `libs/arm64-v8a/libwolf_shell.so`（`6,072,720` B，`NeededLibraries` 仅含 6 个 OHOS 系统库，`.init_array` 完整保留）、`ets/modules.abc` 与 `module.json`（`auto_rotation_landscape`）。
  - **门禁**：`cargo fmt`、`clippy -D warnings`、`wolf-audio --no-default-features`（55+65）、离线 `cargo test --workspace`（`2,234 passed`）、`iOS`/`Android`/`OHOS` check、`test_build_shell_ohos.py`（9/9）、`test_ohos_platform.py`（5/5）、`bash -n`、`release_audit`（`leaks=0`）全绿；`work/Data/Save/System.sav` 哈希不变（`aaf62fc5…`）。`wolf-render`/`wolf-audio`/`wolf-save` 保持 `#![forbid(unsafe_code)]`，`wolf-shell` 保持 `#![deny(unsafe_code)]`。待人工在 HarmonyOS 7.0 虚拟机安装实测；未创建 tag 或 Release。

* **2026-12-31 M17 OHOS 开发环境 + Phase 1 纯 Rust 架构解耦（`82b4190`）**　已安装 `aarch64-unknown-linux-ohos` 的 `rust-std`，`tools/env.sh` 补齐可选 `DEVECO_HOME`/`DEVECO_SDK_HOME`/`OHOS_SDK_HOME`/`HVIGOR_HOME` 探测与 `cygpath -u` 去重 `PATH` 追加。`wolf-render` 解耦 `winit`（可选 `winit` 特性 + `raw-window-handle = "0.6.2"` + OHOS 锁定 `wgpu` 仅 `["wgsl", "gles"]`，新增 `new_with_surface_target` / `attach_surface_target` / `resize_surface` / `surface_size`）；`wolf-audio` 抽离 `AudioOutputStream` / `AudioOutputBackend` trait 与 `Engine::with_backend`（`cpal` 转为可选 `backend-cpal`）；`wolf-shell` / `wolf-game` 改显式 `path` + `default-features = false`（避开 Rust 2021 忽略 `workspace = true` 的限制），`wolf-shell` 仅非 OHOS 启用 `winit` / `wolf-render/winit` / `wolf-audio/backend-cpal`，`wolf-cli` 显式启用 `wolf-audio/backend-cpal`。`wolf-render` / `wolf-audio` / `wolf-save` 保持 `#![forbid(unsafe_code)]`，`wolf-shell` 保持 `#![deny(unsafe_code)]`。
  - **依赖清零与实测**：原先 8 项阻塞依赖中 7 项（`alsa` / `alsa-sys` / `cpal` / `wayland-client` / `winit` / `x11-dl` / `x11rb`）与 4 项桌面后端全部清零；唯一保留的 `wayland-sys 0.31.11` 来自上游 `wgpu-hal 30.0.1` 的 `cfg(unix)` + `gles` 固定 `dlopen`-only 依赖（与已发布 Android 完全一致）。`probe.py` 与 `test_ohos_platform.py` 已加严核对仅允许 `wgpu-hal` 为其唯一直接父节点。`cargo check --target aarch64-unknown-linux-ohos` 三 crate（`wolf-render --no-default-features`、`wolf-audio --no-default-features`、`wolf-shell --lib`）全部通过；`build-shell-ohos.sh --check-only` 仅剩外部 `OHOS SDK` / `hvigor`。`fmt`、`clippy -D warnings`、离线 `cargo test --workspace`（`2,234 passed`）、`iOS`/`Android` 检查、`tools`（177/1 skip）、`tools/package`（236）、`release_audit`（`leaks=0`）全绿，`work/Data/Save/System.sav` 哈希不变（`aaf62fc5…`）。详情见 [M17 专题](milestones/M17_OHOS_FEASIBILITY.md)。

* **2026-12-31 0.2.0 实机阻断缺陷修复与编译提速 / 空间治理（Wave 1 `f7423e7` + Wave 2 `b09df67`）**　Wave 1（`f7423e7`）依据 `CE48`（`CData 18 52=4` / `53=4`）将存档网格修正为 4 页 16 槽（`SAVE_GRID_LAST_PAGE = 3` 并按 `self[626]` 动态上限），恢复移动端根标题滑动预选、存档页纵向滑动预选与横向左右滑翻页（单手势防连翻、不与左缘 `edge_swipe` 冲突），补全 `wolf_ios_show_startup_error` 空指针防御并更新 `GODOT_015_PARITY.md`。Wave 2 完成 `[profile.dev.package."*"]` `debug = false`、新增 `[profile.dbg]`、`rust-toolchain.toml` 加入 `llvm-tools-preview`、新增 Windows MSVC `.cargo/config.toml`（`linker = "rust-lld.exe"`）、除 `wolf-render`（保留 1 项 doctest）外其余 6 个 lib crate 设置 `doctest = false`，并将 8 个 crate 共 **151 个独立集成测试二进制收敛为 8 个 `tests/integration/main.rs`**（同步修正 `save_fixture.rs` `#[path]`、`upgrade_paths.rs` / `platform_paths.rs` 的 `--exact` 子进程名及 `tools/split_review_bundle.py:143`）。量化前后对比：测试运行器 `170 → 21`（集成二进制 `151 → 8`），离线 `cargo test --workspace` 总用例数保持 **`2,233 passed / 0 failed / 0 ignored`**；本机实际 `debug` 构建目录（`D:\Dev\Rust\cargo\targets\Imouto_Life_Monochrome-26bb33d3\debug`）由 **`8.872 GiB`（28,645 文件）降至 `1.266 GiB`（5,218 文件，干净全量测试后）/ `1.332 GiB`（5,639 文件，含增量探测）**（**-85.0%**）；全量干净测试编译 `25.84s`；仅改 `input.rs` 一行注释的增量 `cargo test -p wolf-shell --no-run` 由 `6.73s` cargo / `7.21s` wall 测为 `7.22s` cargo / `7.44s` wall。`work/Data/Save/` 仍仅保留零售 `System.sav`（`aaf62fc5…`）。

* **2026-12-31 macOS CI 大小写测试修复与对照文档状态收口**　修复 `zip_export_rejects_case_variant_duplicate_saves_and_preserves_backup` 在大小写不敏感 APFS 上的必败问题（探测后跳过，Linux 保留断言）；`wolf_ios_show_startup_error` 补空指针防护；`GODOT_015_PARITY.md` 状态同步到 `2d68ffe`。macOS 目标 check、`fmt`、`save_transfer` 27 项、离线工作区与仓库扫描通过。

* **2026-12-31 0.2.0 三端候选构建、严格复验与旧包清理**　从 `2d68ffe01c6b7e9a5327ab44a2173b9e3b93ed0b` 使用 `release` 构建 Windows x64 ZIP/NSIS、Android arm64-v8a 正式签名 Release APK、iOS arm64 full IPA。`release --verify-only` 通过，Windows 隔离离屏基准 5/5 场景 PASS。三端产物在 `work/out/dist/`，证据归档在 `work/out/acceptance/2d68ffe01c6b7e9a5327ab44a2173b9e3b93ed0b/`，iOS Actions run 为 `52941180782`。
  - 旧 RC2 三端目录与 `work/out/dist-archive-20261230/` 已清理，旧包中的 15 个存档已备份至 `work/out/player_saves_backup/20261231/` 并逐文件校验 SHA-256。`dist` 仅保留 0.2.0 三端，仓库体积约 23.47 GiB。`work/Data/Save` 仍仅零售 `System.sav`（`aaf62fc5…`）。Linux 因 Docker Desktop 暂不可用暂缓，设备验收未完成，未创建 tag 或 Release，未上传发布资产。

* **2026-12-30 F4 与 Godot 操作对照**　桌面 F4 恢复窗口整数档 → 无边框全屏 → 100%，F2 管画面缩放，F11 和 Alt+Enter 恢复原窗口。[对照报告](frontend/GODOT_015_PARITY.md)另列输入、存档、触控等未修复差异。优先复核坏档导出、备份恢复、隐藏后输入及返回标题确认。
  - 三端 RC2 已从 `714e4d1` 构建、只读复验通过，设备验收未完成，未发布。RC2 不含本次 F4 修复，勿原地覆盖；本地 `work/out/f4-preview/Test-F4.cmd` 使用独立存档和配置。旧包已从 dist 移至本地归档，仓库约 16G。

* **2026-12-30 离屏测试与三端候选**　[原 CI](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/actions/runs/52757149436) 的 Windows 和 Linux 均在同一退出原因测试遇到无可用 GL 适配器。离屏帧循环与报告收尾现由渲染入口和合成逻辑会话共用，无 GPU 仍执行七组帧数、首帧、退出原因和报告断言及写入失败回归。独立渲染集成仅在探测返回 `NoAdapter` 时跳过。本地工作区 2,176 项通过，远端以修复提交的 CI 为准。
  - [本批验收](release/COMBINED_ACCEPTANCE.md)使用 `0.2.0-rc2` 和 `release`，六项 CI 通过后准备 Windows x64 ZIP 与 NSIS、Android arm64-v8a 正式签名 APK、iOS arm64 full IPA。macOS、Linux/SteamOS、HarmonyOS NEXT 未纳入本批，实机保持待测。M16 旧证据已归档校验，指定缓存目录清理受到本机策略限制。

* **用户最新安排：M12–M17 开发完成后统一验收**　先连续推进实现、开发检查、代码复核和 M17 可行性结论，补齐既有复核待办；每个阶段结束时不再询问打包或验收。真实候选构建、设备、性能及干净账户验收集中后置，开发编译、单元测试、合成打包与 dry-run 继续按需执行。全部开发工作完成后统一准备候选包和验收清单，未测项不提前勾选；发布仍需单独授权。此安排优先于下方历史记录中的逐阶段构建或验收排期。

* **2026-12-30 M17 平台隔离及预研收尾，M15/M16 复核待办已补齐**　[OHOS 专题](milestones/M17_OHOS_FEASIBILITY.md)记录实际目标为 Linux OS + OHOS 环境，rfd / gilrs / libudev 已从目标依赖移除；原生沙箱未接入前明确拒绝启动，迁移对话框 cfg 遗漏经独立复核发现并关闭。缺目标标准库、完整 SDK / hvigor，第三方 winit 的 X11/Wayland 与 cpal 的 ALSA 路径仍阻塞，建议暂缓完整宿主移植，先做独立 GLES 首帧。M17-01 可勾选，M17-02 的真实宿主和六项设备验证未完成，未交付 HAP。
  - M15 最终独立复核关闭虚拟按钮接管残留、相邻延后点击坐标覆盖及 Linux 可信程序路径不一致；M16 补充复核关闭忽略输入污染计时、版本标识进入场景 JSON，并核对字体/布局/统计与离屏退出细因。各自限定范围内无尚存确定 P0/P1/P2。下方 12 月 29 日的复核待补描述为历史，当前以本条及专题更新为准。
  - Rust 离线 170 套件 2,174 项，真实数据模式 31 套件 555 项通过；Python 工具 162 项中 161 通过 / 1 既有跳过，打包 230 项通过。格式、Clippy、桌面/macOS 全目标、iOS/Android 开发检查、5 项实际平台回归、8 项 OHOS 合成探针、编译/语法/预检及隐私扫描通过。verify 64/1skip，真实零售存档摘要不变。证据在本地 `work/out/m17-checks/`。
  - 进入[统一候选与验收准备](release/COMBINED_ACCEPTANCE.md)，真实候选、同提交远端 CI、原生链接和设备/性能仍待集中执行，未冻结候选或发布。六个 CLI 线程固定指定模型，最高保守轮数 76、未见压缩；诊断修复线程被服务端内容检查拦截后由主代理接手。仅删除新建临时编译缓存的操作也被自动执行策略拒绝，未绕过；缓存保留，`du -sh .` 为 18G。


### 11.2 最近三轮摘要

| 时间 | 内容 | 基线 / 产物 |
| --- | --- | --- |
| 2027-01-01 | 发包控制台模块化重构为六端统一 TUI（`tools/package/tui/`，含 `release-six`、`--matrix`、`linux-ci`/`macos-ci`） | `a65a12a` / CI `53141465282` 7/7 绿 |
| 2027-01-01 | Linux（Actions→Docker）双正式包与 macOS（Actions→离线 `.app.zip`）实包验证及 `0755` 权限修复 | `3e2e462` / `b0007b4` |
| 2027-01-01 | `WO-M19` 多端对齐与 HarmonyOS `release-dist` HAP 发包闭环、`WO-M18` 全端 P2/P3 加固与 CI 修复 | `d4f8fe1` 之上 / `45a864b` 之上 |

### 11.3 仍开放的事项

* **运行态验收（`needs-runtime`）**：Linux/SteamOS（X11/Wayland/FUSE/`xdg-portal`/音频/XDG 存档）、macOS Apple Silicon（启动/Metal/Cmd 快捷键/音频/`Library/Application Support`/签名公证 `.dmg`）、HarmonyOS 7.0 虚拟机（音频打断/内存警告/返回手势/90 Hz 帧率同步/导入清理）、Android/iOS 真机及跨端传档、干净账户升级安装测试。
* **发布闸门**：`v0.2.0` 仍未创建 tag 或 GitHub Release，待用户验收并当轮明示授权。
* **既有引擎/测试差异**（长期记录，非回归）：`db::tests::sysdatabase_decodes_the_face_graphic_type`、`m18_t18_regressions::hidden_and_transparent_pictures_do_not_report_hover`；打字机速度（`Sys9→p+0x80` 未定位，CE48 速度 500 ≈ 瞬显暂不改）；选择面板宽度加数 B 级（89EF 精确吻合，EE37 多 5.3 px 未解释）；`kind≥0` 掩膜过渡与极小盒角折半本作不触发，明确不实现。
