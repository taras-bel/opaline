//! O8-09 slice 3 pins — the Restart Manager wrapper against a REAL
//! exclusive lock held by a real separate process. No skips, no mocks:
//! the helper IS this test binary re-invoked, holding the file with
//! dwShareMode=0 and signalling readiness through its stdout pipe.

#![cfg(windows)]

use std::io::{BufRead, Write as _};
use std::time::{Duration, Instant};

/// The lock-holder fixture. Re-invoked with the env var set, it opens
/// the file at OPALINE_LOCK_TARGET with an EXCLUSIVE Windows handle,
/// prints LOCKED, then waits for stdin EOF — the parent controls its
/// lifetime by holding or dropping the pipe.
#[test]
fn zz_fixture_lock_holder() {
    let Ok(target) = std::env::var("OPALINE_LOCK_TARGET") else {
        return;
    };
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING,
    };

    let wide: Vec<u16> = std::ffi::OsStr::new(&target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // GENERIC_READ | GENERIC_WRITE = 0x80000000 | 0x40000000; share 0 —
    // nobody else gets in. THIS is the lock the test measures.
    let handle: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x80000000 | 0x40000000,
            0, // dwShareMode = 0 — exclusive, the whole point
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == -1isize as HANDLE {
        eprintln!("fixture could not lock the file");
        std::process::exit(2);
    }
    let _ = FILE_SHARE_READ; // documentation anchor: we deliberately do NOT share
    // libtest CAPTURES println! — the readiness byte must bypass the
    // capture layer entirely, so it is written straight to the fd-level
    // stdout handle rather than through the print macro machinery.
    {
        use std::io::Write as _;
        let mut raw = std::io::stdout();
        let _ = raw.write_all(b"LOCKED
");
        let _ = raw.flush();
    }
    // Wait for stdin EOF — the parent's way of saying "release".
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        if line.is_err() {
            break;
        }
    }
    // handle closes with process exit — the file is free again.
    std::process::exit(0);
}

fn spawn_lock_holder(target: &std::path::Path) -> std::process::Child {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.arg("zz_fixture_lock_holder")
        .arg("--exact")
        .arg("--test-threads=1")
        .env("OPALINE_LOCK_TARGET", target.as_os_str())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    cmd.spawn().expect("lock holder spawns")
}

#[test]
fn real_exclusive_lock_is_attributed_and_release_is_seen() {
    use opaline_tools::who_locks::who_locks_file;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("locked.bin");
    std::fs::write(&target, b"payload").unwrap();

    let mut holder = spawn_lock_holder(&target);
    let holder_pid = holder.id();

    // Wait for the LOCKED signal with a deadline — never trust a child
    // to be ready just because spawn returned.
    // Scan ALL pipe output for the signal: the re-invoked binary is a
    // libtest harness, so its banner lines precede the fixture payload —
    // the first line is never the signal.
    let stdout = holder.stdout.take().expect("piped");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut reader = std::io::BufReader::new(stdout);
        let mut buf = String::new();
        let mut chunk = [0u8; 512];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    let _ = tx.send(buf.clone());
                }
            }
        }
    });
    let deadline = Instant::now();
    let mut locked = false;
    while deadline.elapsed() < Duration::from_secs(10) {
        if let Ok(sofar) = rx.try_recv() {
            if sofar.contains("LOCKED") {
                locked = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(locked, "the holder signalled LOCKED within the deadline");

    // THE pin: Restart Manager attributes the lock to the helper's pid.
    let holders = who_locks_file(&target).expect("the query answers");
    assert!(
        holders.iter().any(|h| h.pid == holder_pid),
        "holder pid {holder_pid} appears in the answer: {holders:?}"
    );
    assert!(
        holders.iter().all(|h| !h.app_name.is_empty()),
        "app names are decoded, not garbage: {holders:?}"
    );

    // Release: close stdin, helper exits, the file is free — and the
    // second query proves the empty answer is a REAL empty answer.
    drop(holder.stdin.take());
    let _ = holder.wait();
    let deadline = Instant::now();
    loop {
        let after = who_locks_file(&target).expect("second query answers");
        if after.is_empty() {
            return; // the full pin: lock seen, release seen
        }
        if deadline.elapsed() > Duration::from_secs(5) {
            panic!("file still locked after the holder exited: {after:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn nonexistent_file_is_an_error_not_a_fabricated_empty_answer() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("never-existed.bin");
    let result = opaline_tools::who_locks::who_locks_file(&missing);
    assert!(result.is_err(), "a nonexistent file cannot be lock-checked");
    assert!(
        result.unwrap_err().to_string().contains("does not exist"),
        "the error names the cause"
    );
}
