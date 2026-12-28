//! База раздач: чтение и запись бакетов — раздач под одним ключом `имя:оригинал`.
//! Хранение — [`crate::store`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use ulov_config::Config;

use crate::fdblog::FdbLog;
use crate::fulldetails::{needs_details, update_full_details};
use crate::gotime::{self, GoTime};
use crate::keys::Key;
use crate::store::{self, Change, DbError, Entry, Store};
use crate::tracks::info_hash_from_magnet;
use crate::value::{self, Bucket, Torrent};
use crate::{fsutil, import, lock, read, write};

/// Число замков на ключи. Ключ попадает в замок по хэшу FNV-1a, как в Go.
const KEY_SHARDS: usize = 256;

/// Когда ключ менялся. `file_time` — то же время в FILETIME: по нему идёт
/// синхронизация.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TorrentInfo {
    pub update_time: GoTime,
    pub file_time: i64,
}

impl TorrentInfo {
    fn at(file_time: i64) -> TorrentInfo {
        TorrentInfo {
            update_time: gotime::from_file_time_utc(file_time),
            file_time,
        }
    }
}

/// Ключ и время его изменения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterEntry {
    pub key: Key,
    pub value: TorrentInfo,
}

impl From<Entry> for MasterEntry {
    fn from(e: Entry) -> MasterEntry {
        MasterEntry {
            key: e.key,
            value: TorrentInfo::at(e.updated),
        }
    }
}

/// Замок ключа, взятый [`Db::open_locked`]. Пока он держится, раздачи этого ключа
/// никто другой не сохранит.
///
/// С замком на руках сохраняйте через [`Db::save_bucket_locked`]: `save_bucket` и
/// `save_draft` берут замок сами, и поток заблокирует сам себя.
pub struct KeyGuard<'a> {
    shard: usize,
    _guard: MutexGuard<'a, ()>,
}

pub struct Db {
    data_dir: PathBuf,
    config: RwLock<Arc<Config>>,
    pub(crate) store: Store,
    shards: Box<[Mutex<()>]>,
    /// Есть записанное, но ещё не перенесённое из журнала в базу.
    written: AtomicBool,
    /// Журнал изменений (`logFdb`); заводится при создании базы, как в Go, и
    /// перечитанный конфиг его не включает и не выключает.
    fdb_log: Option<FdbLog>,
}

fn shard_of(key: &str) -> usize {
    let mut h: u32 = 2_166_136_261;
    for b in key.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h as usize % KEY_SHARDS
}

/// Ошибка чтения там, где ответить нечем: в журнал, а итог пустой.
pub(crate) fn or_empty<T: Default>(r: Result<T, DbError>) -> T {
    r.unwrap_or_else(|e| {
        tracing::error!("{e}");
        T::default()
    })
}

/// Все записи бакета — новые версии.
pub(crate) fn whole(bucket: &Bucket) -> BTreeMap<&str, Change<'_>> {
    bucket
        .iter()
        .map(|(url, t)| (url.as_str(), Change::Set(t.as_deref())))
        .collect()
}

impl Db {
    /// Открывает базу в каталоге `data_dir` (обычно `Data`). Базы ещё нет, а файлы
    /// старой есть — сначала переносит их; на большой базе это минуты.
    pub fn open(config: Config, data_dir: impl Into<PathBuf>) -> Result<Db, DbError> {
        let data_dir: PathBuf = data_dir.into();
        fsutil::create_dir_all(&data_dir)?;
        let path = data_dir.join(store::FILE);
        if !path.exists() && import::has_old_files(&data_dir) {
            import::run(&data_dir, &path)?;
        }
        let fdb_log = config.log_fdb.then(|| {
            FdbLog::new(
                data_dir.join("log"),
                config.log_fdb_retention_days,
                config.log_fdb_max_size_mb,
                config.log_fdb_max_files,
            )
        });
        let store = Store::open(&path)?;
        if !store.has_tracks_table()? {
            import::tracks::run(&data_dir, &store)?;
        }
        Ok(Db {
            store,
            data_dir,
            config: RwLock::new(Arc::new(config)),
            shards: (0..KEY_SHARDS).map(|_| Mutex::new(())).collect(),
            written: AtomicBool::new(false),
            fdb_log,
        })
    }

    /// Что испорчено в самом файле базы (`PRAGMA quick_check`); пусто — он цел.
    pub fn check(&self) -> Result<Vec<String>, DbError> {
        self.store.check()
    }

    /// Вычисляемые поля записей (`prepareBucketDetails`).
    pub(crate) fn prepare_details<'a>(&self, records: impl Iterator<Item = &'a mut Arc<Torrent>>) {
        for t in records {
            // Запись, в которой нечего менять, остаётся общей с другими копиями бакета.
            if needs_details(t) {
                update_full_details(Arc::make_mut(t), Some(self));
            }
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&read(&self.config))
    }

    /// Подменяет конфиг (после сохранения из `/settings`).
    pub fn set_config(&self, config: Config) {
        *write(&self.config) = Arc::new(config);
    }

    /// Замок группы, в которую попадает ключ (`lockKey`).
    pub(crate) fn lock_key(&self, key: &str) -> MutexGuard<'_, ()> {
        lock(&self.shards[shard_of(key)])
    }

    /// Замки двух ключей сразу; всегда в одном порядке, чтобы два потока не ждали
    /// друг друга.
    pub(crate) fn lock_keys(&self, a: &str, b: &str) -> Vec<MutexGuard<'_, ()>> {
        let mut shards = vec![shard_of(a), shard_of(b)];
        shards.sort_unstable();
        shards.dedup();
        shards.into_iter().map(|n| lock(&self.shards[n])).collect()
    }

    // ------------------------------------------------------------ чтение

    /// Раздачи ключа; ключа нет — пустой бакет. Испорченная запись пропускается.
    pub fn open_read(&self, key: &str) -> Result<Bucket, DbError> {
        self.store.bucket(key)
    }

    /// То же под замком ключа, который держится до конца жизни [`KeyGuard`]: для
    /// тех, кто читает бакет, меняет и сохраняет целиком.
    pub fn open_locked(&self, key: &str) -> Result<(Bucket, KeyGuard<'_>), DbError> {
        let shard = shard_of(key);
        let guard = lock(&self.shards[shard]);
        let bucket = self.open_read(key)?;
        Ok((
            bucket,
            KeyGuard {
                shard,
                _guard: guard,
            },
        ))
    }

    /// Все бакеты, кроме нечитаемых, порциями: база целиком в памяти не нужна.
    /// Записанное за время обхода в него может попасть, а может и нет.
    pub fn buckets(&self) -> impl Iterator<Item = (MasterEntry, Bucket)> + '_ {
        self.numbered_buckets()
            .map(|(_, entry, bucket)| (entry, bucket))
    }

    /// [`Db::buckets`] вместе с номерами имён: тому, кто запоминает много имён, номер
    /// обходится дешевле ключа. Ключ по нему отдаёт [`Db::key`].
    pub fn numbered_buckets(&self) -> impl Iterator<Item = (i64, MasterEntry, Bucket)> + '_ {
        /// Имён в порции.
        const PORTION: i64 = 200;
        let last = or_empty(self.store.last_name());
        (0..last).step_by(PORTION as usize).flat_map(move |from| {
            let portion = or_empty(self.store.portion(from, from + PORTION));
            portion
                .into_iter()
                .filter_map(|(id, entry, bucket)| match bucket {
                    Ok(bucket) => Some((id, entry.into(), bucket)),
                    Err(e) => {
                        tracing::warn!("{}: {e}", entry.key);
                        None
                    }
                })
        })
    }

    /// Ключ имени с номером `id`; `None` — такого имени больше нет. Номер пропавшего
    /// имени потом может достаться другому.
    pub fn key(&self, id: i64) -> Result<Option<Key>, DbError> {
        self.store.key(id)
    }

    // ------------------------------------------------------------ запись

    /// Заменяет раздачи ключа. Пустой бакет — ключ исчезает. `updated_at` — время
    /// ключа; нулевое время Go значит «сейчас».
    ///
    /// Перед этим, ещё без замка, записям считаются качество, озвучки, сезоны
    /// и размер ([`update_full_details`]), как в Go-шном `SaveBucket`.
    pub fn save_bucket(
        &self,
        key: &str,
        mut bucket: Bucket,
        updated_at: GoTime,
    ) -> Result<(), DbError> {
        self.prepare_details(bucket.values_mut().flatten());
        let _guard = self.lock_key(key);
        self.save(key, &whole(&bucket), true, Some(updated_at))
    }

    /// [`Db::save_bucket`] под уже взятым замком (`SaveBucketUnlocked`).
    ///
    /// # Panics
    /// Если замок взят для ключа из другой группы — тогда сохранение не защищено.
    pub fn save_bucket_locked(
        &self,
        guard: &KeyGuard<'_>,
        key: &str,
        mut bucket: Bucket,
        updated_at: GoTime,
    ) -> Result<(), DbError> {
        self.prepare_details(bucket.values_mut().flatten());
        assert_eq!(
            guard.shard,
            shard_of(key),
            "KeyGuard взят для ключа из другой группы замков: {key}"
        );
        self.save(key, &whole(&bucket), true, Some(updated_at))
    }

    /// Меняет раздачи ключа; `replace` — остальные удаляет. `updated_at` — `None`,
    /// если время ключа прежнее. Только под замком ключа.
    pub(crate) fn save(
        &self,
        key: &str,
        changes: &BTreeMap<&str, Change<'_>>,
        replace: bool,
        updated_at: Option<GoTime>,
    ) -> Result<(), DbError> {
        if key.trim().is_empty() {
            return Ok(());
        }
        let updated = updated_at.map(|at| {
            let at = if at.is_zero() { GoTime::now() } else { at };
            gotime::to_file_time_utc(at)
        });
        let old = self.fdb_log.as_ref().map(|log| {
            // Прежняя версия не читается — пустая.
            (log, self.open_read(key).unwrap_or_default())
        });
        self.store.save(key, changes, replace, updated)?;
        self.note_written();
        if let Some((log, old)) = old {
            log.log_bucket_changes(key, &old, &self.open_read(key)?);
        }
        Ok(())
    }

    /// Есть что переносить из журнала в базу.
    pub(crate) fn note_written(&self) {
        self.written.store(true, Ordering::SeqCst);
    }

    /// Число попыток анализа дорожек (`ffprobe_tryingdata`) у записи `url` ключа
    /// `key` — вместо Go-шного `UpdateTorrentFfprobeInfo`. `false` — менять
    /// нечего: записи уже нет, в ней другая раздача (не `infohash`) или число то же.
    ///
    /// Осознанное отличие от Go: `updateTime` записи и время ключа прежние. Go
    /// ставит «сейчас», и каждая неудача поднимала бы старую раздачу в ленте
    /// Torznab и отдавала бы её клиентам `/sync`.
    pub fn set_ffprobe_attempt(
        &self,
        key: &str,
        url: &str,
        infohash: &str,
        attempt: i64,
    ) -> Result<bool, DbError> {
        let _guard = self.lock_key(key);
        let mut bucket = self.open_read(key)?;
        let Some(Some(t)) = bucket.get_mut(url) else {
            return Ok(false);
        };
        let magnet = value::as_string(t.get("magnet"));
        if info_hash_from_magnet(&magnet).as_deref() != Some(infohash)
            || value::as_int(t.get("ffprobe_tryingdata")) == attempt
        {
            return Ok(false);
        }
        let t = Arc::make_mut(t);
        t.insert("ffprobe_tryingdata".into(), attempt.into());
        let change = BTreeMap::from([(url, Change::Set(Some(t)))]);
        self.save(key, &change, false, None)?;
        Ok(true)
    }

    /// Переносит записанное из журнала в базу: отключение питания его уже не
    /// тронет. Раз в 30 с из фонового цикла и при остановке.
    pub fn checkpoint(&self) -> Result<(), DbError> {
        if self.written.swap(false, Ordering::SeqCst) {
            self.store.checkpoint()?;
            if let Some(log) = &self.fdb_log {
                log.cleanup();
            }
        }
        Ok(())
    }

    /// Словарь для сжатия, если базе он уже нужен.
    pub fn train_dictionary(&self) -> Result<bool, DbError> {
        self.store.train()
    }

    /// Буфер журнала изменений на диск (`FlushFdbLog`).
    pub fn flush_fdb_log(&self) {
        if let Some(log) = &self.fdb_log {
            log.flush();
        }
    }

    /// Буфер журнала изменений на диск и файл закрыт (`CloseFdbLog`): при остановке.
    pub fn close_fdb_log(&self) {
        if let Some(log) = &self.fdb_log {
            log.close();
        }
    }

    // ------------------------------------------------------------ ключи

    /// Есть ли ключ в базе (`masterDb.ContainsKey` C#-версии).
    pub fn has_key(&self, key: &str) -> bool {
        or_empty(self.store.updated(key)).is_some()
    }

    /// Время изменения ключа; нулевое — ключа нет.
    pub(crate) fn key_time(&self, key: &str) -> GoTime {
        or_empty(self.store.updated(key)).map_or(gotime::ZERO, gotime::from_file_time_utc)
    }

    /// Сколько ключей в базе.
    pub fn key_count(&self) -> usize {
        or_empty(self.store.key_count())
    }

    /// Ключи по порядку.
    pub fn sorted_master_keys(&self) -> Vec<Key> {
        let entries = or_empty(self.store.sorted_entries());
        entries.into_iter().map(|e| e.key).collect()
    }

    /// Все ключи и время их изменения: нужны только тестам и проверкам.
    pub fn master_entries(&self) -> HashMap<String, TorrentInfo> {
        or_empty(self.store.sorted_entries())
            .into_iter()
            .map(|e| (e.key.to_string(), TorrentInfo::at(e.updated)))
            .collect()
    }

    /// Ключи, изменённые позже `file_time`, от старых к новым (`OrderedMasterEntries`).
    pub fn entries_after(&self, file_time: i64) -> impl Iterator<Item = MasterEntry> + '_ {
        /// Ключей за один запрос.
        const PAGE: usize = 500;
        // За последним возможным ключом с этим временем.
        let mut last = Entry {
            key: "\u{10ffff}".into(),
            updated: file_time,
        };
        let mut page = Vec::new().into_iter();
        std::iter::from_fn(move || {
            if page.as_slice().is_empty() {
                page = or_empty(self.store.entries_after(&last, PAGE)).into_iter();
                last = page.as_slice().last()?.clone();
            }
            page.next().map(MasterEntry::from)
        })
    }

    /// До `limit` ключей, изменённых последними, от новых к старым.
    pub(crate) fn newest_entries(&self, limit: usize) -> Vec<MasterEntry> {
        let entries = or_empty(self.store.newest_entries(limit));
        entries.into_iter().map(MasterEntry::from).collect()
    }

    /// Ключи, в которых есть хоть один из `terms`, без порядка.
    pub(crate) fn entries_with(&self, terms: &[&str]) -> Vec<MasterEntry> {
        let mut seen = HashSet::new();
        terms
            .iter()
            .filter(|term| !term.is_empty())
            .flat_map(|term| or_empty(self.store.entries_with(term, 0)))
            .filter(|e| seen.insert(e.key.clone()))
            .map(MasterEntry::from)
            .collect()
    }

    /// Ключи, у которых половина совпадает с одним из `terms`
    /// (`matchingShardKeys`). При `partial` добавляются и половины, которые
    /// начинаются с термина, а затем содержащие его. `limit` ограничивает
    /// только неточный подбор; 0 — без ограничения. Отличие от Go: половины
    /// перебираются по алфавиту, а не в порядке обхода карты, поэтому при
    /// лимите набор ключей не случаен.
    pub fn matching_shard_keys(
        &self,
        terms: &[&str],
        partial: bool,
        limit: usize,
    ) -> BTreeSet<Key> {
        let terms: Vec<&str> = terms.iter().copied().filter(|t| !t.is_empty()).collect();
        let mut out = BTreeSet::new();
        // Точные совпадения — первыми, до того как неточный подбор потратит лимит.
        for term in &terms {
            let exact = or_empty(self.store.entries_with_part(term));
            add(&mut out, limit, exact.into_iter().map(|e| e.key));
        }
        if !partial {
            return out;
        }
        // Сначала префиксы, потом вхождения: «F1: The Movie» не должна отдавать
        // лимит чужим ключам, где f1 стоит в середине.
        for prefix in [true, false] {
            if limit > 0 && out.len() >= limit {
                return out;
            }
            // Ключ бывает дважды: по одной половине и по другой.
            let enough = 2 * limit;
            let mut hits: Vec<(String, Key)> = terms
                .iter()
                .flat_map(|term| {
                    or_empty(if prefix {
                        self.store.parts_from(term, enough)
                    } else {
                        self.parts_with(term, enough)
                    })
                })
                .collect();
            hits.sort_unstable();
            add(&mut out, limit, hits.into_iter().map(|(_, key)| key));
        }
        out
    }

    /// Половины ключей, в которых есть `term`, и сами ключи — по алфавиту.
    fn parts_with(&self, term: &str, limit: usize) -> Result<Vec<(String, Key)>, DbError> {
        /// Больше стольких находок — слово частое, и первые `limit` по алфавиту
        /// быстрее найдёт обход: он кончится, едва начавшись.
        const COMMON: usize = 5000;
        let cap = if limit == 0 { 0 } else { COMMON.max(limit) };
        let found = self.store.entries_with(term, cap)?;
        if cap > 0 && found.len() >= cap {
            return self.store.parts_with(term, limit);
        }
        Ok(found
            .iter()
            .flat_map(|e| {
                store::parts(&e.key)
                    .into_iter()
                    .filter(|part| part.contains(term))
                    .map(|part| (part.to_owned(), e.key.clone()))
            })
            .collect())
    }

    /// Время последнего обновления базы по UTC, `ДД.ММ.ГГГГ ЧЧ:ММ`; для пустой
    /// базы — `01.01.2000 01:01` (`LastUpdateDB`, показывается на stats.html).
    pub fn last_update_db(&self) -> String {
        match self.newest_entries(1).first() {
            Some(e) => gotime::format_dd_mm_yyyy_hh_mm(e.value.update_time),
            None => "01.01.2000 01:01".into(),
        }
    }
}

fn add(out: &mut BTreeSet<Key>, limit: usize, keys: impl Iterator<Item = Key>) {
    for key in keys {
        if limit > 0 && out.len() >= limit {
            return;
        }
        out.insert(key);
    }
}
