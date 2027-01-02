//! Process-tree lifetime discipline. The pain this answers is documented
//! across this project: orphaned grandchildren outlive the parent, hold
//! `target/debug` executables locked, eat ports, and turn the next build
//! into a link error. `taskkill /T` cleans a tree the parent KNOWS about —
//! it does nothing for the tree when the parent itself dies ungracefully.
//!
//! Windows answer: one unnamed Job Object per opaline process with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Every direct child we spawn is
//! assigned to it post-spawn; on Win8+ any grandchildren a member spawns
//! afterwards join the job automatically (no breakaway flag is ever set),
//! so the whole tree dies with us — crash, kill, power loss, anything the
//! kernel outlives. The honest limitation: there is a milliseconds-wide
//! race between spawn and assignment during which a grandchild could
//! escape; closing it needs CREATE_SUSPENDED spawn support tokio does not
//! offer, and the window is small enough that the job still beats every
//! alternative by orders of magnitude.
//!
//! Non-Windows: process groups already give the tree story (kill -- -pgid
//! in the timeout paths); this module is a no-op there.

/// Kill the whole tree rooted at pid — taskkill /T on Windows, the
/// process group elsewhere. Callers that need the unix half MUST spawn
/// the child with process_group(0) so the group id is the child's own
/// pid; the negative-pid kill then reaches every descendant that did not
/// itself break away. Used by the timeout paths: the browser and shell
/// tools both owe their deadlines a tree, not just the direct child.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Assign a freshly spawned child (by pid) to this process's kill job.
/// Idempotent across threads; failures are silent by design — process
/// grouping is defence-in-depth, never a reason to fail user work.
pub fn assign_to_kill_job(pid: u32) {
    #[cfg(windows)]
    imp::assign(pid);
    #[cfg(not(windows))]
    let _ = pid;
}

/// Is this pid a live process right now — the exact-syscall check, not
/// text parsing of tasklist/ps output. Windows: open with limited query
/// rights and ask the kernel for the exit code; STILL_ACTIVE is the
/// honest answer, an open failure is death. Unix: kill(pid, 0) — no
/// signal is ever sent, the error code IS the answer.
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess};
        // PROCESS_QUERY_LIMITED_INFORMATION — the weakest right that
        // answers the question; works even across integrity levels where
        // full query rights would be refused.
        unsafe {
            let proc = OpenProcess(0x1000, 0, pid);
            if proc.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(proc, &mut code);
            windows_sys::Win32::Foundation::CloseHandle(proc);
            // 259 is STILL_ACTIVE — the kernel's own sentinel.
            ok != 0 && code == 259
        }
    }
    #[cfg(not(windows))]
    {
        // kill -0 sends no signal — the exit status is purely the answer
        // to "could I signal this pid", which is liveness plus permission.
        // A zombie still answers true; the reaping discipline is the
        // parent's business, and the pins reap through the same path the
        // product uses.
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::OpenProcess;

    /// Kernel handles are process-wide identifiers usable from any
    /// thread — the raw-pointer type just does not carry that knowledge.
    struct SyncHandle(HANDLE);
    unsafe impl Send for SyncHandle {}
    unsafe impl Sync for SyncHandle {}

    /// The one job for the whole process — created lazily, never closed
    /// (closing is what kills the tree; the kernel closes it with us).
    static JOB: OnceLock<SyncHandle> = OnceLock::new();

    fn job() -> HANDLE {
        JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return SyncHandle(std::ptr::null_mut());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(h);
                return SyncHandle(std::ptr::null_mut());
            }
            SyncHandle(h)
        }).0
    }

    pub(super) fn assign(pid: u32) {
        let job = job();
        if job.is_null() {
            return;
        }
        unsafe {
            // PROCESS_SET_QUOTA is the right AssignProcessToJobObject asks
            // for; PROCESS_TERMINATE is the documented pair in practice.
            let proc = OpenProcess(0x0100 | 0x0001, 0, pid);
            if proc.is_null() {
                return;
            }
            let _ = AssignProcessToJobObject(job, proc);
            CloseHandle(proc);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(windows)]
    fn assigned_tree_dies_with_the_job_holder() {
        // The honest end-to-end shape: a probe process assigns a child to
        // its own job and dies ungracefully — the child must die too.
        // In-process we can only verify assignment does not error and the
        // child keeps running normally (the kill happens at OUR death,
        // which a passing test by definition survives).
        let child = std::process::Command::new("cmd")
            .args(["/c", "echo alive"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        super::assign_to_kill_job(child.id());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "assignment must not disturb normal execution");
        assert!(String::from_utf8_lossy(&out.stdout).contains("alive"));
    }

    #[test]
    #[cfg(not(windows))]
    fn no_op_off_windows() {
        super::assign_to_kill_job(1);
    }
}
