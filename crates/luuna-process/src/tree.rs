//! Ownership of an async child's whole process tree, shared by every
//! long-lived child Luuna supervises: repository checks (`luuna-executor`)
//! and Pi sessions (`luuna-engine-pi`).
//!
//! Ownership is established before a Windows child can execute.
//!
//! Unix children lead a dedicated process group. Windows children are created
//! suspended, assigned to a kill-on-close job object and only then resumed, so
//! nothing the child starts can escape the job; a child that cannot be owned
//! is killed and the spawn fails.
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::process::{Child, Command};

/// Environment variable carrying an owned tree's marker. Every descendant
/// inherits it unless it clears its environment, so restart recovery can tell
/// the tree's own survivors from unrelated processes that reused its
/// process-group ID.
pub const GROUP_MARKER_VARIABLE: &str = "LUUNA_CHECK_GROUP";

/// A marker unique to one spawn of this process, for [`GROUP_MARKER_VARIABLE`].
/// `label` names what was spawned (a check's recipe, `pi`).
pub fn group_marker(label: &str) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let label: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(32)
        .collect();
    format!(
        "{label}-{}-{nanos:x}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

pub struct Owner {
    #[cfg(windows)]
    job: Option<job::Job>,
    #[cfg(unix)]
    pid: Option<u32>,
}

/// Spawn `command` as the leader of a tree this module owns: on Unix its own
/// process group, on Windows a kill-on-close job object assigned while the
/// child is still suspended. A child that cannot be owned is killed and the
/// spawn fails. Stopping or dropping the [`Owner`] kills the whole tree.
pub async fn spawn(command: &mut Command) -> io::Result<(Child, Owner)> {
    #[cfg(windows)]
    command.creation_flags(0x08000004); // CREATE_NO_WINDOW | CREATE_SUSPENDED
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    match Owner::new(&child) {
        Ok(owner) => Ok((child, owner)),
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(error)
        }
    }
}

impl Owner {
    #[cfg(unix)]
    fn new(child: &Child) -> io::Result<Self> {
        Ok(Self { pid: child.id() })
    }

    #[cfg(not(any(unix, windows)))]
    fn new(_child: &Child) -> io::Result<Self> {
        Ok(Self {})
    }

    #[cfg(windows)]
    fn new(child: &Child) -> io::Result<Self> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
            System::{Diagnostics::ToolHelp::*, Threading::*},
        };
        let handle = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("child handle unavailable"))?;
        let job = job::Job::contain(handle)
            .ok_or_else(|| io::Error::other("could not assign the child to a job object"))?;
        let owner = Self { job: Some(job) };
        // SAFETY: the snapshot and thread handles are newly owned and closed
        // here; THREADENTRY32 carries its exact size. The child is suspended.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry = THREADENTRY32 {
                dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut found = Thread32First(snapshot, &mut entry);
            let mut resumed = false;
            while found != 0 {
                if Some(entry.th32OwnerProcessID) == child.id() {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed = ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                    break;
                }
                found = Thread32Next(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
            if !resumed {
                return Err(io::Error::other("could not resume owned child"));
            }
        }
        Ok(owner)
    }

    /// The kill-on-close job holding the tree, until `stop` closes it.
    #[cfg(windows)]
    pub fn job(&self) -> Option<&job::Job> {
        self.job.as_ref()
    }

    /// The process-group ID the tree leads (its leader's PID), until `stop`.
    #[cfg(unix)]
    pub fn process_group(&self) -> Option<u32> {
        self.pid
    }

    /// Whether the operating system ends the tree if this process dies
    /// (a Windows kill-on-close job object).
    pub fn contained_on_exit(&self) -> bool {
        #[cfg(windows)]
        {
            self.job.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Kill every process of the tree. Repeating it does nothing.
    pub fn stop(&mut self) {
        #[cfg(windows)]
        {
            // Closing our only handle terminates exactly this job's tree.
            self.job = None;
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid.take() {
            // SAFETY: this is the dedicated process group created at spawn.
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// On Linux, have the kernel SIGKILL the child when the process that spawned
/// it dies, so a hard-killed supervisor never leaves it running. Elsewhere
/// this does nothing; there the recorded tree is reconciled on restart (Unix)
/// or the kill-on-close job ends it (Windows).
pub fn die_with_parent(command: &mut Command) {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl only changes this child's parent-death signal before exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

#[cfg(windows)]
pub mod job {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };

    /// A kill-on-close job object holding one owned process tree. Closing
    /// its handle, when the execution ends or when the runtime itself dies,
    /// terminates every process still assigned to it. The child is created
    /// suspended and assigned before it runs (see [`super::spawn`]), so every
    /// descendant it starts is contained.
    pub struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// Assign `process` to a new kill-on-close job; `None` when Windows refuses.
        pub fn contain(process: std::os::windows::io::RawHandle) -> Option<Self> {
            // SAFETY: Win32 calls on a handle this function owns and on the
            // live child's process handle, with correctly sized structures.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Self(handle);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if configured == 0 || AssignProcessToJobObject(handle, process as HANDLE) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        /// Processes currently running in the job.
        pub fn active_processes(&self) -> u32 {
            // SAFETY: the structure is the size the information class expects.
            unsafe {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let queried = QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                );
                if queried == 0 {
                    0
                } else {
                    info.ActiveProcesses
                }
            }
        }

        pub fn terminate(&self) {
            // SAFETY: terminating processes in a job this module created.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
