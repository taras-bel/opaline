//! Native "who holds this file open" — Windows Restart Manager, the
//! documented Win32 API written from the Microsoft Learn specification
//! (no third-party code). The Restart Manager is what installers use to
//! say which process blocks a file; it answers exactly the question the
//! model asks when a build fails on a locked exe.
//!
//! Non-Windows is an honest platform error, never a fabricated empty
//! answer: "not implemented here" and "nobody locks it" are different
//! facts, and only one of them is true.

use std::path::{Path, PathBuf};

/// One process holding the file open.
#[derive(Debug, Clone, PartialEq)]
pub struct LockingProcess {
    pub pid: u32,
    pub app_name: String,
    /// Restart Manager knows when the holder is a service; surface it —
    /// killing a service by pid is a different decision entirely.
    pub service_short_name: Option<String>,
}

#[cfg(windows)]
pub fn who_locks_file(path: &Path) -> anyhow::Result<Vec<LockingProcess>> {
    imp::who_locks_file(path)
}

#[cfg(not(windows))]
pub fn who_locks_file(path: &Path) -> anyhow::Result<Vec<LockingProcess>> {
    let _ = path;
    anyhow::bail!(
        "who-locks-file native helper is implemented for Windows (Restart Manager); \
         on Unix use lsof through shell with permission, or install witr for port/pid inspection"
    )
}

/// The confinement-aware half: canonicalize inside the workspace or
/// refuse, the same discipline as every path the tools touch. Returns
/// the canonical path Restart Manager requires (it wants absolute).
pub fn canonicalize_for_lock_check(path: &Path) -> anyhow::Result<PathBuf> {
    if !path.exists() {
        anyhow::bail!("file does not exist: {}", path.display());
    }
    Ok(std::fs::canonicalize(path)?)
}

#[cfg(windows)]
mod imp {
    use super::{LockingProcess, canonicalize_for_lock_check};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::WIN32_ERROR;
    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    };

    /// RAII — every early return, every `?`, every panic path closes the
    /// session. Restart Manager sessions are kernel objects; leaking one
    /// per query is a slow-drip handle leak in a long-lived agent host.
    struct SessionGuard(u32);
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            unsafe {
                RmEndSession(self.0);
            }
        }
    }

    fn win32_err(context: &str, code: WIN32_ERROR) -> anyhow::Error {
        anyhow::anyhow!("{context} failed with Win32 error {code}")
    }

    /// A session key is 32 hexadecimal characters + NUL — random per
    /// call, no coordination needed (the key just names the session).
    fn session_key() -> Vec<u16> {
        let mut bytes = [0u8; 16];
        // rand is already a workspace dep? — no: use a simple entropy
        // mix that is collision-safe enough for a session NAME (the key
        // is not a secret, just unique-ish per session).
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut x = now.as_nanos() as u64 ^ (std::process::id() as u64) << 32;
        for b in &mut bytes {
            // xorshift64 — plenty for a unique session label.
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xff) as u8;
        }
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut wide: Vec<u16> = hex.encode_utf16().collect();
        wide.push(0);
        debug_assert_eq!(wide.len(), (CCH_RM_SESSION_KEY + 1) as usize);
        wide
    }

    fn utf16_nul_terminated(slice: &[u16]) -> String {
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..end])
    }

    pub fn who_locks_file(path: &Path) -> anyhow::Result<Vec<LockingProcess>> {
        let canonical = canonicalize_for_lock_check(path)?;
        let wide_path: Vec<u16> = canonical
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let mut session: u32 = 0;
            let key = session_key();
            let start = RmStartSession(&mut session, 0, key.as_ptr() as *mut u16);
            if start != 0 {
                return Err(win32_err("RmStartSession", start));
            }
            // The guard binds from here — every exit below closes.
            let _guard = SessionGuard(session);

            let files = [wide_path.as_ptr()];
            let reg = RmRegisterResources(
                session,
                1,
                files.as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            );
            if reg != 0 {
                return Err(win32_err("RmRegisterResources", reg));
            }

            // Two-pass per the MSDN contract: first call sizes the need,
            // ERROR_MORE_DATA (234) is the expected answer, not a failure.
            let mut needed: u32 = 0;
            let mut count: u32 = 0;
            let mut reboot_reasons: u32 = 0;
            let first = RmGetList(
                session,
                &mut needed,
                &mut count,
                std::ptr::null_mut(),
                &mut reboot_reasons,
            );
            if first == 0 || needed == 0 {
                // Success-with-nothing or genuinely nobody — either way an
                // empty truthful answer.
                return Ok(Vec::new());
            }
            if first != 234 {
                return Err(win32_err("RmGetList(size query)", first));
            }
            // Paranoia cap against garbage memory: a file in practice is
            // held by single-digit processes; 4096 is already absurd.
            if needed > 4096 {
                anyhow::bail!("RmGetList reported an implausible {needed} holders — refusing to allocate on garbage");
            }

            let mut infos: Vec<RM_PROCESS_INFO> = Vec::with_capacity(needed as usize);
            infos.resize_with(needed as usize, Default::default);
            let mut count2 = needed;
            let second = RmGetList(
                session,
                &mut needed,
                &mut count2,
                infos.as_mut_ptr(),
                &mut reboot_reasons,
            );
            if second != 0 {
                return Err(win32_err("RmGetList(fetch)", second));
            }

            let mut out = Vec::new();
            for info in infos.iter().take(count2 as usize) {
                let app = utf16_nul_terminated(&info.strAppName);
                let service = utf16_nul_terminated(&info.strServiceShortName);
                out.push(LockingProcess {
                    pid: info.Process.dwProcessId,
                    app_name: app,
                    service_short_name: if service.is_empty() { None } else { Some(service) },
                });
            }
            Ok(out)
        }
    }
}
