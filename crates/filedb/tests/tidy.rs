//! Порядок в базе: имена и лишние копии.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use ulov_config::Config;
use ulov_filedb::{Bucket, Db, GoTime, Tidied, gotime, name_to_hash};

const DAY1: &str = "2026-10-01T00:00:00Z";
const DAY2: &str = "2026-10-02T00:00:00Z";
const DAY3: &str = "2026-10-03T00:00:00Z";
/// Время бакетов в индексе, раньше всех записей.
const INDEXED: i64 = 1_700_000_000;

fn open(dir: &Path) -> Db {
    std::fs::create_dir_all(dir.join("fdb")).unwrap();
    let db = Db::new(Config::default(), dir);
    db.rebuild_indexes().unwrap();
    db
}

fn tidy(db: &Db) -> (usize, usize) {
    let done = db.tidy(&AtomicBool::new(false)).unwrap();
    // Второй проход не находит ничего.
    assert_eq!(db.tidy(&AtomicBool::new(false)), Some(Tidied::default()));
    (done.renamed, done.outdated)
}

fn row(tracker: &str, url: &str, original: &str, created: &str) -> Value {
    json!({
        "url": url, "trackerName": tracker, "name": "Ноктюрн", "originalname": original,
        "title": format!("Ноктюрн / {original} (2026) WEB-DLRip"), "types": ["serial"],
        "magnet": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        "createTime": created, "updateTime": created, "_sn": "ноктюрн", "_so": "старое",
    })
}

fn key(r: &Value) -> String {
    name_to_hash(
        r["name"].as_str().unwrap(),
        r["originalname"].as_str().unwrap(),
    )
}

/// Записи — в бакеты по их собственным именам, как их клал парсер.
fn put(db: &Db, rows: &[Value], at: i64) {
    for r in rows {
        let mut b = db.open_read_or_empty(&key(r)).unwrap();
        let t = r.as_object().unwrap().clone().into();
        b.insert(r["url"].as_str().unwrap().into(), Some(t));
        db.save_bucket(&key(r), b, GoTime::from_unix(at, 0));
    }
}

fn urls(b: &Bucket) -> Vec<&str> {
    b.keys().map(String::as_str).collect()
}

/// Все записи базы: ключ и адрес.
fn all(db: &Db) -> Vec<(String, String)> {
    let mut out: Vec<_> = db
        .master_entries()
        .into_keys()
        .flat_map(|k| {
            let b = db.open_read(&k).unwrap();
            b.into_keys().map(move |url| (k.clone(), url))
        })
        .collect();
    out.sort();
    out
}

fn time(db: &Db, key: &str) -> String {
    gotime::format_rfc3339_nano(db.master_entries()[key].update_time)
}

#[test]
fn a_release_moves_to_its_clean_name_with_the_newest_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let old = "https://selezen.club/relizy-ot-selezen/7-n.html";
    let new = "https://use.selezen.club/relizy-ot-selezen/7-m.html";
    let neighbour = row(
        "korsars",
        "https://korsars.pro/viewtopic.php?t=7",
        "Nocturne 01x01",
        DAY1,
    );
    let newest = row("selezen", new, "Nocturne [01x09]", DAY3);
    put(
        &db,
        &[
            row("selezen", old, "Nocturne [01x08]", DAY1),
            row("selezen", old, "Nocturne [S01]", DAY2),
            newest.clone(),
            neighbour.clone(),
        ],
        INDEXED,
    );
    assert_eq!(tidy(&db), (3, 2));
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(urls(&b), [new]);
    let t = b[new].as_ref().unwrap();
    assert_eq!(
        (&t["originalname"], &t["_so"]),
        (&json!("Nocturne"), &json!("nocturne"))
    );
    for field in ["name", "_sn", "title", "magnet", "createTime", "updateTime"] {
        assert_eq!(t[field], newest[field], "{field}");
    }
    // Прежних бакетов нет ни в индексе, ни на диске; чужая запись на месте.
    assert_eq!(all(&db).len(), 2);
    assert!(!db.path_db("ноктюрн:nocturne01x09").exists());
    assert_eq!(db.open_read(&key(&neighbour)).unwrap().len(), 1);
    assert_eq!(
        db.master_entries()[&key(&neighbour)].update_time,
        GoTime::from_unix(INDEXED, 0)
    );
    // Время нового бакета — время записи, а не «сейчас».
    assert_eq!(time(&db, "ноктюрн:nocturne"), DAY3);

    // Всё это есть и на диске.
    let before = all(&db);
    drop(db);
    assert_eq!(all(&open(tmp.path())), before);
}

#[test]
fn the_best_copy_stays() {
    let bad_title = |mut r: Value| {
        r["title"] = json!("РќРѕРєС‚СЋСЂРЅ / Nocturne (2026)");
        r
    };
    let no_magnet = |mut r: Value| {
        r["magnet"] = json!(" ");
        r
    };
    let updated = |mut r: Value, at: &str| {
        r["updateTime"] = json!(at);
        r
    };
    let (tv, guru) = (
        "https://kinozal.tv/details.php?id=1",
        "https://kinozal.guru/details.php?id=1",
    );
    let kinozal = |url: &str, original: &str, created: &str| row("kinozal", url, original, created);
    // Копии одной раздачи под разными именами; первой — та, что остаётся.
    let cases: Vec<(&str, Vec<Value>)> = vec![
        (
            "новее",
            vec![kinozal(guru, "A", DAY2), kinozal(guru, "B", DAY1)],
        ),
        (
            "новее обновлена",
            vec![
                updated(kinozal(guru, "A", DAY1), DAY3),
                updated(kinozal(guru, "B", DAY1), DAY2),
            ],
        ),
        (
            "целая",
            vec![
                kinozal(guru, "A", DAY1),
                bad_title(kinozal(guru, "B", DAY2)),
            ],
        ),
        (
            "обе испорчены",
            vec![
                bad_title(kinozal(guru, "A", DAY2)),
                bad_title(kinozal(guru, "B", DAY1)),
            ],
        ),
        (
            "с magnet",
            vec![
                kinozal(guru, "A", DAY1),
                no_magnet(kinozal(guru, "B", DAY2)),
            ],
        ),
        (
            "целая без magnet",
            vec![
                no_magnet(kinozal(guru, "A", DAY1)),
                bad_title(kinozal(guru, "B", DAY2)),
            ],
        ),
        (
            "одинаковые",
            vec![kinozal(guru, "A", DAY1), kinozal(guru, "B", DAY1)],
        ),
        (
            "нынешний хост",
            vec![kinozal(guru, "A", DAY1), kinozal(tv, "B", DAY2)],
        ),
        (
            "с прежнего хоста, но с magnet",
            vec![kinozal(tv, "A", DAY1), no_magnet(kinozal(guru, "B", DAY2))],
        ),
        (
            "три копии",
            vec![
                kinozal(guru, "A", DAY3),
                kinozal(tv, "B", DAY1),
                kinozal(guru, "C", DAY2),
            ],
        ),
    ];
    for (what, copies) in cases {
        for order in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let db = open(tmp.path());
            // Самая новая раздача — с kinozal.guru, а из будущего — ошибка.
            let fresh = kinozal("https://kinozal.guru/details.php?id=2", "Fresh", DAY3);
            let future = kinozal(
                "https://kinozal.tv/details.php?id=3",
                "Future",
                "2090-01-01T00:00:00Z",
            );
            let mut rows = copies.clone();
            if order {
                // Имена, а с ними и порядок обхода, наоборот.
                let names: Vec<_> = rows
                    .iter()
                    .rev()
                    .map(|r| r["originalname"].clone())
                    .collect();
                for (r, n) in rows.iter_mut().zip(names) {
                    r["originalname"] = n;
                }
            }
            put(&db, &rows, INDEXED);
            put(&db, &[fresh.clone(), future.clone()], INDEXED);
            assert_eq!(tidy(&db), (0, copies.len() - 1), "{what}");
            if what == "одинаковые" {
                assert_eq!(all(&db).len(), 3);
                continue;
            }
            let mut want: Vec<_> = [&rows[0], &fresh, &future]
                .map(|r| (key(r), r["url"].as_str().unwrap().to_owned()))
                .into();
            want.sort();
            assert_eq!(all(&db), want, "{what}");
        }
    }
}

/// Адрес у knaben чужой: в одном бакете с записью самого трекера ему не место.
#[test]
fn the_trackers_own_record_wins_over_knaben() {
    let url = "https://rutracker.org/forum/viewtopic.php?t=1";
    for own_is_clean in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let db = open(tmp.path());
        let names = ["Nocturne", "Nocturne (Season 1)"];
        let (own, knaben) = if own_is_clean {
            (names[0], names[1])
        } else {
            (names[1], names[0])
        };
        put(
            &db,
            &[
                row("rutracker", url, own, DAY1),
                row("knaben", url, knaben, DAY2),
            ],
            INDEXED,
        );
        assert_eq!(tidy(&db), (1, 1));
        let b = db.open_read("ноктюрн:nocturne").unwrap();
        assert_eq!(b[url].as_ref().unwrap()["trackerName"], "rutracker");
        assert_eq!(all(&db).len(), 1);
    }
}

/// Разные раздачи и одинаковые номера разных трекеров — не копии.
#[test]
fn different_releases_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    put(
        &db,
        &[
            row("lostfilm", "https://lostfilm.tv/x#1080p", "A", DAY1),
            row("lostfilm", "https://lostfilm.tv/x#720p", "B", DAY1),
            row("toloka", "https://toloka.to/t1", "A", DAY1),
            row("mazepa", "https://mazepa.to/t1", "B", DAY1),
            row("rutor", "https://rutor.is/torrent/1/n", "A", DAY1),
            row("megapeer", "https://megapeer.vip/torrent/1/n", "B", DAY1),
        ],
        INDEXED,
    );
    let before = all(&db);
    assert_eq!(tidy(&db), (0, 0));
    assert_eq!(all(&db), before);
}

/// Время бакета назад не идёт: иначе клиенты `/sync` пропустили бы то, что в нём
/// уже лежало. «Сейчас» и время из будущего не годятся тоже.
#[test]
fn bucket_times() {
    let url = "https://korsars.pro/viewtopic.php?t=1";
    let moved = row("korsars", url, "Nocturne [S01]", DAY2);
    let without = |mut r: Value| {
        r.as_object_mut().unwrap().remove("updateTime");
        r
    };
    let run = |rows: &[(Value, i64)]| {
        let tmp = tempfile::tempdir().unwrap();
        let db = open(tmp.path());
        for (r, at) in rows {
            put(&db, std::slice::from_ref(r), *at);
        }
        assert_eq!(tidy(&db).0, 1);
        db.master_entries()["ноктюрн:nocturne"].update_time
    };
    let neighbour = row(
        "korsars",
        "https://korsars.pro/viewtopic.php?t=2",
        "Nocturne",
        DAY1,
    );
    assert_eq!(
        run(&[(neighbour, 1_797_000_000), (moved.clone(), INDEXED)]),
        GoTime::from_unix(1_797_000_000, 0)
    );
    // Своего времени у записи нет — берётся время прежнего бакета.
    assert_eq!(
        run(&[(without(moved.clone()), INDEXED)]),
        GoTime::from_unix(INDEXED, 0)
    );
    let mut future = moved;
    future["updateTime"] = json!("2090-01-01T00:00:00Z");
    assert!(run(&[(future, INDEXED)]) <= GoTime::now());
}

/// Неверное имя — не у последней записи бакета.
#[test]
fn one_wrong_record_of_two_is_found() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let (one, two) = ("https://toloka.to/t1", "https://toloka.to/t2");
    let mut b = Bucket::new();
    for r in [
        row("toloka", one, "Nocturne [S01]", DAY1),
        row("toloka", two, "Nocturne", DAY1),
    ] {
        let url = r["url"].as_str().unwrap().to_owned();
        b.insert(url, Some(r.as_object().unwrap().clone().into()));
    }
    db.save_bucket("ноктюрн:nocturne", b, GoTime::now());
    assert_eq!(tidy(&db), (1, 0));
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(urls(&b), [one, two]);
    assert_eq!(b[one].as_ref().unwrap()["originalname"], "Nocturne");
}

/// Имя меняется, а ключ нет: запись исправляется на месте.
#[test]
fn a_record_that_keeps_its_key_is_fixed_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let url = "https://toloka.to/t1";
    put(&db, &[row("toloka", url, "Nocturne (", DAY1)], INDEXED);
    assert_eq!(tidy(&db), (1, 0));
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(b[url].as_ref().unwrap()["originalname"], "Nocturne");
    assert_eq!(
        db.master_entries()["ноктюрн:nocturne"].update_time,
        GoTime::from_unix(INDEXED, 0)
    );
}

/// Перенос оборвался между двумя записями на диск: раздача лежит под обоими
/// именами. Следующий убирает лишнее; более новую запись парсера не трогает.
#[test]
fn an_interrupted_move_is_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let url = "https://toloka.to/t1";
    put(
        &db,
        &[
            row("toloka", url, "Nocturne [S01]", DAY1),
            row("toloka", url, "Nocturne", DAY2),
        ],
        INDEXED,
    );
    // И пустой бакет, который остался в индексе.
    db.save_bucket(
        "пусто:пусто",
        Bucket::from([("x".into(), None)]),
        GoTime::now(),
    );
    db.flush_dirty_buckets();
    std::fs::copy(empty_bucket(tmp.path()), db.path_db("пусто:пусто")).unwrap();
    db.evict_cache(100);
    assert_eq!(tidy(&db), (1, 1));
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(b[url].as_ref().unwrap()["createTime"], DAY2);
    assert_eq!(all(&db), [("ноктюрн:nocturne".into(), url.into())]);
    assert!(!db.path_db("пусто:пусто").exists());
}

/// Файл бакета без записей.
fn empty_bucket(dir: &Path) -> std::path::PathBuf {
    let other = open(&dir.join("other"));
    other.save_bucket("a:a", Bucket::from([("x".into(), None)]), GoTime::now());
    other.save_bucket("a:a", Bucket::new(), GoTime::now());
    other.path_db("a:a")
}

/// Новый бакет не читается — запись остаётся на прежнем месте. Испорченный бакет
/// проход не трогает.
#[test]
fn nothing_is_lost_when_a_bucket_is_broken() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let url = "https://toloka.to/t1";
    put(
        &db,
        &[
            row("toloka", url, "Nocturne [S01]", DAY1),
            row("toloka", "https://toloka.to/t2", "Broken", DAY1),
        ],
        INDEXED,
    );
    db.flush_dirty_buckets();
    db.evict_cache(100);
    std::fs::write(db.path_db("ноктюрн:broken"), b"broken").unwrap();
    std::fs::create_dir_all(db.path_db("ноктюрн:nocturne")).unwrap();
    assert_eq!(tidy(&db), (0, 0));
    assert_eq!(db.open_read("ноктюрн:nocturnes01").unwrap().len(), 1);
    assert_eq!(
        std::fs::read(db.path_db("ноктюрн:broken")).unwrap(),
        b"broken"
    );
    assert!(db.has_key("ноктюрн:broken"));
}

/// Имени не остаётся совсем — запись не трогается.
#[test]
fn a_record_without_any_name_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let mut nameless = row("toloka", "https://toloka.to/t1", "", DAY1);
    nameless["name"] = json!("ジョーカー (2026)");
    put(&db, &[nameless], INDEXED);
    let before = all(&db);
    assert_eq!(tidy(&db), (0, 0));
    assert_eq!(all(&db), before);
}

#[test]
fn a_stopped_pass_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    put(
        &db,
        &[row(
            "toloka",
            "https://toloka.to/t1",
            "Nocturne [S01]",
            DAY1,
        )],
        INDEXED,
    );
    let before = all(&db);
    assert_eq!(db.tidy(&AtomicBool::new(true)), None);
    assert_eq!(all(&db), before);
}
