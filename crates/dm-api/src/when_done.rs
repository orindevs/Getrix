//! Backend policy for user-configured actions after a queue drains.
//!
//! This module does not expose actions over the loopback protocol. The
//! application shell is responsible for accepting settings only from its UI
//! and connecting the policy to queue activity and countdown events.
use crate::when_done_setting::WhenDone;
use std::time::Duration;

impl WhenDone {
    fn delay(&self) -> Option<Duration> {
        match self {
            Self::None => None,
            Self::Sleep
            | Self::Hibernate
            | Self::Shutdown
            | Self::QuitApp
            | Self::RunCommand { .. } => Some(Duration::from_secs(30)),
        }
    }
}

/// Executes an action. The shell provides a graceful-quit implementation.
pub trait Executor {
    /// Execute the configured action without adding download-derived arguments.
    fn execute(&self, action: &WhenDone) -> Result<(), String>;
}

/// A countdown update or a ready-to-execute action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountdownEvent {
    /// Countdown has started or advanced.
    Remaining(u64),
    /// Countdown was cancelled.
    Cancelled,
    /// Deadline reached. The caller must revalidate the idle condition before execution.
    Ready(WhenDone),
}

/// In-memory countdown driven by a monotonic elapsed-time clock supplied by
/// the caller. It is one-shot: after abort or completion it must observe a new
/// active queue before it can arm again.
#[derive(Debug, Default)]
pub struct Countdown {
    seen_work: bool,
    armed: Option<(Duration, WhenDone, u64)>,
}

impl Countdown {
    /// Cancel the current countdown and disarm until new work is observed.
    pub fn cancel(&mut self) -> Option<CountdownEvent> {
        self.seen_work = false;
        self.armed.take().map(|_| CountdownEvent::Cancelled)
    }

    /// Disarm only an already-running countdown, retaining an observation of
    /// active work if no countdown has started yet.
    pub fn setting_changed(&mut self) -> Option<CountdownEvent> {
        if self.armed.is_some() {
            self.cancel()
        } else {
            None
        }
    }

    /// Advance with a monotonic timestamp and a complete, fail-closed queue
    /// observation. `busy` includes queued and active downloads.
    pub fn tick(
        &mut self,
        now: Duration,
        busy: bool,
        setting: &WhenDone,
    ) -> Option<CountdownEvent> {
        if busy {
            self.seen_work = true;
            return self.armed.take().map(|_| CountdownEvent::Cancelled);
        }
        if let Some((deadline, action, last)) = &mut self.armed {
            if action != setting {
                self.seen_work = false;
                self.armed = None;
                return Some(CountdownEvent::Cancelled);
            }
            if now >= *deadline {
                let action = action.clone();
                self.armed = None;
                self.seen_work = false;
                return Some(CountdownEvent::Ready(action));
            }
            let remain = deadline.saturating_sub(now).as_secs()
                + u64::from(deadline.saturating_sub(now).subsec_nanos() > 0);
            if *last != remain {
                *last = remain;
                return Some(CountdownEvent::Remaining(remain));
            }
            return None;
        }
        if self.seen_work {
            self.seen_work = false;
            if let Some(delay) = setting.delay() {
                let seconds = delay.as_secs();
                self.armed = Some((now.saturating_add(delay), setting.clone(), seconds));
                return Some(CountdownEvent::Remaining(seconds));
            }
        }
        None
    }
}

/// Target platform for a power-action invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux systemd.
    Linux,
    /// Windows system utilities.
    Windows,
    /// macOS, where power actions are unsupported.
    MacOs,
    /// Other platforms, where power actions are unsupported.
    Other,
}

/// An executable and its exact, independently passed arguments.
#[derive(Debug, PartialEq, Eq)]
struct Invocation {
    program: std::path::PathBuf,
    args: Vec<String>,
}

fn invocation(platform: Platform, action: &WhenDone) -> Result<Option<Invocation>, &'static str> {
    let (program, args): (std::path::PathBuf, Vec<String>) = match (platform, action) {
        (_, WhenDone::None | WhenDone::QuitApp) => return Ok(None),
        (_, WhenDone::RunCommand { program, args }) => (program.clone(), args.clone()),
        (Platform::Linux, WhenDone::Sleep) => ("/usr/bin/systemctl".into(), vec!["suspend".into()]),
        (Platform::Linux, WhenDone::Hibernate) => {
            ("/usr/bin/systemctl".into(), vec!["hibernate".into()])
        }
        (Platform::Linux, WhenDone::Shutdown) => {
            ("/usr/bin/systemctl".into(), vec!["poweroff".into()])
        }
        (Platform::Windows, WhenDone::Shutdown) => (
            "shutdown.exe".into(),
            vec!["/s".into(), "/t".into(), "0".into()],
        ),
        (Platform::Windows, WhenDone::Hibernate) => ("shutdown.exe".into(), vec!["/h".into()]),
        // SetSuspendState is not a Rundll32 entry point. Its signature differs,
        // so invoking it through rundll32 can hibernate or alter wake behavior.
        (Platform::Windows, WhenDone::Sleep) => {
            return Err(
                "Windows sleep unsupported: rundll32 SetSuspendState has an incompatible signature",
            )
        }
        (Platform::MacOs | Platform::Other, _) => return Err("power action unsupported"),
    };
    #[cfg(target_os = "windows")]
    let program = if platform == Platform::Windows
        && matches!(
            action,
            WhenDone::Sleep | WhenDone::Hibernate | WhenDone::Shutdown
        ) {
        let root = std::env::var_os("SystemRoot").ok_or("SystemRoot is missing")?;
        let root = std::path::PathBuf::from(root);
        if !root.is_absolute() {
            return Err("SystemRoot is not absolute");
        }
        root.join("System32").join(program)
    } else {
        program
    };
    Ok(Some(Invocation { program, args }))
}

/// Process creation boundary, for tests that must never perform power actions.
trait ProcessSpawner {
    fn spawn(&self, invocation: &Invocation) -> Result<(), String>;
}

/// Spawns a process without invoking a shell.
pub struct SystemSpawner;
impl ProcessSpawner for SystemSpawner {
    fn spawn(&self, invocation: &Invocation) -> Result<(), String> {
        let mut child = std::process::Command::new(&invocation.program)
            .args(&invocation.args)
            .spawn()
            .map_err(|e| format!("failed to start when-done action: {e}"))?;
        let _ = std::thread::Builder::new()
            .name("when-done-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }
}

/// Platform executor with a caller-provided graceful quit callback.
pub struct SystemExecutor<S, Q> {
    platform: Platform,
    spawner: S,
    quit: Q,
    sleep: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
}

/// Start a potentially blocking native call away from the queue lock; report
/// errors asynchronously. Dispatch linearizes when this worker is started.
#[cfg(target_os = "windows")]
fn spawn_native_sleep(
    operation: impl FnOnce() -> Result<(), String> + Send + 'static,
    report_error: std::sync::Arc<dyn Fn(String) + Send + Sync>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("when-done-sleep".into())
        .spawn(move || {
            if let Err(error) = operation() {
                report_error(error);
            }
        })
        .map(|_| ())
        .map_err(|e| format!("failed to start sleep worker: {e}"))
}

#[cfg(target_os = "windows")]
fn request_sleep_with(
    call: impl FnOnce(bool, bool, bool) -> Result<(), String>,
) -> Result<(), String> {
    // Sleep, do not force, and keep wake events enabled.
    call(false, false, false)
}

#[cfg(target_os = "windows")]
fn native_windows_sleep() -> Result<(), String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID,
    };
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, ImpersonateSelf, LookupPrivilegeValueW, RevertToSelf,
        SecurityImpersonation, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    struct Impersonation;
    impl Drop for Impersonation {
        fn drop(&mut self) {
            // SAFETY: This guard is created only after this worker successfully
            // impersonates itself; it drops on the same worker thread.
            unsafe {
                RevertToSelf();
            }
        }
    }
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: The handle is returned by OpenThreadToken and owned by
            // this guard, which closes it exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let fail = |operation: &str| {
        format!(
            "Windows sleep {operation} failed: {}",
            std::io::Error::last_os_error()
        )
    };
    // SAFETY: No pointers are passed; this affects only the current worker.
    if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
        return Err(fail("impersonation"));
    }
    let _impersonation = Impersonation;
    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: `raw_token` is a valid writable handle slot. The thread pseudo-
    // handle is used only by this call; OpenThreadToken returns an owned handle.
    if unsafe {
        OpenThreadToken(
            GetCurrentThread(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            1,
            &mut raw_token,
        )
    } == 0
    {
        return Err(fail("open thread token"));
    }
    let token = Token(raw_token);
    let mut luid = LUID::default();
    // SAFETY: The privilege name is a static NUL-terminated Windows string;
    // the null system name selects this machine and `luid` is writable.
    if unsafe { LookupPrivilegeValueW(std::ptr::null(), SE_SHUTDOWN_NAME, &mut luid) } == 0 {
        return Err(fail("lookup privilege"));
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: token is an open token handle; privileges points to one valid
    // fixed-size entry. No previous-state or return-length buffer is requested.
    if unsafe {
        AdjustTokenPrivileges(
            token.0,
            0,
            &privileges,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(fail("enable privilege"));
    }
    // SAFETY: Reads the calling thread's last-error value immediately after
    // AdjustTokenPrivileges; success can still mean privilege not assigned.
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err("Windows sleep failed: shutdown privilege not assigned".into());
    }
    request_sleep_with(|hibernate, force, disable_wake| {
        // SAFETY: This typed API accepts three BOOLEANs and no pointers. It may
        // block until wake; this worker is outside the manager's queue lock.
        if unsafe {
            windows_sys::Win32::System::Power::SetSuspendState(hibernate, force, disable_wake)
        } {
            Ok(())
        } else {
            Err(fail("SetSuspendState"))
        }
    })
}

impl<Q> SystemExecutor<SystemSpawner, Q> {
    /// Construct a system executor for this build's operating system.
    pub fn new(quit: Q) -> Self {
        Self::with_error_handler(quit, |_| {})
    }

    /// Construct an executor that reports asynchronous native-sleep errors.
    pub fn with_error_handler(
        quit: Q,
        report_error: impl Fn(String) + Send + Sync + 'static,
    ) -> Self {
        let platform = if cfg!(target_os = "linux") {
            Platform::Linux
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Other
        };
        let report_error: std::sync::Arc<dyn Fn(String) + Send + Sync> =
            std::sync::Arc::new(report_error);
        let sleep = std::sync::Arc::new(move || {
            #[cfg(target_os = "windows")]
            {
                spawn_native_sleep(native_windows_sleep, report_error.clone())
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = &report_error;
                Err("Windows sleep is unavailable on this platform".into())
            }
        });
        Self {
            platform,
            spawner: SystemSpawner,
            quit,
            sleep,
        }
    }
}

impl<S: ProcessSpawner, Q: Fn() -> Result<(), String>> Executor for SystemExecutor<S, Q> {
    fn execute(&self, action: &WhenDone) -> Result<(), String> {
        if *action == WhenDone::QuitApp {
            return (self.quit)();
        }
        if self.platform == Platform::Windows && *action == WhenDone::Sleep {
            return (self.sleep)();
        }
        match invocation(self.platform, action).map_err(str::to_owned)? {
            Some(command) => self.spawner.spawn(&command),
            None => Ok(()),
        }
    }
}
