# Imouto-Life-Monochrome (`d82037a`) 全仓冷启动深度静态审查与修复指导报告

- **审查基线**：`d82037ac1ba6d6ff225b6c681980c9ea08b400ea`（曾临时标注
  `v0.1.3`，该 tag 与对应误发布 Release 已删除）
- **审查范围**：全仓冷启动通扫，覆盖全部 **9 个 Rust crate**（`wolf-format`、`wolf-save`、`wolf-vm`、`wolf-audio`、`wolf-render`、`wolf-game`、`wolf-gdext`、`wolf-cli`、`wolf-launcher`）、**Godot 前端**（`GameView.gd`、`WolfKeys.gd`、`WolfText.gd`、`project.godot`、`export_presets.cfg`）及 **打包/工具链**（`tools/`、`.github/workflows/`）。
- **核心成果**：在先前增量审查覆盖之外，本次全仓深挖额外发现了 **1 处 P0 级外部导入存档 OOM 崩溃漏洞**、**4 处 P1 级缺陷/回归** 与 **5 处 P2 级边界隐患**；下文同步给出每项问题的精确代码级修复指导、回归测试写法与验证命令，确保与既有修复零冲突。

> **整改状态（2026-11-30）**：`AUD-01`..`AUD-09` 已落地，`AUD-10` 的重复
> 解码优化已落地，三端 standard-delta profile 对齐暂缓。逐项证据与验证结果见
> [full_codebase_deep_audit_d82037a_FIX_REPORT.md](full_codebase_deep_audit_d82037a_FIX_REPORT.md)。
> 文末关于 0.1.2 旧 keystore 的阻塞提醒已由 0.1.3 新签名本地候选解决；候选
> 尚未经用户验收和发布，不影响本轮代码整改。

---

## 一、全仓缺陷总表（按严重度排序）

| 编号 | 级别 | 类型 | 精确位置 | 问题摘要 |
| --- | --- | --- | --- | --- |
| **AUD-01** | **P0** | 安全 / OOM 崩溃 | `crates/wolf-save/src/vardb.rs:180-185` | 当 `numeric == 0`（无数值字段或空配置表）时 `ensure_fits(r, row_count, 0, ...)` 失效，恶意/损坏 `.sav` 在 `validate_save_bytes()` 导入校验阶段即可触发 OOM 直接 `abort` |
| **AUD-02** | **P1** | 版本漂移 | `godot/scripts/GameView.gd:15` | `project.godot` 无版本号配置，运行时实际读取 `APP_VERSION_FALLBACK`，但仍停留在 `"0.1.2"`，未同步升至 `"0.1.3"` |
| **AUD-03** | **P1** | 差分完整性 | `crates/wolf-game/src/assets.rs:627-663, 717` | `WOLFDLT1` 未落地 `base` 身份校验（无 `base_crc32`，且未禁止 `depth > 0` 命中 Mod overlay / 散文件），覆写同尺寸底图时会静默合成错图 |
| **AUD-04** | **P1** | 读档软锁遗漏 | `crates/wolf-gdext/src/lib.rs:1011` | `WolfGame::load_save()` 仍调用旧的 `game.resume_loaded_map()` 而非 `resume_loaded_map_with_fallback()`，与 `Game::frame()` 读档兜底不一致 |
| **AUD-05** | **P1** | 隐私回归 (`PUB-05`) | `tools/package_tui.py:297, 299` | 新增的 `package_tui.py` 重新硬编码了开发者本机私人路径（`E:\Study\github program\...`、`D:\Program\...`），违反 `PUB-05` 隐私脱敏规范 |
| **AUD-06** | **P2** | 契约不一致 | `crates/wolf-gdext/src/lib.rs:1029-1036` | `validate_save_bytes()` 注释宣称校验 `checksum-valid`，但实现仅调 `SaveFile::parse().is_ok()`，未检查 `checksum_ok()` |
| **AUD-07** | **P2** | 大小写边界 | `crates/wolf-game/src/assets.rs:628-634, 839` | `normalize()` 保留大小写，导致 `delta_names` 嵌套检查对路径大小写敏感 |
| **AUD-08** | **P2** | 防御边界缺口 | `crates/wolf-game/src/assets.rs:1058-1071` | `blit_rect()` 未检查 `x_offset + row_bytes <= dst_stride` 且 `rows + y_offset` 未使用 `checked_add` |
| **AUD-09** | **P2** | 音频语义遗漏 | `crates/wolf-audio/src/engine.rs:253-255` | `play_bgs_with_fade()` 同曲早退时未更新当前 BGS 音轨音量（与 `play_bgm_with_fade` 不对称），仅调音量的 BGS 指令被静默忽略 |
| **AUD-10** | **P2** | 工程效率与对齐 | `tools/package/delta_media.py:323-347` & 打包脚本 | `delta_media.py` 二次完整解码全部 671 张图片且单线程编码；`standard-delta` 仅接入了 Android，Windows/iOS/TUI 尚未对齐 |

---

## 二、逐项问题剖析与具体代码修复指导

### [AUD-01 / P0] `wolf-save::vardb::VariableType::parse` 在 `numeric == 0` 时可被恶意 `.sav` 触发 OOM

- **位置**：`crates/wolf-save/src/vardb.rs:180-185`、`crates/wolf-save/src/lib.rs:960-977`
- **根因**：`ensure_fits()` 计算 `count.checked_mul(item) <= Some(r.remaining())`。当 `config` 为空或全为字符串字段（`def >= 2000`）时，`numeric == 0` 导致 `item == 0`，`ensure_fits` 恒通过；随后的 `Vec::with_capacity(row_count as usize)` 对恶意 `.sav` 中的 `row_count = 0xFFFF_FFFF` 直接申请数十 GiB 内存，在 `release-dist`（`panic = "abort"`）下于 `validate_save_bytes()` 阶段直接闪退。
- **修复指导**：
  1. 在 `crates/wolf-save/src/vardb.rs:180-185`，将每行最小字节数改为按全部字段计（字符串字段也有 4 字节长度前缀），并对空配置表加硬上限，同时限制预分配容量：
     ```rust
     let row_count = r.u32()?;
     // Every numeric field is 4 bytes and every string field has at least a
     // 4-byte length prefix. When a type has no fields at all, refuse absurd
     // row counts instead of letting `item == 0` bypass `ensure_fits`.
     const MAX_EMPTY_CONFIG_ROWS: u32 = 65_536;
     if config.is_empty() {
         if row_count > MAX_EMPTY_CONFIG_ROWS {
             return Err(wolf_format::error::Error::field(
                 "VariableType rows",
                 r.pos(),
                 format!("{row_count} empty rows exceeds limit {MAX_EMPTY_CONFIG_ROWS}"),
             ));
         }
     } else {
         let min_row_bytes = config.len().saturating_mul(4);
         ensure_fits(r, row_count as usize, min_row_bytes, "VariableType rows")?;
     }
     let mut rows = Vec::with_capacity((row_count as usize).min(4_096));
     ```
  2. **必补单测（`crates/wolf-save/src/vardb.rs` `#[cfg(test)]`）**：构造 `config = []` 且 `row_count = u32::MAX`、以及 `config = [2000]`（纯字符串字段）且 `row_count = u32::MAX` 的微型字节流，断言 `parse_bytes()` 返回 `Err(_)` 且不 OOM。

---

### [AUD-02 / P1] `GameView.gd:15` 版本回退常量漏升 `0.1.3`

- **位置**：`godot/scripts/GameView.gd:15`、`tools/package_tui.py:193, 199`
- **修复指导**：
  1. `godot/scripts/GameView.gd:15`：
     ```gdscript
     const APP_VERSION_FALLBACK := "0.1.3"
     ```
  2. `tools/package_tui.py:191-200`：当 `Cargo.toml` 解析失败时直接报错而非静默回落 `"0.1.0"`，避免打包产物意外带出旧版本号。
  3. **防复发**：在 `godot/tests/smoke.gd` 增加 1 条断言，确认 `APP_VERSION_FALLBACK` 与 `Cargo.toml` 的 `[workspace.package].version` 一致。

---

### [AUD-03 / P1] `WOLFDLT1` 缺少 `base` 身份校验，Mod / Overlay 覆写底图会静默错图

- **位置**：`crates/wolf-game/src/assets.rs:541-663, 716-735`
- **修复指导（推荐最小改动方案 A：不改 `WOLFDLT1` 格式，零协议破坏）**：
  1. 新增来源枚举，让 `read_one` / `read_bytes` 显式区分数据是否来自 `media.pak`：
     ```rust
     #[derive(Clone, Copy, Debug, PartialEq, Eq)]
     enum AssetSource {
         External,  // mod overlay、根目录散文件、或经过 byte patch 修改
         MediaPack, // 未被覆盖的只读 media.pak
     }
     ```
  2. 在 `read_one()` 中：命中 `overlays` 或 `self.root` 返回 `(bytes, AssetSource::External)`；命中 `self.media` 返回 `(bytes, AssetSource::MediaPack)`。在 `read_bytes()` 中：若 `self.patches.apply_bytes(...)` 实际修改了字节（可通过比较或返回值判断），将来源降级为 `AssetSource::External`。
  3. 在 `Assets` 结构体增加 `base_sources: HashMap<String, AssetSource>`（在 `clear()` 中同步清空），并在 `load_inner(name, depth)` 中校验：
     - 若外层 `delta` 来自 `AssetSource::MediaPack`，加载 `delta.base_path`（`depth == 1`）时，若其来源为 `AssetSource::External`（无论是新读还是缓存命中），立即返回：
       ```rust
       return Err(delta_error(
           name,
           format!("delta base {} was overridden by an external overlay or loose file", delta.base_path),
       ));
       ```
     - 若外层 `delta` 本身就是测试/开发期的 `AssetSource::External` 散文件（如 `media_delta.rs` 的现有夹具），允许同源 `External` 底图，完全兼容全部现有测试！
  4. **必补单测（`crates/wolf-game/tests/media_delta.rs`）**：把 `delta` 放进 `MediaPack`，同时在 `overlay` 目录放一张同尺寸不同像素的 `base.png`，断言 `assets.load("Picture/delta.png")` 返回 `Err(AssetError::Delta { .. })`。

*(若后续希望连不同版本的 `media.pak` 也做强绑定，再平滑升级为带 4 字节 `base_crc32` 的 `WOLFDLT2`。)*

---

### [AUD-04 / P1] `WolfGame::load_save()` 漏调 `resume_loaded_map_with_fallback()`

- **位置**：`crates/wolf-gdext/src/lib.rs:1011`
- **修复指导**：
  ```rust
  match game.resume_loaded_map_with_fallback() {
      Ok(map) => {
          godot_print!("wolf-gdext: loaded save, map {map}");
          true
      }
      Err(err) => {
          godot_error!("wolf-gdext: resume after load failed: {err}");
          false
      }
  }
  ```

---

### [AUD-05 / P1] `tools/package_tui.py` 清理本机私人硬编码路径（恢复 `PUB-05` 合规）

- **位置**：`tools/package_tui.py:290-303`
- **修复指导**：删除 `E:\Study\github program\...` 与 `D:\Program\...` 两行，仅保留跨机器通用探测：
  ```python
  guesses = [
      REPO_ROOT.parent / "Godot_v4.7.2-stable" / "Godot_v4.7.2-stable_win64.exe",
      REPO_ROOT.parent.parent / "tools" / "Godot_v4.7.2-stable" / "Godot_v4.7.2-stable_win64.exe",
  ]
  ```

> **补充清理（2026-11-30）**：整改后复扫又发现 `setpath.ps1` 固定仓库路径、
> Android 打包脚本固定 JDK/NDK 路径、parity 脚本固定 Godot 路径、Ghidra
> 脚本固定安装路径及对应 README 示例。已统一改为 `$PSScriptRoot`、
> `JAVA_HOME` / `JAVA21_HOME`、Android SDK/NDK 环境、`GODOT_BIN`、
> `GHIDRA_HOME` / `GHIDRA_INSTALL_DIR` 与通用安装目录探测。

---

### [AUD-06 ~ AUD-10 / P2] 其余 5 项精确修改指导

1. **`AUD-06` (`crates/wolf-gdext/src/lib.rs:1029-1036`)**：
   - 若遵循 `F-05`（允许坏校验和存档导入并在加载时告警）：将第 `1029` 行注释改为 `/// Returns true when bytes parses as a structurally valid WOLF .sav.`；
   - 若导入门禁要求强校验：将第 `1035` 行改为 `wolf_save::SaveFile::parse(bytes.as_slice()).is_ok_and(|save| save.checksum_ok())`。
2. **`AUD-07` (`crates/wolf-game/src/assets.rs:628-634, 659`)**：
   - 将 `delta_names` 的查询与插入统一改为 `normalized.to_ascii_lowercase()`：
     ```rust
     if depth > 0 {
         if let Some(normalized) = normalized.as_deref() {
             if self.delta_names.contains(&normalized.to_ascii_lowercase()) {
                 return Err(delta_error(name, "nested WOLFDLT1 base is forbidden"));
             }
         }
     }
     ...
     self.delta_names.insert(normalized.to_ascii_lowercase());
     ```
3. **`AUD-08` (`crates/wolf-game/src/assets.rs:1058-1071`)**：
   - 在 `blit_rect()` 中补齐行内越界与加法溢出检查：
     ```rust
     if x_offset
         .checked_add(row_bytes)
         .is_none_or(|end| end > dst_stride)
     {
         return false;
     }
     let Some(end_row) = rows.checked_add(y_offset) else {
         return false;
     };
     let Some(dst_len) = dst_stride.checked_mul(end_row) else {
         return false;
     };
     ```
4. **`AUD-09` (`crates/wolf-audio/src/mixer.rs` & `crates/wolf-audio/src/engine.rs:253-255`)**：
   - 在 `Mixer` 新增：
     ```rust
     pub fn set_bgs_voice_volume(&mut self, volume: f32) {
         if let Some(voice) = self.bgs.as_mut() {
             voice.volume = volume.clamp(0.0, 1.0);
         }
     }
     ```
   - 在 `engine.rs:253` 早退分支补一行 `self.lock().set_bgs_voice_volume(volume);`（注意不改全局 `bgm_volume`，仅更新当前 BGS 音轨增益）。
5. **`AUD-10` (`tools/package/delta_media.py:323-334` & 打包脚本对齐)**：
   - 分组阶段删除第 `324` 行多余的 `opened.load()`（仅靠 `opened.width`、`opened.height`、`has_alpha(opened)` 即可分组，免去 671 张图二次像素解码）；
   - 如需缩短分钟级无损 WebP 编码时间，可用 `concurrent.futures.ProcessPoolExecutor` 按组并行生成 `delta_blobs`；
   - 若 `0.1.3` 三端统一走 `standard-delta`，参照 `tools/package-android.sh` 的 `--delta` / `--delta-src` 逻辑同步接入 `tools/package-godot.sh`、`tools/inject-ios-data.sh` 与 `tools/package_tui.py`，确保三端共用同一份 `media-src` 树。

---

## 三、落地后验证命令清单

1. **格式与静态门禁**：
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   ```
2. **新增缺陷定向回归**：
   ```bash
   cargo test -p wolf-save
   cargo test -p wolf-audio
   cargo test -p wolf-game --test media_delta
   cargo test -p wolf-gdext
   ```
3. **前端与打包链路验证**：
   ```bash
   bash tools/smoke-godot.sh
   python tools/package_tui.py --list
   ```

---

## 四、全仓安全与架构健康度复核（确认无隐患区域）

本次冷启动通扫同步确认以下高敏感子系统在 `d82037a` 中**表现健康、无新回归**：
- **`wolf-format` 二进制解析**：`commonevent.rs`、`command.rs`、`dxarchive`、`media_pack.rs` 均已对数组长度做剩余字节或上限校验（`count.min(1024)`、`MAX_INDEX_BYTES`、`decompress_with_limit`）。
- **`wolf-vm` 执行与算术**：除零与 `i32::MIN / -1` 均使用 `wrapping_div` 安全处理；协程数量受 `MAX_INSTANCES = 4_096` 硬保护。
- **`wolf-audio/src/mixer.rs`**：`FadeIn`/`FadeOut` 对 `frames_total == 0` 均有除零保护，采样输出均 `clamp(-1.0, 1.0)`。
- **`wolf-gdext` / `wolf-launcher` 的 `unsafe` 块**：全部集中在 Windows Win32 图标/时钟与 iOS Objective-C FFI 桥接，边界清晰、空指针与生命周期处理规范。
- **外部发版提醒**：`0.1.2` Android release keystore（SHA-256 `ea94042a...`）已丢失；`0.1.3` 本地候选已改用新签名。候选尚未经用户验收，禁止创建 tag/Release 或上传资产。
