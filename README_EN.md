<div align="center">

# Imouto! Life ~Monochrome~ — Data-Driven Game Runtime Reimplementation

[English](README_EN.md) | [简体中文](README.md)

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-orange.svg" alt="Language"></a>
  <a href="https://wgpu.rs/"><img src="https://img.shields.io/badge/Frontend-Pure%20Rust%20wolf--shell%20(wgpu)-blue.svg" alt="Frontend"></a>
  <a href="#"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS%20%7C%20HarmonyOS%20NEXT-brightgreen.svg" alt="Platform"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Release-v0.1.5-blueviolet.svg" alt="Version"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Workspace-0.2.0-informational.svg" alt="Workspace"></a>
</p>

A high-performance, modern cross-platform reimplementation of *Imouto! Life ~Monochrome~* (inusuku 2019, WOLF RPG Editor).

Powered by a **pure Rust bytecode VM core** and a **pure Rust `wolf-shell` (`wgpu` + `winit`) host shell**, reproducing the original engine's logic and audiovisual behavior with high fidelity (**99.779%** pixel match measured on the title screen) while supporting arbitrary viewport scaling, Windows / macOS / Linux (SteamOS / Steam Deck) / Android / iOS / HarmonyOS NEXT, and runtime TSV localization.

> **Status (2027-01-01)**: the latest published GitHub Release tag remains **v0.1.5**.
> On `master`, the workspace version is **0.2.0** (baseline `a65a12a`, not yet publicly released),
> with 6-platform adaptation, multiplatform security and stability hardening, **7/7** CI gates,
> and the Windows one-machine 6-platform packaging loop (`release-six` + modular `tools/package/tui/`).
> The legacy Godot 4.7.2 / `wolf-gdext` frontend and scripts have been archived to the gitignored
> local backup `work/backup/godot-legacy-c98fc04/` (100% SHA-256 verified).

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

- **🖥️ Pure Rust Cross-Platform Support (6 Platforms)**
  - **Windows (x64)**: native `wgpu` host + console-free `wolf-launcher` (`PerMonitorV2` DPI manifest), `rfd` native file dialogs, `gilrs` gamepad polling, portable ZIP and optional NSIS installer.
  - **macOS (Apple Silicon)**: native arm64 `.app` / DMG packaging entry points and `macos-ci` (Actions → offline `.app.zip`), `wgpu` (Metal backend) window, `rfd` dialogs, `Cmd+Ctrl+F` / `Cmd+H/M/W/Q` / `Cmd+,` shortcuts, and `gilrs` gamepad support.
  - **Linux / SteamOS / Steam Deck (x86_64)**: native `wgpu` window, GTK-free `rfd` (`xdg-portal` only, avoiding SteamOS/AppImage conflicts), `GAMESCOPE_REFRESH_RATE` parsing, `gilrs` gamepad support, and `linux-ci` (Actions → Docker AppImage / `tar.gz`).
  - **Android (arm64-v8a)**: thin Gradle host `platforms/android/` (`GameActivity`, `shortEdges` cutout theme) linking `wolf-shell`; release-only signed APKs (`:app:assembleRelease`).
  - **iOS (arm64)**: thin XcodeGen + ObjC Metal host `platforms/ios/` linking the `wolf-shell` staticlib, with Files app & Finder backup enabled (`UIFileSharingEnabled` / `LSSupportsOpeningDocumentsInPlace`).
  - **HarmonyOS NEXT (arm64)**: `platforms/harmony/` (ArkTS Stage model + `XComponent` / GLES + `OHAudio` + `OH_NativeVSync` + `DocumentViewPicker` + `librawfile.z.so` atomic first-launch staging), landscape lock `auto_rotation_landscape`, producing unsigned HAPs.
- **🎨 High-Fidelity Rendering & Strict `unsafe` Boundaries**
  - Break free from the fixed 1024x576 resolution with smooth arbitrary scaling and borderless fullscreen.
  - Pixel-accurate reproduction of rendering layers, alpha blending math, and typography (**99.779%** pixel match on the title screen).
  - `#![forbid(unsafe_code)]` enforced across all 6 core crates (`wolf-format`, `wolf-vm`, `wolf-save`, `wolf-game`, `wolf-render`, `wolf-audio`, including the lock-free safe SPSC audio ring buffer); `#![deny(unsafe_code)]` enforced in `wolf-shell` (zero `unsafe` in `platform_dialog.rs` and `gamepad.rs`).
- **🎮 Unified Controls & UX**
  - **Cross-platform hold-to-skip**: hold for 0.38 s to fast-forward dialogue and transitions (touch hold on mobile, left-mouse hold on desktop).
  - **Mobile smart back gestures**: context-aware single-finger double-tap back (disabled during dialogue, transitions, choices, root title menu, overlays, and hold-skip) plus two-finger tap cancel.
  - **Desktop gamepad support**: Windows / macOS / Linux (SteamOS / Steam Deck) polling via `gilrs` with a 1024x576 virtual right-stick reticle (`rfd` and `gilrs` are strictly desktop-only dependencies with zero leakage to Android / iOS / OHOS).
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

Visit the [Releases page](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases) to download published builds. The latest published GitHub Release tag remains `v0.1.5`; packages produced from the `master` pure Rust `wolf-shell` pipeline (Workspace `0.2.0`, not yet publicly released) use the `ImoutoLife-<version>-shell-*` naming scheme:

- **Windows (x64)**: `ImoutoLife-<version>-shell-windows-amd64.zip` (portable archive) and optional `ImoutoLife-<version>-shell-windows-amd64-setup.exe` (NSIS installer).
- **macOS (Apple Silicon)**: `ImoutoLife-<version>-shell-macos-arm64-unsigned.app.zip` (`macos-ci` offline candidate) or native DMG.
- **Linux / SteamOS (x86_64)**: `ImoutoLife-<version>-shell-linux-x86_64.AppImage` and `ImoutoLife-<version>-shell-linux-x86_64.tar.gz`.
- **Android (arm64-v8a)**: `ImoutoLife-<version>-shell-android-arm64.apk` (release-signed arm64 APK, API 26 / Android 8.0+; debug release builds are rejected).
- **iOS (arm64)**: `ImoutoLife-<version>-shell-ios-arm64-full.ipa` (full IPA with game Data and CJK font injected); re-sign with your own Apple ID via Sideloadly / AltStore before installing (see [docs/release/IOS_PRIVATE_BUILD.md](docs/release/IOS_PRIVATE_BUILD.md)).
- **HarmonyOS NEXT (arm64)**: `ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap` (unsigned full HAP with pruned `media.pak` and first-launch `rawfile` staging; sign with local/dev signing before installing).
  - Release checksums are provided in `SHA256SUMS.txt`; engine-only IPAs are never published as release assets.

All six `0.2.0` candidate formats have working build and audit loops on `master`, but have not yet been uploaded to GitHub Releases; public downloads remain those actually listed on the Releases page (currently `v0.1.5`). See the [player guide](PLAYER_GUIDE.md) for installation, removal, and save preservation.

> **Android signing note**: `0.1.3`, `0.1.4`, and `0.1.5` share the same release certificate and upgrade in place; when upgrading from `0.1.2` or older, back up saves and uninstall the old build first.

### 2. Game Data

Official releases already include the required `Data/`, `media.pak` (`WOLFDLT1` v2 lossless media pack), and clean `System.sav`. Only source-built `wolf-shell` / `wolf-cli` runs require legally acquired unpacked game data in `work/Data` (gitignored).

---

## 🛠️ Building from Source

### Prerequisites

- **OS**: Windows 10/11, macOS, or Linux (on Linux, only `libasound2-dev libudev-dev pkg-config` are needed — no `libgtk-3-dev`)
- **Rust Toolchain**: Stable (see [rust-toolchain.toml](rust-toolchain.toml), `rust-version = "1.87"`)
- **Game Data**: Place extracted data in `work/Data` (gitignored)
- **Optional mobile toolchains**: Android NDK / JDK / Gradle for `platforms/android/`; macOS + Xcode + XcodeGen for `platforms/ios/`; HarmonyOS NEXT Command Line Tools (`ohos` SDK / `hvigor`) + `aarch64-unknown-linux-ohos` target for `platforms/harmony/`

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
    Shell --> AndroidHost["platforms/android/\n(Gradle GameActivity)"]
    Shell --> IosHost["platforms/ios/\n(XcodeGen ObjC Metal)"]
    Shell --> HarmonyHost["platforms/harmony/\n(ArkTS Stage XComponent)"]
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
| `wolf-shell` | `crates/wolf-shell` | Pure Rust cross-platform shell (`#![deny(unsafe_code)]`): `platform/` (`desktop`/`windows`/`macos`/`linux`/`mobile`/`android`/`ios`/`harmony`), desktop-only `rfd`/`gilrs`, input/touch/overlays/flight recorder |

Thin native host & platform packaging directories (consolidated under [`platforms/`](platforms/README.md), not Cargo crates):
- `platforms/android/`: Gradle host (`GameActivity`, `shortEdges` cutout theme, release-only signed APK; see [platforms/android/README.md](platforms/android/README.md)).
- `platforms/ios/`: XcodeGen + ObjC thin Metal host linking the `wolf-shell` staticlib (contract in [docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md); never commit `.xcodeproj`).
- `platforms/harmony/`: HarmonyOS NEXT ArkTS Stage thin host (`XComponent` / GLES, `OHAudio`, `OH_NativeVSync`, `DocumentViewPicker`, `auto_rotation_landscape`; see [platforms/harmony/README.md](platforms/harmony/README.md)).
- `platforms/linux/` & `platforms/macos/`: Linux AppImage wrappers (`AppRun`, `ImoutoLife.desktop`) and macOS `.app` bundle template (`Info.plist`).

---

## 📦 Packaging & Distribution

See [docs/release/PACKAGING.md](docs/release/PACKAGING.md) and [docs/release/PACKAGE_TUI.md](docs/release/PACKAGE_TUI.md) for full pipelines:

- **Windows Pure Rust Distribution**:
  ```bash
  bash tools/package-shell.sh
  ```
  Generates portable ZIP (and optional NSIS installer) plus `SHA256SUMS.txt` under the unified gitignored output root `dist/<version>/windows/` (all six platforms output under `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`).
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
- **HarmonyOS NEXT Unsigned HAP**:
  ```bash
  bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist
  ```
  Stages `rawfile/wolf_data/` (with pruned `media.pak`), cross-compiles `libwolf_shell.so`, and invokes `hvigorw` to produce `ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap` plus `SHA256SUMS.txt`.
- **Six-Platform Packaging TUI (`tools/package/tui/`)**:
  ```bash
  python tools/package_tui.py --list                            # list every profile and macro
  python tools/package_tui.py --matrix                          # show 6-platform readiness & artifact matrix
  python tools/package_tui.py --profile release-six --dry-run   # dry-run Windows one-machine 6-platform build
  python tools/package_tui.py --profile release --dry-run       # dry-run 3-platform macro (windows+android+ios)
  python tools/package_tui.py --profile linux-ci                # Actions build + Docker AppImage/tar.gz
  python tools/package_tui.py --profile macos-ci                # Actions build + local offline .app.zip
  ```
  Individual profiles: `windows`, `android`, `ohos` (alias `harmony`), `ios`, `linux-ci`, `macos-ci`, `macos`, `linux`, `ios-inject`, `media-stage`, `cli`; macros: `release-six`, `release`, `release-four`, `release-all`, `all`, `verify`. Running with no arguments opens the interactive menu.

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
