//! Файловые операции.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use ulov_config::UnixMode;

/// `os.MkdirAll(dir, 0o755)`: каталоги создаются с правами 0755 (до umask), как у Go.
pub(crate) fn create_dir_all(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .unix_mode(0o755)
        .create(dir)
}

/// `path` + `suffix` без преобразования в строку.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Файл — на диск. Открыт на запись, хотя пишет в него не эта функция: иначе Windows
/// отвечает «Access is denied».
pub(crate) fn sync(path: &Path) -> io::Result<()> {
    File::options().write(true).open(path)?.sync_all()
}

/// Все файлы под `root` в лексическом порядке. Символические ссылки не раскрываются:
/// ссылка на каталог считается файлом. Недоступное пропускается.
pub(crate) fn walk_files(root: &Path, visit: &mut dyn FnMut(&Path)) {
    if !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
        visit(root);
        return;
    }
    let mut entries: Vec<PathBuf> = match fs::read_dir(root) {
        Ok(dir) => dir.filter_map(|e| Some(e.ok()?.path())).collect(),
        Err(_) => return,
    };
    entries.sort();
    for entry in entries {
        walk_files(&entry, visit);
    }
}
