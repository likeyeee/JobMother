use fs2::FileExt;
use std::fs::{self, File, OpenOptions};
use std::path::Path;

/// Exclusive per-data-directory desktop instance lock (`./data/desktop.lock`).
/// Avoids `%APPDATA%` writes and lets distinct portable copies run independently.
pub struct SingleInstanceLock {
    _file: File,
}

impl SingleInstanceLock {
    pub fn acquire(data_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(data_dir)
            .map_err(|err| format!("无法创建便携数据目录 {}: {err}", data_dir.display()))?;
        let path = data_dir.join("desktop.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| format!("无法打开实例锁文件 {}: {err}", path.display()))?;
        file.try_lock_exclusive()
            .map_err(|_| "已有另一个 JobMother 实例正在使用当前数据目录。".to_string())?;
        Ok(Self { _file: file })
    }
}

impl Drop for SingleInstanceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}
