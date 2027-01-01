# Android Host Shell (`platforms/android`)

Minimal Gradle + Kotlin `GameActivity` wrapper that hosts the pure Rust `crates/wolf-shell` (`libwolf_shell.so`) on Android `arm64-v8a`, following [`docs/frontend/rust_shell_rfc.md`](../../docs/frontend/rust_shell_rfc.md).

> **Legacy archive**: Prior Godot 4.7.2 / `wolf-gdext` Android packaging scripts (`package-android.sh`, `build-android.sh`) have been removed from git and archived locally at `work/backup/godot-legacy-c98fc04/`.

## Prerequisites

- **Rust toolchain** with `aarch64-linux-android` target:
  ```bash
  rustup target add aarch64-linux-android
  cargo install cargo-ndk
  ```
- **Android SDK** (API 35/36 platform & build-tools, including `apksigner` for release certificate verification) and **Android NDK** (r27+ recommended, matching `ANDROID_NDK_HOME`).
- **JDK 17 or JDK 21** (Gradle 8.11.1 Wrapper is checked into `platforms/android/gradlew` / `gradlew.bat` with SHA-256 verification; avoid JDK 25+ for Gradle 8.x).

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
| Release signing keystore | Official `v0.1.5` release keystore (certificate SHA-256 `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`) |
| Orientation | `sensorLandscape` (aligned with mobile landscape policy) |
| Display cutout (API 28+) | `android:windowLayoutInDisplayCutoutMode = shortEdges` (`app/src/main/res/values-v28/themes.xml`) for edge-to-edge landscape rendering |
| Writable root | `Context.getFilesDir()` (identical to legacy `user://`) |
| Player saves | `<filesDir>/Save/` (`System.sav`, `SaveData*.sav`, never overwritten during staging) |
| Staged data | `<filesDir>/data/` (`BasicData/`, `MapData/`, `Lolita.ttf`, `.staging_stamp`) |
| Preferences / Flight log | `<filesDir>/frontend.cfg`, `<filesDir>/flight_recorder.log` |

Desktop-only oversized Japanese fonts (`◆GenJyuuGothicX-P-Bold.ttf`, `07やさしさゴシックボールド.ttf`) are excluded during APK staging; `Lolita.ttf` is retained.

## Release-Only Formal Signing

`tools/package-shell-android.sh` is **release-only** (`:app:assembleRelease`). Passing `--debug` is rejected with a non-zero exit code.

Never commit release keystores or credentials into the repository. Provide formal signing parameters via environment variables and/or CLI options (plaintext `--ks-pass` CLI flags are removed):

```bash
export IMOUTO_KEYSTORE_FILE=/path/to/release.jks
export IMOUTO_KEY_ALIAS=imoutolife
export IMOUTO_KEYSTORE_PASSWORD=...
# Optional (defaults to IMOUTO_KEYSTORE_PASSWORD when omitted):
export IMOUTO_KEY_PASSWORD=...
# Optional certificate fingerprint override (defaults to v0.1.5 cert 568b54bb...d36f):
# export IMOUTO_EXPECTED_CERT_SHA256=...
```

Alternatively pass `--keystore <file>`, `--ks-user <alias>`, and `--ks-pass-file <file>` (reads the password from the first line). After assembling the APK, the script verifies the signing certificate SHA-256 fingerprint via `apksigner`, checks that `lib/arm64-v8a/libwolf_shell.so` is a valid ELF64 AArch64 binary, and runs `tools/release_audit.py --platform android-shell`.

## Zero-Copy `media.pak` Streaming

`app/build.gradle.kts` sets:

```kotlin
androidResources {
    noCompress += listOf("pak")
    ignoreAssetsPattern = "!.svn:!.git:!.ds_store:!*.scc:!CVS:!thumbs.db:!picasa.ini:!*~"
}
```

This keeps `assets/Data/media.pak` stored uncompressed inside the APK so Rust can open it via `AAssetManager::open_asset_fd` and wrap `(fd, start_offset, length)` in `wolf_shell::android_staging::OffsetReadPackSource`, avoiding double-copying ~70 MB of media to writable storage.

## Build & Package Commands

Preferred end-to-end release packaging from the repository root:

```bash
bash tools/package-shell-android.sh --release \
  --keystore /path/to/release.jks \
  --ks-user imoutolife \
  --ks-pass-file /path/to/pass.txt
```

Output lands at `dist/<version>/android/ImoutoLife-<version>-shell-android-arm64.apk` with `SHA256SUMS.txt`. Add `--dry-run` to validate inputs without writing files, or `--skip-gradle --stage-out <dir>` to verify staged assets offline.

Manual step-by-step release build:

1. Build `libwolf_shell.so` for `arm64-v8a`:
   ```bash
   bash tools/build-shell-android.sh --profile release-dist
   ```
   (Equivalent to `cargo ndk -t arm64-v8a -o platforms/android/app/src/main/jniLibs build --profile release-dist -p wolf-shell --lib` with API level 26.)
2. Stage game assets into `platforms/android/app/src/main/assets/Data/` (`media.pak`, `BasicData/`, `MapData/`, `Lolita.ttf`, retail `Save/System.sav`, `staging_manifest.txt`, `.staging_stamp`).
3. With release signing environment variables set, assemble the signed APK from `platforms/android/`:
   ```bash
   ./gradlew :app:assembleRelease --no-daemon
   ```
