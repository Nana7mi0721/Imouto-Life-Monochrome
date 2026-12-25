# Android Host Shell (`android-shell`)

Minimal Gradle + Kotlin `GameActivity` wrapper that hosts `crates/wolf-shell` (`libwolf_shell.so`) on Android `arm64-v8a`, following [`docs/frontend/rust_shell_rfc.md`](../docs/frontend/rust_shell_rfc.md) §4.6, §5, and M3.

## Prerequisites

- **Rust toolchain** with `aarch64-linux-android` target:
  ```bash
  rustup target add aarch64-linux-android
  cargo install cargo-ndk
  ```
- **Android SDK** (API 35/36 platform & build-tools) and **Android NDK** (r27+ recommended, matching `ANDROID_NDK_HOME`).
- **JDK 17 or JDK 21** (Gradle 8.11.1 Wrapper is checked into `android-shell/gradlew` / `gradlew.bat` with SHA-256 verification; avoid JDK 25+ for Gradle 8.x).

## Decision Gate: `minSdk = 26` (AAudio) vs `oboe` (API 24–25)

`cpal 0.18.2` uses Android's native **AAudio** backend (available starting at API 26 / Android 8.0) and does not bundle OpenSL ES / Oboe fallbacks.

- **Current baseline (`minSdk = 26`)**: Keeps the pure-Rust Android shell free of C++ NDK toolchains and `libc++_shared.so`. Devices running Android 7.x (API 24–25) continue to be served by the `v0.1.5` Godot APK.
- **Alternative (`oboe`)**: Lowering `minSdk` back to 24 requires opting into `oboe`, linking `libc++_shared.so`, and maintaining C++ NDK build plumbing. Revisit only if real-world device telemetry requires Android 7.x coverage on `v0.2.0`.

## `v0.1.5` Over-the-Air Upgrade & Storage Contract

To guarantee zero save loss when installing `v0.2.0+` over the `v0.1.5` Godot release APK:

| Contract Item | Required Value |
| --- | --- |
| `applicationId` | `com.inusuku.imoutolife` |
| `versionCode` | Strictly `> 105` (currently `106`) |
| Release signing keystore | Official `v0.1.5` release keystore (certificate SHA-256 prefix `568b54bb…`) |
| Orientation | `sensorLandscape` (aligned with Godot `orientation=4`) |
| Writable root | `Context.getFilesDir()` (identical to Godot `user://`) |
| Player saves | `<filesDir>/Save/` (`System.sav`, `SaveData*.sav`, never overwritten during staging) |
| Staged data | `<filesDir>/data/` (`BasicData/`, `MapData/`, `Lolita.ttf`, `.staging_stamp`) |
| Preferences / Flight log | `<filesDir>/frontend.cfg`, `<filesDir>/flight_recorder.log` |

Never commit release keystores or credentials into the repository. Supply release signing parameters via environment variables when invoking Gradle:

```bash
export IMOUTO_KEYSTORE_FILE=/path/to/release.jks
export IMOUTO_KEYSTORE_PASSWORD=...
export IMOUTO_KEY_ALIAS=...
export IMOUTO_KEY_PASSWORD=...
```

## Zero-Copy `media.pak` Streaming

`app/build.gradle.kts` sets:

```kotlin
androidResources {
    noCompress += listOf("pak")
}
```

This keeps `assets/media.pak` stored uncompressed inside the APK so Rust can open it via `AAssetManager::open_asset_fd` and wrap `(fd, start_offset, length)` in `wolf_shell::android_staging::OffsetReadPackSource`, avoiding double-copying ~70 MB of media to writable storage.

## Build Outline (M3 Integration)

1. Build `libwolf_shell.so` for `arm64-v8a`:
   ```bash
   cargo ndk -t arm64-v8a -o android-shell/app/src/main/jniLibs \
     build --release -p wolf-shell --lib
   ```
2. Stage game assets into `android-shell/app/src/main/assets/` (`media.pak`, `BasicData/`, `MapData/`, `Lolita.ttf`, retail `Save/System.sav`).
3. Assemble the APK from `android-shell/` (using the bundled Gradle 8.11.1 Wrapper):
   ```bash
   ./gradlew :app:assembleDebug --no-daemon
   # or, with release signing environment variables set:
   ./gradlew :app:assembleRelease --no-daemon
   ```
   Or invoke the end-to-end staging & packaging wrapper from the repository root:
   ```bash
   bash tools/package-shell-android.sh --debug
   ```
