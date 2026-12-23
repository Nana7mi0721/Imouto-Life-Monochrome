# 贡献指南（Contributing Guide）

感谢对本项目（2D 游戏数据级 Rust 重构运行时与 Godot 交互前端）的关注与支持！为了保持仓库的代码质量、结构规范与协作效率，请遵循以下流程与约定。

---

## 1. 架构总览

本仓库采用 Cargo Workspace 多模块结构，前端依托 Godot 4 引擎：

- `crates/wolf-format`：WOLF RPG 格式解析（Game.dat, 数据库, 字节码, DXArchive）
- `crates/wolf-save`：`.sav` 存档双向序列化与变量映射
- `crates/wolf-vm`：字节码虚拟机调度器与执行引擎
- `crates/wolf-render`：离屏渲染与文字排版
- `crates/wolf-audio`：音频混音与音效调度
- `crates/wolf-game`：游戏业务层（地图逻辑、UI 状态机、交互判定、设置与相册）
- `crates/wolf-cli`：命令行工具（验证 `verify`、预编译 `precompile`、回放、运行）
- `crates/wolf-launcher`：Windows 无控制台启动引导器
- `crates/wolf-gdext`：Godot 4 GDExtension 动态链接库绑定层
- `godot/`：Godot 4.7.2 前端工程（场景渲染、视口管理与触控/输入事件捕获）

---

## 2. 环境准备

1. **Rust 语言工具链**：Rust Stable（以 `rust-toolchain.toml` 为准）。
2. **构建环境**：
   - Windows 环境推荐在 Git-Bash 中执行构建与测试脚本。
   - 每次会话开始时载入环境配置：
     ```bash
     source tools/env.sh
     ```
3. **Godot 引擎**：Godot 4.7.2（需配置 `GODOT_BIN` 环境变量）。

---

## 3. 开发与测试流程

### 3.1 本地编译
```bash
cargo build -q --workspace
```

### 3.2 运行测试
- **基础工作区测试**（跳过需原始游戏数据的用例）：
  ```bash
  cargo test -q --workspace
  ```
- **完整数据验证测试**（需设置原始数据绝对路径）：
  ```bash
  WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>
  ```
  > `cargo test` 以各 crate 根为工作目录，相对数据路径会被解析到 crate 目录，
  > 需数据用例**静默跳过**，形成"假全绿"。真实数据下仍有已知的姊妹作期望值/事件语义
  > 差异用例（如 `-p wolf-game`，见 [AGENTS.md](AGENTS.md) §2），不是缺陷。
- **数据一致性校验**：
  ```bash
  WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
  ```

### 3.3 Godot 前端验证
```bash
bash tools/build-godot.sh     # 产出 godot/bin/wolf_gdext.dll
bash tools/smoke-godot.sh     # 执行 27 套无头自动化冒烟验证
bash tools/parity-godot.sh    # 长程像素与 VM 状态对齐验证
```

---

## 4. 提交前验证闸门

一轮改动收尾时，至少跑完下列闸门（全部为离线命令，不需要真实游戏数据即可通过）：

```bash
cargo fmt --all -- --check
cargo clippy -q --workspace --all-targets -- -D warnings
cargo test -q --workspace
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify   # 基线 PASS 64 / 1 SKIP
python tools/release_audit.py --repo-scan                            # leaks=0
python -m unittest discover -s tools -p "test_*.py"                   # 49/49
python -m unittest discover -s tools/package -p "test_*.py"           # 71/71
bash tools/smoke-godot.sh                                            # 27 套 headless 冒烟
```

需要真实数据时，按 crate 逐个跑：`WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>`。

## 5. 发布闸门（硬性）

- 未经用户当轮明示授权"已验收、可以发布"，**禁止**创建或推送 `v*` tag、创建或编辑
  GitHub Release、上传任何发布资产。自主 commit/push 只代表代码交接，不等于发版。
- iOS 只发布**已注入 Data 的 full IPA**；engine-only IPA 属构建中间产物，
  **禁止**上传 GitHub Release 或任何面向用户的资产（Actions 内部 artifact 仅用于构建注入）。
- 发布包必须先在本地完成构建并由用户验收；误发布时立即撤下并如实报告影响。

---

## 6. 协作约定与代码准则

1. **写作用域隔离**：在并行开发或多模块重构时，各任务涉及的文件范围需明确界定，避免修改冲突。
2. **数据与敏感文件保护**：
   - 绝对不要提交原始受限游戏解包资产（`work/Data/` 已通过 `.gitignore` 排除）。
   - 构建生成物、临时分析探针与私有截图切勿提交至版本库。
3. **提交规范**：
   - 提交信息应简明准确，描述修改动机、涉及模块与验证方式。
   - 保持中性、客观的工程化技术描述。
4. **深入阅读**：
   - 详细工程协作规则见 [AGENTS.md](AGENTS.md)。
   - 历史进度与里程碑日志见 [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)。
   - 全量文档导航见 [docs/README.md](docs/README.md)。
