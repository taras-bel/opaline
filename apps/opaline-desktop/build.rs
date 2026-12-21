//! Stamp the build with the git commit it was compiled from — the update
//! checker compares this against upstream main. Builds outside a git
//! checkout (zipballs, crates.io) simply carry no stamp and never check.

fn main() {
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=OPALINE_BUILD_SHA={sha}");
    // Rebuild when HEAD moves — otherwise the stamp goes stale across pulls.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads/main");
}
