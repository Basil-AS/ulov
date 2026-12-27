//! Сверка `/dev/*` с jacred-go: `tests/golden/dev.json` построен
//! `tools/server-golden` (`devgen`). Каталог `tests/golden/dev/seed` с метками
//! `DAYn` в именах снимков копируется с настоящими датами и переносится в базу
//! SQLite, как у пользователя при первом запуске: снимок дня — в её копию за этот
//! день, нечитаемый бакет — в испорченную запись ([`Seed`]). Затем — те же запросы
//! по тому же порядку; после каждого сверяются код, тело и содержимое базы.
//! Маски — как у генератора (описаны в `tools/server-golden/dev.go`).
//!
//! Осознанные отличия, которые видны в эталоне:
//! - `fixknabennames` у Go дописывает « | трекер» к названию, где он уже есть.
//!   Ожидание строится из эталона, в названиях knaben повтор хвоста убирается.
//! - Раздача aniliberty озвучена AniLiberty, и язык её — русский (`VOICE_TRACKERS`
//!   в `ulov-filedb`); Go студию этого трекера не знает. В бакеты, которые
//!   шаг записал заново, эта озвучка добавляется.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::http::{HeaderMap, Method, StatusCode};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use ulov_filedb::gotime;
use ulov_filedb::tracks::TracksDb;
use ulov_filedb::{DB_FILE, Db, GoTime};
use ulov_server::{Request, Server, VersionInfo};

#[derive(Deserialize)]
struct Golden {
    config: String,
    #[serde(rename = "fakeBody")]
    fake_body: String,
    #[serde(rename = "cleanTitles")]
    clean_titles: Vec<[String; 2]>,
    initial: State,
    steps: Vec<Step>,
}

/// Бакеты — по пути файла, у нас ([`Seed::ours`]) — по ключу.
#[derive(Deserialize, Clone, PartialEq, Debug)]
struct State {
    buckets: BTreeMap<String, Value>,
    master: BTreeMap<String, [String; 2]>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    buckets: BTreeMap<String, Value>,
    master: Option<BTreeMap<String, [String; 2]>>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    url: String,
    #[serde(default)]
    remote: String,
    status: u16,
    body: String,
    #[serde(default)]
    unordered: bool,
    #[serde(default)]
    unstable: bool,
    delta: Option<Delta>,
}

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// `time.Now().AddDate(0, 0, -n).Format("02-01-2006")`.
fn date(n: i64) -> String {
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .date();
    let d = today.checked_sub(jiff::Span::new().days(n)).unwrap();
    format!("{:02}-{:02}-{:04}", d.day(), d.month(), d.year())
}

fn tokens(s: &str) -> String {
    (0..=9)
        .rev()
        .fold(s.to_owned(), |s, n| s.replace(&format!("DAY{n}"), &date(n)))
}

fn untokens(s: &str) -> String {
    (0..=9).fold(s.to_owned(), |s, n| s.replace(&date(n), &format!("DAY{n}")))
}

fn copy_seed(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let to = dst.join(tokens(&e.file_name().to_string_lossy()));
        if e.file_type().unwrap().is_dir() {
            copy_seed(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), to).unwrap();
        }
    }
}

static CONN_ERR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""stdClient":\{"error":"(?:[^"\\]|\\.)+"\}"#).unwrap());
static PREVIEW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""cookiePreview":"(?:[^"\\]|\\.)*""#).unwrap());

fn mask_body(body: &str, data: &Path, fake: &str) -> String {
    let body = body.replace(&data.display().to_string(), "DATA");
    let body = untokens(&body.replace(fake, "FAKE"));
    let body = CONN_ERR.replace_all(&body, r#""stdClient":{"error":"ERR"}"#);
    PREVIEW
        .replace_all(&body, r#""cookiePreview":"PREVIEW""#)
        .into_owned()
}

/// `devMaskTime` генератора: время прогона — `NOW`, сутки назад
/// (`resetchecktime`) — `DAYAGO`; время данных (до 2026 года) — как есть.
fn mask_time(t: GoTime, offset: i32) -> Option<&'static str> {
    if gotime::year_at(t, offset) < 2026 {
        return None;
    }
    let age = GoTime::now().unix_nanos() - t.unix_nanos();
    const HOUR: i128 = 3_600_000_000_000;
    Some(if age < 12 * HOUR {
        "NOW"
    } else if age < 36 * HOUR {
        "DAYAGO"
    } else {
        "OLD"
    })
}

fn mask_value(v: &mut Value) {
    match v {
        Value::Object(m) => m.values_mut().for_each(mask_value),
        Value::Array(a) => a.iter_mut().for_each(mask_value),
        Value::String(s) => {
            if let Some((t, off)) = gotime::parse_rfc3339_zoned(s)
                && let Some(m) = mask_time(t, off)
            {
                *s = m.into();
            }
        }
        _ => {}
    }
}

const UNREADABLE: &str = "UNREADABLE";

/// Каталог `Data` эталона, перенесённый в SQLite.
struct Seed {
    /// Файл бакета у Go — его ключ.
    keys: BTreeMap<String, String>,
    data: PathBuf,
}

impl Seed {
    fn new(g: &Golden, data: &Path) -> Seed {
        let masters = g
            .steps
            .iter()
            .filter_map(|s| s.delta.as_ref()?.master.as_ref());
        let keys: BTreeMap<String, String> = masters
            .chain([&g.initial.master])
            .flat_map(|m| m.keys().map(String::as_str))
            .chain(["nothing:here"])
            .map(|key| (go_path(key), key.to_owned()))
            .collect();
        let seed = Seed {
            keys,
            data: data.into(),
        };
        let old = tempfile::tempdir().unwrap();
        copy_seed(&golden().join("dev/seed"), old.path());
        copy_seed(&old.path().join("tracks"), &data.join("tracks"));
        let index = old.path().join("masterDb.bz");
        // Нечитаемые бакеты перенос пропускает: их место занимают испорченные
        // записи. Каталог на месте бакета — запись, тело которой не BLOB.
        std::fs::rename(old.path().join("fdb"), data.join("fdb")).unwrap();
        std::fs::copy(&index, data.join("masterDb.bz")).unwrap();
        import(data);
        for key in seed.unreadable(&g.initial.buckets) {
            let when = g.initial.master[&key][1].parse().unwrap();
            damage(&data.join(DB_FILE), &key, when, "x'00'");
        }
        let when = g.initial.master[DIRECTORY][1].parse().unwrap();
        damage(&data.join(DB_FILE), DIRECTORY, when, "'broken'");

        std::fs::create_dir(data.join("backup")).unwrap();
        for day in [1, 2, 5].map(date) {
            let one = tempfile::tempdir().unwrap();
            let snapshot = old.path().join(format!("backup/fdb-{day}"));
            std::fs::rename(snapshot, one.path().join("fdb")).unwrap();
            std::fs::copy(&index, one.path().join("masterDb.bz")).unwrap();
            import(one.path());
            let copy = data.join(format!("backup/ulov-{day}.db"));
            std::fs::copy(one.path().join(DB_FILE), &copy).unwrap();
            if day == date(2) {
                damage(&copy, "порчаc2:brokenc2", 1, "x'00'");
            }
        }
        seed
    }

    fn unreadable(&self, buckets: &BTreeMap<String, Value>) -> Vec<String> {
        let paths = buckets.iter().filter(|(_, v)| *v == UNREADABLE);
        paths.map(|(path, _)| self.keys[path].clone()).collect()
    }

    /// Состояние базы Go — нашими глазами: ключа без раздач нет, а бакет, на
    /// месте которого каталог, есть.
    fn ours(&self, go: &State) -> State {
        let mut buckets: BTreeMap<String, Value> = go
            .buckets
            .iter()
            .filter(|(_, v)| v.as_object().is_none_or(|b| !b.is_empty()))
            .map(|(path, v)| (self.keys[path].clone(), v.clone()))
            .collect();
        buckets.insert(DIRECTORY.into(), UNREADABLE.into());
        let master = go.master.iter().filter(|(k, _)| buckets.contains_key(*k));
        State {
            master: master.map(|(k, v)| (k.clone(), v.clone())).collect(),
            buckets,
        }
    }

    fn sql(&self, sql: &str, arg: &str) {
        let base = rusqlite::Connection::open(self.data.join(DB_FILE)).unwrap();
        assert_eq!(base.execute(sql, [arg]).unwrap(), 1, "{arg}");
    }

    /// Бакет с раздачей `url` снова не читается.
    fn spoil(&self, url: &str) {
        self.sql("UPDATE releases SET body='broken' WHERE url=?1", url);
    }

    fn forget(&self, key: &str) {
        self.sql(
            "DELETE FROM releases WHERE id >> 20 = (SELECT id FROM names WHERE key=?1)",
            key,
        );
        self.sql("DELETE FROM names WHERE key=?1", key);
    }

    fn dump(&self, db: &Db) -> State {
        let unreadable = db.unreadable_keys();
        let mut st = State {
            buckets: BTreeMap::new(),
            master: BTreeMap::new(),
        };
        for (key, info) in db.master_entries() {
            let bucket = if unreadable.iter().any(|k| **k == *key) {
                UNREADABLE.into()
            } else {
                let mut bucket = serde_json::to_value(db.open_read(&key).unwrap()).unwrap();
                mask_value(&mut bucket);
                bucket
            };
            let entry = match mask_time(info.update_time, 0) {
                Some(m) => [m.to_owned(), m.to_owned()],
                None => [
                    gotime::format_rfc3339_nano(info.update_time),
                    info.file_time.to_string(),
                ],
            };
            st.buckets.insert(key.clone(), bucket);
            st.master.insert(key, entry);
        }
        st
    }

    /// Ответ о порче — в общем виде: пути (у Go — файл бакета, у нас — копия
    /// базы) и тексты ошибок чтения свои. Снимков, где бакета не было, здесь нет.
    fn mask_damage(&self, v: &mut Value) {
        match v {
            Value::Object(m) => {
                if let Some(path) = m.remove("path")
                    && let Some(copy) = path.as_str().unwrap().strip_prefix("DATA/backup/ulov-")
                {
                    assert_eq!(copy, format!("{}.db", m["date"].as_str().unwrap()));
                }
                if let Some(Value::String(e)) = m.get_mut("error")
                    && (e.starts_with("filedb: DATA/") || e.starts_with("database: "))
                {
                    *e = UNREADABLE.into();
                }
                if let Some(Value::Array(all)) = m.get_mut("snapshots") {
                    all.retain(|s| {
                        let error = s["error"].as_str().unwrap_or_default();
                        !error.ends_with("no such file or directory")
                    });
                }
                m.values_mut().for_each(|v| self.mask_damage(v));
            }
            Value::Array(a) => a.iter_mut().for_each(|v| self.mask_damage(v)),
            _ => {}
        }
    }
}

/// Ключ, на месте бакета которого у Go — каталог.
const DIRECTORY: &str = "порчаdir:brokendir";

fn go_path(key: &str) -> String {
    let path = ulov_filedb::bucket_path(Path::new(""), 2, key);
    path.to_str().unwrap().to_owned()
}

/// Перенос старой базы; прежние файлы больше не нужны.
fn import(data: &Path) {
    let db = Db::open(ulov_config::Config::defaults(), data).unwrap();
    db.checkpoint().unwrap();
    drop(db);
    std::fs::remove_dir_all(data.join("fdb")).unwrap();
    std::fs::remove_file(data.join("masterDb.bz")).unwrap();
}

/// Ключ, единственная запись которого не читается.
fn damage(file: &Path, key: &str, updated: i64, body: &str) {
    let base = rusqlite::Connection::open(file).unwrap();
    base.execute(
        "INSERT INTO names(key, updated) VALUES(?1, ?2)",
        rusqlite::params![key, updated],
    )
    .unwrap();
    let sql = format!(
        "INSERT INTO releases(id, tracker, created, url, body)
         VALUES(last_insert_rowid() << 20, 1, 0, 'broken', {body})"
    );
    base.execute(&sql, []).unwrap();
}

/// Название knaben с повтором хвоста « | трекер» (так его пишет Go) — без повтора.
fn knaben_title_as_rust(v: &mut Value) {
    let Value::Object(bucket) = v else { return };
    for rec in bucket.values_mut() {
        let Value::Object(t) = rec else { continue };
        if t.get("trackerName").and_then(Value::as_str) != Some("knaben") {
            continue;
        }
        let Some(Value::String(title)) = t.get_mut("title") else {
            continue;
        };
        if let Some(i) = title.rfind(" | ")
            && title[..i].ends_with(&title[i..])
        {
            title.truncate(i);
        }
    }
}

/// Раздачи aniliberty без озвучек (так их пишет Go) — с озвучкой трекера.
fn aniliberty_voice_as_rust(v: &mut Value) -> usize {
    let Value::Object(bucket) = v else { return 0 };
    let mut n = 0;
    for t in bucket.values_mut().filter_map(Value::as_object_mut) {
        if t["trackerName"] == "aniliberty" {
            assert!(!t.contains_key("voices") && !t.contains_key("languages"));
            t.insert("voices".into(), serde_json::json!(["AniLiberty"]));
            t.insert("languages".into(), serde_json::json!(["rus"]));
            n += 1;
        }
    }
    n
}

/// Отличие от Go: `updatedetails` не трогает запись, в которой ничего не поменялось,
/// а у Go «сейчас» получает каждая. Прежнее время таких записей (бакет и адрес).
#[derive(Default)]
struct Kept(BTreeMap<(String, String), Value>);

impl Kept {
    fn find(&mut self, path: &str, old: Option<&Value>, new: &Value) {
        let without_time = |t: &Value| {
            let mut t = t.clone();
            t.as_object_mut().map(|m| m.remove("updateTime"));
            t
        };
        for (url, t) in new.as_object().unwrap() {
            if let Some(was) = old.and_then(|b| b.get(url))
                && without_time(was) == without_time(t)
            {
                self.0
                    .insert((path.into(), url.clone()), was["updateTime"].clone());
            }
        }
    }

    fn apply(&self, path: &str, bucket: &mut Value) {
        for (url, t) in bucket.as_object_mut().unwrap() {
            if let Some(time) = self.0.get(&(path.into(), url.clone())) {
                t["updateTime"] = time.clone();
            }
        }
    }

    /// Ни одна запись бакета не поменялась: его файл и время в индексе прежние.
    fn whole(&self, path: &str, bucket: &Value) -> bool {
        let mut urls = bucket.as_object().unwrap().keys();
        urls.all(|u| self.0.contains_key(&(path.into(), u.clone())))
    }
}

fn sort_arrays(v: &mut Value) {
    match v {
        Value::Array(a) => {
            a.iter_mut().for_each(sort_arrays);
            a.sort_by_key(|x| x.to_string());
        }
        Value::Object(m) => m.values_mut().for_each(sort_arrays),
        _ => {}
    }
}

/// Выборки (`sample`) при числе находок больше размера выборки у Go случайны:
/// от них остаётся длина.
fn sample_lengths(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                match x {
                    Value::Array(a) if k == "sample" => *x = Value::from(a.len()),
                    _ => sample_lengths(x),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(sample_lengths),
        _ => {}
    }
}

fn load() -> Golden {
    serde_json::from_slice(&std::fs::read(golden().join("dev.json")).unwrap()).unwrap()
}

/// `bitruapi.CleanTitleForSearch`, которую берёт `/dev/fixbitrunames`.
#[test]
fn clean_title_for_search_like_go() {
    let bad: Vec<String> = load()
        .clean_titles
        .iter()
        .filter_map(|[input, go]| {
            let rust = ulov_cron::bitru::clean_title_for_search(input);
            (&rust != go).then(|| format!("{input:?}: {rust:?}, у Go {go:?}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

async fn fake_site(body: String) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move { (StatusCode::FORBIDDEN, body) }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_answers_like_go() {
    let g = load();
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("Data");
    std::fs::create_dir(&data).unwrap();
    let seed = Seed::new(&g, &data);
    let fake = fake_site(g.fake_body.clone()).await;
    let (cfg, warnings) = ulov_config::parse(&g.config.replace("FAKE", &fake));
    assert!(warnings.is_empty(), "{warnings:?}");
    let db = Arc::new(Db::open(cfg.clone(), &data).unwrap());
    let tracks = Arc::new(TracksDb::new(&data));
    tracks.load().unwrap();
    // Как main: дорожки нужны и `save_bucket`.
    db.set_tracks(tracks.clone());
    let version = VersionInfo {
        version: "dev".into(),
        git_sha: "unknown".into(),
        git_branch: "unknown".into(),
        build_date: String::new(),
    };
    let s = Server::new(cfg, db.clone(), tracks, version);
    s.set_work_dir(tmp.path());
    let mut kept = Kept::default();
    let mut kept_keys = Vec::new();
    let mut expected = g.initial.clone();
    assert_eq!(seed.dump(&db), seed.ours(&expected), "начальное состояние");
    let mut failures = Vec::new();
    let mut aniliberty = 0;
    for step in &g.steps {
        let remote: IpAddr = match step.remote.as_str() {
            "" => "127.0.0.1".parse().unwrap(),
            r => r.rsplit_once(':').unwrap().0.parse().unwrap(),
        };
        let req = Request::from_target(
            Method::GET,
            &tokens(&step.url),
            HeaderMap::new(),
            Some(remote),
        )
        .unwrap();
        let resp = s.handle(req).await;
        let body = mask_body(&String::from_utf8_lossy(&resp.body), &data, &fake);
        let mut want_body = step.body.clone();
        if want_body.contains("totalFdbKeys") {
            // Ключей без раздач у нас нет.
            let total = |n: usize| format!("\"totalFdbKeys\":{n},");
            let (go, ours) = (total(expected.master.len()), seed.ours(&expected).master);
            assert!(want_body.contains(&go), "{want_body}");
            want_body = want_body.replace(&go, &total(ours.len()));
        }
        let mut body = body;
        if step.name == "restorebucket all" {
            // У Go на месте бакета каталог, и копия на его место не встаёт.
            let go = r#""restored":false,"error":"rename DATA/"#;
            assert!(want_body.contains(go), "{want_body}");
            let mut want: Value = serde_json::from_str(&want_body).unwrap();
            let last = want["results"].as_array_mut().unwrap().last_mut().unwrap();
            *last =
                json!({"key": DIRECTORY, "restored": true, "restoredFrom": "DAY1", "records": 1});
            (want["restored"], want["failed"]) = (json!(3), json!(2));
            want_body = want.to_string();
            let rows = db.open_read(DIRECTORY).unwrap();
            assert_eq!(rows.len(), 1);
            seed.spoil(rows.keys().next().unwrap());
        }
        if ["corrupt", "restore", "removebucket directory"]
            .iter()
            .any(|s| step.name.contains(s))
        {
            (body, want_body) = {
                let mut both =
                    [&body, &want_body].map(|b| -> Value { serde_json::from_str(b).unwrap() });
                both.iter_mut().for_each(|v| seed.mask_damage(v));
                let [body, want] = both.map(|v| v.to_string());
                (body, want)
            };
        }
        if resp.status != step.status {
            failures.push(format!(
                "{}: код {} вместо {}\n  {body}",
                step.name, resp.status, step.status
            ));
        }
        if step.unordered || step.unstable {
            let parse = |b: &str| -> Value { serde_json::from_str(b).unwrap_or(Value::Null) };
            let (mut got, mut want) = (parse(&body), parse(&want_body));
            if step.unstable {
                sample_lengths(&mut got);
                sample_lengths(&mut want);
            }
            sort_arrays(&mut got);
            sort_arrays(&mut want);
            if got != want {
                failures.push(format!(
                    "{}: тело (без учёта порядка)\n  rust: {body}\n  go:   {}",
                    step.name, step.body
                ));
            }
        }
        if let Some(d) = &step.delta {
            for (p, v) in &d.buckets {
                if v == "REMOVED" {
                    expected.buckets.remove(p);
                } else {
                    let mut v = v.clone();
                    knaben_title_as_rust(&mut v);
                    aniliberty += aniliberty_voice_as_rust(&mut v);
                    if step.name == "updatedetails" {
                        kept.find(p, expected.buckets.get(p), &v);
                    }
                    kept.apply(p, &mut v);
                    expected.buckets.insert(p.clone(), v);
                }
            }
        }
        if step.name == "updatedetails" {
            let buckets = &step.delta.as_ref().unwrap().buckets;
            let rows: usize = buckets.values().map(|b| b.as_object().unwrap().len()).sum();
            let updated = rows - kept.0.len();
            want_body = format!("{{\"ok\":true,\"updated\":{updated}}}\n");
            assert!(updated > 0 && !kept.0.is_empty());
        }
        if !(step.unordered || step.unstable) && body != want_body {
            failures.push(format!(
                "{}: тело\n  rust: {body}\n  go:   {want_body}",
                step.name
            ));
        }
        if let Some(m) = step.delta.as_ref().and_then(|d| d.master.as_ref()) {
            let before = std::mem::replace(&mut expected.master, m.clone());
            if step.name == "updatedetails" {
                for (key, time) in &mut expected.master {
                    let path = go_path(key);
                    if let Some(b) = expected.buckets.get(&path)
                        && kept.whole(&path, b)
                    {
                        *time = before[key].clone();
                        kept_keys.push(key.clone());
                    }
                }
            }
        }
        if step.name == "resetchecktime" {
            // Здесь бакет меняется всегда; у Go «сейчас» в индексе уже стояло.
            for key in &kept_keys {
                expected
                    .master
                    .insert(key.clone(), ["NOW".into(), "NOW".into()]);
            }
        }
        if step.name == "migrateanilibertyurls" {
            // Go отложил испорченные файлы в сторону. Здесь такая запись остаётся,
            // пока её не заменит трекер: дальше сверка идёт без них.
            for key in ["x&y:<z>", "порчаc2:brokenc2"] {
                assert!(db.unreadable_keys().iter().any(|k| **k == *key));
                seed.forget(key);
            }
        }
        let expected = seed.ours(&expected);
        let got = seed.dump(&db);
        if got != expected {
            let mut diff = Vec::new();
            for (k, v) in &expected.master {
                if got.master.get(k) != Some(v) {
                    diff.push(format!(
                        "  индекс {k}: rust {:?}, go {v:?}",
                        got.master.get(k)
                    ));
                }
            }
            for k in got
                .master
                .keys()
                .filter(|k| !expected.master.contains_key(*k))
            {
                diff.push(format!("  индекс {k}: лишний"));
            }
            for (p, v) in &expected.buckets {
                if got.buckets.get(p) != Some(v) {
                    diff.push(format!(
                        "  бакет {p}:\n    rust {}\n    go   {v}",
                        got.buckets.get(p).map_or("нет".into(), Value::to_string)
                    ));
                }
            }
            for p in got
                .buckets
                .keys()
                .filter(|p| !expected.buckets.contains_key(*p))
            {
                diff.push(format!("  бакет {p}: лишний"));
            }
            failures.push(format!("{}: состояние\n{}", step.name, diff.join("\n")));
            // Дальше сверять нечего: одна ошибка тянет за собой все.
            break;
        }
    }
    assert!(aniliberty > 0, "в эталоне нет раздач aniliberty");
    assert!(
        failures.is_empty(),
        "{} расхождений:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
