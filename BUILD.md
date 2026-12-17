# Build matrix

Checked on this machine (Windows 11, Rust 1.95, no Android SDK/NDK, no Xcode):

| Platform | Command | Result | Notes |
|---|---|---|---|
| **Windows x64** | `cargo build --release` | **OK** (full build + link) | The reference desktop platform; `verify` via `cargo test`. |
| **macOS (Apple Silicon)** | `cargo check -p opaline-gui --target aarch64-apple-darwin` | **OK** (type-check, no link) | Linking needs the macOS SDK on a Mac; no linker exists on Windows. The client crate checks for `x86_64-apple-darwin` too. |
| **Android** | `cargo check -p opaline-gui --target aarch64-linux-android` | **Blocked** | `android-activity`'s build script needs the Android NDK (`ANDROID_NDK_HOME`); no NDK is installed here. The GUI also needs an Android entrypoint (`eframe` + `android-game-activity`). `opaline-client` alone checks OK for `aarch64-linux-android`. |
| **iOS** | `cargo check -p opaline-gui --target aarch64-apple-ios` | **Blocked** | The OpenGL (`glow`/`glutin`) backend has no iOS API backend; iOS would need the `wgpu` (Metal) backend, an iOS entrypoint, and Xcode/macOS to build. `opaline-client` alone checks OK for `aarch64-apple-ios`. |

## What is real today

- The **client crate** (`opaline-client`) is platform-neutral pure Rust and
  type-checks for Windows, macOS, iOS and Android.
- The **GUI crate** builds and runs on Windows and type-checks for macOS.
- Mobile support of the GUI is not implemented yet: it needs per-platform
  entrypoints (Android `android_main`, iOS `UIApplicationMain`) and a mobile
  renderer choice (wgpu/Metal on iOS, GLES/wgpu + NDK on Android).

## CI

`.github/workflows/ci.yml` runs the desktop matrix (Windows/macOS/Linux) once
the repository is pushed; mobile jobs are not included until the entrypoints
exist.
