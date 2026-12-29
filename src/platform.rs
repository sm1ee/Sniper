use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

pub fn default_data_dir() -> PathBuf {
    user_home_dir()
        .map(|home| home.join(".sniper"))
        .unwrap_or_else(|| PathBuf::from(".sniper"))
}

/// Makes an appended journal line durable, in order. On Apple systems
/// `File::sync_data` is `F_FULLFSYNC`, which waits until the drive has emptied
/// its whole cache: about 8 ms on an Apple SSD, once for every captured request
/// and its response while each capture waits for the one before it. That was
/// most of what the proxy added to a request. `F_BARRIERFSYNC` hands the write
/// to the drive and orders it before every later one, as Apple advises for
/// write-ahead logs. A crash or a kill of the app loses nothing that was written.
/// Captured rows share a sync (`SYNC_WITHIN` in `store.rs`), so a crash of the
/// system or a power cut can lose the last 50 ms of them, and a power cut what
/// the drive still held of the lines synced last too, but never one before them.
/// A full sync written later, as every snapshot is, flushes them too.
pub fn sync_journal(file: &fs::File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl on an open descriptor, with no pointer argument.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
        // A file system without barriers, such as some network volumes, still
        // gets a full sync.
    }
    file.sync_data()
}

/// macOS starts an app with room for 256 open files, and each proxied request
/// takes two. At the limit no connection is accepted, no session file opens, and
/// nothing says why. 10,240 is the most that macOS lets a process ask for.
pub fn raise_open_file_limit() {
    #[cfg(unix)]
    // SAFETY: both calls get a pointer to this limit alone, and it outlives them.
    unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 && limit.rlim_cur < 10_240 {
            limit.rlim_cur = limit.rlim_max.min(10_240);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                tracing::warn!(error = ?io::Error::last_os_error(), "could not raise the limit of open files");
            }
        }
    }
}

pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        fs::File::open(path)?.sync_all()
    }
    #[cfg(windows)]
    {
        // Windows cannot fsync a directory through File::open. File contents
        // are synced before rename; rename uses MOVEFILE_WRITE_THROUGH here.
        if fs::metadata(path)?.is_dir() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a directory",
            ))
        }
    }
}

pub(crate) fn sync_directory_with_context(path: &Path, label: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;
    sync_directory(path).with_context(|| format!("failed to sync {label} {}", path.display()))
}

pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    tighten_private_dir(path)
}

pub(crate) fn tighten_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub(crate) fn tighten_private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub(crate) fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn open_private_truncate_file(path: &Path) -> io::Result<fs::File> {
    let file = create_private_file(path)?;
    tighten_private_file(path)?;
    Ok(file)
}

pub(crate) fn open_private_append_file(path: &Path, sync_new_parent: bool) -> io::Result<fs::File> {
    let created = sync_new_parent && !path.exists();
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    tighten_private_file(path)?;
    if created {
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    }
    Ok(file)
}

/// Directories whose files are copied each time one of them is about to be
/// replaced, and where the copies go: what a crash at that moment leaves.
#[cfg(test)]
pub(crate) static CRASHES_DURING: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> =
    std::sync::Mutex::new(Vec::new());

/// A load goes by which file is newer, and only macOS keeps that in a copy.
#[cfg(test)]
pub(crate) fn copy_with_its_time(from: &Path, to: &Path) {
    fs::write(to, fs::read(from).unwrap()).unwrap();
    let written = fs::metadata(from).unwrap().modified().unwrap();
    let copy = fs::File::options().write(true).open(to).unwrap();
    copy.set_modified(written).unwrap();
}

#[cfg(test)]
fn copy_for_a_crash(to: &Path) {
    for (dir, copies) in CRASHES_DURING.lock().unwrap().iter() {
        if to.parent() != Some(dir) {
            continue;
        }
        let number = fs::read_dir(copies).map_or(0, |made| made.count());
        let copy = copies.join(format!(
            "{number}-{}",
            to.file_name().unwrap().to_string_lossy()
        ));
        fs::create_dir_all(&copy).unwrap();
        for file in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            if file.file_type().unwrap().is_file() {
                copy_with_its_time(&file.path(), &copy.join(file.file_name()));
            }
        }
    }
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(test)]
    {
        if (crate::store::FULL_DISKS.lock().unwrap().iter()).any(|full| full == to.as_ref()) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        copy_for_a_crash(to.as_ref());
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
            let path = std::path::absolute(path)?;
            // canonicalize supplies the verbatim Windows prefix for long paths.
            // Only resolve the parent: the destination file need not exist yet.
            let path = match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => fs::canonicalize(parent)?.join(name),
                _ => path,
            };
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "path contains a NUL",
                ));
            }
            wide.push(0);
            Ok(wide)
        }
        let from_path = from.as_ref();
        let to_path = to.as_ref();
        let from = wide_path(from_path)?;
        let to = wide_path(to_path)?;
        // No COPY_ALLOWED: persistence replacements must stay on one volume.
        // SAFETY: both paths are NUL-terminated and live for the entire call.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32)
            {
                // Rust falls back to FileRenameInfoEx with POSIX semantics.
                // This can replace a file whose previous contents are still open.
                fs::rename(from_path, to_path)
            } else {
                Err(error)
            }
        } else {
            Ok(())
        }
    }
}

pub(crate) fn truncate_journal(file: &fs::File, path: &Path) -> io::Result<()> {
    // Windows append-only handles lack FILE_WRITE_DATA, which SetEndOfFile
    // needs. Keep append semantics on the writer and use a separate handle
    // while its command queue is paused for rotation.
    #[cfg(windows)]
    let truncate = fs::OpenOptions::new().write(true).open(path)?;
    #[cfg(not(windows))]
    let truncate = {
        let _ = path;
        file
    };
    #[cfg(windows)]
    let _ = file;
    truncate.set_len(0)?;
    truncate.sync_all()
}

#[cfg(windows)]
pub(crate) fn lock_file(file: &fs::File, blocking: bool) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::ERROR_LOCK_VIOLATION,
        Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY},
        System::IO::OVERLAPPED,
    };
    let flags = LOCKFILE_EXCLUSIVE_LOCK
        | if blocking {
            0
        } else {
            LOCKFILE_FAIL_IMMEDIATELY
        };
    // SAFETY: the handle is synchronous and remains open; zero initializes
    // the byte offset and event. Windows releases the lock when it is closed.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    if unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut overlapped) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if !blocking && error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(windows)]
pub fn running_process_path(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_TIMEOUT},
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    };
    // SAFETY: the handle is checked before use and closed on every path.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        let queried =
            running && QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) != 0;
        CloseHandle(handle);
        queried.then(|| PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length as usize])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_limit_of_open_files_goes_up_and_never_down() {
        // The limit is the whole process's, so it is changed in one that runs
        // this test alone.
        if env::var_os("SNIPER_OPEN_FILES_TEST").is_none() {
            let name = "platform::tests::the_limit_of_open_files_goes_up_and_never_down";
            let result = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", name])
                .env("SNIPER_OPEN_FILES_TEST", "1")
                .status();
            assert!(result.unwrap().success());
            return;
        }
        let limit = |to: Option<libc::rlim_t>| unsafe {
            let mut limit = std::mem::zeroed::<libc::rlimit>();
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            if let Some(to) = to {
                limit.rlim_cur = to;
                assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
            }
            (limit.rlim_cur, limit.rlim_max)
        };
        let (_, most) = limit(Some(256));
        raise_open_file_limit();
        assert_eq!(limit(None).0, most.min(10_240));
        if most > 12_000 {
            limit(Some(12_000));
            raise_open_file_limit();
            assert_eq!(limit(None).0, 12_000);
        }
    }

    struct TestDataDir(PathBuf);

    impl TestDataDir {
        fn new() -> Self {
            let path = env::temp_dir().join(format!("sniper-platform-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDataDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn replaces_existing_file_and_syncs_directory() {
        let root = env::temp_dir()
            .join(format!("sniper-platform-{}", uuid::Uuid::new_v4()))
            .join("space 한글");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("state.json");
        let temp = root.join("state.tmp");
        fs::write(&target, "old").unwrap();
        fs::write(&temp, "new").unwrap();
        fs::File::options()
            .write(true)
            .open(&temp)
            .unwrap()
            .sync_all()
            .unwrap();
        rename(&temp, &target).unwrap();
        sync_directory(&root).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert!(!temp.exists());
        // Rejecting a non-directory is specific to the Windows arm, which has to
        // check because it cannot fsync a directory handle at all. On Unix the
        // idiomatic implementation is File::open(dir).sync_all(), and opening a
        // regular file and syncing it succeeds — there is nothing to fail on.
        #[cfg(windows)]
        assert!(sync_directory(&target).is_err());
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_replacement_source_preserves_existing_file() {
        let root = TestDataDir::new();
        let source = root.0.join("missing.tmp");
        let target = root.0.join("settings.json");
        fs::write(&target, b"old complete settings").unwrap();

        assert!(rename(&source, &target).is_err());

        assert_eq!(fs::read(&target).unwrap(), b"old complete settings");
        assert!(!source.exists());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn invalid_replacement_destination_preserves_both_files() {
        let root = TestDataDir::new();
        let source = root.0.join("settings.tmp");
        let target = root.0.join("settings.json");
        fs::write(&source, b"new complete settings").unwrap();
        fs::write(&target, b"old complete settings").unwrap();

        for destination in [
            root.0.join("missing").join("settings.json"),
            // A truncated NUL-terminated path would overwrite the existing file.
            root.0.join("settings.json\0ignored"),
        ] {
            assert!(rename(&source, &destination).is_err());
            assert_eq!(fs::read(&source).unwrap(), b"new complete settings");
            assert_eq!(fs::read(&target).unwrap(), b"old complete settings");
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
        }
    }

    #[test]
    fn file_over_populated_directory_preserves_both() {
        let root = TestDataDir::new();
        let file = root.0.join("settings.json");
        let directory = root.0.join("settings-directory");
        fs::write(&file, b"complete settings").unwrap();
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("marker"), b"keep directory contents").unwrap();

        assert!(
            rename(&file, &directory).is_err(),
            "a file must not replace a populated directory"
        );
        assert_eq!(fs::read(&file).unwrap(), b"complete settings");
        assert_eq!(
            fs::read(directory.join("marker")).unwrap(),
            b"keep directory contents"
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
    }

    // MoveFileExW can replace a file with a directory before the POSIX fallback.
    // Only Unix guarantees rejection for this direction:
    // https://doc.rust-lang.org/std/fs/fn.rename.html#platform-specific-behavior
    #[cfg(unix)]
    #[test]
    fn directory_over_file_preserves_both_on_unix() {
        let root = TestDataDir::new();
        let file = root.0.join("settings.json");
        let directory = root.0.join("settings-directory");
        fs::write(&file, b"complete settings").unwrap();
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("marker"), b"keep directory contents").unwrap();

        assert!(
            rename(&directory, &file).is_err(),
            "a directory must not replace a file on Unix"
        );
        assert_eq!(fs::read(&file).unwrap(), b"complete settings");
        assert_eq!(
            fs::read(directory.join("marker")).unwrap(),
            b"keep directory contents"
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
    }

    #[test]
    fn replaces_unicode_filenames_in_long_paths() {
        let root = TestDataDir::new();
        let mut directory = root.0.join("space 한글 😀");
        for index in 0..4 {
            directory = directory.join(format!("segment-{index}-{}", "a".repeat(60)));
        }
        fs::create_dir_all(&directory).unwrap();
        assert!(directory.to_string_lossy().chars().count() > 260);
        let source = directory.join("設定 e\u{301} 😀.tmp");
        let target = directory.join("環境 설정 🐻.json");
        fs::write(&source, b"new complete settings").unwrap();
        fs::write(&target, b"old complete settings").unwrap();

        rename(&source, &target).unwrap();
        sync_directory(&directory).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new complete settings");
        assert!(!source.exists());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn resolves_current_live_process() {
        assert_eq!(
            running_process_path(std::process::id()),
            Some(env::current_exe().unwrap())
        );
        assert!(running_process_path(0).is_none());
    }
}
