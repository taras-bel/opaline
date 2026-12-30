//! The install steps: write embedded payloads (CLI + desktop + studios
//! content), shortcuts, PATH, then the tooling chain — the freshly placed
//! opaline.exe runs its own *-install commands and their output streams
//! into the wizard log. Failures never abort the rest; the summary is
//! honest about what didn't land.

use std::path::{Path, PathBuf};

/// The binaries are embedded — one exe is the whole setup. Build order:
/// `cargo build --release -p opaline-cli -p opaline-desktop` in the repo
/// root, THEN this crate.
const CLI_EXE: &[u8] = include_bytes!("../../target/release/opaline.exe");
const DESKTOP_EXE: &[u8] = include_bytes!("../../target/release/opaline-desktop.exe");

include!(concat!(env!("OUT_DIR"), "/studios_payload.rs"));

pub enum Log {
    Step(&'static str),
    Ok(String),
    Warn(String),
    Err(String),
}

pub struct Options {
    pub dir: PathBuf,
    pub shortcuts: bool,
    pub add_to_path: bool,
    pub tool_browser: bool,
    pub tool_ffmpeg: bool,
    pub tool_tensorhive: bool,
}

/// Everything the installer did, for the finish page.
pub struct Summary {
    pub errors: Vec<String>,
}

pub fn run(opts: &Options, log: &mut dyn FnMut(Log)) -> Summary {
    let mut errors = Vec::new();
    macro_rules! fail {
        ($e:expr) => {
            errors.push($e.to_string())
        };
    }

    log(Log::Step("Папка установки"));
    match std::fs::create_dir_all(&opts.dir) {
        Ok(()) => log(Log::Ok(opts.dir.display().to_string())),
        Err(e) => {
            fail!(e);
            log(Log::Err(format!("не создать {}: {e}", opts.dir.display())));
            return Summary { errors };
        }
    }

    log(Log::Step("Бинарные файлы"));
    let mut cli_placed = false;
    for (bytes, name) in [(CLI_EXE, "opaline.exe"), (DESKTOP_EXE, "opaline-desktop.exe")] {
        let dst = opts.dir.join(name);
        match std::fs::write(&dst, bytes) {
            Ok(()) => {
                if name == "opaline.exe" {
                    cli_placed = true;
                }
                log(Log::Ok(format!("{} ({:.1} MB)", name, bytes.len() as f64 / 1e6)));
            }
            Err(e) => {
                fail!(e);
                log(Log::Err(format!("{name}: {e} — если опалин запущен, закройте и повторите")));
            }
        }
    }

    log(Log::Step("Студии (design systems, шаблоны)"));
    match write_studios(&opts.dir) {
        Ok(n) => log(Log::Ok(format!("studios/: {n} файлов"))),
        Err(e) => {
            fail!(e.clone());
            log(Log::Err(e));
        }
    }
    write_side_files(&opts.dir, log);

    if opts.shortcuts {
        log(Log::Step("Ярлыки"));
        match shortcuts(&opts.dir) {
            Ok(n) => log(Log::Ok(format!("ярлыков: {n}"))),
            Err(e) => {
                fail!(e.clone());
                log(Log::Err(e));
            }
        }
    }

    if opts.add_to_path {
        log(Log::Step("PATH пользователя"));
        match add_to_path(&opts.dir) {
            Ok(changed) => log(Log::Ok(if changed { "добавлен в PATH" } else { "уже в PATH" }.into())),
            Err(e) => {
                fail!(e.clone());
                log(Log::Err(e));
            }
        }
    }

    // The tooling chain rides the freshly placed CLI — the install commands
    // are the same ones a manual user would run, so the wizard can never
    // drift from the manual path. Output streams line by line into the log.
    let tools = [
        (opts.tool_browser, "browser-install"),
        (opts.tool_ffmpeg, "ffmpeg-install"),
        (opts.tool_tensorhive, "tensorhive-install"),
    ];
    if cli_placed && tools.iter().any(|(on, _)| *on) {
        log(Log::Step("Managed-инструменты (скачивание с GitHub)"));
        for (enabled, cmd) in tools {
            if !enabled {
                continue;
            }
            run_tool(&opts.dir, cmd, log, &mut errors);
        }
    }

    // Detection is zero-cost and zero-download, so it always runs — no
    // checkbox. A failure here is a warning by design: the report is
    // information, never a reason to fail an otherwise working install.
    log(Log::Step("Подписки и CLI-агенты"));
    if cli_placed {
        run_subscriptions(&opts.dir, log);
    } else {
        log(Log::Warn("opaline.exe не записан — отчёт о подписках пропущен".into()));
    }

    Summary { errors }
}

enum CliFailure {
    Spawn(std::io::Error),
    Exit(std::process::ExitStatus),
    Wait(std::io::Error),
    /// The deadline passed with the child still running; it was killed.
    /// Half-finished work must never read as success, so a timed-out child
    /// is this shape regardless of what its exit status turned out to be.
    Timeout,
}

/// Run one fresh-CLI subcommand with stdout/stderr streaming into the
/// wizard log, bounded by `timeout`: a wedged child is killed and reported
/// as CliFailure::Timeout instead of freezing the install forever. The
/// deadline is the caller's policy — the subscriptions probe is pure
/// filesystem inspection and 20s is generous, while the tooling downloads
/// move 100+ MB over unknown networks and get a wide backstop instead.
/// The failure shape stays with the caller: managed-tool downloads are
/// install errors, while the subscriptions report is only ever a warning.
fn run_cli(dir: &Path, cmd: &str, log: &mut dyn FnMut(Log), timeout: std::time::Duration) -> Result<(), CliFailure> {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};
    let exe = dir.join("opaline.exe");
    log(Log::Ok(format!("opaline {cmd} …")));
    let child = std::process::Command::new(&exe)
        .arg(cmd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Err(CliFailure::Spawn(e)),
    };
    // Both pipes must drain CONCURRENTLY or a full pipe deadlocks the
    // child (the MCP stderr lesson, applied to ourselves). Neither pipe
    // can drain on this thread: a blocking read would never observe the
    // deadline, so both ride threads forwarding into channels, and the
    // threads are never JOINED — a grandchild that inherited a pipe keeps
    // it open past the child's death (a killed opaline.exe leaves its tar
    // or version probe running), and joining would wedge the installer on
    // exactly the timeout path this function exists to make safe.
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if err_tx.send(line).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(err_tx);
    }
    let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if out_tx.send(line).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(out_tx);
    }
    let tick = Duration::from_millis(100);
    let deadline = Instant::now() + timeout;
    let mut status = None;
    let mut stdout_open = true;
    let mut exited_at: Option<Instant> = None;
    let mut killed_at: Option<Instant> = None;
    loop {
        if stdout_open {
            match out_rx.recv_timeout(tick) {
                Ok(line) => {
                    if !line.trim().is_empty() {
                        log(Log::Ok(line));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => stdout_open = false,
            }
            // Drain the burst the forwarding thread queued during the
            // blocking recv — bounded so a flooding child cannot starve
            // the deadline checks below.
            for _ in 0..200 {
                match out_rx.try_recv() {
                    Ok(line) => {
                        if !line.trim().is_empty() {
                            log(Log::Ok(line));
                        }
                    }
                    Err(_) => break,
                }
            }
        } else {
            std::thread::sleep(tick);
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => {
                    status = Some(st);
                    exited_at = Some(Instant::now());
                }
                Ok(None) => {}
                Err(e) => return Err(CliFailure::Wait(e)),
            }
        }
        let now = Instant::now();
        if status.is_none() && killed_at.is_none() && now >= deadline {
            let _ = child.kill();
            killed_at = Some(now);
        }
        // A kill the OS will not reap is pathological; waiting on it past
        // a few seconds trades the installer's survival for a corpse.
        if status.is_none() && killed_at.is_some_and(|k| now.duration_since(k) > Duration::from_secs(5)) {
            break;
        }
        if let Some(exited) = exited_at {
            // Normally the pipe closes within milliseconds of the exit and
            // the channel disconnect drains the tail lines. The grace cap
            // covers a grandchild inheriting the pipe — losing tail lines
            // beats wedging the install.
            if !stdout_open || now.duration_since(exited) > Duration::from_secs(2) {
                break;
            }
        }
    }
    // Tail lines that arrived during the exit window.
    while let Ok(line) = out_rx.try_recv() {
        if !line.trim().is_empty() {
            log(Log::Ok(line));
        }
    }
    // stderr tail, logged after stdout as before — a bounded drain, never
    // a join: in the normal case the channel disconnects within milliseconds
    // of the exit, and the cap exists for the grandchild-holds-the-pipe case.
    let drain_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match err_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if !line.trim().is_empty() {
                    log(Log::Ok(line));
                }
            }
            Err(_) => break,
        }
        if Instant::now() >= drain_deadline {
            break;
        }
    }
    if killed_at.is_some() {
        return Err(CliFailure::Timeout);
    }
    match status {
        Some(st) if st.success() => Ok(()),
        Some(st) => Err(CliFailure::Exit(st)),
        None => Err(CliFailure::Timeout),
    }
}

/// The tooling downloads move 100+ MB over whatever network the machine
/// has; there is no honest tight total-time bound. Thirty minutes is the
/// backstop against a wedged child, not a performance expectation — a
/// healthy run streams progress and finishes far sooner.
const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// The subscriptions report is pure filesystem inspection — seconds in
/// reality, so twenty is already generous.
const SUBSCRIPTIONS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

fn run_tool(dir: &Path, cmd: &str, log: &mut dyn FnMut(Log), errors: &mut Vec<String>) {
    match run_cli(dir, cmd, log, TOOL_TIMEOUT) {
        Ok(()) => log(Log::Ok(format!("{cmd}: готово"))),
        Err(CliFailure::Spawn(e)) => {
            errors.push(e.to_string());
            log(Log::Err(format!("{cmd}: не запустить opaline.exe: {e}")));
        }
        Err(CliFailure::Exit(st)) => {
            errors.push(format!("{cmd}: exit {st}"));
            log(Log::Warn(format!("{cmd}: выход {st} — можно повторить позже: opaline {cmd}")));
        }
        Err(CliFailure::Wait(e)) => {
            errors.push(e.to_string());
            log(Log::Err(format!("{cmd}: {e}")));
        }
        Err(CliFailure::Timeout) => {
            errors.push(format!("{cmd}: timeout"));
            log(Log::Warn(format!("{cmd}: не завершился вовремя — можно повторить позже: opaline {cmd}")));
        }
    }
}

fn run_subscriptions(dir: &Path, log: &mut dyn FnMut(Log)) {
    match run_cli(dir, "subscriptions", log, SUBSCRIPTIONS_TIMEOUT) {
        Ok(()) => log(Log::Ok("subscriptions: готово".into())),
        Err(CliFailure::Spawn(e)) => log(Log::Warn(format!(
            "subscriptions: не запустить opaline.exe: {e} — можно повторить позже: opaline subscriptions"
        ))),
        Err(CliFailure::Exit(st)) => log(Log::Warn(format!(
            "subscriptions: выход {st} — можно повторить позже: opaline subscriptions"
        ))),
        Err(CliFailure::Wait(e)) => log(Log::Warn(format!(
            "subscriptions: {e} — можно повторить позже: opaline subscriptions"
        ))),
        Err(CliFailure::Timeout) => log(Log::Warn(
            "subscriptions: не завершился вовремя — можно повторить позже: opaline subscriptions".into(),
        )),
    }
}

fn write_studios(dir: &Path) -> Result<usize, String> {
    let mut written = 0usize;
    for (rel, bytes) in STUDIOS_FILES {
        let dst = dir.join("studios").join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dst, bytes).map_err(|e| format!("studios/{rel}: {e}"))?;
        written += 1;
    }
    Ok(written)
}

fn write_side_files(dir: &Path, log: &mut dyn FnMut(Log)) {
    let readme = concat!(
        "Opaline — установлено.\r\n\r\n",
        "  opaline-desktop.exe  — интерфейс (агентные сессии, флот, студии)\r\n",
        "  opaline.exe          — CLI (run/workspace/review/serve, *-install)\r\n\r\n",
        "studios/ лежит рядом с бинарями — десктоп находит design systems\r\n",
        "по exe-relative резолюции, ничего настраивать не надо.\r\n",
        "Подписки: opaline subscriptions показывает найденные CLI-агенты\r\n",
        "и подсказывает следующий шаг (например, opaline providers add zai).\r\n",
        "Managed-инструменты (браузер, ffmpeg, tensorhive) перекачиваются\r\n",
        "в любой момент: opaline browser-install / ffmpeg-install / tensorhive-install\r\n",
    );
    let _ = std::fs::write(dir.join("README.txt"), readme);

    let dir_s = dir.display().to_string();
    let uninstall = format!(
        "@echo off\r\ntaskkill /f /im opaline-desktop.exe >nul 2>&1\r\ntaskkill /f /im opaline.exe >nul 2>&1\r\nrmdir /s /q \"{dir_s}\"\r\ndel /q \"%USERPROFILE%\\Desktop\\Opaline.lnk\" >nul 2>&1\r\nrmdir /s /q \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Opaline\" >nul 2>&1\r\necho Opaline removed. PATH entry is left in the user environment.\r\npause\r\n"
    );
    match std::fs::write(dir.join("uninstall.cmd"), uninstall) {
        Ok(()) => log(Log::Ok("README.txt + uninstall.cmd".into())),
        Err(e) => log(Log::Warn(format!("uninstall.cmd: {e}"))),
    }
}

// ── COM shortcut writing ────────────────────────────────────────────────
// windows-sys ships the GUIDs but not the IShellLinkW/IPersistFile vtables,
// so the two interfaces are declared by hand in shobjidl order.
#[cfg(windows)]
mod com_link {
    use std::ffi::c_void;
    use windows_sys::core::GUID;

    pub type Hr = i32;
    pub type Pcw = *const u16;
    pub type Pw = *mut u16;

    #[repr(C)]
    pub struct IShellLinkW {
        vtbl: *const IShellLinkWVtbl,
    }

    #[repr(C)]
    struct IShellLinkWVtbl {
        query_interface:
            unsafe extern "system" fn(*mut IShellLinkW, *const GUID, *mut *mut c_void) -> Hr,
        add_ref: unsafe extern "system" fn(*mut IShellLinkW) -> u32,
        release: unsafe extern "system" fn(*mut IShellLinkW) -> u32,
        get_path: unsafe extern "system" fn(*mut IShellLinkW, Pw, i32, *mut c_void, u32) -> Hr,
        get_id_list: unsafe extern "system" fn(*mut IShellLinkW, *mut *mut c_void) -> Hr,
        set_id_list: unsafe extern "system" fn(*mut IShellLinkW, *const c_void) -> Hr,
        get_description: unsafe extern "system" fn(*mut IShellLinkW, Pw, i32) -> Hr,
        set_description: unsafe extern "system" fn(*mut IShellLinkW, Pcw) -> Hr,
        get_working_dir: unsafe extern "system" fn(*mut IShellLinkW, Pw, i32) -> Hr,
        set_working_dir: unsafe extern "system" fn(*mut IShellLinkW, Pcw) -> Hr,
        get_args: unsafe extern "system" fn(*mut IShellLinkW, Pw, i32) -> Hr,
        set_args: unsafe extern "system" fn(*mut IShellLinkW, Pcw) -> Hr,
        get_hotkey: unsafe extern "system" fn(*mut IShellLinkW, *mut u16) -> Hr,
        set_hotkey: unsafe extern "system" fn(*mut IShellLinkW, u16) -> Hr,
        get_show_cmd: unsafe extern "system" fn(*mut IShellLinkW, *mut i32) -> Hr,
        set_show_cmd: unsafe extern "system" fn(*mut IShellLinkW, i32) -> Hr,
        get_icon_loc: unsafe extern "system" fn(*mut IShellLinkW, Pw, i32, *mut i32) -> Hr,
        set_icon_loc: unsafe extern "system" fn(*mut IShellLinkW, Pcw, i32) -> Hr,
        set_rel_path: unsafe extern "system" fn(*mut IShellLinkW, Pcw, u32) -> Hr,
        resolve: unsafe extern "system" fn(*mut IShellLinkW, isize, u32) -> Hr,
        set_path: unsafe extern "system" fn(*mut IShellLinkW, Pcw) -> Hr,
    }

    impl IShellLinkW {
        pub unsafe fn set_path(&self, p: Pcw) {
            ((*self.vtbl).set_path)(self as *const _ as *mut _, p);
        }
        pub unsafe fn set_working_dir(&self, p: Pcw) {
            ((*self.vtbl).set_working_dir)(self as *const _ as *mut _, p);
        }
        pub unsafe fn set_description(&self, p: Pcw) {
            ((*self.vtbl).set_description)(self as *const _ as *mut _, p);
        }
        pub unsafe fn set_icon_loc(&self, p: Pcw, i: i32) {
            ((*self.vtbl).set_icon_loc)(self as *const _ as *mut _, p, i);
        }
        pub unsafe fn query(&self, iid: &GUID, out: *mut *mut c_void) -> Hr {
            ((*self.vtbl).query_interface)(self as *const _ as *mut _, iid, out)
        }
        pub unsafe fn release(&self) {
            ((*self.vtbl).release)(self as *const _ as *mut _);
        }
    }

    #[repr(C)]
    pub struct IPersistFile {
        vtbl: *const IPersistFileVtbl,
    }

    #[repr(C)]
    struct IPersistFileVtbl {
        query_interface:
            unsafe extern "system" fn(*mut IPersistFile, *const GUID, *mut *mut c_void) -> Hr,
        add_ref: unsafe extern "system" fn(*mut IPersistFile) -> u32,
        release: unsafe extern "system" fn(*mut IPersistFile) -> u32,
        get_class_id: unsafe extern "system" fn(*mut IPersistFile, *mut GUID) -> Hr,
        is_dirty: unsafe extern "system" fn(*mut IPersistFile) -> Hr,
        load: unsafe extern "system" fn(*mut IPersistFile, Pcw, u32) -> Hr,
        save: unsafe extern "system" fn(*mut IPersistFile, Pcw, i32) -> Hr,
        save_completed: unsafe extern "system" fn(*mut IPersistFile, Pcw) -> Hr,
        get_cur_file: unsafe extern "system" fn(*mut IPersistFile, *mut Pw) -> Hr,
    }

    impl IPersistFile {
        pub unsafe fn save(&self, p: Pcw, remember: i32) -> Hr {
            ((*self.vtbl).save)(self as *const _ as *mut _, p, remember)
        }
        pub unsafe fn release(&self) {
            ((*self.vtbl).release)(self as *const _ as *mut _);
        }
    }
}

#[cfg(windows)]
fn shortcuts(dir: &Path) -> Result<usize, String> {
    use com_link::{IPersistFile, IShellLinkW};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::*;

    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    // {00021401-0000-0000-C000-000000000046} and friends: the C000 is the
    // FIRST pair of data4, not data3 — that layout bug cost 0x80040154.
    let clsid_shell_link =
        GUID { data1: 0x00021401, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    let iid_shell_link_w =
        GUID { data1: 0x000214F9, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    let iid_persist_file =
        GUID { data1: 0x0000010B, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };

    unsafe {
        if CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return Err("CoInitializeEx failed".into());
        }
        let mut obj: *mut core::ffi::c_void = null_mut();
        let hr = CoCreateInstance(
            &clsid_shell_link,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &iid_shell_link_w,
            &mut obj,
        );
        if hr < 0 || obj.is_null() {
            CoUninitialize();
            return Err(format!("CoCreateInstance(ShellLink): 0x{hr:08X}"));
        }
        let link = &mut *(obj as *mut IShellLinkW);

        let gui = wide(&dir.join("opaline-desktop.exe").display().to_string());
        let work = wide(&dir.display().to_string());
        link.set_path(gui.as_ptr());
        link.set_working_dir(work.as_ptr());
        link.set_description(wide("Opaline").as_ptr());
        link.set_icon_loc(gui.as_ptr(), 0);

        let mut pf: *mut core::ffi::c_void = null_mut();
        let hr = link.query(&iid_persist_file, &mut pf);
        if hr < 0 || pf.is_null() {
            link.release();
            CoUninitialize();
            return Err(format!("QueryInterface(IPersistFile): 0x{hr:08X}"));
        }
        let persist = &*(pf as *const IPersistFile);

        let mut made = 0;
        let targets = [
            std::env::var_os("USERPROFILE")
                .map(|p| PathBuf::from(p).join("Desktop").join("Opaline.lnk")),
            std::env::var_os("APPDATA").map(|p| {
                PathBuf::from(p)
                    .join("Microsoft\\Windows\\Start Menu\\Programs\\Opaline")
                    .join("Opaline.lnk")
            }),
        ];
        for t in targets.iter().flatten() {
            if let Some(parent) = t.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let w = wide(&t.display().to_string());
            if persist.save(w.as_ptr(), 1) >= 0 {
                made += 1;
            }
        }
        persist.release();
        link.release();
        CoUninitialize();
        if made == 0 {
            return Err("ни один ярлык не записан".into());
        }
        Ok(made)
    }
}

#[cfg(not(windows))]
fn shortcuts(_dir: &Path) -> Result<usize, String> {
    Ok(0)
}

/// Append the install dir to the USER Path (registry, not setx — the 1024
/// char truncation of setx has eaten real PATHs).
#[cfg(windows)]
fn add_to_path(dir: &Path) -> Result<bool, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::*;

    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    unsafe {
        let mut key: HKEY = null_mut();
        let sub = wide("Environment");
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ | KEY_WRITE, &mut key) != 0 {
            return Err("RegOpenKeyExW(HKCU\\Environment)".into());
        }
        let name = wide("Path");
        let mut ty = 0u32;
        let mut len = 0u32;
        RegQueryValueExW(key, name.as_ptr(), null_mut(), &mut ty, null_mut(), &mut len);
        let mut buf = vec![0u8; len.max(2) as usize];
        let existing = if len > 0 {
            RegQueryValueExW(key, name.as_ptr(), null_mut(), &mut ty, buf.as_mut_ptr(), &mut len);
            let n = len as usize / 2;
            String::from_utf16_lossy(std::slice::from_raw_parts(buf.as_ptr() as *const u16, n))
                .trim_end_matches('\0')
                .to_string()
        } else {
            String::new()
        };
        let dir_s = dir.display().to_string();
        let present = existing
            .split(';')
            .any(|p| p.trim().eq_ignore_ascii_case(&dir_s));
        if present {
            RegCloseKey(key);
            return Ok(false);
        }
        let joined = if existing.is_empty() {
            dir_s
        } else {
            format!("{existing};{dir_s}")
        };
        let data = wide(&joined);
        let st = RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_EXPAND_SZ,
            data.as_ptr() as *const u8,
            (data.len() * 2) as u32,
        );
        RegCloseKey(key);
        if st != 0 {
            return Err(format!("RegSetValueExW: {st}"));
        }
        // The registry write alone reaches nobody: running processes read
        // their environment at CREATE time, and Explorer — the parent of
        // every future terminal — refreshes only on this broadcast.
        // Without it opaline is invisible until logoff, which read to the
        // user as a broken install. Timeout-bounded so a hung shell window
        // cannot hang the installer.
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
            };
            let param = wide("Environment");
            let mut result: usize = 0;
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                param.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                2000,
                &mut result,
            );
        }
        Ok(true)
    }
}

#[cfg(not(windows))]
fn add_to_path(_dir: &Path) -> Result<bool, String> {
    Ok(false)
}
