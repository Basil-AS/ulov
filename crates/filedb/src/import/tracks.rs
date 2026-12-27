//! Перенос дорожек — файлов `Data/tracks/<2>/<1>/<37>`, имя пути — infohash — в
//! таблицу базы. Как и у раздач, один раз, и старые файлы не меняются.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::Connection;

use crate::fsutil;
use crate::store::{self, Dict, Packer, Result, Store};
use crate::tracks::{InfoHash, hash_text, info_hash, marshal_model, parse_model};

/// По стольким файлам строится словарь.
const SAMPLED: usize = 10_000;

/// Столько файлов читается за раз.
const PORTION: usize = 4_000;

/// Заводит в базе таблицу дорожек и переносит в неё файлы, если они есть.
pub(crate) fn run(data_dir: &Path, store: &Store) -> Result<()> {
    let start = Instant::now();
    let root = data_dir.join("tracks");
    let files = files(&root);
    if !files.is_empty() {
        tracing::info!("database: moving Data/tracks into {}", store::FILE);
    }
    let samples: Vec<Vec<u8>> = files
        .iter()
        .step_by((files.len() / SAMPLED).max(1))
        .filter_map(|hash| tracks(&root, hash).ok())
        .collect();
    let dict = store::train(&samples)?;
    let moved = store.add_tracks_table(dict.clone(), |conn| {
        copy(&root, &files, dict.as_deref(), conn)
    })?;
    if !files.is_empty() {
        tracing::info!(
            "database: moved tracks of {moved} releases in {:.0?}; Data/tracks is no longer used",
            start.elapsed()
        );
    }
    if moved < files.len() {
        tracing::warn!(
            "database: {} old files of tracks could not be read and were left behind",
            files.len() - moved
        );
    }
    Ok(())
}

fn path(root: &Path, hash: &InfoHash) -> PathBuf {
    let hash = hash_text(hash);
    root.join(&hash[..2]).join(&hash[2..3]).join(&hash[3..])
}

/// Раздачи, у которых есть файл, по порядку. Остальное в каталоге — не дорожки.
fn files(root: &Path) -> Vec<InfoHash> {
    let mut found = Vec::new();
    fsutil::walk_files(root, &mut |file| {
        let name: String = file
            .strip_prefix(root)
            .iter()
            .flat_map(|p| p.iter())
            .map(|part| part.to_string_lossy())
            .collect();
        found.extend(info_hash(&name));
    });
    found
}

/// Дорожки из файла в том виде, в каком их хранит база.
fn tracks(root: &Path, hash: &InfoHash) -> std::result::Result<Vec<u8>, String> {
    let body = fs::read(path(root, hash)).map_err(|e| e.to_string())?;
    let streams = parse_model(&body)?;
    if streams.is_empty() {
        return Err("no tracks".into());
    }
    Ok(marshal_model(&streams).into_bytes())
}

/// Читает и сжимает файлы в несколько потоков, пишет по порядку: таблица лежит по
/// infohash, и так её страницы заполняются целиком. Отдаёт, сколько перенесено.
fn copy(root: &Path, files: &[InfoHash], dict: Option<&[u8]>, conn: &Connection) -> Result<usize> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let pack = |files: &[InfoHash]| -> Result<Vec<(InfoHash, Vec<u8>)>> {
        let mut packer = Packer::new(dict.map(|d| (Dict::Tracks, d)))?;
        let mut rows = Vec::with_capacity(files.len());
        for hash in files {
            match tracks(root, hash) {
                Ok(json) => rows.push((*hash, packer.pack_json(&json)?)),
                Err(e) => tracing::warn!("database: {}: {e}", path(root, hash).display()),
            }
        }
        Ok(rows)
    };
    let mut moved = 0;
    for portion in files.chunks(PORTION) {
        let packed: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = portion
                .chunks(portion.len().div_ceil(threads))
                .map(|part| scope.spawn(|| pack(part)))
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect::<Result<_>>()
        })?;
        for (hash, body) in packed.iter().flatten() {
            store::tracks::insert(conn, hash, body)?;
            moved += 1;
        }
    }
    Ok(moved)
}
