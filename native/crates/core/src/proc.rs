//! Child-process helpers shared by the FFmpeg runner, yt-dlp fetch and tool downloader.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, Weak};

pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Like `Command::output`, but keeps the child's kill-on-close job alive while collecting pipes.
pub(crate) trait JobOutput {
    fn job_output(&mut self) -> std::io::Result<std::process::Output>;
}

impl JobOutput for Command {
    fn job_output(&mut self) -> std::io::Result<std::process::Output> {
        let scope = current_scope();
        if scope
            .as_ref()
            .is_some_and(|scope| scope.state.closed.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
        let mut child = self
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let _job = JobGuard::attach(&child);
        if cfg!(windows) && _job.is_none() && scope.is_some() {
            // A short-lived probe can already be done by the time we attempt assignment.
            if child.try_wait()?.is_none() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::other("Could not assign FFmpeg to its job"));
            }
        }
        child.wait_with_output()
    }
}

/// A `Command` that never flashes a console window.
pub(crate) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// A `Command` that never flashes a console window and starts at below-normal CPU priority.
pub(crate) fn hidden_command_below_normal(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::BELOW_NORMAL_PRIORITY_CLASS;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    command
}

/// One Windows job object. The handle closes when the last owner drops it.
struct JobHandle {
    #[cfg(windows)]
    raw: *mut std::ffi::c_void,
}

// The handle is only used through thread-safe kernel calls.
unsafe impl Send for JobHandle {}
unsafe impl Sync for JobHandle {}

impl Drop for JobHandle {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            if !self.raw.is_null() {
                CloseHandle(self.raw);
            }
        }
    }
}

thread_local! {
    /// The process scope of the background job running on this thread, if any.
    static CURRENT_SCOPE: RefCell<Option<ProcScope>> = const { RefCell::new(None) };
}

/// The processes one background job started. A job's worker enters its scope on its own thread
/// (see [`ScopeGuard`]); every child it starts is registered here, so a bounded close ends only
/// that job's children. Each child sits in its own Job Object, so a stale or reused PID is never
/// touched: the handle identifies the job, not a number Windows may reuse.
#[derive(Clone, Default)]
pub struct ProcScope {
    state: Arc<ScopeState>,
}

#[derive(Default)]
struct ScopeState {
    jobs: Mutex<Vec<Weak<JobHandle>>>,
    /// Set by `terminate`. A job that starts after that is ended at once, so a worker that
    /// keeps running cannot start new processes outside the kill.
    closed: std::sync::atomic::AtomicBool,
}

impl ProcScope {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes this scope the current one on the calling thread until the guard drops. Threads that
    /// the job starts itself (for example `thread::scope` workers) must enter the scope too.
    pub fn enter(&self) -> ScopeGuard {
        let previous = CURRENT_SCOPE.with(|current| current.replace(Some(self.clone())));
        ScopeGuard { previous }
    }

    /// Ends every process this scope started and returns how many jobs were terminated. Children
    /// that already exited are no-ops. Other scopes, and processes BornCut did not start, are
    /// not affected.
    pub fn terminate(&self) -> usize {
        self.state
            .closed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let jobs: Vec<Arc<JobHandle>> = {
            let mut registered = self.lock();
            registered.retain(|job| job.strong_count() > 0);
            registered.iter().filter_map(Weak::upgrade).collect()
        };
        for job in &jobs {
            terminate_job(job);
        }
        jobs.len()
    }

    fn register(&self, job: &Arc<JobHandle>) {
        let mut registered = self.lock();
        registered.retain(|job| job.strong_count() > 0);
        registered.push(Arc::downgrade(job));
        if self.state.closed.load(std::sync::atomic::Ordering::SeqCst) {
            terminate_job(job);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Weak<JobHandle>>> {
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// Restores the previous scope of the thread when dropped.
pub struct ScopeGuard {
    previous: Option<ProcScope>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_SCOPE.with(|current| *current.borrow_mut() = previous);
    }
}

/// The scope of the background job running on this thread, for threads it spawns.
pub(crate) fn current_scope() -> Option<ProcScope> {
    CURRENT_SCOPE.with(|current| current.borrow().clone())
}

fn terminate_job(job: &JobHandle) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        TerminateJobObject(job.raw, 1);
    }
    #[cfg(not(windows))]
    let _ = job;
}

/// A Windows job object: terminating it stops the child and everything the child started
/// (yt-dlp spawns FFmpeg for MP3 conversion; FFmpeg itself is a single process).
pub(crate) struct JobGuard {
    job: Arc<JobHandle>,
}

impl JobGuard {
    /// Starts a process inside its job before it can start children of its own.
    #[cfg(windows)]
    pub(crate) fn spawn(
        command: &mut Command,
        below_normal: bool,
    ) -> std::io::Result<(Child, Self)> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, CREATE_SUSPENDED,
        };

        let priority = if below_normal {
            BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | priority)
            .spawn()?;
        let job = Self::attach(&child);
        if let Some(job) = job
            && resume_initial_thread(child.id())
        {
            return Ok((child, job));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(std::io::Error::other(
            "Could not start process inside its job",
        ))
    }

    /// Puts `child` into a new job object and registers it with the current job scope. Returns
    /// `None` when the OS refuses (the caller still has `Child::kill`).
    pub(crate) fn attach(child: &Child) -> Option<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return None;
            }
            // KILL_ON_JOB_CLOSE: if this process dies for any reason (crash, Task Manager, normal
            // exit after the last handle closes), Windows terminates the child with it.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = unsafe {
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                unsafe {
                    CloseHandle(raw);
                }
                return None;
            }
            use std::os::windows::io::AsRawHandle;
            let assigned = unsafe { AssignProcessToJobObject(raw, child.as_raw_handle()) };
            if assigned == 0 {
                unsafe {
                    CloseHandle(raw);
                }
                return None;
            }
            let job = Arc::new(JobHandle { raw });
            if let Some(scope) = current_scope() {
                scope.register(&job);
            }
            Some(Self { job })
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            None
        }
    }

    /// Kills the child and every process it started.
    pub(crate) fn terminate(&self) {
        terminate_job(&self.job);
    }
}

#[cfg(windows)]
fn resume_initial_thread(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    // CREATE_SUSPENDED guarantees this process has only its initial thread.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut has_entry = Thread32First(snapshot, &mut entry) != 0;
        let mut resumed = false;
        while has_entry {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    resumed = ResumeThread(thread) == 1;
                    CloseHandle(thread);
                }
                break;
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            has_entry = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        resumed
    }
}

/// Kills a child on a background thread when `cancel` flips. The watcher stops once `done`
/// becomes true; callers join it before reading the exit status.
pub(crate) struct CancelWatcher {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CancelWatcher {
    pub(crate) fn spawn(
        child: &std::sync::Arc<std::sync::Mutex<Child>>,
        job: Option<std::sync::Arc<JobGuard>>,
        cancel: crate::CancelFlag,
    ) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&stop);
        let child = std::sync::Arc::clone(child);
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                if cancel.is_cancelled() {
                    if let Some(job) = &job {
                        job.terminate();
                    }
                    let mut guard = child.lock().unwrap_or_else(|error| error.into_inner());
                    let _ = guard.kill();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn finish(mut self) {
        use std::sync::atomic::Ordering;
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use std::process::Stdio;

    #[cfg(windows)]
    fn long_ping() -> Child {
        hidden_command("ping")
            .args(["-n", "120", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ping")
    }

    // Two jobs each start one child. Terminating the first scope ends only its child; the other
    // scope's child, and a child started outside any scope, keep running.
    #[cfg(windows)]
    #[test]
    fn terminating_a_scope_ends_only_its_own_children() {
        let first = ProcScope::new();
        let second = ProcScope::new();
        // The job guards stay alive: dropping one closes its job and kills the child.
        let (mut in_first, _first_job) = {
            let _guard = first.enter();
            let child = long_ping();
            let job = JobGuard::attach(&child);
            assert!(job.is_some(), "job object for the first child");
            (child, job)
        };
        let (mut in_second, _second_job) = {
            let _guard = second.enter();
            let child = long_ping();
            let job = JobGuard::attach(&child);
            assert!(job.is_some());
            (child, job)
        };
        let mut outside = long_ping();
        let _outside_job = JobGuard::attach(&outside);

        assert_eq!(first.terminate(), 1);
        let status = in_first.wait().expect("first child ends");
        assert!(!status.success());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(in_second.try_wait().expect("poll second").is_none());
        assert!(outside.try_wait().expect("poll outside").is_none());

        assert_eq!(second.terminate(), 1);
        let _ = in_second.wait();
        let _ = outside.kill();
        let _ = outside.wait();
    }

    // After a scope is terminated, a job that starts in it later is ended at once.
    #[cfg(windows)]
    #[test]
    fn a_job_started_after_terminate_is_ended_at_once() {
        let scope = ProcScope::new();
        scope.terminate();
        let mut child = long_ping();
        let _job = {
            let _guard = scope.enter();
            JobGuard::attach(&child)
        };
        let status = child.wait().expect("child ends");
        assert!(!status.success());
    }

    #[cfg(windows)]
    #[test]
    fn a_scope_restores_the_previous_one_when_its_guard_drops() {
        let outer = ProcScope::new();
        let inner = ProcScope::new();
        let _outer = outer.enter();
        {
            let _inner = inner.enter();
            assert!(current_scope().is_some());
        }
        // Restored: a child attached now registers with `outer`, not with a dropped scope.
        let mut child = long_ping();
        let _job = JobGuard::attach(&child);
        assert_eq!(outer.terminate(), 1);
        let _ = child.wait();
        assert_eq!(inner.terminate(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn below_normal_command_spawns_a_below_normal_process() {
        use std::os::windows::io::AsRawHandle;

        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass,
        };

        let mut child = hidden_command_below_normal("ping.exe")
            .args(["-n", "5", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ping.exe");
        let priority = unsafe { GetPriorityClass(child.as_raw_handle()) };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(priority, BELOW_NORMAL_PRIORITY_CLASS);
    }
}
