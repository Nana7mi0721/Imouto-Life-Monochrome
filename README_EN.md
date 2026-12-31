<div align="center">

# Imouto! Life ~Monochrome~ — Data-Driven Game Runtime Reimplementation

[English](README_EN.md) | [简体中文](README.md)

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-orange.svg" alt="Language"></a>
  <a href="https://wgpu.rs/"><img src="https://img.shields.io/badge/Frontend-Pure%20Rust%20wolf--shell%20(wgpu)-blue.svg" alt="Frontend"></a>
  <a href="#"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-brightgreen.svg" alt="Platform"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Release-v0.1.5-blueviolet.svg" alt="Version"></a>
</p>

A high-performance, modern cross-platform reimplementation of *Imouto! Life ~Monochrome~* (inusuku 2019, WOLF RPG Editor).

Powered by a **pure Rust bytecode VM core** and a **pure Rust `wolf-shell` (`wgpu` + `winit`) host shell**, reproducing the original engine's logic and audiovisual behavior with high fidelity (**99.779%** pixel match measured on the title screen) while supporting arbitrary viewport scaling, Windows / macOS / Linux (Steam Deck) / Android / iOS, mod patching, and runtime TSV localization.

> **Status (2026-12-27)**: the latest published GitHub Release tag is **v0.1.5**.
> On `master`, the repository has completed the switch to the **pure Rust `wolf-shell`
> (9-crate workspace)** runtime; the legacy Godot 4.7.2 / `wolf-gdext` frontend and
> scripts have been archived to the gitignored local backup
> `work/backup/godot-legacy-c98fc04/` (100% SHA-256 verified).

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

- **🖥️ Pure Rust Cross-Platform Support**
  - **Windows (x64)**: native `wgpu` host + console-free `wolf-launcher` (`PerMonitorV2` DPI manifest), `rfd` native file dialogs, `gilrs` gamepad polling, portable ZIP and optional NSIS installer.
  - **macOS (Apple Silicon)**: native arm64 `.app` / DMG packaging entry points, `wgpu` (Metal backend) window, `rfd` dialogs, and `gilrs` gamepad support; system acceptance remains pending.
  - **Linux / Steam Deck (x86_64)**: native `wgpu` window, GTK-free `rfd` (`xdg-portal` only, avoiding SteamOS/AppImage conflicts), and `gilrs` gamepad support.
  - **Android (arm64-v8a)**: thin Gradle host `android-shell/` (`GameActivity`, `shortEdges` cutout theme) linking `wolf-shell`; release-only signed APKs (`:app:assembleRelease`).
  - **iOS (arm64)**: thin XcodeGen + ObjC Metal host `ios-shell/` linking the `wolf-shell` staticlib, with Files app & Finder backup enabled (`UIFileSharingEnabled` / `LSSupportsOpeningDocumentsInPlace`).
- **🎨 High-Fidelity Rendering & Strict `unsafe` Boundaries**
  - Break free from the fixed 1024x576 resolution with smooth arbitrary scaling and borderless fullscreen.
  - Pixel-accurate reproduction of rendering layers, alpha blending math, and typography (**99.779%** pixel match on the title screen).
  - `#![forbid(unsafe_code)]` enforced in `wolf-render`, `wolf-save`, and `wolf-audio` (lock-free safe SPSC ring buffer); `#![deny(unsafe_code)]` enforced in `wolf-shell` (zero `unsafe` in `platform_dialog.rs` and `gamepad.rs`).
- **🎮 Unified Controls & UX**
  - **3-platform hold-to-skip**: hold for 0.38 s to fast-forward dialogue and transitions (touch hold on mobile, left-mouse hold on desktop).
  - **Mobile smart back gestures**: context-aware single-finger double-tap back (disabled during dialogue, transitions, choices, root title menu, overlays, and hold-skip) plus two-finger tap cancel.
  - **Desktop gamepad support**: Windows / macOS / Linux (Steam Deck) polling via `gilrs` with a 1024x576 virtual right-stick reticle (`rfd` and `gilrs` are strictly desktop-only dependencies with zero mobile leakage).
- **💾 Seamless Original Save Interoperability**
  - Fully compatible with original `.sav` binary files and `vardb` dictionary with lossless round-trips, atomic writes, `.prev` backups, and ZIP/single-file import & export.
- **🌐 Localization & Modding Extensions**
  - Built-in TSV-based streaming localization pipeline supporting dynamic language switching (via `wolf-cli --translation` / `--mod`).
  - Record-level binary database patches and hot audio asset overrides without repacking archives.
- **🔍 Runtime Overlays & Developer Tools**
  - **`wolf-shell` frontend**: `F2` quick settings (including image scaling), `L` backlog, `H` hide UI, `F4` cycle window sizes (100% → larger integer multiples that fit → borderless fullscreen → 100%), `F5` FPS tier, `F8` titlebar stats, `F11` / `Alt+Enter` toggle fullscreen and restore the previous window.
  - **`wolf-cli play` debugger**: `F2` statistics monitor, `F3` picture/VM inspector, `F4` message history, `F9` scale, `F11` fullscreen.

---

## 🎮 Player Quick Start & Download

### 1. Download Release Packages

> **📖 Player Guide (Simplified Chinese)**: For installation, keyboard/mouse and touch controls, hold-to-skip, context-aware double-tap back, gamepad reticle, `.sav` / ZIP save transfer, iOS Files app backup, and troubleshooting, see **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**.

Visit the [Releases page](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases) to download published builds. The latest published tag is `v0.1.5`; packages produced from the pure Rust `wolf-shell` pipeline on `master` use the `ImoutoLife-<version>-shell-*` naming scheme:

- **Windows (x64)**: `ImoutoLife-<version>-shell-windows-amd64.zip` (portable archive) and optional `ImoutoLife-<version>-shell-windows-amd64-setup.exe` (NSIS installer).
- **Android (arm64-v8a)**: `ImoutoLife-<version>-shell-android-arm64.apk` (release-signed arm64 APK, API 26 / Android 8.0+; debug release builds are rejected).
- **iOS (arm64)**: `ImoutoLife-<version>-shell-ios-arm64-full.ipa` (full IPA with game Data and CJK font injected); re-sign with your own Apple ID via Sideloadly / AltStore before installing (see [docs/release/IOS_PRIVATE_BUILD.md](docs/release/IOS_PRIVATE_BUILD.md)).
  - Release checksums are provided in `SHA256SUMS.txt`; engine-only IPAs are never published as release assets.

The main branch also provides packaging entry points for macOS Apple Silicon DMG and Linux x86_64 AppImage / `tar.gz`. Candidate builds and platform acceptance remain paused. SteamOS uses the Linux payload; Steam Deck game mode, the minimum tested OS, and glibc remain unverified. These formats do not imply that downloads are already available on the Releases page. See the [player guide](PLAYER_GUIDE.md) for installation, removal, and save preservation.

> **Android signing note**: `0.1.3`, `0.1.4`, and `0.1.5` share the same release certificate and upgrade in place; when upgrading from `0.1.2` or older, back up saves and uninstall the old build first.

### 2. Game Data

Official releases already include the required `Data/`, `media.pak` (`WOLFDLT1` v2 lossless media pack), and clean `System.sav`. Only source-built `wolf-shell` / `wolf-cli` runs require legally acquired unpacked game data in `work/Data` (gitignored).

---

## 🛠️ Building from Source

### Prerequisites

- **OS**: Windows 10/11, macOS, or Linux (on Linux, only `libasound2-dev libudev-dev pkg-config` are needed — no `libgtk-3-dev`)
- **Rust Toolchain**: Stable (see [rust-toolchain.toml](rust-toolchain.toml), `rust-version = "1.87"`)
- **Game Data**: Place extracted data in `work/Data` (gitignored)
- **Optional mobile toolchains**: Android NDK / JDK / Gradle for `android-shell/`; macOS + Xcode + XcodeGen for `ios-shell/`

### 1. Environment Setup

Using Git-Bash (Windows) or a standard shell is recommended:

```bash
# Automatically resolves project root and sets toolchain paths
source tools/env.sh
```

For PowerShell:

```powershell
. tools\env.ps1
```

### 2. Compilation, Tests & Checks

```bash
# Build all 9 workspace crates
cargo build -q --workspace

# Run offline unit tests (data-dependent tests skip cleanly)
cargo test -q --workspace

# Check wolf-shell across all targets
cargo check -p wolf-shell --all-targets

# Cross-check iOS staticlib target (when installed)
cargo check --target aarch64-apple-ios -p wolf-shell --lib

# Regression testing with local game data (absolute path required; run per crate)
WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>

# Baseline verification
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
```

> **Why step 5 runs per crate**: `cargo test` uses each crate root as its working directory, so a relative data path resolves inside the crate and data-dependent cases are **silently skipped** (a false all-green). On real data, a few crates (such as `-p wolf-game`) still trip known sibling-game expectation/semantics diffs (documented in [AGENTS.md](AGENTS.md) §2), which are not defects.

### 3. Running `wolf-shell`

```bash
cargo run -p wolf-shell -- --data-root="$PWD/work/Data"
```

---

## 🏛️ Architecture

The workspace is a layered **9-crate pure Rust architecture** where every platform shares `wolf-shell` and its compile-time monomorphized `platform/` abstraction layer:

```mermaid
graph TD
    Data[("Original Data\nwork/Data")] --> Format["wolf-format\n(Formats / Decryption)"]
    Format --> Save["wolf-save\n(.sav Serialization)"]
    Format --> VM["wolf-vm\n(Bytecode Interpreter)"]
    Save <--> VM
    VM --> Game["wolf-game\n(Game Logic / HUD / Schedules)"]
    Game --> Audio["wolf-audio\n(Lock-Free Safe Mixer / SE)"]
    Game --> Render["wolf-render\n(Offscreen / wgpu / Font)"]
    Game --> CLI["wolf-cli\n(CLI / Verify / Playback)"]
    Game --> Shell["wolf-shell\n(winit/wgpu Shell + platform/)"]
    Launcher["wolf-launcher\n(Windows Launcher)"] --> Shell
    Shell --> AndroidHost["android-shell/\n(Gradle GameActivity)"]
    Shell --> IosHost["ios-shell/\n(XcodeGen ObjC Metal)"]
```

### Workspace Crates (9)

| Crate | Directory | Responsibility |
|---|---|---|
| `wolf-format` | `crates/wolf-format` | WOLF specifications: Game.dat, CommonEvent, Database, mps, DXArchive VER6 |
| `wolf-save` | `crates/wolf-save` | `.sav` persistence, validation, and vardb mapping (`#![forbid(unsafe_code)]`) |
| `wolf-vm` | `crates/wolf-vm` | Bytecode execution loop, variable address resolution, scheduling |
| `wolf-render` | `crates/wolf-render` | Offscreen rendering, typography, quad caching, wgpu presentation (`#![forbid(unsafe_code)]`) |
| `wolf-audio` | `crates/wolf-audio` | BGM / BGS / SE mixing, lock-free safe SPSC ring buffer, zero-alloc voice retirement (`#![forbid(unsafe_code)]`) |
| `wolf-game` | `crates/wolf-game` | Game layer: schedules, HUD, gallery, settings, event interaction |
| `wolf-cli` | `crates/wolf-cli` | Standalone CLI tools: `verify`, `precompile`, `play`, strict arg checks, `--allow-bad-checksum` |
| `wolf-launcher` | `crates/wolf-launcher` | Console-free Windows launcher (symlink/reparse guard, arg whitelist, `PerMonitorV2` DPI manifest) |
| `wolf-shell` | `crates/wolf-shell` | Pure Rust cross-platform shell (`#![deny(unsafe_code)]`): `platform/` (`desktop`/`windows`/`macos`/`linux`/`mobile`/`android`/`ios`), desktop-only `rfd`/`gilrs`, input/touch/overlays/flight recorder |

Thin native host directories (not Cargo crates):
- `android-shell/`: Gradle host (`GameActivity`, `shortEdges` cutout theme, release-only signed APK).
- `ios-shell/`: XcodeGen + ObjC thin Metal host linking the `wolf-shell` staticlib (contract in [docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md); never commit `.xcodeproj`).

---

## 📦 Packaging & Distribution

See [docs/release/PACKAGING.md](docs/release/PACKAGING.md) and [docs/release/PACKAGE_TUI.md](docs/release/PACKAGE_TUI.md) for full pipelines:

- **Windows Pure Rust Distribution**:
  ```bash
  bash tools/package-shell.sh
  ```
  Generates portable ZIP (and optional NSIS installer) plus `SHA256SUMS.txt` under `work/out/dist/`.
- **Android Release-Only APK**:
  ```bash
  bash tools/package-shell-android.sh
  ```
  Handles ARM64 cross-compilation, resource staging, `:app:assembleRelease`, and formal release signing (`--debug` is rejected).
- **iOS Unsigned IPA**:
  ```bash
  bash tools/package-shell-ios.sh                                    # macOS: build engine-only IPA
  python tools/package/ios_inject_data.py <engine-only.ipa> <Data>   # cross-platform: inject Data -> full IPA
  ```
  On Windows, the engine-only IPA can be built via GitHub Actions ([.github/workflows/ios-shell-unsigned.yml](.github/workflows/ios-shell-unsigned.yml)) and injected locally. Releases only ship the **full IPA** with Data injected; engine-only IPAs are build intermediates and must never be uploaded to a Release or any user-facing asset.
- **Three-Platform Packaging TUI**:
  ```bash
  python tools/package_tui.py --list                       # list every profile
  python tools/package_tui.py --profile release --dry-run  # dry-run release macro (windows+android+ios)
  python tools/package_tui.py --profile all                # cli / windows / android / ios
  ```
  Individual profiles: `windows`, `android`, `ios`, `ios-inject`, `media-stage`, `cli`. Running with no arguments opens the interactive menu.

---

## 📚 Documentation Index

- **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**: Unified player guide in Simplified Chinese (installation, keyboard/mouse, touch, hold-to-skip, context-aware double-tap back, gamepad reticle, save transfer, iOS Files app backup, troubleshooting).
- **[docs/README.md](docs/README.md)**: Master documentation index.
- **[docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md)**: iOS pure Rust Metal thin host contract.
- **[CONTRIBUTING.md](CONTRIBUTING.md)**: Developer contribution guidelines.
- **[AGENTS.md](AGENTS.md)**: Automation and multi-agent development guidelines.
- **[CHANGELOG.md](CHANGELOG.md)**: Release history and version updates.
- **[tools/README.md](tools/README.md)**: Tooling and script reference manual.
- **docs/plans/, docs/reviews/, docs/research/**: planning, review, and research material (**local workspace** — shielded by `.gitignore` and not distributed with the repository; distilled conclusions live in [docs/milestones/](docs/milestones) and [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)).
- **[docs/engine/ENGINE_BEHAVIOR.md](docs/engine/ENGINE_BEHAVIOR.md)**: WOLF engine behavioral specification.

---

## 🤝 Contributing

Issues and Pull Requests are welcome! Before getting started:
1. Review [CONTRIBUTING.md](CONTRIBUTING.md) for conventions and workflow details.
2. Run the full verification gate before pushing (fmt / clippy / tests / `wolf-shell` checks / `wolf-cli verify` / `package_tui --dry-run` / `release_audit`) — see [CONTRIBUTING.md §4](CONTRIBUTING.md).
3. Observe asset isolation policies: never commit proprietary commercial assets or signing secrets.

---

## 📄 Disclaimer & License

All copyrights, trademarks, and intellectual property of the original game belong to their original author/team (*inusuku*). See [DISCLAIMER.md](DISCLAIMER.md).
