//! Перенос записей, в оригинальное имя которых попадали серии.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use ulov_config::Config;
use ulov_filedb::{Bucket, Db, GoTime, RenameRule, Renamed, gotime, name_to_hash};

static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]x[0-9]").unwrap());

fn original(s: &str) -> String {
    s.split('[').next().unwrap().trim().to_string()
}

/// `https://host/<номер>-имя.html`; без номера — раздачу узнают по адресу.
fn id(url: &str) -> String {
    let last = url.rsplit('/').next().unwrap();
    last.split_once('-')
        .map_or(String::new(), |(id, _)| id.into())
}

fn rule() -> RenameRule<'static> {
    RenameRule {
        tracker: "selezen",
        key: &KEY,
        original,
        id,
    }
}

fn open(dir: &Path) -> Db {
    std::fs::create_dir_all(dir.join("fdb")).unwrap();
    let db = Db::new(Config::default(), dir);
    db.rebuild_indexes().unwrap();
    db
}

fn row(url: &str, original: &str, created: &str, updated: &str) -> Value {
    json!({
        "url": url, "trackerName": "selezen", "name": "Ноктюрн", "originalname": original,
        "title": format!("Ноктюрн / {original} (2026) WEB-DLRip"), "types": ["serial"],
        "magnet": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        "createTime": created, "updateTime": updated, "_sn": "ноктюрн", "_so": "старое",
    })
}

/// Записи — в бакеты по их собственным именам, как их клал парсер.
fn put(db: &Db, rows: &[Value], at: i64) {
    for r in rows {
        let key = name_to_hash(
            r["name"].as_str().unwrap(),
            r["originalname"].as_str().unwrap(),
        );
        let mut b = db.open_read_or_empty(&key).unwrap();
        let t = r.as_object().unwrap().clone().into();
        b.insert(r["url"].as_str().unwrap().into(), Some(t));
        db.save_bucket(&key, b, GoTime::from_unix(at, 0));
    }
}

fn titles(b: &Bucket) -> Vec<(&str, &str)> {
    b.iter()
        .map(|(url, t)| (url.as_str(), t.as_ref().unwrap()["title"].as_str().unwrap()))
        .collect()
}

const OLD: &str = "https://selezen.club/7-n.html";
const NEW: &str = "https://use.selezen.club/7-n.html";

#[test]
fn only_the_newest_copy_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    // Самая полная раздача — не последняя по `updateTime`: его двигают и служебные обходы.
    let nine = row(
        NEW,
        "Nocturne [01x09]",
        "2026-12-24T00:00:00Z",
        "2026-12-25T01:00:00Z",
    );
    put(
        &db,
        &[
            row(
                OLD,
                "Nocturne [01x01]",
                "2026-10-31T00:00:00Z",
                "2026-12-25T02:00:00Z",
            ),
            row(
                OLD,
                "Nocturne [01x06]",
                "2026-11-30T00:00:00Z",
                "2026-12-25T00:00:00Z",
            ),
            nine.clone(),
            // Другая раздача того же сериала и раздача, у которой номера нет.
            row(
                "https://selezen.club/8-n.html",
                "Nocturne [01x01]",
                "2026-10-01T00:00:00Z",
                "2026-10-01T00:00:00Z",
            ),
            row(
                "https://selezen.club/n.html",
                "Nocturne [01x01]",
                "2026-10-01T00:00:00Z",
                "2026-10-01T00:00:00Z",
            ),
        ],
        1_700_000_000,
    );
    // Чужая запись в прежнем бакете и такой же номер у чужой в новом.
    let mut foreign = row(
        "https://korsars.test/7-n.html",
        "Nocturne [01x01]",
        "2020-01-01T00:00:00Z",
        "2020-01-01T00:00:00Z",
    );
    foreign["trackerName"] = json!("korsars");
    let mut neighbour = foreign.clone();
    neighbour["originalname"] = json!("Nocturne");
    put(&db, &[foreign, neighbour], 1_700_000_000);

    assert_eq!(
        db.rename_originals(&rule()),
        Renamed {
            records: 5,
            outdated: 2
        }
    );
    // Прежние бакеты опустели на диске сразу, поэтому новый уже там.
    assert!(db.path_db("ноктюрн:nocturne").exists());
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(
        titles(&b),
        [
            (
                "https://korsars.test/7-n.html",
                "Ноктюрн / Nocturne [01x01] (2026) WEB-DLRip"
            ),
            (
                "https://selezen.club/8-n.html",
                "Ноктюрн / Nocturne [01x01] (2026) WEB-DLRip"
            ),
            (
                "https://selezen.club/n.html",
                "Ноктюрн / Nocturne [01x01] (2026) WEB-DLRip"
            ),
            (NEW, "Ноктюрн / Nocturne [01x09] (2026) WEB-DLRip"),
        ]
    );
    let t = b[NEW].as_ref().unwrap();
    assert_eq!(
        (&t["originalname"], &t["_so"]),
        (&json!("Nocturne"), &json!("nocturne"))
    );
    for field in ["name", "_sn", "magnet", "createTime", "updateTime"] {
        assert_eq!(t[field], nine[field], "{field}");
    }

    // Опустевшие бакеты ушли из индекса, в общем осталась чужая запись.
    let entries = db.master_entries();
    let mut keys: Vec<_> = entries.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["ноктюрн:nocturne", "ноктюрн:nocturne01x01"]);
    let left = db.open_read("ноктюрн:nocturne01x01").unwrap();
    assert_eq!(
        left.keys().collect::<Vec<_>>(),
        ["https://korsars.test/7-n.html"]
    );
    // Время прежнего бакета то же, нового — время новейшей записи.
    assert_eq!(
        entries["ноктюрн:nocturne01x01"].update_time,
        GoTime::from_unix(1_700_000_000, 0)
    );
    assert_eq!(
        gotime::format_rfc3339_nano(entries["ноктюрн:nocturne"].update_time),
        "2026-12-25T02:00:00Z"
    );

    // Второй раз переносить нечего; всё это есть и на диске.
    assert_eq!(db.rename_originals(&rule()), Renamed::default());
    db.save_changes_to_file_now().unwrap();
    drop(db);
    let db = open(tmp.path());
    assert_eq!(db.open_read("ноктюрн:nocturne").unwrap(), b);
}

/// Время нового бакета назад не идёт: иначе клиенты `/sync` пропустили бы то, что
/// в нём уже лежало.
#[test]
fn a_bucket_never_gets_older() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let (created, updated) = ("2026-10-01T00:00:00Z", "2026-10-01T00:00:00Z");
    put(
        &db,
        &[row(
            "https://selezen.club/9-n.html",
            "Nocturne",
            created,
            updated,
        )],
        1_900_000_000,
    );
    put(
        &db,
        &[row(OLD, "Nocturne [01x01]", created, updated)],
        1_700_000_000,
    );
    assert_eq!(db.rename_originals(&rule()).records, 1);
    assert_eq!(
        db.master_entries()["ноктюрн:nocturne"].update_time,
        GoTime::from_unix(1_900_000_000, 0)
    );
}

/// Перенос оборвался между двумя записями на диск: раздача лежит под обоими
/// именами. Следующий убирает лишнее; более новую запись парсера не трогает.
#[test]
fn an_interrupted_move_is_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let old = row(
        OLD,
        "Nocturne [01x01]",
        "2026-10-31T00:00:00Z",
        "2026-10-31T00:00:00Z",
    );
    let mut saved = row(
        NEW,
        "Nocturne",
        "2026-12-24T00:00:00Z",
        "2026-12-24T00:00:00Z",
    );
    saved["title"] = json!("Ноктюрн / Nocturne [01x09]");
    put(&db, &[old, saved], 1_700_000_000);
    assert_eq!(
        db.rename_originals(&rule()),
        Renamed {
            records: 1,
            outdated: 1
        }
    );
    assert_eq!(
        titles(&db.open_read("ноктюрн:nocturne").unwrap()),
        [(NEW, "Ноктюрн / Nocturne [01x09]")]
    );
    assert!(!db.has_key("ноктюрн:nocturne01x01"));
}

/// Новый бакет не читается — запись остаётся на прежнем месте.
#[test]
fn nothing_is_lost_when_the_target_is_broken() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    put(
        &db,
        &[row(
            OLD,
            "Nocturne [01x01]",
            "2026-10-31T00:00:00Z",
            "2026-10-31T00:00:00Z",
        )],
        1_700_000_000,
    );
    std::fs::create_dir_all(db.path_db("ноктюрн:nocturne")).unwrap();
    assert_eq!(db.rename_originals(&rule()), Renamed::default());
    assert_eq!(db.open_read("ноктюрн:nocturne01x01").unwrap().len(), 1);
}

/// Без номера раздачу узнают только по адресу: одинаковый — копия, разные — две
/// раздачи. При равной дате новее та, что позже обновлялась.
#[test]
fn copies_without_a_number_and_equal_dates() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let (day1, day2) = ("2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z");
    let (n, m) = ("https://selezen.club/n.html", "https://selezen.club/m.html");
    put(
        &db,
        &[
            // Бакет «01x01» обходится раньше, и более старая копия приходит второй.
            row(n, "Nocturne [01x01]", day2, day2),
            row(n, "Nocturne [01x02]", day1, day1),
            row(m, "Nocturne [01x01]", day1, day1),
            row(OLD, "Nocturne [01x01]", day1, day1),
            row(NEW, "Nocturne [01x01]", day1, day2),
        ],
        1_700_000_000,
    );
    assert_eq!(
        db.rename_originals(&rule()),
        Renamed {
            records: 5,
            outdated: 2
        }
    );
    let b = db.open_read("ноктюрн:nocturne").unwrap();
    assert_eq!(b.keys().collect::<Vec<_>>(), [m, n, NEW]);
    assert_eq!(b[n].as_ref().unwrap()["createTime"], day2);
}

/// Имени не осталось совсем — запись не трогается.
#[test]
fn a_record_without_any_name_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let time = "2026-10-31T00:00:00Z";
    let mut nameless = row(OLD, "[01x01]", time, time);
    nameless["name"] = json!("");
    put(&db, &[nameless], 1_700_000_000);
    assert_eq!(db.rename_originals(&rule()), Renamed::default());
    assert_eq!(db.open_read("01x01:01x01").unwrap().len(), 1);
}

/// Имя меняется, а ключ нет — переносить некуда.
#[test]
fn a_record_that_keeps_its_key_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let time = "2026-10-31T00:00:00Z";
    put(
        &db,
        &[row(OLD, "Nocturne 01x01 []", time, time)],
        1_700_000_000,
    );
    assert_eq!(db.rename_originals(&rule()), Renamed::default());
    assert_eq!(db.open_read("ноктюрн:nocturne01x01").unwrap().len(), 1);
}

/// Без оригинала раздачу ищут по имени.
#[test]
fn an_empty_original_falls_back_to_the_name() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    put(
        &db,
        &[row(
            OLD,
            "[01x01]",
            "2026-10-31T00:00:00Z",
            "2026-10-31T00:00:00Z",
        )],
        1_700_000_000,
    );
    assert_eq!(db.rename_originals(&rule()).records, 1);
    let b = db.open_read("ноктюрн:ноктюрн").unwrap();
    assert_eq!(b[OLD].as_ref().unwrap()["_so"], "ноктюрн");
}
