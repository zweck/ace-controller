//! Prepare local storage before SQLite creates or recovers its journal files.
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::fs::File;
use std::path::Path;

const HOST_LOCK: &str = "daemon.lock";

/// Keep this descriptor open for the entire host lifetime. Never unlink it:
/// replacing the inode would allow a second host to acquire a different lock.
pub fn lock_data_dir(path: &Path) -> Result<File> {
    ensure_data_dir(path)?;
    let lock = path.join(HOST_LOCK);
    #[cfg(unix)]
    let file = unix::open_file(&lock, true)?.context("missing ACE host lock")?;
    #[cfg(not(unix))]
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            anyhow::bail!("Another ACE host is already using {}", path.display())
        }
        Err(err) => return Err(err).with_context(|| format!("Cannot lock {}", path.display())),
    }
    #[cfg(unix)]
    unix::check_legacy_host(path)?;
    Ok(file)
}

/// Check an existing installation without taking the host lock, starting
/// SQLite, changing permissions or creating any files.
#[cfg(unix)]
pub fn check_storage(path: &Path) -> Result<()> {
    let path = path.components().as_path();
    if let Err(err) = path.symlink_metadata() {
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(err.into());
    }
    unix::open_directory(path)
        .with_context(|| format!("cannot use ACE data directory {}", path.display()))?;
    for name in [
        HOST_LOCK,
        "ace.db",
        "ace.db-wal",
        "ace.db-shm",
        "ace.db-journal",
    ] {
        unix::open_file(&path.join(name), false)?;
    }
    Ok(())
}

/// Run only in the installer preflight. The service is expected to have
/// SQLite open. Another client could prevent both startup and rollback.
#[cfg(target_os = "linux")]
pub fn check_upgrade(path: &Path, service_pid: u32) -> Result<()> {
    for name in ["ace.db", "ace.db-shm"] {
        let db = path.join(name);
        if let Some(file) = unix::open_file(&db, false)? {
            unix::check_other_locks(&db, &file, service_pid)?;
        }
    }
    unix::check_open_database(path, service_pid)
}

/// The provider CLI can be the first writer, before the daemon starts.
pub fn ensure_data_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    unix::prepare_directory(path)
        .with_context(|| format!("cannot secure ACE data directory {}", path.display()))?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)?;
    Ok(())
}

pub(crate) fn open_database(path: &Path) -> Result<Connection> {
    let parent = path.parent().context("missing database directory")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure_data_dir(parent)?;
    #[cfg(unix)]
    {
        use rusqlite::OpenFlags;
        // Resolve aliases in ancestor directories (e.g. /tmp on macOS), never
        // in the database filename. SQLite must open the exact file we prepared.
        let db = parent
            .canonicalize()?
            .join(path.file_name().context("missing database name")?);
        unix::prepare_file(&db, true)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut name = db.as_os_str().to_owned();
            name.push(suffix);
            unix::prepare_file(Path::new(&name), false)?;
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        Ok(Connection::open_with_flags(db, flags)?)
    }
    #[cfg(not(unix))]
    Ok(Connection::open(path)?)
}

#[cfg(unix)]
mod unix {
    use super::*;
    use anyhow::ensure;
    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;
    use rustix::process::geteuid;
    use std::fs::{DirBuilder, File, Permissions};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    const SAFE_OPEN: OFlags = OFlags::NOFOLLOW
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);

    pub(super) fn open_directory(path: &Path) -> Result<File> {
        let dir = File::from(open(path, SAFE_OPEN | OFlags::DIRECTORY, Mode::empty())?);
        let meta = dir.metadata()?;
        ensure!(meta.uid() == geteuid().as_raw(), "Use an ACE_HOME you own");
        ensure!(
            meta.mode() & 0o700 == 0o700,
            "ACE_HOME needs owner read, write and search permissions"
        );
        if !is_default(path) {
            ensure!(
                meta.mode() & 0o022 == 0,
                "Use an ACE_HOME only you can write to"
            );
        }
        Ok(dir)
    }

    fn is_default(path: &Path) -> bool {
        dirs::home_dir().is_some_and(|home| path == home.join(".ace"))
    }

    pub(super) fn prepare_directory(path: &Path) -> Result<()> {
        // A trailing slash would let open() follow a symlink even with NOFOLLOW.
        let path = path.components().as_path();
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        let dir = open_directory(path)?;
        let meta = dir.metadata()?;
        if meta.mode() & 0o077 != 0 {
            if is_default(path) {
                eprintln!("Restricting access to the existing ~/.ace directory to its owner");
                dir.set_permissions(Permissions::from_mode(meta.mode() & 0o700))?;
                ensure!(
                    dir.metadata()?.mode() & 0o077 == 0,
                    "Cannot restrict access to ~/.ace"
                );
            } else {
                // ACE_HOME may point at a project or even the user's home.
                // Never change permissions on an arbitrary existing folder.
                eprintln!("Other users may access this ACE_HOME. Use a private directory (0700).");
            }
        }
        Ok(())
    }

    pub(super) fn open_file(path: &Path, create: bool) -> Result<Option<File>> {
        let mut flags = SAFE_OPEN | OFlags::RDWR;
        if create {
            flags |= OFlags::CREATE;
        }
        let file = match open(path, flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) if !create => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("cannot open {}", path.display())),
        };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && meta.uid() == geteuid().as_raw(),
            "Expected a regular ACE file owned by you with no other links at {}",
            path.display()
        );
        Ok(Some(file))
    }

    // Older hosts predate daemon.lock. Closing *any* descriptor for a file
    // drops that process's POSIX locks on it, including after a failed file
    // preview. Check both SQLite locks, then check for an open database even
    // if previews have released both. Never probe after opening SQLite here.
    pub(super) fn check_legacy_host(path: &Path) -> Result<()> {
        use rustix::fs::{FlockOperation, fcntl_lock};

        for name in ["ace.db", "ace.db-shm"] {
            let db = path.join(name);
            let Some(file) = open_file(&db, false)
                .with_context(|| format!("failed to open sqlite db at {}", db.display()))?
            else {
                return Ok(());
            };
            match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => {}
                Err(Errno::AGAIN | Errno::ACCESS) => return busy(&db),
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("Cannot check locks on {}", db.display()));
                }
            }
        }
        // A live WAL connection keeps the shared-memory file open. A crash
        // can leave that file behind, so its existence alone proves nothing.
        #[cfg(target_os = "linux")]
        check_open_database(path, 0)?;
        #[cfg(target_os = "macos")]
        check_open_database(path)?;
        Ok(())
    }

    fn busy(db: &Path) -> Result<()> {
        anyhow::bail!(
            "Another process is already using {}. Close the other host or SQLite viewer and retry.",
            db.display()
        )
    }

    // A viewer may be invisible in /proc/<pid>/fd (e.g. a sandboxed
    // process). Check the kernel lock table too. A temporary shared flock
    // coexists with SQLite's POSIX locks and gives us the kernel's device
    // and inode key, which can differ from stat() on Btrfs subvolumes.
    #[cfg(target_os = "linux")]
    pub(super) fn check_other_locks(db: &Path, file: &File, service_pid: u32) -> Result<()> {
        use std::os::fd::AsRawFd;
        file.try_lock_shared()
            .with_context(|| format!("Cannot check {}", db.display()))?;
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        let key = info
            .lines()
            .filter_map(|line| line.strip_prefix("lock:"))
            .find_map(|line| line.split_whitespace().nth(5))
            .context("Cannot identify ACE database locks")?;
        let locks = std::fs::read_to_string("/proc/locks")?;
        let mut found = false;
        for line in locks.lines() {
            let mut fields = line.split_whitespace();
            let owner = fields.nth(4);
            if fields.next() != Some(key) {
                continue;
            }
            let pid = owner.context("Missing lock owner")?.parse::<i64>()?;
            if pid == i64::from(std::process::id()) {
                found = true;
            } else if service_pid == 0 || pid != i64::from(service_pid) {
                return busy(db);
            }
        }
        ensure!(found, "Cannot verify ACE database locks in /proc/locks");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check_open_database(path: &Path, service_pid: u32) -> Result<()> {
        use std::fs::read_dir;
        let db = path.join("ace.db");
        let Some(file) = open_file(&db, false)? else {
            return Ok(());
        };
        let target = file.metadata()?;
        // Compare device and inode only for processes owned by this user.
        // Processes and descriptors can disappear as we walk procfs.
        for entry in read_dir("/proc")? {
            let entry = entry?;
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == std::process::id()
                || pid == service_pid
                || !entry.metadata().is_ok_and(|m| m.uid() == target.uid())
            {
                continue;
            }
            let Ok(fds) = read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(meta) = fd.path().metadata()
                    && meta.ino() == target.ino()
                    && meta.dev() == target.dev()
                {
                    return busy(&db);
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn check_open_database(path: &Path) -> Result<()> {
        use std::ffi::{CString, c_char, c_int, c_void};
        use std::os::unix::ffi::OsStrExt;

        // libproc.h returns the number of bytes written. One matching PID
        // suffices. Exclude event-only file watchers such as Spotlight.
        const PROC_UID_ONLY: u32 = 4;
        const PROC_LISTPIDSPATH_EXCLUDE_EVTONLY: u32 = 2;
        unsafe extern "C" {
            fn proc_listpidspath(
                kind: u32,
                uid: u32,
                path: *const c_char,
                flags: u32,
                buffer: *mut c_void,
                size: c_int,
            ) -> c_int;
        }
        let db = path.join("ace.db");
        let name = CString::new(db.as_os_str().as_bytes())?;
        let mut pid: c_int = 0;
        // SAFETY: name is NUL-terminated and pid is writable for the supplied
        // byte count. Both live through the synchronous call.
        let bytes = unsafe {
            proc_listpidspath(
                PROC_UID_ONLY,
                geteuid().as_raw(),
                name.as_ptr(),
                PROC_LISTPIDSPATH_EXCLUDE_EVTONLY,
                (&raw mut pid).cast(),
                size_of::<c_int>() as c_int,
            )
        };
        match bytes {
            -1 => Err(std::io::Error::last_os_error()).context("Cannot check open ACE database"),
            0 => Ok(()),
            _ => busy(&db),
        }
    }

    // SQLite copies the database mode to new WAL, SHM and journal files.
    // Secure old ones before recovery and never change the process umask,
    // which would also affect agents and terminals spawned by the daemon.
    pub(super) fn prepare_file(path: &Path, create: bool) -> Result<()> {
        let Some(file) = open_file(path, create)? else {
            return Ok(());
        };
        if file.metadata()?.mode() & 0o7777 != 0o600 {
            file.set_permissions(Permissions::from_mode(0o600))?;
            ensure!(
                file.metadata()?.mode() & 0o777 == 0o600,
                "Cannot restrict access to {}",
                path.display()
            );
        }
        Ok(())
    }
}
