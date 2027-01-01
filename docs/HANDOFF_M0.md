# Imouto! Life ～単色～ Rust 重写 — 新会话交接

本文件写给**下一个接手的会话**（agent 或人）。读完这一份就能继续，不需要翻聊天记录。
仓库：本仓库根目录（**撰写时仅有 docs/**，后续已完成 Rust workspace 与 Godot 前端）。
撰写时状态：2025-10-30；上一作（续作）仓库使用独立工作目录，HEAD `c6d8ea7`，`wolf-cli verify` = PASS 70 checks。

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

### 11.1 当前状态（2027-01-01）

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

* **2026-12-29 M16 实现与开发检查通过，候选构建与验收继续暂停**　从 `d3e4e41` 接续，经官方 Codex CLI 固定 `firten/gpt-6.3-astra` / `xhigh` 推进恢复、字体布局、诊断、五端工具及 CI。首帧成功后才恢复逻辑和音频，耗尽退出保存并保留快照，启动探测前不因焦点清理快照；修复无效点击、iOS 延迟恢复及 Android 初始化设备丢失。恢复/输入范围经限定独立复核关闭问题，工具独立复审未见确定 P0/P1/P2，呈现统计及字体布局的复核边界见 [M16 专题](milestones/M16_RELEASE_ACCEPTANCE.md)。
  - Rust 离线 2,163 项、真实数据模式 shell/render 544 项通过；Python 工具 146 项中 145 通过 / 1 项平台跳过，打包 230 项通过。格式、Clippy、桌面/macOS 全目标、iOS/Android 开发检查、Python 编译、Shell 语法、三端预检及仓库扫描通过；本机 Kotlin 在 JDK 21 / SDK 36 下通过，CI 的 JDK 17 和原生链接尚待远端记录。verify 64 通过 / 1 既有跳过，真实存档哈希不变。
  - 未构建候选、未冻结提交和包哈希，未进行设备、性能或干净账户验收，未发布。M13–M16 平台验收保持未勾选，M15 独立最终复核仍待补。十个 CLI 线程保守累计最高 77，未见压缩事件；预算停止、交接写入失败及性能修复线程遭服务端拒绝均如实登记。临时缓存清理被自动执行策略拒绝，未绕过；缓存与证据保留，`du -sh .` 为 15G。代码交接的最终同步结果以 Git 状态为准。

* **2026-12-29 M15 Linux 与 SteamOS 实现及开发检查完成，独立复审中断**　从本地 `c5c8c5a` 开始，[专题记录](milestones/M15_LINUX_STEAMOS.md)登记 Linux AppImage/便携包独立入口、静态 ELF 与载荷审计、手柄输入模式、XDG 路径及门户错误说明。官方 Codex CLI 四个线程均固定 `firten/gpt-6.3-astra` / `xhigh`、零压缩，打包完成 70 轮，手柄预算停止 77 轮后由主代理接手；独立审查 51 轮及修复复核 21 轮均遭模型服务端 403 中断，不能记作复审通过。六项已确认问题已修复并经主代理核查及回归覆盖，仍需补独立最终复核。
  - Rust 离线 2,141 项、真实数据模式 shell/render 522 项、Python 工具 109 项和打包 225 项通过；其中 Linux 打包 23 项、手柄会话 8 项、Linux 路径 4 项。格式、Clippy、桌面/macOS 全目标、iOS/Android 开发检查、编译、Shell 语法、TUI 预检与仓库审计通过；verify 64 通过 / 1 既有跳过，真实存档摘要不变。证据位于本地 `work/out/m15-checks/`。
  - 本机无可用 Linux 原生开发环境，原生链接、真实 AppImage 工具链及桌面/SteamOS 均待测。沿用暂停候选构建与验收的要求，M13 六项、M14 两项、M15 三项平台验收保持未勾选，未发布。保留开发证据及缓存，待平台里程碑完成后再清理。上轮 M14 推送因既有代理不可用及直连超时失败，本轮代码交接时重试，最终同步结果以 Git 状态为准。

* **2026-12-29 M14 macOS 代码实现与独立复审通过，构建及验收暂停**　从已推送的 `94792a6` 开始，[专题记录](milestones/M14_MACOS_APP_DMG.md)登记原生 arm64 构建及独立 `.app`/DMG 打包入口、Bundle 与回执审计、Command 快捷键与原生退出清理。通过 Codex CLI 执行打包、桌面和独立审查三个线程，均固定 `firten/gpt-6.3-astra` / `xhigh`，未压缩，保守累计分别为 65、75、72 轮。独立审查发现的 2 项 P1、5 项 P2 均已修复并复核关闭，最终报告为本地 `work/out/m14-checks/review/closeout-report.md`；当前审查范围无尚存确定 P0/P1/P2 缺陷。
  - Rust 离线 2,121 项、真实数据模式 shell/render 502 项通过，含新增桌面 7 项；格式、Clippy、桌面及 macOS 全目标、iOS/Android 交叉检查通过。打包专项 18 项、审计入口及联通 16 项通过。Python 工具及打包完整回归、编译、Shell 语法、三端预检、macOS 入口预览与检查模式均通过。verify 64 通过 / 1 既有跳过，真实存档哈希未变，证据在本地 `work/out/m14-checks/integration/`。基线 `94792a6` 的主干 CI `52504111439` 已成功。
  - 沿用用户暂停候选构建与验收的要求，仅推进实现、合成测试和代码交接。声明部署目标为 macOS 11.0，真实 Apple Silicon、链接、签名、公证、DMG 与 Finder、Retina/Spaces 及音频恢复仍待测。M13 六项和 M14 两项平台验收保持未勾选，未发布。

* **2026-12-29 M13 代码修复与独立复审通过，后续构建及验收暂停**　[专题记录](milestones/M13_PLATFORM_CANDIDATES.md)登记 Windows 旧版发现、安全卸载器与迁移保护、Android 导出目录及恢复材料保护、零售模板摘要、iOS 构建身份、注入预期版本和 Mach-O 边界修复。首轮实现 `883d792` 已推送且主干 CI 全部通过。后续通过本机 Codex CLI 实际执行六个独立线程及同线程续接，模型均为 `firten/gpt-6.3-astra`、`xhigh`，未压缩，最高保守轮数 73。原独立复审发现的问题及修复后复核发现的问题均已关闭，最终报告为本地 `work/out/m13-checks/codex-cli-fix-review/closeout-review.md`，审查范围内无尚存确定 P0/P1/P2 缺陷。
  - 修复后离线工作区 2,114 项、真实数据 495 项、Python 93 + 184 项通过；格式、Clippy、桌面及移动交叉检查、Python 编译、Shell 语法、三端预检和仓库审计通过。verify 64 通过 / 1 跳过，真实存档哈希未变。Windows 最终联合回归 42 项通过，含 24 项 NSIS 合成安装器实测。新证据位于本地 `work/out/m13-checks/integration/`，首轮 `final/` 保留为历史记录。
  - 仓库版本保持 0.1.5。旧 0.2.0-rc1 的 Windows ZIP/NSIS 与正式签名 APK 已生成并审计，Windows 三种工作目录离屏启动通过；旧候选不含本轮修复。`883d792` 的 iOS Metal 集成测试 20 执行、0 跳过，静态库编译成功后因 `lipo` 参数顺序失败，完整 IPA 未生成。按用户最新要求，先不构建 rc2、不开展平台验收；恢复构建时再核对来源提交，规划构建号为 201。Windows 真实用户环境升级、Android 同签名隔离副本升级、iPhone/iPad 及跨端传档仍待测，任务书 M13 六项保持未勾选，未发版。

* **2026-12-28 M12 开发检查通过（`3c86ec1`）**　[逐项报告](milestones/M12_STARTUP_SAVES_BUILDS.md)和[五端任务书](release/MULTIPLATFORM_RELEASE_TASKS.md)已同步。程序按随包位置查找资源，安装版迁移旧档并持有写锁。单档和 ZIP 共用导入预检及启动恢复。三端打包入口生成本地构建清单，iOS 按唯一请求和提交核对。公开交付清单仍为空，未发版。
  - 离线工作区 2,097 项、真实数据 472 项、Python 89 + 126 项通过。桌面、iOS、Android 检查通过，verify 64 通过 / 1 跳过。离屏基准 4 项通过，标题峰值 93.1 MiB 为 WARN。清理后 `du -sh .` 为 5.1G，真实数据仅含零售系统档，证据见本地 `work/out/m12-checks/final/`。
  - **接续 M13**　先处理 NSIS 升级和卸载中的旧档、同级备份保护。0.2.0 只做预检。正式包、实际 iOS 远程构建、各端设备与跨端存读档仍待测。不得将开发样本当成签名升级基线。

* **2026-12-28 五端发行准备立项**　以 `660d7d8` 为审查基线，新增[五端发行准备任务书](release/MULTIPLATFORM_RELEASE_TASKS.md)。M12–M16 覆盖共用改造、五端交付和 SteamOS 专项验收，M17 为独立 OHOS 预研。
  - 主干 CI 第 151 次运行（`52135323653`）已通过，含 Windows、Linux、macOS 与工具审计。此结果取代下方 12 月 27 日的 Linux/macOS CI 待验证结论。审查基线对应的 iOS 独立构建、正式签名 APK 和各平台候选包实机验收仍待完成。
  - Windows 改变工作目录后找不到包内 Data 已复现。NSIS 卸载可能删除 Save 同级备份为静态检查发现的风险，需隔离复测。现有发布流程仍覆盖三端。未改代码、未发版。

> **现行架构（Wave 1 `b8a6592` 起）**：仓库已统一为 **9-crate 纯 Rust workspace**（`wolf-format` / `wolf-save` / `wolf-vm` / `wolf-render` / `wolf-audio` / `wolf-game` / `wolf-cli` / `wolf-launcher` / `wolf-shell`），原生宿主为桌面端、`android-shell/` 与 `ios-shell/`。**Godot 前端已归档下线**（备份见 `work/backup/godot-legacy-c98fc04/`，490 文件 / 16M）；下文早于 Wave 1 的 `godot/`、`crates/wolf-gdext/`、`ios-unsigned.yml`、`godot-headless` 与 10-crate 描述均为历史记录，不再代表现行代码。

* **2026-12-27 总整合收口：Godot 归档 + 静态审计修复 + 跨平台抽象层（基线 `c98fc04`，工单 `work_order_c98fc04_master_consolidation_audit_and_platform_arch.md`，Waves 1–3，未发版）**：
  - **本地备份**：`work/backup/godot-legacy-c98fc04/`（490 文件、16M，含 `MANIFEST.txt` + `README_BACKUP.txt` + `SHA256SUMS.txt`，校验 490/490 OK，已 gitignore）。
  - **Wave 1（`b8a6592`）**：`chore(wave1): archive godot legacy, unify release packaging and harden release audit`（473 files changed, +2019 / -94283）。移除 `godot/`、`crates/wolf-gdext/`、`.github/workflows/ios-unsigned.yml` 及 Godot 脚本/文档，workspace 收敛为 **9 个 crate**；7 个窗口图标迁至 `crates/wolf-shell/assets/icons/`；`ci.yml` 移除 `godot-headless`，红线更新为 `AndroidManifest.xml`（`sensorLandscape`、无竖屏）与 `ios-shell/Info.plist`（`LandscapeLeft`/`LandscapeRight`、`CADisableMinimumFrameDurationOnPhone`、无竖屏）；`tools/package-shell-android.sh` 统一为 release-only（`:app:assembleRelease`、正式签名 + `apksigner` SHA-256、拒绝 `--debug`）；`tools/package_tui.py` 与 `ios_actions.py` 重构为纯 Rust shell 三端一键入口（`windows`/`android`/`ios`/`ios-inject`/`release`）；加固 `tools/release_audit.py`、`tools/package-shell.sh`、`tools/package/ios_inject_data.py`（密钥/存档模式、PE AMD64 / ELF64 AArch64 / Mach-O arm64 校验、full iOS shell IPA glob、移除 `godot/addons/` 豁免、修复 `_scan_text_stream` 行号、流式 ZIP + `ZIP_STORED` `media.pak` + 安全临时文件）。门禁：`tools` unittest **86/86 OK**、`tools/package` unittest **106/106 OK**、`release_audit.py --repo-scan` `REPO_AUDIT_OK leaks=0`、`cargo fmt`/`clippy`/workspace tests/`aarch64-apple-ios` check 全部 exit 0。
  - **Wave 2（`45c51b8`）**：`fix(wave2): resolve static audit P1/P2/P3 across core, render, audio, shell, mobile and cli`（32 files changed, +4301 / -786）。修复覆盖：`wolf-vm`（`MAX_COMMON_SELF_EVENTS`、`O(N)` 环安全 `stop_instance`、带预算的 `LabelJump` miss 扫描）、`wolf-game`（`MAX_PATCH_BYTES` + canonical 符号链接逃逸守卫、`blocking_system_menu_active`/`save_grid_active` 校验 `COMMON_SELF_BASE`）、`wolf-save`（`INITIAL_CAP`、part1/2/5/7 精确 `ensure_fits` 除数、`rebuild` `checked_add`、`O(N)` `vardb` 合并）、`wolf-render`（定点 `compute_pass1_mask`、非有限 alpha 视为不透明、翻转包围盒 min/max、图集修剪纳入 `logical_composite_text`、按比例缩放 `synthetic_bold_offset`、8 方向 `\E` 描边、`MAX_TRACKED_GLYPH_HASHES = 16_384`）、`wolf-audio`（`#![forbid(unsafe_code)]`、`MAX_STREAM_PACKET_SAMPLES` + 截断预填充、无锁安全 `SpscRingBuffer`、零分配 `retire_voice -> Result<(), Voice>`）、`wolf-shell`（`quick_dock` 四向安全区 + `on_touch_cancel`、`input` `gesture_cancelled` + `prune_orphan_touches` + 非有限值守卫、`ui_render` toast 安全区/截断 + backlog 滚动条裁剪 `BACKLOG_SCROLLBAR_GAP=6.0` + modal 中间省略、`session` `save_grid_open` 隐藏 dock + 延迟删 `_bg_resume.sav` + 异步存档导入 worker、`save_transfer` 流式 `File+Seek` ZIP + 重叠/符号链接/膨胀比守卫 + `create_new`/fsync 原子写、`config` `sync_all` + 父目录 fsync、`android_entry` 限制 64 档刷新率、`app` Android `ControlFlow::Wait` + 缓存 `maximumFramesPerSecond` + iOS 音频按需重建、`audio_bridge` 重建时失效缓存、`flight_recorder` iOS/模拟器 UUID 脱敏 + 64 KiB 尾部读取、`lifecycle` 环境变量路径脱敏 panic 日志）、`android-shell`（`exportLock` TOCTOU、`wt`->`w` 回退、`.sav` MIME、`values-v28/themes.xml` `shortEdges`）、`wolf-launcher`（符号链接/重解析点守卫、参数白名单、禁 `current_dir` 回退、`build.rs` `PerMonitorV2` manifest）、`wolf-cli`（`--allow-bad-checksum`、严格参数解析）。门禁：`cargo fmt`/`clippy`（0 warnings）/workspace tests（0 failed）/`aarch64-apple-ios`/`aarch64-linux-android` 全部 exit 0。
  - **Wave 3（`8e25fd9`）**：`refactor(wave3): add platform traits, cross-platform rfd/gilrs and Linux/macOS CI`（20 files changed, +1675 / -556）。新增 `crates/wolf-shell/src/platform/`（`mod.rs`、`desktop.rs`、`windows.rs`、`macos.rs`、`linux.rs`、`mobile.rs`、`android.rs`、`ios.rs`），接入 `config.rs`、`font_loader.rs`、`perf_stats.rs`、`frame_pacing.rs`、`session.rs`、`app.rs`；引入仅桌面端依赖 `rfd = "0.17"`（`default-features = false, features = ["xdg-portal"]`）与 `gilrs = "0.11"`（`cargo tree` 校验零泄漏至 Android/iOS）；以零 `unsafe` 跨平台实现（`GamepadPoller` trait）替代 `platform_dialog.rs`（`comdlg32`）与 `gamepad.rs`（`XInput`）；`.github/workflows/ci.yml` 新增 `linux-check`（`ubuntu-latest`，不含 `libgtk-3-dev`）与 `macos-check`（`macos-latest`）。门禁：`cargo fmt`/`clippy`（0 warnings）/workspace tests（0 failed）/`aarch64-apple-ios`/`aarch64-linux-android` 全部 exit 0。
  - **数据基线与待外部验证项**：`work/Data/Save/` 核验为干净零售 `System.sav`（`aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`）。仅剩外部验证：macOS/Linux CI runner 实跑（`linux-check`、`macos-check`、`ios-shell-unsigned`）及 iPhone/Android/Steam Deck 真机测试。

* **2026-12-27 iOS 实测修复、审计加固与跨端触控/长按快进升级（基于 `c318dd5a` 工单，Wave 1–3，未发版）**：
  按工单完成 Wave 1–3 全部改造（零新增依赖、六大核心引擎契约零改动、`wolf-render` `#![forbid(unsafe_code)]` 与 `wolf-shell` `#![deny(unsafe_code)]` 保持、`AVAudioSessionCategoryAmbient` / ProMotion `60/80/120` 禁 `90` / `Payload/*.app/Data/` 策略不变）：① **Wave 1（后台防杀 + 坐标自愈 + 音频/Icons/链接）**：`app.rs` `WindowEvent::RedrawRequested` / `Resized` 与 `resume_ios_existing_surface` 增加 `mobile_host` 挂起/暂停门控防后台提交 Metal 命令与抖动；`wolf_render::window_surface_size` 统一 iOS 取 `outer_size()` 回退 `inner_size()`（`Renderer::new`/`attach_surface`/`resumed`/`Resized`/`ScaleFactorChanged` 及 `Touch` 前尺寸自愈守卫）消除冷启/旋转坐标偏移并屏蔽 iOS 桌面图标解码；`AppIcon.appiconset/Contents.json` 改为 Xcode 14+ `universal/ios 1024x1024` 单槽；`mobile_host.rs` 在 `notify_audio_interruption(false, true)` 与 `request_resume_after_interruption()` 置位 `audio_route_needs_restart` 且 `DID_BECOME_ACTIVE` 保留 `ShouldResume == NO` 语义；`WolfIosHostBridge.m` 补 `AVAudioSession` 错误日志与重试标记、仅 `shouldResume` 时重启会话、`MediaServicesWereReset` 派发主队列；`ios-shell/project.yml` 补 `IOSurface.framework`、清理重复 `-framework` 项、`TARGETED_DEVICE_FAMILY="1,2"`、`Release` `ONLY_ACTIVE_ARCH=NO`；`Info.plist` 补 `UIRequiredDeviceCapabilities`（`arm64`/`metal`）与 `$(IPHONEOS_DEPLOYMENT_TARGET)`。② **Wave 2（稳定性/功耗/审计闭环）**：移除 `ios_entry.rs` 启动前过早 `apply_ios_target_fps(60)`，`ios_display.rs` 加 `isMainThread` 校验、释放 `WolfShellDisplayLinkTarget` 多余 `+1` 引用并新增 `set_ios_display_link_paused` 联动挂起/恢复；`WolfIosFilePicker.mm` 改 `asCopy:YES`、缩短临时名为 `ImoutoLife-import-<UUID>[.zip|.sav]`、修复看门狗完成取消与 `dismiss`、对齐 `WolfKeyWindowFallback()` 并移除废弃回调；`main.m` 显式调用 `[WolfIosHostBridge prepareHostIntegration]` 移除 `+load`、`WolfIosHostBridge.m` 锁定 `rootViewController.class`/`WinitUIViewController` 绝不 swizzle 基类、`safeAreaInsetsDidChange` 仅 `self == self.window` 派发并优先 `window.screen.scale`、`policyTimer` 上限 20 次并在进后台立即停用；`Renderer::wait_idle()` 返回 `Result<(), RenderError>`（新增 `RenderError::WaitIdle`）并上报 `flight_recorder`、`acquire_frame()` 调和后同步 `ui_text` 与 `game_hidpi_text` 视口；`session.rs` `platform_config_dir()` 在 iOS 返回 `None`、`app.rs` `record_current_window_rect()` 对 `IS_MOBILE` 早退；`release_audit.py` 新增单架构/Fat Mach-O arm64 校验、`CFBundleIcons`（或 `CFBundleIconName`+`Assets.car`）校验、全量 `--platform ios` IPA 审计、非 `ios-shell` 拦截 `ImoutoLife-*-shell-ios-arm64-unsigned*.ipa` 与 `casefold()` 路径校验；`package-shell-ios.sh` 去冗余 `LIBRARY_SEARCH_PATHS`、校验 `--lib` 文件名并流式写入 IPA；`ios_inject_data.py` 复用 Android 排除桌面大字体清单；`ios-shell-unsigned.yml` 移除未使用 `clippy, rustfmt` 并拆分宿主机与 iOS 缓存键。③ **Wave 3（跨端交互升级）**：`Game` 新增 `transition_active()` 与 `dialogue_or_transition_active()`；`input.rs`/`app.rs` 新增移动端语境感知单指双击返回（`300 ms` / `48 px`、`DoubleTapCancel`，保留 `TwoFingerCancel`、PC 端不变、严格屏蔽对话/转场/选项/根标题/覆盖层/长按与 QuickDock）；三端长按快进覆盖对话与转场（移动端 `update_touch_hold` 升级至 `dialogue_or_transition_active`，PC 端新增对称 `update_mouse_hold` 左键静止 380 ms 激活快进、普通场景绝不误触）。门禁：`cargo fmt --all -- --check`、桌面/`clippy --workspace --all-targets -- -D warnings`、iOS `cargo check` 与 `clippy -p wolf-shell --lib --target aarch64-apple-ios -- -D warnings`、隔离离线 `cargo test --workspace --no-fail-fast`（**160 套件 2,048 passed / 0 failed**）、`wolf-cli verify`（PASS 64 / 1 SKIP）、Python `tools`（**90/90**）与 `tools/package`（**123/123**，`PYTHONUTF8=1`）、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 仅零售 `System.sav`（`aaf62fc5…`）。清理后 `du -sh .` = **4.9G**。未跑 ImoutoBench、未建 tag / Release；待推 GitHub Actions `ios-shell-unsigned` 与 iPhone 真机实测。

* **2026-12-27 iOS 启壳宿主隐患收口 + 静态库链接补齐 + dry-run CI 修复（基于 `f24371af` 后续加固，未发版）**：
  ① `WolfIosHostBridge.m` 删除 `UIViewController` 基类三项外观全局 swizzle（避免 `UIDocumentPickerViewController` 状态栏/手势被污染），只对 `WinitUIViewController` 定点 `class_replaceMethod`；0.5s `policyTimer` 在挂钩与窗口就绪后自停、`DidEnterBackground` invalidate 置空。② `project.yml` 按 `rustc --print native-static-libs` 实测补齐 `AVFAudio.framework`、`CoreFoundation.framework` 与 `-liconv`/`-lobjc`（`.a` 不携带 `#[link]` 参数，漏 `AVFAudio`/`-liconv` 会链接失败）。③ `build-shell-ios.sh --dry-run` 改为缺 `aarch64-apple-ios` target 时零副作用打印计划并 exit 0，修复 `ubuntu-latest` `CI / tooling-and-audit` 单测红灯并加 stub `rustup` 回归测试（`b1abc9c` 主仓 `CI` 已全绿）；brew 加 `HOMEBREW_NO_AUTO_UPDATE=1`。④ 首轮 `ios-shell-unsigned`（run `52103263221`）Metal `wolf-render` 测试已在 macOS 真 Metal GPU 全绿（0 skip），但 `cargo build --lib` 连带链接 `cdylib` `libwolf_shell.dylib` 因缺宿主 `wolf_ios_*_picker` 符号失败；改为 `cargo rustc --crate-type staticlib` 只产 `libwolf_shell.a` 后，**第二轮 run `52104766653`（`5fcdb1e`）在 `macos-15`（Xcode 16.4）全链路 `completed success`**：Metal 121 项测试全绿、`libwolf_shell.a`（17.75 MB）构建、`xcodebuild` `-force_load` 链接 `BUILD SUCCEEDED`、IPA 审计 `RELEASE_AUDIT_OK` 并上传 Actions-only artifact。已下载复核本地 `work/out/ios-actions/ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa`（4,581,314 B，sha256 `d00f6ea8…`，arm64 `MH_EXECUTE`、权限 `0o100755`、零 `Data/`、`llvm-nm` 确认 Rust 入口符号已链入）。非阻塞警告仅 AppIcon 小尺寸图标缺失、`didPickDocumentAtURL:` 废弃标记与重复 `-l` 忽略提示。iPhone 真机运行/传档/音频/安全区/ProMotion 仍待实机验收。已用该 CI 壳 IPA 注入 `work/Data` 干净暂存（`stage-ios` + `clean-data` + 零售 `System.sav` + `NotoSansCJKsc-Bold.otf`）产出本地可签名全量 IPA `work/out/dist/ios-shell-full/0.1.5/ImoutoLife-0.1.5-shell-ios-arm64-full.ipa`（95,292,669 B，sha256 `230917bf1f68647d1f17f890009debd8d73041d06a91d7b6df97cf9bd4559b6a` + LF `SHA256SUMS.txt`），壳可执行文件哈希不变、`media.pak` stored 未压缩、`Data/Save/` 仅零售 `System.sav`、TUI `verify_many` 与独立复核全过（未上传、未挂 Release）；顺手修 `write_ios_checksums` Windows CRLF 问题为 LF。Python `tools` 86/86、`tools/package` 122/122、`bash -n`/YAML/repo 审计通过；`work/Data/Save/` 仅零售 `System.sav`（`aaf62fc5…`）；`du -sh .` = **4.9G**。未建 tag / Release。

* **2026-12-27 纯 Rust + Metal iOS 启壳（基于 `5d7613be` 工单，WO-IOS-01..06，未发版）**：
  完成全部 6 项任务（`staticlib` + `wgpu` Metal + 极薄 `ios-shell/` XcodeGen 宿主 iOS 15.0+ arm64 `com.inusuku.imoutolife`；零新增/升级依赖，六大引擎契约、`wolf-render` `forbid(unsafe_code)`、`wolf-shell` `deny(unsafe_code)`、ProMotion `60/80/120` 默认 60 禁 90/禁忙等、`Payload/*.app/Data/`、仅 engine-only unsigned CI IPA 红线全守）：① `wolf-render` 新增 `wait_idle()`（2s poll 排空）与 `reconfigure_surface()`，锁定 `Bgra8Unorm` 非 sRGB 优先/latency=2/`AutoVsync`/`WOLF_RENDER_BACKEND=metal` 严格单候选，`metal_contract.rs` 5 项真实 GPU 测试覆盖 4 WGSL 与 Pass 2.5。② `wolf-shell` 新增零 `unsafe` `mobile_host.rs` 统一安全区/音频中断/选择器队列/`app_suspended`/内存警告（`android_entry` 重导出兼容），`ios_entry.rs` 导出 `wolf_shell_ios_main()`（`winit` 拥有 `UIApplicationMain`）与 5 个 `wolf_ios_*` 回调；`data_root=<bundle>/Data` 零解压、`~/Documents/Save` 只种子不覆盖 `System.sav`、配置/崩溃日志入 `Library/Application Support/ImoutoLife`，初始化与重载均 `set_title_quit_enabled(!ios)`；iOS 后台挂起保持 surface 挂载但 `rendering_suspended` 停止一切提交 + `wait_idle` + 落盘，回前台 `reconfigure_surface` + 重放 ProMotion 档位 + 音频流恢复；标题导入导出双端共用 SAF 校验/原子解包/Toast，iOS 走 `UIDocumentPicker`（导入 `asCopy:NO` 免污染 Inbox，临时文件入 `NSTemporaryDirectory()` 全路径清理）；`WindowExtIOS` 横屏/隐藏 Home 条/`ScreenEdge::ALL` 防误触；补 CoreText PingFang 字体回退与 `task_info(TASK_VM_INFO)` `phys_footprint` 内存统计。③ `ios-shell/`（`project.yml`/`Info.plist`/`main.m`/`WolfIosHostBridge`/`WolfIosFilePicker.mm`/无 alpha 1024 图标，`+load` 不碰 `sharedApplication`、`.ambient` 会话遵守静音键）+ `tools/build-shell-ios.sh` + `tools/package-shell-ios.sh` + `.github/workflows/ios-shell-unsigned.yml`（`macos-15` 先跑 Metal `wolf-render` 测试再出无签名 IPA，保留旧 Godot `ios-unsigned.yml`）+ `release_audit.py --platform ios-shell` + `ios_actions.py --flavor ios-shell`（含 `--inject-data-dir`）+ `package_tui.py` `ios-shell` profile/高级菜单 `8`。门禁：fmt、桌面/`windows-subsystem`/iOS 交叉/Android 交叉四路 clippy `-D warnings` 全过；隔离离线 `cargo test --workspace --no-fail-fast` **exit 0（2039 passed / 0 failed）**；默认实数据 `passed=2029 failed=10` 均为未改动的 `wolf-game`/`wolf-save` 既有缺 `SaveData01.sav`（8）与长期记录存档差异（2），`wolf-shell`/`wolf-render` 0 失败；`wolf-cli verify` 64 PASS / 1 SKIP；Python `tools` 86/86、`tools/package` 122/122（`PYTHONUTF8=1`）、`release_audit --repo-scan` `leaks=0` 全过；本机离线 E2E（壳 IPA → `ios_inject_data.py` 注入真实 `media.pak`+`System.sav` → TUI 精确审计）通过且权限位/哈希保持；本机探针证实 `release-dist` `strip="symbols"` 下 `staticlib` C 导出符号仍为全局 `T` 符号。`work/Data/Save/` 仅零售 `System.sav`（`aaf62fc5…`）。未做 macOS runner Metal 实测/Xcode 真实链接与 iPhone 真机验收（待用户跑 `workflow_dispatch` 并实机核对）；未跑 ImoutoBench、未建 tag / Release。清理后 `du -sh .` = **4.8G**。详见 `docs/IOS_METAL_SHELL.md` 与 `docs/milestones/M11_IOS_RUST_METAL_SHELL.md`。

* **2026-12-27 QuickDock 门控与安全区 + 发行加固 + Pass 2.5 游戏文本高清渲染 + 全平台高帧率（基于 `d707b8a3` 工单，未发版）**：
  按工单 Wave 1–3 完成 11 项任务（零新增依赖、`wolf-render` `forbid(unsafe_code)` 与 `wolf-shell` `deny(unsafe_code)`、六大契约不动）：① `Game::blocking_system_menu_active()` + `sync_quick_dock_state` 屏蔽标题页/存档/系统子菜单误显 QuickDock（普通对话保留），QuickDock 四向安全区与左滑 `[0, left_inset+32]` 避让；`package-shell.sh` 强制 `WOLF_REQUIRE_WIN32_RES=1`、`release_audit` 跨平台禁 `SaveData*.sav` 与 `windows-archive` 载荷/清单全量覆盖、Android 打包拒绝 `--ks-pass` 改用环境变量或 `--ks-pass-file`、CI Godot 4.7.2 下载固定 SHA-256 `731980f9…`。② `wolf-render` 新增 **Pass 2.5**（Blit 后、EyeCare 前，物理分辨率游戏文本 + 视口 scissor），`MAX_SIZE_PX=512`、描边 `round().max(1.0)`，带转场/覆盖层/高 Z 精灵或 SDF 遮挡/`scale<=1`/抓帧完整回 Pass 1 守卫，`freeze()` 与 `capture_rgba` 合成补偿不丢字，`wolf-render/tests/hidpi_game_text.rs` GPU 测试全过。③ `frame_pacing.rs` 统一档位模型与默认策略（PC 默认最高 120、Android/iOS 默认 60；Android LTPO 无 90；iOS 仅 `60/80/120` 绝不 90），CLI `--fps-tier 60/high` 与 ImoutoBench `--config-dir` 旧 `fps_tier=high` 锁 60 Hz；`app.rs` 逻辑固定 60 Hz 与 `render_only` 高刷呈现解耦、桌面高刷 spin 夹紧、移动端零忙等，PC 显示器切换动态夹紧并保留偏好；Android `supportedModes` 上报 + `Surface.setFrameRate`/`preferredDisplayModeId` JNI 落地；iOS 新增 `ios_display.rs` 与 `docs/IOS_METAL_SHELL.md`（`CADisableMinimumFrameDurationOnPhone` 与禁 `spin_until` 约定）；快捷设置扩为 **6 行**新增「帧率上限」并与 F5/W 同步。门禁：fmt、桌面/`windows-subsystem`/Android clippy `-D warnings`、iOS `cargo check`、Kotlin 编译与 `javap` 签名核对、隔离离线 `cargo test --workspace --no-fail-fast` 全绿、`wolf-cli verify` 64/1 SKIP、`tools` 71/71 与 `tools/package` 112/112（`PYTHONUTF8=1`）、`release_audit --repo-scan` `leaks=0` 全过；默认实数据测试仍剩 11 项既有缺 `SaveData01.sav` 夹具/存档差异（非回归），`work/Data/Save/` 仅零售 `System.sav`（`aaf62fc5…`）。未做 Android/iOS/高刷实屏真机验证；未跑 ImoutoBench、未建 tag / Release。清理后 `du -sh .` = **4.8G**。详见 `docs/milestones/M10_QUICKDOCK_HIDPI_HFR.md`。

* **2026-12-26 Windows 60 Hz 帧步进优化 + 标题读档三按钮弹窗 + Android 前哨加固与 Debug APK 出包（`2b11c46` / `5979697` / `09548d6`，未发版）**：
  按工单 `work_order_ilm_pc_pacing_and_android_prep.md` 分 3 Wave 提交（零新增依赖，守住六大契约、`#![forbid(unsafe_code)]` 与零售 `System.sav` `aaf62fc5…`）：① **Wave 1（`2b11c46`，`WO-PC-PACE-01`）**：新增 `frame_pacing.rs`（Windows `winmm` 1 ms 定时器 RAII 守卫 + `WOLF_PACE_SPIN_US` 默认 `1800 µs` 提前唤醒短自旋，仅桌面 60 Hz 非节能态生效），`TextRenderer::trim_if_dirty()` / `Renderer::trim_text_atlas_if_dirty()` 跳过无新字形的 240 帧周期性修剪，并增 `WOLF_FRAME_LATENCY`（`1..=3`，默认 `2`）；② **Wave 2（`5979697`，`WO-UI-07`）**：标题读档页点击/确认已有存档槽弹出 `ModalKind::TitleLoadSlot`（`读取存档 / 删除存档 / 取消`，默认焦点 `取消`）与二次确认 `ConfirmDeleteSave`（`是 / 否`，默认焦点 `否`），仅删 `SaveData{slot:02}.sav` 并刷新摘要缓存（实测 `Lolita.ttf` 缺 `删`，靠系统 CJK 懒回退显示，离屏验收截图 `work/out/title_load_modal_09548d6.png`）；③ **Wave 3（`09548d6`，`WO-AND-01..04` + APK 修复）**：`MainActivity.kt` 接 `OnBackPressedCallback`、`onTrimMemory`/`onLowMemory`、`FLAG_KEEP_SCREEN_ON`，`app.rs` 加 80 ms 返回去重并消费裁剪信号，`MOBILE_LOW_MEMORY_CACHE_BYTES` 降至 `32 MiB`、`MOBILE_LOW_MEMORY_MAX_PAGES` 提至 `24`；修复 `build.gradle.kts` `ignoreAssetsPattern` 以打入 `.staging_stamp` 及 `release_audit.py` 白名单放行 AndroidX `res/drawable/test_level_drawable.xml`。全仓门禁全绿；新便携包 `work/out/dist/shell/0.2.0-dev-09548d6/`（`Imouto Life.exe` 8.71 MB，sha256 `255e00fa…`，`RELEASE_AUDIT_OK`，Release `bench-shell` 5 场景全 **`PASS`** / 0 尖刺 / 60.00 FPS / PNG SHA-256 不变）；Android Debug APK `work/out/dist/shell-android/0.2.0-dev-09548d6/ImoutoLife-0.1.5-shell-android-arm64.apk`（207.59 MiB，sha256 `355ece34…`，JDK 21 构建、`media.pak` stored、`RELEASE_AUDIT_OK`）。常规清理后 `du -sh .` = **4.8G**。未跑 ImoutoBench、未建 tag / Release。

* **2026-12-26 实机三项回归根治：AP 行动力条 `z=230` 交错绘制 + 恢复 24 页图集上限消除过场丢差分 + S3b 实机内存暴降 ~122 MiB（`9bbdf07`，未发版）**：
  针对实机反馈的 3 项问题完成定位与根治（保持 `#![forbid(unsafe_code)]`、六大引擎契约与零新增外部依赖）：① **行动力条消失根治**（`wolf-render/src/renderer.rs`、`wolf-shell/src/render_bridge.rs`）：新增 `Renderer::set_logical_sdf_at_z(z, batches)` 与 `DrawOp::SdfLayer`，将 Pass 1 `logical_sdf` 纳入 `plan_paged_scene` 按 `z = 230` 交错绘制（同 Z 顺序严格对齐 Godot `SpriteBatch < SdfLayer < TextLayer`），彻底移除 `render_bridge.rs` 中误杀对话/选项/互动/恶作剧的 `!game.save_grid_open() && !game.in_submenu()` 门控；实景离屏截图确认互动选项与深夜互动顶栏 AP 条完整显示、游戏内存档页自然被半透明顶栏遮挡零穿层；② **恶作剧过场先出底图、1–2 s 后差分才覆盖**：`RenderBridge::ATLAS_MAX_PAGES` 由 `16` 恢复为 `24`（懒分配不增稳态页数），消除恶作剧稳态 13 页在切过场瞬间叠加新图层超过 14 非固定页触发 `AtlasMissReason::Full` 丢弃高 Z 差分；③ **S3b 内存暴增根治**（`wolf-game/src/{paged_atlas,assets,game}.rs`、`wolf-shell/src/session.rs`）：`PagedAtlas::pack_miss` 将半页以上大图（`w > page_size/2 && h > page_size/2`，如恶作剧 8 张 `540×540`）直接划为精确尺寸 `dedicated` 页（`1.11 MiB` 替代 `4.00 MiB`，上传即 `drop_pixels()`）；`Assets` 修复 `texture_size` 改为零像素解码读 PNG/WebP/`WOLFDLT1` 文件头、`load_for_atlas` 缓存命中亦执行 `evict_non_base`、`alpha_bounds_in` 扫描未缓存图后不滞留、`WOLFDLT1` 深度 1–3 跨场景祖先通过局部 `TransientAncestors` 零滞留，并将 `DESKTOP_ASSET_CACHE_BYTES` 调至 `32 MiB`。实测打包态 `media.pak` OS Working Set（`K32GetProcessMemoryInfo`）：S3b 瞬时峰值 **`281.36 → 159.48 MiB`**（**-121.88 MiB / -43.3%**），稳态 **`258.54 → 163.61 MiB`**（**-94.93 MiB / -36.7%**），S2→S3b 瞬时增量 `+94.99 → +37.81 MiB`（`-60.2%`），`gpu_atlas` `44.61 → 21.51 MiB`，`asset_cache` `42.42 → 21.38 MiB`，`cpu_atlas` 瞬时峰值 `26.00 → 2.00 MiB`。全仓门禁（fmt、三路 clippy、并行 `cargo test --workspace --no-fail-fast`、实数据 `wolf-shell` 260/260 & `wolf-render` 107/107、`release_audit --repo-scan` `leaks=0`）全绿。复用无损差分树构建便携包 `work/out/dist/shell/0.2.0-dev-9bbdf07/`：`Imouto Life.exe` = **8.70 MB / 8.29 MiB**（sha256 `3c91f0dd524967e8ceac83f101249b55b3f41f902d192f762e6639966835a336`），zip sha256 `7be87a25…`，`RELEASE_AUDIT_OK files=23 bytes=175212855 archives=1 hashed=1`；Release `bench-shell.py --capture --strict` 5 场景全 **`PASS`**（`title_120f` 78.9 MiB / Avg `10 µs`、`day1_900f` 116.0 MiB / Avg `45 µs`、1% Low 60.00 FPS / 0 尖刺，5 张 PNG 逐字节 SHA-256 不变）。未跑 ImoutoBench、未创建 tag / Release。

* **2026-12-26 CI 并发修复 + S3b 图集/音频/辅助缓存内存压降 + 22 项 P2 静态加固（`271a97d` / `8b78f51` / `89f0209` / `b554a47`，基于 `bc38db7`，未发版）**：
  按工单 `work_order_bc38db78_ci_s3b_ram_and_p2_hardening.md` 分 4 个 Wave 并行落地并逐波提交（零新增外部依赖，保持 `#![forbid(unsafe_code)]`、六大引擎契约、Windows x64 纯 OpenGL 后端不变）：① **Wave 0（`271a97d`，`WO-CI-01`）**：`wolf-audio/src/stream.rs` 为后台解码线程引入实例级 `Arc<AtomicBool>` 退出句柄（保留公开 `active_decoder_threads()` API 不变），消除与 `engine.rs` 并行运行时的全局计数器归零竞态，等待超时放宽至 2 s、推进墙钟夹紧阈值放宽至 500 ms，并行 `cargo test -q -p wolf-audio --lib` **10/10 全绿**；② **Wave 1（`8b78f51`，`WO-MEM-02/03`）**：`RenderBridge::ATLAS_MAX_PAGES` 收紧为 `16`、`PagedAtlas` 降空闲页回收门槛（`8` 页 / `300` 帧）并对已上传非 `pinned` 共享页连续 `120` 帧无新打包自动封口并 `drop_pixels()`、`scratch_pixels` 峰值回缩至 `<= 4 MiB`；`Atlas` 追踪局部脏行 `dirty_rows` 与 `Renderer::set_atlas_page_rows` 同尺寸局部 `write_texture` 上传；`RenderBridge` 每 `240` 帧低频定时触发 `trim_text_atlas()`；`Renderer::frozen` 连续 `60` 帧未用或 `detach_surface()` 时自动释放；`--log-perf` 每 300 帧输出 `perf-mem:` 内存分项打点；S3b 60s（`SaveData02.sav` + 30 周期 `s3b_loop`）实测 `cpu_atlas` 由 **`29.00 MiB → 2.00 MiB`**（**-27.00 MiB / -93.1%**）、`scratch_cap` 由 **`4.50 MiB → 4.00 MiB`**、`live_gpu_pages = 13`（`44.61 MiB`）、`asset_cache = 21.54 MiB`、未触发 `lazy fallback font loaded`（`missing_glyphs = 0`）、0 尖刺；③ **Wave 2（`89f0209`，`WO-MEM-05`）**：`StreamOrigin::from_bytes` 一次性归一化非标 PCM WAV 消除循环 `reopen()` 重复拷贝；实测挂载真实加载器的 S3b `se_cache_bytes = 2.04 MiB`（11 条，`< 4 MiB`），按工单保留 `se_cache_stats` 打点不做 `i16` 改动；`BacklogState::close()` 清空并归还 `entries` 堆容量，`Game::frame` 退出存档界面自动调用 `SaveSummaryCache::clear_parsed_saves()` 释放完整 `SaveFile` 保留轻量摘要；④ **Wave 3（`b554a47`，`WO-STAT-01..03`）**：3 路并行收口全部 22 项 P2 静态加固（`SA-01..09`、`SB-01..08`、`SC-01..05`）并顺手清理 `wolf-cli`/`gbk`/`media_pack` 最后 5 处非测试 `.unwrap()/.expect()`，全仓非测试 Rust 静态扫描达成 **0 处裸 `.unwrap()` / 0 处 `.expect()`**。全仓门禁：`cargo fmt --all -- --check`、全仓/`windows-subsystem`/Android `aarch64-linux-android` `clippy -D warnings`、并行 `cargo test --workspace --no-fail-fast`、隔离离线单线程全量单测、实数据核心回归（`wolf-shell` 260/260、`wolf-render`、`wolf-audio`、`wolf-game` 文本/气球）、`wolf-cli verify`（64 PASS / 1 SKIP）、`build-godot.sh` + `smoke-godot.sh`（27 套含 `BacklogOverlay.gd`）、Python 工具单测与 `release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/System.sav` 保持零售基线（`aaf62fc5…`）。复用无损差分树重建便携包（因旧目录存在运行中 `Imouto Life.exe` PID `30240`，备份存档后输出至 `work/out/dist/shell/0.2.0-dev-b554a47/`）：`Imouto Life.exe` = **8.69 MB / 8.29 MiB**（sha256 `641057b7ada1cb1a26983e1c2806c7587ab8584621ac9ac81c31a276aaecc1f9`），`Data/media.pak` = 69,887,520 B（sha256 `82941676…`），zip = 80,729,503 B（sha256 `83fc5f654d834667f82984db933894f8e44f4ea4161b72f702a14479f0ac4b99`），`RELEASE_AUDIT_OK files=23 bytes=175205549 archives=1 hashed=1`。Release `bench-shell.py --capture --strict` 5 场景全 **`PASS`**（`title_120f` **78.9 MiB**、`day1_900f` **115.9 MiB**、`idle_throttle_240f` 78.5 MiB、`eyecare_night_120f` 81.2 MiB、`touch_dock_120f` 79.1 MiB；全场景 1% Low **60.00 FPS** / 0 尖刺；5 张离屏 PNG 与 `bc38db78` 逐字节 SHA-256 100% 一致）。常规清理后 `du -sh .` = **3.3G**。未跑 ImoutoBench、未创建/推送 `v*` tag、未发 Release。

* **2026-12-26 S3b 桌面内存压降 + 桌面 UI / 弹窗 / 任务栏图标对齐 Godot（`555d420` / `80eafbb`，基于 `930a84b`，未发版）**：
  按工单 `work_order_930a84b_s3b_ram_and_ui_parity.md` 分两波并行落地全部 7 项任务（零新增外部依赖，保持 `#![forbid(unsafe_code)]`、六大引擎契约、Windows x64 纯 OpenGL 后端与 `DEFAULT_CACHE_BYTES=256 MiB` 库默认值不变）：① **`WO-MEM-01`（`555d420` + `80eafbb`）**：`wolf-game` 新增 `DESKTOP_ASSET_CACHE_BYTES = 64 MiB` 与 `Game::apply_desktop_memory_profile()`，`wolf-shell/src/session.rs` 在 `open_with_media_and_audio_pack` 与 `reload_after_save_transfer` 按平台自动应用 64 MiB（桌面）/ 96 MiB（移动端）预算，并支持 `WOLF_ASSET_CACHE_MB`（`16..=512` 自动夹紧）；S3b 等价压测（140.1 MiB 历史场景 + 56.8 MiB 活跃工作集，300 帧稳态循环）解码缓存由 `196.9 MiB` 压降至 `63.5 MiB`（**-133.4 MiB**）、稳态 `avg 2 µs / p99 2 µs / max 4 µs`、0 尖刺 / 0 抖动；② **`WO-UI-01`–`03`**：在 `ui_state.rs`/`ui_render.rs`/`render_bridge.rs`/`session.rs`/`app.rs` 补齐存档/读取页右侧「烦请注意」6 行说明面板（`716,96,276,216`）、移除底部多余胶囊提示条与卧室右上角「返回标题」浮动按钮、标题读取页改为并排直角「导入」（`800,330,90,70`）/「导出」（`898,330,90,70`），游戏内保存页按 `SAVE_NOTICE_Z = 99990` 经图集绘制零售 `Picture/endbutton.png` 到 `892,330,90,70`（无素材回退直角「结束」按钮）并触发返回标题确认框；`UiOverlayFrame` 新增 `chrome_layer` 置于 `base_layer` 之前，确保弹窗遮罩干净压暗背景与提示面板且零文本穿层；③ **`WO-UI-04` 核查**：确认 `wolf-render::text`（`Metrics::new(size, size * 1.25)`）与 `layered_text_from_quad` 无字号/基线偏差，对比图 3 右侧视觉差异源于 `baf8768` 桌面默认使用 772 KB `Data/Lolita.ttf`（20 px `ascent=21/descent=7` vs `msyhbd.ttc` `ascent=22/descent=6`）与截图称号长度不同（17 字 vs 14 字），按工单不魔改；④ **`WO-UI-05`**：`make_windows_icon.py` 从 `icon_windows.png` 生成 48×48 单色 `godot/icon_taskbar_48.png`（5,058 B、`max_rgb_spread=0`），`window_polish.rs::taskbar_icon_png_bytes()` 切换为单色黑白图标同时保留窗口标题栏彩色小图标，补像素单色断言测试；⑤ **`WO-UI-06`**：模态弹窗统一对齐 Godot `_ModalLayer`（直角 `0.0`、移除标题分割线、取消白底黑字改为深灰底+2 px 亮白框+白字），`OverwriteSave` 扩展为 3 按钮 `["保存到此槽", "读取此存档", "取消"]`（标题 `存档槽 {slot}`、正文 `该槽位已有存档。`、默认焦点 `2`「取消」，中键接入 `game.request_load`），`ConfirmReturnToTitle` 改为 `返回标题画面？` / `未保存的进度将会丢失。` / `["是", "否"]` / 默认焦点 `1`「否」；⑥ `wolf-render` 新增无头 `Renderer::capture_rgba_with_ui()`（含单测）以全 GPU 合成校验 5 张实机 UI 截图并全部目视通过。全仓门禁：`cargo fmt --all -- --check`、全仓/`windows-subsystem`/Android `aarch64-linux-android` `clippy -D warnings`、离线 `cargo test -q --workspace -- --test-threads=1`、实数据 `wolf-shell`（255/255）、`wolf-render`（102/102）、`wolf-cli verify`（64 PASS / 1 SKIP）、`tools/package` Python 110/110、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/System.sav` 保持零售基线（`aaf62fc5…`）。复用无损差分树重建便携包 `work/out/dist/shell/0.2.0-dev/ImoutoLife-0.2.0-dev-shell-windows-amd64/Imouto Life.exe`（8.68 MB / 8.28 MiB，sha256 `36b5afa1e46105516a11d4b7986c8c4b34e7cfb25cfa159ad9f4de511f1489d3`，zip sha256 `57bfb512…`，`RELEASE_AUDIT_OK files=24 bytes=254736296 archives=1 hashed=1`）：Release `bench-shell.py --capture --strict` 5 场景全 **`PASS`**（`title_120f` **78.5 MiB**、`day1_900f` **121.7 → 116.3 MiB**、全场景 1% Low **60.00 FPS** / 0 尖刺，5 张离屏 PNG 逐字节 SHA-256 100% 不变）。常规清理后 `du -sh .` = **3.3G**。未跑 ImoutoBench、未创建/推送 `v*` tag、未发 Release。

* **2026-12-26 运行稳定性全量加固（Wave 1–3：`WO-STAB-01..07`）+ 图集 CPU 缓冲按行按需增长（`d80d0cc` / `9f94e85` / `4d87921` / `2cf1860` / `f972bbd` / `b556539`，未发版）**：
  基于 `883d665` 按波次并行完成全部 12 项 P1 + 17 项 P2 稳定性加固与补充图集内存优化（零新增外部依赖，保持 `#![forbid(unsafe_code)]`、六大引擎契约、Windows x64 纯 OpenGL 后端与桌面默认 16 页 / 256 MiB 口径不变）：① **预存基线收口（`d80d0cc`）**：合入 `RenderError::BackendNotCompiled`、音频 RT `scratch` 切片、`package-shell-android.sh` 与 `release_audit.py` 大小写无关 `assets/data/save/` 校验；② **Wave 1（`9f94e85`，`WO-STAB-01`/`03`/`04`/`05`）**：`savegame::apply` 统一清 `reset_raid_hud_state` / `text_cache` / `map_requests` 与 Unix 父目录尽力 `sync_all()`；`wolf-render` 新增 `RenderError::DeviceLost` 及入口守卫、Surface 尺寸 `1..=max_texture_dimension_2d` 限幅与 `Validation`/`Outdated|Lost` 诊断重查、`ui_text`/实例溢出错计数与限频日志、`EyeCareMode::Custom` / `SdfPrimitive` 非有限值过滤、`TextRenderer` 字体热切换重建 `SwashCache`/`TextAtlas` 及 `trim()` 释放高水位 `layer_glyphs`；`wolf-audio` `MAX_CONSECUTIVE_NON_PROGRESS=256` 防解码死循环、`ResetRequired` 补 `decoder.reset()`、输出 `4_000..=384_000 Hz` / `1..=8 ch` 校验、`StreamVoiceSource::advance` 步进上限、cpal `error_callback` 零 `eprintln!` 与路由重建支持、混音器 `NaN` 阻断；③ **Wave 2（`4d87921`，`WO-STAB-02`/`06` + `883d665` 小修）**：`dxarchive` v8/v6 强校验 `MAX_ENTRY_BYTES=256 MiB` 与安全膨胀比上限（实机 VER6 `Data.wolf` 1,361/1,361 通过）；`PagedAtlas`/`Assets`/`Game` 暴露运行时限额与移动端低内存档位（`8` 页 / `96 MiB`）、`trim_memory_caches_with_atlas` 与 `SaveSummaryCache`（256）/`diagnostics`（512 + `diagnostics_overflow`）/`fallbacks`（256）硬上限，且 `delta_depths` 淘汰跳过活跃 `delta_base_refs`；`CrashFlightRecorder`（Rust + GDScript）目录只读/写盘失败降级内存模式不阻断启动并对非关键事件 500 ms 刷盘节流；`session.rs` 截图/报告写盘失败对齐 `shutdown reason=event_loop_error`；Android `MainActivity.kt` 补齐 `onSaveInstanceState`/`onCreate` 恢复 `pendingExportFilePath`、按实例 UUID 后缀仅在 `isFinishing` 清理自有导入导出 staging 文件与 6 处 JNI `Throwable` 兜底日志；④ **Wave 3（`2cf1860`，`WO-STAB-07`）**：消除 `wolf-game`/`wolf-vm`/`wolf-audio`/`wolf-render` 生产路径全部 10 处 `.expect`/`.unwrap` 并改写 `text.rs::expand_clip` 饱和运算，`BacklogOverlay.gd` 补齐 15 s 孤儿触点超时清理，`GameView.gd` 单页图集回退复用 `atlas_scratch_image`；⑤ **图集 CPU 缓冲按行按需增长（`f972bbd`）**：`Atlas::with_size` 初始零分配（`pixels: Vec::new()` + `pixels_dropped: bool`），`blit`/`blit_region` 前按 `ATLAS_HEIGHT_ALIGN=256` 阶梯增长，`clear_page_reusing_buffer` 只清已分配行不扩回 64 MiB，`clear_preserving_revision` 归还容量至 0，`copy_content_pixels_size` 对未写尾行安全填 0，同步审计更新 `wolf-cli` 两处 `.pixels()` 上传与 UV 缩放；⑥ **审计测试小修（`b556539`）**：拆分 `lifecycle.rs` 单测内模拟 POSIX 路径字面量使 `release_audit --repo-scan` 保持 `REPO_AUDIT_OK leaks=0`。全仓门禁：`cargo fmt --all -- --check`、桌面/`windows-subsystem`/Android `aarch64-linux-android` `clippy -D warnings`、隔离离线全仓 `cargo test -q --workspace -- --test-threads=1`、实数据 `wolf-shell` / `wolf-audio` / `wolf-game`(atlas/paged_atlas/m17)、`wolf-cli verify`（64 PASS / 1 SKIP）、Godot 无头回归（`backlog_overlay`/`frontend_hardening`/`crash_flight_recorder`/`smoke` 等）、Python 175/175、`release_audit --repo-scan`（`leaks=0`）全绿（本机仅装 JDK 27.0.1.1，`:app:compileDebugKotlin` 需 JDK 17/21，已对 `MainActivity.kt` 逐行核验）；`work/Data/Save/System.sav` 保持零售基线（`aaf62fc5…`）。复用无损差分树重建便携包 `work/out/dist/shell/0.2.0-dev/ImoutoLife-0.2.0-dev-shell-windows-amd64/Imouto Life.exe`（8.67 MB / 8.27 MiB，sha256 `6a854e43806203a4b9f79706a53a9044a186a74c2c2cdfb31b6c355094e1ca9a`，zip sha256 `a3dec0bb…`，`RELEASE_AUDIT_OK files=24 bytes=254718025 archives=1 hashed=1`）：Release `bench-shell.py --capture --strict` 全部 5 场景 **`PASS`**（`title_120f` **79.7 → 78.5 MiB**、Avg/P99 `33 / 533 µs`；`day1_900f` **126.4 → 121.7 MiB**、Avg/P99 `55 / 112 µs`；`idle_throttle_240f` 77.0 MiB；`eyecare_night_120f` 80.8 MiB；`touch_dock_120f` 78.9 MiB；全场景 1% Low **60.00 FPS** / 0 尖刺），5 张离屏 PNG 逐字节 SHA-256 与改前 100% 一致（`title_120f` `561a35fc…`、`day1_900f` `8579034b…`、`eyecare_night_120f` `b607e292…`）。常规清理后 `du -sh .` = **3.3G**。未跑 ImoutoBench、未创建/推送 `v*` tag、未发 Release。

* **2026-12-25 `wolf-shell` 稳定性、可观测性与确定性窗口契约收口（工单 A W1–W4，基于 `eeaa1bd`）**：
  面向 PC 60 Hz + 150% DPI 基准实跑暴露的 `flight_recorder.log` 盲区与异常退出排查需求，并行完成 W1–W4 全部 4 项修补（零新增外部依赖，保持 `#![forbid(unsafe_code)]` / 六大引擎契约 / Windows x64 纯 OpenGL 后端）：① **W1 全链路启动与生命周期打点**（`session.rs`、`app.rs`）：补全 `open` → `game_data_loaded` → `font_loaded primary=<bool>` → `audio_init_done enabled=<bool>` → `boot_done entry=<mode>` → `window_created <w>x<h> scale=<f>` → `renderer_init_begin` → `renderer_init_done backend=<name>` → `first_frame_done`（仅记一次）与去重 `resize <w>x<h>` 打点，`shutdown_clean_with_reason` 在 `[clean_exit]` 前写入 `shutdown reason=<reason>` 且不覆盖 `last_stage`；② **W2 `--exit-reason-file`、`--no-error-dialog` 与 Panic Hook**（新增 `crates/wolf-shell/src/lifecycle.rs`、`cli.rs`、`main.rs`、`app.rs`）：新增 8 类 `ExitReason`（`clean_exit`/`cli_error`/`session_open_error`/`window_create_error`/`renderer_init_error`/`device_lost_exhausted`/`event_loop_error`/`panic`）与 `OnceLock<Mutex<ProcessLifecycle>>` 原子 JSON 落盘、`std::panic::set_hook` 脱敏追加 `flight_recorder.log` 并锁定 `reason="panic"`；`should_show_startup_error_dialog` 对 `--no-error-dialog` 与 `--exit-reason-file` 严格静默，同时保留双击 GUI 出错的 `MessageBoxW`；③ **W3 确定性窗口契约与同尺寸 `resize` 短路**（`cli.rs`、`config.rs`、`app.rs`、`crates/wolf-render/src/renderer.rs`）：新增 `--window-size WxH`（校验 `64..=8192`，优先级高于 `frontend.cfg` `fullscreen`/`window_rect` 且不回写污染 `frontend.cfg`），`Renderer::resize` 经 `should_skip_resize` 在同尺寸且 `surface` 配置一致时跳过冗余 `surface.configure`（保留 `(0,0)` 最小化保护）；④ **W4 轻量诊断状态输出**（`cli.rs`、`session.rs`）：新增 `--bench-state-file <path>`（默认关闭零开销，仅在 `phase`/`on_title`/`scene_epoch` 变化时原子落盘 `boot`/`title`/`save_grid`/`gameplay` 状态 JSON）。全仓门禁：`cargo fmt --all -- --check`、全仓/`windows-subsystem` debug+release/Android `aarch64-linux-android` `clippy -D warnings`、隔离离线 `cargo test -q --workspace -- --test-threads=1`、实数据 `wolf-shell`（含新增端到端 `tests/stability_observability.rs`）、`wolf-cli verify`（64 PASS / 1 SKIP）、Python 175/175、`release_audit --repo-scan`（`leaks=0`）全绿，`work/Data/Save/System.sav` 保持零售基线（`aaf62fc5…`）。复用 `work/out/delta/shell-0.2.0-dev/media-src` 重建便携包 `work/out/dist/shell/0.2.0-dev/ImoutoLife-0.2.0-dev-shell-windows-amd64/Imouto Life.exe`（8.66 MB / 8.26 MiB，sha256 `37d355777f1d03ab3171a6abcb5202436e59fd0e17ecd60e32c9876332795646`，`RELEASE_AUDIT_OK`）：无头 20 轮冷起停 soak **20/20**（`clean_exit` + `first_frame_done` + 完整 `flight_recorder.log`）与 `bench-shell.py --capture --strict` 全部 5 场景 `PASS`（`title_120f` 79.7 MiB / `day1_900f` 126.4 MiB / 60.00 FPS / 0 尖刺）；遵循 `AGENTS.md §3` 不主动弹窗抢占前台，已就绪窗口化 20 轮 `WM_CLOSE` + `1024×576` 客户区 + WER `AppHangTransient` 脚本 `work/out/soak_s1_20x.ps1` 待用户空闲执行。常规清理后 `du -sh .` = **3.3G**。未创建/推送 `v*` tag、未发 Release。

* **2026-12-25 `wolf-shell` 双工单收口：Windows x64 纯 OpenGL + PC 内置字体优先 + `9075038` 审查收口 + 无损差分包合入 + `v0.1.5` 运行时行为对齐（`baf8768` / `2fa8fae` / `ce3aa80` / `073738b` / `2bf4283` / `888ecac`）**：
  在 `9075038` 基础上完成两份工单共 6 个独立 Batch 并全绿验收：① **Batch 1（`baf8768`，`B1-01..03`、`S2-04`）**：`wolf-render/Cargo.toml` 按 target 条件编译最小 `wgpu` 后端集（Windows x64 仅 `gles` + `wgsl`，`cargo tree` 确认零 `dx12`/`vulkan`/`ash`/`gpu-allocator`；Windows aarch64 留 `dx12` 口；Android 暂保 `gles` + `vulkan`；Apple 锁 `metal`），`renderer.rs` 收敛 `default_backend_order` 并为多后端探序/建设备加入共享全局启动截止时间预算；`font_loader.rs` / `session.rs` 将全平台主字体优先级统一为内置裁剪字体（`Lolita.ttf`）优先，补齐 PC 端缺字两阶段懒加载（系统 CJK `mmap` → 符号字体兜底，均受 `WS-07` 只读白名单保护并同步 `FontMetrics`）。② **Batch 2（`2fa8fae`，`S1-01..04`、`S2-01..02/06`、`S3-01..08`）**：`wolf-game/src/assets.rs` 统一 `normalize`+小写键索引 `WOLFDLT1` 基础帧并在 `ImageLruCache::pop_lru` 实现两趟淘汰优先保基础帧；`game.rs` 字体度量加载失败不破坏既有链；`paged_atlas.rs` 淘汰复用失败完全重置页脏状态；`wolf-audio` 补齐 `StreamOrigin::open_source`（`Bytes`/`File`）非标准 26B `fmt ` PCM WAV 兼容与 `decode_file` 12 字节 `RIFF....WAVE` 魔数嗅探，并移除 RT `fill_output` `scratch.resize` 改为已有容量声道对齐分块零扩容；`bench-shell.py` 缺失/`NaN` `peak_rss_mib` 在有预算时显式判 FAIL；`package-shell-android.sh` 强制 `assets/Data/Save/` 仅保留 `System.sav`；`release_audit.py` 升级 `_verify_android_shell_apk` 逐项核对 `staging_manifest.txt` 与 `.staging_stamp` 12-hex 摘要、`--repo-scan` 补扫 `.kt`/`.kts`/`.java`/`.xml`/`.gradle`；补齐脚本 `env.sh` stderr 保留、`while IFS= read -r`、`MEDIA_PACK_BIN` 优先与非 GNU `find` 替换。③ **Batch 3（`2bf4283`）**：桌面 `tools/package-shell.sh` 与 Android `tools/package-shell-android.sh` 接入 `tools/package/delta_media.py`（VP8L + `WOLFDLT1` Modes 1–3 严格 `T=0` 真无损差分），统一新增 `--delta-src`（`--verify-only` 复用）、`--media-raw`/`MEDIA_RAW_BIN`、`--no-delta`（与 `--delta-src` 互斥），默认输出至 `work/out/delta/shell-$VERSION/media-src` 供双端复用并保持非媒体 `stage` 读原始 `DATA_ROOT`。④ **行为对齐 Parity Batch 1–3（`ce3aa80` / `073738b` / `888ecac`，`P1-01..03`、`P2-01..04`、`P3-01..02`）**：`wolf-audio` BGS 接入 `bgm_volume` 总线、主音量上限提至 `MAX_MASTER_VOLUME = 1.2`（`NaN -> 0.0` 防污染）、同轨 BGM/BGS 重播清除活跃淡出包络（淡出期间保留轨路径）；`wolf-shell` 新增 `ModifiersState` 守卫（`W` 键仅 `show_fps_title` 且无修饰键触发，屏蔽 `Ctrl`/`Alt`/`Super` 误触单键，新增 `Alt+Enter` 全屏）、默认缩放改为 `FitNearest`（尊重显式 `scale_mode=integer`）、桌面端失焦不静音（仅挂起/无 surface 静音，Android 保持失焦静音）、Windows `windows-subsystem` 发布版无父控制台 GUI 启动致命错误弹 `MessageBoxW` 中文提示框（CLI/headless 严禁阻塞）、恢复自动存档槽位 `1..=20`、`touch_mode` 下快捷设置第 3 行切换为 `快捷悬浮条`（`自动淡出`/`隐藏` 实时生效并落盘）。实跑试打包 `bash tools/package-shell.sh --pack-media --nsis --version 0.2.0-dev` 全绿：`Imouto Life.exe` 缩至 **8.64 MB（8.24 MiB，较 v0.1.5 Godot -80.3%）**，`Data/media.pak` 由 100.77 MB 压至 **69.89 MB（66.65 MiB / 69,887,520 B，strict T=0：full=261 mode1=287 mode2=10 mode3=113 max_depth=3）**，便携 zip **76.96 MiB（80.70 MB）**、`RELEASE_AUDIT_OK`；新包 `bench-shell.py --capture --strict` 散文件与无损差分 `media.pak` 双双全绿 `PASS`（`title_120f` **79.9 / 79.7 MiB**、41.1 ms 启动，`day1_900f` **120.5 / 126.3 MiB**，全场景 1% Low **60.00 FPS** / 0 尖刺），5 场景离屏 PNG 逐字节 SHA-256 100% 一致（`title_120f` `561a35fc…`，`day1_900f` `8579034b…`），肉眼核验 `Lolita.ttf` 标题与 Day 1 中文渲染清晰零缺字，CLI 缺 `Data/` 立即非零退出零弹窗阻塞。全仓门禁：`fmt`、桌面/release `windows-subsystem`/Android `clippy -D warnings`、离线 `cargo test -q --workspace -- --test-threads=1`、实数据 `wolf-shell` 9/9、`SE/` 214/214、`wolf-cli verify`（64 PASS / 1 SKIP）、`build-godot.sh` + `smoke-godot.sh`（27 套）、Python 175/175（`tools` 65 + `tools/package` 110）、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）。常规清理（保留 `work/out/dist` 与 `work/out/delta/shell-0.2.0-dev`）后 `du -sh .` = **3.3G**（`work` 2.5G / `work/Data` 182M / `work/out/dist` 1.2G / `work/out/delta` 139M / `target` 679M）。未创建/推送 `v*` tag、未创建/编辑 Release 或上传资产；待人工实机抽检桌面热键/音频/弹窗、同存档对比原版 WOLF 与复用 `work/out/delta/shell-0.2.0-dev/media-src` 执行 Android 真机验收。

* **2026-12-25 `wolf-shell` 内存瘦身与桌面验收收口工单（`8332aab` → Batch 1 `10bd54c` / Batch 2 `bd8555a` / Batch 3 本提交）**：§1.0 零代码基线（未改 `8332aab` 的 `target/release-dist/wolf-shell.exe`，sha256 `e6c9cda5…`，配打包态 `media.pak`）实测 A 默认 `189.3 / 220.3 MiB`、B `vulkan+low` `159.5 / 188.3 MiB`、C `gl+low` `94.2 / 134.3 MiB`、D `dx12+low` `172.9 / 203.6 MiB`（title 120f / day1 900f 峰值 RSS）。Batch 1（`M-01..M-04`）Windows 默认候选按实测序列 `GL → Vulkan → DX12 → all()` 逐单后端创建 `wgpu::Instance` 回退（Android `VULKAN → GL`、Apple `METAL`、其他 Unix `VULKAN → GL`），显式 `WOLF_RENDER_BACKEND` 严格尊重且不走默认序列；默认 `PowerPreference::LowPower`（`high|highperformance|discrete` 回 `HighPerformance`）、`DeviceDescriptor` 显式 `memory_hints: MemoryUsage`；命中后端/适配器以 stdout 打印（窗口 stderr 0 B 红线不变）并由 `bench-shell.py` 解析进 `Render Backend & Adapter` 报告段。落地后默认路径 `bench-shell.py --capture --strict` 散文件 `91.3 / 134.2 MiB`、打包态 `92.0 / 134.4 MiB`、最终 `dist/shell/0.2.0-dev` 包内 `93.5 / 134.8 MiB`，全部 `--strict` exit 0（仅 title `> ideal 80` 软 WARN，`120/160 MiB` 硬预算原样保留直接闭环 `D-1`），全场景 1% Low 60.00 / 0 尖刺，全面低于同机原版 WOLF `113.2 / 162.8 / 167.9 MiB` 与 Godot `v0.1.5` `219.9 / 268.7 / 374.5 MiB`；四后端离屏 PNG 541,933 B 逐字节一致（`561a35fc…`）、窗口 180f 四后端 exit 0 / stderr 0 B / 1% Low 60.00 / 0 尖刺（默认窗口 100.1 MiB）；窗口 S1/S2/S3b 原生 CLI 场景完成（S1 100.5/100.6 MiB；S2 140.8/147.6 MiB；S3b CLI 近似 142.0/148.3 MiB；`wolf-shell` CLI 无 `--load-save`/ImoutoBench 宏驱动，未跑模拟键鼠宏批次，口径差异已如实记录）。Batch 2：`decode.rs` 规范化 `audio_format=1 && ckSize>18` 的 PCM WAV（奇偶对齐/越界安全、`<=18` 零拷贝透传），覆盖 `decode_file`/`decode_bytes_with_hint` 与 SE 磁盘/包内两路径，214/214 零售 SE 解码成功；`flight_recorder.rs` 跳过非 `file:` scheme URL 至空白/定界符，保留 `file:///` 与 UNC/Windows/Linux 脱敏契约。Batch 3：`D-4` 固化 `wolf-render` 单线程单测规范于 §8.11；`D-5` `build.rs` 优先读 `IMOUTO_PE_VERSION` 并提取数值核心写 PE 版本（未设回退 `CARGO_PKG_VERSION`），`package-shell.sh` 构建时注入 `--version`；`bash tools/package-shell.sh --pack-media --nsis --version 0.2.0-dev` 产出的 PE `FileVersion`/`ProductVersion=0.2.0`（Raw `0.2.0.0`、`0x0804` 简体中文、`PerMonitorV2`/图标齐全）。门禁：离线 workspace `cargo test -q --workspace -- --test-threads=1` exit 0（1,851 passed / 0 failed）、`wolf-render` 四后端显式单测各 66/66、`wolf-audio` 实数据 98/98（SE 214/214）、`wolf-shell` 实数据 211/211、桌面/`windows-subsystem`/Android `clippy -D warnings` 与全 workspace clippy/fmt 全绿、`tools` 61/61、`tools/package` 97/97、`wolf-cli verify` PASS 64 / 1 SKIP、`release_audit --repo-scan` `leaks=0`；锁依赖、`#![forbid(unsafe_code)]`、六项契约、27px 行高、idle 默认与 `work/Data/Save/` 零售 `System.sav`（`aaf62fc5…`）均未变。清理后 `du -sh .` = **3.3G**（`work` 2.5G / `work/Data` 182M / `target` 738M）。本地试打包在 `work/out/dist/shell/0.2.0-dev/`（供人工验收，未发布）；Android 真机 `package-shell-android.sh --release` 覆盖升级与 ImoutoBench 宏批次留作下一阶段实机任务（`needs-runtime`）。未创建/推送 `v*` tag、未创建/编辑 Release 或上传资产。

* **2026-12-25 `wolf-shell` 加固工单（`ba979aa` 三分片静态审计 4 项 P1 + 9 项关键 P2，按 Batch 1–4 独立提交并全绿）**：
  在 `ba979aa` 基础上按工单分 4 批独立实现、验收并提交（零新增外部依赖，保持 `#![forbid(unsafe_code)]` 与 `godot/` / `wolf-gdext` 共存）：① **Batch 1（`a57b23e`，`F-01..F-04`）**：`wolf-format` `PackSource: Send` 使 `MediaPack: Send + Sync`（补编译期 `Send + Sync` 断言，`wolf-gdext` `GodotFileSource` 加所属线程守卫）；`wolf-audio` 将 `MAX_RETIRED_VOICES` 升至 256 并实现满队列原地静默滞留（零 RT `Drop` + `retired_overflow_count` 指标），移除 RT `pop_batch(..., false)` / `cancel_rt()` 全部 `Condvar` 唤醒（改用 5 ms `DECODER_FULL_WAIT` + 64 次有界 `try_lock` 自旋消除 1 µs 写拷碰撞毛刺）；`wolf-render` `on_uncaptured_error` 按 `wgpu::Error` 变体分类，仅 `OutOfMemory`/`Internal` 触发 `device_lost`，`Validation` 仅记录日志与计数。② **Batch 2（`37fe0f3`，`WS-01..03`、`WS-07`）**：`wolf-game` `FontMetrics` / `Game` 新增 `add_fallback_slice` / `add_fallback_font_metrics_slice`（按「主字体 → 回退列表」查询并递增 `text_font_gen` 失效排版缓存），`wolf-shell/src/session.rs` 同步懒加载回退字体并在 `reload_after_save_transfer` 重放（修正过期注释）；`flight_recorder.rs` 新增 Case 0 Windows UNC / `\\?\` / `\\.\` 设备前缀脱敏（不误伤 `https://`/`file://` URL），统一 `replace_path_prefix` 非 ASCII 段边界与 ASCII 大小写无关匹配；`font_loader.rs` 在 `map_font_file` 入口强制校验系统只读白名单（拦 `..` 穿越）并重构 `load_font_source` 为单次 `File::open` → `file.metadata()` 消除 TOCTOU。③ **Batch 3（`cee7d31`，`A-02`/`A-03`）**：Android SAF 导入导出全链路改为私有目录暂存文件（`<filesDir>/saf_export_pending.tmp` / `saf_import_staging.tmp`）+ 16 KiB 分块流式拷贝（64 MiB 硬上限），JNI 签名改为传路径 `String`（消除 ~192 MiB 峰值堆拷贝与 `ByteArrayOutputStream`），并在启动/取消/完成/异常/退游全路径清理残留临时文件。④ **Batch 4（`e26d340`，`A-01`/`A-04`/`A-05`）**：`tools/package-shell-android.sh --release` 新增 `apksigner verify --print-certs` SHA-256 指纹强制门禁（默认对齐 `v0.1.5` 线上签名 `568b54bb…`，支持 `--expected-cert-sha256` / `IMOUTO_EXPECTED_CERT_SHA256` 显式覆写且禁静默跳过），改用 `compgen -G` 彻底修复 Windows 空格路径 JDK 自动发现拆词，并在 `tools/release_audit.py` 新增 `--platform android-shell` 专属发布审计规则（校验 `libwolf_shell.so`、无压缩 `media.pak`、`SHA256SUMS.txt`、禁违规存档与排除桌面字体）。全仓门禁：`fmt`、桌面/`windows-subsystem`/`aarch64-linux-android` 三路 `clippy -D warnings`、离线 `cargo test --workspace`（`wolf-shell` 209 项、`wolf-game` 485 项、`wolf-render` 84 项、`wolf-audio` 92 项）、实数据 `wolf-shell` 9/9、`wolf-cli verify`（64 PASS / 1 SKIP）、`build-godot.sh` + `smoke-godot.sh`（27 套）、`:app:compileDebugKotlin`、`tools`（60/60）与 `tools/package`（97/97）、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）；清理后 `du -sh .` = **2.9G**。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）5 路审查问题集中清零（全部 7 项 P0 + 核心 P1/P2，零新增依赖）**：
  在 `9a8ec10` 基础上按 5 路并行 Stage 1（渲染/音频/输入/Android JNI/基础组件）+ Stage 2（`session.rs`/`app.rs`/`localclock.rs` 主控集成）彻底闭环五路分片审查发现的全部 7 项 P0 与绝大部分核心 P1：① **APK 零拷贝双通道防竞态（`S3-01`/`S5-01`）**：`OffsetReadPackSource` 与 `media_pack::File` 在 Unix 下改用无状态 `FileExt::read_exact_at`（`pread64`），消除 `dup()` FD 共享 `f_pos` 并发损坏；② **渲染/字体与 Android 粗体对齐（`S2-01..10`）**：`DeviceLost` 注册 `on_uncaptured_error` 并在 `app.rs` 重建 `Renderer`、`request_device` 降级兼容 GLES 3.0（`downlevel_webgl2_defaults`）、Pass 4 按实际 `frame.texture` 尺寸驱动并对 `0×0` 早退、`TextAtlas` 按 `is_srgb()` 切换 `ColorMode::Web` 消除彩色字变暗、图集回收释放 GPU 页槽并接入 `trim_text_atlas()`、新增零依赖轻量合成粗体方案 A 对齐 Godot `Lolita.ttf` 观感、扩充 Android OEM 字体扫描与 Pass 4 缺字联动、取消用户可写目录 `mmap` 并修复 Pass 1 AP 条与 Pass 4 浮层穿透；③ **主控会话与玩法契约（`S1-01..15`、`S4-01..09`）**：`reload_after_save_transfer()` 完整执行 `prime_engine()` + `boot()` 并调 `AudioBridge::stop_all()`、修复触屏 `release_guard` 卡死、接入原生 `localclock.rs` 本地时钟、完善 `_bg_resume.sav` 预校验与回前台/退游清理、轮询 `take_load_failure()`、阻塞浮层暂停 `Game::frame()`、静止降帧与显示降帧解耦、修复真快进（不污染 `raw_keys`）与标题根菜单 `Esc`/Android Back 路由、左缘滑出接安全区偏移、Win32 对话框父句柄与 CWD 防漂移、ZIP 导入失败自动回滚、XInput `LOAD_LIBRARY_SEARCH_SYSTEM32` 与黑匣子 `[clean_exit]` 防短用户名破坏；④ **Android 宿主机与打包（`S5-02..08`、`S3-04..06`）**：统一 Android AudioFocus/窗口焦点/Staging 后台/拔耳机状态机、SAF 移至后台单线程防 ANR 与流截断、JNI 异常清理与 `jni 0.22` 安全引用、`Engine::poll_recovery` 退避重连与音频回调零 drop、`build.gradle.kts` 补 `androidx.appcompat` 并支持 SDK 35/36 与自动选 JDK 21/17、强化 `--stage-out` 防误删护栏与 `wolf-shell` 独立 NSIS 模板。全仓门禁（fmt、三路 clippy、离线 workspace、`wolf-shell` 201 项 + 实数据 9 项、`wolf-cli verify` 64 PASS / 1 SKIP、`smoke-godot.sh` 27 套、`tools` + `tools/package` 93/93、`release_audit --repo-scan` `leaks=0`、`MainActivity.kt` Kotlin 编译）全绿。

* **2026-12-25 `android-shell/` 补齐官方 Gradle 8.11.1 Wrapper + 纯 Rust 引擎壳 5 路分片独立审查收官**：
  ① 在 `android-shell/` 补齐官方 Gradle 8.11.1 Wrapper（`gradlew` LF 可执行、`gradlew.bat` CRLF、`gradle/wrapper/gradle-wrapper.jar`、`gradle/wrapper/gradle-wrapper.properties` 含官方 `distributionSha256Sum` 校验），同步更新 `android-shell/README.md`；在 JDK 21（`21.0.12.1`）+ 本机 Android SDK 下实测 `./gradlew --version` 与 `./gradlew :app:tasks --group=build --no-daemon`（8 s `BUILD SUCCESSFUL`，AGP 8.7.3 + Kotlin 2.0.21 配置期一次通过），`bash tools/package-shell-android.sh --dry-run --debug` 已自动识别 `android-shell/gradlew`，`test_package_shell_android.py` 11/11、`release_audit --repo-scan`（`leaks=0`）全绿。② 派发 5 路独立只读子代理完成 `crates/wolf-shell` 及其与 `wolf-game`/`wolf-render`/`wolf-audio`/`wolf-save`/`android-shell/` 全链路通信的分片代码审查，本地工作区报告落盘 `docs/reviews/shell-audit-S1..S5-*.md` 与 `shell-audit-SUMMARY.md`（不入库）：去重共检出 **7 项 P0、30 项 P1、23 项 P2**（含 3 组跨片交叉印证高危问题：APK 零拷贝双 FD 共享 `f_pos` 偏移竞态、Android AudioFocus/窗口/Staging 音频状态冲突、传档热重载丢失停音指令，及热重载跳过 `boot()`/`prime_engine()`、`DeviceLost` 未重建 `Device`、`request_device` 硬要桌面 `Limits::default()` 阻断 GLES 3.0、快进键码与通道失效等）。下一步按审查总汇波次优先清零 P0 与核心 P1 后再打实机 APK 验收。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）Wave 6 深度打磨（Windows PE 资源/内嵌 DPI 图标/多屏钳位 + Android 自适应图标/AudioFocus Ducking + GLES3 `VIEW_FORMATS` 兼容修复 + 零拷贝 `FontMetrics::load_slice` + `tools/bench-shell.py` 自动化基准）**：
  在 `87a9b5c` 基础上分两阶段共 5 路子代理并行落地并修复两项实跑暴露的底层隐患（零新增 `Cargo.lock` 外依赖）：① **Windows 原生体验与打包**：新增 `crates/wolf-shell/build.rs`（自动发现 SDK `rc.exe` 嵌入 `tools/package/icon_windows.ico`、`0x0804 zh-CN` `VS_VERSIONINFO` 与 `PerMonitorV2`/`longPathAware` 清单，通过 `windows_version_language.py` 核验）、`window_polish.rs`（`include_bytes!` 内嵌 6 档 `16..48px` DPI 标题栏/任务栏图标、`ScaleFactorChanged` 实时切换图标与 `clamp_window_rect_to_monitors` 断联副屏钳位）、`tools/package-shell.sh --pack-media`（复用 `media-pack` 打包无损 `T=0` `Data/media.pak`）；② **Android 自适应图标与动态版本**：为 `android-shell/` 补齐 5 档密度 + `mipmap-anydpi-v26` 自适应启动图标（对齐 72% 安全区 + `#DCDCDC` 底色）与 `AndroidManifest.xml` 绑定，`build.gradle.kts` 与 `tools/package-shell-android.sh` 接通动态 `IMOUTO_VERSION_NAME`/`IMOUTO_VERSION_CODE`（硬门禁 `>= 106`）；③ **音频避让与性能遥测基准**：`wolf-audio` / `AudioBridge` / `app.rs` 补齐 Android `AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK` 30 ms 平滑衰减（`0.25×`）；新增 `perf_stats.rs`（零外部依赖 Windows `K32GetProcessMemoryInfo` / Linux-Android `/proc/self/status` `VmRSS`、启动耗时、P50/P95/P99、1% Low FPS、`--bench-json`）与 `tools/bench-shell.py`（5 场景自动化基准 + 7 项离线单测）；④ **基准实跑顺手修复两项关键隐患**：`wolf-render/src/renderer.rs` 按 `DownlevelFlags::VIEW_FORMATS` 门控 `FRAME_VIEW_FORMATS` 与 sRGB blit view，修复 OpenGL / Android GLES3 后端建纹理验证 panic（`default`/`vulkan`/`dx12`/`gl` 四后端均实跑产出逐字节一致的 `541,933 B` 标题截图）；`wolf-game` 新增零拷贝 `FontMetrics::load_slice(&[u8])` / `Game::set_font_metrics_slice(&[u8])`，消除 `wolf-shell` 启动与重载时对 16.88 MiB mmap 字体的多余堆拷贝（DX12 峰值工作集降 46.9 MiB，Vulkan 降至 158.2 MiB，GL 降至 153.0 MiB）。实测 `wolf-shell.exe`（`release-dist --features windows-subsystem`）= **10,048,000 B（9.58 MiB）**、`libwolf_shell.so`（`arm64-v8a` `release-dist`）= **9,367,712 B（8.93 MiB）**。全仓门禁：`fmt`、桌面（含 `windows-subsystem`）与 Android `clippy -D warnings`、隔离离线 `cargo test --workspace`（`wolf-shell` 162 项、`wolf-audio` 82 项）、实数据 `headless_smoke` (3/3) + `m2a_parity` (4/4)、`wolf-cli verify`（64 PASS / 1 SKIP）、`smoke-godot.sh`（27 套）、`tools` 56/56、`tools/package` 89/89、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）；清理后 `du -sh .` = **2.9G**。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）M3 Android 全量运行时闭环 + 桌面 `windows-subsystem` + APK 打包脚本（`libwolf_shell.so` 9.04 MiB、`wolf-shell.exe` 9.54 MiB）**：
  在 `0d5d335` 基础上并行推进 4 路闭环，零新增 `Cargo.lock` 外依赖：① **零拷贝 APK 音频与字体回退**：`audio_bridge.rs` 新增 `AudioBridge::new_with_pack_source` 在单只 `"wolf-audio-pack"` 线程内打开 `OffsetReadPackSource` 保持 `overlays > loose > pack_source` 优先级；`font_loader.rs` 新增 `discover_primary_font`（移动端/触控优先 772 KB `Lolita.ttf`）与 `discover_android_cjk_fallback`（按需 `mmap` 回退）；`wolf-render/src/text.rs` 修复多字面 `.ttc` 主字体把同集合其余字面误判为缺字的覆盖率缺陷。② **Android 运行时全量打通**：`android_entry.rs` / `session.rs` / `app.rs` / `quick_dock.rs` 接通双零拷贝 `open_apk_media_and_audio`（视觉 + 音频同源免双份拷贝）、缺字后一次性懒加载系统 CJK `mmap` 回退、Android 返回键 5 分支（标题主界面弹 `ConfirmQuit`）、SAF 存档导入导出双向 JNI（`call_launch_import_save_picker`/`call_launch_export_save_picker` + `handle_saf_import_result`/`handle_saf_export_result` 复用既有预校验与自动备份）、安全区刘海 `safe_area_insets_logical` 避让（`QuickDock` 命中与 SDF 同步左移），以及 `AndroidHost::Staging` 非阻塞首次 Staging 进度页（完成后直接复用已建 `Window` 与 `Renderer` 零闪烁切入游戏）。③ **桌面发布打磨**：`wolf-shell/Cargo.toml` 与 `main.rs` 增加 `windows-subsystem` feature（`release-dist` 双击无黑框，带 CLI 参数自动 `AttachConsole(ATTACH_PARENT_PROCESS)`），`tools/package-shell.sh` 在 Windows 构建时默认启用。④ **Android APK 打包脚本与单测**：新增 `tools/package-shell-android.sh`（复用 `build-shell-android.sh`、`release_data.py`、`media-pack`、自动生成 `staging_manifest.txt`/`.staging_stamp`、退出 `EXIT` trap 清理 `android-shell/app/src/main/assets/Data`、`release_audit` 审计）与 `tools/package/test_package_shell_android.py`（7/7 离线单测通过，实数据 `--dry-run` 为 733 媒体项入 `media.pak` + 16 非媒体项入 staging）。实测 `wolf-shell.exe`（`release-dist --features windows-subsystem`）= **10,007,040 B（9.54 MiB）**、`libwolf_shell.so`（`arm64-v8a` `release-dist`）= **9,482,992 B（9.04 MiB）**。全仓门禁：`fmt`、桌面（含 `windows-subsystem`）与 Android `clippy -D warnings`、隔离离线 `cargo test --workspace`（`wolf-shell` 147 项、`wolf-render` 56+20 项）、实数据 `headless_smoke` (3/3) + `m2a_parity` (4/4)、`wolf-cli verify`（64 PASS / 1 SKIP）、`smoke-godot.sh`（27 套）、`tools` 49/49、`tools/package` 83/83、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）；清理后 `du -sh .` = **2.9G**。下一步：配置 Gradle（`gradlew` 或系统 Gradle）实打签名 APK 并在 Android 真机与 Windows 实机跑 `v0.1.5` 覆盖升级与 `ImoutoBench` 对照。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）M3 Android 运行时与 `libwolf_shell.so` 链接打通（`arm64-v8a` `release-dist` 实测 8.95 MiB）**：
  在 `76214a8` 基础上完成移动触控与 Android 原生入口闭环：① 新增 `crates/wolf-shell/src/quick_dock.rs`（零 `unsafe`，16 项单测）并接入 `session.rs`/`app.rs`：5 按钮 `QuickDock`（历史/自动/快进/隐藏/显示，外点收起吞噬 + 15 s 孤儿触点自愈）、左缘上下半区（`y=210`）滑出状态/物品侧栏（直连 `Game::open_side_panel`/`close_side_panels`）、Android 返回键 5 分支路由与首次数据 Staging 进度 SDF 浮层；② 新增 `crates/wolf-shell/src/android_entry.rs`（`android_main` + `ApkAssetSource` + `ndk 0.9` `Asset::open_file_descriptor` 零拷贝直读 APK 内 `media.pak` 接入 `ShellSession::open_with_media_pack` + `jni 0.22.4` 4 个 `MainActivity` 回调 + `AndroidHostBridge` 音频焦点同步）及 `tools/build-shell-android.sh`（NDK 29 自动探测、`--check-only`/`--profile`），`Cargo.toml` 启用 `crate-type = ["rlib", "cdylib"]` 与 Android 专用 `android-activity`/`ndk`/`jni`（均来自 `Cargo.lock`）。③ 实测 `bash tools/build-shell-android.sh --profile release-dist` 成功链接 **`libwolf_shell.so` = 9,382,768 B（8.95 MiB / 9.38 MB，较 Godot 48.83 MB 缩减 ~80.8%）**，`llvm-nm -D` 核验 `android_main` 与 4 个 JNI 符号全部导出。门禁：`fmt`、桌面与 Android `clippy -D warnings`、离线 `wolf-shell` 135 项测试（123 单元 + 12 集成）、实数据 `headless_smoke` (3/3) + `m2a_parity` (4/4)、`release_audit --repo-scan`（`leaks=0`）全绿，`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）。后续待真机联调 `android-shell/` Gradle APK 打包、`AudioBridge` 接零拷贝 APK `media.pak` 与 Android 懒加载系统 CJK mmap 回退。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）M2b 桌面收尾 + M3 Android 底座落地（零新增 `Cargo.lock` 外依赖，`aarch64-linux-android` 交叉 `clippy` 全绿）**：
  在 `80e39d0` 基础上并行完成三路收尾与接通：① **零依赖原生 Windows 对话框与 XInput 手柄**（`platform_dialog.rs` `comdlg32` `GetOpenFileNameW`/`GetSaveFileNameW` + `gamepad.rs` 动态加载 `xinput1_4.dll`/`xinput9_1_0.dll`，含右摇杆二次死区虚拟光标、扳机 `0.45–0.55` 迟滞与 150 ms 防卡死、100 ms B/Back 去重、60 s 息屏与双环 SDF 虚拟光标渲染），免引入 `rfd`/`gilrs` 且已完整接通标题存档页「导出存档 / 导入存档」按钮、`.sav` 5 目标选择弹窗与导入后「重启游戏」热重载闭环；② **单文件打包 NSIS 扩展与测试**（`tools/package-shell.sh` 补齐 `--nsis`、`--exe` 与 `normalize_windows_integrity.sh`，新增 `tools/package/test_package_shell.py` 5/5 全绿含真实 NSIS 安装包生成与防脏档校验）；③ **M3 Android 底座**（`android_staging.rs` 零 `unsafe` 异步 Staging 状态机 + `v0.1.5` `files/Save` 无损升级契约 + 零拷贝 `OffsetReadPackSource` 实测非零偏移读 `MediaPack`，`android-shell/` 极简 `GameActivity` Kotlin/Gradle 骨架含 `com.inusuku.imoutolife` / `versionCode=106` / `sensorLandscape` / `noCompress += "pak"`，`Cargo.toml` 启用 Android 目标 `winit/android-game-activity`）。门禁：桌面与 `aarch64-linux-android` `clippy -D warnings`（`wolf-gdext` + `wolf-shell` 经本机 NDK 29 `clang++`）全绿、离线 `cargo test --workspace`（`wolf-shell` 101 单元 + 12 集成）、实数据 `headless_smoke` (3/3) + `m2a_parity` (4/4)、`tools` 49/49、`tools/package` 76/76、`release_audit --repo-scan`（`leaks=0`）全绿，`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）M2a/M2b 增量收口（纯 Rust 传档引擎 + CE131 防误覆盖与局内控件 + M2a 实数据回归 + 单文件打包脚本，零新增 `Cargo.lock` 外依赖）**：
  在 `6067757` 基础上续推三项能力：① 新增 `crates/wolf-shell/src/save_transfer.rs`（复用 `Cargo.lock` 既有 `flate2 1.1.10` + `crc32fast 1.5.3`）：纯 Rust RFC 兼容 ZIP（Deflate/Stored + CRC-32 + 4 MiB 单档/128 条目防炸弹与 ZIP Slip 校验）整包与单 `.sav`（系统 / 槽 1–4）导入导出、落盘前全量内存 `SaveFile::parse` 预校验、同级 `Save-backup-*` 自动备份、缺失槽位清理与 `_bg_resume.sav` 清除（11 项离线单测）；② 补齐局内「返回标题」按钮（`RETURN_TITLE_RECT` 安全区定位）、存档页保存/读取模式底部警示条，以及 CE131 已有存档位点击/键盘确认拦截弹窗 `OverwriteSave` 与 `release_guard` 零穿透防抖；③ 新增桌面单文件便携打包脚本 `tools/package-shell.sh`（单 `Imouto Life.exe` 无 `wolf-launcher`、复用 `release_data.py` 与 `release_audit.py`，`bash -n` 与 `--dry-run` 通过）及实机数据自动化回归 `crates/wolf-shell/tests/m2a_parity.rs`（标题→Day 1 存读档往返、`_bg_resume.sav` 切后台恢复、护眼/纯净模式/Backlog 实时渲染与 180 帧静止降帧阈值 4/4 通过），同时将单测内模拟用户路径改写为动态拼装使 `release_audit --repo-scan` 保持 `REPO_AUDIT_OK leaks=0`。门禁：`fmt`/`clippy -D warnings`、`wolf-shell` 88 项离线与 7 项实机数据回归、`work/Data/Save/` 干净零售基线全绿。剩余 M2b 仅需审批引入 `rfd`（系统文件对话框）与 `gilrs`（手柄）即可接通桌面传档 UI 与手柄导航。

* **2026-12-25 纯 Rust 引擎壳（`crates/wolf-shell`）M0 底座 + M1 闭环 + M2a 浮层框架落地（零新增外部依赖，与 `godot/` 并行共存）**：
  按 `docs/frontend/rust_shell_rfc.md` 完成三层并行推进：① **`crates/wolf-audio`** 补齐 `AudioLoader` 字节源回调（`overlay > 松散文件 > media.pak`）、BGM/BGS 后台流式解码环形缓冲（`STREAM_RING_CAPACITY_SAMPLES=65_536`，256 KiB/轨 `< 2 MiB`，支持 `LOOPSTART`/`LOOPLENGTH` 精确循环与 `generation` 取消）、64 条 / 24 MiB 有界 SE LRU 缓存与预热、`SoundCmd.pitch` 重采样、`pause()`/`resume()` 与流错误自愈（79 项测试全绿）；② **`crates/wolf-render`** 保持 `#![forbid(unsafe_code)]` 与向后兼容，新增 4 种精灵混合模式（`Normal`/`Add`/`Sub`/`Mul`，`Mul` 忽略图片透明度对齐 WOLF 手册）、多页 `PagedAtlas` 纹理池（同尺寸复用 `write_texture`）、Z 轴交错精灵与多层 `glyphon` 文本、零回拷护眼/暗夜乘法滤镜（不污染 `freeze()` 与 `capture_rgba()`）、2D SDF 圆角矩形/圆环原语 + 整数 `set_scissor_rect`、原生 HiDPI 浮层 UI Pass、`Device`/`Surface` 生命周期解耦（`detach_surface`/`attach_surface` + `DeviceLost` 检测）及 `fontdb::Source::Binary` 零拷贝字体接口（76 项测试全绿）；③ **新增 `crates/wolf-shell`**（workspace 第 10 个 crate，复用 `Cargo.lock` 既有 `memmap2 0.9.12` / `winit 0.30.13` / `image`，`#![deny(unsafe_code)]` 仅在 `font_loader.rs` 局部隔离 3 行 `Mmap::map`），落地 CLI / `ImoutoBench` 参数与静止降帧优先级、`frontend.cfg` 原子持久化与旧 Godot 配置迁移、32 条/8 KiB 脱敏黑匣子 `CrashFlightRecorder`、帧间锁存输入路由 / `Esc` 6 分支 / 15s 孤儿触点自愈、`PagedAtlas` 24 页同步（含 `1024×512` 档位 UV 补偿、`ack_page_uploaded` 与 `DeviceLost` 清表重建）、无 `unsafe` 的 `media.pak` 线程安全音频桥、自绘原生 HiDPI SDF 浮层（5 行快捷设置 / Scissor 裁剪 Backlog / 4 类模态框 / Toast / 触控涟漪 / AP 体力条）、共享会话 `ShellSession`（含 `_bg_resume.sav` 与 `--capture`/`--auto-new-game`/`--log-perf`）与 `winit 0.30.13` 桌面主循环（67 项测试 + 实机数据 3 项截屏冒烟全绿）。实测 `release-dist` 单文件 `wolf-shell.exe` 为 **9,828,352 B（9.37 MiB）**，无头实跑标题 120 帧均值 **42 µs**、`--auto-new-game` 900 帧 Day 1 房间均值 **63 µs**（0 次 `perf-spike`，视觉核对标题/HUD/SDF 体力条/中文渲染无误）。全仓门禁：`cargo fmt --check`、桌面与 Android `clippy -D warnings`、隔离离线 `cargo test --workspace`、`wolf-cli verify`（PASS 64 / 1 SKIP）、`smoke-godot.sh` 27 套、`tools` 49/49、`tools/package` 71/71、`release_audit --repo-scan`（`leaks=0`）全绿；`work/Data/Save/` 保持仅零售 `System.sav`（`aaf62fc5…`）。后续待推进 M2b（`rfd`/`zip` 传档、`gilrs` 手柄、单 exe 打包脚本）与 M3 Android 移植。

* **2026-12-25 `v0.1.5` 已正式发布（含 `e59f152` 图集热修的新包）**：用户实机验收发现移动端多图层过场卡顿/图层延迟后，已修复为 `e59f152` 并于 2026-12-24 23:43–23:52 手动重打三端包至 `work/out/dist/`（iOS 用 Actions run #23 `51617419600`，`head_sha=e59f152`），随后明确授权「以 dist 中的新安装包为 release 包，发布 0.1.5」。已推送注解标签 `v0.1.5`（tag 对象 `31392136…` → 提交 `9913657`，该提交与出包 `e59f152` 代码/资源完全一致）并创建正式 Release <https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.5>（id `496328595`，`latest`，非草稿/预发布）。Release 上严格 5 个资产（`ImoutoLife-0.1.5-windows-amd64.zip` 94,207,051 B / `32c993e2…`、`ImoutoLife-0.1.5-windows-amd64-setup.exe` 88,222,604 B / `8e7354a9…`、`ImoutoLife-0.1.5-android-arm64.apk` 91,729,792 B / `e03008bf…`、`ImoutoLife-0.1.5-ios-arm64-unsigned.ipa` 112,220,225 B / `e0e3f8d5…`、`SHA256SUMS.txt` 415 B / `409d326b…`），GitHub 服务端 `digest` 与 `size` 全部核对与本地一致，`SHA256SUMS.txt` 回读逐字节一致；未上传 engine-only IPA 或 `.idsig`。Release Note 顶部有 `PLAYER_GUIDE.md` 链接、手柄标为试验性、含新 SHA-256、无基准验证字样。资产上传阶段用户改为手动上传，交接过程中曾出现短暂 `starter` 占位交叉，最终以 GitHub 服务端 `uploaded` 状态与 SHA-256 digest 复核全部通过。下方 12-24 各条「未发版/待重打」均为历史过程记录，以本条为最终状态。另一并行任务正在本工作区进行 `wolf-shell` / `wolf-render` / `wolf-audio` 改动（未提交，不在 `v0.1.5` 包与标签内），请勿误提交或回退。

* **2026-12-24 `v0.1.5` 移动端图集溢出与渲染卡顿四项热修（合入 0.1.5，用户手动重打包后再验收发版）**：
  ① `GameView.gd` 将桌面与移动端统一为 `ATLAS_MAX_PAGES := 24`（按需懒分配），修复移动端沿用 16 页上限在夜间多图层过场触发 `AtlasMissReason::Full` 导致高 Z 衣服层延迟与连帧清表重传；② `wolf-gdext` 在 `frame()` / `prewarm_draw()` 消费 `atlas.take_warnings()` 写入 `game.diagnostics` 并按 `1 / 每 60 次` 节流输出 `godot_warn!`，补齐图集溢出静默盲区；③ `GameView.gd::_sync_atlas()` 移除 `is_oversized` / `atlas_oversized` 强制重建分支，同尺寸 `1024×576` 独占页换图复用 `ImageTexture.update()` 并按尺寸池化临时 `Image`（上限 4 档）；④ `Assets` 新增有界 `texture_sizes` 元数据缓存（2,048 条）使 `texture_size()` 淘汰后免重解码，`PagedAtlas::add_asset_region()` 在整图区域（`src == [0, 0, w, h]`）入图集后调用 `evict_non_base()`，消除非底图双份驻留且保留 `WOLFDLT1` 底图与多格精灵表。门禁：`cargo fmt --check`、桌面与 `aarch64-linux-android` `clippy -D warnings`、隔离根离线 `cargo test -q --workspace`（`wolf-game` 481、`wolf-gdext` 23，含 4 个新增单测）、`build-godot.sh` + `smoke-godot.sh` 27 套全绿（含 `1024×576` 独占页复用与池化回归）、`wolf-cli verify`（PASS 64 / 1 SKIP）、`release_audit --repo-scan`（`leaks=0`），`work/Data/Save/System.sav` 保持干净零售基线（`aaf62fc5…`）。未建 tag/Release、未重打包（待用户手动重打）。

* **2026-12-24 新增统一玩家操作指南与 Release Note 口径约束（仅文档，不改包内二进制）**：新增根目录 `PLAYER_GUIDE.md`（仿姊妹作 7 章节结构，内容全部按本仓库源码核实：真实快捷键、触控阈值/手势、手柄映射与未接线边界、标题存档页导入导出规则、各平台真实存档目录、NSIS 卸载保留 `Save` 机制、Godot 前端不挂载 Mod 目录的边界与 `wolf-cli --mod` 目录规则、黑匣子 `user://` 路径与切后台恢复逻辑）。`README.md` / `README_EN.md` 与 `CHANGELOG.md` 同步链接并注明手柄适配为**试验性功能**。GitHub Release Note 草稿在 `work/out/RELEASE_NOTE_v0.1.5.md`（不入发布资产目录），顶部含 `PLAYER_GUIDE.md` 链接、手柄明确标试验性、全文不含基准验证/计分字样。仍遵守「用户人工验收通过后再发版」闸门。

* **2026-12-24 `v0.1.5` 版本号升至 `0.1.5` 且三端正式包已重打（待用户人工验收，未发版）**：
  `Cargo.toml`/`Cargo.lock`/`APP_VERSION_FALLBACK`/`export_presets.cfg`（`versionCode`/`build=105`）/
  两份 README 已同步到 `0.1.5`，`CHANGELOG.md` 已改为 `## [0.1.5] - 2026-12-24` 并补齐缺漏条目。
  版本提交 `e7cf7c8` 已推 `origin/master`。三端正式包经 `package_tui --profile release --version 0.1.5`
  全量重打（iOS 用 `e7cf7c8` 上的 Actions run #22 + 本地干净 Data 注入），TUI `--verify` 与四路
  `release_audit` 全绿；Windows 隔离副本无头 180 帧 `[build v0.1.5]` exit 0，Android 正式证书
  `568b54bb…`（可直接覆盖 0.1.3/0.1.4），iOS 为 `0.1.5`/`105` 完整无签名 IPA 且只含零售 `System.sav`。
  待上传的 5 个文件在 **`work/out/release-upload-v0.1.5/`**（字节数与 SHA-256 已回填 `CHANGELOG.md`）。
  按用户要求**人工验收通过前不建 tag / Release、不上传资产**；验收后发版建议用注解标签，并仅上传
  暂存目录 5 个文件（详见 `HANDOFF_PROGRESS.md` 最新条目）。

* **2026-12-24 `v0.1.5` 发版前热修完成（基于 `a2f39dd` 工单 12 项，未发版，待验收后发版）**：
  完成工单 Batch 1–4：`S3-01`/`S3-02`/`S3-03`/`S3-05`/`S3-06`/`S3-08`（回标题保留/重建
  `base_save`、静音后 BGM 记录重建、读档重置 CE258 沿状态、输入与 SE flush 清理与
  `boot` 错误留痕、直调 `load_save` 重置突袭 HUD、`switch_map` 成功解析后再停协程）、
  `S4-01`（元数据淘汰保护缓存驻留键 + 命中补录来源/深度）、`SEAM-01`（非 span `Hide`
  回退 `cmd.number` 不读 `args[0]`）、`S5-01`（Android 仅读随包 `Lolita.ttf`，不再启动读
  `/system/fonts` 大 TTC）、`S6-08`（QuickDock 15s 孤儿触点超时）、`S6-01`/`S6-02`
  （冻屏浮层按逻辑态恢复 + 释放视口断开 `frame_post_draw`）、`BASE-01`（缺
  `BasicData/{Game,TileSetData,CommonEvent}.dat` 时跳过视觉基线，修复空目录已存在时
  离线门禁变红）。门禁：桌面与 Android `clippy -D warnings`、隔离根离线
  `cargo test -q --workspace`（exit 0）、12 个新增 Rust 单测与 GDScript 新增回归、
  Godot 无头冒烟（`smoke` `pictures=4 sprites=4`，6 个存档脚本另用隔离夹具实跑全过）、
  实数据 `wolf-cli verify`（PASS 64 / 1 SKIP）与 `m14` 两项像素基线、`release_audit`
  `leaks=0`、`tools` 49/49、`tools/package` 71/71 全绿。`work/Data/Save/` 保持仅零售
  `System.sav`（`aaf62fc5…`）。`godot/bin/wolf_gdext.dll` 已用 debug profile 同步重编
  （gitignore，发版打包会重编发布 profile）。六条契约与性能红线均未破，`S4-04` 及剩余
  P2/P3 延后至 `v0.1.6`；**未创建 `v0.1.5` tag / Release、未上传资产**。常规清理删除
  `target/release`、`target/debug/incremental` 等可重建产物后 `du -sh .` = **2.3G**
  （`work` 1.8G：`work/Data` 182M / `work/out` 1.6G；`target` 473M）。明细见 `HANDOFF_PROGRESS.md` 与 `CHANGELOG.md` 顶部条目。

* **2026-12-23 文档对齐审计与屏蔽目录清理（未发版，不改玩法与存档语义）**：
  `docs/research/` 已加入 `.gitignore` 屏蔽清单（与 `plans/`、`reviews/`、`攻略文档/`、
  `相关链接.txt` 同列）；`docs/research/gpt-reports/` 7 份原始调研报告移出 Git 索引
  （保留本机，§7 的采信/推翻清单是入库口径）；删除已落地/已放弃的旧工单 3 篇，
  其余 19 份本地文件因仍被引用或属当前发包线而保留。全仓死链修正 20+ 处
  （`docs/wiki文档/` 旧目录名、`docs/M3_*` 前缀、`tint.rs` 双前缀、姊妹作仓库绝对路径、
  已删除的 `work/out/T13_OLD_BUG_DOC_AUDIT.md`、被忽略文件引用等），相对链接校验
  163 个文件 **0 断链**。事实订正：`README`/`README_EN` 的「100% 像素」→ 实测 99.779%、
  「双端」→ 三端、F2/F3/F4 拆成前端键位与 CLI 模拟器键位；`CONTRIBUTING.md` 补齐
  fmt/clippy/release_audit/tools 49/49/tools-package 71/71/smoke 27 套闸门与发布授权、
  iOS 只发 full IPA 两条硬规则；`CHANGELOG.md` 补 0.1.5 性能与加固线（此前 12-20~12-23
  完全未记录）；`PACKAGING.md` 补 §8.19/§8.20；`PROJECT_ASSETS.md` 代码规模刷新为
  232 .rs / 152,405 行 / 1,568 `#[test]`；`ASSETS.md` 补字体子集；
  `IOS_PRIVATE_BUILD.md` 补 0.1.5 engine-only IPA（20,873,770 B，**仅中间产物**）；
  `GODOT_MIGRATION.md`/`GODOT_DEBUGGING.md` 补 0.1.5 前端线；`ENGINE_BEHAVIOR.md`
  §1.6 标注 wgpu 仅为 CLI/legacy 路径、§3 `OPEN-05` 收窄到与 §1.4 自洽；新增
  `docs/milestones/M10_PERF_0.1.5.md`。现行文档与测试注释的 `WOLF_DATA_ROOT=work/Data`
  统一改成绝对形式，避免相对路径静默 skip 的假全绿。**基线偏差（非本轮回归）**：
  默认 `cargo test -q --workspace` 在本机 exit 101、红 46 项，`git stash push -- crates/`
  在 `b0ee5bb` 上同样失败——根因是玩家游玩覆盖了 `work/Data/Save/`（`System.sav`
  sha256 `cff0f84e…` ≠ 零售备份 `aaf62fc5…`）；换回干净零售档后 `wolf-game` 由 44 红降到
  12 红，剩余 12 项是长期记录的既有差异。**未擅自覆盖玩家存档**，已把两条例外写进
  AGENTS.md §2。验证：`cargo fmt --all -- --check` 通过、`release_audit --repo-scan`
  `leaks=0`、`tools` 49/49、`tools/package` 71/71 全绿、文档相对链接 0 断链。
  清理：删除本轮探针（`work/out/datacheck/` 175 MB 数据副本、`work/out/_*.py`、
  `target/debug/examples`、`target/test-scratch`），清理后 `du -sh .` = **1.8G**
  （`work` 1.6G / `work/Data` 184M / `work/out` 1.4G / `target` 81M）。
  未创建 tag/Release、未上传资产。

* **2026-12-23 `work/Data/Save/` 恢复干净零售基线（经用户确认，未发版）**：
  玩家存档先全量备份到 `work/out/player_saves_backup/2026-12-23_player_session/`
  （附字节数与 sha256 清单），再把 `work/Data/Save/` 恢复为**只有零售 `System.sav`**
  （155,615 B，sha256 `aaf62fc5…`，同 `work/out/retail_saves/System.sav`），不含任何
  `SaveData*.sav` / `.prev`。两方案实测：仅零售 `System.sav` = `wolf-game` 946 passed / 12 failed；
  再加安装目录那两份 2026-12-19 游玩中间态 = 937 / 21，故取前者。**整套 workspace 实数据
  由 46 failed 降到 13 failed（1,555 passed）**，剩余全是长期记录的姊妹作期望差异；
  隔离根离线门禁 `WOLF_DATA_ROOT="$PWD/work/out/no-data-for-tests" WOLF_GAME_DIR="$PWD/work/out/no-such-game"
  cargo test -q --workspace` **exit 0 全绿**。另注意 `crates/wolf-save/tests/typed.rs` 只读
  Steam 实机存档（`the_tables_hold_the_numbers_the_game_ships` 属既有差异），本次验证**未改动**
  玩家 Steam 存档。新约定已写入 AGENTS.md §2 与 docs/REFERENCE.md §4：真实数据根下跑测试会往
  `work/Data/Save/` 写新存档，跑完要恢复干净基线。

* **2026-12-23 `0.1.5` Batch A 发包前 14 项整改（未发版）**：
  QuickDock/Toast/徽章已移出顶部 HUD，补齐外边收起抬手吞噬与多指吞并；Backlog 只由主滚动触点驱动并在 100 ms 停顿后清惯性。图集失败不再提交 generation，异步 BGM/BGS 后台取消恢复实际播放曲目，前台低内存立即恢复渲染而后台仍只 trim，Android `Lolita.ttf` 缺字时才懒挂 regular/bold 系统 fallback，GPU `UPDATE_ONCE` 冻屏抓帧临时隐藏三层浮屏。Rust 读档会停旧 BGS、命令单路径消费，回标题补齐缓存/侧栏/CE258/自动存档/SE 清理；iOS 大存档导出复制移到后台队列并迁移 iOS 14+ 导出 API。打包审计强制 iOS Data 验证、delta 媒体 staging 校验后原子替换、下载重定向强制 HTTPS。
  离线门禁：fmt/clippy、隔离 `WOLF_DATA_ROOT`/`WOLF_GAME_DIR` 的 workspace test、Godot 27 套无头脚本、`tools` 49/49、`tools/package` 71/71、`release_audit` leaks=0 全绿；六条红线未回退，清理后约 **1.7G**。**`needs-runtime`**：Android 子集 APK 触控/懒字体/内存，PC S3a 滤镜与 1% Low/读档 BGS，iOS Actions 编译与导出响应。未启动实机、PresentMon、输入或 ADB，未创建 tag/Release。

* **2026-12-21 图集延迟 / 1% Low 离线优化（未发版，性能目标待实测）**：
  `_sync_atlas()` 以 total revision 做 `O(1)` 稳态早退；普通图集页固定为 `1024×512` / `1024×1024` 两档纹理，同档内容更新不再重建 GPU 纹理，单页跨 512 行只 resize 一次，全部页面共享一个临时 `Image`；`IDLE_RECLAIM_AFTER_FRAMES` 提至 900 帧，场景切换主动回收不变。`--log-perf` 新增超 16 ms 的 `perf-spike`，拆出 wolf、copy、upload、rebuild/resize 与 draw 耗时。
  离线门禁：fmt/clippy、空数据根 `cargo test -q --workspace`、27 套 Godot 无头冒烟、`wolf-cli verify` PASS 64 / 1 SKIP、`release_audit` leaks=0、`tools` 49/49、`tools/package` 68/68 全绿。120 帧无头探针为 `atlas_pages=4 / sync_uploads=4 / sync_MiB=10.5 / atlas_revision_changes=1`；固定档使累计上传字节高于旧 7.0 MiB，是否仍满足 S3b Peak `+5 MB` 门必须实机确认。**`needs-runtime`**：S3b 夜间 UI `≤50 ms`、S3a/S3b 1% Low `≥57.5–58.5 FPS`、P99 `≤17.2 ms`、峰值内存回退与视觉无闪烁；Android 真机、`Lolita.ttf` 子集安装及 LWSMF/Steam 基准仍未执行。清理后仓库 **1.7G**（`work` 1.6G / `work/Data` 184M / `work/out` 1.4G / `target` 24M）。

* **2026-12-20 图集内存回收、Android 中文字体回退与 Lolita.ttf 子集（未发版）**：
  `Assets` 差分底座引用计数/`load_for_atlas()`/`evict_non_base()`、`PagedAtlas` 12 活跃页阈值与 300 帧空闲回收、空槽复用及 `scene_epoch` 读档/切图回收已落地；桌面资产缓存曾试降 24 MiB，但 S3b 退化到 3.47 FPS，已恢复 **64 MiB**（S3b 60.00 FPS，perf 实证工作集 `asset_cache_bytes=57.1 MiB`、13 页）。Android 优先使用数据目录 `Lolita.ttf`（粗体共享 `FontFile` + `embolden=0.22`，保留系统 fallback），iOS/Windows CJK 校验同步加强。字体子集 11,949,844→772,332 B（2,248 字符、2,254 glyphs，约 -93.5%），原字体备份在 `work/out/font_subset_backup/`。
  门禁：fmt/clippy/离线 workspace test 全绿；`smoke-godot.sh` **27 套**全绿 exit 0；子集下 `text_probe --mode=check` 的 bundled Lolita gate PASS；`release_audit --repo-scan` leaks=0。2026-12-21 已用当前源码、64 MiB 桌面缓存、子集字体和干净零售 `System.sav` 重建默认 Windows `work/out/dist/godot/0.1.5` 及 ZIP/Setup；包内 `Data/Save` 仅 `System.sav`，`Data/Lolita.ttf=772,332 B`，发行审计与冒烟通过。已构建的子集包仍保留在 `work/out/dist/android/0.1.5-fontsubset`（APK 91,713,408 B）与 `work/out/dist/godot/0.1.5-fontsubset`。**未完成**：已安装手机 APK 仍为全量字体，手机工作暂停；Android 正式批次后续需安装子集 APK 并复验截图与 TTI/PSS，不能把旧包数字当作子集最终结果。清理可重建 Rust/Godot/模板源码与临时打包缓存后仓库 **1.7 GiB**（保留 dist、模板成品、数据与证据）。未创建 tag/Release。
  PC v1.1 历史报告（`reports/ImoutoBench_v1_m5_report.md`）为 S2 268.7 MB、S3b Peak 374.5 MB、综合分 **97.23**；新增 `scoring_version = 2.0` 后按冻结原始数据复算为 **112.65**（load 115.25 / smoothness 125.17 / efficiency 95.67），v1.1 分数保留为历史口径。235 MB / 300 MB / 100+ 旧目标仍未达到，S2 抖动告警继续披露。

* **2026-12-20 桌面 S3a/S3b 性能收口 + F1–F3（空闲降帧开关、GPU 冻屏、存档摘要/221 缓存、64 MiB 资产缓存、24 页图集，未发版）**：
  `IDLE_THROTTLE_ENTER_FRAMES=180`，桌面默认关/移动默认开（仅写 `user://frontend.cfg`），
  `--idle-throttle`/`--no-idle-throttle` 与 `WOLF_IDLE_THROTTLE` 覆盖；`QuickSettingsPanel` 5 行
  （`Rect2(222,102,580,372)`）新增「静止降帧」。冻屏改常驻 1024×576 `SubViewport` + `Texture2D`
  （gl_compatibility 下须用 `CLEAR_MODE_ALWAYS` 保持 alpha=1；非无头探针 1024×576 合成验证 PASS，
  `161/162` 零售注册地图不可达；无头保留 `get_image()` 回退；trim/exit 释放）。
  `SaveSummaryCache` 代际/指纹/负缓存 + `latest_slot` 代际缓存 + opcode 221 `Rc<SaveFile>` 缓存（16），
  存档稳态每帧 0 stat；桌面资产缓存 64 MiB；`PagedAtlas::set_max_pages` + gdext 接口，桌面 24 页。
  回归覆盖 5 行交互、桌面 200 帧不降帧、移动默认开、180 帧阈值、关闭立即唤醒、存档缓存/221/222/翻页/
  `set_max_pages`，并修掉 `frontend_touch_routing` 的启动时钟下溢。门禁：fmt/clippy/离线 workspace test 全绿
  （`wolf-game` 458 等）；smoke **27 套**全绿；`wolf-cli verify` PASS 64 / 1 SKIP；`release_audit` leaks=0、
  `tools` 49/49、`tools/package` 68/68；红线完好。ImoutoBench PC v2 综合分 98.10，ILM S3a/S3b 1% Low
  55.28/55.58、S3b 60.00 FPS，WOLF S2 5 轮中位数 62.38/57.35（保留披露 r2 尖刺）。本地 dist 已用最终代码重建并恢复
  基准存档；未建 tag/Release。桌面实机目视/点击持久化/静置 60 FPS 待用户确认。清理后 `du -sh .` 8.1G。

* **2026-12-20 修复 iOS 注入遇到本地存档失败（发布 Data 自动干净 staging，未发版）**：
  `tools/inject-ios-data.sh` 与 `tools/package-ios.sh --data-dir` 现在先调用
  `tools/package/release_data.py stage-ios`，按 `release-data.manifest` 只复制
  发行明文文件，使用 `work/out/retail_saves/System.sav` 覆盖本地 `System.sav`，
  并复制 `media.pak`；本地 `SaveData*.sav` 不再阻断打包，也不会进入 IPA。
  回归：`tools/package` **68/68**、`tools` **49/49**、Shell `bash -n`、
  `compileall`、`release_audit --repo-scan` `leaks=0`；污染 Data 端到端注入后
  `SaveData` 成员为 0，`System.sav` SHA-256 与零售模板一致；
  `work/out/dist/ios/0.1.5/ImoutoLife-0.1.5-ios-arm64-unsigned.ipa`
  `110,987,807 B` / `sha256=204f0706…` 已重建并更新 `SHA256SUMS.txt`。
  未创建 tag/Release。

* **2026-12-20 修复存档导入重启后文本空白（WolfText 静态段落缓存跨场景持有失效字体 RID，未发版）**：
  `WolfText._shape()` 缓存键加入 `font.get_instance_id()`；`GameView._reload_after_save_transfer()`
  （`reload_current_scene()` 前）与 `_exit_tree()` 开头调用 `WolfTextScript.clear_cache()`。
  回归覆盖新增于 `text_probe --mode=check`（两个字体实例必须产生两条缓存）与
  `frontend_hardening`（`_exit_tree` 清空段落缓存）。门禁：smoke 24 套全绿；离线
  `cargo test --workspace` 全绿；`wolf-cli verify` PASS 64 / 1 SKIP；`tools` 49/49、
  `tools/package` 67/67、`release_audit --repo-scan` leaks=0；实数据仅余既有
  `m18_t18_regressions` 历史差异。清理后 `du -sh .` 8.1G（`work` 7.7G / `work/Data`
  183M / `target` 377M；`work/out/godot-template` 6.5G 既有构建产物未动）。

* **2026-12-20 三端 `4.7.2-aggressive` 定制模板重编完成（基于 `f9fea8f`，含 `PERF-06` + 13 项 2D 零依赖模块裁剪，未发版）**：
  - **Windows**（本地 MSVC `lto=full`）：`godot_windows_template_release_x86_64.exe` `52,120,576 B` → **`40,628,224 B`**（**-11.5 MB / -22.1%**），PE `x86_64` 校验通过（`sha256=dda43c18…`）。
  - **Android**（本地 NDK `29.0.14206865` `lto=thin` + Gradle 复用 `D:\Dev\Cache\gradle`）：`android_release.apk` `21,775,866 B` → **`17,673,150 B`**（**-4.1 MB / -18.8%**，ZIP 115 条目通过，`sha256=360233e8…`），`libgodot_android.arm64.so` `56,326,888 B` → **`46,363,296 B`**（**-10.0 MB / -17.7%**，`sha256=166a99cb…`）。
  - **iOS**（GitHub Actions `ios-unsigned.yml` run **#18** `50586839072`，模板哈希 `af388a94f2f9a257`）：`ios.zip` `245,850,610 B` → **`226,600,724 B`**（**-19.2 MB / -7.8%**，ZIP 76 条目通过，`libgodot.a` 原始 `176,961,840 B` / 压缩 `70,748,264 B`，`sha256=8bc658ff…`），已校验落盘至 `work/out/godot-template/out/4.7.2-aggressive/ios/` 并同步 `ios.template.json`。
  - **iOS Actions 修复与重跑（`3590f72` / run #19 `50591517847`）**：已修复 `tools/package-ios.sh:630-643`（无 `--data-dir` 的 engine-only 审计用 `--platform generic`，带 `--data-dir` 保持 `--platform ios`）并补回归测试（`tools/package` **67/67**）。run **#19** 命中模板缓存 `af388a94f2f9a257`，8m12s 全绿并通过 `ios_actions.py` 下载新 engine-only IPA 至 `work/out/ios-actions/ImoutoLife-0.1.5-ios-arm64-unsigned-engine.ipa`（**`20,873,770 B`**，较 `0.1.4` `26,647,365 B` **-5.8 MB / -21.7%**，`sha256=29549f01…`）。`tools/build-godot-template.sh` 暂未改 `GRADLE_USER_HOME` 覆写，避免模板哈希失效触发重编。未创建 tag/Release。

* **2026-12-20 全链路深度性能优化 Phase 1–3 与 CI 修复（基线 `80aaa46`，未发版）**：
  已完成 `work_order_80aaa46_perf_overhaul_p1_p3.md` 全部代码项与 Python 3.11+ `pack_review_bundle.py` CI 修复：
  - **Phase 1（1% Low 止血）**：`PagedAtlas` 单页 LRU + HUD 小图 1–2 页 pinned tier + 全宽背景独立只读页；`Atlas` 增量 `content_extent` / Best-Fit / 直接子矩形 blit；`wolf-gdext` `atlas_scratch` 复用；`Assets` 单次 `into_decoder`、单遍掩码拷贝、安全 O(1) LRU（差分命中 touch 底座）、`media.pak` 顶层松散快照与元数据 25% 淘汰；`GameView.gd` `WorkerThreadPool` 异步 BGM/BGS 解码（带代际校验）、WAV PCM 真实记账、7 个高频 UI SE 延迟预热与 VSync 58–62 Hz 安全解除双 60 Hz 拍频。
  - **Phase 2（RAM 压降）**：`FontMetrics` 解析完 ASCII/Unicode advance 表后立即丢弃 ~20 MiB 原始 TTC；Windows `GameView._load_font()` 改用 `SystemFont`（`Microsoft YaHei` 置顶，与 `msyhbd.ttc`/`msyh.ttc` 14–32px 基线/字宽 100% 一致）；iOS 去重共享字体；桌面 `DESKTOP_ASSET_CACHE_BYTES` 降至 `32 MiB` 且上传后经 `ack_atlas_page_uploaded` 释放 Rust 只读/满页 CPU 像素背板；`tools/build-godot-template.sh` `aggressive_flags()` 补齐 13 项 2D 零依赖模块裁剪（含目录自检过滤）。
  - **Phase 3（零分配热路径与渲染管线）**：`wolf-gdext` 扁平精灵 FFI 通道（`12` floats / `4` ints）+ Rust 侧稳定 `z` 排序；`GameView.gd` 零分配双指针归并绘制（移除 `sort_custom()`）、`_BlendBatch` 签名脏重绘、前端组件强类型直调、`_quick_dock` 桌面跳过/移动端脏标、零分配按键掩码；`DisplayFilterLayer` 改硬件 `BLEND_MODE_MUL` 消除全屏 `hint_screen_texture` 回拷；`WolfText` 静态描边常量；`wolf-vm`/`wolf-format`/`wolf-game` 完成 `foreground_event` 预计算、`set_sys_str` 相等短路、`expand_cow`、单遍 `picture_quads_paged_into`、`AutoEvents` 扁平向量、`TileMap::quads_slice`、`textpic::fingerprint` 短路、`media_pack` 栈缓冲探测 + `u64` XOR + CRC bitset。
  - **门禁全绿**：红线全部完好；`cargo fmt --check` / `cargo clippy --workspace --all-targets -- -D warnings` 零警告；离线 `cargo test --workspace` 全绿（`wolf-game --lib` **449/449**、`wolf-gdext` **22/22**、`wolf-format --lib` **89/89**、`wolf-vm --lib` **155/155**）；`wolf-cli verify` **PASS 64 / 1 SKIP**；`smoke-godot.sh` 24 套全绿；无头 `SaveData01` 120 帧实测 `sync_MiB=7.0`、`upload_max_ms=0.852`、`sync_avg_ms=0.011`、`draw_calls=1`、`wolf_avg_ms=0.331`；Shell/Python 双版本（3.10 + 3.14）`tools` **49/49**、`tools/package` **66/66**、`release_audit --repo-scan` `leaks=0`。待按需重编 `4.7.2-aggressive` 模板并复跑 `ImoutoBench` 30 样本基准。未创建 tag/Release。

* **2026-12-20 `v0.1.5` 终极收口（安全加固 + 性能/内存优化，未发版）**：
  三分片全部 **8 P1 + 25 P2** 安全加固已分批合入并推送（`e0b2891` Batch A / `48b9f2c` Batch B /
  `27123ce` Batch C），**`PERF-01`～`PERF-05`** 已合入并推送（`ced588d` Batch D：`PagedAtlas`
  `1024×1024`/页 + 桌面 `64 MiB` `AssetCache` + `24 MiB` `audio_cache` + `draw_revision` + 性能埋点）。
  验证全绿：`fmt`/`clippy` 零警告、`wolf-cli verify` **PASS 64 / 1 SKIP**、`smoke-godot.sh` 24 套全过、
  `tools` **49/49**、`tools/package` **66/66**、`release_audit --repo-scan` `leaks=0`；无头 `SaveData01`
  120 帧实测 `atlas_pages=3`、`sync_MiB=8.3`、`upload_max_ms=0.965`、`draw_calls=1`、
  `wolf_avg_ms=0.358`。`PERF-06`（`tools/build-godot-template.sh` `aggressive_flags()` 切
  `text_server_fb` 与裁剪无用模块）脚本已就绪，本地 `out/4.7.2-aggressive/` 保留现有模板未覆盖，
  待按需触发三端模板冷构建并复核中日文换行视觉与 S1/S2/S3a/S3b 桌面基准。未创建 tag/Release。

* **2026-12-19 项目空间清理（AGENTS §7）**：清理 Rust 缓存/符号、临时 zip 暂存
  `work/out/portable`、历史日志/探针产物、空目录与 `tools/**/__pycache__`，并按用户
  确认移除 `0.1.4` 旧版包（`work/out/dist/*0.1.4*` 与 `work/out/ios-actions/*0.1.4*`）；
  保留 `work/Data`、`work/out/dist`（仅 `0.1.5` 产物）、定制模板、Android keystore 与
  可运行 `target/debug/*.exe`。`du -sh .` 由 **2.8G** 降至 **1.6G**（`work` 1.5G /
  `work/Data` 183M / `work/out` 1.3G / `work/out/dist` 775M / `target` 18M）。

* **2026-12-18 三端默认使用 aggressive 定制模板与 Android SDK 探测（未发版）**：
  新增 `tools/package/custom_template_lookup.sh`，`package-godot.sh` /
  `package-android.sh` / `package-ios.sh` 默认自动发现
  `work/out/godot-template/out/*-aggressive/` 下最新且非空的对应模板，优先级为
  显式 `--template` → `GODOT_TEMPLATE_*` → 最新 aggressive → 官方模板回退；
  找到定制模板后不再要求同版本官方 `export_templates`。Android debug/release
  分别写入 `custom_template/debug` / `custom_template/release`；
  `package-android.sh` 自动探测并导出 `ANDROID_HOME` / `ANDROID_SDK_ROOT`，
  TUI 仪表盘/预检同步显示 Android SDK 与“定制/官方回退/缺失”模板状态。
  模板编译一次即可复用，每次打包只临时修改并恢复 `godot/export_presets.cfg`，
  不重编模板。验证：Python `tools` 37/37 + `tools/package` 59/59、全部 Shell
  `bash -n`、`py_compile`、`release_audit --repo-scan` `leaks=0`；
  在官方模板目录为空的隔离环境下，Windows 与 Android debug 均未传 `--template`
  真实导出成功（exe `0.1.5.0`、APK `versionCode=105`/`versionName=0.1.5`），
  预设自动恢复、Android staging 自动清理。未触发 Actions run，未创建 tag /
  Release 或上传发布资产。

* **2026-12-18 RayBurst 优先下载与导出预设版本同步（未发版）**：`tools/package/ios_actions.py`
  的 Actions artifact 下载在 RayBurst 配置可用且可达时优先走本地下载（先 Aria2 JSON-RPC
  `127.0.0.1:29100`，再 Extension API `127.0.0.1:29110`），任何缺失/不可达/取消/超时/失败
  自动回退内置 HTTP；配置优先级：本机 RayBurst `config.json` 自动探测 → 未跟踪
  `work/out/rayburst.json` → `RAYBURST_*`/`LWSMF_RAYBURST_*` 环境变量 → helper 参数；仅回环地址，
  密钥不打印。TUI 仪表盘新增 RayBurst 状态、菜单 `[r]` 配置（`save_local_rayburst_config`，
  Windows 仅当前用户 ACL）与 `--no-rayburst`。`tools/package/export_preset_template.py` 扩展
  `--set`/`--set-raw`，`package-godot.sh`/`package-android.sh`/`package-ios.sh` 在导出前临时写入
  本次 `--version` 对应的 Windows `file_version`/`product_version`、Android
  `version/name`/`version/code`、iOS `application/short_version`/`application/version`
  （versionCode/build 按 `major*10000+minor*100+patch`，`0.1.5` → `105`），退出时由 trap 恢复
  `godot/export_presets.cfg`，修复 `--version 0.1.5` 被旧 `0.1.4.0` 预设守卫中止的问题。
  验证：Python `tools` 33/33 + `tools/package` 58/58、全部 `tools/**/*.sh` `bash -n`、
  `release_audit --repo-scan` `leaks=0`；本机 RayBurst 探测可达（`rpc:29100`）；
  `package-godot.sh --version 0.1.5 --skip-build --no-setup` 真实导出成功，exe
  `FileVersion`/`ProductVersion` 为 `0.1.5.0` 且预设自动恢复为 `0.1.4.0`；
  `package-android.sh --version 0.1.5 --debug --skip-build` 真实导出成功，`aapt` 读取
  `versionCode=105`/`versionName=0.1.5` 且预设恢复。未触发真实 Actions run，
  未创建 tag/Release 或上传发布资产。

* **2026-12-18 三端发布工具链与 iOS Actions 改造（未发版）**：TUI `ios` profile 改为
  **GitHub Actions（`ios-unsigned.yml`，macOS runner + aggressive iOS 定制模板）构建 engine-only IPA
  → 本地 `tools/inject-ios-data.sh` 注入 Data 生成 full IPA**，不再要求本机 macOS/Xcode；
  `all` 宏纳入 iOS（`cli → playable → godot → android → ios`，复用 packaged Data）；新增
  `tools/package/ios_actions.py`（标准库触发/轮询/校验/下载，凭据含 `GH_TOKEN`/`GITHUB_TOKEN`/
  `work/out/github_token.txt`/`gh`/Git Credential Manager，`--run-id` 复用与 `--dry-run` 不联网）、
  `--ios-ref`/`--ios-run-id`、字体自动探测、注入后 `SHA256SUMS.txt` 更新，以及三端环境仪表盘
  （官方导出模板、Rust Android target、GitHub Actions 就绪度、iOS 字体、Android
  debug/release keystore 存在性）。模板复用：Windows/Android 直接复用本地 aggressive 模板，
  iOS Actions cache key 与包版本无关，且 `ios_actions.py` 在本地模板哈希匹配时跳过模板 artifact
  重复下载。工作流新增
  `version`/`request_id` inputs 与 `run-name` 并透传 `--version`；`tools/package-ios.sh` 仅保留为
  Actions runner/本机诊断底层脚本。验证：`py_compile`、`bash -n`、YAML 解析、`release_audit --repo-scan`
  `leaks=0`、Python `tools` 30/30 + `tools/package` 45/45、`ios`/`all` dry-run exit 0、GitHub 只读认证
  `source=git-credential`。未触发真实 Actions run，未创建 tag/Release 或上传发布资产。

* **2026-12-18 CI 修复（P2 验收后续）**：`.github/workflows/ci.yml` 的 Godot Windows 下载改用
  `python -m zipfile -e`（Git Bash 无 `unzip`）；`tools/package/test_packaging_helpers.py`
  换行版本号用例由 `exec "$0"` 改为 `exec bash "$0"`，避免 Linux 下 0644 脚本 `Permission denied`
  且兼容 Windows 参数转义。Python `tools` 25/25 + `tools/package` 27/27 通过。

* **2026-12-18 两阶段整改阶段二 P2-W1–P2-W4 落地（基线 `d6093022`，未发版）**：
  按 `docs/reviews/work_order_d6093022_two_phase.md` 完成安全纵深加固与长尾收口：`wolf-format` 全部解析器
  补 checked 运算/显式输出上限/路径与 DAG 边界；`wolf-vm` 事件表改 `BTreeMap`、Opcode 121 帧预算恢复、
  字符串 1 MiB 上限与稀疏 `sys_strings`；`wolf-save` 保留原始名称字节、补哨兵与克隆提交；`wolf-game`
  存档/补丁路径限定、饱和算术、Mod/编码/扩展名修复；`wolf-render`/`wolf-audio` 完成文本清理、设备限额、
  同曲音量、BGS、解码限额与无分配回调；CLI/launcher/gdext/Godot 完成 `args_os`、原子写、诊断只读、
  延迟 SE、日志脱敏与选择器暂停；打包工具补临时名/锁/符号链接/Keystore/超时清理。
  - 独立审计的阻断项已修复：`frontend_hardening.gd` 已接入 `smoke-godot.sh`（27 套）并提交 `.uid`；
    `m16_old_bug_review`/`m16_runtime_state` 仅 `NotFound` 跳过；`mps` 截断层负例与 Huffman worst-case
    上限、`assets` 目录遮蔽、`m3_event_*` 首错吞掉、`package_tui` 锁超时均已收口。
  - 门禁：`cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets -- -D warnings` /
    `WOLF_DATA_ROOT=<不存在路径> cargo test --workspace` 全绿；`wolf-format`、`wolf-cli`、`imouto-launcher`
    与 `m16`/`m3_event_*` 实数据用例通过；`wolf-cli verify` PASS 64 / 1 SKIP；release-dist 构建通过；
    Python `tools` 25/25 + `tools/package` 27/27；`release_audit.py --repo-scan` `leaks=0`；`smoke-godot.sh`
    27 套全绿（`pictures=4 sprites=4`）。已知 `SaveData01.sav` 历史覆盖仅影响 `wolf-save` 2 条 fixture。
  - 清理后 `du -sh`：`.` **1.5 GB**、`work` 1015 MB、`work/Data` 183 MB、`target` 410 MB。
    未创建 tag / Release 或上传发布资产。

* **2026-12-18 两阶段整改阶段一 P1-W1–P1-W4 落地（基线 `d6093022`，未发版）**：
  按 `docs/reviews/work_order_d6093022_two_phase.md` 完成 4 个原子提交（`0279147` P1-W1 打包 token 校验、
  manifest 白名单防存档泄漏、离线审计门禁与 CI 最小权限 / `2f63b8f` P1-W2 版本正则、work/out 删除边界、
  NSIS/Ghidra/模板输出加固 / `e37c896` P1-W3 原子 `.prev` 存档、导入 `System.sav` 后防退出覆盖、读档/回标题
  状态重置、Opcode 222 与全屏缩放 / P1-W4 本提交 iOS 选择器取消与后台 64 MiB 流式拷贝、Android 清单校验、
  原子替换回退与低内存缓存清理）：
  - 红线零偏移：`window/handheld/orientation=4`、`gradle_build/use_gradle_build=false`、六大引擎契约、
    桌面选项行高 `27.0 px` 均完好；`work/Data` 与 `godot/icon_titlebar*.png` 未改。
  - 门禁：`cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets -- -D warnings` 通过；
    `WOLF_DATA_ROOT=<不存在路径> cargo test --workspace` exit 0（带 `work/Data` 实数据仅余历史已记录的
    `m18_t18_regressions::hidden_and_transparent_pictures_do_not_report_hover` 期望差异，非本轮回归）；
    Python `tools` 23/23 + `tools/package` 23/23 通过；`release_audit.py --repo-scan` `leaks=0`；
    `tools/**/*.sh` `bash -n` 全通过；`smoke-godot.sh` 25 套全绿（`pictures=4 sprites=4`）。
  - 清理 `target/debug/incremental`、`target/release`、`target/ver6`、`work/out/saveprobe` 与临时探针后
    `du -sh`：`.` **1.5 GB**、`work` 1015 MB、`work/Data` 183 MB、`target` 391 MB。
    未创建 tag / Release 或上传发布资产。

* **2026-12-16 `397a3828` 第二轮盲审收口整改 R2-W1–R2-W6 落地（未发版）**：
  按工单 `docs/reviews/work_order_round2_audit_397a3828_remediation.md` 完成 22 项已复核缺陷（12 P1 + 8 P2 + 2 P3）与 5 处互补边界，分 6 个顺序原子提交落地（`7c6966f` R2-W1 存档解析 OOM 预算与导入回滚/规范化 / `ac82637` R2-W2 `_bg_resume` 竞态、显存裁剪与静止降频 / `02b5392` R2-W3 移动端输入状态机、浮层重置与 Android 解包取消 / `91bbe99` R2-W4 iOS 文件选择器 `request_id` 与临时文件闭环 / `55b6f19` R2-W5 隐私脱敏、iOS CI 内容寻址与跨平台打包修复 / R2-W6 假绿测试清理、`smoke-godot.sh` 25 套与 `ci.yml` `godot-headless` 零数据门禁）：
  - 红线零偏移：`window/handheld/orientation=4`、`gradle_build/use_gradle_build=false`、六大引擎契约、桌面选项行高 `27.0 px` 均完好，`work/Data` 未改。
  - 全量门禁：`cargo fmt` / `cargo clippy --workspace --all-targets -- -D warnings` / `WOLF_DATA_ROOT=no-such-dir cargo test --workspace` 全绿；`m17_ui_regressions` 23/23；`wolf-cli verify` PASS 64 / 1 SKIP；Python 单测 `tools` 21/21 + `tools/package` 17/17；`release_audit.py --repo-scan` `leaks=0`；`build-godot.sh && smoke-godot.sh` 25/25 全绿。未创建 tag / Release 或上传资产。

* **2026-12-16 `da945228` 全量审查复核整改 W1–W6 落地（未发版）**：
  按工单 `docs/reviews/work_order_audit_da945228_remediation.md` 完成 6 个顺序提交（`1ded76f` W1 Rust 安全防线 /
  `2268e1f` W2 静止降频与 60 Hz transcript 修订缓存 / `7f5a676` W3 手柄光标、安全区画布折算与触控路由 /
  `9aecb38` W4 后台恢复清理、黑匣子脱敏、ZIP/sav 安全与仓内隐私审计 / `b34cf34` W5 桌面窗口 F11/DWM 钳制、
  CI 门禁、iOS 排除图标与 `smoke-godot.sh` 接入 24 套无头测试 / `397a382` W6 文档与版本同步）：
  - 全仓红线完好：`window/handheld/orientation=4`、`gradle_build/use_gradle_build=false`、六大引擎契约与桌面选项行高 `27.0 px` 未动，`work/Data` 未改。
  - `release_audit.py --repo-scan` 覆盖除 `godot/addons/` 外全部跟踪文本文件且 `leaks=0`；`ci.yml` 新增 `tooling-and-audit` 自动门禁；`ios-unsigned.yml` 补 `fetch-depth: 0` 恢复模板 Artifact 复用。
  - 文档与工具元数据已对齐至 `v0.1.4`（iOS build 8、9 Cargo crates、24 套 Godot 无头回归）。未创建新 tag / Release 或上传新资产。

* **2026-12-13 `v0.1.4` 正式发版 + 既有 tag/Release 规范化（HEAD `9486630`）**：
  - 修复 `crates/wolf-game/src/choice.rs` 两处测试 `cargo fmt` 格式差异（`9486630`），
    GitHub Actions CI run `49090063817`（fmt / clippy / offline unit tests）全绿。
  - 将既有 `v0.1.0`–`v0.1.3` 统一为带说明注解标签（保持原提交 SHA 与日期不变），
    并统一 `v0.1.0`、`v0.1.2`、`v0.1.3` GitHub Release 标题、更新内容、SHA-256 资产表与升级说明。
  - 经用户授权创建注解标签 `v0.1.4`（指向 `9486630`）并发布 GitHub Release `480244829`
    （Latest），上传 5 项资产（Windows Setup/ZIP、Android 正式签名 APK、iOS 完整注入 IPA
    与 `SHA256SUMS.txt`，未含 engine-only IPA）。详见 `docs/milestones/M9_PACKAGE_0.1.4.md`。

* **2026-12-13 0.1.4 三端包体基于 `0492ede` 重建完成（已于 `v0.1.4` 发布）**：
  在 `ae2a063`（T1–T7 全平台适配，外部验收 ACCEPT）与 `0492ede`（两项 P3 补丁）
  之上重新生成 `WOLFDLT1` v2 无损媒体 staging（733 文件 / 70,907,383 B，
  `media.pak` 69,887,520 B）并完整重打三端 `0.1.4` 候选包：
  - **Windows**：便携 zip `98,549,673 B`（`a1145b2c…`）、NSIS 安装包
    `91,193,509 B`（`48a676a0…`）、`wolf_gdext.dll` `2,471,936 B`；
    `Imouto Life.exe --headless --quit-after 180` exit 0（`[build v0.1.4]`，
    T7 黑匣子实测生效）。
  - **Android**：正式 release 证书签名 arm64 APK `95,043,574 B`（`0efee425…`，
    证书 `568b54bb…` 与 0.1.3 相同，可覆盖升级，`versionCode=9` / `0.1.4`，
    `verify-apk --require-so` 144 条目/56 assets 通过）。
  - **iOS**：派发 `.github/workflows/ios-unsigned.yml` run `49086734592`
    （`0492ede`，命中定制模板缓存）产出 engine-only IPA `26,647,365 B`
    （`869b7920…`，仅留 `work/out/ios-actions/`），本地注入 Data +
    `NotoSansCJKsc-Bold.otf` 得 full IPA `116,761,513 B`（`2d25985a…`，
    38 条目 CRC 通过，`0.1.4` / build 8，左右横屏，0755）。
  - **总校验与清理**：`package_tui.py --profile verify --version 0.1.4` 汇总
    `checked=16 missing=0 failed=0 hashed=34 audit_failed=0`（三端
    `release_audit` 全绿）；清理 `work/out/delta`、`work/out/android/media.pak`、
    `target/debug/incremental`、`target/release` 后 `du -sh .` 为 **1.9 GB**。
  未创建 tag、Release 或上传发布资产。详见 `docs/milestones/M9_PACKAGE_0.1.4.md`。

* **2026-12-13 全平台适配 P0/P1/P2（T1–T7）落地（已验收、已重打包）**：
  按工单 `docs/plans/work_order_cross_platform_adaptations_p0_p1.md` 完成全部
  7 项改造，严格守住 `orientation=4`、`use_gradle_build=false`、
  `mouse_consumed_bits` 与桌面选项行高 `27.0 px` 红线：
  - **T1**：`choice.rs`/`game.rs`/`wolf-gdext` 新增触控选项行高 `36.0 px`、
    打开期 `choice_touch_layout` 锁定与底部消息框避让（标题图片菜单不变）。
  - **T2**：`GameView.gd` 后台音频切入静音防爆音，iOS 彻底 `stop()` 并置
    `stream = null`（含 SE）、恢复时重载并 `fposmod` 断点续播；非 iOS 保持
    `stream_paused`。
  - **T3**：`GameView.gd` 后台写入原子保活快照 `<save_dir>/_bg_resume.sav`
    （不进入存读档槽位），正常退出/回标题清理，冷启动验真并弹出极简单色
    恢复确认框。
  - **T4**：`Game::can_idle_throttle()` 经 `wolf-gdext` `frame()` 暴露，
    `GameView.gd` 连续 20 帧静止进入 `low_processor_usage_mode`（33ms），
    任意输入零延迟唤醒并在 `_exit_tree()` 复位。
  - **T5**：新增 `godot/scripts/GamepadCursorOverlay.gd`（黑白双描边虚拟右摇杆
    光标，不调用 `Input.warp_mouse()`，左键点击走 `mouse_latch |= 1`），并在
    `GameView.gd` 补齐安卓 B/返回 100ms 去重、蓝牙扳机自适应滞回与 60s 手柄
    防息屏。
  - **T6**：`GameView.gd` 增加 15s 孤儿触点清理与桌面窗口 16:9 可用区钳制
    （不放大用户缩小窗口、离屏复位主屏）；`game.rs` 触控下 `12004`/`12005`
    翻页箭头热区对称外扩至 `>= 44×64`。
  - **T7**：新增 `godot/scripts/CrashFlightRecorder.gd`（32 条 / `<= 8 KiB`
    环形黑匣子、异常退出备份 `last_crash_flight.log`、路径隐私脱敏），并接入
    `GameView.gd` 生命周期埋点。
  验证：`cargo clippy --workspace --all-targets -- -D warnings` 0 warning；
  `wolf-game --lib` 395/395 通过（含 T1/T4/T6 6 项新增单测）；`build-godot.sh`
  与 `smoke-godot.sh` 全绿（22 项检查 + `pictures=4 sprites=4`）；无头探针验证
  光标/黑匣子/窗口钳制 `failures=0`；`wolf-cli verify` PASS 64 / 1 SKIP；
  `release_audit --repo-scan` `leaks=0`。0.1.4 三端旧包尚未重打；未创建 tag /
  Release 或上传资产。

* **2026-12-11 0.1.4 三端打包与空间清理（未发布）**：
  版本提升到 `0.1.4`（Cargo / export 预设 / `APP_VERSION_FALLBACK` 同步，
  Android `versionCode=9`、iOS build `8`）。Windows 产出便携 zip
  98,517,977 B 与 NSIS 安装包 91,123,558 B（`release_audit` OK，打包后
  headless 180 帧 exit 0 且日志 `[build v0.1.4]`）；Android 产出正式
  release 证书签名的 arm64 APK 95,010,458 B（证书 `568b54bb…` 与 0.1.3
  相同，可覆盖升级，`versionCode=9`）；iOS 由 `ios-unsigned.yml`（run
  `48770986141`）出 engine-only IPA，本地注入数据得到 full IPA
  116,726,730 B（`0.1.4` / build 8，左右横屏，CRC 与 `release_audit`
  均通过；engine-only artifact 不作发布资产）。清理 0.1.2/0.1.3 旧包体、
  打包缓存与过期 iOS 模板后 `du -sh .` 为 **1.7 GB**（清理前 2.3 GB）。
  未创建 tag、Release，未上传发布资产。详见
  `docs/milestones/M9_PACKAGE_0.1.4.md`。

* **2026-12-11 打包控制台与批处理链路升级（未发布）**：
  仿照姊妹作 `release_packager.bat` / `release_tui.py` 链路升级
  `tools/package_tui.bat`、`tools/package_tui.py` 与
  `docs/release/PACKAGE_TUI.md`，并新增 `tools/test_package_tui.py`
  （9 tests）。`.bat` 启动器改用实际 Python 执行校验（绕过
  Microsoft Store stub、`DisableDelayedExpansion` 传参保护、
  `PYTHON_BIN` `.bat/.cmd` `call` 支持、`py -3` → `python` → `python3`
  并优先选择已装 Pillow 的解释器、交互退出不冗余 pause）。TUI
  新增可选 `rich` 状态仪表盘（含 `WOLFDLT1` 媒体 v2 与 `media.pak`
  新旧状态提示）、WSL `bash.exe` shim 过滤、NSIS/JDK/NDK 预检、
  `windows-all`/`all` 跨步骤动态接力 `--delta-src`、新增
  `media-stage` profile、`--verify` 联动 `tools/release_audit.py`
  与 Windows Low-IL 检查、Ctrl+C 进程树清理与 iOS IPA 自动发现。
  验证：Python 31/31 tests PASS、`release_audit --repo-scan`
  `leaks=0`、`git diff --check` 通过、`package_tui.bat`
  `--list`/`media-stage`/`godot`/`android`/`all` `--dry-run` 全部
  exit 0。未创建 tag、Release 或上传资产。

* **2026-12-10 M8 前端 UI/UX 首轮验收修补（未发布）**：
  基于 `f6881207` 验收报告修复 4 项 P1 + 3 项 P2：设置分段激活态
  改粗体无描边、关闭按钮 18px Bold 居中并悬停、右键/双指关闭；
  桌面隐藏 UI 恢复提示恢复 1.2 秒计时与绘制；快捷栏隐藏模式热区
  失效并在 `set_mode()` 时立即收起，展开态触控按下/拖动/抬手完整
  消费；设置面板拒绝标题页/存档页/子菜单/隐藏 UI；Backlog 会话镜像
  改用 transcript 后缀/前缀重叠增量，连续相同台词与 200 条滚动窗口
  不漏行；退出隐藏 UI 补释放保护。`frontend_ui.gd` 新增上述全部
  回归断言。验证：Rust `wolf-game --lib` 389 passed、Clippy/fmt/
  diff-check 通过、4 套 Godot 前端测试 failures=0、
  `smoke-godot` exit 0（`pictures=4 sprites=4`）、Python 5 套 22 tests
  PASS、17 个 Shell `bash -n` PASS、`wolf-cli verify` PASS 64 / 1 SKIP。
  清理后 `du -sh .` 为 **2.3 GB**（work 1.8 GB，其中 Data 183 MB、
  out 1.6 GB；target 390 MB）。未创建 tag、Release 或上传资产。
  详见 `docs/reviews/code_review_f6881207_m8_ui_ux_FIX_REPORT.md`。

* **2026-12-09 新增前端 UI/UX（M8，未发布）**：
  `BacklogOverlay`、`QuickDock`、`QuickSettingsPanel`、`FrontendConfig`、
  `DisplayFilterLayer` + 乘法护眼 shader、`TouchFeedback` 已接入
  `GameView`；支持安全区、输入互斥/释放保护、隐藏 UI、长按快进
  （注入 WOLF Ctrl 117）、触控涟漪、基础手柄映射与
  `user://frontend.cfg`。Backlog 在 `GameView` 内维护 200 条会话镜像，
  因此读档清空 runtime transcript 后仍能回看旧场景。前端 z 层级为
  1000/1100/1200/1300/1400/1500（Godot 上限 ±4096）。
  存档新增 `.sav.prev` 滚动备份/校验/恢复与 `load_failed` 弹窗，
  启动读档失败自动尝试备份；`media-raw` 改为 ≤8 worker 并行解码。
  新增 4 个 headless Godot 测试并纳入 smoke；`smoke-godot` exit 0
  （`pictures=4 sprites=4`），`wolf-cli verify` PASS 64 / 1 SKIP。
  默认 workspace 仍命中既有 `m17` 首夜提示夹具失败与 `wolf-audio`
  并行 scratch 竞态（单线程复跑 3/3 通过）。清理后 `du -sh .` 为
  **2.3 GB**（work 1.8 GB / Data 183 MB / target 390 MB）。
  未创建 tag、Release 或上传资产。详见
  `docs/milestones/M8_FRONTEND_UX.md`。

* **2026-12-06 真无损媒体包 v2（未发布）**：
  工单基线 `67426597`。`WOLFDLT1` 新增 Mode 3 稀疏透明掩码与深度 ≤3
  有界差分树；新增 `crates/wolf-game/src/bin/media-raw.rs`，以运行时同款
  Rust 解码器输出 RGBA，消除 Pillow/Rust JPEG IDCT 差异；JPG 纳入
  完整 VP8L 与 APP1/APP13/COM 剥离，三端统一 `standard-lossless`。
  本作真实媒体 733 文件 / 113,002,637 B → staging 70,907,383 B
  （full=261、mode1=287、mode2=10、mode3=113，depth 0/1/2/3 =
  323/191/141/78，跨目录 2）；`media.pak` 由 82,949,312 B 降至
  69,887,520 B（-15.75%）。671 张图像递归还原严格
  `max_channel_diff == 0`，62 条音频原字节直拷。Python 23/23、
  `media_delta` 11/11、`media_raw_cli` 6/6、
  `public_release_lossless_media` 4/4、fmt、Clippy、Godot smoke
  （`pictures=4 sprites=4`）、两个打包 dry-run、
  `release_audit --repo-scan`（`leaks=0`）与 `wolf-cli verify`
  PASS 64 / 1 SKIP 通过。完整 workspace 在真实数据下仍命中既有
  `m17` / `m18` / `m25` 夹具失败（详见 FIX_REPORT）；未修这些无关用例。
  TUI 只复用带 `schema=wolf-lossless-media-v2` 的 staging 报告。
  清理临时 staging/四个 pack/探针后 `du -sh .` 为 2.3 GB
  （work 1.8 GB，其中 Data 183 MB；target 389 MB）。未创建 tag、
  Release 或上传资产。详见
  `docs/reviews/lossless_delta_v2_media_compression_FIX_REPORT.md`。

* **2026-12-06 姊妹作可迁移特性第二批（未发布）**：
  P1.1 后台缓存回收：`Game::trim_memory_caches()` 清理解码资产、
  文本布局 quads 与存档摘要缓存，保留 VM、地图、消息、音频和当前存档；
  `WolfGame.trim_memory_caches()` 额外重置 CPU atlas。Godot 在
  `NOTIFICATION_APPLICATION_PAUSED` 清 atlas、音频缓存和存档返回纹理，
  不动冻结帧纹理。新增数据回归 `m8_android_touch` 7/7，smoke 输出
  `memory_trim_api=ok`。
  P1.4：Android adaptive icon 现行 312/432 前景安全区与浅色背景由
  `tools/test_android_icons.py` 固化（312×312 bbox、`(220,220,220)`）。
  P2.1：新增 `tools/run_godot_headless.py`，隔离编辑器设置、链接或复制
  导出模板与 keystore，检测目标产物、超时及 Godot 退出挂起，已接入
  Windows/Android/iOS 打包与 smoke import。
  P2.2：新增 `tools/release_audit.py`，拦截 slim/test/debug/开发插件/
  engine-only IPA 命名与归档内容，扫描绝对路径和联系方式泄露，校验
  checksums，并支持 `--repo-scan`；三端打包末尾自动执行。
  验证：Python 12/12、`cargo fmt --all -- --check`、`git diff --check`、
  `m8_android_touch` 7/7、`bash tools/smoke-godot.sh`
  （`pictures=4 sprites=4`）、`wolf-cli verify` PASS 64 / 1 SKIP、
  `release_audit.py --repo-scan` 输出 `leaks=0`。清理 headless scratch
  约 109 MB 与两份日志；当前 `du -sh .` 为 2.3 GB（work 1.8 GB，
  其中 Data 183 MB、out 1.6 GB；target 418 MB）。未创建 tag、Release
  或上传资产。

* **2026-12-06 姊妹作可迁移特性第一批（未发布）**：
  媒体发版改为单一无损包：`tools/package/slim_media.py` 重命名为
  `tools/package/lossless_media.py`，PNG 只在像素级无损 WebP 更小时采用，
  JPEG/OGG/MP3/WAV 原字节直拷；`--slim`、`godot-slim` / `android-slim`
  双轨与 `-slim` 文件名已从打包脚本、TUI 和现行文档移除。标准 profile
  现在会先 stage 无损媒体树，`--delta` 仍保留为精确 WOLFDLT1 路径。
  本作真实数据实测：733 个媒体文件 / 113,002,637 B →
  96,848,117 B（476 个 PNG 转无损 WebP，257 个复制）；逐项复核
  476 个 WebP PNG 像素一致、195 个 JPEG 与 62 个音频字节一致；打包后
  `media.pak` 为 92,226,816 B，Rust 图片解码 sweep 3/3 通过。
  Windows 侧补齐 `ICON_SMALL2` / `ICON_BIG` 与
  `GCLP_HICON` / `GCLP_HICONSM` 回退，保留 Godot 大图标；
  `godot/project.godot` 新增纯黑 boot splash、`allow_hidpi=true` 与
  `run/max_fps=60`。验证：`cargo fmt --check`、`cargo check -p wolf-gdext`、
  `cargo clippy -p wolf-gdext --all-targets -- -D warnings`、
  Godot smoke（`pictures=4 sprites=4`）、
  `wolf-cli verify` PASS 64 / 1 SKIP；全工作区测试仍有已知
  `SaveData01` / `m17_ui_regressions` 夹具漂移与 `wolf-audio`
  并行 scratch 竞态，均与本轮改动无关。详见
  `docs/HANDOFF_PROGRESS.md` 2026-12-06 条目。

* **2026-12-02 本机 Cargo 接入 `huacnlee/cargo`（开发环境，未改 CI）**：
  当前 Windows 用户的 `cargo` 已替换为
  `huacnlee/cargo 0.103.0-2`（内置 Cargo 1.102.0），原官方 Cargo 保存为
  `~/.cargo/bin/cargo.rustup.exe`；`~/.cargo/config.toml` 中新增
  `[build.gc]`，保留 USTC 镜像与 `[http] proxy=""`，并设置
  `CARGO_FORK_AUTO_UPDATE=0`。`cargo fmt`、全工作区 Clippy、离线
  workspace 测试、release 产物路径、两个打包 dry-run、Android
  `--release`/`--dist` 交叉编译均通过。C: 可用空间从 155.58 GiB
  降至 147.09 GiB，共享缓存 `~/.cargo/targets` 为 7.8 GiB。
  未修改任何 CI 工作流，未提交本机 Cargo 配置。详见
  `docs/reviews/huacnlee_cargo_adoption_FIX_REPORT.md`。

* **2026-12-02 横屏传感器整改与 0.1.3 pre-release（已发布，待真机验收）**：
  工单基线 `bee519fe` 已过时；`8f162ec` 早已移除固定的
  `stretch/aspect` 与 `handheld/orientation=0`，真正缺口是没有显式设置
  `orientation=4`。提交 `d122fb5` 在 `godot/project.godot:31` 启用
  `SCREEN_SENSOR_LANDSCAPE`，`GameView.gd:687,4038` 在非 headless 移动端
  补运行时设置，`package-android.sh` / `package-ios.sh` 与
  `godot/tests/smoke.gd` 增加配置闸门。Android `versionCode=8`、iOS
  build `7`，三端均用 aggressive 定制模板与同一份
  `standard-delta` 媒体包重打；媒体仍为 82,949,312 B /
  `8761e605...`。Windows 便携 ZIP 111,513,534 B / `a0b64eaa...`，
  NSIS 104,319,622 B / `b1ec92fa...`；Android APK 107,981,129 B /
  `46890edd...`，`screenOrientation=11`（Godot 对
  `SCREEN_SENSOR_LANDSCAPE` 的 Android `userLandscape` 映射），
  新证书 `568b54bb...`、v2/v3 与 zipalign 通过；iOS CI run
  `46850229447` 产出 build 7 full IPA 129,732,784 B /
  `5f5867df...`，iPhone/iPad 均同时含左右横屏、无竖屏项。
  iOS 工作流已改为按模板脚本哈希缓存 aggressive 定制模板；缓存未命中时
  会校验并复用上一轮成功 artifact。
  `cargo fmt`、Clippy、Godot smoke 与 TUI `failed=0` 通过；完整
  workspace 测试仍有已知 `SaveData01` 夹具漂移 target。pre-release
  `v0.1.3`（Release ID `466378645`，5 个资产；不上传 engine-only IPA）已发布，
  tag 指向 `c6335b8`；`v0.1.2` 仍为 latest 正式版。等待用户真机验收。
  详见
  `docs/reviews/sensor_landscape_investigation_and_workorder_FIX_REPORT.md`
  与 `docs/release/PACKAGING.md` §8.18。

* **2026-12-01 `bee519fe` 静态审查收口与三端标准发布包（本地待验收）**：
  原报告唯一 P3 实际是 `savegame.rs` 测试注释中的 `U+000C` 控制字符，
  已拆注释并删除，生产逻辑未改。Android `versionCode=7`、iOS build 6，
  版本名 0.1.3；屏幕方向配置移除固定 `stretch/aspect` 与
  `handheld/orientation` 覆盖，提交 `8f162ec`。`cargo fmt --check`、
  全工作区 Clippy 通过；
  `cargo test -q --workspace --no-fail-fast` 的 23 个失败均为既有
  `SaveData01` 夹具漂移。修复报告见
  `docs/reviews/full_static_code_review_bee519fe_FIX_REPORT.md`。
  `bash tools/smoke-godot.sh` 全绿（`pictures=4 sprites=4`、
  `load_save pictures=55`、`save_unchanged=ok`）。

  Windows 标准包使用 52,120,576 B aggressive 模板与同一份
  `standard-delta` Data；便携 ZIP 111,513,450 B / `471684a7...`，NSIS
  安装包 104,309,094 B / `47d354ae...`，`wolf_gdext.dll` 2,448,384 B /
  `955eff78...`；headless 180 帧为 `v4.7.2.stable.custom_build` /
  `[build v0.1.3]` 且 exit 0。Android release APK 107,981,129 B /
  `2294a922...`，`libwolf_gdext.so` 2,271,696 B / `4c4ee6a3...`，
  `libgodot_android.so` 与模板 `12f6a51e...` 一致；v2/v3、新证书
  `568b54bb...`、zipalign 与 APK 内 `media.pak` `8761e605...` 均通过。
  iOS 在 macOS CI run `46681273441`（`8f162ec`）重出模板与 engine-only
  IPA；模板 245,850,781 B / `a50a094d...`，engine-only
  26,556,707 B / `64171c9e...`，注入后 full IPA 129,732,647 B /
  `36200dbe...`，
  `Info.plist` 为 0.1.3 / build 6，`Data/Save` 仅 `System.sav`。
  三端产物均在 `work/out/dist/`，TUI `--profile verify` 为
  `failed=0`；详细清单见 `docs/release/PACKAGING.md` §8.17。无
  `v*` tag/Release，等待用户真机/实机验收。

* **2026-12-01 `c87462a2` RNG 验收 CI 收口（未重打包）**：
  `bytes.rs` 测试模块已移到文件末尾，修复
  `items-after-test-module`；删除根 `Cargo.toml` 未使用的 `authors`；
  5 处确定性 RNG 测试改为 `from_game_with_live(..., false)`，不再受
  `WOLF_LIVE_RNG=1` 影响。另修复 `extreme_bounds_do_not_overflow` 的
  恒真范围断言。验证：
  `cargo clippy --workspace --all-targets -- -D warnings` 通过；
  `WOLF_LIVE_RNG=1` 与默认环境 `cargo test -q -p wolf-vm` 均为
  lib 139 + integration 5/3/12；不存在数据根时 workspace 全绿；
  `cargo fmt --check`、`git diff --check` 通过。未重打包；
  无 `v*` tag/Release。详见
  `docs/reviews/code_review_c87462a2_rng_acceptance_FIX_REPORT.md`。

* **2026-12-01 零售 PRNG 对齐（未重打包）**：
  `crates/wolf-vm/src/rng.rs` 已改为 Park–Miller MINSTD
  （`seed * 16807 % 2_147_483_647`，`> 2_000_000_000` 拒绝重抽），
  `op121 bin=6` 使用闭区间取模、反向交换与零宽推进；`Game.dat` 的
  static-randoms 块降为编辑器元数据，不再驱动运行时。确定/live 播种与
  S/L 重随策略保留；本作未使用的 `Sys110` / 魔数随机 / 浮点随机仍未接入。
  验证：`cargo test -q -p wolf-vm` lib 139 + integration 5/3/12；
  `m25_live_rng` 11、`m27_opening_choice_cancel` 5、
  `m3_newgame_persistence` 2 全绿。其余带数据 `wolf-game` 失败已在
  `017a1cb` 基线复现，属既有 `SaveData01` 夹具漂移。
  `bash tools/smoke-godot.sh` 13 项全过；不存在数据根时
  `cargo test -q --workspace` 全绿。未重打包；
  无 `v*` tag/Release。详见
  `docs/reviews/rng_and_random_events_fidelity_audit_FIX_REPORT.md`。

* **2026-12-01 `fb7cab87` 验收报告 REV-01..REV-04 收口（未重打包）**：
  修复 `strip_odd_a1_before_ascii` 在 `。`/`…` 等 GBK 标点后未消费
  trail 字节造成的字符边界错位；新增标点前缀 + 奇数 `0xA1` 的 lib 与
  真实字节回归。四个打包入口在未设置 `WOLF_CLI_BIN` 时默认增量重建
  `wolf-cli`，`--skip-build` 复用 `target/release` 时强制
  `clean-data --help` 校验；`inject-ios-data.sh` 新增 `--skip-build`。
  Android `--no-clean-text` 不再执行 `refresh-manifest`；
  `smoke-godot.sh` 改为 `GODOT_BIN` / PATH / 仓库相邻目录探测。
  `clean-data` 新增 5 条端到端测试（幂等、`.blob`、非显示目标拒绝、
  哈希不符中止、数据库幂等），测试只复制到 `target/test-scratch`。
  验证：`WOLF_DATA_ROOT` 绝对路径下 `cargo test -q -p wolf-format`
  全绿（lib 47 passed；`m3_string_decode` 6 passed；
  `display_text_spans` 3 passed），`clean_data::tests` 9 passed；
  真实 staging 二次 dry-run 为 `already_clean=7`、diff 为 0；
  `bash tools/smoke-godot.sh` 全 13 项通过（`pictures=4 sprites=4`、
  `save_unchanged=ok`）；
  `cargo fmt --check`、`git diff --check`、`bash -n` 通过。
  完整 workspace 仍有既有 `SaveData01` 夹具漂移失败，本轮未重跑全量
  以免继续改写本机夹具。0.1.3 三端候选包尚未用本轮修复重建；无
  `v0.1.3` tag/Release。Android 继续使用用户已确认的新 0.1.3 证书，
  不采纳报告里找回 0.1.2 keystore 的建议。

* **2026-11-30 方案二显示文本清洗落地（未重打包）**：
  运行时 `decode_wolf_str` 已加入高特异性 GBK 坏字节修复，全语料
  82,485 条字符串 `U+FFFD=0`，仅命中 5 个已审计 payload，`op250` 与
  合法日文标签 0 变化。新增 `wolf-cli clean-data`、精确命令字符串 span
  扫描与 `tools/package/text_cleanup_map.toml`，按位置 + SHA-256 将
  CE247/CE259/CE301/CE303/CE280 与 `DataBase 25:1:9` 写回 UTF-8，并
  自动修复奇数 `0xA1` / 截断 lead；写回后强制重解析并校验非目标字符串、
  指令统计与全部 `op250` 标签。Windows/Android/iOS/TUI 已默认接入，
  Android 额外支持 `.blob` 并重算 manifest，三端均保留
  `--no-clean-text` 对照开关，iOS 只在临时副本清洗。
  定向验证全绿（wolf-format lib 46 passed；带本作数据 `m3_string_decode`
  5 passed、`display_text_spans` 3 passed；CLI 4 passed；Windows 16 文件
  staging verify、Android 15 个 `.blob` / 3,506,381 B manifest、iOS 注入
  测试 IPA 32,610,811 B 均通过）；清洗前后 `work/Data` 源文件 SHA-256
  不变。完整 workspace 仍有 24 个既有 `wolf-game`/`wolf-save` 夹具失败
  （`SaveData01` 状态漂移，本轮未改这些 crate），且测试运行改写了
  `work/Data/Save` 时间戳（未提交）。当前 0.1.3 三端候选包早于本清洗
  链路，尚未重建；仍无 `v0.1.3` tag/Release，等待用户验收。

* **2026-11-30 0.1.3 三端最终本地候选（未发布；三端均已重打）**：
  Windows/Android/iOS 均已使用定制 Godot 4.7.2 aggressive 模板与同一份
  manifest 剪枝 `standard-delta` 媒体包（733 个文件、342 个 patch、
  `media.pak` 82,949,312 B / SHA-256
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`）。
  工具链已升级到 Python 3.15.2 / Pillow 13.0.0 / Rust 1.100.1 /
  rustup 1.29.3 / NSIS 3.13；`package_tui.bat` 优先 `PYTHON_BIN` /
  `py -3`，TUI 把同一解释器传给子脚本并预检 Pillow，Android debug
  产物隔离到 `android-debug` / `android-slim-debug`，NSIS 自动探测
  最高版本。Windows 便携 ZIP 111,511,918 B / `6d5f353a...`，NSIS
  安装包 104,317,100 B / `54c13a2b...`，`wolf_gdext.dll` 2,446,848 B /
  `718987cb...`；headless 180 帧返回 0，源码 smoke 240 帧为
  `pictures=4 sprites=4`，均为 `v4.7.2.stable.custom_build` /
  `[build v0.1.3]`。Android 从当前 master 重新构建
  `libwolf_gdext.so`，以 `versionCode=6` / `versionName=0.1.3` 重打，
  APK 107,981,129 B / `a8080f39...`；GDExtension 2,270,872 B /
  `068d317d...`，定制引擎
  `12f6a51e...`，新证书 `568b54bb...`，v2/v3、zipalign 与
  `verify-apk --require-so` 通过。iOS 已在 macOS CI run `46439058346`
  重出定制模板与 engine-only IPA；新 `ios.zip` SHA-256
  `2e1d91f6...`，CI 日志无 GDScript 解析错误。engine-only IPA
  26,559,925 B / `3a696206...`，在本地注入同一份 Data 与
  `NotoSansCJKsc-Bold.otf` 后，full IPA 130,474,407 B /
  `24701eaf...`，Info 为 0.1.3 / build 5，`Data/Save` 仅
  `System.sav`，媒体、字体、可执行权限与 ZIP CRC 校验通过。
  `tools/package_tui.py` 已能自动探测本机 JDK/NDK、为 `ios-inject`
  选择已打包 Data，并在 `--profile verify` 接受 `checksums.txt` 注释行；
  现有 22 个候选检查 `failed=0`。`cargo test -q --workspace` 运行至
  `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`
  失败，该用例依赖既有本地存档状态、与本轮打包脚本改动无关；已执行
  套件均通过，其余套件因 cargo 提前中止未执行。`cargo fmt --check`、
  `bash -n tools/*.sh`、`compileall` 均通过。当前仍无 `v0.1.3`
  tag/Release，未上传任何发布资产；Windows 仅 headless、Android/iOS
  尚未真机验收。

* **2026-11-30 `d82037a` 全仓深度审计整改（当时未重打包；最终候选已另见上条）**：修复外部存档导入
  P0 OOM（`vardb` 空/纯字符串字段配置的 `u32::MAX` 行数）、`WOLFDLT1`
  pack 底图被 overlay/散文件/byte patch 覆盖时的来源混用、GDExtension
  `load_save()` 未走 `resume_loaded_map_with_fallback()` 的软锁路径，以及
  Godot 版本回退常量、TUI 私人路径、存档导入注释契约、差分大小写、
  `blit_rect` 溢出边界、BGS 同曲音量更新和 delta 分组重复解码等问题。
  补充复扫还清除了 `tools/setpath.ps1`、Android JDK/NDK 探测、parity Godot
  路径、Ghidra 脚本与 `env.sh`/README 中的私人盘符，改为脚本根、环境变量、
  `PATH` 与通用探测。
  验证：fmt、整仓 Clippy、无数据 workspace 测试、实包 733 图 delta sweep
  （PNG 逐字节一致，JPEG 仍为已知最大通道差 2）、`wolf-cli verify`
  （PASS 64 / 1 pending）和完整 Godot headless smoke 全通过。审计与整改
  交接见 `docs/reviews/full_codebase_deep_audit_d82037a.md` 与
  `docs/reviews/full_codebase_deep_audit_d82037a_FIX_REPORT.md`。

  **注意**：当时的 `versionCode=4` Android 候选 APK 构建于本轮整改之前，
  不包含这些修复，已作废；后续已从当前 master 以 `versionCode=6` 重打。
  误创建的 `v0.1.3` tag/Release 已撤下，撤下前共有 3 次资产下载；
  GitHub latest 仍为 `v0.1.2`。未取得用户明确验收与发布授权前不得重新发布。

* **2026-11-29/30 0.1.3 standard-delta 与 Android 新签名本地候选（历史，vc4 已被 vc5 取代）**：
  版本已升至 `0.1.3`，Android `versionCode=4`、`versionName=0.1.3`；
  Windows/iOS preset 同步到 0.1.3。运行时 `Assets::load()` 已接入
  `WOLFDLT1`（mode 1/2、单层 base、嵌套/循环拒绝、尺寸/路径/内存上限、
  LRU 逐出后重载），新增 `crates/wolf-game/tests/media_delta.rs`；
  `tools/package/delta_media.py` 与 `tools/package-android.sh
  --delta/--delta-src` 提供 opt-in `standard-delta` staging。
  exact 媒体包为 82,949,312 B，SHA-256
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`，
  比 100,773,072 B 基线省 17.69%；733 个媒体文件中 342 个 patch
  （146 JPEG + 196 PNG）。PNG patch 逐字节一致；JPEG 因解码器 IDCT
  舍入有 145,077 个像素位置差异、最大通道差 2，已在研究文档如实标注。
  Android debug APK（官方 debug 模板，114,424,616 B）与 release 测试
  APK（测试 key）均验证 `versionCode=4`/`0.1.3`、delta 媒体哈希、
  arm64 `libwolf_gdext.so`、zipalign 与 `verify-apk --require-so`
  通过。本轮还从 Godot 4.7.2 源码成功构建 aggressive Android 模板
  （`work/out/godot-template/out/4.7.2-aggressive/android/android_release.apk`，
  21,775,866 B；引擎 56,326,880 B /
  `12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`），
  用该模板生成的 release 测试 APK 为 107,972,937 B；另用 0.1.2
  aggressive 引擎模板交叉验证 109,922,633 B。测试 APK 仅作设备验证，
  未作为发布资产；本地候选改用新 release 证书重打。

  **签名决策（2026-11-30）**：用户确认放弃与 0.1.2 同证书，0.1.3 改用新
  release keystore。旧证书 SHA-256
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`
  的私钥确已丢失；新证书 DN 不变，SHA-256
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`
  （PKCS#12、RSA 4096、alias `imoutolife`）。签名材料位于 git 忽略的
  `work/out/android/private/imouto-life-release-2026.keystore` 与
  `release-keystore.txt`，另生成
  `imouto-life-release-2026-backup.zip`；必须立即复制到离线介质。

  本地候选 APK 为 `work/out/dist/android/0.1.3/
  ImoutoLife-0.1.3-android-arm64.apk`，107,972,937 B / SHA-256
  `35dbd2b9e1d927de7eb737bf9e62828e82a82c24db515a66f0260138a7d8ea75`。
  已核验 `versionCode=4`/`0.1.3`、arm64-v8a、v2/v3 新签名、zipalign、
  `verify-apk --require-so`、delta 媒体哈希与 arm64 SO 哈希；0.1.2 及更早
  版本不可直接覆盖升级，若验收后发布，升级前必须先备份存档并卸载旧版。
  该候选尚未经用户实机验收；当前 GitHub latest 仍为 0.1.2。

  本轮同时修正 `tools/build-godot-template.sh` Android 构建缺少
  `win-env.bat` 的问题；定制模板 Gradle 依赖解析需显式走本机
  `127.0.0.1:7890` 代理并使用阿里云 Maven 镜像（仅 `work/out` 构建
  临时目录，未改仓库构建文件）。最终验证：`cargo fmt --check`、整仓
  Clippy、无数据 workspace 测试、`wolf-cli verify`（PASS 64 / 1 pending）
  与完整 Godot headless smoke 全通过。打包细节见
  `docs/release/PACKAGING.md` §8.12。

* **2026-11-30 0.1.3 Windows 重打与 iOS 定制模板接入（未发布）**：
  Windows 首次误用官方模板/未剪枝媒体，整包作废；随后用 4.7.2
  aggressive Windows 模板（52,120,576 B / SHA-256
  `1aaad3f70f4e65b1017ef8ed9d1801209c6a09168a53dcae9761cd097793731e`）
  与 `work/out/delta/0.1.3/media-src` 重打 `standard-delta`。便携 ZIP
  110,878,358 B、NSIS 104,311,338 B，`media.pak` 82,949,312 B 且与
  Android 同哈希。`--headless --quit-after 180` 返回 0，日志为
  `v4.7.2.stable.custom_build` / `[build v0.1.3]`。

  `tools/package-godot.sh` 新增 `--delta/--delta-src`，TUI 的
  Windows/Android 标准 profile 默认使用同一份 delta 源并自动选择
  aggressive 模板；slim 入口不变。iOS 新增 `--ios` 模板构建：以官方
  `ios.zip` 为骨架，仅替换自建 release arm64 `libgodot.a`，保留
  MoltenVK；`package-ios.sh --template` 会临时设置 preset 并比对导出库
  哈希。GitHub Actions `iOS Unsigned IPA` 改为在 macOS 上构建定制模板，
  删除官方 `ios.zip` 后再打包，防止回退。首次 macOS CI run #7
  （run id `46400460043`，提交 `73eef66`）于 2026-11-30 全步骤成功，
  产出模板 artifact 231 MB（digest `1c8749...`）与 unsigned IPA artifact
  25.2 MB（digest `f1eb1e...`）；digest 为 GitHub artifact ZIP 摘要。
  模板构建、GDExtension、Godot 导出与无签名 `xcodebuild` 均已通过，
  但尚未做真机/模拟器启动和 180 帧验收；当前仍无 tag/Release。

* **2026-11-29 标准包 `WOLFDLT1` 可行性实测（当时尚未接入生产）**：按 manifest
  剪枝后的 733 条标准媒体做差分候选树，再用现有 `media-pack` 实测。严格
  无损档（JPEG/PNG 均无损 WebP、阈值 0、无稀疏裁剪）把 `media.pak` 从
  100,773,072 B 降到 82,949,312 B（-17.69%，省 17,823,760 B），342/342
  patch 逐像素一致；JPEG Q90 + 稀疏裁剪可降到 79,108,512 B（-21.50%），
  但有 6,595/94,434,332 个可见像素通道差 > 8、最大 19，且稀疏区隐藏
  RGB 不保留。仅 PNG 差分只省约 3.0~3.6 MB。结论与接入风险见
  `docs/research/media_delta_compression_standard_feasibility.md`；建议走
  opt-in `standard-delta`，不改现有标准/`slim` 包线；该路径随后已落地
  runtime 与 `--delta`（见上条），不是直接替换现有 standard。

* **2026-11-28 `37955f8` 复核的两条 Low 清理完成**：删除
  `_BlendBatch.ap` 死字段及全部批次赋值，辅助函数更名为
  `_append_overlay_batch()`，`smoke.gd` 改为校验覆盖层批次为空 `items`；
  GDExtension 诊断数组保留共享缓存，并写明 GDScript 只读约束。验证：
  `cargo fmt --check`、`clippy -p wolf-gdext`、完整 Godot headless
  smoke 全过（`overlay_normal_batch=ok`、P0 `pictures=4 sprites=4`）。

* **2026-11-28 提交规则改为每轮自主提交推送**：`AGENTS.md` §5 规定
  Lead 在该轮适用验证通过后自行 `git add`、commit 并
  `push origin master`，不再逐次等待确认；仍不得夹带用户已有且与
  本轮无关的改动，子代理不自行 commit/push。推送失败时保留提交并
  报告具体错误。

* **2026-11-28 `37955f8` 全量审计核实与整改（未重打包）**：核实
  `full_audit_refactor_and_perf_report_37955f8.md`，修复 Godot
  四项三端缺陷（重复行动力条、模态 60 Hz 重绘、后台音频、音频 FIFO）、
  Rust 输入短路与计时器组即时清理；清理 11 处过时注释；GDExtension
  诊断缓存与冻结帧缩放落地；新增 `tools/package_tui.py` 打包控制台。
  `BUG-N6` 的 `v90/v91/v92` 即时擦除因会提前抹掉执行条而否决，
  `v155/v160/v170/v178` 采用整组归零后擦 `510..=511`。验证：
  fmt、整仓 Clippy、无数据 workspace、实数据定向回归、`verify`
  PASS 64/1、`verify --wolf` 1361/1361、Godot smoke exit 0、
  实际 CLI 打包 3 文件/3 checksum 全过。直接跑含 `work/Data` 的整套
  workspace 仍只有既有 `m17_ui_regressions` 22/23 夹具失败；`Opt-1/3/4`
  与大型文件拆分留待专项里程碑。清理后仓库 5.9 GB。
  详见 `docs/reviews/full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md`。

* **2026-11-23 格子进度条残留复发修复（0.1.2 包待重打）**：核实
  `regression_audit_and_progress_bar_fix_adac9c3.md` §1.2 的四处缺口属实。
  `raid_cleanup` 现监听浴室/日夜菜单/厕所/素股场景
  `CE249/256/259/295/298`，并把夜间交互 `v100 != 0` 纳入生命周期；
  闸门扩为 `v90/91/92/154/155/160/170/178`；擦除精确分段为
  `500..=503`、`510..=511`、`520..=521`，修掉原先“没有 slot 500
  就不擦”的守卫；`220 SaveLoad` 成功分支与回标题都会重新同步场景沿。
  验证：`cargo fmt`、整仓 Clippy、`m22_raid_cleanup` 9/9、
  `m16_runtime_state` 9/9、`m4_load_resume` 10/10、
  `m25_cursor_follow` 10/10、`public_release_input_guards` 5/5。
  `wolf-game --lib` 与 `m3_night_interaction*` 的失败已在 `adac9c3`
  基线复现，仍是既有数据库/事件夹具漂移，无新增回归。
  **现有 0.1.2 成品包（`3ff1fe9`）不包含本修复，上传前必须重打。**

* **2026-11-23 0.1.2 三端成品完成，暂缓上传（当前状态）**：提交
  `3ff1fe9` 已构建 Windows 标准/slim 的 setup 与 ZIP、Android 标准/slim
  arm64 APK、iOS engine-only 与注入 Data 的标准/slim IPA，共九个包。
  Windows/Android 使用 4.7.2 aggressive 定制模板；Android
  `versionName=0.1.2` / `versionCode=3`，iOS 短版本 `0.1.2` / build `3`。
  聚合校验在 `work/out/dist/SHA256SUMS.txt`，九项 `sha256sum -c` 全过；
  Windows 两套成品 headless 均 `exit=0`（`[build v0.1.2]`），两个 APK
  通过 `verify-apk --require-so` 与 release 签名 v2/v3 校验，iOS
  `Info.plist` 与 Data/字体/媒体包均已核对，三端标准与 slim 媒体包哈希
  分别一致。

  **按用户要求停在构建完成：没有创建 `v0.1.2` tag，没有创建或上传
  GitHub Release，也没有上传任何平台包。** 旧 `0.1.0`/`0.1.1` 包体、
  `release-assets/0.1.1/` 重复副本、`portable/`、`slim/`、`ios-actions/`
  与 Android 媒体暂存已清理；定制模板
  `work/out/godot-template/out/4.7.2-aggressive/`、release keystore、
  iOS 字体、`work/Data`、`retail_saves/` 与 0.1.2 成品保留。详见
  `docs/release/PACKAGING.md` §8.10 与
  `docs/release/IOS_PRIVATE_BUILD.md` §11。

* **2026-11-22 输入审计核实与两项修复（未重打包）**：对照
  `input_consumption_and_full_audit_3a89a8a.md` 逐条核对。真实问题两处已修：
  ① `mouse_consumed` 由全局布尔改为按位 `mouse_consumed_bits`，右键取消不再
  连带清掉同帧未消费的左键，`settle_pending_mouse()` 只清除已交付位；
  ② 新增 `resume_loaded_map_with_fallback()`，`220` 读档找不到地图快照时回退
  到 `SampleMapA`，避免“有画面但零事件”的读档软锁。报告中“非等待 `123`
  应广播给多个并行事件”与现有单消费者契约冲突，按 `m16_parallel_input`
  的真实事件 16/26 回归保持单消费者；`INP-02/03/05/06/07/08` 经代码与测试
  核对为有意门控或非问题（`_clear_held_input()` 已复位 `_modal_release_guard`）。
  验证：`cargo fmt --check`、整仓 Clippy、`wolf-game --lib` 383 passed、
  `m16/m17/m3_mouse_menu/m3_title_mouse` 与离线 workspace 全绿；真实
  `work/Data` 下仅剩已记录的 BAD 比例与 v66=100 夹具漂移。

* **2026-11-22 NSIS Setup Low 完整性修复（未重打包）**：`work/out` 继承的
  Low Mandatory Level 会让 NSIS 安装器以低完整性启动，在写普通 `%TEMP%`
  前失败并报 `Error writing temporary file`。新增
  `tools/package/normalize_windows_integrity.sh`：在同一个卷上最近的非 Low
  目录复制后移回，无需管理员权限即可把可执行文件恢复为 Medium 完整性；
  `tools/package-godot.sh` 在 NSIS 完成后自动调用。现有 `0.1.1` 五个
  `*setup*.exe` 已就地修复，`icacls` 均无 Low 标签，聚合与单包 SHA-256
  全部保持 OK；本轮未重新打包。

* **2026-11-21 `bedd7a1` 全量静态审查收口（当前状态，未重打包）**：
  iOS 文件选择器改为「UIKit 只写结果队列 + GDScript `_process` 轮询」，
  去掉跨线程 `Callable`；ZIP 导入先按中央目录限制条目/单文件/总量/解压比，
  再对每个 `.sav` 调 `wolf.validate_save_bytes`；`media.pak` 的 zstd 解码
  改用带上限的 `decompress_with_limit`，索引与单条 `raw_size` 也加上限；
  `ios_file_picker.mm` 补呈现失败回滚与安全作用域内的目录判定；
  `wolf-audio` 3 处裸 `unwrap` 改 `self.lock()`；新增
  `wolf.replace_file_atomic`（Windows 走 `MoveFileExW` 覆盖语义）并让
  `GameView` 优先使用；标题栏图标缓存键改为宽高组合。`ios-unsigned.yml`
  版本号改为从 `Cargo.toml` 读取。验证：`cargo fmt --check`、
  `cargo test -p wolf-format -p wolf-audio`、`cargo check -p wolf-gdext`
  及 `aarch64-apple-ios` 目标、Godot headless `--check-only`、三个运行时
  探针（ZIP 限额、真实/伪造存档 ZIP、原子覆盖写）全部通过。L1 拆分与
  Linux 交叉 check 仍为后续项；本轮未重新打任何发布包。验证后再次删除
  `target/`（7.5 GB），仓库 2.86 GB，`godot/bin/wolf_gdext.dll` 保留。
  随后清掉了整仓 `cargo clippy --workspace --all-targets -- -D warnings`
  的全部告警（`wolf-vm`/`wolf-audio`/`wolf-game`/`wolf-render`/
  `wolf-cli`/`wolf-gdext` 及测试），fmt 与 Clippy 现均以 0 退出；本地
  工作区测试仍只剩 6 个已知夹具失败（CI 无数据目录时自动 skip）。

* **2026-11-21 工作区清理与 Release 校验修正（当前状态）**：删除可重建的
  `target/`（约 16 GB）及 `work/out` 下 108 个打包/审计/真机测试 scratch
  条目；`work/out/dist/`、`work/Data`、Android keystore、iOS 字体、用户截图
  与文档全部保留。清理后 `du -sh .` 为 **2.9 GB**（`work` 2.8 GB，其中
  `work/out/dist` 2.6 GB、`work/Data` 209 MB），`target/` 已不存在。
  收尾校验发现 Release `v0.1.1` 的 `SHA256SUMS.txt` 将两个实际附件
  `...unsigned.ipa` / `...unsigned-slim.ipa` 误写成带 `-full` 的名字；已修正
  本地聚合清单与 iOS 清单，并替换 GitHub Release 的校验和附件。八包
  `sha256sum -c` 与三个 iOS 产物本地校验均通过，重新下载的 Release 清单与
  本地逐字节一致。

* **2026-11-21 iOS 标题退出项修复与双版本重打（发布已完成）**：iPhone XR 上
  确认系统 Files 存档导入/导出正常，但点击标题第三项“退出游戏”后因 iOS
  禁止自终止而停在最后一帧。修复放在游戏层：`Game` 新增
  `set_title_quit_enabled`，`wolf-gdext` 在 iOS 打开会话时关闭该行；
  `show_choices` 过滤 `menu3`，两项标题菜单仍走 CE43 的固定图片命中布局，
  图片槽 5（`Picture/menu3_b.png`）每帧隐藏，鼠标/方向键均无法到达第三行。
  Windows/Android 默认配置不变，`menu3` 仍会触发 opcode 175 退出请求。
  验证：`cargo fmt/check`、`aarch64-apple-ios` check、新增两项标题菜单回归、
  `m3_title_visibility` 4 条、Godot smoke 全绿；Windows 标准/slim 成品
  headless 冒烟 `exit=0`，四个 Windows ZIP/APK 内 GDExtension 哈希与构建
  产物一致。六个 Windows/Android 0.1.1 包已重打到
  `work/out/dist/release-assets/0.1.1/`，并已替换 GitHub Release `v0.1.1`
  的六个 Windows/Android 资产。iOS Actions run `44794833504`
  （commit `fab1413`）成功，engine-only IPA 32,405,233 B；注入标准/slim
  Data 后得到 `ImoutoLife-0.1.1-ios-arm64-unsigned.ipa` 153,404,823 B /
  `ImoutoLife-0.1.1-ios-arm64-unsigned-slim.ipa` 125,346,535 B，
  `Info.plist`、Data 内容、媒体包哈希与 SHA 校验均通过；两个 full IPA 已
  上传 Release，聚合 `SHA256SUMS.txt` 覆盖八个包。详见
  `docs/release/PACKAGING.md` §8.9 与
  `docs/release/IOS_PRIVATE_BUILD.md` §10。

* **2026-11-20 iOS 私有构建与移动端存档传输（未发布）**：新增 iOS export
  preset、`wolf-gdext` iOS arm64 静态库配置、`tools/build-ios.sh`、
  `tools/package-ios.sh`、`tools/inject-ios-data.sh`、
  `.github/workflows/ios-unsigned.yml` 与 `docs/release/IOS_PRIVATE_BUILD.md`。
  标题存档页新增 90×70 横排“导入/导出”按钮；Android 优先调用系统文档选择器，
  并处理 SAF `content://` URI；iOS 通过 `wolf-gdext` 的
  `UIDocumentPickerViewController` 桥接直接打开系统 Files 面板，
  `user://` 通过 Files/iTunes 共享可见。导入支持 ZIP 或单个
  `.sav`：单个文件先选系统/槽 1–4，再弹覆盖确认；ZIP 只接受直接 `.sav`
  与 `manifest.txt`，拒绝路径穿越。所有导入都会先备份 `Save/`。iOS 解码
  缓存上限为 64 MiB。验证：Godot smoke 全绿（含 `save_transfer` ZIP/单档
  往返、ZIP 确认取消不写盘、非法 `.sav` 拒绝）、
  `cargo fmt/check`、`wolf-gdext` 3 tests、`aarch64-apple-ios` check、
  iOS 脚本语法与注入器 `py_compile` 通过；标题存档页 1024×576 实机截图
  已核对按钮位置/样式，无旧“结束”贴图。Android OnePlus PJZ110 真机已验证
  系统导入/导出、单档目标槽与导出 ZIP 字节一致；iPhone 真机尚未验证。
  iOS 端已改为 `wolf-gdext` 的 UIKit `UIDocumentPickerViewController`
  桥接，使用系统 Files 导入/导出；应用显示名修正为“妹！生活 ～单色～”，
  iOS 图标使用 `icon_android.png`。GitHub Actions `iOS Unsigned IPA`
  run `44780044994` 成功（commit `bf2742b`），engine-only IPA 32,407,545 B，
  Windows 注入数据后 full IPA 153,407,135 B，`Info.plist`/图标/可执行权限/
  ZIP CRC 校验通过。iPhone 真机尚未安装验证；尚未发布新包。

* **2026-11-20 0.1.1 六包发布与 Android 真机验证**：在 OnePlus
  PJZ110（Android 15 / SDK 35 / arm64-v8a）完成标准与 slim APK 的覆盖安装、
  冷启动与标题/剧情渲染验证；`versionName=0.1.1`、`versionCode=2`，
  沿用 0.1.0 release 证书，`user://` 数据保留。六个产物（Windows 标准/slim
  setup+zip、Android 标准/slim APK）已汇总到
  `work/out/dist/release-assets/0.1.1/`，附聚合 `SHA256SUMS.txt`。
  标准包体积 122.3 MB setup / 128.6 MB zip / 125.7 MB APK；slim 为
  93.8 MB / 100.5 MB / 97.6 MB。Android 日志确认媒体包留在 APK 内直读，
  稳定启动 `skipped=true`，不再复制约 100 MB；无接口/panic/媒体 CRC 错误。
  详见 `docs/release/PACKAGING.md` §8.8。

* **2026-11-20 公开发布审计收口（0.1.1 发包前）**：PUB-01..06 全部修复
  （license 继承、存档原子写、并发输入、Android 后台释放、隐私脱敏、粗体测宽）。
  `media.pak` 升级 v2 逐条 zstd；标准 100,773,072 B，slim 72,714,784 B
  （slim 源树较标准源 −34.7%）。Android 改为 `media.pak.blob.cfb` 留在 APK
  内、Godot `FileAccess` 直读，不再复制约 100 MB 到应用数据目录。新增
  `[profile.release-dist]`（fat LTO/strip/panic=abort）与
  `tools/build-godot-template.sh`：aggressive Windows 模板 52,120,576 B、
  Android arm64 模板 APK 21,775,866 B（其中 `libgodot_android.so`
  56,326,888 B）；`wolf-gdext` 启用 `lazy-function-tables` 以安全删除
  3D/XR 类（见 `docs/release/GODOT_TEMPLATE.md`）。该阶段**未生成发行包、未提交**；
  后续 0.1.1 六包与真机验证见上条。
  详见 `docs/reviews/PUBLIC_RELEASE_FIX_REPORT.md` 与 `HANDOFF_PROGRESS.md`
  2026-11-20 条目。

* **2026-11-19 仓库文件结构、工程规范与全量文档体系深度整合规范化（当前最新）**：
  对齐顶级开源仓库（如 AstrBot、yetone/magpie）规范：
  * **根目录与工程基建**：收纳散落技术案至 `docs/plans/`；落地 `.editorconfig`、`.gitattributes`、
    `.github/`（CI、Issue 与 PR 模板）、`CHANGELOG.md`、`CONTRIBUTING.md`、`DISCLAIMER.md`；
    落地中英双语门面 `README.md` 与 `README_EN.md`，输出 `tools/README.md` 手册并将环境脚本改为动态推导。
  * **docs/ 深度专题化整合**：将顶层 47 个散乱文件精简收拢为 5 个核心通用入口；新建 `docs/engine/`（引擎行为与指令集）、
    `docs/frontend/`（Godot 4 混合前端架构）、`docs/release/`（发包与资产规范）、`docs/milestones/`（M0~M7 历次研发记录 21 篇）；
    整合 `docs/reviews/`（收拢 8 篇修复报告与任务卡）；规范中文字符目录 `docs/攻略/` 为 `docs/wiki/`；
    全库 100+ 文档相对链接通过自动化算法重构，实现**坏链 100% 清零**。详见 `docs/HANDOFF_PROGRESS.md` 末条。

* **2026-11-19 0.1.0 Windows/Android 发布、存档清理与工作区整理**：
  Windows NSIS 安装版、便携 ZIP 与 Android arm64 release APK 已交付到
  `work/out/dist/release-assets/`；Windows `SHA256SUMS.txt`、
  Android `checksums.txt` 与 APK release 签名均已校验。Android 证书 DN
  `CN=Imouto Life, OU=Release, O=Inusuku, L=Shanghai, ST=Shanghai, C=CN`，
  证书 SHA-256
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`。
  keystore 留在 gitignore 的 `work/out/android/private/`，不得上传或打包。
  发布后删除 `target/`（约 11.7 GB）与 `work/out` 中 680 个一次性文件及
  re_all/wolfmanual/portable/旧 fix bundle/重复媒体包等临时产物；
  `work/out` 仅保留最终 Setup/ZIP/APK、NSIS、干净 `System.sav`、签名材料和
  历史证据/报告；清理后工作区 0.66 GB，`target/` 已不存在。
  项目内全部 `SaveData*.sav` 已删除，
  `work/Data/Save/System.sav` 重置为干净零售模板
  `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`。
  依赖旧玩家编号存档的视觉/夜间夹具测试需重新生成存档，不能再引用已删除的
  `player_saves_*`、`save_analysis` 或 `review/save_backup`。
  详见 `docs/release/PACKAGING.md` §8.7 与 `docs/HANDOFF_PROGRESS.md` 末条。

* **2026-11-19 MCP/Godot 运行时审计探针 v3（实机验证）**：
  通过 Godot MCP 实际启动游戏并挂载探针/驱动，走通
  标题 → 读取存档页 → 槽位确认弹窗 → 取消 → 读档进入地图的只读路径。
  实机发现并修复 3 个测试工具问题：弹窗未枚举导致底层目标泄漏、打开弹窗
  被停滞探针误报、场景 key 未区分弹窗状态。现在弹窗打开时 `targets()` 只
  返回 `modal` 按钮，停滞签名包含 modal kind/focus/labels/actions；默认只能
  取消弹窗，标题读档安全，地图内自动点击仍被安全门拒绝。实机验证中
  `save_writes` 未触发，加载存档后 `map_event/control` 目标正常枚举，
  `plan_next()` 在地图返回 `unsafe_or_guarded`，viewport 截图与 JSON 报告
  均成功。

* **2026-11-19 MCP/Godot 运行时审计探针 v2**：
  在 v1 上新增 `MapRuntime::action_key_targets` /
  `WolfGame.debug_action_targets()`，只读枚举当前条件下选中的 ActionKey
  事件矩形、事件名、页码、`running/starts`，并接入 `targets().map_event`。
  新增 `godot/tests/mcp_audit_driver.gd` 覆盖探索驱动：确定性规划、覆盖记录、
  MCP 外点登记、viewport 截图、JSON 报告；默认只执行标题「继续/读取」等
  安全路径，进入地图流程后拒绝自动执行，必须使用一次性 Save 夹具并显式
  设置 `allow_mutating_actions=true`。`tools/audit-explore.sh` 单独跑
  headless smoke，`tools/smoke-godot.sh` 也已接入。验证：Rust 热区测试
  2/2、`wolf-game --lib` 377/377、`wolf-gdext` 2/2；探索 smoke 的读档路径
  前后 `Save/` 逐字节一致，审计 smoke 与完整 Godot smoke 全过。

* **2026-11-19 MCP/Godot 运行时审计探针 v1**：
  `wolf-gdext` 新增只读 `debug_event_snapshot()`（event/instance/parallel/
  pc/wait/self_base/page）、`message_active()`、`message_text()`；
  新增测试专用 `godot/tests/mcp_audit_probe.gd`，通过 `game_eval` 挂到
  GameView 后可持续检查停滞、图片状态闪烁、隐式折行/文本溢出/同层重叠/
  残留格式码，并提供 `targets()` 枚举可见图片、HUD、选项和存档槽
  （标题菜单 `menu1..menu3` 映射到实际图片槽位 3..5），输出带 VM 快照的 JSON。
  `tools/audit-godot.sh` 和
  `tools/smoke-godot.sh` 已接入无头 smoke；Godot 4.7.2 默认路径同步到
  环境变量 `GODOT_BIN` 所指向的 Godot 4.7.2。探针只在 `tests/`，不进入发行 PCK。
  验证：`audit_probe_smoke` 通过（events=5、targets=4 含 3 个标题选项、
  stall/text/flicker/report 全过），
  完整 Godot smoke 通过，`cargo check -p wolf-gdext` 与 Android check-only
  通过。全量 `cargo test --workspace` 仍有既有存档夹具失败
  `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`，
  与本轮只读 GDExtension 改动无关。随本轮提交推送。

* **2026-11-19 `audit_report_530de8af` 核验**：
  `F-530-02` 属实并已修复：宿主覆写的存档槽标签与空槽提示现统一带
  `\f[19]`，与自动存档标签、时长和状态摘要保持 19 px。
  `F-530-01` 第 1 条不采纳：给 `mouse_key_bits()` 增加
  `mouse_consumed` 早退会破坏 BUG-30 的既定契约——同帧一次点击必须
  广播给所有并行 `123` 轮询器；`m16_parallel_input` 5/5 通过。第 2 条
  深夜晚间穿透也已由 `v70 == 1` 的空页门控和 `m3_map_click` 9/9 实测覆盖。
  `F-530-03` 维持现状；`F-530-04` 是本地存档夹具漂移，不覆盖玩家存档。
  `m25_save_slot` 20/20、`m3_menu_screens` 4/4、
  `m3_save_ui_roundtrip` 1/1 全过。随本轮提交推送。

* **2026-11-19 Android 系统字体与单行折行修复**：
  Android 的 `_load_font()` 不再尝试 Windows 字体或原版日文 TTF，
  改用系统 `Noto Sans CJK SC` / `Source Han Sans SC` / `sans-serif`，
  Bold/Regular 与符号 fallback 保持对应字重；`wolf-gdext` 的 Android
  测宽优先读取系统 CJK 字体，失败时回退全角/半角估算，不再用缺字的
  日文字体测宽；`WolfText.gd` 默认不再让 `TextParagraph` 对 Rust 已排好
  的单行 `TextQuad` 二次折行，只有错误弹窗显式保留 `wrap=true`。
  Android 打包同时排除原版 `◆GenJyuuGothicX-P-Bold.ttf` 与
  `07やさしさゴシックボールド.ttf`：当前共享 manifest 仅含前者，暂存
  载荷由 17 项降为 16 项，原始字节减少 11,575,152 B；`verify-apk` 会
  拒绝 `.ttf` / `.ttf.blob` 或旧 manifest 残留。Windows 字体与公共
  manifest 不变。随本轮提交推送。

* **2026-11-19 强制演出服装层 pattern 闪烁修复**：
  `290` kind 8/9/10 在 action time 0 时原被当作 1 帧 pingpong 启动，
  导致 `CE284` 分支结尾的停止指令反而让槽位 1015 每帧在 pattern 1/2
  间翻转。现改为 `duration <= 0` 清除 `picture.pattern`，回到 `150`
  指定的基础 cell。375 个图片层单测、强制演出回归、`m3_ui_screens`
  14 项与 `tools/smoke-godot.sh` 全过；其余夜间用例失败为玩家存档夹具
  漂移。Android APK 已重打为 **152,234,688 B** / SHA-256
  `a06cae55dbc8f72d95ff70fa1065276627c9a7649c44146b65b315223c6819a0`。
  随本轮提交推送。

* **2026-11-19 存档页宿主跳页文字修复**：
  `initialize_save_grid_page()` / `step_save_grid_page()` 直接改 CE131
  页码后不会重放 CE94，导致 `save_grid_label_is_current()` 持续判定为
  旧页并把整行文字清空。现由 `apply_save_grid_layout()` 每帧同步当前页
  标签为 `数据 {slot}`，空槽时长固定为“没有数据”、状态为空串，打开定位
  最新页和紫色箭头翻页后文字都会即时显示。另在 Rust 空白退出判定中排除
  “回到标题”按钮矩形 `(892,330,90,70)`，并给 Godot 触屏分支补上
  `_modal_release_guard`。`m25_save_slot` 19 passed、
  `m3_menu_screens` 4 passed、`m3_hud_buttons` 9/10（唯一失败为既有
  玩家存档内容漂移）、`cargo check -p wolf-game` 与
  `tools/smoke-godot.sh` 全过。已提交并推送 `3c7115e`；Android APK 已重打为
  **152,234,688 B** / SHA-256
  `244b492382632ea4e2db8d5466f7092a31c47895c58c5df8c0e574e58f0e17f9`
  （debug 签名，`verify-apk` 通过）。Android 释放版本改为 payload
  SHA-256 前 16 位（本包 `0.1.0+cb30c85f48cb4630`），修复同版本号覆盖
  安装时旧 `media.pak` 不更新的问题。

* **2026-11-19 Android 交互优化（OPT-01..05 + BUG-06，当前工作区）**：
  存档网格支持点空白退出（右侧说明框除外）、打开定位最新存档页、点击左右
  紫色箭头翻页（3 页 × 4 槽，箭头由宿主按 `<TRI-LEFT/RIGHT>` 补齐）；
  相册网格点缩略图外空白退出，点开大图时不误退且不穿透到卧室地图；
  存档页说明框下方新增“回到标题”按钮（`Picture/endbutton.png`，
  `(892,330,90,70)`），鼠标/触屏均可打开确认；普通 `102` 选项框最小
  240 px 并统一水平+垂直居中（标题图片菜单除外）。剧情期快捷 UI 仅由
  CE245..259 非并行实例锁定，CE230 深夜光标界面及其辅助事件不受影响；
  读档前清空旧 `messages`/`choices`/待处理点击，修复对话中读档残留卡死。
  定向验证：`m25_save_slot` 19、`m8_android_touch` 6、`m3_ui_screens` 14、
  `m3_map_click` 9 全过；`m4_load_resume` 2/3 与 `m17_ui_regressions`
  22/23 的失败仍是已记录的玩家夹具漂移；`tools/smoke-godot.sh` 全过，
  新增 `godot/tests/save_return_button.gd`。本轮未提交；工作区
  `cargo test --workspace` 遇到 rustc/wgpu 编译期栈溢出，非代码错误。

* **2026-11-18 发行媒体包补齐内联格子素材（当前状态）**：CE277 警戒度条 /
  CE281-282 执行条的 `\img[Picture\box01.png]`、`\img[Picture\box02.png]`
  原先被发行清单漏掉，媒体包里没有这两张 19×20 方块，Atlas 取不到纹理后
  整条格子被跳过。现已补入清单：媒体包 **733 文件 / 113,002,637 B**，
  容器 **113,039,230 B**，最终 `Data/` 仍为 17 个文件。新增
  `crates/wolf-game/tests/release_manifest_refs.rs`，静态检查 CommonEvent 与
  已注册地图的全部 `\img[...]` 路径都在发行清单中；现有数据上 1 passed。
  Windows 与 Android 均已重打：Setup **147,916,529 B** / SHA-256
  `f246a5e2139bdba1a0e33bce51d497bd5a4199655b057df80eedefbd237f9873`，
  ZIP **159,648,990 B** / SHA-256
  `7582eaeca6d917443e221cbd24b6e92359cb461862246f309f3ff666f21b0cdb`，
  APK **152,234,688 B** / SHA-256
  `30b2579e3605ba86d46ab199e403d94387b8680e9820f204814efefd93a58a28`；
  发行 Data 冒烟为 `pictures=4 sprites=4 texts=0`。

* **2026-11-18 Android GDExtension 加载缺陷修复（当前状态）**：Android APK
  曾把 `libwolf_gdext.so` 同时放进 `lib/arm64-v8a/` 和 `assets/bin/...`，
  Godot 优先从 sparse PCK 读 `res://bin/android/arm64-v8a/libwolf_gdext.so`
  时失败，扩展未注册导致 `GameView.gd` 找不到 `WolfGame`。现 Android 预设
  已从 `include_filter` 移除、并在 `exclude_filter` 排除
  `bin/android/arm64-v8a/*.so`，只由 GDExtension 导出插件写入
  `lib/arm64-v8a/`；`verify-apk` 会拒绝 APK assets/PCK 中的任何 `.so`。
  正式 APK 已重打并真机验证（PJZ110：`WolfGame` 正常打开、无解析错误），
  `work/out/dist/android/0.1.0/ImoutoLife-0.1.0-arm64.apk` 为
  **152,234,688 B** / SHA-256
  `50634e6c55c9a4af54a4e09bd64f76918faee4e86ea4582e776ed1995f0bcb72`。

* **2026-11-18 媒体只读包与高 DPI 小图标（当前状态）**：正式 `Data/` 已从
  748 个清单文件收口为 **17 个文件**：15 个明文清单文件 +
  `Save/System.sav` + `Data/media.pak`。7 个媒体前缀共 **733 个文件 /
  113,002,637 B** 进入 113,039,230 B 的只读包；文件体按绝对 offset 使用固定
  seed 的 splitmix64 XOR 流混淆，索引也混淆并带 CRC-32。`BasicData/`、
  `MapData/`、`Save/` 与字体保持明文；资源查找优先级仍为
  **Mod overlay 散文件 > 基础目录散文件 > `media.pak`**，Godot 音频通过
  `wolf.read_media()` 从同一查找链读取后交给内存解码。Windows 运行时
  标题栏覆盖使用 6 张 16/20/24/32/40/48 px PNG，全部由
  `inusuku` 的 256 px 头像裁切直接做 LANCZOS 缩小，不重绘任何形状；
  程序/安装器/任务栏图标则全部来自 `icon_windows.png`。运行时用
  `GetDpiForWindow` + `GetSystemMetricsForDpi(SM_CXSMICON)` 选择精确尺寸，
  `window_icon.ico` 与 `tools/package/icon_windows.ico` 的
  16/20/24/32/40/48/64/128/256 九帧全部来自 `icon_windows.png`，
  inusuku 裁切不得进入程序或安装器图标。发行 Data 的精确冒烟（只留 `media.pak`，
  无任何松散媒体目录）为 `pictures=4 sprites=4 texts=0`；包内
  `checksums.txt` 21 项全通过。
  当前正式产物：`Setup.exe` **148,083,098 B** / SHA-256
  `aa1bcda54bd5bd71e526cebb3ea9011a2179cc8c42280f65fa4dca67bdbe3591`；
  `Setup.zip` **159,788,921 B** / SHA-256
  `fe4dea402cc29b5784bdaa2984ec021be332a93d48eb4164ba5710e4e9d088a4`。
  安装版/便携版均已复制到 `work/out/dist/release-assets/`。

* **2026-11-18 文档全面整理（当前状态）**：仓库文档从「散落 + 索引失真」整理为
  **零断链 / 零孤儿** 的结构。① 根目录散落的 `review/`（16 份云端审查产物）与
  `00_executive_summary.md` 归位：11-17 轮（基线 `2411996`）整组进
  `docs/archive/reviews/cloud_audit_2026-11-17_2411996/`，11-18 轮（基线 `e716f08`）
  进 `docs/reviews/cloud_audit_2026-11-18_e716f08/`；`review/` 目录已删除，
  仓库根只剩 `README.md` 与 `AGENTS.md`。② `docs/` 根目录 7 份被取代文档
  （`Full Code Review 1c76dcc`、`code_review_cb5ecb4_141c524`、
  `imouto_life_*`、`ui_and_interaction_diagnosis_report`、
  `HANDOFF_T12_PATCH_AND_LEDGER`、`ROUND_T12_AND_SCREENSHOT_FIX_REPORT`）
  移入 `docs/archive/`，21 份归档件顶部加「归档说明」块，登记表见
  `docs/archive/README.md`。③ `docs/README.md` 重写：新增 §0 状态约定、
  §1.2 云端审查轮次、§1.3 归档区、§5.1 opcode 契约；原先 27 份未登记文档
  全部登记。④ 新建 `docs/re/README.md` 与 `docs/wiki/README.md` 两个子目录索引；
  `docs/research/README.md` 补 gpt-reports 逐篇对照表（文件名的 `(1)..(5)`
  是下载批次序号，**不是**问题组编号）。⑤ `ENGINE_BEHAVIOR.md` 与 `docs/re/*`
  的源码行号引用**全部改为 `文件::符号` 引用**（原先 20 余处失准、3 处指到
  完全无关的代码），并新增 §3.5 开放项清单 `OPEN-01..11`。⑥ 修掉 3 条
  「测试状态」矛盾：`ce238_relative_panel_lands_at_the_left_edge` 早在 11-15
  就已转绿（报告里的"仍失败"是过期结论）；`TASKS_REMAINING_BUGS.md` §0 的
  「当前工作区测试状态」改标为「快照（非现行）」。
  ⑦ `docs/README.md` §2 的「25 个 Game.dat 参数」更正为 **9 个分组**
  （`BASELINE.json` 实测）；`docs/REFERENCE.md` 的截图段从已不存在的
  `prt sc/`（10 张 GUID 名 PNG）改为实际的 `ptr_sc/`（39 张中文名）。
  ⑧ `PROJECT_ASSETS.md` 与根 `README.md` 刷新（9 crate / 209 .rs / 128,135 行 /
  1,241 个 `#[test]`）。**当前唯一开放测试项**：
  `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`
  （玩家 `SaveData01` 夹具漂移，非回归）。
  本轮**未发现真 bug**——所有问题都是文档过期。

* **2026-11-18 工作区空间清理（当前状态）**：仓库由 **7.6 GB 进一步降到
  960 MB**。删除 `target/`（`cargo clean`，5.9 GiB）、`work/out/nsis-smoke`
  与 `work/out/portable`（各 235 MB 的重复安装/暂存目录）、
  `work/out/gemini_upload_2026-11-15`（**可用
  `python -I tools/pack_gemini_review.py` 一键重打**）、旧 review 源码 ZIP、旧命名
  `Imouto Life-0.1.0-godot.zip`、旧 Inno 工具与 NSIS 下载 ZIP，以及未被
  文档引用的派生 `*.atlas.png`、旧测试日志、`.err`、试验 `.pck/.exe` 等
  （97.1 MiB）。**保留**：`work/Data`、`work/out/dist`（490 MB，当前
  Setup/ZIP 与 `0.1.0` 发行目录）、`work/out/re_all`、`shot_metrics`、
  `m14_visual`、`event_reach`、`player_saves_*`、S 级数据与 `docs/`、`review/`。
  `m14_visual`、`event_reach`、`player_saves_*`、S 级数据与 `docs/`。
  （`review/` 已在同日的文档整理轮移入 `docs/reviews/` 与 `docs/archive/reviews/`。）
  `target/` 已不存在，下次 `cargo build` / `cargo test` 会重新生成，属正常。

* **2026-11-18 显示快捷键与发行指引（当前状态）**：`GameView.gd` 新增
  F4 窗口尺寸循环（按原版手册从 100% 逐级 +100%，下一档超出桌面可用区时
  进入无边框全屏；1080p 通常为 100%↔全屏）、F8 标题栏信息、F5/W 的
  60/30/15 fps 渲染上限循环；F11 退出全屏时恢复进入前尺寸和位置。
  `godot/tests/display_hotkeys.gd` 覆盖 F4 状态机与 F4/F8/F5/W/F11 分发，
  已接入 smoke。新增 `tools/package/KEYBOARD_GUIDE.txt`，打包为
  `按键功能指引.txt` 并进入 checksums/ZIP/NSIS；卸载器同步删除。
  素材加密结论：外部 `Data/` 不受 `encrypt_pck` 保护，且官方模板不支持
  PCK 加密；该能力随后由同日的 `Data/media.pak` 轮次实现，见本节首条。
  `inusuku.png` 是 400×400 位图，转 SVG 不会提升清晰度，Windows 图标仍用
  ICO；同日新增了按 DPI 使用的原图采样小尺寸 PNG。

* **2026-11-18 复审开放项与正式发包（当前状态）**：`F-07` 模态期间已停止
  `wolf.frame()`；`F-11` 由 `textpic::is_inline_image_only()` 区分纯图片条与
  图文混排，Atlas 贴图补 anchor/scale/alpha；`Assets` 增加 256 MiB 近似 LRU；
  两份 Godot 回归接入 smoke 并改用 `--data-root`；发布预设关闭 console wrapper，
  `AGENTS.md` 改为 9 个 crate。`cargo test -p wolf-game --lib` 373/373、
  `m14_visual_regression` 5/5、`wolf-cli verify` PASS 64/1、Godot smoke exit 0。
  该时点正式便携 ZIP 为 765 entries / 752 files（UTF-8 中文顶层目录），
  `Data/Save` 仅含干净 `System.sav`；`Setup.exe` 已由 NSIS 3.11 生成，
  版本资源语言为简体中文。产物在 `work/out/dist/godot/`，哈希见
  `Imouto Life setup.zip.sha256` 与 `Imouto Life setup.exe.sha256`
  （该轮旧包已被同日的媒体只读包重打轮次取代，当前数字见本节首条；
  两轮均含 `按键功能指引.txt`）。
  `work/out` 的 Low Mandatory Level 标签会让 Setup 无法写普通 `%TEMP%`，
  可运行副本已放到
  `work/out/dist/release-assets/`。
  `cargo test --workspace` 仅余已记录的玩家 `SaveData01` 夹具漂移
  `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`。

* **2026-11-18 开场 SE 多行 cell 的 CRLF 文件名修复（当前状态）**：
  `DataBase.dat` 的用户 DB 音效行形如
  `SystemFile/[SE]Cancel.ogg\r\n80\r\n100`；opcode 140 之前把整段 cell 当作
  文件名字符串，Godot 侧扩展名变成 `ogg\r\n80\r\n100`，导致
  `[SE]Cancel`/`[SE]Cursor` 等 16 个 SE 报 `unsupported extension`。
  `crates/wolf-vm/src/exec.rs` 的 `split_sound_cell()` 现在按首行取文件名、
  后两行取音量/音高；`split_first_line()` 同时修正 122 首行截取的 CRLF 行尾。
  新增 3 条回归，`smoke-godot.sh` exit 0 且不再出现该 audio warning。
  安装器已改用 NSIS 3.11（`makensis.exe`），见本节首条；便携 ZIP 不受影响。

* **2026-11-18 开场取消穿透与窗口图标（当前状态）**：`102` 无 `421` 时，
  Esc/右键/框外点击不再回落到块尾；VM 只有拿到真实 cancel/choice 目标才解除等待，
  宿主同时消费输入边沿。修复前会跳过 `SampleMapA ev0 pc32-92` 的职业 flag、金钱
  与 AP，并改变问题 2 的随机消费。真实数据回归
  `m27_choice_cancel` 3/3、`m27_opening_choice_cancel` 5/5；Esc 与正常选择的问题 2、
  职业 roll 完全一致。初始可见余额的“固定随机表抽到熊头”因果已作废；现行
  Park–Miller 下仍由 CE242 将负余额 clamp 到 0、pc300 伙食费 `+10000`，具体 job
  roll 需按新 PRNG 重测。另将 Windows 运行时图标拆为两层：
  `godot/window_icon.ico` 的大帧为 `icon_windows.png` 任务栏/Alt-Tab 图标，
  Godot GUI 启动后由 GDExtension 用 `icon_titlebar.png`（`inusuku.png` 的
  256×256 头部裁切，已收紧到脸/发/领口）设置高分辨率 `ICON_SMALL` 标题栏
  图标；F11 后会重发，避免 ICO 固定 16×16 帧的放大模糊。临时 `--export-pack`
  已确认两个图标资源进入 PCK（16 个运行文件）。

* **2026-11-18 开场第二问随机化**：`SampleMapA ev0` 固定两个选择点（职业问 +
  四场景抽一）；此前文档把 `问题2..问题5` 误写成连续五问。旧“静态随机游标从 0
  开始、因此第二问恒为温泉”的因果已作废，现行由本地 Park–Miller seed 决定；
  Godot 窗口入口现在在 `open()` 后、`boot()` 前调用
  `WolfGame.set_live_rng(true)`，CLI/headless/capture 仍保持确定性，
  `WOLF_LIVE_RNG=0` 可关闭。真实数据回归 `m25_live_rng` 11/11、
  `m27_opening_choice_cancel` 5/5，Godot smoke 全过。

* **2026-11-17 安装版准备（历史，已被 NSIS 方案取代）**：`export_presets.cfg` 已补全
  `0.1.0.0`、产品名/文件描述、`Inusuku` 公司与版权；脚本从预设动态读取这些
  字段，避免 Godot 编辑器同步覆盖。新增 Inno Setup 模板与渲染器
  （`tools/package/ImoutoLife.iss.in`、`render_inno.py`）及多尺寸
  `tools/package/icon_windows.ico`；安装器固定简体中文，默认安装到
  `妹！生活 ～单色～ Godot` 文件夹，保留 `Data/Save`。打包脚本规划输出
  `Imouto Life setup.zip`（顶层同名文件夹）与 `Imouto Life setup.exe`，
  支持 `--no-setup` / `--iscc PATH`。Godot 默认把 exe 版本资源语言写成
  英语（美国，`0x0409`）；新增 `tools/package/windows_version_language.py`
  在导出后改为简体中文（`0x0804`），并重算 PE checksum。已在旧发行 exe
  副本上验证 Windows 显示“简体中文（中国大陆）”、脚本二次运行幂等、
  checksum 校验通过，内嵌 PCK 的 13 个运行文件仍完整（该时点尚无运行时窗口
  图标）。本机尚无
  `ISCC.exe`，因此只有准备，没有执行构建或生成新包。

* **2026-11-17 Godot Windows x64 发行包（当前状态）**：正式
  `work/out/dist/godot/0.1.0/Imouto Life.exe` 已导出，exe 图标来自
  `work/Data/icon_windows.png`。发行 Data 使用
  `tools/package/release-data.manifest` 精确白名单：746 个素材 +
  `Data/Save/System.sav`，共 747 文件 / 128,083,817 B；完整 `work/Data`
  中排除 618 文件 / 55,684,128 B（`MapChip`、`FIcon`、`BattleEffect`、
  `Fog_BackGround`、`SystemGraphic`、未注册地图和未引用资源）。导出器
  实际把 DLL 放根目录，但 GDExtension 清单按 `res://bin/wolf_gdext.dll`
  解析；脚本已重排为 `bin\wolf_gdext.dll` 并做 SHA-256 校验，
  `348aa5d3...`。PCK 只含 13 个运行文件，不含 addons/tests/图标/重复 DLL。
  包内 checksums 750 项通过；精简 Data 上 `smoke.gd` 为
  `pictures=4 sprites=4`，`save_roundtrip.gd` 新游戏/重载均 38 图，
  `System.sav` 哈希不变。Godot 4.7.2 模板已安装，旧的“模板缺失”状态作废。

* **2026-11-17 存档翻页残留文本收口（当前状态）**：`CE131` 先改页码、
  `CE94` 后重建四行图片，旧实现在这两帧按新页查槽失败后回退到上一页的
  `picture.text`，导致旧槽号、游玩时长和哥哥称号闪现。`save_slot_text_override()`
  现在先核对标签图片末端的当前槽位号；旧页标签未重建时整行三组文字一起隐藏，
  重建后恢复正常覆盖，空槽仍显示“没有数据”。新增
  `m25_save_slot::a_page_turn_never_shows_the_previous_pages_raw_text`，覆盖左右
  翻页并逐帧断言。`m25_save_slot` 17/17、`m3_save_ui_roundtrip` 10/10、
  `m25_cursor_follow` 1/1、`m3_title_mouse` 8/8、`m3_title_visibility` 4/4；
  `smoke-godot.sh` exit 0，最新 DLL SHA-256 为
  `9c9e32812cfe5ea371b560d571ab8de0d6bbef6c76561d7b965a901e87cde635`。

* **2026-11-17 全量审查 `2411996` 收口（当前状态）**：`F-01` 判定误报
  （`0x0010` 是间接目标标志，不是首行截取），只订正 `docs/engine/OPCODE_122.md`；
  `F-02/F-03` 新增 Godot Windows Desktop 导出预设与 `tools/package-godot.sh`，
  导出排除 `godot_ai`/`tests`/`bin/~*`，`--export-pack` 已实跑验证；
  `F-04/F-12` 启动失败面板与 headless `quit(1)`、模态 F11 已落地；
  `F-05` 坏 checksum 只警告不拒载；`F-06` 两个发行脚本剔除全部本地编号存档，
  仅注入干净 `System.sav`；`F-08` 图片按钮回退收窄到 `5|21|22|28` 且只跳过
  `v100`；`F-09` 改 `BTreeMap::range`；`F-10` 返回标题清资源缓存。
  `F-07`/`F-11` 按用户决定暂缓。定向回归全过；全量测试在出厂存档副本上仅余
  长期基线（choice×3 / db×2 / textpic×1 / m18 1 / m3_manual_rules 1）与两条
  旧存档界面期望。Godot 关闭后已同步 `godot/bin/wolf_gdext.dll`
  （`ef6e9694...`），`smoke-godot.sh` exit 0、启动错误/F11 测试通过；本机仍无
  4.7.2 导出模板，最终 exe 未生成。另修开始新游戏标题闪回：`130 Teleport` 不再
  提前清负号层，Map003 自己用黑幕覆盖并擦除标题；新增 `m3_title_transition`，
  标题链回归全过，DLL 重建为 `bc6d931e...`，`smoke-godot.sh` exit 0。
  详见 `docs/reviews/AUDIT_2411996_FIX_REPORT.md`。

* **2026-11-17 `review_a2a618d_report.md` 收口（当前状态）**：报告前 6 项已核实
  落地；两项遗留已修。存档栏鼠标悬停现在把 CE94 的 `290 type 5` 闪烁从旧行迁移到
  `self[610]` 当前行，新增 `m25_save_slot` 回归；气泡正文在 `36013` 上增加
  `x+12/y+6` 内边距并让框体额外向上增长 10 px，三行文本四周留白有断言。
  `m25_save_slot` 14/14（跳过两条会临时写玩家存档的自动存档用例）、
  `m19_balloon_ui` 3/3、`m17_text_layer` 5/5、`m17_ui_regressions` 22/22、
  `m25_sister_body_rects` 3/3、`m25_sister_pose5` 4/4、`m25_return_to_title` 2/2、
  `m25_cursor_follow` 10/10；`cargo test --workspace --no-run` 通过；
  `build-godot.sh` 成功，`smoke-godot.sh` exit 0。玩家存档未改写。

* **2026-11-17 实机报告 5 项收口（当前状态）**：枕头 Ev 13 优先于睡姿
  Ev 12；恶作剧 `1109` 底框不再注册为姿势按钮；相册 Ev 35 的点击沿交还
  并行轮询页，宿主不再消费或停掉它；CE270 正文首帧即按头像文件采用
  107 px 气泡高度；CE94 存档栏重排为参考左栏
  `x=48, y=84+row*116, 636×112`，右侧 6 行注意事项框由 Godot 绘制，
  槽 1 标“自动存档”，左下仅游玩时长，右侧单行日/星期/时间/哥哥称号，
  渲染/鼠标/键盘光标共用 `save_grid_row_layout()`。`m25_save_slot` 15/15、
  `m25_sister_pose5` 4/4、`m17_ui_regressions` 22/22（跳过既有夜间夹具）、
  `m3_map_click` 8/8、`m21_cursor_hover` 7/7，`smoke-godot.sh` exit 0，
  DLL 已重建。默认 workspace 仍有 4 条既有字体度量失败
  （choice×3 / textpic×1），与本轮无关；玩家存档未回滚。

* **2026-11-16 实机复审收口（当前状态）**：按 `review_46de4eb_and_ux_bugs_report.md`
  与用户新截图继续收口。
  - **侧拉栏文字**：`CE238/CE239` 的 `321..325` / `2301..2319` 文本 `Move` 指令
    没有动画尾参，宿主只在 `owner_event == 238/239` 时用首参（20 帧）作为滑动时长，
    文字和底板同步；`m17_ui_regressions::side_panel_text_labels_slide_in_lockstep_with_the_drawer`
    通过。
  - **指针**：不再跟随 Sys74；白天、选项、气泡、存单格、相册/数据/设置等鼠标页面
    都显示引擎手型指针，仅前端弹窗让位给系统箭头；标题菜单保持箭头，**标题读档格
    显示手**。指针 z 提到 `UI_Z + 100`。`m25_cursor_follow` **10/10**。
  - **存单弹窗**：鼠标移动更新按钮高亮；关闭弹窗加 `_modal_release_guard`，物理
    键未全部松开前强制 `buttons=0` 并清 latch，避免“按下取消”在下一物理帧穿透成
    底层读档/覆盖保存；弹窗事件统一 `set_input_as_handled()`。`save_slot_modal.gd`
    覆盖悬停、按住取消不穿透、读档成功，并校验 `SaveData01` 字节不变。
  - **顶栏行动力条**：按姊妹作不满值特写改为 `165×14`、`[531,15,165,14]`；1 px
    纯白外框，当前值纯白，已消耗部分 `#646464`。文字与条墨迹均 `y=15..28`，
    中轴 `y=21.5`；数值仍右对齐 `x=750`。
  - **验证**：`cargo fmt --all --check` 干净；`m14_visual_regression` 5/5；
    `bash tools/smoke-godot.sh` exit 0（`pictures=4 sprites=4`）。用户实机存档已被
    覆盖为第 2 天 19:00，依赖出厂 `SaveData01` 的旧用例会漂移，**不得回滚玩家存档**。

* **实机报告 11 项全部收口（2026-11-15，当前状态）**：详见 `docs/reviews/LIVE_PLAY_FIX_REPORT.md`。
  - 核实结论：`live_play_issues_and_fixes_report.md` 的 11 项断言里 **7 项是宿主 bug**
    （#1 气泡闪脸、#2 对话框过高、#3 进度条残留、#5b 睡眠呼吸、#6 中文乱码、#7 顶栏行动力条、
    #8 转场渐变）、**3 项按用户裁定统一**（#4 光标回落、#5a BAD/GOOD 粗细统一为 8、#9 侧拉栏双向补间）、
    **1 项零售原样/报告误判**（#5a 原始读法）；报告引用的 9 张 `{GUID}.png`
    截图本机全部不存在，视觉证据不可复现。
  - **已落地**：#1 气泡模式全程屏蔽原生 `19500..=19503`；#2 气泡高 136→107、头像底 563→558
    （零售截图 1.5x 实测：气泡洗色逻辑 459.3..566.0）；#3 新增 `raid_cleanup`，夜袭场景结束的
    那一帧擦 `500..=503` 并清 `2000090/91/92/154`（`2000091/92` 全作无处归零）；
    #5b 同图重绘保留 `breath/zoom/pattern`，并行 CE237 不再每帧清零相位；
    #7 顶栏条改成几何判定（零售黑幕在 y=36，不遮顶栏）；#8 `150 Move` 的 fade 变成真正的
    alpha 斜坡（`fade_from/fade_start`）；E 宿主读 `GetLocalTime` + `--clock` 可钉住；
    F 读档路径补 `.mps` 后缀。
  - **#4 已按用户裁定改成回落（2026-11-15 晚）**：零售确实是"粘住"的——脚本自带
    的默认回落分支（`SampleMapA` Ev18 pc 42，写 `var121 = 0` → `CharaChip/hand3.png`）
    挡在最后一个探针 `1111` 后面，而正式夜袭流程把 `1111` 删掉了（Ev19 pc 66
    `150 [818, 1111, 0]`），`124` 于是回答 -1，链在最后一节断掉。宿主补上这条规则：
    新增 `crates/wolf-game/src/cursor_fallback.rs`——**身体部位图标只在指针停在热区上
    时有效**，否则回落成普通手掌；热区集合取 Ev18 自己探的 `1100..=1108` 与 `1111`；
    回落目标是零售自己的 `hand3`（`CURSOR_PLAIN_HAND = 0`），想换成报告写的
    `hand1`（握拳，`var121 = 2`）只改这一个常量。`GameHost::hover()` 的命中测试
    抽成自由函数 `hover_picture()`，宿主规则与脚本 `124` field 8 共用同一套判定。
    逃生口 `WOLF_CURSOR_FALLBACK_OFF`。`m21_cursor_hover` 4 → **7 条**回归。
  - **回归状态**：`cargo test -q --workspace --no-fail-fast`（绝对路径 `WOLF_DATA_ROOT`）
    **8 红，0 新增**（choice×3 / db×2 / textpic×1 / m18 `hidden_and_transparent...` /
    m3_manual_rules `late_night_bedtime...`，全是长期基线）；本轮新增回归 **32 条**
    （m19_balloon_ui 3、m19_picture_motion 14、m20_clock 3、m21_cursor_hover 4、
    m22_raid_cleanup 5、m23_map_path 1、m24_live_play_rulings 2）；
    `wolf-cli verify` **PASS 64 / 1 SKIP**；`m14` 的 `saveui` 基线随出厂存档归位由
    `576_221` 记到 `576_228`（真实渲染变化：`1a9fafe` 改了存档格面板锚点；夹具另加
    指纹守卫，画面结构数字未动）。
  - **文档订正（2026-11-15 晚）**：`m14` 那三个像素的成因改写为「真实渲染变化」
    （`1a9fafe` 改了存档格面板锚点），不再是「夹具漂移」；
    `docs/engine/OPCODE_122.md` 按当前代码订正为 `mode & 0xFF00` / 分支 `0x0200`
    （`f52db44` 改的 `0xFFF0` / `0x0010` 已随 `b23a1e1` 回退），并在开头记了这条
    仍开放的差异；`docs/reviews/REVIEW_9a817e4_FIX_REPORT.md` 的状态横幅细化为逐条现状，
    §0 表格标「已回退」，§2 各节补「当前现状」，§4 标注数字是 `f52db44` 那轮的快照，
    §5 列出因回退重新开放的五项（Opcode 122 掩码 / `\img` 贴图分层 /
    动作键范围收窄 / `150 Move` 活跃槽位遍历 / Godot 回归脚本接入 smoke）。
  - **覆盖度独立复核**：只读代理逐条核对实机报告 11 项断言，全部有真实代码落点，
    32 条新增回归逐条对得上，无「只写在报告里」的情况。
  - 空间：删 `target/debug/incremental` 与 210 个 `.pdb`（2.4 GB），
    `target` 8.3 GB → **5.8 GB**，仓库合计 9.6 GB → **7.1 GB**
    （`work/Data` 176 MB、`work/out` 822 MB 未动）。
  - 实机环境：`godot/bin/wolf_gdext.dll` 已重建
    （SHA256 `80ccf7877af4166f66f14e0c16bffd797fe038cb2edd313bee8577f612eeac4f`，
    比所有 `.rs` 都新）；玩家存档备份在 `work/out/player_saves_2026-11-15/`，
    `work/Data/Save/` 已是出厂存档。

* **M25 实机 UX 四项收口（2026-11-15 深夜，当前状态）**：输入 `github_audit_rng_and_ux_report.md`
  + `ux方案.md`（外部只读产物），用户拍板顺序 1→5。详见 **`docs/milestones/M25_LIVE_UX.md`**。
  - **§二 光标（第二轮，2026-11-15 深夜改写）**：上一条结论**作废**——用户实机复核后
    指出「零售白天那张是明显和 hand3 一模一样」。重新取证：零售有**两个**指针。
    **白天的手型光标是系统指针**（Windows 手型光标位图 = `CharaChip/hand3.png` 第 0 格，
    热点 `(4, 1)`），可见性由**系统变量 74「マウスポインタ表示する？」**决定，全库只有
    `CE 224`（フィールド上処理，parallel，条件 `global[1] == 1`）在写（字段动作中写 0、
    结束写 1）；**Picture 2999 只管深夜悪作剧**（`SampleMapA` Ev 14「マウス追従」，
    条件 `var120 == 1`，图标由 Ev 18 按 `var121` 选）。零售存档佐证：`SaveData01`
    （第 1 天 19:30 周一）`var120 = 0`、`var121 = 0`，而同一时刻截图里有手。
    **落地（引擎侧）**：新增 `crates/wolf-game/src/pointer.rs`——引擎自己画系统指针
    （`CharaChip/hand3.png` 第 0 格，按热点把指尖放在鼠标上；后续用户复审改为
    所有鼠标页面显示，标题菜单除外、标题读档格显示），
    落在独立的单槽"屏幕" `Game::pointer`，**不进游戏图集**（脚本图片计数与存档不受影响）；
    脚本画了 2999 时引擎指针让位；前端 `GameView.gd` 在 2998/2999 在屏时隐藏系统箭头。
    回归 `m25_cursor_follow` **10 条**；`m14_visual_regression` 两个地图场景重录基线。
  - **§一 RNG（opt-in）**：`WOLF_LIVE_RNG=1` 时新档/读档的 Park–Miller seed
    混入时间/计数器熵；环境变量没设时确定性重放（旧表数值序列已重标定）。
    回归 `m25_live_rng` 11 条。
  - **§三 站立立绘/睡姿热区（2026-11-16 订正）**：`CE240` 的 `900..903` 只是对话/
    统计页显示层，原版不作为点击目标；统计页置 `v176=1`，妹妹事件 1/2/3/4/12/25 都带
    `v176==0` 门控，对话则由消息/选项消费输入。宿主现在只要看到任一可见
    `Picture/stand_*` 就返回 `None`；普通卧室按 `ptr_sc` 截图量出的 6 个 1024×576
    全身矩形命中对应地图事件。alpha 命中与 16 px 地图兜底已删除。回归
    `m25_sister_pose5` 3 条 + `m25_sister_body_rects` 3 条。
  - **§四 存读档**：`Game::request_load(&Path)` 打通"`SaveRequest` 入队安全"（原字段
    private，两份文档都漏了；方案里的 `Path::new(path.to_string().as_str())` 编译不过）；
    **CE131 槽号算法实测钉死**：self `600` 模式(0 写/1 读)、`610` 行、`611` 页、
    `612` 绝对槽号、`613` 总页数、`626/627` 每页行/槽 ⇒ **绝对槽号 = `611*627+610+1`**，
    共 12 槽 3 页（第 1/2/3 页第三行写 `SaveData03/07/11`，已写盘实测）。
    **存单弹窗**：零售存档格单击即覆盖（误点毁档），本轮在 Godot `_input` 最顶部拦截，
    非空槽弹「保存到此槽 / 读取此存档 / 取消」，保存按钮**重放原点击**让游戏自己写。
    **返回标题入口**：自由地图 `Esc` → 自绘确认面板（是/否，默认"否"）；在存单/
    相册/数据等二级界面 `Esc` 继续作为运行时的取消别名，不叠返回标题框。
    **晚饭后槽 1 自动存档**：`CE258` 正常结束那帧写 `SaveData01`，**宿主开关
    `set_auto_save_slot`，默认关**；Godot 只在真窗口非 capture 会话打开。
  - **回归状态**：`cargo test -q --workspace --no-fail-fast` **与长期基线逐条一致、
    0 条新增**；本轮新增 **35 条**（m25_cursor_follow 4、m25_live_rng 15、
    m25_sister_pose5 4、m25_return_to_title 2、m25_save_slot 13）+ Godot 端到端
    `godot/tests/save_slot_modal.gd`（已接入 `tools/smoke-godot.sh`）；
    `cargo fmt --all --check` 干净；`wolf-cli verify` PASS 64 / 1 SKIP；
    `bash tools/smoke-godot.sh` exit 0。
* **Android 发包工程落地并产出首版 APK（2026-11-18，当前状态）**：在不影响 Windows 端构建与 `tools/package-godot.sh` 发包的前提下，完成 Android 跨平台核心、触屏适配与独立发包流水线：`wolf-game` 拆分可选 `audio` feature（`wolf-gdext` 去 `cpal`/`symphonia`）、独立 `save_dir` + `open_with_save_dir`、可配 `set_asset_cache_bytes`、非 Windows 本地时间（Godot `Time` 单例）、`touch_mode`（隐藏 2998 手型指针、放宽侧栏/图标热区、面板外点击关闭侧栏、CE132 改键防卡死）；Godot 侧补齐 `import_etc2_astc=true`/关闭 `emulate_mouse_from_touch`、非雅黑动态基线、Android 首次启动 `android_data`（`.blob` 防重导入）流式释放（不覆写玩家存档）、单指点击/双指右键/侧栏滑动/上下滑滚轮/系统返回键分流（不做夜间 hover 拖动预览、不增悬浮 UI）；新增 `[preset.1]`（Android arm64-v8a，保持 `[preset.0]` Windows Desktop 一字不动）、`tools/build-android.sh`、`tools/package-android.sh`、`tools/package/android_data.py` 与测试 `m8_android_touch.rs`（6/6）/ `android_touch.gd`（0 failures）。已通过 NDK r30 + SDK 35.0.0 + JDK 27 实编 `libwolf_gdext.so`（4.5 MB）并导出首版可安装 APK `work/out/dist/android/0.1.0/ImoutoLife-0.1.0-arm64.apk`（149 MB，`verify-apk` + `apksigner` v2/v3 全过）；Windows `smoke-godot.sh`（12 项）与 `package-godot.sh --dry-run` 全绿。详见 `HANDOFF_PROGRESS.md` 2026-11-18 条目。
* **T14 实机 UI/性能收口（2026-11-12 深夜，当前状态）**：最新冷构建下新游戏/读档
  第 `1/2/3/6/10` 帧均 `yellowish=0 / greenish=0`；读档 HUD 的 100x8 白色带框精力条
  在第 1 帧已实际绘制。相册图标纳入图片墨迹命中，侧栏关闭态命中扩到屏幕 `x=0`，
  动作子菜单中的结束箭头可窄范围绕过 ev21 的分页条件并启动确认脚本；混合 ADD/SUB/MUL
  批处理后的体力和 overlay 固定用 normal-blend 末尾批层。161 冻结帧只在 freeze
  时回读一次并复用纹理。600 帧读档 `ready=114.3ms / wolf_avg=0.536ms /
  draw_avg=0.315ms`，新游戏 `ready=110.1ms / wolf_avg=0.484ms / draw_avg=0.308ms`；
  `smoke-godot.sh` 全绿，`parity-godot.sh 600 --pixel-check=600` PASS（MAE 1.3852）。
  详见 `TASKS_REMAINING_BUGS.md` §0.1 与 `HANDOFF_PROGRESS.md` 同日 T14 条目。

* **T13 性能/UI 收口（2026-11-12，当前状态）**：
  - 玩法前端已完全移除地图瓦片桥接：`wolf-gdext` 与 `GameView.gd` 不再请求或绘制
    `tile_quads` / `tile_pixels` / `tile_revision` / `tile_tint`，只保留动态
    picture/text/HUD。核心 `Game::tile_quads()`、`Atlas` 合成与 CLI `capture --map`
    仍保留给取证/诊断。T12 的单纹理烘焙方案和 packet 字段只作历史记录，
    `t12_tile_bake*` 已删除；当前源码不包含 `Atlas::composite_tile_layer()`。
  - atlas 上传改为只发打包内容包围盒。旧实现的整页 4096² 上传为 **64 MiB/次**，
    现已移除；`m17_render_regressions` 当前包围盒示例为 2607x576 / **5.7 MiB**，
    19:07 读档 600 帧为 `sync_uploads=1` / `sync_MiB=4.1`、`wolf_avg_ms=0.443`、
    `draw_avg_ms=0.302`、`physics_avg_ms=0.752`（`work/out/t13_final_loadsave_600.log`）。
    该日志早于最后一轮气球对话补丁，只作性能路径证据。
  - 已修并有回归：黑色阴影人头（CE63 tone 填充零）、黄绿斑点/黄色地图背景
    （前端不再发 tile）、夜间首次提示点击消失、保存/相册/数据/结束图片矩形命中、
    夜间数据图标被结束按钮覆盖时隐藏、BAD 条负缩放、侧栏两个三角把手
    （状态 y≈118..157、物品 y≈260..297；关闭面板仅右侧 25px 在屏内，保存图标优先）、
    卧室内妹妹 900..903 可见矩形并集命中（2026-11-16 订正：站立立绘改为纯显示层，
    普通卧室按全身矩形命中）、身份-CG 分支。中央对话也已修：
    `36013` 使用消息正文行距并清理 `\ax/\ay` 前导，气球向上增长，三行落在
    493/516/539，气球可见时过滤原生 `19500/19501`；`m17_text_layer` 3 passed。
  - `m14_visual_regression` 当前 **5 passed**：saveui 的 101 像素差已归因为测试
    遗留的 `SaveData03.sav` 第四存档格。隔离只保留出货 `SaveData01/02` 时恢复
    25 live / 13 text pictures、non-black 576227；与基线 576221 只差 6 像素
    （光标/栅格相位）。已加 `depends_on_save_grid` fixture 守卫，未改基线。
    侧栏现在只响应 `try_side_panel_handle` 的两个三角把手区：状态
    `STATUS_HANDLE_Y=(118,157)`、物品 `ITEM_HANDLE_Y=(260,297)`；关闭面板仅右侧
    25px 在屏内，空白滑条（例如 y=192）不触发，保存图标等图片按钮优先；仍无
    按住拖拽手势。哥哥体力条只有 `精力 3/3` 与
    `行动力60/65` 文本证据（CE214），数据中无独立图形槽位；保存按钮没有独立
    hover 资源；BAD 外框厚度与人物 alpha 轮廓仍缺原版证据。`36014` 的
    `message` 字面量在原版实机图 `work/out/shot_metrics/full_89EF.png`（由 `prt sc/`
    的 1532×862 窗口截图缩放而来）中同样出现在名牌上，属零售行为；在确认不同说话人
    的名牌规则前**不按占位符隐藏**。连续同人翻页的瞬态闪烁仍需原版逐帧证据，未加 latch。
  - 旧编号必须分源：**历史台账 BUG-20/21 已闭环，22/23/24 非缺陷**；**报告 §六
    BUG-20/21/22/23/24 已全部闭环**。§六 BUG-21 于 2026-11-13 在 `install_map`
    中按 `MAP_SELF_BASE` 清扫无主地图协程（`COMMON_SELF_BASE` 不受影响），
    `m16_old_bug_review` 由此变为 4 passed / 0 ignored（`hist_bug20` / `hist_bug23`
    空范围 no-op / `hist_bug24` / `report_s6_bug21`）；旧台账 BUG-23 不应再写成
    “用户可见仍未修复”。
  - **最终 DLL 已重建并验收**：`godot/bin/wolf_gdext.dll` 为 20:09:05，
    7,651,840 字节，SHA-256 `fee3e727f7ad964a8ccd2b57aaf600d743c1405a2eb702eed5d41ea794efadd1`，
    与 `target/godot` 同哈希。最终 `smoke-godot.sh` 全绿，
    `parity-godot.sh 600 --pixel-check=0` PASS；读档 180 帧
    `wolf_avg_ms=0.565` / `draw_avg_ms=0.287`、黄/绿像素均为 0；新游戏
    300 帧三行正文 493/516/539 且无原生 `19500/19501`。若用户仍看到旧现象，
    必须先完全退出 Godot 编辑器/游戏进程再重开，Windows 不会热替换已加载 DLL。
  - **T12 补丁 + m14 收口（2026-11-13 续查）**：`Assets::alpha_bounds_in` 二级键缓存、
    `install_map` 的 `MAP_SELF_BASE` 清扫、`wolf-gdext` 选项双 clone 合并均已落地。
    `m14_visual_regression` 由 2 红转 **5 passed**：T18 `1a9fafe` 的 slot 230 行动力文本
    拆分只让两场景的 text picture/item/line 各 +1，像素基线 533187/554890 **未动**；
    T18 的稳定 `hover` 让 CE238/CE239 hide 页不再每帧重画，停靠侧栏从零售 0.2 alpha
    变成 1.0，已在 `game.rs` 用 `SIDE_PANEL_PARKED_ALPHA=0.2`（`x ≤ -300` 且无过渡）
    复原。细节见 `docs/archive/HANDOFF_T12_PATCH_AND_LEDGER.md` §4.1。
* **审计修复轮（2026-11-13 晚，当前状态）**：`docs/archive/reviews/imouto_life_rebuild_fixes_and_full_audit.md` 的 §一 6 项截图与 §二 P1/P2 已落地。选项 `(0,0)` 回退居中 + 控制码剥离；失活 `choices` 由 `frame`/`install_map` 自动回收（`m3_mouse_menu` 14 passed）；行动力条在黑屏开场不再误出，宿主条改 100×12 深灰槽 + 亮边（`HUD_ACTION_VALUE_X=716`）；`36002` 底边钳到 576，`m17_ui_regressions` 21 passed；`message` 名牌按原版实机图保留，连续同人翻页瞬态仍待原版逐帧证据。当时 RNG 读档按 `playtime_frames` 定位表游标；2026-12-01 起改为按 playtime 派生本地 seed（零售 seed 在 `SavePart3` word1，端口刻意不采用）。Godot `audio_cache` 上限 64、`key_config_revision` 缓存、`WolfText` 段落缓存。m14 仍 **5 passed**（533187/554890），workspace 只余既有 `m3_manual_rules::late_night_bedtime...`；Godot 9 个 headless 脚本全绿。两轮报告见 `docs/reviews/AUDIT_REBUILD_FIX_REPORT.md`；代码提交 `b2b6998` 已 push `origin/master`。
* **Gemini 全量审查 `1c76dcc` 处理（2026-11-14，当前状态）**：`docs/archive/reviews/CODE_REVIEW_1c76dcc_superseded.md` 新 P1 成立并已修——`Game::text_quads` 现将 `balloon_frame_growth()` 提前计入 `TextQuadKey`，`36014` 人名牌在多行流式换行时随 `36008..=36012` 同步上移；新增 `a_streaming_balloon_lifts_the_nameplate_through_the_text_cache`（1 passed）。P3 行动力条按报告方案 2 右对齐：`HUD_ACTION_LABEL_X 560→545`、`HUD_ACTION_BAR [608,18,100,12]→[593,18,100,12]`、`HUD_ACTION_VALUE_X 716→750`，`GameView.gd` fallback 同步；新增三位数回归（1 passed），`m14_visual_regression` 仍 **5 passed**（533187/554890）。报告两条“待核对 `1a9fafe`”均已在当前代码闭环：`121` 不再对 `SelfVar` 强制 `batch_count=0`（`op121_self_range_updates_every_slot_in_the_range`），瞬时 `Move` 已清 `transition` 且 `move_cancels_an_erase_fade` 断言 `opacity==255`；`spawn_child` 也已继承 `is_parallel`。`125` 单协程同帧多次 `123` 只消费一次仍保留为已知边界项。额外发现 `m3_status_panel::ce238_relative_panel_lands_at_the_left_edge` 失败（面板停在 -305），本轮未触碰相对绘制路径，待单独排查。详见 `docs/reviews/GEMINI_REVIEW_1c76dcc_FIX_REPORT.md`。
* **实机截图四轮复核与 5 项视觉/交互缺陷闭环（2026-11-15，当前状态）**：
  1. **名牌右半边残留彻底消除**：`exec.rs` 为 `PictureAction::Move` 解码 `head & 0x0100_0000` 标志位的 `span`；`picture.rs` 实现范围批量移动（`lo..=hi`），CE270 执行 `150 Move 36008..36012` 时所有名牌组件同步淡出至 0 透明度，右半圆角（36010）残留彻底消失。
  2. **妹妹对话框加高 136px & 头像完整容纳**：按原版实机视觉效果（`ptr_sc/卧室_点击妹妹_首句话.png`），妹妹说话出现半身头像（36002）时，气泡对话框统一定位加高至 136px（`BALLOON_FACE_FRAME_MIN_HEIGHT = 136`，y=428..564）；头像底边统一定位在 `BALLOON_FACE_BOTTOM_Y = 563.0`（发顶在 y>=444，距名牌底边 434 留出 10px 清晰空隙），头像完整容纳于对话框内，不超出底边亦不被名牌遮挡。
  3. **警戒度等黑色实心格子对齐与消除叠影**：彻底移除 `message.rs` 和 `textpic.rs` 中的 `inline_box_glyph`，文本层不对 `\img` 生成字符；仅由 `Atlas::sprites_with_panel_rect_excluding` 渲染原版 19x20 PNG 精确贴图 quads，消除 Unicode 字符与贴图的双重叠印与字宽步进错位，格子完全对齐、无错位。
  4. **选项游标小框高度与包裹**：`choice.rs` 将游标框高度调整为 `(pitch + 1.0).max(font_px + 4.0)`（28.0px，行距 27.0px），顶部 Y 坐标设为 `row[1] - 2.0`；在选项文字上下各留出 2px 边距，文字上下笔画完整居中包裹，无任何笔划被截断。
  5. **恶作剧界面光标切换与按钮可点**：
     - 光标：`GameView.gd` 每帧监测，当 Picture 2999（手掌/注视/谈话等恶作剧光标）存在且可见时自动隐藏原生箭头（`Input.mouse_mode = Input.MOUSE_MODE_HIDDEN`），在光标销毁或窗口失焦时恢复 `MOUSE_MODE_VISIBLE`。
     - 按钮：`PICTURE_ACTION_CONTROLS` 补充 `(1109, 22, "Picture/pose_iconarea.png")`，`picture_action_event_at` 规范化 Windows 反斜杠路径，`Game::hover()` 补充 1109；在正常夜间互动下实机验证点击结束（1108）弹出确认选项 `["是", "否"]`，点击姿势（1110）弹出换姿势选项 `["是 ", "否 "]`，点击存档（-5）稳定唤起存档界面（CE14）。
  6. **验证**：`godot/tests/verify_ui_and_interaction_fixes.gd` 通过；`bash tools/smoke-godot.sh` 全套 100% 通过；`godot/bin/wolf_gdext.dll` 同步更新生效。
* **深度审查 BUG-25..BUG-48 修复完成（2026-11-12 封板快照）**：现行审查报告为 `docs/reviews/CODE_REVIEW_4ROUND.md`（第一至四轮），T0–T11 已全部落地。`cargo fmt --all -- --check` / `git diff --check` 通过，`cargo check -q --workspace` 0 error，默认 `cargo test -q --workspace` exit 0；真实数据 workspace 仅剩 2 项既有 `db` 姊妹作期望差异，AutoEvents 与标题历史差异已消除。`verify` PASS 64 / 1 SKIP，`precompile` PASS 19 / 0（blocks 5416 / loops 881 / implicit_closes 0）；`m14_visual_regression` 最终 **5 passed**：saveui 的 101 像素差已归因为 `SaveData03.sav` 第四格 fixture 漂移，隔离 01/02 两格后 25/13、576227（差 6 像素光标/栅格相位），已加 `depends_on_save_grid` 守卫且未改基线。CE43 改为标题菜单进入沿一次性触发，CE94 曾恢复 9280x1152 tenths 几何与真实 `<TRI-RIGHT>`，saveui 回到 13 text pictures / 54 glyphs / 27728 textured / atlas 21。Godot build/smoke 通过，parity 600 帧 PASS；m16 三组回归共 17 项真实数据全过。清理后 `du -sh .` = **8.1 GB**（work 796 M / target 7.3 G）。实施细节见 `docs/reviews/HANDOFF_DEEP_REVIEW_FIX.md`，任务收口见 `docs/reviews/TASKS_REMAINING_BUGS.md` §0。**当前工作区已撤销 tenths 渲染补偿；2026-11-13 复核后默认全量测试仅剩既有的 `m3_manual_rules::late_night_bedtime_skips_to_next_evening`，真实数据下另有两项既有 `db` 文本差异，以 §0.1 的最新实况为准。**

* **全量静态字节码深度审计沉淀与 5 项深水区系统缺陷归档（2026-11-11）**：编写并沉淀 `tools/audit_bytecode.py`，全量静态扫描 350 个 Common Event 与 8 张地图 102 个地图页面的 **63,506 条指令**，生成 `work/out/BYTECODE_AUDIT_REPORT.md`。审计引擎涵盖全量操作码覆盖、虚拟硬件状态差集、Picture 槽位主/并行协程竞争碰撞（定位 15 组交叉槽位）、循环无让步死循环风险、视口级演出特效等 5 大维度。新排查出 **BUG-20**（地图动态实体跟随气泡/图标坐标锚定缺失，`character_state` 字段 6/7 恒返回 None）、**BUG-21**（鼠标滚轮系统彻底瘫痪，`engine_state(10)` 滚轮移动量硬编码 0）、**BUG-22**（鼠标移出窗口检测失效，字段 11/12 走 `_ => None` 导致指针残留）、**BUG-23**（全屏闪烁与震动因无挂载 Picture 被抛弃）、**BUG-24**（按键连发延迟误绑定到 `sys(15/16)`）。已同步更新 `work/out/review/POST_DEEPSEEK_BUGS_INVESTIGATION_REPORT.md`，总缺陷台账扩充至 24 项，升级为五批次修复路线。消解各文档历史冲突：纠正 `docs/milestones/M3_EVENT_GRAPH.md` 的 `raw - 600_000` 错误公式为 `caller + (raw - 600_100)`；统一 BUG-02（人名牌）闭环口径（固定模式由 290 视口平移固定在 276,456 屏内，已由 op112 掩码剥离闭环并经 `m15` 验证，不依赖 `character_state`；消解与 BUG-20 的概念重叠）；统一 BUG-04 为 NOT-A-BUG。
* **POST_DEEPSEEK 审查 19 项修复完成（2026-11-11）**：18 项修复、BUG-04 判为原版设计。VM 补 `250` 字符串写库、`210/211` 600_100 相对事件、跨事件公共 Self（15M+100*ev+slot）、`121/122` 间接代入、`213` 未命中不再杀协程、`125` 单帧清零、`123` 鼠标边沿广播；存档网格鼠标槽位与同帧刷新、负槽命中盒、地图换页不强杀父事件、UI 按槽位排序、BGS 独立总线 + 同曲跳过、EndGame 退出、op102 外部点击。**BUG-02 已闭环**：根因是 `CE270 pc92` 的 `112` 操作数 `0x11186A05` 把字符串变量类型标志放在 bit 24，低 24 位 `0x00186A05 = 1_600_005` 才是 CSelf5；旧解码保留 bit 24 后每帧误判“消息变化”，反复清 `self56` 并隐藏名字牌。`eval_string_condition` 左右操作数统一 `raw & 0x00FF_FFFF` 后，图 `36014` 在消息期间持续可见。`tests/m15_balloon_name.rs` 要求连续 60 帧可见、文本含“妹妹”、矩形非空且完全在 1024×576 内、`warnings == 0`。固定模式 `2002` 的屏幕位置由 `290` kind 2 对 `36000..36015` 的 `(512,536)` 平移得到，`36014` 约在 `(276,456)`，不需要 `character_state`；**不要伪造角色坐标**。验证：默认 workspace exit 0；数据套件仅 7 个既有姊妹作差异；verify PASS 64/1 SKIP；precompile PASS 19/0；m14 5/5（title peak=8）；smoke-godot exit 0；parity 600 帧 PASS。**复核收尾补充**：`Screen::picture_rect` 对 CE131 等 window 图改为使用窗口盒而不是 18x18 皮肤，修复真实鼠标点击可见槽位仍落到第 1 槽的问题；新增 `m3_menu_screens` 槽位中心命中、`m3_hud_buttons` 连续开关菜单、`m3_event_page_switch` 阻塞事件清理三组回归。`dynamic_labels` 基线由 51 修正为实测 3。工作区清理后 `du -sh .` = 7.5 GB。
* **独立审查 17 项缺陷修复完成（2026-11-11）**：VM（op111 运算符掩码/位积、op121 溢出、op122 高级模式、op213 跳入/跳出循环上下文）、文本（`\cdb`/`\udb`/`\sdb` 展开 + numeric 回退、消息右边距 32 px）、图片（锚点 2..6、独立 X/Y 缩放与存档 `scale_y`、九宫格整体吸附）、输入（鼠标短按锁存、Enter 边沿、失焦首帧屏蔽）、存档（`mds1` 字符串、公共事件 Self 池、BGM）、Godot（跨平台字体、atlas 满时重打包）、parity（`--menu-only --prime`，600 帧 MAE **0.7529 PASS**）。CE63 空消息框、CE240/241 立绘、CE244 行动力等实机问题均已回归；测试对 Stateful 公共事件改为按需清空/播种 Self 池，`m3_visual_text` 的读档上下文改为真实 `prime_engine() → load_save()` 顺序。
* **Godot 迁移 P0 + P1 核心 + P2 输入/文字/长程 parity 完成（2026-11-10）**：新增 `crates/wolf-gdext`（GDExtension 混合桥，gdext 0.5.5 + `api-4-7`）与 `godot/` 工程；Godot 4.7.2 负责窗口/渲染/输入/音频，Rust 保留格式/VM/存档/游戏层。标题菜单与 Rust `title.png` 基线 **99.779% 像素完全一致**。**输入**：`WolfKeys.gd` 镜像 `play.rs` 的 scancode+100 表与 `App::bits()`，`key_map.gd` 97 项全过；`GameView` 用 `_input` 跟踪物理键并通过 `WolfGame.key_config()` 实时吃 Sys52/54/56 改键。**读档界面**：`load_menu.gd` 从标题菜单用真实 Down/Enter 进入 CE14→CE131，两次 Down 落到空槽 3（确认不加载），Up 两次 + Enter 加载 `SaveData01`，退回卧室 **50 picture / 14 text**，含 `220 SaveLoad: loaded`。**文字**：`WolfText.gd` 按 cosmic-text 基线 `round(y)+round(size*1.023193)` 与 FreeType ascent 差做逐字号 shift，四份 ±2px 黑字复刻 `\E`；新游戏 600 帧 **MAE 0.769→0.368、±8 99.28→99.45%**，零售读档 **0.888→0.423**，消息 300 帧 **2.191→0.594、±8 98.48→99.14%**；标题不变，文字 rect 外零回归。**长程 parity**：`tools/parity-godot.sh` 在 600/1200/1800 帧逐项等于 Rust（16,038/43,938/71,838 指令；4,526/14,726/24,926 picture；15 message/3 choice/0 warning/3 sound），600 帧像素 MAE 0.3680。**冻结过渡审计**：161/162 只在未注册的 `SampleMapB.mps`（PlayerTouch 示例）出现，正式 5 张图没有，故本作不可达；实现与单测保留。**存档闭环**（同日已修）：`savegame::part1_from_map` 在模板 Part1 为空时写地图快照与 35 个对象，静态字段与零售 SaveData01 零差异，新游戏 save→load→resume 恢复 SampleMapA。**P2 补丁（同日）**：标题 CE43 是单次渲染器，光标变化时 `AutoEvents::restart(43)` 重放，深色 `menu*_a` 跟随方向键/滚轮/悬停；`Game::apply_wheel` 让 op102 选项直接移光标、CE131 存档网格滚轮=左右页键、其它 123 菜单=上下；`GameView` 用 `_input` 锁存鼠标按下/坐标，快速点击与右键不再丢；`--capture` 冻结物理帧；Godot 全局字体 fallback 实测会把文字度量改坏（600 帧 MAE 0.368→3.11）已回退，21,009 个静态字符只缺 5 个私用区/乱码码点。新增 `m6_title_wheel.rs`、`mouse_latch.gd`、`title_wheel.gd`、`gameview_title_wheel.gd`。**陷阱**：玩家保存会覆盖 `work/Data/Save/SaveData01/02.sav`，已备份到 `work/out/player_saves_2026-11-10/` 并按 50-picture 出货状态恢复；`m14_visual_regression` 增加 `depends_on_save` 守卫。**仍缺**：游戏内存档点（`SampleMapA ev5` 调 CE14）的脚本化写槽验证、weight 400 字重对照、真缺字时的逐字形 fallback、Part1 运行态字段、导出打包。排查流程见 `docs/frontend/GODOT_DEBUGGING.md`，迁移细节见 `docs/frontend/GODOT_MIGRATION.md` §4–6。
* 里程碑 **M0–M7 全部完成并推送**。
* **C 任务**（原版 Game.exe 静态逆向，Ghidra 12.2 + JDK 25）已完成，结论见
  `docs/engine/ENGINE_BEHAVIOR.md` §3.2、`docs/engine/RE_GAME_EXE.md` 与 `docs/re/*.md`；
  其中可落地部分**已改到 crates/**（提交 4ac380d）。
* 验证基线：`cargo test -q --workspace` **exit 0**；本作数据套件
  `WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q --workspace --no-fail-fast` 仅 7 个
  既有姊妹作期望差异（auto_events 3、db 2、game title 2）；
  `wolf-cli verify` **PASS 64 / 1 SKIP**（dxarchive.header）。
* 2026-11-03：opcode 102 的空可选行动不再画成 `0` 行（CE245 夜菜单 5 行、CE248 游戏菜单 4 行）；
  `cargo test -q -p wolf-cli --test m14_visual_regression` 5 passed，日命令基线已按 5 行重录。
* 2026-11-03：HUD/普通 text picture 改用 `Game.dat` 的 Bold face（cosmic-text 请求 400 时会退到 Segoe UI Symbol，数字窄 16%）；`19:30` 墨迹宽度 53→63 与实机参考一致，并补 4px 垂直基线偏移；存档 tenths UI 标签仍用 regular 400。`cargo test -q --workspace` exit 0，视觉回归 5 passed。
* 2026-11-03：普通像素 HUD 文本的 ASCII 空格按 **0.5 em** 度量（原版混合字体/字距的事实规则），其余字形仍用 msyhbd 实际 advance；右上 `同居 1天` 整块由 x≈952.6 左移到 943.3，line2 宽 47.3→56.7（参考≈57），`19:30` 不变。capture 文本 quad 按空格拆成独立 span，单测里的空格式期望已改为忽略空白比较。`cargo test -q --workspace` exit 0，视觉回归 5 passed，verify PASS 64/1 SKIP。
* 2026-11-03：新增可双击游玩发布包 `crates/wolf-launcher` + `tools/package-playable.sh`；安装到 `D:\program\Imouto Life`（`Imouto Life.exe` + `runtime\wolf-cli.exe` + 全量 `Data\`，188 MB），zip 153 MB 在 `work/out/dist/Imouto Life-0.1.0-playable.zip`。包内 release `wolf-cli verify` PASS 64/1 SKIP，`capture --menu-only` 1024x576 渲染成功。 `cargo test -q --workspace` exit 0。清理：删除 `work/out/zipcheck`、`work/out/launcher_probe`、`target/debug/incremental`、`target/release`；当前 `du -sh .` = 5.6 GB。
* **真机 GPU play 路径已验证**（2026-11-02，RTX 5060 Laptop / Vulkan / 1024x576）：
  boot 600 帧、load-save 900 帧、event 245 600 帧、menu-only 600 帧，四个入口全部
  **exit 0 / 0 warning**；标题画面离屏 capture 正确。
* 工作区 `du -sh .` = **7.5 GB**（2026-11-11 复核收尾清理后：work 334 M，其中 `work/Data` 176 M、`work/out` 159 M；target 7.1 G = debug 6.2 G（Rust CLI/测试全量）+ `target/godot` 894 M；`target/debug/incremental`、`target/release`、`target/ver6`、`work/out/dllprobe` 已清，未跟踪 probe/dump 已清）。Godot 运行时只编 `wolf-gdext`（不含 wgpu/winit），旧 debug 栈是 Rust CLI/测试所需；P3 下线旧前端后可清。
* 2026-11-03 工作区 `du -sh .` 为 **5.6 GB**（当时 target 4.1 G；release/incremental 已清；work 1.5 G = Data 176 M + work/out 1.3 G；发布包在 `D:\program\Imouto Life` 188 M）。该数字仅作历史对照。

### 11.2 最近三轮摘要

| 时间 | 内容 | 提交 |
|---|---|---|
| 2026-11-14 | 实机排查三轮：开场空槽/19:00 卧室背景/连续同人名牌/随机事件时间种子/夜间部位与姿势点击/格子条全面闭环 | 本提交 |
| 2026-11-14 | 实机截图二轮复核：开场空槽、茶摊乱码、格子条基础映射 | beb9693 / e5b4d61 |
| 2026-11-14 | 代码审查修复：Gemini 审查 1c76dcc 闭环，行动力条拆分重构 | 112ed76 |


### 11.3 仍开放的事项

* 气泡消息/人名牌已闭环（2026-11-11），不再列为开放事项；根因、修复与几何结论见 §11.1。
* 打字机速度（原版约 2× 当前实现）——`Sys9→p+0x80` 写入点未定位，本作 CE48 速度 500 ≈ 瞬显，暂不改。
* 选择面板宽度加数属 **B 级**：89EF 实测 156.3 = 140+16 精确吻合，EE37 多 5.3 px 未解释。
* `kind≥0` 掩膜过渡、`window.rs` 极小盒角折半——本作不触发，明确不实现。
* 存档/读档界面（CE94/CE131）的十分之一单位几何是 2026-11-02 的历史修复记录；当前工作区已删除 `Screen::ui_scale_for`、`TENTHS_UI`/`tenths_block` 与渲染二次 `/10`，不应再把该补偿当作现行实现。历史测量见 docs/re/SCREENSHOT_METRICS.md §6；**注意**：`work/Data/Save/SaveData01.sav` 曾被玩家在存档界面覆盖为含 94 张存档界面图的版本，依赖它精确像素数的测试已改为自洽断言或按「非干净 HUD 存档」跳过。设置界面（CE95）的 tenths 描述同样是历史依据，当前文本样式由 `Game::uses_regular_ui_text` 处理。
* `m14_visual_regression` 已于 2026-11-13 收口为 5 passed（停靠侧栏 alpha 回归已修复、
  行动力拆分只重钉文本计数），详见 §11.1 末条与 `docs/archive/HANDOFF_T12_PATCH_AND_LEDGER.md` §4.1。
