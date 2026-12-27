//! Перенос старой базы, которую оставил убитый процесс, — и перенос, который
//! прервали самого.

mod support;

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use ulov_config::Config;
use ulov_filedb::{Db, GoTime, bucket_path};

fn bucket(name: &str, original: &str) -> Vec<u8> {
    let url = format!("http://t.test/{name}");
    let t = json!({
        "url": url, "trackerName": "rutor", "title": format!("{name} / {original} (2020)"),
        "name": name, "originalname": original, "types": ["movie"],
        "createTime": "2020-01-01T00:00:00Z", "updateTime": "2020-01-01T00:00:00Z",
    });
    support::gzip(json!({url: t}).to_string().as_bytes())
}

fn index(dir: &Path, keys: &[&str]) {
    let entry = json!({"updateTime": "2020-09-13T12:26:40Z", "fileTime": 132444736000000000i64});
    let index: Value = keys
        .iter()
        .map(|k| ((*k).to_owned(), entry.clone()))
        .collect();
    let index = support::gzip(index.to_string().as_bytes());
    fs::write(dir.join("masterDb.bz"), index).unwrap();
}

fn open(dir: &Path) -> Db {
    Db::open(Config::default(), dir).unwrap()
}

fn keys(db: &Db) -> Vec<String> {
    let keys = db.sorted_master_keys();
    keys.iter().map(|k| k.to_string()).collect()
}

/// Файлы писались чаще индекса: у последних раздач ключа в нём нет.
#[test]
fn buckets_missing_from_the_index_are_moved_too() {
    for levels in [2, 1] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        support::old_bucket(dir, levels, "старый:old", &bucket("Старый", "Old"));
        support::old_bucket(dir, levels, "новый:new", &bucket("Новый", "New"));
        support::old_bucket(dir, levels, "пустой:empty", &support::gzip(b"{}"));
        support::old_bucket(dir, levels, "битый:broken", b"");
        // Ключ из пробелов и раздача без имени: искать их не по чему.
        support::old_bucket(dir, levels, " ", &bucket("Пробел", "Space"));
        support::old_bucket(dir, levels, ":", &bucket("", ""));
        // Раздача лежит и под своим ключом, и в старом файле под чужим.
        support::old_bucket(dir, levels, "Старый:Old", &bucket("Старый", "Old"));
        let new = bucket_path(dir, levels, "новый:new");
        fs::copy(&new, new.with_extension("tmp")).unwrap();
        fs::write(dir.join("fdb/README"), b"x").unwrap();
        index(dir, &["старый:old", "битый:broken", " "]);

        let before = GoTime::now();
        let db = open(dir);
        assert_eq!(keys(&db), ["новый:new", "старый:old"]);
        let entries = db.master_entries();
        let old = GoTime::from_unix(1_600_000_000, 0);
        assert_eq!(entries["старый:old"].update_time, old);
        // Время в FILETIME — с точностью до 100 нс.
        let new = entries["новый:new"].update_time.unix_nanos();
        assert!(new >= before.unix_nanos() - 100);
        assert_eq!(db.open_read("новый:new").unwrap().len(), 1);
    }
}

/// Прерванный перенос начинается заново, а старые файлы остаются.
#[test]
fn an_interrupted_move_starts_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    support::old_bucket(dir, 2, "имя:name", &bucket("Имя", "Name"));
    index(dir, &["имя:name"]);
    fs::write(dir.join("ulov.db.import"), b"half").unwrap();
    assert_eq!(keys(&open(dir)), ["имя:name"]);
    assert!(!dir.join("ulov.db.import").exists());
    assert!(bucket_path(dir, 2, "имя:name").exists() && dir.join("masterDb.bz").exists());
}

/// Переносится база один раз: новое при следующих запусках остаётся.
#[test]
fn the_move_happens_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    support::old_bucket(dir, 2, "имя:name", &bucket("Имя", "Name"));
    index(dir, &["имя:name"]);
    let db = open(dir);
    let moved = db.open_read("имя:name").unwrap();
    db.save_bucket("новое:new", moved, GoTime::now()).unwrap();
    db.save_bucket("имя:name", Default::default(), GoTime::now())
        .unwrap();
    drop(db);
    assert_eq!(keys(&open(dir)), ["новое:new"]);
}

/// Время ключа, у которого в индексе нет FILETIME, — `updateTime` индекса.
#[test]
fn a_key_without_file_time() {
    let tmp = tempfile::tempdir().unwrap();
    support::old_bucket(tmp.path(), 2, "имя:name", &bucket("Имя", "Name"));
    let entry = json!({"имя:name": {"updateTime": "2020-09-13T12:26:40Z", "fileTime": 0}});
    let entry = support::gzip(entry.to_string().as_bytes());
    fs::write(tmp.path().join("masterDb.bz"), entry).unwrap();
    let at = open(tmp.path()).master_entries()["имя:name"].update_time;
    assert_eq!(at, GoTime::from_unix(1_600_000_000, 0));
}

/// Раздач много — перенос сразу строит словарь и сжимает с ним все записи.
#[test]
fn a_large_base_is_packed_with_a_dictionary() {
    let tmp = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..1700).map(|n| format!("фильм{n}:movie{n}")).collect();
    for name in &names {
        let rows: serde_json::Map<String, Value> = (0..3)
            .map(|n| {
                let hash = ulov_filedb::md5_hex(&format!("{name}{n}"));
                let url = format!("http://t.test/{hash}");
                let t = json!({
                    "url": url, "trackerName": "rutor", "title": format!("Фильм {hash} WEB-DL"),
                    "magnet": format!("magnet:?xt=urn:btih:{hash}"),
                });
                (url, t)
            })
            .collect();
        let rows = support::gzip(Value::from(rows).to_string().as_bytes());
        support::old_bucket(tmp.path(), 2, name, &rows);
    }
    let keys: Vec<&str> = names.iter().map(|n| &**n).collect();
    index(tmp.path(), &keys);
    let db = open(tmp.path());
    assert_eq!(db.open_read(&names[7]).unwrap().len(), 3);
    let base = rusqlite::Connection::open(tmp.path().join("ulov.db")).unwrap();
    let sql = "SELECT COUNT(*) FROM releases WHERE substr(body, 1, 1) = x'01'";
    let packed: i64 = base.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(packed, 5100);
}

/// Чужие каталоги рядом с бакетами раскладку не меняют.
#[test]
fn other_directories_do_not_hide_the_layout() {
    for levels in [2, 1] {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["x", "zz", "abc", "й"] {
            fs::create_dir_all(tmp.path().join("fdb").join(name)).unwrap();
        }
        support::old_bucket(tmp.path(), levels, "имя:name", &bucket("Имя", "Name"));
        // Порядок каталогов у файловой системы любой: чужие — и до бакета, и после.
        for name in ["y", "zy", "abcd", "ю"] {
            fs::create_dir_all(tmp.path().join("fdb").join(name)).unwrap();
        }
        index(tmp.path(), &["имя:name"]);
        let db = open(tmp.path());
        assert_eq!(keys(&db), ["имя:name"]);
        assert_eq!(db.open_read("имя:name").unwrap().len(), 1);
    }
}

/// Старой базы нет — новая пустая, даже если каталог `fdb` остался.
#[test]
fn nothing_to_move() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("data/fdb")).unwrap();
    let db = open(&tmp.path().join("data"));
    assert_eq!(db.key_count(), 0);
    assert_eq!(db.last_update_db(), "01.01.2000 01:01");
}
