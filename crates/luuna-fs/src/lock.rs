//! The `<file>.lock` protocol shared by every store (ADR 0093).
//!
//! - A lock for `path` is the empty file `<path>.lock`, created exclusively
//!   (mode 0600 on Unix). Dropping the [`FileLock`] removes it.
//! - A taker that finds the lock held waits [`RETRY`] plus up to half of it
//!   in jitter between attempts, and gives up with [`LockError::Timeout`]
//!   once [`TIMEOUT`] has passed.
//! - A lock whose modification time is more than [`STALE_AFTER`] old was left
//!   behind by a process that died. A taker that sees one takes the reclaim
//!   guard `<path>.reclaim.lock`, an operating-system file lock (`flock` or
//!   `LockFileEx`) that the system releases if its holder dies, judges the
//!   lock again and removes it only if it is still stale. Takers never remove
//!   a lock they do not hold, so under the guard the stale lock cannot change
//!   between that second look and its removal, and two takers can never both
//!   reclaim one lock and then both write. Removing the lock by name without
//!   the guard allowed that, and so did renaming it aside and back: the
//!   rename back can overwrite a lock a third taker created meanwhile.
//! - A holder refreshes its lock's modification time every third of the
//!   stale age while it holds it, so only a lock whose holder died grows
//!   stale, never one held by a slow but running process.
//! - The timeout equals the stale age and the stale check runs before the
//!   deadline check, so a lock left by a crash is always reclaimed rather
//!   than reported as a timeout.
//! - Any error creating the lock other than "already exists" fails at once,
//!   for example in a folder the user cannot write. On Windows, "access
//!   denied" also means a lock that is being deleted, so there it counts as
//!   a held lock and goes through the same sleep and deadline.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// A lock older than this was left by a dead process and may be reclaimed.
pub const STALE_AFTER: Duration = Duration::from_secs(30);
/// How long a taker waits for a held lock.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// The pause between attempts, before jitter.
pub const RETRY: Duration = Duration::from_millis(50);

/// How [`acquire_with`] waits. [`LockOptions::default`] is what every store
/// uses; tests shorten it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockOptions {
    pub timeout: Duration,
    pub retry: Duration,
    pub stale_after: Duration,
}

impl Default for LockOptions {
    fn default() -> Self {
        Self {
            timeout: TIMEOUT,
            retry: RETRY,
            stale_after: STALE_AFTER,
        }
    }
}

/// Why a lock was not taken.
#[derive(Debug)]
pub enum LockError {
    /// Another holder kept a fresh lock for the whole timeout.
    Timeout { lock: PathBuf },
    /// Creating the lock file failed for a reason other than contention.
    Io { lock: PathBuf, source: io::Error },
}

impl LockError {
    /// The lock file this error is about.
    pub fn lock(&self) -> &Path {
        match self {
            Self::Timeout { lock } | Self::Io { lock, .. } => lock,
        }
    }
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout { lock } => write!(f, "timed out waiting for lock {}", lock.display()),
            Self::Io { lock, source } => {
                write!(f, "could not create lock {}: {source}", lock.display())
            }
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Timeout { .. } => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}

/// A held `<path>.lock`. While it is held, a background thread refreshes the
/// lock file's modification time every third of the stale age, so a holder
/// that is still running is never judged stale, however long it holds the
/// lock (for example while it waits for a second lock). Dropping it stops
/// the refresh and removes the lock file, also when the holder fails or
/// panics.
#[derive(Debug)]
#[must_use = "the lock is released as soon as this value is dropped"]
pub struct FileLock {
    path: PathBuf,
    heartbeat: Option<Heartbeat>,
}

impl FileLock {
    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.stop();
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// The thread that keeps a held lock fresh.
#[derive(Debug)]
struct Heartbeat {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: thread::JoinHandle<()>,
}

impl Heartbeat {
    fn start(lock: PathBuf, every: Duration) -> Option<Heartbeat> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("luuna-fs-lock".into())
            .spawn(move || {
                let (stopped, wake) = &*signal;
                let mut stopped = stopped.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let (guard, waited) = wake
                        .wait_timeout_while(stopped, every, |stopped| !*stopped)
                        .unwrap_or_else(|e| e.into_inner());
                    stopped = guard;
                    if !waited.timed_out() {
                        return;
                    }
                    let _ = fs::OpenOptions::new()
                        .write(true)
                        .open(&lock)
                        .and_then(|file| file.set_modified(SystemTime::now()));
                }
            })
            .ok()?;
        Some(Heartbeat { stop, thread })
    }

    fn stop(self) {
        let (stopped, wake) = &*self.stop;
        *stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
        let _ = self.thread.join();
    }
}

/// `<path>.lock`.
pub fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// Takes the lock for the data file `path` with the default timing.
pub fn acquire(path: &Path) -> Result<FileLock, LockError> {
    acquire_with(path, LockOptions::default())
}

/// Takes the lock for the data file `path`.
pub fn acquire_with(path: &Path, options: LockOptions) -> Result<FileLock, LockError> {
    let lock = lock_path(path);
    let deadline = Instant::now() + options.timeout;
    loop {
        match create_lock(&lock) {
            Ok(()) => {
                let heartbeat = Heartbeat::start(lock.clone(), options.stale_after / 3);
                return Ok(FileLock {
                    path: lock,
                    heartbeat,
                });
            }
            // A held lock: reclaim it if its holder died, and if that freed
            // it, try again at once.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if reclaim(&lock, options.stale_after) == Reclaim::Freed {
                    continue;
                }
            }
            // Windows: a lock being deleted, or a folder that refuses the
            // file. Either way wait, within the deadline, never at once.
            Err(error) if is_windows_denial(&error) => {}
            Err(source) => return Err(LockError::Io { lock, source }),
        }
        if Instant::now() >= deadline {
            return Err(LockError::Timeout { lock });
        }
        thread::sleep(options.retry + jitter(options.retry));
    }
}

/// Removes the lock file `lock` if it is older than `stale_after`, through
/// the same guarded check as [`acquire`]. Returns whether a stale lock
/// was removed. For doctors that clear leftover locks.
pub fn reclaim_stale(lock: &Path, stale_after: Duration) -> bool {
    lock_observation(lock).is_some() && reclaim(lock, stale_after) == Reclaim::Freed
}

fn create_lock(lock: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(lock).map(drop)
}

fn is_windows_denial(error: &io::Error) -> bool {
    cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied
}

fn jitter(retry: Duration) -> Duration {
    let half = (retry.as_nanos() / 2) as u64;
    if half == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(crate::random::u64() % half)
}

#[derive(Debug, PartialEq, Eq)]
enum Reclaim {
    /// The lock is gone (it was stale and removed, or its holder released
    /// it): try to create it again at once.
    Freed,
    /// The lock is held: wait.
    Held,
}

fn reclaim(lock: &Path, stale_after: Duration) -> Reclaim {
    let Some(observed) = lock_observation(lock) else {
        return Reclaim::Freed;
    };
    if !observed.older_than(stale_after) {
        return Reclaim::Held;
    }
    // Judge it again, and remove it, only while holding the reclaim guard.
    // Takers never remove a lock they do not hold, and a stale lock's holder
    // is gone, so under the guard the lock cannot change between the second
    // look and the removal.
    with_reclaim_guard(lock, || match lock_observation(lock) {
        None => Reclaim::Freed,
        Some(now) if now.older_than(stale_after) => {
            if fs::remove_file(lock).is_ok() {
                Reclaim::Freed
            } else {
                Reclaim::Held
            }
        }
        Some(_) => Reclaim::Held,
    })
    .unwrap_or(Reclaim::Held)
}

/// `<path>.reclaim.lock` for the lock `<path>.lock`, so the stores'
/// `*.lock` ignore rule covers it.
fn reclaim_guard_path(lock: &Path) -> PathBuf {
    let text = lock.as_os_str().to_owned();
    let mut name = match text.to_str().and_then(|t| t.strip_suffix(".lock")) {
        Some(stem) => stem.into(),
        None => text,
    };
    name.push(".reclaim.lock");
    PathBuf::from(name)
}

/// Runs `f` while holding an operating-system lock on the reclaim guard
/// file, which the system releases if this process dies, so a crash during
/// a reclaim never blocks the next one. The guard file is removed while
/// still locked; a taker that locked a file which was removed meanwhile sees
/// that the path no longer names its file and tries again. `None` when the
/// guard could not be taken; the caller then waits as for a held lock.
fn with_reclaim_guard<T>(lock: &Path, f: impl FnOnce() -> T) -> Option<T> {
    let guard = reclaim_guard_path(lock);
    for _ in 0..16 {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&guard)
            .ok()?;
        file.lock().ok()?;
        let locked = handle_identity(&file);
        let current = lock_observation(&guard).and_then(|seen| seen.identity);
        if locked.is_none() || locked != current {
            continue;
        }
        let result = f();
        let _ = fs::remove_file(&guard);
        drop(file);
        return Some(result);
    }
    None
}

#[cfg(unix)]
fn handle_identity(file: &fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn handle_identity(file: &fs::File) -> Option<(u64, u64)> {
    windows::file_identity(file)
}

#[cfg(not(any(unix, windows)))]
fn handle_identity(_file: &fs::File) -> Option<(u64, u64)> {
    None
}

/// A file's modification time and, where the platform has one, its identity.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Observation {
    modified: SystemTime,
    identity: Option<(u64, u64)>,
}

impl Observation {
    fn older_than(&self, age: Duration) -> bool {
        SystemTime::now()
            .duration_since(self.modified)
            .is_ok_and(|elapsed| elapsed > age)
    }
}

#[cfg(unix)]
fn lock_observation(path: &Path) -> Option<Observation> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).ok()?;
    Some(Observation {
        modified: metadata.modified().ok()?,
        identity: Some((metadata.dev(), metadata.ino())),
    })
}

#[cfg(windows)]
fn lock_observation(path: &Path) -> Option<Observation> {
    // Read both values from one open handle, so a replacement between two
    // path lookups cannot pair the old time with the new identity.
    let file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    Some(Observation {
        modified: metadata.modified().ok()?,
        identity: windows::file_identity(&file),
    })
}

#[cfg(not(any(unix, windows)))]
fn lock_observation(path: &Path) -> Option<Observation> {
    let metadata = fs::metadata(path).ok()?;
    Some(Observation {
        modified: metadata.modified().ok()?,
        identity: None,
    })
}

#[cfg(windows)]
mod windows {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time_low: u32,
        creation_time_high: u32,
        last_access_time_low: u32,
        last_access_time_high: u32,
        last_write_time_low: u32,
        last_write_time_high: u32,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "Kernel32")]
    unsafe extern "system" {
        #[link_name = "GetFileInformationByHandle"]
        fn get_file_information_by_handle(
            file: *mut std::ffi::c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    /// The volume serial number and file index of an open file.
    pub(super) fn file_identity(file: &std::fs::File) -> Option<(u64, u64)> {
        let mut information = ByHandleFileInformation::default();
        // SAFETY: the handle is open for the duration of the call and the
        // structure has the layout GetFileInformationByHandle writes.
        if unsafe { get_file_information_by_handle(file.as_raw_handle(), &mut information) } == 0 {
            return None;
        }
        Some((
            u64::from(information.volume_serial_number),
            (u64::from(information.file_index_high) << 32) | u64::from(information.file_index_low),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn quick(timeout_ms: u64) -> LockOptions {
        LockOptions {
            timeout: Duration::from_millis(timeout_ms),
            retry: Duration::from_millis(10),
            stale_after: STALE_AFTER,
        }
    }

    fn age(path: &Path, seconds: u64) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn the_timeout_outlasts_the_stale_age() {
        assert!(TIMEOUT >= STALE_AFTER);
        assert_eq!(LockOptions::default().timeout, TIMEOUT);
    }

    #[test]
    fn a_lock_is_created_held_and_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("issues.jsonl");
        let lock = acquire(&data).unwrap();
        assert_eq!(lock.path(), dir.path().join("issues.jsonl.lock"));
        assert!(lock.path().is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(lock.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "lock mode {mode:o}");
        }
        drop(lock);
        assert!(!dir.path().join("issues.jsonl.lock").exists());
    }

    #[test]
    fn a_fresh_lock_is_waited_for_and_then_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("d.jsonl");
        fs::write(lock_path(&data), "").unwrap();
        let started = Instant::now();
        let error = acquire_with(&data, quick(150)).unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert!(matches!(error, LockError::Timeout { .. }));
        assert_eq!(error.lock(), lock_path(&data));
        // The other holder's lock is left alone.
        assert!(lock_path(&data).exists());
    }

    #[test]
    fn a_released_lock_is_taken_by_a_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("d.jsonl");
        let held = acquire(&data).unwrap();
        let waiter = {
            let data = data.clone();
            thread::spawn(move || acquire_with(&data, quick(5_000)).map(drop))
        };
        thread::sleep(Duration::from_millis(50));
        drop(held);
        waiter.join().unwrap().unwrap();
    }

    #[test]
    fn a_stale_lock_is_reclaimed_at_once_and_a_younger_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("d.jsonl");
        let lock = lock_path(&data);
        fs::write(&lock, "").unwrap();
        age(&lock, 31);
        let started = Instant::now();
        let held = acquire_with(&data, quick(1_000)).unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(held);
        let leftovers: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert!(leftovers.is_empty(), "no sidecar is left behind");

        fs::write(&lock, "").unwrap();
        age(&lock, 10);
        assert!(acquire_with(&data, quick(100)).is_err());
        assert!(lock.exists());
    }

    #[test]
    fn reclaim_judges_the_lock_again_under_the_guard() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("d.jsonl.lock");
        assert_eq!(
            reclaim_guard_path(&lock),
            dir.path().join("d.jsonl.reclaim.lock")
        );

        // A guard file left by a process that died during a reclaim holds no
        // operating-system lock and does not block the next reclaim.
        fs::write(reclaim_guard_path(&lock), "").unwrap();
        fs::write(&lock, "").unwrap();
        age(&lock, 31);
        assert_eq!(reclaim(&lock, STALE_AFTER), Reclaim::Freed);
        assert!(!lock.exists());
        assert!(!reclaim_guard_path(&lock).exists());

        // A taker that judged the lock stale finds a fresh one once it holds
        // the guard (another taker reclaimed and re-took it meanwhile) and
        // leaves it alone.
        fs::write(&lock, "fresh holder").unwrap();
        let outcome = with_reclaim_guard(&lock, || {
            lock_observation(&lock).is_some_and(|seen| seen.older_than(STALE_AFTER))
        });
        assert_eq!(outcome, Some(false));
        assert_eq!(reclaim(&lock, STALE_AFTER), Reclaim::Held);
        assert_eq!(fs::read(&lock).unwrap(), b"fresh holder");
    }

    #[test]
    fn reclaim_stale_is_for_doctors() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("d.jsonl.lock");
        assert!(
            !reclaim_stale(&lock, STALE_AFTER),
            "no lock, nothing removed"
        );
        fs::write(&lock, "").unwrap();
        assert!(!reclaim_stale(&lock, STALE_AFTER));
        assert!(lock.exists());
        age(&lock, 31);
        assert!(reclaim_stale(&lock, STALE_AFTER));
        assert!(!lock.exists());
    }

    #[test]
    fn stale_reclaim_under_contention_never_admits_two_holders() {
        // Every thread finds one stale lock at the same moment. Exactly one
        // holder may be inside the critical section at a time.
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("d.jsonl");
            let lock = lock_path(&data);
            fs::write(&lock, "").unwrap();
            age(&lock, 60);
            let inside = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let barrier = Arc::new(Barrier::new(8));
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    let (data, inside, barrier) =
                        (data.clone(), Arc::clone(&inside), Arc::clone(&barrier));
                    thread::spawn(move || {
                        barrier.wait();
                        let options = LockOptions {
                            timeout: Duration::from_secs(10),
                            retry: Duration::from_millis(1),
                            stale_after: STALE_AFTER,
                        };
                        let held = acquire_with(&data, options).unwrap();
                        let before = inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        assert_eq!(before, 0, "two holders at once");
                        thread::sleep(Duration::from_millis(2));
                        inside.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        drop(held);
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_fails_at_once() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        fs::create_dir(&store).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(store.join("probe"), "").is_ok() {
            // Running as root: permissions are not enforced.
            fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let started = Instant::now();
        let error = acquire(&store.join("issues.jsonl")).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
        match error {
            LockError::Io { source, .. } => {
                assert_eq!(source.kind(), io::ErrorKind::PermissionDenied)
            }
            other => panic!("expected an I/O error, got {other:?}"),
        }
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_running_holder_keeps_its_lock_fresh() {
        // A holder that keeps the lock past the stale age (for example while
        // it waits for a second lock) is not reclaimed by another taker.
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("d.jsonl");
        let short = LockOptions {
            timeout: Duration::from_millis(900),
            retry: Duration::from_millis(10),
            stale_after: Duration::from_millis(300),
        };
        let held = acquire_with(&data, short).unwrap();
        let error = acquire_with(&data, short).unwrap_err();
        assert!(matches!(error, LockError::Timeout { .. }), "{error:?}");
        assert!(held.path().exists());
        drop(held);
        assert!(!lock_path(&data).exists());
        // Without a holder, the same lock goes stale and is reclaimed.
        fs::write(lock_path(&data), "").unwrap();
        thread::sleep(Duration::from_millis(350));
        drop(acquire_with(&data, short).unwrap());
    }

    #[test]
    fn a_missing_folder_fails_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let error = acquire(&dir.path().join("absent").join("d.jsonl")).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(error, LockError::Io { .. }));
    }
}
