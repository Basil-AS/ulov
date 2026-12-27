//! Перенос старой базы — файлов `Data/fdb` и индекса `Data/masterDb.bz` — в
//! `Data/ulov.db`. Идёт один раз, при первом запуске. Старые файлы не меняются: с
//! ними можно вернуться на прежнюю версию.
//!
//! Новая база собирается рядом, под другим именем, и получает своё, только когда
//! готова: прерванный перенос начинается заново.

mod bucket;
mod master;
pub(crate) mod tracks;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::fsutil;
use crate::gotime::{self, GoTime};
use crate::keys;
use crate::store::{self, Dict, Packer, Record, Result};
use crate::value::{Bucket, torrent_key, torrent_time};

/// Из стольких бакетов берутся записи для словаря.
const SAMPLED: usize = 20_000;

/// Есть ли что переносить.
pub(crate) fn has_old_files(data_dir: &Path) -> bool {
    fs::read_dir(data_dir.join("fdb")).is_ok_and(|mut d| d.next().is_some())
}

/// Переносит базу из `data_dir` в новый файл `target`.
pub(crate) fn run(data_dir: &Path, target: &Path) -> Result<()> {
    let start = Instant::now();
    tracing::info!("database: moving Data/fdb into {}", target.display());
    let part = fsutil::with_suffix(target, ".import");
    for old in [&part, &fsutil::with_suffix(&part, "-journal")] {
        let _ = fs::remove_file(old);
    }
    let old = OldBase {
        data_dir,
        levels: path_levels(data_dir)?,
    };
    let mut keys = old.keys()?;
    keys.sort_unstable();

    let conn = Connection::open(&part)?;
    // Обрыв посреди переноса — это новый перенос, а не починка.
    conn.pragma_update(None, "journal_mode", "OFF")?;
    conn.pragma_update(None, "synchronous", "OFF")?;
    conn.pragma_update(None, "cache_size", -64_000)?;
    store::create_tables(&conn)?;
    let moved = old.copy(&keys, &conn)?;
    store::create_indexes(&conn)?;
    conn.close().map_err(|(_, e)| e)?;
    fsutil::sync(&part)?;
    fs::rename(&part, target)?;
    tracing::info!(
        "database: moved {} releases under {} names in {:.0?}; Data/fdb and masterDb.bz are no longer used",
        moved.releases,
        moved.names,
        start.elapsed()
    );
    if moved.unreadable > 0 {
        tracing::warn!(
            "database: {} old files could not be read and were left behind",
            moved.unreadable
        );
    }
    Ok(())
}

#[derive(Default)]
struct Moved {
    names: usize,
    releases: usize,
    unreadable: usize,
}

/// Раскладка файлов (`fdbPathLevels` прежних версий): каталоги с именем из одного
/// знака — 1, из двух — 2.
fn path_levels(data_dir: &Path) -> Result<i64> {
    for dir in fs::read_dir(data_dir.join("fdb"))? {
        let name = dir?.file_name();
        if name.len() <= 2 && name.to_str().is_some_and(is_hex) {
            return Ok(name.len() as i64);
        }
    }
    Ok(2)
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit())
}

struct OldBase<'a> {
    data_dir: &'a Path,
    levels: i64,
}

impl OldBase<'_> {
    fn path(&self, key: &str) -> PathBuf {
        keys::bucket_path(self.data_dir, self.levels, key)
    }

    /// Ключи и время их изменения. Индекса нет или он не читается — ключи берутся
    /// из самих раздач.
    fn keys(&self) -> Result<Vec<(String, i64)>> {
        let path = self.data_dir.join("masterDb.bz");
        let index = match master::read_master_db(&path) {
            Ok(index) => index,
            Err(e) => {
                tracing::warn!("database: {}: {e}", path.display());
                master::Master::new()
            }
        };
        let mut keys: HashMap<String, i64> = index
            .into_iter()
            .filter(|(key, _)| !key.trim().is_empty())
            .map(|(key, info)| (key, file_time(info)))
            .collect();
        let rebuild = keys.is_empty();
        let known: HashSet<u128> = keys.keys().map(|k| keys::md5_number(k)).collect();
        fsutil::walk_files(&self.data_dir.join("fdb"), &mut |path| {
            // Индекс писался реже файлов: после убитого процесса файл есть, а
            // ключа нет. Недописанные и чужие файлы — не бакеты.
            if keys::md5_from_path(path).is_none_or(|md5| known.contains(&md5)) {
                return;
            }
            let Ok(bucket) = bucket::read_bucket_file(path) else {
                return;
            };
            for t in bucket.values().flatten() {
                let key = torrent_key(t);
                // Под этим именем раздача уже есть, а файл — от прежнего.
                if key == ":" || self.path(&key) != path {
                    continue;
                }
                let at = if rebuild {
                    gotime::to_file_time_utc(torrent_time(t, "updateTime"))
                } else {
                    gotime::to_file_time_utc(GoTime::now())
                };
                let newest = keys.entry(key).or_insert(at);
                *newest = at.max(*newest);
            }
        });
        Ok(keys.into_iter().collect())
    }

    /// Бакет старой базы; файла нет — пустой.
    fn bucket(&self, key: &str) -> std::io::Result<Bucket> {
        match bucket::read_bucket_file(&self.path(key)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Bucket::new()),
            read => read,
        }
    }

    /// Словарь для сжатия по записям, взятым из всей базы.
    fn dictionary(&self, keys: &[(String, i64)]) -> Result<Option<Vec<u8>>> {
        let mut samples = Vec::new();
        for (key, _) in keys.iter().step_by((keys.len() / SAMPLED).max(1)) {
            let Ok(bucket) = self.bucket(key) else {
                continue;
            };
            for (url, t) in bucket.iter().take(3) {
                if let Some(t) = t {
                    samples.push(store::record_json(url, t)?);
                }
            }
        }
        store::train(&samples)
    }

    /// Читает файлы в несколько потоков и пишет раздачи в `conn`.
    fn copy(&self, keys: &[(String, i64)], conn: &Connection) -> Result<Moved> {
        let dict = self.dictionary(keys)?;
        if let Some(dict) = &dict {
            store::add_dict(conn, Dict::Releases, dict)?;
        }
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::sync_channel(1000);
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let threads: Vec<_> = (0..threads.min(8))
                .map(|_| {
                    let (tx, next, dict) = (tx.clone(), &next, dict.as_deref());
                    scope.spawn(move || -> Result<()> {
                        let mut packer = Packer::new(dict.map(|d| (Dict::Releases, d)))?;
                        while let Some((key, at)) = keys.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let rows = match self.bucket(key) {
                                Ok(bucket) => Some(pack(&bucket, &mut packer)?),
                                Err(e) => {
                                    let path = self.path(key);
                                    tracing::warn!("database: {key}: {}: {e}", path.display());
                                    None
                                }
                            };
                            // Принимать некому: запись кончилась ошибкой.
                            if tx.send((key, *at, rows)).is_err() {
                                break;
                            }
                        }
                        Ok(())
                    })
                })
                .collect();
            drop(tx);
            let moved = insert(conn, keys.len(), rx)?;
            for thread in threads {
                thread
                    .join()
                    .unwrap_or_else(|e| std::panic::resume_unwind(e))?;
            }
            Ok(moved)
        })
    }
}

type Rows = Vec<(String, Record)>;

fn pack(bucket: &Bucket, packer: &mut Packer) -> Result<Rows> {
    bucket
        .iter()
        .map(|(url, t)| Ok((url.clone(), packer.pack(url, t.as_deref())?)))
        .collect()
}

fn insert(
    conn: &Connection,
    total: usize,
    rows: mpsc::Receiver<(&String, i64, Option<Rows>)>,
) -> Result<Moved> {
    let mut moved = Moved::default();
    let mut trackers = HashMap::new();
    let (mut told, mut seen) = (Instant::now(), 0usize);
    let tx = conn.unchecked_transaction()?;
    for (key, at, rows) in rows {
        seen += 1;
        if told.elapsed() >= Duration::from_secs(10) {
            told = Instant::now();
            tracing::info!("database: {seen} of {total} names read");
        }
        let Some(rows) = rows else {
            moved.unreadable += 1;
            continue;
        };
        if rows.is_empty() {
            continue;
        }
        let name = store::insert_name(&tx, key, at)?;
        moved.names += 1;
        for (n, (url, record)) in rows.iter().enumerate() {
            let Some(id) = store::release_row(name, n) else {
                break;
            };
            store::insert_release(&tx, &mut trackers, id, url, record)?;
            moved.releases += 1;
        }
    }
    tx.commit()?;
    Ok(moved)
}

/// Время ключа в FILETIME: у части записей индекса оно от эпохи C#.
fn file_time(info: master::Info) -> i64 {
    match info.file_time {
        0 => gotime::to_file_time_utc(info.update_time),
        ft => gotime::normalize_file_time(ft),
    }
}
