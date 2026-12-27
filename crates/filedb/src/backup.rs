//! Копии базы: `Data/backup/ulov-ДД-ММ-ГГГГ.db`, раз в день, хранятся три дня.

use std::fs;
use std::path::{Path, PathBuf};

use crate::db::Db;
use crate::store::{Base, DbError};
use crate::{fsutil, gotime, store};

/// Сколько дней хранить копии.
const KEEP_DAYS: i64 = 3;

const PARTIAL: &str = ".partial";

impl Db {
    /// Копия за сегодня, если её ещё нет, и уборка старых. Поиск и парсеры при этом
    /// работают.
    pub fn daily_copy(&self) -> Result<(), DbError> {
        let dir = self.data_dir().join("backup");
        let path = dir.join(format!("ulov-{}.db", gotime::local_date_today()));
        if !path.exists() {
            fsutil::create_dir_all(&dir)?;
            let part = fsutil::with_suffix(&path, PARTIAL);
            let _ = fs::remove_file(&part);
            let copied = self
                .store
                .copy_to(&part)
                .and_then(|()| Ok(fsutil::sync(&part)?))
                .and_then(|()| Ok(fs::rename(&part, &path)?));
            if copied.is_err() {
                let _ = fs::remove_file(&part);
            }
            copied?;
            tracing::info!("database: copy for today is {}", path.display());
        }
        prune(&dir, "ulov-", ".db");
        // Снимки и копии индекса прежних версий убирать больше некому.
        prune(&dir, "fdb-", "");
        prune(self.data_dir(), "masterDb_", ".bz");
        Ok(())
    }

    /// Копии базы каталога `data_dir` от новых к старым: дата и что в ней испорчено.
    /// Каждая читается целиком.
    pub fn copies(data_dir: &Path) -> Vec<(String, Option<String>)> {
        copies_of_days(data_dir)
            .into_iter()
            .map(|(date, path)| (date, damage(&path)))
            .collect()
    }

    /// Ставит на место базы самую новую целую копию или копию за день `date` и
    /// отдаёт её дату; `None` — такой нет. Прежний файл остаётся рядом как
    /// `ulov.db.damaged`. База при этом никем не должна быть открыта.
    pub fn restore_file(data_dir: &Path, date: &str) -> Result<Option<String>, DbError> {
        let copy = copies_of_days(data_dir)
            .into_iter()
            .filter(|(day, _)| date.is_empty() || day == date)
            .find(|(_, path)| damage(path).is_none());
        let Some((day, copy)) = copy else {
            return Ok(None);
        };
        let path = data_dir.join(store::FILE);
        let new = fsutil::with_suffix(&path, ".restore");
        fs::copy(&copy, &new)?;
        fsutil::sync(&new)?;
        // Журнал — часть испорченной базы: рядом с новой SQLite применил бы его к ней.
        for part in ["", "-wal", "-shm"] {
            let old = fsutil::with_suffix(&path, part);
            if old.exists() {
                fs::rename(&old, fsutil::with_suffix(&path, &format!(".damaged{part}")))?;
            }
        }
        fs::rename(&new, &path)?;
        Ok(Some(day))
    }
}

/// Что испорчено в копии базы.
fn damage(path: &Path) -> Option<String> {
    match Base::open(path).and_then(|copy| copy.check()) {
        Ok(found) => found.into_iter().next(),
        Err(e) => Some(e.to_string()),
    }
}

/// Копии прошлых дней от новых к старым: дата и файл.
pub(crate) fn copies_of_days(data_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut days = dated(&data_dir.join("backup"), "ulov-", ".db");
    days.sort_by_key(|(date, _)| std::cmp::Reverse(gotime::parse_dd_mm_yyyy(date)));
    days
}

/// Файлы и каталоги `<prefix>ДД-ММ-ГГГГ<suffix>`: дата и путь.
fn dated(dir: &Path, prefix: &str, suffix: &str) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let date = name.to_str()?.strip_prefix(prefix)?.strip_suffix(suffix)?;
            gotime::parse_dd_mm_yyyy(date)?;
            Some((date.to_owned(), entry.path()))
        })
        .collect()
}

/// Удаляет всё старше трёх дней и недописанное прерванными прогонами.
fn prune(dir: &Path, prefix: &str, suffix: &str) {
    let cutoff = gotime::local_days_ago(KEEP_DAYS);
    let old = dated(dir, prefix, suffix)
        .into_iter()
        .filter(|(date, _)| gotime::parse_dd_mm_yyyy(date).is_some_and(|t| t < cutoff));
    let partial = dated(dir, prefix, &format!("{suffix}{PARTIAL}"));
    for (_, path) in old.chain(partial) {
        if fs::remove_dir_all(&path).is_err() {
            let _ = fs::remove_file(&path);
        }
    }
}
