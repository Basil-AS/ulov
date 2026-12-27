//! Дорожки раздач: infohash и сжатый JSON `{"streams": [...]}` со своим словарём.
//!
//! Таблицы нет ни в новой базе, ни в базе 1.1.0: её заводит перенос файлов
//! `Data/tracks` ([`Store::add_tracks_table`]). Прежней версии она не мешает, поэтому
//! номер схемы не менялся.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{Base, DbError, Dict, Packer, Result, Store, add_dict};
use crate::lock;
use crate::tracks::{FfStream, InfoHash, parse_model};

const TABLE: &str = "CREATE TABLE tracks(hash BLOB PRIMARY KEY, body BLOB NOT NULL) WITHOUT ROWID;";

pub(crate) fn insert(conn: &Connection, hash: &InfoHash, body: &[u8]) -> Result<()> {
    conn.prepare_cached("INSERT OR REPLACE INTO tracks VALUES(?1, ?2)")?
        .execute(params![hash, body])?;
    Ok(())
}

impl Base {
    pub fn tracks(&self, hash: &InfoHash) -> Result<Option<Vec<FfStream>>> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare_cached("SELECT body FROM tracks WHERE hash=?1")?;
            let mut rows = q.query([hash])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let bad = |reason: String| DbError::Record {
                url: format!("tracks of {}", crate::tracks::hash_text(hash)),
                reason,
            };
            let body = row.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?;
            let json = unpacker.json(self, body, bad)?;
            parse_model(json).map(Some).map_err(bad)
        })
    }

    pub fn has_tracks(&self, hash: &InfoHash) -> Result<bool> {
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached("SELECT 1 FROM tracks WHERE hash=?1")?
                .exists([hash])?)
        })
    }

    pub fn track_count(&self) -> Result<usize> {
        let count: i64 = self
            .read(|conn, _| Ok(conn.query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))?))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// До `limit` списков дорожек в JSON — для словаря.
    pub(super) fn track_samples(&self, limit: i64) -> Result<Vec<Vec<u8>>> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare("SELECT body FROM tracks LIMIT ?1")?;
            let mut rows = q.query([limit])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let body = row.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?;
                let bad = |reason| DbError::Record {
                    url: "tracks".into(),
                    reason,
                };
                out.push(unpacker.json(self, body, bad)?.to_vec());
            }
            Ok(out)
        })
    }
}

impl Store {
    pub fn save_tracks(&self, hash: &InfoHash, json: &[u8]) -> Result<()> {
        let mut writer = lock(&self.writer);
        let body = writer.tracks.pack_json(json)?;
        insert(&writer.conn, hash, &body)
    }

    pub fn has_tracks_table(&self) -> Result<bool> {
        self.read(|conn, _| {
            Ok(conn
                .prepare("SELECT 1 FROM sqlite_schema WHERE name='tracks'")?
                .query_row([], |_| Ok(()))
                .optional()?
                .is_some())
        })
    }

    /// Заводит таблицу, наполняет её (`fill`) и запоминает словарь — всё одной
    /// транзакцией: оборванный перенос следующий запуск начнёт заново.
    pub fn add_tracks_table<T>(
        &self,
        dict: Option<Vec<u8>>,
        fill: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut writer = lock(&self.writer);
        let tx = writer
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(TABLE)?;
        if let Some(dict) = &dict {
            add_dict(&tx, Dict::Tracks, dict)?;
        }
        let done = fill(&tx)?;
        tx.commit()?;
        // Журнал после переноса — десятки мегабайт, и сам он не уменьшится.
        let sql = "PRAGMA wal_checkpoint(TRUNCATE)";
        writer.conn.query_row(sql, [], |_| Ok(()))?;
        if let Some(dict) = dict {
            writer.tracks = Packer::new(Some((Dict::Tracks, &dict)))?;
            self.remember_dict(Dict::Tracks, dict);
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Перенос оборвался — таблицы нет, и следующий запуск начнёт его заново.
    #[test]
    fn a_failed_import_leaves_no_table() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join(super::super::FILE)).unwrap();
        let failed = store.add_tracks_table(Some(vec![1; 100]), |conn| -> Result<()> {
            insert(conn, &[1; 20], b"x")?;
            Err(DbError::Version(0))
        });
        assert!(failed.is_err());
        assert!(!store.has_tracks_table().unwrap());
        assert!(crate::read(&store.dicts).is_empty());
        store.add_tracks_table(None, |_| Ok(())).unwrap();
        assert!(store.has_tracks_table().unwrap());
        assert_eq!(store.track_count().unwrap(), 0);
    }
}
