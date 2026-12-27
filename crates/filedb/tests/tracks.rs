//! Дорожки раздач в базе, перенос файлов `Data/tracks` и число попыток анализа
//! (`Db::set_ffprobe_attempt`). Сверка с Go — в `ulov-tracks` (`tests/manager.rs`).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;
use ulov_filedb::tracks::{FfStream, FfTags, hash_text, info_hash};
use ulov_filedb::{Bucket, DB_FILE, Db, as_int, name_to_hash};

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

fn streams(codec: &str) -> Vec<FfStream> {
    vec![FfStream {
        codec_name: codec.into(),
        ..Default::default()
    }]
}

/// Похожа на настоящую: по таким строится словарь.
fn movie(n: usize) -> (String, Vec<FfStream>) {
    let audio = |index, language: &str, title: String| FfStream {
        index,
        codec_name: "ac3".into(),
        codec_long_name: "ATSC A/52A (AC-3)".into(),
        codec_type: "audio".into(),
        channels: Some(6),
        tags: Some(FfTags {
            language: language.into(),
            title,
            ..Default::default()
        }),
        ..Default::default()
    };
    let hash = format!(
        "{:040x}",
        (n as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c)
    );
    let titles = [format!("Дубляж {n}"), format!("Original {}", n * 7)];
    let [dub, original] = titles;
    (hash, vec![audio(1, "rus", dub), audio(2, "eng", original)])
}

fn file(dir: &Path, hash: &str, body: impl AsRef<[u8]>) {
    let dir = dir.join("tracks").join(&hash[..2]).join(&hash[2..3]);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(&hash[3..]), body).unwrap();
}

fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join(DB_FILE)).unwrap()
}

/// Номера словарей, которыми сжаты записи таблицы, и её размер.
fn packed(dir: &Path, table: &str) -> (Vec<u8>, usize) {
    let sql = format!("SELECT body FROM {table}");
    let bodies: Vec<Vec<u8>> = raw(dir)
        .prepare(&sql)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut dicts: Vec<u8> = bodies.iter().map(|b| b[0]).collect();
    dicts.sort_unstable();
    dicts.dedup();
    (dicts, bodies.iter().map(Vec::len).sum())
}

#[test]
fn tracks_are_kept_in_the_database() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    assert!(!tmp.path().join("tracks").exists());
    let error = |hash: &str, s: &[FfStream]| db.save_tracks(hash, s).unwrap_err().to_string();
    assert_eq!(error(HASH, &[]), "empty ffprobe streams");
    assert_eq!(
        error(&HASH[1..], &streams("a")),
        "invalid infohash length: 39"
    );
    assert_eq!(db.track_count(), 0);

    db.save_tracks(HASH, &streams("ac3")).unwrap();
    let other = format!("f{}", &HASH[1..]);
    // Хеш — в любом регистре, прежние дорожки заменяются.
    db.save_tracks(&format!(" {}\n", other.to_uppercase()), &streams("dts"))
        .unwrap();
    db.save_tracks(&other, &streams("aac")).unwrap();
    let check = |db: &Db| {
        assert_eq!(db.track_count(), 2);
        assert_eq!(db.tracks(HASH), Some(streams("ac3")));
        assert_eq!(db.tracks(&other.to_uppercase()), Some(streams("aac")));
        assert!(db.has_tracks(HASH) && db.has_tracks(&other));
        for bad in [&other[1..], "", &format!("e{}", &HASH[1..])] {
            assert!(!db.has_tracks(bad) && db.tracks(bad).is_none(), "{bad}");
        }
        let magnet = format!("magnet:?xt=urn:btih:{HASH}");
        let by = |types: Option<&[&str]>| {
            let types = types.map(|t| t.iter().map(|t| t.to_string()).collect::<Vec<_>>());
            db.tracks_by_magnet(&magnet, types.as_deref()).is_some()
        };
        assert_eq!(
            [
                by(None),
                by(Some(&["movie"])),
                by(Some(&["sport"])),
                by(Some(&[]))
            ],
            [true, true, false, false]
        );
    };
    check(&db);
    drop(db);
    check(&open(tmp.path()));
}

/// Записанные дорожки переживают отключение питания так же, как раздачи.
#[test]
fn saved_tracks_reach_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    db.checkpoint().unwrap();
    let size = || fs::metadata(tmp.path().join(DB_FILE)).unwrap().len();
    let before = size();
    for n in 0..500 {
        let (hash, streams) = movie(n);
        db.save_tracks(&hash, &streams).unwrap();
    }
    db.checkpoint().unwrap();
    assert!(size() > before, "{before}");
}

/// Испорченная запись — как будто её нет: анализ запишет дорожки заново.
#[test]
fn a_damaged_record_is_not_tracks() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    db.save_tracks(HASH, &streams("ac3")).unwrap();
    for body in [&b""[..], b"\0garbage", b"\x02\x28\xb5\x2f\xfd"] {
        raw(tmp.path())
            .execute("UPDATE tracks SET body=?1", [body])
            .unwrap();
        assert_eq!(db.tracks(HASH), None, "{body:?}");
    }
    db.save_tracks(HASH, &streams("dts")).unwrap();
    assert_eq!(db.tracks(HASH), Some(streams("dts")));
}

/// Озвучки раздачи при сохранении берутся и из названий её дорожек.
#[test]
fn a_saved_release_takes_voices_from_its_tracks() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let mut dub = streams("ac3");
    dub[0].codec_type = "audio".into();
    dub[0].tags = Some(FfTags {
        title: "MVO Kerob".into(),
        ..Default::default()
    });
    db.save_tracks(HASH, &dub).unwrap();
    let mut t = torrent(1);
    t.insert("types".into(), json!(["movie"]));
    let bucket = Bucket::from([("http://1".to_owned(), Some(t.into()))]);
    let now = ulov_filedb::GoTime::now();
    db.save_bucket("имя:имя", bucket, now).unwrap();
    let saved = db.open_read("имя:имя").unwrap();
    assert_eq!(
        saved["http://1"].as_ref().unwrap()["voices"],
        json!(["Kerob"])
    );
}

/// Файлы прежних версий переносятся один раз и остаются на месте.
#[test]
fn old_files_are_moved_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let hash = |c: char| format!("{c}{}", &HASH[1..]);
    let body = r#"{"streams": [{"index": 1, "codec_type": "audio", "tags": {"language": "rus"}}]}"#;
    file(dir, &hash('0'), body);
    file(dir, &hash('f'), body);
    // Не дорожки: не JSON, без дорожек, недописанное, не infohash и не на том уровне.
    file(dir, &hash('1'), "{\"streams\": [{\"index\": 1, \"codec");
    file(dir, &hash('2'), r#"{"streams": [], "format": {}}"#);
    file(dir, &format!("{}.tmp", hash('3')), body);
    file(dir, &hash('4').replace('9', "x"), body);
    file(dir, &hash('5').to_uppercase(), body);
    fs::write(dir.join("tracks").join(hash('6')), body).unwrap();
    fs::write(dir.join("tracks").join("readme"), "x").unwrap();
    // База 1.1.0: раздачи уже в ней, а таблицы дорожек нет.
    let key = name_to_hash("Имя", "Имя");
    drop(saved(dir, &key));
    raw(dir).execute_batch("DROP TABLE tracks").unwrap();

    let db = open(dir);
    assert_eq!(db.track_count(), 2);
    let found = db.tracks(&hash('f')).unwrap();
    assert_eq!((found[0].index, found[0].codec_type.as_str()), (1, "audio"));
    assert_eq!(db.tracks(&hash('0')), Some(found));
    assert_eq!(db.open_read(&key).unwrap().len(), 2);
    drop(db);
    assert_eq!(
        fs::read_to_string(dir.join("tracks/01/2").join(&HASH[3..])).unwrap(),
        body
    );

    // Второй раз файлы не читаются.
    file(dir, &hash('7'), body);
    let db = open(dir);
    assert_eq!(db.track_count(), 2);
}

/// У дорожек свой словарь; раздачи по-прежнему сжимаются своим или без него.
#[test]
fn a_large_set_of_files_is_packed_with_its_own_dictionary() {
    const COUNT: usize = 6005;
    let tmp = tempfile::tempdir().unwrap();
    let mut json = 0;
    for n in 0..COUNT {
        let (hash, streams) = movie(n);
        let body = serde_json::to_string_pretty(&json!({ "streams": streams })).unwrap();
        json += body.len();
        file(tmp.path(), &hash, body);
    }
    let key = name_to_hash("Имя", "Имя");
    let db = saved(tmp.path(), &key);
    let (dicts, size) = packed(tmp.path(), "tracks");
    assert_eq!(dicts, [2]);
    assert!(size * 4 < json, "{size} из {json}");
    assert_eq!(packed(tmp.path(), "releases").0, [0]);
    let journal = tmp.path().join(format!("{DB_FILE}-wal"));
    assert!(fs::metadata(journal).unwrap().len() < 100_000);
    // Из файла берётся то же, что записал бы анализ.
    let body = |hash: &str| -> Vec<u8> {
        raw(tmp.path())
            .query_row(
                "SELECT body FROM tracks WHERE hash=?1",
                [info_hash(hash).unwrap()],
                |r| r.get(0),
            )
            .unwrap()
    };
    let (hash, streams) = movie(1);
    let moved = body(&hash);
    db.save_tracks(&hash, &streams).unwrap();
    assert_eq!(body(&hash), moved);
    // Записанное после переноса и нового запуска — тем же словарём, и читается всё.
    let (hash, streams) = movie(COUNT);
    db.save_tracks(&hash, &streams).unwrap();
    drop(db);
    let db = open(tmp.path());
    let (hash, streams) = movie(COUNT + 1);
    db.save_tracks(&hash, &streams).unwrap();
    assert_eq!(packed(tmp.path(), "tracks").0, [2]);
    assert_eq!(db.track_count(), COUNT + 2);
    for n in (0..COUNT).step_by(501).chain(COUNT - 9..COUNT + 2) {
        let (hash, streams) = movie(n);
        assert_eq!(db.tracks(&hash), Some(streams), "{n}");
    }
    assert_eq!(db.open_read(&key).unwrap().len(), 2);

    // Раздачи своего словаря ждут отдельно.
    let many = (0..5000).map(|n| {
        let url = format!("http://rutor.test/torrent/{n}/x");
        let mut t = torrent(1);
        t.insert("url".into(), url.as_str().into());
        (url, Some(t.into()))
    });
    let other = name_to_hash("Много", "Много");
    let save = |db: &Db, key: &str, bucket: Bucket| {
        let now = ulov_filedb::GoTime::now();
        db.save_bucket(key, bucket, now).unwrap();
    };
    save(&db, &other, many.collect());
    assert!(db.train_dictionary().unwrap());
    assert!(!db.train_dictionary().unwrap());
    let again = |url: &str| Bucket::from([(url.to_owned(), Some(torrent(3).into()))]);
    save(&db, "а:а", again("http://3"));
    assert_eq!(packed(tmp.path(), "releases").0, [0, 1]);
    // И после нового запуска тоже.
    drop(db);
    let db = open(tmp.path());
    let before = packed(tmp.path(), "releases").1;
    save(&db, "б:б", again("http://4"));
    assert!(packed(tmp.path(), "releases").1 - before < 60);
}

/// Новая установка собирает дорожки понемногу: словарь появляется, когда их много.
#[test]
fn a_new_base_gets_a_dictionary_of_tracks_later() {
    const COUNT: usize = 5000;
    let tmp = tempfile::tempdir().unwrap();
    let db = open(tmp.path());
    let save = |n: usize| {
        let (hash, streams) = movie(n);
        db.save_tracks(&hash, &streams).unwrap();
    };
    (0..COUNT - 1).for_each(save);
    assert!(!db.train_dictionary().unwrap());
    save(COUNT - 1);
    assert_eq!(packed(tmp.path(), "tracks").0, [0]);
    assert!(db.train_dictionary().unwrap());
    assert!(!db.train_dictionary().unwrap());
    save(COUNT);
    assert_eq!(packed(tmp.path(), "tracks").0, [0, 2]);
    for n in [0, COUNT - 1, COUNT] {
        let (hash, streams) = movie(n);
        assert_eq!(db.tracks(&hash), Some(streams), "{n}");
    }
}

#[test]
fn infohashes() {
    let hash = info_hash(HASH).unwrap();
    assert_eq!(hash[..4], [0x01, 0x23, 0x45, 0x67]);
    assert_eq!(hash[4..8], [0x89, 0xab, 0xcd, 0xef]);
    assert_eq!(info_hash(&HASH.to_uppercase()), Some(hash));
    assert_eq!(hash_text(&hash), HASH);
    for bad in [
        "",
        &HASH[1..],
        &HASH[2..],
        &format!("{HASH}0"),
        &format!("{HASH}00"),
        &HASH.replace('0', "x"),
        &HASH.replace('0', "+"),
    ] {
        assert_eq!(info_hash(bad), None, "{bad}");
    }
}

fn torrent(n: u8) -> serde_json::Map<String, serde_json::Value> {
    let v = json!({
        "title": format!("t{n}"), "name": "Имя", "url": format!("http://{n}"), "sid": 1,
        "magnet": format!("magnet:?xt=urn:btih:{}", HASH.to_uppercase()),
        "updateTime": "2026-01-02T03:04:05Z",
    });
    v.as_object().unwrap().clone()
}

fn open(dir: &Path) -> Db {
    Db::open(ulov_config::Config::defaults(), dir).unwrap()
}

fn saved(dir: &Path, key: &str) -> Db {
    let db = open(dir);
    let bucket = (1..=2).map(|n| (format!("http://{n}"), Some(torrent(n).into())));
    let at = ulov_filedb::gotime::parse_rfc3339_strict("2026-01-02T03:04:05Z").unwrap();
    db.save_bucket(key, bucket.collect(), at).unwrap();
    db
}

fn attempt(b: &Bucket, url: &str) -> i64 {
    as_int(b[url].as_ref().unwrap().get("ffprobe_tryingdata"))
}

#[test]
fn an_attempt_changes_one_number() {
    let tmp = tempfile::tempdir().unwrap();
    let key = name_to_hash("Имя", "Имя");
    let db = saved(tmp.path(), &key);
    let index = db.master_entries();
    let mut want = db.open_read(&key).unwrap();

    assert!(db.set_ffprobe_attempt(&key, "http://1", HASH, 3).unwrap());
    let t = want.get_mut("http://1").unwrap().as_mut().unwrap();
    Arc::make_mut(t).insert("ffprobe_tryingdata".into(), 3.into());
    assert_eq!(db.open_read(&key).unwrap(), want);

    // Менять нечего: число то же, другая раздача, записи нет.
    for (key, url, hash, n) in [
        (&key, "http://1", HASH, 3),
        (
            &key,
            "http://1",
            "f123456789abcdef0123456789abcdef01234567",
            4,
        ),
        (&key, "http://3", HASH, 4),
        (&name_to_hash("нет", "нет"), "http://1", HASH, 4),
    ] {
        assert!(
            !db.set_ffprobe_attempt(key, url, hash, n).unwrap(),
            "{key} {url}"
        );
    }
    assert_eq!(db.open_read(&key).unwrap(), want);
    assert_eq!(db.master_entries(), index);
}

/// Попытки пишутся под замком ключа: одновременные правки соседних записей
/// бакета друг друга не затирают.
#[test]
fn attempts_do_not_lose_concurrent_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let key = name_to_hash("Имя", "Имя");
    let db = Arc::new(saved(tmp.path(), &key));
    let writers: Vec<_> = (1..=2)
        .map(|n| {
            let (db, key) = (db.clone(), key.clone());
            std::thread::spawn(move || {
                let url = format!("http://{n}");
                for i in 1..=300 {
                    assert!(db.set_ffprobe_attempt(&key, &url, HASH, i).unwrap());
                    assert_eq!(attempt(&db.open_read(&key).unwrap(), &url), i, "{url}");
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let b = db.open_read(&key).unwrap();
    assert_eq!(
        (attempt(&b, "http://1"), attempt(&b, "http://2")),
        (300, 300)
    );
}
