use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use thiserror::Error;

use crate::schema::{ensure_private_dir, set_private_file_permissions};

pub const WORKER_LOCK_FILE: &str = "worker.lock";
pub const LAUNCH_LOCK_FILE: &str = "launch.lock";

#[derive(Debug, Error)]
pub enum LockError {
    #[error("已有任务正在运行（锁文件被占用：{0}）")]
    Busy(PathBuf),
    #[error("锁文件操作失败：{0}")]
    Io(#[from] io::Error),
}

/// Exclusive cross-platform file lock guard (`worker.lock` / `launch.lock`).
/// Releases the OS lock automatically on drop.
#[derive(Debug)]
pub struct TaskLock {
    file: File,
    path: PathBuf,
}

impl TaskLock {
    /// Non-blocking acquire on `<directory>/worker.lock`.
    pub fn try_acquire(directory: &Path) -> Result<Self, LockError> {
        Self::try_acquire_named(directory, WORKER_LOCK_FILE)
    }

    /// Non-blocking acquire on an arbitrary lock filename within `directory`.
    pub fn try_acquire_named(directory: &Path, filename: &str) -> Result<Self, LockError> {
        ensure_private_dir(directory)?;
        let path = directory.join(filename);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let _ = set_private_file_permissions(&path);
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Self { file, path }),
            Err(err) if is_lock_contended(&err) => Err(LockError::Busy(path)),
            Err(err) => Err(LockError::Io(err)),
        }
    }

    /// Blocking exclusive acquire on an arbitrary lock filename within `directory`.
    pub fn acquire_blocking_named(directory: &Path, filename: &str) -> Result<Self, LockError> {
        ensure_private_dir(directory)?;
        let path = directory.join(filename);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let _ = set_private_file_permissions(&path);
        file.lock_exclusive()?;
        Ok(Self { file, path })
    }

    /// Path of the held lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TaskLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Returns `true` if another worker (process or handle) currently holds `worker.lock`.
pub fn is_active(directory: &Path) -> bool {
    let path = directory.join(WORKER_LOCK_FILE);
    if !path.exists() {
        return false;
    }
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(err) if is_lock_contended(&err) => return true,
        Err(_) => return false,
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(err) => is_lock_contended(&err),
    }
}

/// Alias matching legacy `boss_cli.control.task_lock`.
pub fn task_lock(directory: &Path) -> Result<TaskLock, LockError> {
    TaskLock::try_acquire(directory)
}

fn is_lock_contended(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::WouldBlock
        || err.kind() == fs2::lock_contended_error().kind()
    {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33)
        if matches!(err.raw_os_error(), Some(32 | 33)) {
            return true;
        }
    }
    false
}
