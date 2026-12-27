//! Осознанные отличия `/dev/*` от Go, которых эталон `dev.rs` не покрывает: в
//! Go эти случаи теряют записи или вешают процесс, и сравнивать там не с чем.
//! Поведение Go для каждого проверено на jacred-go (см. `crates/server/src/dev.rs`).
//! В конце — случаи, которые эталону недоступны (другой конфиг);
//! там поведение — как в Go по исходнику `server/admin.go`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, Method};
use serde_json::{Value, json};
use ulov_filedb::tracks::TracksDb;
use ulov_filedb::{Bucket, Db, GoTime, Torrent, name_to_hash};
use ulov_server::{Request, Server, VersionInfo};

fn server(dir: &Path, yaml: &str) -> Arc<Server> {
    let data = dir.join("Data");
    std::fs::create_dir_all(&data).unwrap();
    let (cfg, warnings) = ulov_config::parse(yaml);
    assert!(warnings.is_empty(), "{warnings:?}");
    let db = Arc::new(Db::open(cfg.clone(), &data).unwrap());
    let tracks = Arc::new(TracksDb::new(&data));
    let version = VersionInfo {
        version: "dev".into(),
        git_sha: "unknown".into(),
        git_branch: "unknown".into(),
        build_date: String::new(),
    };
    let s = Server::new(cfg, db, tracks, version);
    s.set_work_dir(dir);
    s
}

async fn get(s: &Arc<Server>, url: &str) -> (u16, Value) {
    let req = Request::from_target(
        Method::GET,
        url,
        HeaderMap::new(),
        Some("127.0.0.1".parse().unwrap()),
    )
    .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(20), s.handle(req))
        .await
        .expect("обработчик завис");
    (r.status, serde_json::from_slice(&r.body).unwrap())
}

fn rec(tracker: &str, url: &str, name: &str, orig: &str, updated: &str) -> Torrent {
    let Value::Object(t) = json!({
        "trackerName": tracker, "url": url, "title": format!("{name} / {orig}"),
        "name": name, "originalname": orig, "types": ["movie"],
        "createTime": updated, "updateTime": updated, "sid": 1, "pir": 0,
    }) else {
        unreachable!()
    };
    t
}

fn put(db: &Db, name: &str, orig: &str, rows: Vec<(String, Option<Torrent>)>) -> String {
    let key = name_to_hash(name, orig);
    let rows = rows.into_iter().map(|(url, t)| (url, t.map(Arc::new)));
    db.save_bucket(&key, rows.collect::<Bucket>(), GoTime::now())
        .unwrap();
    key
}

const T1: &str = "2024-03-01T00:00:00Z";
const T2: &str = "2024-06-01T00:00:00Z";

/// Go переименовывает записи прямо в обходе карты, и в бакете больше чем из 8
/// записей переименованная встречается снова и удаляется как дубль самой себя
/// (замер: из 20 записей kinozal теряется до 11, из 20 animelayer — до 10).
#[tokio::test(flavor = "multi_thread")]
async fn renames_in_a_big_bucket_lose_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let n = 20;
    let rows = |tracker: &str, url: &dyn Fn(usize) -> String| {
        (0..n)
            .map(|i| (url(i), Some(rec(tracker, &url(i), "Много", "Many", T1))))
            .collect::<Vec<_>>()
    };
    let kz = put(
        &s.db,
        "Много",
        "Many",
        rows("kinozal", &|i| {
            format!("http://kinozal.tv/details.php?id={i}")
        }),
    );
    let al = put(
        &s.db,
        "Много2",
        "Many2",
        rows("animelayer", &|i| {
            format!("http://animelayer.ru/torrent/{i:04x}a/")
        }),
    );
    let sz = put(
        &s.db,
        "Много3",
        "Many3",
        rows("selezen", &|i| {
            format!("http://selezen.top/relizy-ot-selezen/{i}-x.html")
        }),
    );

    for (path, key, host) in [
        ("/dev/fixkinozalurls", &kz, "https://kinozal.tv/"),
        (
            "/dev/fixanimelayerduplicates",
            &al,
            "https://animelayer.ru/",
        ),
        ("/dev/fixselezenurls", &sz, "https://use.selezen.club/"),
    ] {
        let (code, body) = get(&s, path).await;
        assert_eq!(code, 200);
        assert_eq!(body["urlsFixed"], n, "{path}: {body}");
        assert_eq!(body["duplicatesRemoved"], 0, "{path}: {body}");
        let b = s.db.open_read(key).unwrap();
        assert_eq!(b.len(), n, "{path}");
        for (url, t) in &b {
            assert!(url.starts_with(host), "{url}");
            assert_eq!(t.as_ref().unwrap()["url"], url.as_str());
        }
    }
}

/// Пара `http://` и `https://` одной раздачи animelayer: Go кладёт первую
/// поверх второй и удаляет обе как дубли (100 прогонов из 100), отвечая
/// `{"duplicatesRemoved":1,"urlsFixed":1}`. Здесь остаётся та, что новее.
#[tokio::test(flavor = "multi_thread")]
async fn an_animelayer_http_https_pair_keeps_the_newer() {
    for (old, new) in [("http", "https"), ("https", "http")] {
        let tmp = tempfile::tempdir().unwrap();
        let s = server(tmp.path(), "");
        let u = |scheme: &str| format!("{scheme}://animelayer.ru/torrent/abc123/");
        let mut newer = rec("animelayer", &u(new), "Аниме", "Anime", T2);
        newer.insert("sid".into(), json!(9));
        let key = put(
            &s.db,
            "Аниме",
            "Anime",
            vec![
                (
                    u(old),
                    Some(rec("animelayer", &u(old), "Аниме", "Anime", T1)),
                ),
                (u(new), Some(newer)),
            ],
        );
        let (_, body) = get(&s, "/dev/fixanimelayerduplicates").await;
        assert_eq!(
            body,
            json!({"ok": true, "urlsFixed": 1, "duplicatesRemoved": 1})
        );
        let b = s.db.open_read(&key).unwrap();
        let only: Vec<_> = b.iter().collect();
        assert_eq!(only.len(), 1, "{b:?}");
        assert_eq!(only[0].0, &u("https"));
        let t = only[0].1.as_ref().unwrap();
        assert_eq!(t["sid"], 9, "осталась старая: {t:?}");
        assert_eq!(t["url"], u("https"));
    }
}

/// Go переносит запись в другой бакет, держа замок прежнего ключа: если ключи
/// в одной группе замков, процесс зависает, а `removebucket` с переносом в тот
/// же ключ зависает всегда. Здесь перенос — после того, как замок отпущен.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_into_the_same_lock_group_does_not_hang() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let key = put(
        &s.db,
        "Тот же",
        "Same",
        vec![(
            "https://rutor.test/1".into(),
            Some(rec("rutor", "https://rutor.test/1", "Тот же", "Same", T1)),
        )],
    );
    let (code, body) = get(
        &s,
        "/dev/removebucket?key=%D1%82%D0%BE%D1%82%D0%B6%D0%B5:same&migrateName=%D0%A2%D0%BE%D1%82%20%D0%B6%D0%B5&migrateOriginalname=Same",
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["newKey"], key.as_str());
    assert_eq!(body["migrated"], 1);
    let b = s.db.open_read(&key).unwrap();
    assert_eq!(b.len(), 1, "запись вернулась в тот же бакет: {b:?}");
}

/// Запись без поля `url`: Go убирает её из бакета, а `MigrateTorrentToNewKey`
/// с пустым адресом ничего не пишет — запись пропадает. Здесь она переносится
/// под адресом, под которым лежала.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_without_url_survives_a_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let mut t = rec("rutor", "", "Другое", "Other", T1);
    t.remove("url");
    let src = put(
        &s.db,
        "Своё",
        "Own",
        vec![("https://rutor.test/nourl".into(), Some(t))],
    );
    let (_, body) = get(&s, "/dev/fixemptysearchfields").await;
    assert_eq!(body["migrated"], 1, "{body}");
    assert!(s.db.open_read(&src).unwrap().is_empty());
    let dst = s.db.open_read(&name_to_hash("Другое", "Other")).unwrap();
    assert!(dst.contains_key("https://rutor.test/nourl"), "{dst:?}");
}

/// Go строит название из названия вместе с хвостом « | трекер» и дописывает
/// хвост ещё раз: каждое выполнение удлиняет названия всех раздач knaben. Здесь
/// хвост один, и второе выполнение ничего не меняет.
#[tokio::test(flavor = "multi_thread")]
async fn fix_knaben_names_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let mut t = rec(
        "knaben",
        "https://knaben.test/1",
        "Old Film 2019 1080P",
        "Old Film 2019 1080P",
        T1,
    );
    t.insert("title".into(), json!("Old Film 2019 1080P | rutracker"));
    put(
        &s.db,
        "Old Film 2019 1080P",
        "Old Film 2019 1080P",
        vec![("https://knaben.test/1".into(), Some(t))],
    );
    let (_, first) = get(&s, "/dev/fixknabennames").await;
    assert_eq!(
        first,
        json!({"ok": true, "processed": 1, "updated": 1, "migrated": 1})
    );
    let (_, second) = get(&s, "/dev/fixknabennames").await;
    assert_eq!(
        second,
        json!({"ok": true, "processed": 1, "updated": 0, "migrated": 0})
    );
    let b =
        s.db.open_read(&name_to_hash("Old Film", "Old Film"))
            .unwrap();
    let t = b["https://knaben.test/1"].as_ref().unwrap();
    assert_eq!(t["title"], "Old Film 2019 1080p | rutracker");
    assert_eq!(t["relased"], 2019);
}

/// Имена чистятся, как у парсера, даже если название раздачи верное.
#[tokio::test(flavor = "multi_thread")]
async fn knaben_names_are_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let url = "https://knaben.test/1";
    let mut t = rec("knaben", url, "Чаки / Chucky", "Чаки / Chucky", T1);
    t.insert(
        "title".into(),
        json!("Чаки / Chucky (2025) 1080p | rutracker"),
    );
    t.insert("relased".into(), json!(2025));
    put(
        &s.db,
        "Чаки / Chucky",
        "Чаки / Chucky",
        vec![(url.into(), Some(t))],
    );
    for updated in [1, 0] {
        let (_, r) = get(&s, "/dev/fixknabennames").await;
        assert_eq!(
            r,
            json!({"ok": true, "processed": 1, "updated": updated, "migrated": updated})
        );
        let b = s.db.open_read(&name_to_hash("Чаки", "Chucky")).unwrap();
        let t = b[url].as_ref().unwrap();
        assert_eq!(
            (&t["name"], &t["originalname"]),
            (&json!("Чаки"), &json!("Chucky"))
        );
        assert_eq!((&t["_sn"], &t["_so"]), (&json!("чаки"), &json!("chucky")));
    }
}

/// Go показывает первые 30 знаков куки; здесь — только имена.
#[tokio::test(flavor = "multi_thread")]
async fn testfetch_shows_cookie_names_only() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(
        tmp.path(),
        "Rutor:\n  host: \"http://127.0.0.1:1\"\n  cookie: \"sid=secret1; cf_clearance=secret2\"\n",
    );
    let (code, body) = get(&s, "/dev/testfetch?tracker=rutor&nocookie=true").await;
    assert_eq!(code, 200);
    assert_eq!(body["cookiePreview"], "sid=…; cf_clearance=…");
    assert!(!body.to_string().contains("secret"), "{body}");
}

/// Как в Go: запись `null` убирается при любом переписывании, и бакет, в
/// котором больше ничего не поменялось, всё равно сохраняется.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_with_only_a_null_is_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let key = put(
        &s.db,
        "Нуль",
        "Null",
        vec![
            ("https://rutor.test/null".into(), None),
            (
                "https://rutor.test/ok".into(),
                Some(rec("rutor", "https://rutor.test/ok", "Нуль", "Null", T1)),
            ),
        ],
    );
    let (_, body) = get(&s, "/dev/updatesize").await;
    assert_eq!(body, json!({"ok": true, "updated": 0}));
    let b = s.db.open_read(&key).unwrap();
    assert_eq!(b.len(), 1, "{b:?}");
}

/// Как в Go: без `Selezen.host` (или с адресом без хоста) адреса переносятся на
/// `selezen.top`.
#[tokio::test(flavor = "multi_thread")]
async fn selezen_urls_default_to_selezen_top() {
    for yaml in [
        "Selezen:\n  host: \"\"\n",
        "Selezen:\n  host: \"/nohost\"\n",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let s = server(tmp.path(), yaml);
        let u = "http://use.selezen.club/relizy-ot-selezen/1-a.html";
        let key = put(
            &s.db,
            "Селезень",
            "Selezen",
            vec![(u.into(), Some(rec("selezen", u, "Селезень", "Selezen", T1)))],
        );
        let (_, body) = get(&s, "/dev/fixselezenurls").await;
        assert_eq!(body["urlsFixed"], 1, "{yaml}: {body}");
        let b = s.db.open_read(&key).unwrap();
        assert!(
            b.contains_key("https://selezen.top/relizy-ot-selezen/1-a.html"),
            "{yaml}: {b:?}"
        );
    }
}

/// `updatedetails` считает озвучки и языки заново и у обработанной записи (Go
/// обновляет ей только размер): так старые записи получают озвучки по словарю.
/// Дорожки — из `Data/tracks`.
#[tokio::test(flavor = "multi_thread")]
async fn update_details_recomputes_voices() {
    const HASH: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f901234567";
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Data/tracks").join(&HASH[..2]);
    std::fs::create_dir_all(dir.join(&HASH[2..3])).unwrap();
    let body = json!({"streams": [{"codec_type": "audio", "tags": {"title": "MVO Kerob"}}]});
    std::fs::write(dir.join(&HASH[2..3]).join(&HASH[3..]), body.to_string()).unwrap();
    let s = server(tmp.path(), "");
    s.tracks.load().unwrap();
    let url = "https://rutor.test/1";
    let mut t = rec("rutor", url, "Монстры", "Monsters", T1);
    for (k, v) in [
        ("title", json!("Монстры / Monsters (2020) 1080p | FoxLife")),
        ("magnet", json!(format!("magnet:?xt=urn:btih:{HASH}"))),
        ("sizeName", json!("1 GB")),
        ("_sn", json!("монстры")),
        ("quality", json!(720)),
        ("voices", json!(["НСТ"])),
        ("languages", json!(["ukr"])),
    ] {
        t.insert(k.into(), v);
    }
    let key = put(&s.db, "Монстры", "Monsters", vec![(url.into(), Some(t))]);
    assert_eq!(
        s.db.open_read(&key).unwrap()[url].as_ref().unwrap()["voices"],
        json!(["НСТ"])
    );
    let (_, body) = get(&s, "/dev/updatedetails").await;
    assert_eq!(body, json!({"ok": true, "updated": 1}));
    let b = s.db.open_read(&key).unwrap();
    let t = b[url].as_ref().unwrap();
    assert_eq!(t["voices"], json!(["Fox Life", "Kerob"]));
    assert_eq!(t["languages"], json!(["rus"]));
    assert_eq!(
        (&t["quality"], &t["size"]),
        (&json!(720), &json!(1_073_741_824))
    );
    // Второй раз менять нечего: время записи прежнее.
    let (_, body) = get(&s, "/dev/updatedetails").await;
    assert_eq!(body, json!({"ok": true, "updated": 0}));
    assert_eq!(s.db.open_read(&key).unwrap(), b);
}

/// Go чистит `null` и затем перечитывает индекс с диска, теряя всё сохранённое
/// после последней записи `masterDb.bz`.
#[tokio::test(flavor = "multi_thread")]
async fn remove_null_values_keeps_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let row = |u: &str| (u.to_owned(), Some(rec("rutor", u, "Нули", "Nulls", T1)));
    let key = put(
        &s.db,
        "Нули",
        "Nulls",
        vec![
            ("https://rutor.test/a".into(), None),
            row("https://rutor.test/b"),
        ],
    );
    let index = s.db.master_entries();
    let (_, body) = get(&s, "/dev/removenullvalues").await;
    assert_eq!(body, json!({"ok": true, "removed": 1, "affectedFiles": 1}));
    assert_eq!(s.db.open_read(&key).unwrap().len(), 1);
    assert_eq!(s.db.master_entries(), index);
}

/// Бакет возвращается таким, каким был в копии дня.
#[tokio::test(flavor = "multi_thread")]
async fn restore_takes_the_bucket_from_the_daily_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let row = |u: &str| (u.to_owned(), Some(rec("rutor", u, "Кэш", "Cache", T1)));
    let key = put(&s.db, "Кэш", "Cache", vec![row("https://rutor.test/1")]);
    s.db.daily_copy().unwrap();
    put(
        &s.db,
        "Кэш",
        "Cache",
        vec![row("https://rutor.test/1"), row("https://rutor.test/2")],
    );
    let key_q = ulov_filedb::gourl::query_escape(key.as_bytes());
    let (code, body) = get(&s, &format!("/dev/restorebucket?key={key_q}")).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["records"], 1);
    assert_eq!(s.db.open_read(&key).unwrap().len(), 1);
}

/// Бакет, куда переезжает раздача, не читается: ошибка, и раздача остаётся на
/// прежнем месте.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_move_loses_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = server(tmp.path(), "");
    let (u, broken) = ("https://rutor.test/1", "https://rutor.test/broken");
    let moved = rec("rutor", u, "Другое", "Other", T1);
    let from = put(&s.db, "Своё", "Own", vec![(u.into(), Some(moved))]);
    let there = rec("rutor", broken, "Другое", "Other", T1);
    put(&s.db, "Другое", "Other", vec![(broken.into(), Some(there))]);
    let base = rusqlite::Connection::open(tmp.path().join("Data").join(ulov_filedb::DB_FILE));
    base.unwrap()
        .execute("UPDATE releases SET body='broken' WHERE url=?1", [broken])
        .unwrap();
    let key = ulov_filedb::gourl::query_escape(from.as_bytes());
    let to = "migrateName=%D0%94%D1%80%D1%83%D0%B3%D0%BE%D0%B5&migrateOriginalname=Other";
    for path in [
        "/dev/fixemptysearchfields".to_owned(),
        format!("/dev/removebucket?key={key}&{to}"),
    ] {
        let (code, body) = get(&s, &path).await;
        assert_eq!(code, 500, "{path}: {body}");
        assert!(body["error"].is_string(), "{path}: {body}");
        assert!(s.db.open_read(&from).unwrap().contains_key(u), "{path}");
    }
}
