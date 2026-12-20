//! Process spawning primitives shared by probe and Delegate runs:
//! scrubbed environment (docs/06 principle 2), process groups on Unix
//! so pause/cancel can signal the whole tree (yt-dlp + ffmpeg child).

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Build a command with a scrubbed environment: only the variables a
/// yt-dlp/ffmpeg child actually needs are inherited (PATH for the
/// shebang/env lookup, HOME for config, platform essentials).
/// `extra_env` carries explicit per-job additions (tests use it for
/// fake-binary mode switches; production callers leave it empty).
pub fn scrubbed_command(binary: &Path, extra_env: &[(String, String)]) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "windir",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        // Windows essentials yt-dlp (PyInstaller) and deno need to
        // resolve home/cache/config dirs: without LOCALAPPDATA/APPDATA
        // deno cannot place its cache and YouTube challenge solving
        // fails; COMSPEC/PATHEXT/SystemDrive are assumed by Windows
        // process creation and shell-outs inside the tools.
        "APPDATA",
        "LOCALAPPDATA",
        "SystemDrive",
        "COMSPEC",
        "PATHEXT",
        "ProgramData",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
    ] {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    #[cfg(unix)]
    set_process_group(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: Getrix is a GUI app; without this each
        // yt-dlp/deno/ffmpeg spawn gets its own visible console
        // window (and console-close events can kill the child).
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Put the child in its own process group/session so the whole tree
/// (yt-dlp and any ffmpeg it spawns) can be signalled with `kill(-pid)`.
/// Without this, pause/cancel would orphan grandchildren (docs/06 §6).
#[cfg(unix)]
fn set_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid() is async-signal-safe and touches no Rust state.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Signal the child's whole process tree.
///
/// Unix: signals the process group (`-pid`). Graceful = SIGINT (yt-dlp
/// treats it as a clean interrupt), force = SIGKILL.
/// Windows: std `Child::kill` (TerminateProcess) — yt-dlp itself dies,
/// but a spawned ffmpeg grandchild may be orphaned; Job Objects are
/// the documented follow-up (see pre-Phase-5 audit / docs/06 §6).
pub fn signal_tree(child: &Child, force: bool) {
    #[cfg(unix)]
    {
        let sig = if force { libc::SIGKILL } else { libc::SIGINT };
        // Negative pid = whole process group. If the group is gone the
        // process already exited; the error is expected and ignored.
        unsafe {
            libc::kill(-(child.id() as i32), sig);
        }
    }
    #[cfg(not(unix))]
    {
        // Best effort: terminate the direct child. `signal_tree` takes
        // &Child (shared), so use the pid via a fresh kill; std's
        // Child::kill needs &mut. On Windows fall back to taskkill.
        signal_tree_fallback(child.id(), force);
    }
}

/// Non-Unix fallback used by `signal_tree` (Windows: `taskkill`).
/// The executable is resolved from `%SystemRoot%\System32` — never
/// PATH/cwd, where a planted `taskkill.exe` could run instead (C7) —
/// and the force path passes `/F`, without which console children
/// (yt-dlp/ffmpeg) can ignore the close message indefinitely.
/// Job Objects remain the documented complete fix.
#[cfg(not(unix))]
fn signal_tree_fallback(pid: u32, force: bool) {
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let taskkill = system_root.join("System32").join("taskkill.exe");
    let mut cmd = Command::new(taskkill);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.args(["/PID", &pid.to_string(), "/T"]);
    if force {
        cmd.arg("/F");
    }
    let _ = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Whether a pid currently exists (Unix `kill(pid, 0)`; used by tests
/// and orphan checks).
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill with signal 0 only probes existence/permissions.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Command argument helper: keeps `AsRef<OsStr>` call sites tidy.
pub fn arg(value: impl AsRef<OsStr>) -> std::ffi::OsString {
    value.as_ref().to_os_string()
}
