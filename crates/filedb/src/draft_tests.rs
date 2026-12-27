use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::value::Torrent;

const KEY: &str = "имя:name";

fn row(title: &str, sid: i64) -> Option<Arc<Torrent>> {
    let v = json!({"title": title, "name": "Имя", "originalname": "Name", "sid": sid, "sizeName": "1 GB"});
    let Value::Object(t) = v else { unreachable!() };
    Some(t.into())
}

fn db(dir: &tempfile::TempDir) -> Db {
    Db::open(ulov_config::Config::defaults(), dir.path()).unwrap()
}

fn sids(db: &Db) -> Vec<(String, i64)> {
    let b = db.open_read(KEY).unwrap();
    b.iter()
        .map(|(u, t)| (u.clone(), t.as_ref().unwrap()["sid"].as_i64().unwrap()))
        .collect()
}

fn pairs(v: &[(&str, i64)]) -> Vec<(String, i64)> {
    v.iter().map(|(u, s)| ((*u).to_string(), *s)).collect()
}

/// Два парсера взяли один бакет, и второй сохранил позже: у Go правки первого
/// пропали бы все.
#[test]
fn a_late_save_keeps_the_changes_of_others() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(&dir);
    let start = ["a", "b", "c", "d", "e"].map(|u| (u.to_string(), row(u, 1)));
    db.save_bucket(KEY, Bucket::from(start), GoTime::now())
        .unwrap();

    let mut slow = db.open_draft(KEY).unwrap();
    let mut fast = db.open_draft(KEY).unwrap();
    fast.insert("a".into(), row("a", 10));
    fast.insert("new-fast".into(), row("x", 11));
    fast.insert("both".into(), row("x", 12));
    fast.remove("b");
    fast.insert("e".into(), row("e", 13));
    db.save_draft(KEY, fast, GoTime::now()).unwrap();

    slow.insert("c".into(), row("c", 20));
    slow.insert("new-slow".into(), row("y", 21));
    slow.insert("both".into(), row("y", 22));
    slow.remove("d");
    slow.remove("e");
    db.save_draft(KEY, slow, GoTime::now()).unwrap();
    assert_eq!(
        sids(&db),
        pairs(&[
            ("a", 10),
            ("both", 22),
            ("c", 20),
            ("new-fast", 11),
            ("new-slow", 21)
        ])
    );
}

/// Вычисляемые поля считаются у того, что поменял парсер; время ключа — его.
#[test]
fn details_of_the_changed_records() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(&dir);
    let start = [("a".to_string(), row("a 1080p", 1)), ("null".into(), None)];
    db.save_bucket(KEY, Bucket::from(start), GoTime::now())
        .unwrap();
    let before = db.open_read(KEY).unwrap();
    let mut draft = db.open_draft(KEY).unwrap();
    draft.insert("b".into(), row("b 720p", 2));
    let at = GoTime::from_unix(1_600_000_000, 0);
    db.save_draft(KEY, draft, at).unwrap();
    let mut got = db.open_read(KEY).unwrap();
    assert_eq!(got.remove("b").unwrap().unwrap()["quality"], 720);
    assert_eq!(got, before);
    assert_eq!(got["a"].as_ref().unwrap()["quality"], 1080);
    assert_eq!(db.key_time(KEY), at);
}

/// Парсер ничего не поменял — меняется только время ключа.
#[test]
fn an_unchanged_draft() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(&dir);
    let old = GoTime::from_unix(1_600_000_000, 0);
    let start = Bucket::from([("a".to_string(), row("a", 1))]);
    db.save_bucket(KEY, start, old).unwrap();
    let before = db.open_read(KEY).unwrap();
    let draft = db.open_draft(KEY).unwrap();
    db.save_draft(KEY, draft, GoTime::now()).unwrap();
    assert_eq!(db.open_read(KEY).unwrap(), before);
    assert!(db.key_time(KEY) > old);
    // У ключа, которого нет, он от этого не появляется.
    let draft = db.open_draft("нет:no").unwrap();
    db.save_draft("нет:no", draft, GoTime::now()).unwrap();
    assert_eq!(db.key_count(), 1);
}

/// Бакета больше нет — он не воскресает: записывается только новое.
#[test]
fn a_removed_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(&dir);
    let start = Bucket::from([("a".to_string(), row("a", 1))]);
    db.save_bucket(KEY, start, GoTime::now()).unwrap();
    let mut draft = db.open_draft(KEY).unwrap();
    draft.insert("b".into(), row("b", 2));
    db.save_bucket(KEY, Bucket::new(), GoTime::now()).unwrap();
    db.save_draft(KEY, draft, GoTime::now()).unwrap();
    assert_eq!(sids(&db), pairs(&[("b", 2)]));
}

/// Парсер записал раздачу под новым именем — прежняя копия сразу уходит из базы.
#[test]
fn a_renamed_release_has_one_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(&dir);
    let save = |key: &str, tracker: &str, urls: &[&str]| {
        let mut draft = db.open_draft(key).unwrap();
        for url in urls {
            let mut t = row(key, 1).unwrap();
            Arc::make_mut(&mut t).insert("trackerName".into(), tracker.into());
            draft.insert((*url).to_owned(), Some(t));
        }
        db.save_crawled(key, draft, GoTime::now()).unwrap();
    };
    let base = || -> Vec<String> {
        let keys = db.sorted_master_keys();
        keys.iter()
            .flat_map(|key| {
                let urls = db.open_read(key).unwrap().into_keys();
                urls.map(move |url| format!("{key} {url}"))
            })
            .collect()
    };
    save("a:a", "kinozal", &["http://d/?id=1", "http://d/?id=2"]);
    save("b:b", "kinozal", &["http://new/?id=1", "http://d/?id=3"]);
    let after = [
        "a:a http://d/?id=2",
        "b:b http://d/?id=3",
        "b:b http://new/?id=1",
    ];
    assert_eq!(base(), after);
    // Чаще всего меняется только имя, а адрес прежний.
    save("b:c", "kinozal", &["http://d/?id=3"]);
    let after = [
        "a:a http://d/?id=2",
        "b:b http://new/?id=1",
        "b:c http://d/?id=3",
    ];
    assert_eq!(base(), after);
    // Другой трекер и раздача, которую по адресу не узнать, — не копии.
    save("c:c", "toloka", &["http://d/?id=2"]);
    save("d:d", "", &["http://d/?id=2"]);
    assert_eq!(base().len(), 5);
    // Прежняя копия была под тем же именем, но на другом зеркале.
    save("b:b", "kinozal", &["http://newest/?id=1"]);
    assert!(base().contains(&"b:b http://newest/?id=1".into()));
    assert_eq!(base().len(), 5);
    // Обычное обновление чужую копию не трогает: такую мог принести `/sync`.
    let mut draft = db.open_draft("e:e").unwrap();
    draft.insert(
        "http://d/?id=2".into(),
        db.open_read("a:a").unwrap()["http://d/?id=2"].clone(),
    );
    db.save_draft("e:e", draft, GoTime::now()).unwrap();
    save("a:a", "kinozal", &["http://d/?id=2"]);
    assert_eq!(base().len(), 6);
    // Парсер встретил одну раздачу дважды за страницу: остаётся одна.
    save("f:f", "kinozal", &["http://x/?id=9", "http://y/?id=9"]);
    assert_eq!(base().iter().filter(|r| r.ends_with("id=9")).count(), 1);
}
