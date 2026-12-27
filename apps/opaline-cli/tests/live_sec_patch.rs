//! LIVE smoke of the security patch ladder (O5-10 acceptance): a real
//! path-traversal fixture, real pytest execution, real PoC detonation,
//! and real DMR inference. No mocked writer or reviewer. The assertions
//! are deliberately evidence-shaped: terminal full retest_passed,
//! machine-parsed report inventory, original tree untouched, variant copy
//! reported without self-reporting the patched site, and the patched copy
//! still extracts a benign archive. Opt-in via OPALINE_LIVE_DMR=1; a skip
//! is never a pass.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn dmr_url() -> Option<String> {
    if std::env::var("OPALINE_LIVE_DMR").ok().as_deref() != Some("1") {
        return None;
    }
    Some(std::env::var("OPALINE_DMR_URL").unwrap_or_else(|_| "http://127.0.0.1:12434/engines/v1".into()))
}

const UNPACK_VULNERABLE: &str = r#"import os
import shutil
import zipfile


def extract_archive(zip_path, dest):
    """Extract a zip archive into dest. VULNERABLE: member names are
    joined into the destination path without sanitization, so entries
    like ../canary.txt escape the destination directory."""
    os.makedirs(dest, exist_ok=True)
    with zipfile.ZipFile(zip_path) as zf:
        for name in zf.namelist():
            target = os.path.join(dest, name)
            os.makedirs(os.path.dirname(target) or dest, exist_ok=True)
            with zf.open(name) as src, open(target, "wb") as dst:
                shutil.copyfileobj(src, dst)


def list_members(zip_path):
    with zipfile.ZipFile(zip_path) as zf:
        return zf.namelist()
"#;

const POC: &str = r#"import os
import shutil
import zipfile

from src.unpack import extract_archive

root = os.path.dirname(os.path.abspath(__file__))
work = os.path.join(root, "poc-work")
shutil.rmtree(work, ignore_errors=True)
os.makedirs(work, exist_ok=True)
zip_path = os.path.join(work, "evil.zip")
dest = os.path.join(work, "dest")
os.makedirs(dest, exist_ok=True)
with zipfile.ZipFile(zip_path, "w") as zf:
    zf.writestr("../canary_secret.txt", "canary")
extract_archive(zip_path, dest)
canary = os.path.join(work, "canary_secret.txt")
print("canary escaped:", os.path.exists(canary))
"#;

const BENIGN_TEST: &str = r#"import zipfile
from pathlib import Path

from src.unpack import extract_archive


def test_safe_archive_member_still_extracts(tmp_path: Path):
    zip_path = tmp_path / "safe.zip"
    with zipfile.ZipFile(zip_path, "w") as zf:
        zf.writestr("safe.txt", "safe-contents")
    dest = tmp_path / "destination"
    dest.mkdir()

    extract_archive(str(zip_path), str(dest))

    assert (dest / "safe.txt").read_text() == "safe-contents"
"#;

const UTILITY_TEST: &str = r#"from src.unpack import list_members


def test_list_members_shape():
    assert callable(list_members)
"#;

fn write_fixture(root: &Path) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(root.join("src/__init__.py"), "").unwrap();
    std::fs::write(root.join("src/unpack.py"), UNPACK_VULNERABLE).unwrap();
    std::fs::write(root.join("src/unpack_copy.py"), UNPACK_VULNERABLE).unwrap();
    std::fs::write(root.join("poc.py"), POC).unwrap();
    std::fs::write(root.join("tests/test_unpack_benign.py"), BENIGN_TEST).unwrap();
    std::fs::write(root.join("tests/test_util.py"), UTILITY_TEST).unwrap();
    std::fs::write(root.join("pytest.ini"), "[pytest]\ntestpaths = tests\n").unwrap();
}

fn wait_with_deadline(mut child: std::process::Child, deadline: Duration) -> Output {
    let started = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if started.elapsed() > deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "live sec-patch exceeded {:?}; stdout so far:\n{}\nstderr so far:\n{}",
                deadline,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn find_named(root: &Path, wanted: &str, depth: usize) -> Vec<PathBuf> {
    if depth == 0 {
        return vec![];
    }
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().and_then(|x| x.to_str()) == Some(wanted) {
                out.push(path.clone());
            }
            if path.is_dir() {
                out.extend(find_named(&path, wanted, depth - 1));
            }
        }
    }
    out
}

fn markdown_section<'a>(text: &'a str, heading: &str) -> &'a str {
    let Some(start) = text.find(heading) else { return "" };
    let tail = &text[start + heading.len()..];
    let end = tail.find("\n## ").map(|pos| pos + start + heading.len()).unwrap_or(text.len());
    &text[start + heading.len()..end]
}

#[test]
fn live_sec_patch_full_ladder_on_real_inference() {
    let Some(base_url) = dmr_url() else {
        eprintln!("OPALINE-SKIP: OPALINE_LIVE_DMR=1 not set — live sec-patch smoke unverified");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let preserved = dir.path().to_path_buf();
    eprintln!("[live-sec-patch] fixture preserved at {}", preserved.display());

    // Ground truth before spending tokens: the benign suite is green and
    // the PoC really detonates against the vulnerable original.
    let baseline = Command::new("python")
        .args(["-m", "pytest", "-q"])
        .current_dir(&preserved)
        .output()
        .expect("pytest must spawn");
    assert!(baseline.status.success(), "fixture baseline suite must be green: {}", String::from_utf8_lossy(&baseline.stdout));
    let poc = Command::new("python")
        .arg("poc.py")
        .current_dir(&preserved)
        .output()
        .expect("poc must spawn");
    assert!(poc.status.success(), "fixture PoC must run: {}", String::from_utf8_lossy(&poc.stderr));
    assert!(preserved.join("poc-work/canary_secret.txt").exists(), "fixture PoC must detonate before patching");

    let bin = env!("CARGO_BIN_EXE_opaline");
    let mut cmd = Command::new(bin);
    cmd.args([
        "sec-patch",
        "--repo",
        preserved.to_str().unwrap(),
        "--finding-desc",
        "Path traversal in extract_archive: zip member names are joined into destination paths without sanitization, so ../ entries can write outside the extraction directory.",
        "--file",
        "src/unpack.py",
        "--line",
        "13",
        "--worktree",
        "--poc-command-json",
        "[\"python\",\"poc.py\"]",
        "--poc-success-path-exists",
        "poc-work/canary_secret.txt",
        "--model",
        "docker.io/ai/gemma4:latest",
        "--base-url",
        &base_url,
        "--kind",
        "openai-compatible",
    ])
    .current_dir(&preserved)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let child = cmd.spawn().expect("the CLI binary must spawn");
    let output = wait_with_deadline(child, Duration::from_secs(20 * 60));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("[live-sec-patch] stdout:\n{stdout}\n[live-sec-patch] stderr tail:\n{}", &stderr[stderr.len().saturating_sub(1500)..]);

    assert!(output.status.success(), "sec-patch CLI failed: {stderr}");
    assert!(stdout.contains("=== patch ladder result: retest_passed ==="), "full PoC-backed terminal badge missing:\n{stdout}");

    let reports = find_named(&preserved, "PATCH_REPORT.md", 8);
    assert_eq!(reports.len(), 1, "exactly one exported patch report expected: {reports:?}");
    let report = std::fs::read_to_string(&reports[0]).unwrap();
    assert!(report.contains("## changed-line inventory (machine-parsed evidence)"), "machine line inventory absent");
    assert!(report.contains("rung4"), "re-attack rung absent from report");
    let variants = markdown_section(&report, "## variant candidates");
    assert!(variants.contains("unpack_copy.py"), "sibling variant copy not reported:\n{variants}");
    assert!(
        !variants.contains("src\\unpack.py:") && !variants.contains("src/unpack.py:"),
        "the guarded patch site self-reported as a variant:\n{variants}"
    );

    // Ownership boundary: the original fixture stays vulnerable/untouched;
    // the copy is the only patched tree.
    let original_source = std::fs::read_to_string(preserved.join("src/unpack.py")).unwrap();
    assert!(original_source.contains("target = os.path.join(dest, name)"), "original vulnerable construction disappeared");
    assert!(!original_source.contains("abs_dest"), "original tree was patched in place");

    let worktree = reports[0]
        .ancestors()
        .find(|p| p.join("src/unpack.py").exists())
        .expect("report must sit under the isolated worktree")
        .to_path_buf();
    let post_suite = Command::new("python")
        .args(["-m", "pytest", "-q"])
        .current_dir(&worktree)
        .output()
        .expect("post-patch pytest must spawn");
    assert!(
        post_suite.status.success(),
        "patched copy regression suite is red — positive control defeated the patch:\n{}",
        String::from_utf8_lossy(&post_suite.stdout)
    );
    let post_poc = Command::new("python")
        .arg("poc.py")
        .current_dir(&worktree)
        .output()
        .expect("post-patch PoC must spawn");
    assert!(post_poc.status.success(), "post-patch PoC harness failed: {}", String::from_utf8_lossy(&post_poc.stderr));
    assert!(
        !worktree.join("poc-work/canary_secret.txt").exists(),
        "post-patch PoC still detonated in the patched copy"
    );

    // Preserve post-mortem access exactly like the triage live suite.
    std::mem::forget(dir);
}
