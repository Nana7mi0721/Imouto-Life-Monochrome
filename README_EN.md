<div align="center">

# Imouto! Life ~Monochrome~ — Data-Driven Game Runtime Reimplementation

[English](README_EN.md) | [简体中文](README.md)

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-orange.svg" alt="Language"></a>
  <a href="https://godotengine.org/"><img src="https://img.shields.io/badge/Frontend-Godot%204.7.2-blue.svg" alt="Frontend"></a>
  <a href="#"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Android%20%7C%20iOS-brightgreen.svg" alt="Platform"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Release-v0.1.5-blueviolet.svg" alt="Version"></a>
</p>

A high-performance, modern cross-platform reimplementation of *Imouto! Life ~Monochrome~* (inusuku 2019, WOLF RPG Editor).

Powered by a **Rust bytecode VM core** combined with a **Godot 4 GDExtension hybrid frontend**, reproducing the original engine's logic and audiovisual behaviour with high fidelity (**99.779%** pixel match measured on the title screen) while providing modern enhancements such as arbitrary viewport scaling, Windows/Android/iOS support, mod patching, and runtime TSV localization.

> **Status (2026-12-24)**: the latest release is **v0.1.5** (performance and stability:
> atlas and memory optimizations, smaller three-platform builds, save/load and touch
> fixes, and end-to-end hardening).

</div>

---

## 📑 Table of Contents

- [✨ Key Features](#-key-features)
- [🎮 Player Quick Start & Download](#-player-quick-start--download)
- [🛠️ Building from Source](#️-building-from-source)
- [🏛️ Architecture](#️-architecture)
- [📦 Packaging & Distribution](#-packaging--distribution)
- [📚 Documentation Index](#-documentation-index)
- [🤝 Contributing](#-contributing)
- [📄 Disclaimer & License](#-disclaimer--license)

---

## ✨ Key Features

- **🖥️ Native Cross-Platform Support**
  - **Windows**: Clean standalone launcher, portable ZIP, and full NSIS installer integration.
  - **Android**: ARM64 native dynamic library support with touch-optimized gesture and interaction boundaries.
  - **iOS**: Custom Godot export template built in macOS CI, with full unsigned
    IPAs (`Data/` + CJK font injected) published on Releases (engine-only IPAs
    remain internal build intermediates).
- **🎨 High-Fidelity Rendering Beyond Original Limits**
  - Break free from the fixed 1024x576 resolution with smooth arbitrary scaling and tear-free fullscreen rendering.
  - Pixel-exact reproduction of rendering layers, alpha blending math, and typography (**99.779%** pixel match on the title screen).
- **💾 Seamless Original Save Interoperability**
  - Fully compatible with original `.sav` binary files and `vardb` dictionary with lossless round-trips.
- **🌐 Localization & Modding Extensions**
  - Built-in TSV-based streaming localization pipeline supporting dynamic language switching.
  - Record-level binary database patches and hot audio asset overrides without repacking archives.
- **🔍 Runtime Inspector & Developer Overlays**
  - **Godot frontend**: `F2` opens the quick settings panel, `L` opens the backlog,
    `H` hides the UI, `F4` cycles the display scale.
  - **Rust CLI simulator** (`wolf-cli play`): `F2` statistics and event progression
    monitor, `F3` real-time Picture layer and VM state inspector, `F4` message history
    backlog review, `F9` scale, `F11` fullscreen.

---

## 🎮 Player Quick Start & Download

### 1. Download Release Packages

> **📖 Player Guide (Simplified Chinese)**: For three-platform installation, keyboard/mouse and touch controls, gamepad bindings (**gamepad support is currently experimental**), `.sav` / ZIP save import & export, background-resume protection, and troubleshooting, see **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**.

Head to the [Releases page](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases)
and choose the package for your platform. The current latest release is
`v0.1.5`. All three platforms use custom Godot 4.7.2 export templates and the
same `standard-lossless` (`WOLFDLT1` v2) media pack.

> **Android signing note**: `0.1.3`, `0.1.4`, and `0.1.5` share the same release
> certificate (so `0.1.3` / `0.1.4` upgrades directly to `0.1.5`), which is incompatible
> with `0.1.2` and earlier. When upgrading from `0.1.2` or older, back up your
> saves, uninstall the old build, and then install the new package; installing
> over an older signature will fail, and uninstalling removes saves stored in
> the app-private directory.

- **Windows**:
  - `ImoutoLife-0.1.5-windows-amd64-setup.exe` (NSIS installer) and
    `ImoutoLife-0.1.5-windows-amd64.zip` (portable archive).
- **Android**:
  - `ImoutoLife-0.1.5-android-arm64.apk` (release-signed arm64 APK).
- **iOS**:
  - `ImoutoLife-0.1.5-ios-arm64-unsigned.ipa` (0.1.5 / build 105, full unsigned
    IPA with game Data and CJK font injected); re-sign with your own Apple ID
    via Sideloadly before installing (see
    [docs/release/IOS_PRIVATE_BUILD.md](docs/release/IOS_PRIVATE_BUILD.md)).
  - Release checksums are provided in `SHA256SUMS.txt`; engine-only IPAs are
    never published as release assets.

### 2. Game Data

Official Windows, Android and iOS releases already include the required release
`Data/`, media pack and clean `System.sav`, so they are ready to play after
installation. Only source-built CLI debug packages require legally acquired
unpacked game data in `work/Data` or beside the executable.

---

## 🛠️ Building from Source

### Prerequisites

- **OS**: Windows 10/11 or Linux
- **Rust Toolchain**: Stable (see [rust-toolchain.toml](rust-toolchain.toml))
- **Godot Engine**: [Godot 4.7.2-stable](https://godotengine.org/)
- **Game Data**: Place extracted data in `work/Data` (git-ignored)

### 1. Environment Setup

Using Git-Bash is recommended:

```bash
# Automatically resolves project root and sets toolchain paths
source tools/env.sh
```

For PowerShell:

```powershell
. tools\env.ps1
```

### 2. Compilation & Tests

```bash
# Build workspace
cargo build -q --workspace

# Run offline unit tests (data-dependent tests are skipped safely)
cargo test -q --workspace

# Regression testing with local game data (absolute path required; run per crate)
WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>

# Baseline verification
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
```

> **Why step 3 runs per crate**: `cargo test` uses each crate root as its working
> directory, so a relative data path resolves inside the crate and the data-dependent
> cases are **silently skipped** (a false all-green). On real data, a few crates (such
> as `-p wolf-game`) still trip known sibling-game expectation/semantics diffs
> (documented in [AGENTS.md](AGENTS.md) §2), which are not defects.

### 3. Running with Godot Frontend

```bash
# 1. Build GDExtension library (outputs godot/bin/wolf_gdext.dll)
bash tools/build-godot.sh

# 2. Run automated headless smoke test
bash tools/smoke-godot.sh

# 3. Run parity alignment tests (600-1800 frames)
bash tools/parity-godot.sh

# 4. Launch Godot frontend
"$GODOT_BIN" --path godot
```

---

## 🏛️ Architecture

The workspace follows a layered modular Cargo architecture with Godot driving rendering and viewport presentation:

```mermaid
graph TD
    Data[("Original Data\nwork/Data")] --> Format["wolf-format\n(Formats / Decryption)"]
    Format --> Save["wolf-save\n(.sav Serialization)"]
    Format --> VM["wolf-vm\n(Bytecode Interpreter)"]
    Save <--> VM
    VM --> Game["wolf-game\n(Game Logic / HUD / Schedules)"]
    Game --> Audio["wolf-audio\n(Mixer / SE)"]
    Game --> Render["wolf-render\n(Offscreen / Font)"]
    Game --> GDExt["wolf-gdext\n(GDExtension Bridge)"]
    Game --> CLI["wolf-cli\n(CLI / Verify / Playback)"]
    GDExt --> Godot["godot/\n(Godot 4 Hybrid Frontend)"]
```

### Workspace Crates

| Crate | Directory | Responsibility |
|---|---|---|
| `wolf-format` | `crates/wolf-format` | WOLF specifications: Game.dat, CommonEvent, Database, mps, DXArchive VER6 |
| `wolf-save` | `crates/wolf-save` | `.sav` persistence, validation, and vardb state mapping |
| `wolf-vm` | `crates/wolf-vm` | Bytecode execution loop, variable address resolution, scheduling |
| `wolf-render` | `crates/wolf-render` | Offscreen software rendering, typography, quad caching |
| `wolf-audio` | `crates/wolf-audio` | BGM / BGS / SE mixing, SoundCmd lifecycle management |
| `wolf-game` | `crates/wolf-game` | Game layer: schedules, HUD, gallery, settings, event interaction |
| `wolf-cli` | `crates/wolf-cli` | Standalone CLI tools: `verify`, `precompile`, `play`, capture |
| `wolf-launcher` | `crates/wolf-launcher` | Console-free Windows runner wrapper |
| `wolf-gdext` | `crates/wolf-gdext` | Rust GDExtension bindings for Godot 4 (exports `WolfGame`) |
| `godot/` | `godot/` | Godot 4.7.2 project handling viewports, touch, and audio playback |

---

## 📦 Packaging & Distribution

See [docs/release/PACKAGING.md](docs/release/PACKAGING.md) for full delivery pipelines:

- **Windows Distribution**:
  ```bash
  bash tools/package-godot.sh
  ```
  Generates portable ZIP and NSIS installer under `work/out/dist/`.
- **Android APK**:
  ```bash
  bash tools/package-android.sh
  ```
  Handles ARM64 cross-compilation, resource staging, zipalign, and release signing.
- **iOS unsigned IPA**:
  ```bash
  bash tools/package-ios.sh --unsigned                      # macOS: exports the engine-only IPA
  bash tools/inject-ios-data.sh <engine-only.ipa> <Data>    # Windows-friendly: injects Data
  ```
  On Windows the engine-only IPA can be built by GitHub Actions and injected locally
  (see the `ios` profile of `tools/package_tui.py`). Releases only ship the **full IPA**
  with Data injected; engine-only IPAs are build intermediates and must never be
  uploaded to a Release or any user-facing asset.
- **Three-platform packaging TUI**:
  ```bash
  python tools/package_tui.py --list        # lists every profile
  python tools/package_tui.py --profile all # cli / playable / godot / android / ios
  ```
  Two macros are also available: `release` (godot+android+ios) and `windows-all`
  (playable+godot); running without arguments opens the interactive menu. The TUI
  auto-detects templates, toolchains and signing setup.

---

## 📚 Documentation Index

- **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**: Unified player guide in Simplified Chinese (installation, keyboard/mouse, touch, experimental gamepad controls, save transfer, troubleshooting).
- **[docs/README.md](docs/README.md)**: Master documentation index.
- **[CONTRIBUTING.md](CONTRIBUTING.md)**: Developer contribution guidelines.
- **[AGENTS.md](AGENTS.md)**: Automation and multi-agent development guidelines.
- **[CHANGELOG.md](CHANGELOG.md)**: Release history and version updates.
- **[tools/README.md](tools/README.md)**: Tooling and script reference manual.
- **docs/plans/, docs/reviews/, docs/research/**: planning, review and research
  material (**local workspace** — shielded by `.gitignore` and not distributed with
  the repository; distilled conclusions live in [docs/milestones/](docs/milestones)
  and [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)).
- **[docs/engine/ENGINE_BEHAVIOR.md](docs/engine/ENGINE_BEHAVIOR.md)**: WOLF engine behavioral specification.

---

## 🤝 Contributing

Issues and Pull Requests are welcome! Before getting started:
1. Review [CONTRIBUTING.md](CONTRIBUTING.md) for conventions and workflow details.
2. Run the full verification gate before pushing (fmt / clippy / tests /
   `wolf-cli verify` / `release_audit` / Godot smoke) — see
   [CONTRIBUTING.md §4](CONTRIBUTING.md).
3. Observe asset isolation policies: never commit proprietary commercial assets.

---

## 📄 Disclaimer & License

All copyrights, trademarks, and intellectual property of the original game belong to their original author/team (*inusuku*). See [DISCLAIMER.md](DISCLAIMER.md).
