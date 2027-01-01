# Platform Hosts (`platforms/`)

This directory consolidates the native host shells and packaging wrappers for the pure Rust `crates/wolf-shell` engine across all non-Windows targets.

| Platform | Location | Host Technology |
| :--- | :--- | :--- |
| **Windows** | `crates/wolf-launcher` + `crates/wolf-shell` | Pure Rust `winit` + `wgpu` (no separate wrapper directory here) |
| **Android** | [`platforms/android/`](android/README.md) | Gradle + Kotlin `GameActivity` (`arm64-v8a`, `sensorLandscape`) |
| **HarmonyOS NEXT** | [`platforms/harmony/`](harmony/README.md) | ArkTS Stage + `XComponent`/GLES + `OHAudio` + `OH_NativeVSync` (`arm64-v8a`, `auto_rotation_landscape`) |
| **iOS** | [`platforms/ios/`](ios/) | XcodeGen (`project.yml`) + Objective-C/ObjC++ Metal thin host (`arm64`, landscape-only) |
| **Linux / SteamOS** | [`platforms/linux/`](linux/) | AppImage `AppRun` + `ImoutoLife.desktop` (GTK-free `xdg-portal`) |
| **macOS** | [`platforms/macos/`](macos/) | `.app` bundle `Info.plist` template (Apple Silicon `arm64`, Metal) |

- Detailed packaging and release instructions: [`docs/release/PACKAGING.md`](../docs/release/PACKAGING.md)
- Interactive six-platform packaging console: [`docs/release/PACKAGE_TUI.md`](../docs/release/PACKAGE_TUI.md)
- Unified release output directory (gitignored): `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`
