//! Worker-process preview verification — no network, no API key. The
//! design claim under test: a hostile or broken file is parsed in an
//! isolated process, so it cannot hang or crash the window. These tests
//! drive the real production binary in its hidden `--preview-one` worker
//! mode — exactly the code path the app spawns.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// The real app binary, built alongside the tests by cargo. The exact
/// path comes from cargo itself: CARGO_BIN_EXE_<name> is set for
/// integration tests of the same package and is immune to target-dir
/// layouts — including the relocated build/<pkg>/<hash>/out/ layout some
/// CI runners produce, where navigating up from the test exe lands
/// nowhere near the binary. The deps-relative walk stays as a fallback
/// for invocation outside cargo's env, with the platform exe suffix
/// instead of a hardcoded .exe (the Linux/macOS binary carries none).
fn app_binary() -> Option<PathBuf> {
    if let Some(path) = option_env!("CARGO_BIN_EXE_opaline-desktop") {
        let binary = PathBuf::from(path);
        if binary.exists() {
            return Some(binary);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let name = format!("opaline-desktop{}", std::env::consts::EXE_SUFFIX);
    // Walk up from the test exe looking for the target-dir root: the exe
    // may sit at deps/, at build/<pkg>/<hash>/out/, or deeper — the
    // binary always lands at the root regardless.
    for ancestor in exe.ancestors().skip(1).take(5) {
        let candidate = ancestor.join(&name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn run_worker(binary: &PathBuf, file: &PathBuf, budget: Duration) -> (String, bool) {
    let start = Instant::now();
    let mut child = Command::new(binary)
        .arg("--preview-one")
        .arg(file)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("worker spawns");
    // Poll with a hard deadline: a hung parser must show up as a timeout,
    // not as a hung test.
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let mut out = String::new();
                use std::io::Read;
                child.stdout.take().unwrap().read_to_string(&mut out).ok();
                return (out, true);
            }
            Ok(None) => {
                if start.elapsed() > budget {
                    let _ = child.kill();
                    return (String::new(), false);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => panic!("worker wait failed: {e}"),
        }
    }
}

#[test]
fn worker_parses_png_into_downscaled_jpeg() {
    // Never a skip: cargo builds the bin target alongside the integration
    // tests of the same package, so a missing binary means the test was
    // invoked outside cargo's build discipline — a broken harness, not a
    // missing capability. Skipping here would re-create the vacuous-green
    // pattern these tests exist to prevent.
    let binary = app_binary().expect(
        "opaline-desktop.exe must exist next to target/debug/deps — run through cargo test, not a bare test binary",
    );
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("red.png");
    // A real 64×64 red square, written by the image crate — no fixtures
    // checked into the repo for what the code can produce.
    let img = image::RgbImage::from_pixel(64, 64, image::Rgb([220, 30, 30]));
    img.save(&png).unwrap();

    let (out, finished) = run_worker(&binary, &png, Duration::from_secs(10));
    assert!(finished, "worker hung on a valid png");
    let json: serde_json::Value = serde_json::from_str(out.trim()).expect("worker output is json");
    assert_eq!(json["ok"], true, "parse failed: {json}");
    let preview = &json["preview"];
    assert_eq!(preview["kind"], "image");
    let b64 = preview["image_base64"].as_str().expect("jpeg payload present");
    assert!(!b64.is_empty());
    // The payload is a JPEG — magic bytes after base64 decode.
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    assert_eq!(&bytes[..2], &[0xff, 0xd8], "jpeg magic");
}

#[test]
fn worker_reports_broken_pdf_without_hanging() {
    // Never a skip: cargo builds the bin target alongside the integration
    // tests of the same package, so a missing binary means the test was
    // invoked outside cargo's build discipline — a broken harness, not a
    // missing capability. Skipping here would re-create the vacuous-green
    // pattern these tests exist to prevent.
    let binary = app_binary().expect(
        "opaline-desktop.exe must exist next to target/debug/deps — run through cargo test, not a bare test binary",
    );
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("broken.pdf");
    // Header bytes of a pdf, then garbage — the classic crash-bait shape.
    std::fs::write(&pdf, b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n1 0 obj<</Type/Catalog\x00\xff\xfe garbage").unwrap();

    let (out, finished) = run_worker(&binary, &pdf, Duration::from_secs(10));
    assert!(finished, "worker hung on broken pdf — the exact failure the isolation exists to prevent");
    assert!(!out.trim().is_empty(), "worker died silently — parent needs well-formed json either way");
    let json: serde_json::Value = serde_json::from_str(out.trim()).expect("worker output is json");
    // A broken file is a normal outcome: either a degraded ok with a note,
    // or a clean error. Never a hang, never a silent death.
    if json["ok"] == true {
        assert!(json["preview"]["note"].as_str().is_some());
    } else {
        assert!(json["error"].as_str().map(|e| !e.is_empty()).unwrap_or(false), "error explains itself: {json}");
    }
}

#[test]
fn worker_reports_garbage_bytes_without_hanging() {
    // Never a skip: cargo builds the bin target alongside the integration
    // tests of the same package, so a missing binary means the test was
    // invoked outside cargo's build discipline — a broken harness, not a
    // missing capability. Skipping here would re-create the vacuous-green
    // pattern these tests exist to prevent.
    let binary = app_binary().expect(
        "opaline-desktop.exe must exist next to target/debug/deps — run through cargo test, not a bare test binary",
    );
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("random.bin");
    let mut bytes = Vec::new();
    let mut x: u32 = 0x12345678;
    for _ in 0..8192 {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(&bin, &bytes).unwrap();

    let (out, finished) = run_worker(&binary, &bin, Duration::from_secs(10));
    assert!(finished, "worker hung on random bytes");
    let json: serde_json::Value = serde_json::from_str(out.trim()).expect("worker output is json");
    // Unknown binary: ok with a binary kind note, or a clean error — both fine.
    assert!(json["ok"] == true || json["error"].as_str().is_some(), "well-formed either way: {json}");
}
