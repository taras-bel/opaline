//! Upstream update checking: this build's commit against the public repo's
//! main branch. One unauthenticated GitHub compare call per app start
//! (60/hour unauthenticated ceiling — a startup check is nowhere near it),
//! silence on every failure mode: offline, rate-limited or sha-less builds
//! simply show nothing. The chip is information, never a nag — no popups,
//! no badges, no repeat reminders.
//!
//! The chip is also the one-click updater for source builds: confirm, and
//! a detached script takes over — wait for this process to exit, fast
//! forward the repo, rebuild the release binaries, relaunch the desktop.
//! The handoff to a separate process is structural, not taste: cargo
//! cannot relink an exe that is still running (the zombie-lock lesson),
//! so the build can only happen after this process is gone. Failures stop
//! the script with the console paused — the reason is on screen; an
//! updater that dies silently is a mystery reboot.

use cpui::Ui;

/// The public upstream this project is developed against.
const REPO: &str = "taras-bel/opaline";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    /// Never checked / nothing known — renders nothing.
    Unknown,
    /// A check is in flight — renders nothing (one frame of a spinner is
    /// not worth the layout shift).
    Checking,
    /// Upstream has nothing this build lacks.
    UpToDate,
    /// Upstream main is `count` commits ahead of this build.
    Behind { count: u32, url: String },
}

/// The build commit, if compiled inside a git checkout.
pub fn build_sha() -> Option<&'static str> {
    let sha = env!("OPALINE_BUILD_SHA");
    if sha.is_empty() { None } else { Some(sha) }
}

/// Parse the GitHub compare response (`base...head` where base = this
/// build, head = upstream main). The rule is deliberately simple and holds
/// for every `status` string: `ahead_by` counts commits on upstream main
/// that this build lacks — diverged local builds (a developer's machine
/// carries unpushed commits all the time) still learn what upstream added.
pub fn parse_compare(body: &serde_json::Value) -> UpdateState {
    let ahead = body.get("ahead_by").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if ahead == 0 {
        return UpdateState::UpToDate;
    }
    let url = body
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    UpdateState::Behind {
        count: ahead,
        url: if url.is_empty() { format!("https://github.com/{REPO}") } else { url },
    }
}

/// One blocking GET — run on a dedicated thread, never the UI or wiring
/// runtime. `None` means any failure at all; the UI distinction between
/// "offline" and "up to date" is not worth a chip.
pub fn check_upstream(build_sha: &str) -> Option<UpdateState> {
    let url = format!("https://api.github.com/repos/{REPO}/compare/{build_sha}...main");
    let resp = ureq::get(&url)
        .header("User-Agent", concat!("opaline-desktop/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    let body: serde_json::Value = resp.into_body().read_json().ok()?;
    Some(parse_compare(&body))
}

/// The repo root above `from` — the first ancestor holding `.git` (a
/// directory in a normal checkout, a file in a worktree; `exists` covers
/// both). Source builds sit at `<repo>/target/<profile>/…`, so a walk up
/// from the exe lands on the checkout; an installed binary has no repo
/// above it and self-update is simply not offered.
pub fn find_repo_root(from: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dir = Some(from.to_path_buf());
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(d);
        }
        dir = d.parent().map(|p| p.to_path_buf());
    }
    None
}

/// The repo this build runs from, found by walking up from the exe.
pub fn self_update_repo() -> Option<std::path::PathBuf> {
    find_repo_root(&std::env::current_exe().ok()?.parent()?)
}

/// The updater script. `build_cmd` is a parameter, not a constant: the
/// real path passes the workspace release build; the end-to-end test
/// passes a stub — the script's machinery (wait, pull, build, relaunch)
/// is what needs live verification, and the real cargo step is proven
/// every working day. ASCII-only echoes: cmd.exe and UTF-8 payloads are a
/// cp1252-corruption trap this script refuses to enter.
pub fn updater_script(repo: &std::path::Path, exe: &std::path::Path, build_cmd: &str) -> String {
    format!(
        "@echo off\r\n\
         title opaline update\r\n\
         echo [opaline] waiting for the app to exit...\r\n\
         timeout /t 2 /nobreak >nul\r\n\
         cd /d \"{repo}\"\r\n\
         echo [opaline] git pull --ff-only\r\n\
         git pull --ff-only\r\n\
         if errorlevel 1 goto :fail\r\n\
         echo [opaline] building release (this can take a few minutes)...\r\n\
         {build_cmd}\r\n\
         if errorlevel 1 goto :fail\r\n\
         echo [opaline] relaunching opaline...\r\n\
         start \"\" \"{exe}\"\r\n\
         exit /b 0\r\n\
         :fail\r\n\
         echo.\r\n\
         echo [opaline] update FAILED - the reason is above.\r\n\
         pause\r\n",
        repo = repo.display(),
        exe = exe.display(),
        build_cmd = build_cmd,
    )
}

/// Write the script into the user's temp dir (never the repo — the working
/// tree must stay clean) and spawn it in its own console. The visible
/// console is the honest progress bar: pull, build, relaunch, line by line;
/// on failure it pauses instead of vanishing. DETACHED_PROCESS and
/// CREATE_NEW_CONSOLE are mutually exclusive — the console wins, because
/// an invisible updater is indistinguishable from a broken one.
#[cfg(windows)]
pub fn spawn_self_update(repo: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    let script_path = std::env::temp_dir().join("opaline-update.cmd");
    let exe = repo.join("target").join("release").join("opaline-desktop.exe");
    std::fs::write(&script_path, updater_script(repo, &exe, "cargo build --release"))?;
    // Rust's Command refuses to run .cmd files directly (a hardening since
    // 1.58) — the script goes through cmd.exe, by file, never inline.
    std::process::Command::new("cmd")
        .args(["/c", "opaline-update.cmd"])
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()?;
    Ok(script_path)
}

/// Self-update is Windows-only for now; other platforms fall back to
/// opening the compare page — an honest dead end, not a fake install.
#[cfg(not(windows))]
pub fn spawn_self_update(_repo: &std::path::Path) -> Result<std::path::PathBuf, std::io::Error> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "self-update is Windows-only; update via git pull && cargo build --release",
    ))
}

pub const DIALOG_KEY: &str = "update";

#[derive(Default)]
pub struct ConfirmIntents {
    pub install: bool,
    pub close: bool,
}

/// The one-click update confirmation. It promises exactly what the
/// updater script delivers, and says honestly what the restart costs.
pub fn render_confirm(ui: &mut Ui<'_>, count: u32) -> ConfirmIntents {
    let mut intents = ConfirmIntents::default();
    let t = ui.theme();
    let tk = crate::theme::tokens(ui);
    ui.dialog(DIALOG_KEY).title("Обновление").children(|ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            ui.row().gap(10).items_center().children(|ui| {
                ui.icon(cpui::IconName::ArrowUp).size(16).text_color(tk.accent);
                ui.text(format!("Обновить opaline? Новых коммитов: {count}")).font_semibold();
            });
            ui.text(
                "Приложение заберёт коммиты, пересоберётся и перезапустится само. \
                 Текущие ходы остановятся — сессии сохранятся и продолжатся после перезапуска. \
                 Ход сборки виден в отдельном окне. Закройте другие экземпляры opaline, \
                 чтобы сборка не столкнулась с занятыми файлами.",
            )
            .text_sm()
            .text_color(t.muted_foreground)
            .line_height(20);
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("Отмена").outline().clicked() {
                    intents.close = true;
                }
                if ui
                    .button("Обновить и перезапустить")
                    .icon(cpui::IconName::ArrowUp)
                    .primary()
                    .clicked()
                {
                    intents.install = true;
                }
            });
        });
    });
    intents
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_ahead_means_update_available() {
        let body = serde_json::json!({
            "status": "behind",
            "ahead_by": 7,
            "behind_by": 0,
            "html_url": "https://github.com/taras-bel/opaline/compare/abc...main"
        });
        assert_eq!(
            parse_compare(&body),
            UpdateState::Behind { count: 7, url: "https://github.com/taras-bel/opaline/compare/abc...main".into() }
        );
    }

    #[test]
    fn diverged_with_upstream_commits_still_counts() {
        // A developer's build carries unpushed commits: status diverged,
        // behind_by > 0 — but upstream ALSO added two. Those two are news.
        let body = serde_json::json!({ "status": "diverged", "ahead_by": 2, "behind_by": 5 });
        assert!(matches!(parse_compare(&body), UpdateState::Behind { count: 2, .. }));
    }

    #[test]
    fn identical_and_local_ahead_mean_nothing_new() {
        for body in [
            serde_json::json!({ "status": "identical", "ahead_by": 0, "behind_by": 0 }),
            serde_json::json!({ "status": "ahead", "ahead_by": 0, "behind_by": 3 }),
        ] {
            assert_eq!(parse_compare(&body), UpdateState::UpToDate);
        }
    }

    #[test]
    fn malformed_json_degrades_to_up_to_date_not_panic() {
        assert_eq!(parse_compare(&serde_json::json!({})), UpdateState::UpToDate);
        assert_eq!(parse_compare(&serde_json::json!("rate limited")), UpdateState::UpToDate);
    }

    #[test]
    fn repo_root_walks_up_to_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("opaline");
        std::fs::create_dir_all(repo.join("target/debug/deps")).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        // The exe sits deep in target/ — the walk must land on the checkout.
        assert_eq!(
            find_repo_root(&repo.join("target/debug/deps")).as_deref(),
            Some(repo.as_path())
        );
        // A worktree's .git is a file, not a directory — still a root.
        let tree = dir.path().join("tree/nested");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(dir.path().join("tree/.git"), "gitdir: elsewhere").unwrap();
        assert_eq!(find_repo_root(&tree).as_deref(), Some(dir.path().join("tree").as_path()));
        // Nothing above — an installed binary's honest None.
        assert_eq!(find_repo_root(dir.path()), None);
    }

    #[test]
    fn updater_script_carries_the_full_sequence() {
        let script = updater_script(
            std::path::Path::new("D:/r/opaline"),
            std::path::Path::new("D:/r/opaline/target/release/opaline-desktop.exe"),
            "cargo build --release",
        );
        for required in [
            "timeout /t 2",                    // waits for this process to exit first
            "git pull --ff-only",              // refuses to merge a diverged tree
            "cargo build --release",
            "start \"\"",                      // relaunch is detached from the script
            ":fail",
            "pause",                           // a failed updater stays readable
        ] {
            assert!(script.contains(required), "missing `{required}` in:\n{script}");
        }
        // CRLF: cmd.exe parses lone-LF batch files inconsistently.
        assert!(script.contains("\r\n"), "batch files need CRLF line endings");
    }

    /// The updater script end-to-end on a fixture repo: a bare origin,
    /// one commit upstream waiting to be pulled, a stub build and a stub
    /// exe. The full sequence must deliver all three effects — the repo
    /// fast-forwarded, the "build" produced, the "app" launched. This is
    /// the machinery the one-click update rides; the real cargo step is
    /// exercised every working day, the wiring around it is not.
    #[test]
    #[cfg(windows)]
    fn updater_script_pulls_builds_and_relaunches_end_to_end() {
        use std::process::Command;
        let run = |dir: &std::path::Path, args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        };
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let work = dir.path().join("work");
        let seed = dir.path().join("seed");

        // origin (bare) ← seed pushes base, work clones, seed pushes news.
        Command::new("git").args(["init", "--bare", "-b", "main"]).arg(&origin).output().unwrap();
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "-b", "main"]);
        run(&seed, &["config", "user.email", "t@t"]);
        run(&seed, &["config", "user.name", "t"]);
        std::fs::write(seed.join("f.txt"), "base\n").unwrap();
        run(&seed, &["add", "."]);
        run(&seed, &["commit", "-m", "base"]);
        run(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
        run(&seed, &["push", "-u", "origin", "main"]);
        run(&work.join(".."), &["clone", origin.to_str().unwrap(), work.to_str().unwrap()]);
        run(&work, &["config", "user.email", "t@t"]);
        run(&work, &["config", "user.name", "t"]);
        std::fs::write(seed.join("f.txt"), "base\nnew upstream commit\n").unwrap();
        run(&seed, &["add", "."]);
        run(&seed, &["commit", "-m", "news"]);
        run(&seed, &["push", "origin", "main"]);
        let before = String::from_utf8(
            Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&work).output().unwrap().stdout,
        )
        .unwrap();

        // Stub build and stub exe: the script runs them verbatim. `start` on
        // a .cmd rides `cmd /K`, so the stub must exit that shell explicitly —
        // otherwise it inherits the piped stdout and `output()` waits forever.
        let exe = dir.path().join("launched.cmd");
        std::fs::write(&exe, "@echo off\r\necho ok > launched.txt\r\nexit\r\n").unwrap();
        let script = updater_script(&work, &exe, "echo built > built.txt");
        let script_path = dir.path().join("update.cmd");
        std::fs::write(&script_path, &script).unwrap();

        // Run synchronously — no console detachment here; the asserts wait
        // briefly at the end for the async `start` of the stub exe.
        let out = Command::new("cmd").args(["/c"]).arg(&script_path).output().unwrap();
        assert!(out.status.success(), "updater failed: {}", String::from_utf8_lossy(&out.stderr));

        let after = String::from_utf8(
            Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&work).output().unwrap().stdout,
        )
        .unwrap();
        assert_ne!(before, after, "the upstream commit was pulled");
        assert_eq!(std::fs::read_to_string(work.join("built.txt")).unwrap().trim(), "built");
        let launched = work.join("launched.txt");
        for _ in 0..50 {
            if launched.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(launched.exists(), "the stub exe relaunched");
        // The stub lands in the repo dir — the script must clean nothing
        // up, but the FIXTURE must: built.txt must not leak into a real
        // repo, this is tempdir-managed. Assert honesty of the harness:
        std::fs::remove_file(work.join("built.txt")).unwrap();
    }
}
