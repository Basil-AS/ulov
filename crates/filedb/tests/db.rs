//! Чтение и запись базы, поиск по ключам и копии дня.

mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;
use ulov_filedb::{Bucket, Db, GoTime, Torrent, name_to_hash};

fn torrent(v: serde_json::Value) -> Torrent {
    v.as_object().unwrap().clone()
}

fn bucket(url: &str, v: serde_json::Value) -> Bucket {
    Bucket::from([(url.to_owned(), Some(torrent(v).into()))])
}

fn open(dir: &Path) -> Db {
    Db::open(ulov_config::Config::defaults(), dir).unwrap()
}

fn title(b: &Bucket, url: &str) -> String {
    ulov_filedb::as_string(b[url].as_ref().unwrap().get("title")).into_owned()
}

/// Дата `ДД-ММ-ГГГГ` по местному календарю `days` дней назад — так называются копии.
fn local_date(days_ago: i64) -> String {
    use jiff::ToSpan;
    let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
    let d = now.checked_sub(days_ago.days()).unwrap().date();
    format!("{:02}-{:02}-{:04}", d.day(), d.month(), d.year())
}

fn seed_key(db: &Db, key: &str) {
    let b = bucket("u", json!({"name": key}));
    db.save_bucket(key, b, GoTime::now()).unwrap();
}

fn seed(db: &Db, name: &str, url: &str, title: &str) -> String {
    let key = name_to_hash(name, name);
    let row =
        json!({"title": title, "name": name, "originalname": name, "trackerName": "rutracker"});
    db.save_bucket(&key, bucket(url, row), GoTime::now())
        .unwrap();
    key
}

#[test]
fn saving_from_many_threads() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = name_to_hash("concurrent", "concurrent");
    std::thread::scope(|scope| {
        for i in 0..32 {
            let (db, key) = (&db, &key);
            scope.spawn(move || {
                let url = format!("http://x/{i}");
                let row = json!({"title": "Movie 720p", "trackerName": "rutor"});
                db.save_bucket(key, bucket(&url, row.clone()), GoTime::now())
                    .unwrap();
                let own = name_to_hash(&format!("own {i}"), "");
                db.save_bucket(&own, bucket(&url, row), GoTime::now())
                    .unwrap();
                assert_eq!(db.open_read(&own).unwrap().len(), 1);
            });
        }
    });
    assert_eq!(db.key_count(), 33);
    // Сохраняется бакет целиком, последний победил.
    assert_eq!(db.open_read(&key).unwrap().len(), 1);
}

/// Записанное видно и после убитого процесса: здесь базу никто не закрывал.
#[test]
fn another_process_sees_every_save() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = seed(&db, "local movie", "https://example.test/1", "T");
    let other = open(tmp.path());
    assert!(other.has_key(&key));
    db.checkpoint().unwrap();
    db.save_bucket(&key, Bucket::new(), GoTime::now()).unwrap();
    assert!(!other.has_key(&key));
}

// ---------------------------------------------------------------- lastupdatedb_test.go

#[test]
fn last_update_db_is_utc() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    assert_eq!(db.last_update_db(), "01.01.2000 01:01");
    // 2026-05-09T12:00:00Z
    db.save_bucket(
        "a:a",
        bucket("u", json!({"name": "a"})),
        GoTime::from_unix(1_778_328_000, 0),
    )
    .unwrap();
    assert_eq!(db.last_update_db(), "09.05.2026 12:00");
}

// ---------------------------------------------------------------- searchkeys_test.go

#[test]
fn matching_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    for key in ["f1:f1themovie", "formula1:f1themovie", "other:other"] {
        db.save_bucket(key, bucket("u", json!({"name": key})), GoTime::now())
            .unwrap();
    }
    let got = db.matching_shard_keys(&["f1", "f1themovie"], false, 0);
    assert_eq!(
        got,
        BTreeSet::from(["f1:f1themovie".into(), "formula1:f1themovie".into()])
    );
    assert!(
        db.matching_shard_keys(&[""], true, 0).is_empty(),
        "пустой запрос не должен совпадать со всем"
    );
    assert_eq!(
        db.matching_shard_keys(&["ormula"], true, 0),
        BTreeSet::from(["formula1:f1themovie".into()])
    );
    assert_eq!(db.matching_shard_keys(&["f1t"], true, 1).len(), 1);
    // Ключ с пробелами вокруг двоеточия приходит от чужого сервера.
    for key in ["ян :yan", "\"q\":w"] {
        db.save_bucket(key, bucket("u", json!({"name": key})), GoTime::now())
            .unwrap();
        let part = key.split(':').next().unwrap().trim();
        for partial in [false, true] {
            let found = db.matching_shard_keys(&[part], partial, 0);
            assert_eq!(found, BTreeSet::from([key.into()]), "{key}");
        }
    }
    // Две буквы — это четыре байта. Слово — и в середине, и с кавычкой внутри.
    seed_key(&db, "баян:accordion");
    assert_eq!(db.matching_shard_keys(&["ап", "ян"], true, 5).len(), 2);
    seed_key(&db, "xx\"yy:z");
    assert_eq!(db.matching_shard_keys(&["x\"y"], true, 0).len(), 1);
}

/// У многих ключей одно время: перенос старой базы, `/sync`. Обходы порциями не
/// теряют и не повторяют ни одного.
#[test]
fn passes_over_many_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let at = GoTime::from_unix(1_700_000_000, 0);
    let mut want: Vec<String> = (0..600).map(|n| format!("k{n:03}:f1{n:03}")).collect();
    for key in &want {
        let t = json!({"url": "u", "title": key});
        db.save_bucket(key, bucket("u", t), at).unwrap();
    }
    let later = ulov_filedb::gotime::to_file_time_utc(at) - 1;
    let after: Vec<_> = db.entries_after(later).map(|e| e.key.to_string()).collect();
    assert_eq!(after, want);
    assert_eq!(db.entries_after(later + 1).count(), 0);
    let mut all: Vec<_> = db.buckets().map(|(e, _)| e.key.to_string()).collect();
    all.sort();
    assert_eq!(all, want);
    // Номер каждого имени приводит обратно к ключу, пока имя есть.
    let ids: Vec<_> = db
        .numbered_buckets()
        .map(|(id, e, b)| {
            assert_eq!(title(&b, "u"), *e.key);
            assert_eq!(db.key(id).unwrap().as_ref(), Some(&e.key));
            (e.key, id)
        })
        .collect();
    assert_eq!(ids.len(), 600);
    let (key, id) = &ids[250];
    db.save_bucket(key, Bucket::new(), at).unwrap();
    assert_eq!(db.key(*id).unwrap(), None);
    let t = json!({"url": "u", "title": key});
    db.save_bucket(key, bucket("u", t), at).unwrap();

    // Частое слово (больше 5000 ключей) ищет обход половин — и находит первые.
    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    base.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i+1 FROM n WHERE i<6500)
         INSERT INTO names(id, key, updated) SELECT i, 'k'||(9999-i)||':xf1'||(9999-i), 1 FROM n;
         INSERT INTO parts SELECT 'xf1'||(9999-id), id FROM names WHERE id>=1000;
         INSERT INTO names_fts(names_fts) VALUES('rebuild');",
    )
    .unwrap();
    want.extend(["k3499:xf13499".into(), "k3500:xf13500".into()]);
    let found = db.matching_shard_keys(&["f1"], true, 602);
    assert!(
        found
            .iter()
            .map(|k| &**k)
            .eq(BTreeSet::from_iter(want.iter().map(|k| &**k)))
    );
}

/// Отличие от Go: при лимите неточный подбор берёт части по алфавиту, сначала
/// префиксы, потом вхождения. В Go это порядок обхода карты — набор случаен.
#[test]
fn limited_partial_match_is_alphabetical() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    for key in ["zz:az", "ya:xa", "ab:bb", "aa:zz", "ba:ac"] {
        db.save_bucket(key, bucket("u", json!({"name": key})), GoTime::now())
            .unwrap();
    }
    let got = |limit| {
        let mut v: Vec<String> = db
            .matching_shard_keys(&["a"], true, limit)
            .iter()
            .map(|k| k.to_string())
            .collect();
        v.sort();
        v
    };
    // Префиксы по алфавиту: aa → aa:zz, ab → ab:bb, ac → ba:ac, az → zz:az.
    assert_eq!(got(2), ["aa:zz", "ab:bb"]);
    assert_eq!(got(3), ["aa:zz", "ab:bb", "ba:ac"]);
    // Префиксы кончились — вхождения: ba (уже взят), xa → ya:xa.
    assert_eq!(got(5), ["aa:zz", "ab:bb", "ba:ac", "ya:xa", "zz:az"]);

    let got = |terms: &[&str], limit| {
        let found = db.matching_shard_keys(terms, true, limit);
        found.iter().map(|k| k.to_string()).collect::<Vec<_>>()
    };
    for key in ["0m1:q", "m1a:m1b", "m1c:z", "m1d:z", "k9:z"] {
        seed_key(&db, key);
    }
    // «0m1» по алфавиту раньше, но начинается не с того; «m1a:m1b» подходит дважды.
    assert_eq!(got(&["m1"], 2), ["m1a:m1b", "m1c:z"]);
    assert_eq!(got(&["m1"], 4), ["0m1:q", "m1a:m1b", "m1c:z", "m1d:z"]);
    // По алфавиту идёт половина, в которой слово есть, а не весь ключ.
    seed_key(&db, "a:z7m7");
    seed_key(&db, "b7m7:q");
    assert_eq!(got(&["7m7"], 1), ["b7m7:q"]);
    // Порядок слов запроса ничего не решает.
    assert_eq!(got(&["m1", "k9"], 1), got(&["k9", "m1"], 1));
    assert_eq!(got(&["m1c", "k"], 1), ["m1c:z"]);
    assert_eq!(got(&["m1", "k"], 1), ["k9:z"]);
}

/// Удалённое имя не находится ничем.
#[test]
fn saving_an_empty_bucket_drops_the_key() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = seed(&db, "gone", "http://x/g", "T");
    let found = |db: &Db| {
        (
            db.matching_shard_keys(&["gone"], false, 0).len(),
            db.matching_shard_keys(&["on"], true, 0).len(),
            db.matching_shard_keys(&["one"], true, 0).len(),
            db.key_count(),
        )
    };
    assert_eq!(found(&db), (1, 1, 1, 1));
    db.save_bucket(&key, Bucket::new(), GoTime::now()).unwrap();
    assert_eq!(found(&db), (0, 0, 0, 0));
    assert!(db.open_read(&key).unwrap().is_empty());
    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    let left: i64 = base
        .query_row("SELECT COUNT(*) FROM releases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
    // Ключ из пробелов не сохраняется.
    seed(&db, "other", "http://x/o", "T");
    db.save_bucket(" ", bucket("u", json!({})), GoTime::now())
        .unwrap();
    assert_eq!(db.key_count(), 1);
}

#[test]
fn locked_read_modify_write() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = seed(&db, "locked", "http://x/1", "one");
    let (mut b, guard) = db.open_locked(&key).unwrap();
    let two = torrent(json!({"title": "two", "name": "locked"}));
    b.insert("http://x/2".into(), Some(two.into()));
    db.save_bucket_locked(&guard, &key, b, GoTime::now())
        .unwrap();
    drop(guard);
    assert_eq!(db.open_read(&key).unwrap().len(), 2);
}

/// Записи возвращаются ровно такими, какими их сохранили.
#[test]
fn records_come_back_as_they_were() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = name_to_hash("records", "records");
    let row = |v: serde_json::Value| Some(Arc::new(torrent(v)));
    let done = "ulov";
    let want = Bucket::from([
        ("http://x/null".to_owned(), None),
        ("http://x/empty".to_owned(), row(json!({"_sn": done}))),
        (
            "http://x/own".to_owned(),
            row(json!({"url": "http://x/own", "_sn": done, "size": 1u64 << 60, "f": 1.5})),
        ),
        (
            "http://x/other".to_owned(),
            row(json!({"url": "http://y/other", "_sn": done, "ffprobe": [{"a": null}]})),
        ),
        (
            "http://x/none".to_owned(),
            row(json!({"url": null, "_sn": done})),
        ),
    ]);
    db.save_bucket(&key, want.clone(), GoTime::now()).unwrap();
    let mut got = db.open_read(&key).unwrap();
    for (url, t) in &mut got {
        // Поля, которые считаются при сохранении.
        if let (Some(t), Some(Some(want))) = (t, want.get(url)) {
            Arc::make_mut(t).retain(|field, _| want.contains_key(field));
        }
    }
    let plain = |b: &Bucket| serde_json::to_string(b).unwrap();
    assert_eq!(plain(&got), plain(&want));
}

/// На диск уходит только то, что поменялось, а неудачная запись не оставляет ничего.
#[test]
fn only_changes_are_written() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let row = |url: &str, tracker: &str, sid: i64| {
        let t = json!({"url": url, "title": "T", "trackerName": tracker, "sid": sid});
        bucket(url, t)
    };
    let mut b = row("http://x/1", "rutor", 1);
    b.extend(row("http://x/2", "rutor", 1));
    b.insert("http://x/3".into(), None);
    db.save_bucket("a:a", b, GoTime::now()).unwrap();
    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    base.execute_batch(
        "CREATE TABLE written(url TEXT);
         CREATE TRIGGER w AFTER INSERT ON releases BEGIN INSERT INTO written VALUES(NEW.url); END;
         CREATE TRIGGER bad BEFORE INSERT ON releases WHEN NEW.url='http://x/bad'
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    let list = |sql: &str| -> Vec<String> {
        let mut q = base.prepare(sql).unwrap();
        let rows = q.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let mut b = db.open_read("a:a").unwrap();
    b.extend(row("http://x/2", "rutor", 2));
    b.extend(row("http://x/3", "rutor", 3));
    db.save_bucket("a:a", b.clone(), GoTime::now()).unwrap();
    assert_eq!(
        list("SELECT url FROM written ORDER BY url"),
        ["http://x/2", "http://x/3"]
    );
    let saved = db.open_read("a:a").unwrap();
    assert!(saved["http://x/3"].is_some());

    b.extend(row("http://x/4", "toloka", 1));
    b.extend(row("http://x/bad", "toloka", 1));
    db.save_bucket("a:a", b, GoTime::now()).unwrap_err();
    assert_eq!(db.open_read("a:a").unwrap(), saved);
    // Трекер, который завела неудачная запись, заводится снова.
    db.save_bucket("b:b", row("http://x/5", "toloka", 1), GoTime::now())
        .unwrap();
    let trackers =
        "SELECT t.name FROM releases r JOIN trackers t ON t.id=r.tracker WHERE r.url='http://x/5'";
    assert_eq!(list(trackers), ["toloka"]);
}

/// Нулевое время Go — «сейчас».
#[test]
fn a_zero_time_is_now() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let before = GoTime::now().unix_seconds();
    db.save_bucket(
        "a:a",
        bucket("u", json!({"title": "T"})),
        ulov_filedb::gotime::ZERO,
    )
    .unwrap();
    assert!(db.master_entries()["a:a"].update_time.unix_seconds() >= before);
}

/// Испорченная запись не мешает читать остальные, даже под тем же ключом.
#[test]
fn a_broken_record() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = seed(&db, "broken", "http://x/1", "T");
    let mut b = db.open_read(&key).unwrap();
    b.insert("http://x/2".into(), None);
    db.save_bucket(&key, b, GoTime::now()).unwrap();
    let urls = |b: Bucket| b.into_keys().collect::<Vec<_>>();
    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    let spoil = |body: &str| {
        base.execute_batch(&format!(
            "UPDATE releases SET body={body} WHERE url='http://x/1'"
        ))
        .unwrap();
    };
    assert_eq!(db.unreadable_keys(), Vec::<ulov_filedb::Key>::new());
    for body in ["x''", "x'00'", "x'0001'", "x'0028b52ffd'"] {
        spoil(body);
        assert_eq!(urls(db.open_read(&key).unwrap()), ["http://x/2"], "{body}");
        let all: Vec<_> = db.buckets().flat_map(|(_, b)| urls(b)).collect();
        assert_eq!(all, ["http://x/2"], "{body}");
        assert_eq!(db.unreadable_keys(), [key.clone().into()], "{body}");
        let found = db.find_corrupt(1)["corrupt"]["unreadableBucket"].clone();
        assert_eq!(found["count"], 1);
        let e = found["sample"][0]["error"].as_str().unwrap();
        assert!(e.contains("record http://x/1: "), "{body}: {e}");
    }
    // Парсер встретил раздачу снова — всё исправлено.
    let mut draft = db.open_draft(&key).unwrap();
    let t = torrent(json!({"url": "http://x/1", "title": "Новое"}));
    draft.insert("http://x/1".into(), Some(Arc::new(t)));
    db.save_draft(&key, draft, GoTime::now()).unwrap();
    assert_eq!(db.unreadable_keys(), Vec::<ulov_filedb::Key>::new());
    assert_eq!(urls(db.open_read(&key).unwrap()).len(), 2);

    // Нет словаря или в столбце не то — дело не в одной записи, и это ошибка.
    for body in ["x'07aa'", "'text'", "5"] {
        spoil(body);
        db.open_read(&key).unwrap_err();
        assert!(db.open_draft(&key).is_err());
        assert_eq!(db.buckets().count(), 0);
        assert_eq!(db.unreadable_keys(), [key.clone().into()], "{body}");
    }
}

/// Базу более новой версии программа не трогает.
#[test]
fn a_base_of_another_version() {
    let tmp = tempfile::tempdir().unwrap();
    drop(open(tmp.path()));
    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    base.pragma_update(None, "user_version", 99).unwrap();
    let e = Db::open(ulov_config::Config::defaults(), tmp.path());
    assert!(e.is_err_and(|e| e.to_string().contains("version 99")));
}

/// Словарь появляется, когда раздач набралось много; прежние записи читаются.
#[test]
fn a_dictionary_is_built_once_there_is_enough() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let first = seed(&db, "first", "http://x/first", "T");
    assert!(!db.train_dictionary().unwrap());
    let rows: Bucket = (0..6000)
        .map(|n| {
            let url = format!("https://rutracker.org/forum/viewtopic.php?t={n}");
            let hash = ulov_filedb::md5_hex(&url);
            let t = json!({
                "url": url, "title": format!("Фильм {hash} (2020) WEB-DL 1080p"),
                "name": "Фильм", "originalname": "Movie", "trackerName": "rutracker",
                "magnet": format!("magnet:?xt=urn:btih:{hash}00000000"), "_sn": "фильм",
            });
            (url, Some(Arc::new(torrent(t))))
        })
        .collect();
    let key = name_to_hash("Фильм", "Movie");
    db.save_bucket(&key, rows, GoTime::now()).unwrap();
    let rows = db.open_read(&key).unwrap();
    let size = || {
        let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
        base.query_row("SELECT SUM(length(body)) FROM releases", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = size();
    assert!(db.train_dictionary().unwrap());
    assert!(!db.train_dictionary().unwrap());
    assert_eq!(size(), before);
    assert_eq!(db.open_read(&key).unwrap(), rows);
    // Записи без изменений остаются как есть, поменявшиеся сжимаются со словарём.
    let changed: Bucket = rows
        .into_iter()
        .map(|(url, t)| {
            let mut t = t.unwrap();
            Arc::make_mut(&mut t).insert("sid".into(), 7.into());
            (url, Some(t))
        })
        .collect();
    db.save_bucket(&key, changed.clone(), GoTime::now())
        .unwrap();
    assert!(size() * 3 < before * 2, "{} и {before}", size());
    for db in [db, open(tmp.path())] {
        assert_eq!(db.open_read(&key).unwrap(), changed);
        assert_eq!(db.open_read(&first).unwrap().len(), 1);
    }
}

/// Указатели сходятся с таблицами после всех видов записи: поиск по части имени
/// берёт ключи только из них.
#[test]
fn indexes_follow_the_tables() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let row = |url: &str| {
        bucket(
            url,
            json!({"url": url, "title": "T", "trackerName": "rutor"}),
        )
    };
    let save = |key: &str, b: Bucket| db.save_bucket(key, b, GoTime::now()).unwrap();
    for n in 0..30 {
        save(
            &format!("имя{n}:name{n}"),
            row(&format!("http://x/torrent/{n}")),
        );
    }
    for n in (0..30).step_by(3) {
        save(&format!("имя{n}:name{n}"), Bucket::new());
    }
    // Освободившееся место занимает другой ключ, а прежний приходит снова.
    save("другое:other", row("http://x/torrent/100"));
    save("имя3:name3", row("http://x/torrent/3"));
    save("другое:other", row("http://x/torrent/101"));
    let found = |part: &str| db.matching_shard_keys(&[part], true, 0).len();
    assert_eq!((found("name"), found("друг"), found("name6")), (21, 1, 0));

    let base = Connection::open(tmp.path().join("ulov.db")).unwrap();
    let count = |sql: &str| base.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM names"), 22);
    assert_eq!(count("SELECT COUNT(*) FROM parts"), 44);
    assert_eq!(count("SELECT COUNT(*) FROM releases"), 22);
    // Сверяет указатель с таблицей имён; расхождение — ошибка.
    base.execute(
        "INSERT INTO names_fts(names_fts, rank) VALUES('integrity-check', 1)",
        [],
    )
    .unwrap();
}

// ---------------------------------------------------------------- копии дня

/// На место испорченной базы встаёт самая новая целая копия, прежний файл остаётся.
#[test]
fn the_file_comes_back_from_a_sound_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = open(dir);
    let key = seed(&db, "probe", "http://x/a", "ИЗ КОПИИ");
    db.daily_copy().unwrap();
    seed(&db, "probe", "http://x/a", "ПОСЛЕ");
    drop(db);
    let copy = |days: i64| dir.join(format!("backup/ulov-{}.db", local_date(days)));
    fs::rename(copy(0), copy(2)).unwrap();
    fs::write(copy(1), b"not a database at all, just some text").unwrap();
    let copies = Db::copies(dir);
    assert_eq!(
        (copies.len(), &copies[0].0, &copies[1].0),
        (2, &local_date(1), &local_date(2))
    );
    assert!(copies[0].1.is_some() && copies[1].1.is_none());

    fs::write(dir.join("ulov.db"), vec![7; 9000]).unwrap();
    let e = Db::open(ulov_config::Config::defaults(), dir)
        .err()
        .unwrap();
    assert!(e.is_damage(), "{e}");
    fs::write(dir.join("ulov.db-wal"), b"wal").unwrap();
    // Копия за этот день испорчена, за тот — её не было.
    for date in [local_date(1), local_date(5)] {
        assert_eq!(Db::restore_file(dir, &date).unwrap(), None);
    }
    assert_eq!(fs::read(dir.join("ulov.db")).unwrap(), [7; 9000]);
    assert_eq!(Db::restore_file(dir, "").unwrap(), Some(local_date(2)));
    assert_eq!(fs::read(dir.join("ulov.db.damaged")).unwrap(), [7; 9000]);
    assert_eq!(fs::read(dir.join("ulov.db.damaged-wal")).unwrap(), b"wal");
    assert!(copy(2).exists() && !dir.join("ulov.db.restore").exists());
    assert_eq!(
        title(&open(dir).open_read(&key).unwrap(), "http://x/a"),
        "ИЗ КОПИИ"
    );
}

#[test]
fn a_copy_of_the_day_does_not_change() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let key = seed(&db, "probe", "http://x/a", "ПЕРВОЕ");
    let backup = tmp.path().join("backup");
    fs::create_dir_all(&backup).unwrap();
    let today = local_date(0);
    fs::write(backup.join(format!("ulov-{today}.db.partial")), b"half").unwrap();
    db.daily_copy().unwrap();
    seed(&db, "probe", "http://x/a", "ВТОРОЕ");
    seed(&db, "new", "http://x/b", "НОВОЕ");
    // За день копия одна.
    db.daily_copy().unwrap();
    let names: Vec<_> = fs::read_dir(&backup)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, [format!("ulov-{today}.db")]);

    let copies = db.snapshots_for_key(&key);
    assert_eq!(copies.len(), 1);
    assert_eq!((copies[0].readable, copies[0].records), (true, 1));
    assert_eq!(copies[0].date, today);
    assert!(db.snapshots_for_key("new:new").is_empty());
    let time = db.master_entries()[&key];
    db.restore_bucket_from_snapshot(&key, "").unwrap();
    assert_eq!(title(&db.open_read(&key).unwrap(), "http://x/a"), "ПЕРВОЕ");
    assert_eq!(db.master_entries()[&key], time);
    for (key, date) in [("new:new", ""), (&*key, "01-01-2020"), ("nokey", "")] {
        db.restore_bucket_from_snapshot(key, date).unwrap_err();
    }
}

#[test]
fn old_copies_are_pruned() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    seed(&db, "prune probe", "http://x/d", "T");
    let backup = tmp.path().join("backup");
    let day = |days: i64| {
        [
            backup.join(format!("ulov-{}.db", local_date(days))),
            backup.join(format!("fdb-{}", local_date(days))),
            tmp.path().join(format!("masterDb_{}.bz", local_date(days))),
        ]
    };
    fs::create_dir_all(&backup).unwrap();
    for days in [1, 4] {
        let [copy, snapshot, index] = day(days);
        fs::create_dir_all(snapshot.join("00")).unwrap();
        fs::write(copy, b"x").unwrap();
        fs::write(index, b"x").unwrap();
    }
    let unfinished = backup.join("fdb-01-01-2020.partial");
    let others = [
        backup.join("fdb-foreign"),
        backup.join("ulov-31-02-2020.db"),
    ];
    for path in others.iter().chain([&unfinished]) {
        fs::create_dir_all(path).unwrap();
    }
    db.daily_copy().unwrap();
    assert!(day(4).iter().all(|p| !p.exists()));
    assert!(day(1).iter().chain(&others).all(|p| p.exists()));
    assert!(!unfinished.exists());
}
