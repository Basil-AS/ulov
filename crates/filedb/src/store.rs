//! `Data/ulov.db` — SQLite: строка на раздачу.
//!
//! - `names` — ключи `имя:оригинал` и время последнего изменения (FILETIME: по нему
//!   идёт `/sync`). `parts` — половины ключей, `names_fts` — поиск по части ключа.
//! - `releases` — раздачи. Строки одного ключа лежат в файле подряд: номер строки —
//!   номер ключа × [`SPAN`] плюс порядковый. Бакет — одно-два чтения с диска, и
//!   отдельный индекс ему не нужен.
//! - `tracks` — дорожки раздач по infohash ([`tracks`]).
//! - `dicts` — словари zstd, у раздач и у дорожек свой. Записи короткие и похожие:
//!   без словаря они сжимаются вдвое хуже.
//!
//! Пишет одно соединение, читают остальные: читатель видит базу на начало своего
//! запроса и писателя не ждёт (WAL). `synchronous=NORMAL`: убитый процесс не теряет
//! ничего, а отключение питания — то, что записано после последнего переноса журнала
//! в базу ([`Store::checkpoint`]).

pub(crate) mod tracks;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::Value;
use zstd::bulk::{Compressor, Decompressor};

use crate::keys::{Key, md5_number};
use crate::merge::torrent_id_from_url;
use crate::value::{Bucket, Torrent, as_string, torrent_time};
use crate::{lock, read, write};

/// Имя файла базы в каталоге данных.
pub const FILE: &str = "ulov.db";

/// Столько строк может быть у одного ключа.
const SPAN: i64 = 1 << 20;

/// Меняется, когда схему уже не поймёт прежняя версия программы.
const VERSION: i64 = 1;

const TABLES: &str = "
CREATE TABLE names(id INTEGER PRIMARY KEY, key TEXT NOT NULL, updated INTEGER NOT NULL);
CREATE TABLE parts(part TEXT NOT NULL, name INTEGER NOT NULL, PRIMARY KEY(part, name)) WITHOUT ROWID;
CREATE TABLE trackers(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE releases(
    id INTEGER PRIMARY KEY,
    tracker INTEGER NOT NULL,
    uid INTEGER,
    created INTEGER NOT NULL,
    url TEXT NOT NULL,
    body BLOB);
CREATE TABLE dicts(id INTEGER PRIMARY KEY, data BLOB NOT NULL);
";

/// Отдельно от таблиц: при переносе старой базы индексы строятся в конце.
const INDEXES: &str = "
CREATE UNIQUE INDEX names_key ON names(key);
CREATE INDEX names_updated ON names(updated, key);
CREATE INDEX releases_uid ON releases(tracker, uid);
CREATE INDEX releases_created ON releases(tracker, created);
CREATE VIRTUAL TABLE names_fts USING fts5(key, content='names', content_rowid='id',
    columnsize=0, tokenize='trigram case_sensitive 1');
INSERT INTO names_fts(names_fts) VALUES('rebuild');
";

/// Ошибка базы.
#[derive(Debug)]
pub enum DbError {
    Sqlite(rusqlite::Error),
    /// Запись раздачи не распаковалась, или в ней не JSON.
    Record {
        url: String,
        reason: String,
    },
    Io(io::Error),
    /// Записи сжаты словарём, которого в базе нет.
    Dictionary(u8),
    /// Это база другой версии программы.
    Version(i64),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::Sqlite(e) => write!(f, "database: {e}"),
            DbError::Record { url, reason } => write!(f, "database: record {url}: {reason}"),
            DbError::Io(e) => write!(f, "database: {e}"),
            DbError::Dictionary(n) => write!(f, "database: dictionary {n} is missing"),
            DbError::Version(v) => write!(
                f,
                "database: the file is of version {v}, this program knows only {VERSION}"
            ),
        }
    }
}

impl DbError {
    /// Испорчен сам файл базы, а не одна запись и не доступ к нему.
    pub fn is_damage(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        matches!(self, DbError::Sqlite(rusqlite::Error::SqliteFailure(e, _))
            if matches!(e.code, DatabaseCorrupt | NotADatabase))
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::Sqlite(e) => Some(e),
            DbError::Io(e) => Some(e),
            DbError::Record { .. } | DbError::Dictionary(_) | DbError::Version(_) => None,
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> DbError {
        DbError::Sqlite(e)
    }
}

impl From<io::Error> for DbError {
    fn from(e: io::Error) -> DbError {
        DbError::Io(e)
    }
}

pub(crate) type Result<T> = std::result::Result<T, DbError>;

type Dicts = HashMap<u8, Arc<[u8]>>;

/// Чей это словарь; число — его номер в таблице `dicts`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Dict {
    Releases = 1,
    Tracks = 2,
}

pub(crate) fn add_dict(conn: &Connection, dict: Dict, data: &[u8]) -> Result<()> {
    conn.execute(
        "INSERT INTO dicts VALUES(?1, ?2)",
        params![dict as u8, data],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- записи

/// Строка таблицы `releases` без номера.
pub(crate) struct Record {
    pub tracker: String,
    uid: Option<i64>,
    created: i64,
    body: Option<Vec<u8>>,
}

/// Запись без адреса: он лежит столбцом. Нет поля `url` — об этом говорит метка,
/// а отличается от адреса строки — остаётся в записи.
struct Body<'a> {
    url: &'a str,
    record: &'a Torrent,
}

const NO_URL: &str = "!url";

impl Serialize for Body<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        for (k, v) in self.record {
            if k != "url" || v.as_str() != Some(self.url) {
                m.serialize_entry(k, v)?;
            }
        }
        if !self.record.contains_key("url") {
            m.serialize_entry(NO_URL, &true)?;
        }
        m.end()
    }
}

/// Сжимает записи: первый байт — номер словаря, 0 — без него.
pub(crate) struct Packer {
    dict: u8,
    zstd: Compressor<'static>,
}

impl Packer {
    pub fn new(dict: Option<(Dict, &[u8])>) -> Result<Packer> {
        Ok(Packer {
            dict: dict.map_or(0, |(dict, _)| dict as u8),
            zstd: Compressor::with_dictionary(3, dict.map_or(&[][..], |(_, data)| data))?,
        })
    }

    /// Со словарём из `dicts`, если он там есть.
    fn with(dicts: &Dicts, dict: Dict) -> Result<Packer> {
        Packer::new(dicts.get(&(dict as u8)).map(|data| (dict, &data[..])))
    }

    pub fn pack_json(&mut self, json: &[u8]) -> Result<Vec<u8>> {
        let mut body = vec![self.dict];
        body.extend(self.zstd.compress(json)?);
        Ok(body)
    }

    pub fn pack(&mut self, url: &str, t: Option<&Torrent>) -> Result<Record> {
        let Some(t) = t else {
            return Ok(Record {
                tracker: String::new(),
                uid: None,
                created: 0,
                body: None,
            });
        };
        let body = self.pack_json(&record_json(url, t)?)?;
        let tracker = as_string(t.get("trackerName")).into_owned();
        Ok(Record {
            uid: release_uid(&tracker, url),
            tracker,
            created: torrent_time(t, "createTime").unix_seconds(),
            body: Some(body),
        })
    }
}

/// Раздача на трекере: номер, а у трекеров без номера в адресе — хеш адреса без
/// хоста (зеркала меняются). `None` — по адресу раздачу не узнать.
fn release_uid(tracker: &str, url: &str) -> Option<i64> {
    let number = torrent_id_from_url(tracker, url);
    if number != 0 {
        return Some(number);
    }
    let (_, rest) = url.split_once("://")?;
    // У поисковика адреса чужие, на каждом хосте свои раздачи.
    let place = if tracker == "knaben" {
        rest
    } else {
        rest.split_once('/')?.1
    };
    (!tracker.is_empty() && !place.is_empty()).then(|| md5_number(place) as i64)
}

/// Адрес и запись (`null` в старой базе — `None`).
type Release = (String, Option<Arc<Torrent>>);

/// Распаковывает записи.
struct Unpacker {
    dicts: HashMap<u8, Decompressor<'static>>,
    json: Vec<u8>,
}

impl Unpacker {
    /// JSON из сжатой записи; `bad` — ошибка о том, чья она.
    fn json(&mut self, base: &Base, body: &[u8], bad: impl Fn(String) -> DbError) -> Result<&[u8]> {
        let [dict, packed @ ..] = body else {
            return Err(bad("not a packed record".into()));
        };
        if !self.dicts.contains_key(dict) {
            let dicts = read(&base.dicts);
            let data = match dicts.get(dict) {
                Some(d) => &d[..],
                None if *dict == 0 => &[],
                None => return Err(DbError::Dictionary(*dict)),
            };
            let zstd = Decompressor::with_dictionary(data)?;
            self.dicts.insert(*dict, zstd);
        }
        let size = zstd::zstd_safe::get_frame_content_size(packed)
            .ok()
            .flatten()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n <= 64 << 20)
            .ok_or_else(|| bad("not a zstd frame".into()))?;
        self.json.clear();
        self.json.reserve(size);
        let zstd = self.dicts.get_mut(dict).expect("just added");
        zstd.decompress_to_buffer(packed, &mut self.json)
            .map_err(|e| bad(e.to_string()))?;
        Ok(&self.json)
    }

    fn unpack(&mut self, base: &Base, url: &str, body: &[u8]) -> Result<Arc<Torrent>> {
        let bad = |reason: String| DbError::Record {
            url: url.to_owned(),
            reason,
        };
        let json = self.json(base, body, bad)?;
        let mut t: Torrent = serde_json::from_slice(json).map_err(|e| bad(e.to_string()))?;
        if t.remove(NO_URL).is_none() && !t.contains_key("url") {
            t.insert("url".into(), Value::from(url));
        }
        Ok(Arc::new(t))
    }

    /// Адрес и запись из строки, в которой они идут с номера `at`.
    fn row(&mut self, base: &Base, row: &Row<'_>, at: usize) -> Result<Release> {
        let url: String = row.get(at)?;
        let t = match row.get_ref(at + 1)? {
            ValueRef::Null => None,
            body => {
                Some(self.unpack(base, &url, body.as_blob().map_err(rusqlite::Error::from)?)?)
            }
        };
        Ok((url, t))
    }

    /// То же для чтения, которому испорченная запись не помеха: о ней — строка в
    /// журнале, и её как будто нет. Следующий обход трекера запишет её заново.
    fn sound_row(&mut self, base: &Base, row: &Row<'_>, at: usize) -> Result<Option<Release>> {
        match self.row(base, row, at) {
            Ok(found) => Ok(Some(found)),
            Err(e @ DbError::Record { .. }) => {
                tracing::error!("{e}");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------- соединения

struct Reader {
    conn: Connection,
    unpacker: Unpacker,
}

struct Writer {
    conn: Connection,
    releases: Packer,
    tracks: Packer,
    trackers: HashMap<String, i64>,
}

/// База для чтения: рабочая или копия дня.
pub(crate) struct Base {
    path: PathBuf,
    flags: OpenFlags,
    /// Свободные соединения.
    idle: Mutex<Vec<Reader>>,
    dicts: RwLock<Dicts>,
}

/// Рабочая база.
pub(crate) struct Store {
    base: Base,
    writer: Mutex<Writer>,
}

impl Deref for Store {
    type Target = Base;

    fn deref(&self) -> &Base {
        &self.base
    }
}

/// Больше свободных соединений не держим: у каждого свой кэш страниц.
const MAX_IDLE: usize = 8;

/// Что стало с записью: новая версия или удалена.
pub(crate) enum Change<'a> {
    Set(Option<&'a Torrent>),
    Remove,
}

/// Имя и время его последнего изменения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub key: Key,
    pub updated: i64,
}

impl Entry {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Entry> {
        Ok(Entry {
            key: row.get(0)?,
            updated: row.get(1)?,
        })
    }
}

fn connect(path: &Path, flags: OpenFlags) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(30))?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

/// Таблицы новой базы — пустые, без индексов.
pub(crate) fn create_tables(conn: &Connection) -> Result<()> {
    Ok(conn.execute_batch(TABLES)?)
}

/// Индексы заполненной базы; после них она готова к работе.
pub(crate) fn create_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(INDEXES)?;
    Ok(conn.pragma_update(None, "user_version", VERSION)?)
}

impl Base {
    fn new(path: &Path, flags: OpenFlags, conn: &Connection) -> Result<Base> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != VERSION {
            return Err(DbError::Version(version));
        }
        let dicts = conn
            .prepare("SELECT id, data FROM dicts")?
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, Vec<u8>>(1)?.into())))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Base {
            path: path.to_owned(),
            flags,
            idle: Mutex::default(),
            dicts: RwLock::new(dicts),
        })
    }

    /// Открывает копию базы, ничего в ней не меняя.
    pub fn open(path: &Path) -> Result<Base> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        Base::new(path, flags, &connect(path, flags)?)
    }

    fn read<T>(&self, f: impl FnOnce(&Connection, &mut Unpacker) -> Result<T>) -> Result<T> {
        let idle = lock(&self.idle).pop();
        let mut reader = match idle {
            Some(reader) => reader,
            None => {
                let conn = connect(&self.path, self.flags)?;
                conn.pragma_update(None, "cache_size", -2_000)?;
                conn.pragma_update(None, "query_only", true)?;
                Reader {
                    conn,
                    unpacker: Unpacker {
                        dicts: HashMap::new(),
                        json: Vec::new(),
                    },
                }
            }
        };
        let out = f(&reader.conn, &mut reader.unpacker);
        // После записи в мегабайты буфер не держим.
        reader.unpacker.json.shrink_to(64 << 10);
        let mut idle = lock(&self.idle);
        if idle.len() < MAX_IDLE {
            idle.push(reader);
        }
        out
    }

    // ------------------------------------------------------------ чтение

    /// Все раздачи ключа, кроме испорченных; ключа нет — пустой бакет.
    pub fn bucket(&self, key: &str) -> Result<Bucket> {
        self.rows(key, Unpacker::sound_row)
    }

    /// [`Base::bucket`], у которого испорченная запись — ошибка.
    pub fn intact_bucket(&self, key: &str) -> Result<Bucket> {
        self.rows(key, |unpacker, base, row, at| {
            unpacker.row(base, row, at).map(Some)
        })
    }

    fn rows(
        &self,
        key: &str,
        mut read_row: impl FnMut(&mut Unpacker, &Base, &Row<'_>, usize) -> Result<Option<Release>>,
    ) -> Result<Bucket> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare_cached(&format!(
                "SELECT url, body FROM releases
                 WHERE id >= (SELECT id FROM names WHERE key=?1)*{SPAN}
                   AND id < ((SELECT id FROM names WHERE key=?1)+1)*{SPAN}"
            ))?;
            let mut rows = q.query([key])?;
            let mut out = Bucket::new();
            while let Some(row) = rows.next()? {
                out.extend(read_row(unpacker, self, row, 0)?);
            }
            Ok(out)
        })
    }

    /// Одна раздача ключа.
    pub fn record(&self, key: &str, url: &str) -> Result<Option<Arc<Torrent>>> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare_cached(&format!(
                "SELECT url, body FROM releases
                 WHERE id >= (SELECT id FROM names WHERE key=?1)*{SPAN}
                   AND id < ((SELECT id FROM names WHERE key=?1)+1)*{SPAN} AND url=?2"
            ))?;
            let mut rows = q.query([key, url])?;
            match rows.next()? {
                Some(row) => Ok(unpacker.row(self, row, 0)?.1),
                None => Ok(None),
            }
        })
    }

    /// Время последнего изменения ключа.
    pub fn updated(&self, key: &str) -> Result<Option<i64>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached("SELECT updated FROM names WHERE key=?1")?
                .query_row([key], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn key_count(&self) -> Result<usize> {
        let count: i64 = self.read(|conn, _| {
            Ok(conn
                .prepare_cached("SELECT COUNT(*) FROM names")?
                .query_row([], |r| r.get(0))?)
        })?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Ключи, выбранные запросом `sql`: столбцы — `key` и `updated`.
    fn entries(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Entry>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached(sql)?
                .query_map(args, Entry::from_row)?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Все ключи по порядку.
    pub fn sorted_entries(&self) -> Result<Vec<Entry>> {
        self.entries("SELECT key, updated FROM names ORDER BY key", [])
    }

    /// До `limit` ключей, изменённых позже `after`, от старых к новым; среди
    /// изменённых одновременно с ним — те, что по алфавиту за ним.
    pub fn entries_after(&self, after: &Entry, limit: usize) -> Result<Vec<Entry>> {
        self.entries(
            "SELECT key, updated FROM names WHERE (updated, key) > (?1, ?2)
             ORDER BY updated, key LIMIT ?3",
            params![after.updated, after.key, sql_limit(limit)],
        )
    }

    /// До `limit` ключей, изменённых последними, от новых к старым.
    pub fn newest_entries(&self, limit: usize) -> Result<Vec<Entry>> {
        self.entries(
            "SELECT key, updated FROM names ORDER BY updated DESC, key DESC LIMIT ?1",
            [sql_limit(limit)],
        )
    }

    /// Ключи, у которых одна из половин — `part`, по порядку.
    pub fn entries_with_part(&self, part: &str) -> Result<Vec<Entry>> {
        self.entries(
            "SELECT n.key, n.updated FROM parts p JOIN names n ON n.id=p.name
             WHERE p.part=?1 ORDER BY n.key",
            [part],
        )
    }

    /// Половины, которые начинаются с `prefix`, и их ключи — по алфавиту, не
    /// больше `limit` пар.
    pub fn parts_from(&self, prefix: &str, limit: usize) -> Result<Vec<(String, Key)>> {
        // Больше любого продолжения: U+10FFFF в ключах не бывает.
        let end = format!("{prefix}\u{10ffff}");
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached(
                    "SELECT p.part, n.key FROM parts p JOIN names n ON n.id=p.name
                     WHERE p.part >= ?1 AND p.part < ?2 ORDER BY p.part, n.key LIMIT ?3",
                )?
                .query_map(params![prefix, end, sql_limit(limit)], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Половины, в которых есть `text`, и их ключи — по алфавиту, не больше `limit`
    /// пар. Обход всех половин: для коротких и очень частых слов.
    pub fn parts_with(&self, text: &str, limit: usize) -> Result<Vec<(String, Key)>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached(
                    "SELECT p.part, n.key FROM parts p JOIN names n ON n.id=p.name
                     WHERE instr(p.part, ?1) > 0 ORDER BY p.part, n.key LIMIT ?2",
                )?
                .query_map(params![text, sql_limit(limit)], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Ключи, в которых есть `text`, без порядка, не больше `limit`.
    pub fn entries_with(&self, text: &str, limit: usize) -> Result<Vec<Entry>> {
        if text.chars().count() < 3 {
            // Указатель строится по тройкам знаков.
            return self.entries(
                "SELECT key, updated FROM names WHERE instr(key, ?1) > 0 LIMIT ?2",
                params![text, sql_limit(limit)],
            );
        }
        self.entries(
            "SELECT n.key, n.updated FROM names_fts f JOIN names n ON n.id=f.rowid
             WHERE names_fts MATCH ?1 LIMIT ?2",
            params![
                format!("\"{}\"", text.replace('"', "\"\"")),
                sql_limit(limit)
            ],
        )
    }

    /// Номер, больше которого имён нет.
    pub fn last_name(&self) -> Result<i64> {
        self.read(|conn, _| {
            Ok(conn.query_row("SELECT IFNULL(MAX(id), 0) + 1 FROM names", [], |r| r.get(0))?)
        })
    }

    /// Ключ имени с номером `id`.
    pub fn key(&self, id: i64) -> Result<Option<Key>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached("SELECT key FROM names WHERE id=?1")?
                .query_row([id], |r| r.get(0))
                .optional()?)
        })
    }

    /// Бакеты имён с номерами от `from` до `to` (не включая): порция полного обхода.
    /// Бакет, который не читается, — ошибка на своём месте, испорченная запись —
    /// пропуск.
    pub fn portion(&self, from: i64, to: i64) -> Result<Vec<(i64, Entry, Result<Bucket>)>> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare_cached(&format!(
                "SELECT n.key, n.updated, n.id, r.url, r.body FROM names n
                 CROSS JOIN releases r ON r.id >= n.id*{SPAN} AND r.id < (n.id+1)*{SPAN}
                 WHERE n.id >= ?1 AND n.id < ?2 ORDER BY n.id"
            ))?;
            let mut rows = q.query([from, to])?;
            let mut out: Vec<(i64, Entry, Result<Bucket>)> = Vec::new();
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(2)?;
                if out.last().is_none_or(|(last, ..)| *last != id) {
                    out.push((id, Entry::from_row(row)?, Ok(Bucket::new())));
                }
                let Some((_, _, bucket)) = out.last_mut() else {
                    continue;
                };
                match (unpacker.sound_row(self, row, 3), &mut *bucket) {
                    (Ok(found), Ok(b)) => b.extend(found),
                    (Err(e), Ok(_)) => *bucket = Err(e),
                    (_, Err(_)) => {}
                }
            }
            Ok(out)
        })
    }

    /// Раздачи, у которых в базе больше одной копии: номера трекера и раздачи.
    pub fn copied_releases(&self) -> Result<Vec<(i64, i64)>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare(
                    "SELECT tracker, uid FROM releases WHERE uid IS NOT NULL
                     GROUP BY tracker, uid HAVING COUNT(*) > 1",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Какая это раздача ([`release_uid`]): трекер и номер.
    pub fn release(&self, tracker: &str, url: &str) -> Result<Option<(i64, i64)>> {
        let Some(uid) = release_uid(tracker, url) else {
            return Ok(None);
        };
        self.read(|conn, _| {
            Ok(conn
                .prepare_cached("SELECT id FROM trackers WHERE name=?1")?
                .query_row([tracker], |r| Ok((r.get(0)?, uid)))
                .optional()?)
        })
    }

    /// Все копии раздачи: ключ, адрес и запись. Нечитаемые пропускаются.
    pub fn copies(&self, (tracker, uid): (i64, i64)) -> Result<Vec<(Key, String, Arc<Torrent>)>> {
        self.read(|conn, unpacker| {
            let mut q = conn.prepare_cached(&format!(
                "SELECT n.key, r.url, r.body FROM releases r JOIN names n ON n.id=r.id/{SPAN}
                 WHERE r.tracker=?1 AND r.uid=?2"
            ))?;
            let mut rows = q.query([tracker, uid])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                if let Ok((url, Some(t))) = unpacker.row(self, row, 1) {
                    out.push((row.get(0)?, url, t));
                }
            }
            Ok(out)
        })
    }

    /// Адрес самой новой раздачи каждого трекера; `now` — секунды Unix, дата из
    /// будущего — ошибка сайта.
    pub fn newest_urls(&self, now: i64) -> Result<HashMap<String, String>> {
        self.read(|conn, _| {
            Ok(conn
                .prepare(
                    "SELECT t.name, r.url FROM trackers t JOIN releases r ON r.id=(
                         SELECT id FROM releases WHERE tracker=t.id AND created<=?1
                         ORDER BY created DESC LIMIT 1)",
                )?
                .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// `PRAGMA quick_check`: пусто — файл цел.
    pub fn check(&self) -> Result<Vec<String>> {
        self.read(|conn, _| {
            let mut found: Vec<String> = conn
                .prepare("PRAGMA quick_check")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            found.retain(|line| line != "ok");
            Ok(found)
        })
    }
}

impl Store {
    /// Открывает базу; файла нет — создаёт пустую.
    pub fn open(path: &Path) -> Result<Store> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let mut conn = connect(path, flags)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "cache_size", -16_000)?;
        // Журнал после длинного чтения вырастает; лишнее место возвращается.
        conn.pragma_update(None, "journal_size_limit", 64 << 20)?;
        let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |r| r.get(0))?;
        if tables == 0 {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            create_tables(&tx)?;
            create_indexes(&tx)?;
            tx.commit()?;
        }
        let base = Base::new(path, flags, &conn)?;
        let trackers = conn
            .prepare("SELECT name, id FROM trackers")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let releases = Packer::with(&read(&base.dicts), Dict::Releases)?;
        let tracks = Packer::with(&read(&base.dicts), Dict::Tracks)?;
        Ok(Store {
            base,
            writer: Mutex::new(Writer {
                conn,
                releases,
                tracks,
                trackers,
            }),
        })
    }

    /// Меняет раздачи ключа одной транзакцией. `whole` — раздач, которых нет в
    /// `changes`, у ключа быть не должно. `updated` — время изменения; `None` —
    /// прежнее. Ключ без раздач исчезает.
    pub fn save(
        &self,
        key: &str,
        changes: &BTreeMap<&str, Change<'_>>,
        whole: bool,
        updated: Option<i64>,
    ) -> Result<()> {
        let mut writer = lock(&self.writer);
        let Writer {
            conn,
            releases,
            trackers,
            ..
        } = &mut *writer;
        let known = trackers.len();
        let done = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            save_in(&tx, releases, trackers, key, changes, whole, updated)?;
            Ok(tx.commit()?)
        })();
        if done.is_err() && trackers.len() != known {
            // Новые трекеры в базу не попали.
            trackers.clear();
        }
        done
    }

    /// Переносит журнал в базу: после этого записанное переживёт и отключение
    /// питания. Читателей не ждёт.
    pub fn checkpoint(&self) -> Result<()> {
        let writer = lock(&self.writer);
        let sql = "PRAGMA wal_checkpoint(PASSIVE)";
        Ok(writer.conn.query_row(sql, [], |_| Ok(()))?)
    }

    /// Целая копия базы одним файлом; поиск и запись при этом идут.
    pub fn copy_to(&self, path: &Path) -> Result<()> {
        let conn = connect(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let path = path.to_string_lossy();
        conn.execute("VACUUM INTO ?1", [&*path])?;
        Ok(())
    }

    /// Строит словари, которых ещё нет, если записей уже много; новые записи
    /// сжимаются с ними. Так у новой установки: при переносе старой базы словари
    /// строятся сразу.
    pub fn train(&self) -> Result<bool> {
        let releases = self.train_one(Dict::Releases, || self.release_samples())?;
        let tracks = self.train_one(Dict::Tracks, || self.track_samples(20_000))?;
        Ok(releases || tracks)
    }

    fn train_one(
        &self,
        dict: Dict,
        samples: impl FnOnce() -> Result<Vec<Vec<u8>>>,
    ) -> Result<bool> {
        if read(&self.dicts).contains_key(&(dict as u8)) {
            return Ok(false);
        }
        let Some(data) = train(&samples()?)? else {
            return Ok(false);
        };
        let mut writer = lock(&self.writer);
        add_dict(&writer.conn, dict, &data)?;
        let packer = Packer::new(Some((dict, &data)))?;
        match dict {
            Dict::Releases => writer.releases = packer,
            Dict::Tracks => writer.tracks = packer,
        }
        self.remember_dict(dict, data);
        Ok(true)
    }

    fn remember_dict(&self, dict: Dict, data: Vec<u8>) {
        write(&self.dicts).insert(dict as u8, data.into());
    }

    fn release_samples(&self) -> Result<Vec<Vec<u8>>> {
        let mut samples = Vec::new();
        let last = self.last_name()?;
        let step = (last / 20).max(1);
        for from in (0..last).step_by(step as usize) {
            for (_, _, bucket) in self.portion(from, from + step.min(500))? {
                for (url, t) in bucket.iter().flatten() {
                    if let Some(record) = t {
                        samples.push(record_json(url, record)?);
                    }
                }
            }
        }
        Ok(samples)
    }
}

/// `LIMIT` запроса; 0 — без предела.
fn sql_limit(limit: usize) -> i64 {
    match limit {
        0 => -1,
        n => i64::try_from(n).unwrap_or(-1),
    }
}

/// Из скольких записей стоит строить словарь.
const MIN_SAMPLES: usize = 5000;

/// Запись в том виде, в каком её сжимают; по таким же строится словарь.
pub(crate) fn record_json(url: &str, record: &Torrent) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Body { url, record }).map_err(io::Error::from)?)
}

/// Словарь по записям; `None` — их мало.
pub(crate) fn train(samples: &[Vec<u8>]) -> Result<Option<Vec<u8>>> {
    if samples.len() < MIN_SAMPLES {
        return Ok(None);
    }
    Ok(Some(zstd::dict::from_samples(samples, 112 << 10)?))
}

/// Номер трекера; нового — заводит.
pub(crate) fn tracker_id(
    conn: &Connection,
    trackers: &mut HashMap<String, i64>,
    name: &str,
) -> Result<i64> {
    if let Some(id) = trackers.get(name) {
        return Ok(*id);
    }
    conn.prepare_cached("INSERT INTO trackers(name) VALUES(?1) ON CONFLICT DO NOTHING")?
        .execute([name])?;
    let id = conn
        .prepare_cached("SELECT id FROM trackers WHERE name=?1")?
        .query_row([name], |r| r.get(0))?;
    trackers.insert(name.to_owned(), id);
    Ok(id)
}

/// Половины ключа — без пробелов по краям и без пустых.
pub(crate) fn parts(key: &str) -> HashSet<&str> {
    key.split(':')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Новое имя с половинами; указатель для поиска — отдельно.
pub(crate) fn insert_name(conn: &Connection, key: &str, updated: i64) -> Result<i64> {
    conn.prepare_cached("INSERT INTO names(key, updated) VALUES(?1, ?2)")?
        .execute(params![key, updated])?;
    let id = conn.last_insert_rowid();
    for part in parts(key) {
        conn.prepare_cached("INSERT INTO parts VALUES(?1, ?2)")?
            .execute(params![part, id])?;
    }
    Ok(id)
}

/// Номер строки раздачи `n` (с нуля) у имени `name`.
pub(crate) fn release_row(name: i64, n: usize) -> Option<i64> {
    let n = i64::try_from(n).ok().filter(|n| *n < SPAN)?;
    Some(name * SPAN + n)
}

pub(crate) fn insert_release(
    conn: &Connection,
    trackers: &mut HashMap<String, i64>,
    id: i64,
    url: &str,
    r: &Record,
) -> Result<()> {
    let tracker = tracker_id(conn, trackers, &r.tracker)?;
    conn.prepare_cached(
        "INSERT OR REPLACE INTO releases(id, tracker, uid, created, url, body)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![id, tracker, r.uid, r.created, url, r.body])?;
    Ok(())
}

fn save_in(
    conn: &Connection,
    packer: &mut Packer,
    trackers: &mut HashMap<String, i64>,
    key: &str,
    changes: &BTreeMap<&str, Change<'_>>,
    whole: bool,
    updated: Option<i64>,
) -> Result<()> {
    let name: Option<i64> = conn
        .prepare_cached("SELECT id FROM names WHERE key=?1")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    // Строки ключа: какие остаются как есть, какие меняются, какие уходят.
    let (mut taken, mut set, mut remove) = (HashSet::new(), Vec::new(), Vec::new());
    let mut met = HashSet::new();
    if let Some(name) = name {
        let mut q =
            conn.prepare_cached("SELECT id, url, body FROM releases WHERE id>=?1 AND id<?2")?;
        let mut rows = q.query([name * SPAN, (name + 1) * SPAN])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let url = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            match changes.get_key_value(url) {
                Some((url, Change::Set(t))) => {
                    met.insert(*url);
                    let record = packer.pack(url, *t)?;
                    let same = match row.get_ref(2)? {
                        ValueRef::Blob(old) => record.body.as_deref() == Some(old),
                        ValueRef::Null => record.body.is_none(),
                        _ => false,
                    };
                    if !same {
                        set.push((id, *url, record));
                    }
                }
                None if !whole => {}
                _ => {
                    remove.push(id);
                    continue;
                }
            }
            taken.insert(id);
        }
    }
    let new: Vec<_> = changes
        .iter()
        .filter_map(|(url, change)| match change {
            Change::Set(t) if !met.contains(url) => Some((*url, *t)),
            _ => None,
        })
        .collect();
    for id in &remove {
        conn.prepare_cached("DELETE FROM releases WHERE id=?1")?
            .execute([id])?;
    }
    if taken.is_empty() && new.is_empty() {
        if let Some(name) = name {
            remove_name(conn, name, key)?;
        }
        return Ok(());
    }
    let name = match name {
        Some(name) => {
            if let Some(updated) = updated {
                conn.prepare_cached("UPDATE names SET updated=?2 WHERE id=?1")?
                    .execute([name, updated])?;
            }
            name
        }
        None => {
            let name = insert_name(conn, key, updated.unwrap_or_default())?;
            conn.prepare_cached("INSERT INTO names_fts(rowid, key) VALUES(?1, ?2)")?
                .execute(params![name, key])?;
            name
        }
    };
    for (id, url, record) in &set {
        insert_release(conn, trackers, *id, url, record)?;
    }
    let mut free = (0..)
        .map_while(|n| release_row(name, n))
        .filter(|id| !taken.contains(id));
    for (url, t) in new {
        let id = free.next().ok_or_else(|| DbError::Record {
            url: url.to_owned(),
            reason: format!("{key} is full"),
        })?;
        insert_release(conn, trackers, id, url, &packer.pack(url, t)?)?;
    }
    Ok(())
}

fn remove_name(conn: &Connection, id: i64, key: &str) -> Result<()> {
    conn.prepare_cached("INSERT INTO names_fts(names_fts, rowid, key) VALUES('delete', ?1, ?2)")?
        .execute(params![id, key])?;
    conn.prepare_cached("DELETE FROM names WHERE id=?1")?
        .execute([id])?;
    for part in parts(key) {
        conn.prepare_cached("DELETE FROM parts WHERE part=?1 AND name=?2")?
            .execute(params![part, id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Раздача узнаётся по номеру, а без номера — по адресу без хоста.
    #[test]
    fn a_release_is_known_by_its_number_or_address() {
        let same = |tracker: &str, a: &str, b: &str| {
            let (a, b) = (release_uid(tracker, a), release_uid(tracker, b));
            assert!(a.is_some() && b.is_some());
            a == b
        };
        for (tracker, a, b) in [
            (
                "rutor",
                "http://rutor.is/torrent/12/x",
                "https://6tor.org/torrent/12/y",
            ),
            (
                "kinozal",
                "https://kinozal.tv/details.php?id=1",
                "https://kinozal.guru/details.php?id=1",
            ),
            ("anidub", "https://a/x.html", "http://b/x.html"),
            ("knaben", "https://a/x", "http://a/x"),
        ] {
            assert!(same(tracker, a, b), "{tracker} {a} {b}");
        }
        for (tracker, a, b) in [
            (
                "rutor",
                "http://rutor.is/torrent/12/x",
                "http://rutor.is/torrent/13/x",
            ),
            ("lostfilm", "https://a/x#1080p", "https://a/x#720p"),
            ("knaben", "https://a/x", "https://b/x"),
        ] {
            assert!(!same(tracker, a, b), "{tracker} {a} {b}");
        }
        for (tracker, url) in [
            ("anidub", "https://a"),
            ("anidub", "https://a/"),
            ("anidub", "a/x"),
            ("", "https://a/x"),
        ] {
            assert_eq!(release_uid(tracker, url), None, "{tracker} {url}");
        }
    }
}
