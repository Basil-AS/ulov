//! Общее для тестов и примера `dump`.
#![allow(dead_code)]

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Map, Value, json};
use ulov_filedb::{Db, bucket_path, gotime};

/// Открывает базу в каталоге Data (старую — переносит) и отдаёт её содержимое.
pub fn dump(data_dir: &Path) -> Value {
    let db = Db::open(ulov_config::Config::defaults(), data_dir).unwrap();
    let keys: Map<String, Value> = db
        .master_entries()
        .into_iter()
        .map(|(key, info)| {
            let entry = json!({
                "updateTime": gotime::format_rfc3339_nano(info.update_time),
                "fileTime": info.file_time,
                "bucket": db.open_read(&key).unwrap(),
            });
            (key, entry)
        })
        .collect();
    let ordered: Vec<String> = db
        .entries_after(i64::MIN)
        .map(|e| e.key.to_string())
        .collect();
    json!({"keys": keys, "ordered": ordered, "lastUpdate": db.last_update_db()})
}

/// Копирует дерево каталогов.
pub fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(data).unwrap();
    gz.finish().unwrap()
}

/// Файл бакета старой базы.
pub fn old_bucket(data_dir: &Path, levels: i64, key: &str, data: &[u8]) {
    let path = bucket_path(data_dir, levels, key);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}
