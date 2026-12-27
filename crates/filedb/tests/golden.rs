//! Сверка с эталонами, которые построил настоящий код jacred-go
//! (tools/fdb-golden): функции ключей и времени и чтение старой базы при разных
//! вариантах masterDb.bz.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use ulov_filedb::{Torrent, gotime};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn load(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(golden().join(name)).unwrap()).unwrap()
}

fn rows<'a>(v: &'a Value, field: &str) -> impl Iterator<Item = &'a Vec<Value>> {
    v[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_array().unwrap())
}

#[test]
fn functions_match_go() {
    let f = load("functions.json");
    for r in rows(&f, "searchName") {
        assert_eq!(
            ulov_filedb::search_name(r[0].as_str().unwrap()),
            r[1],
            "SearchName({})",
            r[0]
        );
    }
    for r in rows(&f, "nameToHash") {
        let got = ulov_filedb::name_to_hash(r[0].as_str().unwrap(), r[1].as_str().unwrap());
        assert_eq!(got, r[2], "NameToHash({}, {})", r[0], r[1]);
    }
    for r in rows(&f, "pathDb") {
        let path = ulov_filedb::bucket_path(
            Path::new("D"),
            r[0].as_i64().unwrap(),
            r[1].as_str().unwrap(),
        );
        assert_eq!(
            path.to_str().unwrap(),
            r[2],
            "PathDb levels={} key={}",
            r[0],
            r[1]
        );
    }
    for r in rows(&f, "torrentTime") {
        let mut t = Torrent::new();
        t.insert("updateTime".into(), r[0].clone());
        let ts = ulov_filedb::torrent_time(&t, "updateTime");
        assert_eq!(
            gotime::format_rfc3339_nano(ts),
            r[1],
            "torrentTime({})",
            r[0]
        );
        assert_eq!(
            gotime::to_file_time_utc(ts),
            r[2],
            "ToFileTimeUTC({})",
            r[0]
        );
    }
    for r in rows(&f, "syncFileTime") {
        assert_eq!(
            gotime::sync_file_time(r[0].as_i64().unwrap()),
            r[1],
            "SyncFileTime({})",
            r[0]
        );
    }
    for r in rows(&f, "normalizeFileTime") {
        assert_eq!(
            gotime::normalize_file_time(r[0].as_i64().unwrap()),
            r[1],
            "NormalizeFileTime({})",
            r[0]
        );
    }
    for r in rows(&f, "values") {
        let v = Some(&r[0]);
        assert_eq!(
            ulov_filedb::as_string(v).as_ref(),
            r[1],
            "asString({})",
            r[0]
        );
        assert_eq!(ulov_filedb::as_int(v), r[2], "asInt({})", r[0]);
        assert_eq!(
            json!(ulov_filedb::as_string_slice(v)),
            r[3],
            "asStringSlice({})",
            r[0]
        );
    }
}

/// Go держит числа как float64, Rust — точно; сравниваем по значению float64.
fn normalize(v: &mut Value) {
    match v {
        Value::Number(n) => *v = json!(n.as_f64().unwrap()),
        Value::Array(a) => a.iter_mut().for_each(normalize),
        Value::Object(m) => m.values_mut().for_each(normalize),
        _ => {}
    }
}

/// Перенесённая база — то же, что Go прочитал из файлов. Ключей без раздач (файла
/// нет, он испорчен или пуст) в ней нет, а время одно: `fileTime`, если он есть.
/// Бакеты, которых нет в индексе, Go не видит, а здесь они находятся — те же, что Go
/// находит без индекса; время у них нынешнее.
#[test]
fn the_old_base_moves_as_go_reads_it() {
    let without_index = load("absent.dump.json");
    for variant in ["gosaved", "crafted", "plain", "badtime", "empty", "absent"] {
        let tmp = tempfile::tempdir().unwrap();
        support::copy_dir(&golden().join("fdb"), &tmp.path().join("fdb")).unwrap();
        let master = golden().join("masters").join(format!("{variant}.bz"));
        if master.exists() {
            std::fs::copy(&master, tmp.path().join("masterDb.bz")).unwrap();
        }
        let mut go = load(&format!("{variant}.dump.json"));
        let mut want = serde_json::Map::new();
        let mut left = 0;
        for (key, read) in go["buckets"].as_object().unwrap() {
            if read["bucket"].as_object().is_none_or(|b| b.is_empty()) {
                left += 1;
                continue;
            }
            let info = &go["master"][key];
            let time = match info["fileTime"].as_i64().unwrap() {
                0 => info["updateTime"].clone(),
                ft => json!(gotime::format_rfc3339_nano(gotime::from_file_time_utc(ft))),
            };
            let entry =
                json!({"updateTime": time, "fileTime": info["fileTime"], "bucket": read["bucket"]});
            want.insert(key.clone(), entry);
        }
        let mut ordered: Vec<_> = want
            .iter()
            .map(|(key, e)| (e["fileTime"].as_i64().unwrap(), key.clone()))
            .collect();
        ordered.sort();
        let ordered: Vec<String> = ordered.into_iter().map(|(_, key)| key).collect();
        assert!(want.len() >= 4 && (variant == "gosaved") == (left == 0));

        let mut got = support::dump(tmp.path());
        for (key, entry) in got["keys"].as_object_mut().unwrap() {
            if !want.contains_key(key) {
                assert_eq!(variant, "gosaved", "{key}");
                entry["updateTime"] = "found".into();
                let bucket = &without_index["buckets"][key]["bucket"];
                want.insert(
                    key.clone(),
                    json!({"updateTime": "found", "fileTime": entry["fileTime"], "bucket": bucket}),
                );
            }
        }
        let got_ordered = &got["ordered"].as_array().unwrap()[..ordered.len()];
        assert_eq!(json!(got_ordered), json!(ordered), "{variant}");
        if variant == "gosaved" {
            assert_eq!(want.len(), 12);
            go["lastUpdate"] = got["lastUpdate"].clone();
        }
        assert_eq!(got["lastUpdate"], go["lastUpdate"].take(), "{variant}");
        let mut want = Value::Object(want);
        normalize(&mut want);
        normalize(&mut got["keys"]);
        for (key, w) in want.as_object().unwrap() {
            assert_eq!(&got["keys"][key], w, "{variant}: {key}");
        }
        assert_eq!(got["keys"], want, "{variant}");
        // Старые файлы на месте, а второй раз переноса нет.
        std::fs::remove_dir_all(tmp.path().join("fdb")).unwrap();
        let again = support::dump(tmp.path());
        assert_eq!(again["ordered"], got["ordered"], "{variant}");
    }
}

// ------------------------------------------------- UpdateFullDetails и MergeTorrent

/// Числа — как float64 (Go читает их из JSON так), списки, порядок которых у Go
/// случаен (`voices`, `languages`, `seasons`), — по возрастанию.
fn normalize_go(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.iter().map(normalize_go).collect()),
        Value::Object(o) => {
            let mut out = serde_json::Map::new();
            for (k, x) in o {
                let mut x = normalize_go(x);
                if matches!(k.as_str(), "voices" | "languages" | "seasons")
                    && let Value::Array(a) = &mut x
                {
                    a.sort_by(|p, q| match (p, q) {
                        (Value::Number(p), Value::Number(q)) => {
                            p.as_f64().unwrap().total_cmp(&q.as_f64().unwrap())
                        }
                        _ => p.as_str().cmp(&q.as_str()),
                    });
                }
                out.insert(k.clone(), x);
            }
            Value::Object(out)
        }
        _ => v.clone(),
    }
}

/// Осознанные отличия озвучек от Go (`voicematch.rs`): название, что нашёл Go,
/// что здесь (озвучки), язык здесь. Языки у Go те же, кроме строки с «Ozz».
const VOICES: [(&str, &[&str], &[&str], &str); 3] = [
    // «Гоблин» — другое имя «Д. Пучков».
    (
        "Матрица (1999) WEB-DL 1080p | D, Гоблин",
        &["Гоблин", "Дубляж"],
        &["Д. Пучков", "Дубляж"],
        "rus",
    ),
    // Имён не длиннее четырёх байтов Go не ищет вовсе; «Laci» и здесь отброшено
    // (`VOICE_DROPPED`).
    (
        "Матрица (1999) 1080p x dub Ozz Laci",
        &["Дубляж"],
        &["Ozz", "Дубляж"],
        "rus",
    ),
    // «QTV» — то же правило длины; у слитного имени одно написание с раздельным.
    (
        "Матрица (1999) | QTV | ТакТребаПродакшн",
        &["ТакТребаПродакшн"],
        &["QTV", "Так Треба Продакшн"],
        "ukr",
    ),
];

#[test]
fn full_details_match_go() {
    let mut d = load("details.json");
    for (title, go, voices, language) in VOICES {
        let mut used = 0;
        for c in d["fullDetails"].as_array_mut().unwrap() {
            let t = &mut c[1];
            if t["title"] == title && normalize_go(t)["voices"] == json!(go) {
                t["voices"] = json!(voices);
                t["languages"] = json!([language]);
                used += 1;
            }
        }
        assert!(used > 0, "лишнее отличие: {title}");
    }
    let cases = d["fullDetails"].as_array().unwrap();
    assert!(cases.len() > 90);
    for c in cases {
        let mut t: Torrent = c[0].as_object().unwrap().clone();
        ulov_filedb::update_full_details(&mut t, None);
        assert_eq!(
            normalize_go(&Value::Object(t)),
            normalize_go(&c[1]),
            "UpdateFullDetails({})",
            c[0]
        );
    }
}

#[test]
fn merge_torrent_matches_go() {
    let d = load("details.json");
    let cases = d["merge"].as_array().unwrap();
    assert!(cases.len() > 40);
    for c in cases {
        let existing = c["existing"].as_object().cloned();
        let before = existing
            .as_ref()
            .and_then(|e| e.get("updateTime"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let r = ulov_filedb::merge_torrent(
            existing.map(Arc::new),
            c["incoming"].as_object().unwrap(),
            c["attempt"].as_i64().unwrap(),
        );
        let mut got = r
            .torrent
            .map_or(Value::Null, |t| Value::Object(Arc::unwrap_or_clone(t)));
        if let Some(u) = got.get("updateTime").and_then(Value::as_str)
            && !u.is_empty()
            && u != before
            && r.time_updated
        {
            got["updateTime"] = json!("<now>");
        }
        let what = format!("MergeTorrent({}, {})", c["existing"], c["incoming"]);
        assert_eq!(normalize_go(&got), normalize_go(&c["torrent"]), "{what}");
        assert_eq!(r.changed, c["changed"], "changed: {what}");
        assert_eq!(r.is_new, c["isNew"], "isNew: {what}");
        assert_eq!(r.needs_full, c["needsFull"], "needsFull: {what}");
        assert_eq!(r.time_updated, c["timeUpdated"], "timeUpdated: {what}");
    }
}

#[test]
fn torrent_ids_match_go() {
    let d = load("details.json");
    for r in rows(&d, "torrentId") {
        let got = ulov_filedb::torrent_id_from_url(r[0].as_str().unwrap(), r[1].as_str().unwrap());
        assert_eq!(json!(got), r[2], "GetTorrentIDFromURL({}, {})", r[0], r[1]);
    }
}
