//! Служебные обходы базы для `/dev/*`: `FindCorrupt`, `RemoveNullValues`,
//! `FindDuplicateKeys`, `FindEmptySearchFields`, `MigrateTorrentToNewKey`
//! (`filedb/admin.go`) и восстановление бакетов из ежедневных копий базы
//! (`filedb/restore.go`).
//!
//! Ключи обходятся по порядку, записи бакета — по адресу. У Go это обход карт,
//! поэтому выборки (`sample`) при числе находок больше размера выборки у него
//! случайны, а здесь — первые по порядку.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::backup::copies_of_days;
use crate::db::{Db, whole};
use crate::gostr;
use crate::keys::Key;
use crate::store::{Base, Change, DbError};
use crate::value::{Torrent, as_string, torrent_time};

/// Копия бакета в базе одного из прошлых дней (`SnapshotCandidate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotCandidate {
    pub date: String,
    pub path: String,
    pub readable: bool,
    pub records: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Итог восстановления одного ключа (`BucketRestoreOutcome`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BucketRestoreOutcome {
    pub key: String,
    pub restored: bool,
    #[serde(rename = "restoredFrom", skip_serializing_if = "String::is_empty")]
    pub restored_from: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub records: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn sample_entry(key: &str, url: &str, t: &Torrent, fields: &[&str]) -> Value {
    let mut m = Map::new();
    m.insert("fdbKey".into(), Value::String(key.to_owned()));
    m.insert("url".into(), Value::String(url.to_owned()));
    for f in fields {
        m.insert((*f).into(), t.get(*f).cloned().unwrap_or(Value::Null));
    }
    Value::Object(m)
}

fn counted(count: usize, sample: Vec<Value>) -> Value {
    json!({"count": count, "sample": sample})
}

/// Только цифры ASCII, и хотя бы одна (`allDigits`).
fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

impl Db {
    /// `FindCorrupt`: бакеты, где хоть что-то не читается, записи `null`
    /// и записи без трекера, имени или оригинального имени.
    pub fn find_corrupt(&self, sample_size: i64) -> Value {
        let sample_size = if sample_size <= 0 {
            20
        } else {
            sample_size as usize
        };
        let mut total = 0usize;
        let (mut unreadable, mut unreadable_sample) = (0usize, Vec::new());
        let (mut nulls, mut null_sample) = (0usize, Vec::new());
        let (mut no_tracker, mut no_tracker_sample) = (0usize, Vec::new());
        let (mut no_name, mut no_name_sample) = (0usize, Vec::new());
        let (mut no_orig, mut no_orig_sample) = (0usize, Vec::new());
        for key in self.sorted_master_keys() {
            let bucket = match self.store.intact_bucket(&key) {
                Ok(b) => b,
                Err(e) => {
                    unreadable += 1;
                    if unreadable_sample.len() < sample_size {
                        unreadable_sample.push(json!({"fdbKey": key, "error": e.to_string()}));
                    }
                    continue;
                }
            };
            for (url, t) in &bucket {
                total += 1;
                let Some(t) = t else {
                    nulls += 1;
                    if null_sample.len() < sample_size {
                        null_sample.push(json!({"fdbKey": key, "url": url}));
                    }
                    continue;
                };
                let blank = |f: &str| as_string(t.get(f)).trim().is_empty();
                for (field, count, sample) in [
                    ("trackerName", &mut no_tracker, &mut no_tracker_sample),
                    ("name", &mut no_name, &mut no_name_sample),
                    ("originalname", &mut no_orig, &mut no_orig_sample),
                ] {
                    if blank(field) {
                        *count += 1;
                        if sample.len() < sample_size {
                            sample.push(sample_entry(&key, url, t, &["title"]));
                        }
                    }
                }
            }
        }
        json!({
            "ok": true,
            "totalFdbKeys": self.key_count(),
            "totalTorrents": total,
            "corrupt": {
                "unreadableBucket": counted(unreadable, unreadable_sample),
                "nullValue": counted(nulls, null_sample),
                "missingName": counted(no_name, no_name_sample),
                "missingOriginalname": counted(no_orig, no_orig_sample),
                "missingTrackerName": counted(no_tracker, no_tracker_sample),
            },
        })
    }

    /// `RemoveNullValues`: убирает записи `null`; возвращает (сколько записей,
    /// сколько бакетов). Время ключей прежнее.
    pub fn remove_null_values(&self) -> Result<(usize, usize), DbError> {
        let (mut removed, mut affected) = (0usize, 0usize);
        for (entry, bucket) in self.buckets() {
            if bucket.values().all(Option::is_some) {
                continue;
            }
            let _guard = self.lock_key(&entry.key);
            let bucket = self.open_read(&entry.key)?;
            let nulls: BTreeMap<&str, Change<'_>> = bucket
                .iter()
                .filter(|(_, t)| t.is_none())
                .map(|(url, _)| (url.as_str(), Change::Remove))
                .collect();
            self.save(&entry.key, &nulls, false, None)?;
            removed += nulls.len();
            affected += 1;
        }
        Ok((removed, affected))
    }

    /// `FindDuplicateKeys`: ключи, у которых имя и оригинальное имя совпадают без
    /// учёта регистра; `exclude_numeric` пропускает имена из одних цифр, `tracker`
    /// оставляет бакеты, где есть запись этого трекера.
    pub fn find_duplicate_keys(&self, tracker: &str, exclude_numeric: bool) -> Value {
        let tracker = tracker.trim();
        let mut keys = Vec::new();
        for key in self.sorted_master_keys() {
            let (name, orig) = key.split_once(':').unwrap_or((&key, ""));
            if !key.contains(':') || !gostr::equal_fold(name, orig) {
                continue;
            }
            if exclude_numeric && all_digits(name) {
                continue;
            }
            let Ok(bucket) = self.open_read(&key) else {
                continue;
            };
            if !tracker.is_empty()
                && !bucket.values().any(|t| {
                    let name = t.as_ref().and_then(|t| t.get("trackerName"));
                    gostr::equal_fold(&as_string(name), tracker)
                })
            {
                continue;
            }
            keys.push(json!({"key": key, "count": bucket.len()}));
        }
        json!({"ok": true, "count": keys.len(), "keys": keys})
    }

    /// `FindEmptySearchFields`: записи с пустым `_sn`, `_so` или обоими.
    pub fn find_empty_search_fields(&self, sample_size: i64) -> Value {
        let sample_size = if sample_size <= 0 {
            20
        } else {
            sample_size as usize
        };
        let mut total = 0usize;
        let (mut sn, mut sn_sample) = (0usize, Vec::new());
        let (mut so, mut so_sample) = (0usize, Vec::new());
        let (mut both, mut both_sample) = (0usize, Vec::new());
        for key in self.sorted_master_keys() {
            let Ok(bucket) = self.open_read(&key) else {
                continue;
            };
            for (url, t) in &bucket {
                total += 1;
                let Some(t) = t else {
                    continue;
                };
                let empty_sn = as_string(t.get("_sn")).trim().is_empty();
                let empty_so = as_string(t.get("_so")).trim().is_empty();
                let (count, sample) = match (empty_sn, empty_so) {
                    (true, true) => (&mut both, &mut both_sample),
                    (true, false) => (&mut sn, &mut sn_sample),
                    (false, true) => (&mut so, &mut so_sample),
                    (false, false) => continue,
                };
                *count += 1;
                if sample.len() < sample_size {
                    sample.push(sample_entry(
                        &key,
                        url,
                        t,
                        &["title", "name", "originalname"],
                    ));
                }
            }
        }
        json!({
            "ok": true,
            "totalFdbKeys": self.key_count(),
            "totalTorrents": total,
            "emptySearchFields": {
                "emptySn": counted(sn, sn_sample),
                "emptySo": counted(so, so_sample),
                "emptyBoth": counted(both, both_sample),
                "total": sn + so + both,
            },
        })
    }

    /// `MigrateTorrentToNewKey`: дописывает запись в бакет `new_key`; убрать её из
    /// прежнего — дело вызывающего. Время бакета — `updateTime` записи.
    ///
    /// Адрес — поле `url`, а если его нет — `url_key`, адрес, под которым запись
    /// лежала. Go в этом случае запись не переносит, а вызывающий её уже убрал:
    /// запись пропадает.
    ///
    /// Не вызывайте с замком ключа на руках: Go-шные `/dev/fix*` так делают, и если
    /// оба ключа попадут в одну группу замков, процесс зависает.
    pub fn migrate_torrent_to_new_key(
        &self,
        t: Arc<Torrent>,
        url_key: &str,
        new_key: &str,
    ) -> Result<(), DbError> {
        if new_key.is_empty() || !new_key.contains(':') {
            return Ok(());
        }
        let (mut bucket, guard) = self.open_locked(new_key)?;
        let url = match as_string(t.get("url")) {
            u if u.is_empty() => url_key.to_owned(),
            u => u.into_owned(),
        };
        if url.is_empty() {
            return Ok(());
        }
        let at = torrent_time(&t, "updateTime");
        bucket.insert(url, Some(t));
        self.save_bucket_locked(&guard, new_key, bucket, at)
    }

    /// `SnapshotsForKey`: все копии базы с этим бакетом, от новых к старым; у
    /// каждой — читается ли он и сколько в нём записей.
    pub fn snapshots_for_key(&self, key: &str) -> Vec<SnapshotCandidate> {
        let mut out = Vec::new();
        for (date, path) in copies_of_days(self.data_dir()) {
            let read = Base::open(&path).and_then(|copy| copy.intact_bucket(key));
            let (records, error) = match read {
                // В тот день этого имени ещё не было.
                Ok(bucket) if bucket.is_empty() => continue,
                Ok(bucket) => (bucket.len(), String::new()),
                Err(e) => (0, e.to_string()),
            };
            out.push(SnapshotCandidate {
                date,
                path: path.display().to_string(),
                readable: error.is_empty(),
                records,
                error,
            });
        }
        out
    }

    /// `RestoreBucketFromSnapshot`: бакет из копии базы — на место нынешнего. Пустая
    /// `date` — самая новая копия, где он читается.
    pub fn restore_bucket_from_snapshot(
        &self,
        key: &str,
        date: &str,
    ) -> Result<SnapshotCandidate, String> {
        if key.trim().is_empty() || !key.contains(':') {
            return Err("filedb: key required, format name:originalname".into());
        }
        let pick = self
            .snapshots_for_key(key)
            .into_iter()
            .find(|c| c.readable && (date.is_empty() || c.date == date));
        let Some(pick) = pick else {
            return Err(if date.is_empty() {
                format!("filedb: no snapshot holds a readable copy of {key}")
            } else {
                format!("filedb: no readable copy of {key} in snapshot {date}")
            });
        };
        let restore = || {
            let bucket = Base::open(pick.path.as_ref())?.bucket(key)?;
            let _guard = self.lock_key(key);
            // Ключа в базе уже нет — время «сейчас».
            self.save(key, &whole(&bucket), true, Some(self.key_time(key)))
        };
        restore().map_err(|e| e.to_string())?;
        Ok(pick)
    }

    /// `UnreadableKeys`: ключи, у которых не читается хоть одна запись (то же, что
    /// `unreadableBucket` в [`Db::find_corrupt`]).
    pub fn unreadable_keys(&self) -> Vec<Key> {
        self.sorted_master_keys()
            .into_iter()
            .filter(|k| self.store.intact_bucket(k).is_err())
            .collect()
    }

    /// `RestoreAllUnreadable`: восстанавливает каждый нечитаемый бакет; неудача с
    /// одним ключом не останавливает остальные.
    pub fn restore_all_unreadable(&self, date: &str) -> Vec<BucketRestoreOutcome> {
        self.unreadable_keys()
            .into_iter()
            .map(|key| match self.restore_bucket_from_snapshot(&key, date) {
                Ok(p) => BucketRestoreOutcome {
                    key: key.to_string(),
                    restored: true,
                    restored_from: p.date,
                    records: p.records,
                    error: String::new(),
                },
                Err(error) => BucketRestoreOutcome {
                    key: key.to_string(),
                    restored: false,
                    restored_from: String::new(),
                    records: 0,
                    error,
                },
            })
            .collect()
    }
}
