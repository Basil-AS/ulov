//! База в SQLite: строка на раздачу. Имена — отдельной таблицей, сиды и личи —
//! своими столбцами, остальное — сжатый JSON со словарём.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use ulov_filedb::{Db, GoTime, Torrent, as_string, md5_hex, torrent_id_from_url, torrent_time};

use crate::{lines, memory, pages, report_search, spread, written};

const SCHEMA: &str = "
CREATE TABLE names(id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, updated INTEGER NOT NULL);
CREATE TABLE trackers(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE releases(
    id INTEGER PRIMARY KEY,
    name INTEGER NOT NULL REFERENCES names(id),
    tracker INTEGER NOT NULL REFERENCES trackers(id),
    uid INTEGER NOT NULL,
    created INTEGER NOT NULL,
    sid INTEGER, pir INTEGER, checked TEXT,
    url TEXT NOT NULL,
    body BLOB NOT NULL);
CREATE TABLE meta(name TEXT PRIMARY KEY, value BLOB);
";
const INDEXES: &str = "
CREATE UNIQUE INDEX release_uid ON releases(tracker, uid);
CREATE INDEX release_name ON releases(name);
CREATE INDEX release_created ON releases(tracker, created);
CREATE VIRTUAL TABLE names_fts USING fts5(key, content='names', content_rowid='id',
    tokenize='trigram case_sensitive 1');
INSERT INTO names_fts(names_fts) VALUES('rebuild');
ANALYZE;
";

type Dict = Option<Arc<Vec<u8>>>;

fn connect(path: &str) -> Result<Connection> {
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    c.busy_timeout(Duration::from_secs(30))?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-32000;",
    )?;
    c.set_prepared_statement_cache_capacity(64);
    Ok(c)
}

struct Store {
    c: Connection,
    dict: Dict,
    trackers: HashMap<String, i64>,
    names: HashMap<i64, String>,
}

impl Store {
    fn open(path: &str) -> Result<Store> {
        let start = Instant::now();
        let c = connect(path)?;
        let dict: Option<Vec<u8>> = c
            .query_row("SELECT value FROM meta WHERE name='dict'", [], |r| r.get(0))
            .optional()?;
        let mut trackers = HashMap::new();
        {
            let mut q = c.prepare("SELECT id, name FROM trackers")?;
            for row in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (id, name): (i64, String) = row?;
                trackers.insert(name, id);
            }
        }
        let names = trackers.iter().map(|(n, id)| (*id, n.clone())).collect();
        println!(
            "sqlite: открыта за {:.3} с, {}",
            start.elapsed().as_secs_f64(),
            memory()
        );
        Ok(Store {
            c,
            dict: dict.map(Arc::new),
            trackers,
            names,
        })
    }

    /// Все раздачи под одним именем, разобранные.
    fn releases(&self, name: i64, out: &mut Vec<(String, Torrent)>) -> Result<()> {
        let mut q = self.c.prepare_cached(
            "SELECT tracker, url, sid, pir, checked, body FROM releases WHERE name=?1",
        )?;
        let mut rows = q.query([name])?;
        while let Some(r) = rows.next()? {
            let tracker = &self.names[&r.get::<_, i64>(0)?];
            let url: String = r.get(1)?;
            let mut t = unpack(r.get_ref(5)?.as_blob()?, &self.dict)?;
            join(&mut t, tracker, &url, r.get(2)?, r.get(3)?, r.get(4)?);
            out.push((url, t));
        }
        Ok(())
    }
}

/// То, что лежит столбцами, в тело не пишется.
struct Row {
    tracker: String,
    uid: i64,
    created: i64,
    sid: Option<i64>,
    pir: Option<i64>,
    checked: Option<String>,
    url: String,
    body: Vec<u8>,
}

fn split(url: &str, t: &Torrent, dict: &Dict) -> Result<Row> {
    let mut t = t.clone();
    let tracker = as_string(t.get("trackerName")).into_owned();
    let created = torrent_time(&t, "createTime").unix_seconds();
    let mut int = |k: &str| {
        let n = t.get(k).and_then(Value::as_i64);
        if n.is_some() {
            t.remove(k);
        }
        n
    };
    let (sid, pir) = (int("sid"), int("pir"));
    let checked = t
        .get("checkTime")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if checked.is_some() {
        t.remove("checkTime");
    }
    for (k, v) in [("url", url), ("trackerName", &tracker)] {
        if t.get(k).and_then(Value::as_str) == Some(v) {
            t.remove(k);
        } else {
            // Поле расходится с адресом или его нет: остаётся как было.
            let was = t.remove(k).unwrap_or(Value::Null);
            t.insert(format!("!{k}"), was);
        }
    }
    Ok(Row {
        uid: uid(&tracker, url),
        tracker,
        created,
        sid,
        pir,
        checked,
        url: url.to_owned(),
        body: pack(&serde_json::to_vec(&t)?, dict)?,
    })
}

fn join(
    t: &mut Torrent,
    tracker: &str,
    url: &str,
    sid: Option<i64>,
    pir: Option<i64>,
    checked: Option<String>,
) {
    for (k, v) in [("sid", sid), ("pir", pir)] {
        if let Some(v) = v {
            t.insert(k.into(), json!(v));
        }
    }
    if let Some(v) = checked {
        t.insert("checkTime".into(), json!(v));
    }
    for (k, v) in [("url", url), ("trackerName", tracker)] {
        match t.remove(&format!("!{k}")) {
            None => _ = t.insert(k.into(), json!(v)),
            Some(Value::Null) => {}
            Some(was) => _ = t.insert(k.into(), was),
        }
    }
}

/// Номер раздачи на трекере, а без него — хеш адреса без хоста (зеркала меняются).
fn uid(tracker: &str, url: &str) -> i64 {
    let number = torrent_id_from_url(tracker, url);
    if number != 0 {
        return number;
    }
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let place = match rest.split_once('/') {
        Some((_, place)) if tracker != "knaben" && !place.is_empty() => place,
        _ => rest,
    };
    let hex = md5_hex(place);
    u64::from_str_radix(&hex[..16], 16).unwrap_or(0) as i64
}

thread_local! {
    static PACK: std::cell::RefCell<Option<zstd::bulk::Compressor<'static>>> = const { std::cell::RefCell::new(None) };
    static UNPACK: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { std::cell::RefCell::new(None) };
}

fn pack(json: &[u8], dict: &Dict) -> Result<Vec<u8>> {
    let Some(dict) = dict else {
        return Ok(json.to_vec());
    };
    PACK.with_borrow_mut(|c| {
        if c.is_none() {
            *c = Some(zstd::bulk::Compressor::with_dictionary(3, dict)?);
        }
        Ok(c.as_mut().context("сжатие")?.compress(json)?)
    })
}

fn unpack(body: &[u8], dict: &Dict) -> Result<Torrent> {
    let Some(dict) = dict else {
        return Ok(serde_json::from_slice(body)?);
    };
    UNPACK.with_borrow_mut(|d| {
        if d.is_none() {
            *d = Some(zstd::bulk::Decompressor::with_dictionary(dict)?);
        }
        let json = d
            .as_mut()
            .context("распаковка")?
            .decompress(body, 16 << 20)?;
        Ok(serde_json::from_slice(&json)?)
    })
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
}

pub fn import(data: &str, path: &str, body: &str) -> Result<()> {
    ensure!(!std::path::Path::new(path).exists(), "{path} уже есть");
    let start = Instant::now();
    let db = Db::new(ulov_config::Config::defaults(), data);
    db.rebuild_indexes()?;
    let mut entries: Vec<_> = db.master_entries_where(|_| true);
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut c = connect(path)?;
    c.execute_batch(SCHEMA)?;
    let dict: Dict = if body == "zstd" {
        let mut samples = Vec::new();
        for (key, _) in entries.iter().step_by((entries.len() / 20_000).max(1)) {
            let Ok(bucket) = db.open_read_no_cache(key) else {
                continue;
            };
            for (url, t) in bucket.iter().take(3) {
                if let Some(t) = t {
                    samples.push(split(url, t, &None)?.body);
                }
            }
        }
        let dict = zstd::dict::from_samples(&samples, 112 << 10)?;
        c.execute("INSERT INTO meta VALUES('dict', ?1)", [&dict])?;
        Some(Arc::new(dict))
    } else {
        None
    };

    let (next, broken) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (mut names, mut added, mut twice) = (0i64, 0usize, 0usize);
    std::thread::scope(|s| -> Result<()> {
        let (tx, rx) = mpsc::sync_channel::<(usize, Vec<Row>)>(2000);
        for _ in 0..threads() {
            let (tx, db, entries, dict, next, broken) =
                (tx.clone(), &db, &entries, &dict, &next, &broken);
            s.spawn(move || {
                while let Some((key, _)) = entries
                    .get(next.fetch_add(1, Ordering::Relaxed))
                    .map(|e| (&e.0, ()))
                {
                    let i = entries.partition_point(|e| e.0 < *key);
                    let Ok(bucket) = db.open_read_no_cache(key) else {
                        broken.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    let rows = bucket
                        .iter()
                        .filter_map(|(url, t)| split(url, t.as_ref()?, dict).ok());
                    if tx.send((i, rows.collect())).is_err() {
                        return;
                    }
                }
            });
        }
        drop(tx);
        let mut trackers: HashMap<String, i64> = HashMap::new();
        let mut seen: std::collections::HashSet<(i64, i64)> = Default::default();
        let tx = c.transaction()?;
        {
            let mut name = tx.prepare("INSERT INTO names VALUES(?1, ?2, ?3)")?;
            let mut release = tx.prepare(
                "INSERT INTO releases(name, tracker, uid, created, sid, pir, checked, url, body)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )?;
            for (i, rows) in rx {
                let (key, at) = &entries[i];
                names += 1;
                name.execute(params![names, &**key, at.unix_seconds()])?;
                for r in rows {
                    let next = trackers.len() as i64 + 1;
                    let tracker = *trackers.entry(r.tracker.clone()).or_insert(next);
                    if tracker == next {
                        tx.execute(
                            "INSERT INTO trackers VALUES(?1, ?2)",
                            params![next, r.tracker],
                        )?;
                    }
                    if !seen.insert((tracker, r.uid)) {
                        twice += 1;
                        if twice <= 5 {
                            println!("  вторая копия: {} {}", r.tracker, r.url);
                        }
                        continue;
                    }
                    release.execute(params![
                        names, tracker, r.uid, r.created, r.sid, r.pir, r.checked, r.url, r.body
                    ])?;
                    added += 1;
                }
            }
        }
        tx.commit()?;
        Ok(())
    })?;
    let rows = start.elapsed();
    c.execute_batch(INDEXES)?;
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    println!(
        "перенос: {names} имён, {added} раздач, вторых копий {twice}, не прочитано {}, строки за {:.1} с, с индексами {:.1} с, {}",
        broken.into_inner(),
        rows.as_secs_f64(),
        start.elapsed().as_secs_f64(),
        memory()
    );
    let mut q =
        c.prepare("SELECT name, SUM(pgsize) FROM dbstat GROUP BY name ORDER BY 2 DESC LIMIT 12");
    if let Ok(q) = &mut q {
        for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (name, size) = row?;
            println!("  {name}: {:.0} МБ", size as f64 / 1e6);
        }
    }
    println!(
        "  файл: {:.0} МБ",
        std::fs::metadata(path)?.len() as f64 / 1e6
    );
    Ok(())
}

/// Каждая запись из файлов читается из SQLite такой же.
pub fn check(data: &str, path: &str) -> Result<()> {
    let db = Db::new(ulov_config::Config::defaults(), data);
    db.rebuild_indexes()?;
    let keys = db.master_keys_where(|_| true);
    let (next, same, other, none) = (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    std::thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| -> Result<()> {
                let store = Store::open(path)?;
                while let Some(key) = keys.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let id: Option<i64> = store
                        .c
                        .prepare_cached("SELECT id FROM names WHERE key=?1")?
                        .query_row([&**key], |r| r.get(0))
                        .optional()?;
                    let mut got = Vec::new();
                    if let Some(id) = id {
                        store.releases(id, &mut got)?;
                    }
                    let got: HashMap<String, Torrent> = got.into_iter().collect();
                    let Ok(bucket) = db.open_read_no_cache(key) else {
                        continue;
                    };
                    for (url, t) in &bucket {
                        let Some(t) = t else { continue };
                        let n = match got.get(url) {
                            Some(g) if *g == **t => &same,
                            Some(_) => &other,
                            None => &none,
                        };
                        n.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Ok(())
            });
        }
    });
    println!(
        "сверка: одинаковых {}, отличаются {}, нет {}",
        same.into_inner(),
        other.into_inner(),
        none.into_inner()
    );
    Ok(())
}

/// Запросы для поиска и страницы для записи — одни и те же для обоих хранилищ.
pub fn sample(path: &str, queries: &str, pages: &str) -> Result<()> {
    let store = Store::open(path)?;
    let mut out = String::new();
    // Постоянная «случайная» выборка: номер, умноженный на простое число.
    let mut q = store
        .c
        .prepare("SELECT key FROM names ORDER BY (id * 2654435761) % 4294967296 LIMIT 3000")?;
    let keys: Vec<String> = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut n = 0;
    for (i, key) in keys.iter().enumerate() {
        let (name, orig) = key.split_once(':').unwrap_or((key, ""));
        let part = if i % 2 == 0 || orig.is_empty() {
            name
        } else {
            orig
        };
        // Имя целиком или его начало: так ищут на ходу.
        let part: String = part.chars().take(if i % 3 == 0 { 5 } else { 40 }).collect();
        if part.chars().count() >= 3 && n < 1500 {
            n += 1;
            out += &format!("{part}\n");
        }
    }
    std::fs::write(queries, out)?;
    let mut q = store.c.prepare(
        "SELECT n.key, t.name, r.url FROM releases r JOIN names n ON n.id=r.name JOIN trackers t ON t.id=r.tracker
         ORDER BY (r.id * 2654435761) % 4294967296 LIMIT 20000",
    )?;
    let mut out = String::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        out += &format!(
            "{}\t{}\t{}\n",
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?
        );
    }
    std::fs::write(pages, out)?;
    Ok(())
}

/// Ключи в памяти: одна строка на все и начала ключей в ней.
struct Keys {
    text: String,
    ends: Vec<(u32, i64)>,
}

impl Keys {
    fn load(c: &Connection) -> Result<Keys> {
        let (mut text, mut ends) = (String::new(), Vec::new());
        let mut q = c.prepare("SELECT id, key FROM names")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            text.push_str(r.get_ref(1)?.as_str()?);
            text.push('\n');
            ends.push((u32::try_from(text.len())?, r.get(0)?));
        }
        text.shrink_to_fit();
        ends.shrink_to_fit();
        Ok(Keys { text, ends })
    }

    fn find(&self, s: &str) -> Vec<i64> {
        let mut out: Vec<i64> = Vec::new();
        let mut from = 0;
        while let Some(at) = self.text[from..].find(s) {
            let at = from + at;
            let i = self.ends.partition_point(|(end, _)| *end as usize <= at);
            let (end, id) = self.ends[i];
            out.push(id);
            from = end as usize;
            if from >= self.text.len() {
                break;
            }
        }
        out
    }
}

fn find(c: &Connection, how: &str, keys: Option<&Keys>, q: &str) -> Result<Vec<i64>> {
    if let Some(keys) = keys {
        return Ok(keys.find(q));
    }
    let (sql, arg) = match how {
        "scan" => ("SELECT id FROM names WHERE instr(key, ?1)", q.to_owned()),
        _ => (
            "SELECT rowid FROM names_fts WHERE names_fts MATCH ?1",
            format!("\"{}\"", q.replace('"', "\"\"")),
        ),
    };
    let mut st = c.prepare_cached(sql)?;
    let ids = st
        .query_map([arg], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

pub fn search(how: &str, path: &str, queries: &str) -> Result<()> {
    let store = Store::open(path)?;
    let at = Instant::now();
    let keys = if how == "memory" {
        Some(Keys::load(&store.c)?)
    } else {
        None
    };
    if keys.is_some() {
        println!(
            "  ключи в память за {:.2} с, {}",
            at.elapsed().as_secs_f64(),
            memory()
        );
    }
    let (start, mut times, mut found) = (Instant::now(), Vec::new(), BTreeMap::new());
    let mut only_find = Vec::new();
    for q in lines(queries)? {
        let at = Instant::now();
        let ids = find(&store.c, how, keys.as_ref(), &q)?;
        only_find.push(at.elapsed());
        let mut out = Vec::new();
        for id in ids {
            store.releases(id, &mut out)?;
        }
        times.push(at.elapsed());
        found.insert(q, out.len());
    }
    println!("  подбор имён: {}", spread(only_find));
    report_search(&format!("sqlite/{how}"), start, times, &found);
    Ok(())
}

/// Страница парсера: прочитать полсотни раздач по номеру и обновить сиды одной
/// транзакцией.
fn write_page(store: &mut Store, page: &[crate::Seen]) -> Result<usize> {
    let tx = store
        .c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut n = 0;
    for seen in page {
        let tracker = store.trackers[&seen.tracker];
        let mut q =
            tx.prepare_cached("SELECT id, sid, body FROM releases WHERE tracker=?1 AND uid=?2")?;
        let row = q
            .query_row(params![tracker, uid(&seen.tracker, &seen.url)], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })
            .optional()?;
        let Some((id, sid, body)) = row else { continue };
        unpack(&body, &store.dict)?;
        n += tx
            .prepare_cached("UPDATE releases SET sid=?2 WHERE id=?1")?
            .execute(params![id, sid.unwrap_or(0) + 1])?;
    }
    tx.commit()?;
    Ok(n)
}

pub fn write(path: &str, list: &str) -> Result<()> {
    let mut store = Store::open(path)?;
    let pages = pages(list)?;
    let (start, (io, cpu)) = (Instant::now(), written());
    let (mut times, mut n) = (Vec::new(), 0);
    for page in &pages {
        let at = Instant::now();
        n += write_page(&mut store, page)?;
        times.push(at.elapsed());
    }
    store.c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    let (io2, cpu2) = written();
    println!(
        "sqlite: {} страниц ({n} раздач) за {:.1} с, {}, процессор {:.1} с, записано {} МБ, {}",
        pages.len(),
        start.elapsed().as_secs_f64(),
        spread(times),
        cpu2 - cpu,
        io2 - io,
        memory()
    );
    Ok(())
}

pub fn stats(path: &str) -> Result<()> {
    let store = Store::open(path)?;
    let start = Instant::now();
    let day = GoTime::now().unix_seconds() - 24 * 3600;
    let (n, all, new): (i64, i64, i64) = store.c.query_row(
        "SELECT count(*), sum(n), sum(new) FROM
         (SELECT count(*) n, sum(created >= ?1) new FROM releases GROUP BY tracker)",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    println!(
        "sqlite: {n} трекеров, раздач {all}, новых {new}, за {:.2} с, {}",
        start.elapsed().as_secs_f64(),
        memory()
    );
    // Обход с разбором каждой записи: так пойдут правки имён и озвучек.
    let start = Instant::now();
    let mut q = store.c.prepare("SELECT body FROM releases")?;
    let mut rows = q.query([])?;
    let mut n = 0usize;
    while let Some(r) = rows.next()? {
        n += usize::from(!unpack(r.get_ref(0)?.as_blob()?, &store.dict)?.is_empty());
    }
    println!(
        "sqlite: обход с разбором {n} записей за {:.1} с одним потоком, {}",
        start.elapsed().as_secs_f64(),
        memory()
    );
    Ok(())
}

/// Поиск, пока рядом пишет парсер и снимается копия базы.
pub fn busy(path: &str, queries: &str, list: &str, copy: &str) -> Result<()> {
    let queries = lines(queries)?;
    let pages = pages(list)?;
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| -> Result<()> {
        let reader = s.spawn(|| -> Result<Vec<Duration>> {
            let store = Store::open(path)?;
            let keys = Keys::load(&store.c)?;
            let mut times = Vec::new();
            for q in queries.iter().cycle() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let at = Instant::now();
                let mut out = Vec::new();
                for id in keys.find(q) {
                    store.releases(id, &mut out)?;
                }
                times.push(at.elapsed());
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(times)
        });
        let writer = s.spawn(|| -> Result<Vec<Duration>> {
            let mut store = Store::open(path)?;
            let mut times = Vec::new();
            for page in pages.iter().cycle() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let at = Instant::now();
                write_page(&mut store, page)?;
                times.push(at.elapsed());
            }
            Ok(times)
        });
        std::thread::sleep(Duration::from_secs(5));
        let at = Instant::now();
        let c = connect(path)?;
        let copied = c.execute("VACUUM INTO ?1", [copy]);
        println!(
            "копия: {copied:?} за {:.1} с, {:.0} МБ",
            at.elapsed().as_secs_f64(),
            std::fs::metadata(copy)?.len() as f64 / 1e6
        );
        std::thread::sleep(Duration::from_secs(5));
        stop.store(true, Ordering::Relaxed);
        for (what, t) in [("поиск", reader), ("запись", writer)] {
            let times = t.join().map_err(|_| anyhow::anyhow!("поток упал"))??;
            println!(
                "{what} под нагрузкой: {} раз, {}",
                times.len(),
                spread(times)
            );
        }
        Ok(())
    })?;
    let c = connect(copy)?;
    println!(
        "копия цела: {}",
        c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))?
    );
    println!("{}", memory());
    Ok(())
}

/// Пишет, пока его не убьют; номер каждой записанной транзакции — в stdout.
pub fn crash_writer(path: &str) -> Result<()> {
    use std::io::Write;
    let mut c = connect(path)?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS crash(n INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
    )?;
    let mut n: i64 = c.query_row("SELECT coalesce(max(n), 0) FROM crash", [], |r| r.get(0))?;
    let mut out = std::io::stdout().lock();
    loop {
        n += 1;
        let tx = c.transaction()?;
        tx.execute("INSERT INTO crash VALUES(?1, ?1, 0)", [n])?;
        // Раздачи меняются в той же транзакции, что и её отметка.
        tx.execute("UPDATE releases SET sid=?1 WHERE id BETWEEN ?1 * 7919 % 2000000 AND ?1 * 7919 % 2000000 + 49", [n])?;
        tx.execute("UPDATE crash SET b=a WHERE n=?1", [n])?;
        tx.commit()?;
        writeln!(out, "{n}")?;
        out.flush()?;
    }
}

pub fn crash(path: &str, rounds: u32) -> Result<()> {
    use std::io::{BufRead, BufReader};
    let (mut lost, mut torn, mut broken) = (0, 0, 0);
    let mut last = 0i64;
    for round in 0..rounds {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["crash-writer", path])
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let out = child.stdout.take().context("stdout")?;
        let reader = std::thread::spawn(move || {
            BufReader::new(out)
                .lines()
                .map_while(|l| l.ok()?.parse::<i64>().ok())
                .last()
        });
        std::thread::sleep(Duration::from_millis(400 + 137 * u64::from(round % 7)));
        // Убит без предупреждения, как при OOM.
        child.kill()?;
        child.wait()?;
        last = reader.join().ok().flatten().unwrap_or(last);
        let c = connect(path)?;
        let max: i64 = c.query_row("SELECT coalesce(max(n), 0) FROM crash", [], |r| r.get(0))?;
        lost += i64::from(max < last);
        torn += c.query_row("SELECT count(*) FROM crash WHERE a != b", [], |r| {
            r.get::<_, i64>(0)
        })?;
        let check: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        broken += i64::from(check != "ok");
    }
    println!(
        "убит {rounds} раз, записано транзакций {last}: потеряно подтверждённых {lost}, половинчатых {torn}, база испорчена {broken} раз"
    );
    Ok(())
}
