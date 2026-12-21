# Build matrix

Checked on the reference machine (Windows 11, Rust 1.95+, stable toolchain):

| Platform | Command | Result | Notes |
|---|---|---|---|
| **Windows x64** | `cargo build --workspace --release` | **OK** | The reference platform; verified via `cargo test --workspace`. |
| **macOS** | `cargo build --workspace` | type-checks | cpui targets macOS; not continuously verified. |
| **Linux** | `cargo build --workspace` | type-checks | Needs the usual windowing dev headers (`libxkbcommon-dev libwayland-dev libgl1-mesa-dev libx11-dev libxi-dev libxcursor-dev libxrandr-dev libxinerama-dev` on Debian/Ubuntu). |

## What builds what

- `cargo build --release` produces `opaline-desktop` (the native GUI) and
  `opaline` (the headless CLI runtime driver) — the two artifacts that matter.
- `apps/opaline-gui` is the legacy egui shell, kept in the workspace but
  superseded by opaline-desktop.
- All UI dependencies (`cpui`) come from crates.io — the workspace builds
  standalone, no private registries, no git dependencies.

## Debug-build performance

The GUI renders on the CPU: an unoptimized cpui runs at single-digit fps.
The workspace profile compiles **dependencies** optimized even in dev
(`[profile.dev.package."*"] opt-level = 3`), so `cargo run -p
opaline-desktop` is usable without `--release` while workspace crates keep
fast incremental builds.

## CI

`.github/workflows/ci.yml` builds and tests the workspace on Windows, macOS
and Linux. Tests that need live inference or local services skip gracefully
without their environment — a fast green run of those means *skipped*, which
is intentional in CI and meaningless as verification locally.
