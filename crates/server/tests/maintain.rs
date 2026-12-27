//! `ulov maintain`: разбор флагов — как у jacred-go (пакет `flag`), проверка и
//! восстановление базы — свои: у Go база другая.

use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;
use ulov_filedb::{DB_FILE, Db, GoTime};

const USAGE: &str = "ulov maintain — offline check";

fn maintain(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = ulov_server::maintain::run(&args, dir, &mut out, &mut err).unwrap();
    let text = |b| String::from_utf8(b).unwrap();
    (code, text(out), text(err))
}

fn date(ago: i64) -> String {
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .date();
    let d = today.checked_sub(jiff::Span::new().days(ago)).unwrap();
    format!("{:02}-{:02}-{:04}", d.day(), d.month(), d.year())
}

fn put(db: &Db, key: &str, urls: &[&str]) {
    let rows = urls.iter().map(|url| {
        let record = json!({"url": url, "title": key, "name": key, "trackerName": "rutor"});
        let record = Arc::new(record.as_object().unwrap().clone());
        ((*url).to_owned(), Some(record))
    });
    db.save_bucket(key, rows.collect(), GoTime::now()).unwrap();
}

fn sql(file: &Path, sql: &str) {
    Connection::open(file).unwrap().execute(sql, []).unwrap();
}

/// База из ключей `a:a`, `b:b` и `c:c` и её копии за вчера и позавчера.
/// Вчера у `a:a` две раздачи, позавчера и сейчас — одна; `c:c` в копиях нет.
struct Stand {
    dir: tempfile::TempDir,
}

impl Stand {
    fn new() -> Stand {
        let dir = tempfile::tempdir().unwrap();
        let s = Stand { dir };
        let db = s.open();
        put(&db, "a:a", &["u1"]);
        put(&db, "b:b", &["u2"]);
        db.daily_copy().unwrap();
        std::fs::rename(s.copy(0), s.copy(2)).unwrap();
        put(&db, "a:a", &["u1", "u3"]);
        db.daily_copy().unwrap();
        std::fs::rename(s.copy(0), s.copy(1)).unwrap();
        put(&db, "a:a", &["u1"]);
        put(&db, "c:c", &["u4"]);
        s
    }

    fn open(&self) -> Db {
        Db::open(ulov_config::Config::defaults(), self.data()).unwrap()
    }

    fn data(&self) -> std::path::PathBuf {
        self.dir.path().join("Data")
    }

    fn file(&self) -> std::path::PathBuf {
        self.data().join(DB_FILE)
    }

    fn copy(&self, ago: i64) -> std::path::PathBuf {
        self.data().join(format!("backup/ulov-{}.db", date(ago)))
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let (code, out, err) = maintain(self.dir.path(), args);
        assert_eq!(err, "");
        (code, out)
    }

    fn urls(&self, key: &str) -> Vec<String> {
        self.open().open_read(key).unwrap().into_keys().collect()
    }

    /// Записи с этими адресами не читаются.
    fn damage(&self, file: &Path, urls: &str) {
        let update = format!("UPDATE releases SET body=x'00' WHERE url IN ({urls})");
        sql(file, &update);
    }
}

#[test]
fn flags_like_go() {
    let s = Stand::new();
    let ok = "scanning buckets…\nclean: no unreadable buckets\n";
    for args in [
        &[][..],
        &["-mode", "REPORT"],
        &["--mode=report"],
        &["--mode=restore"],
        // Повтор флага — последний; слова после первого не флага не читаются.
        &["--mode=nope", "--mode", "report"],
        &["report", "--mode=nope"],
        &["--", "--mode=nope"],
        &["-", "--mode=nope"],
        &["--key", "", "--date="],
    ] {
        assert_eq!(s.run(args), (0, ok.into()), "{args:?}");
    }
    for (args, message) in [
        (&["--mode=nope"][..], "maintain: unknown mode \"nope\"\n\n"),
        (&["--mode="], "maintain: unknown mode \"\"\n\n"),
        (&["--mode"], "flag needs an argument: -mode\n"),
        (&["--all"], "flag provided but not defined: -all\n"),
        (&["-dry=true"], "flag provided but not defined: -dry\n"),
        (&["---mode"], "bad flag syntax: ---mode\n"),
        (&["--=x"], "bad flag syntax: --=x\n"),
        (&["-h"], ""),
        (&["--help"], ""),
    ] {
        let (code, out, err) = maintain(s.dir.path(), args);
        assert_eq!((code, out.as_str()), (2, ""), "{args:?}");
        let usage = err.strip_prefix(message);
        assert!(
            usage.is_some_and(|u| u.starts_with(USAGE)),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn records_come_back_from_the_daily_copies() {
    let s = Stand::new();
    s.damage(&s.file(), "'u1','u2','u4'");
    s.damage(&s.copy(1), "'u2'");
    let (d1, d2) = (date(1), date(2));
    let found = format!(
        "scanning buckets…
3 unreadable bucket(s):
  a:a
      restorable from: {d1} (2 records), {d2} (1 records)
  b:b
      restorable from: {d2} (1 records)
      also damaged in: {d1}
  c:c
      NO SNAPSHOT at all; its records come back on the next sweep
"
    );
    // Отчёт ничего не меняет.
    for _ in 0..2 {
        let hint = "2 of 3 have a readable snapshot. Re-run with --mode=restore to use it.";
        assert_eq!(s.run(&[]), (1, format!("{found}\n{hint}\n")));
    }
    // Один ключ, копия за выбранный день.
    let (code, out) = s.run(&["--mode=restore", "--key= a:a ", "--date", &d2]);
    assert_eq!(code, 1, "{out}");
    let done = format!(
        "  restored a:a from {d2} (1 records)\n\n1 restored, 0 failed, 2 unreadable bucket(s) left\n"
    );
    assert!(out.ends_with(&done), "{out}");
    assert_eq!(s.urls("a:a"), ["u1"]);
    // Самая новая копия бывает и у ключа, который читается.
    let (_, out) = s.run(&["--mode=restore", "--key=a:a"]);
    assert!(
        out.contains(&format!("restored a:a from {d1} (2 records)")),
        "{out}"
    );
    assert_eq!(s.urls("a:a"), ["u1", "u3"]);

    let (code, out) = s.run(&["--mode=restore"]);
    assert_eq!(code, 1);
    let done = format!(
        "
  restored b:b from {d2} (1 records)
  FAILED c:c: filedb: no snapshot holds a readable copy of c:c

1 restored, 1 failed, 1 unreadable bucket(s) left
"
    );
    assert!(out.ends_with(&done), "{out}");
    // c:c вернёт обход трекера: раздача пишется поверх испорченной.
    put(&s.open(), "c:c", &["u4"]);
    assert_eq!(s.run(&["--mode=restore"]).0, 0);
    // День выбирают и для всех сразу.
    s.damage(&s.file(), "'u1','u3'");
    let (code, out) = s.run(&["--mode=restore", "--date", &d2]);
    let done = format!("  restored a:a from {d2} (1 records)\n");
    assert!(code == 0 && out.contains(&done), "{out}");
    // Испорченного не осталось, но просьба не выполнена.
    let (code, out) = s.run(&["--mode=restore", "--key=ab"]);
    let end = "\n0 restored, 1 failed, 0 unreadable bucket(s) left\n";
    assert!(code == 1 && out.ends_with(end), "{out}");
}

#[test]
fn a_bucket_damaged_everywhere() {
    let s = Stand::new();
    s.damage(&s.file(), "'u2'");
    s.damage(&s.copy(1), "'u2'");
    s.damage(&s.copy(2), "'u2'");
    let (code, out) = s.run(&["--key=b:b"]);
    let damaged = format!("{}, {}", date(1), date(2));
    let want = format!("      NO READABLE SNAPSHOT; present but damaged in: {damaged}\n");
    assert!(code == 1 && out.contains(&want), "{out}");
    let (code, out) = s.run(&["--mode=restore", "--key=ab"]);
    assert_eq!(code, 1);
    let want = "  FAILED ab: filedb: key required, format name:originalname\n";
    assert!(out.contains(want), "{out}");
}

/// Портит страницу файла, где лежат строки таблицы `releases`.
fn damage_file(file: &Path) {
    let root: i64 = {
        let base = Connection::open(file).unwrap();
        base.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        let sql = "SELECT rootpage FROM sqlite_schema WHERE name='releases'";
        base.query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let mut bytes = std::fs::read(file).unwrap();
    let page = 4096 * (usize::try_from(root).unwrap() - 1);
    bytes[page..page + 4096].fill(0xaa);
    std::fs::write(file, bytes).unwrap();
}

#[test]
fn a_damaged_file_is_replaced_with_a_copy() {
    let s = Stand::new();
    damage_file(&s.file());
    let damaged = std::fs::read(s.file()).unwrap();
    damage_file(&s.copy(1));
    let (d1, d2) = (date(1), date(2));
    let (code, out) = s.run(&[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("Data/ulov.db is damaged:\n  "), "{out}");
    assert!(out.contains(&format!("copy of {d1}: ")), "{out}");
    assert!(!out.contains(&format!("copy of {d1}: sound")), "{out}");
    let hint = "Stop ulov and re-run with --mode=restore to put the newest sound copy in place.";
    let end = format!("copy of {d2}: sound\n\n{hint}\n");
    assert!(out.ends_with(&end), "{out}");
    assert_eq!(std::fs::read(s.file()).unwrap(), damaged);

    // За выбранный день целой копии нет: ничего не меняется.
    let (code, out) = s.run(&["--mode=restore", "--date", &d1]);
    assert!(
        code == 1 && out.ends_with("\nFAILED: no sound copy\n"),
        "{out}"
    );
    assert_eq!(std::fs::read(s.file()).unwrap(), damaged);

    let (code, out) = s.run(&["--mode=restore"]);
    assert_eq!(code, 0, "{out}");
    let end =
        format!("\nrestored from the copy of {d2}; the damaged file is Data/ulov.db.damaged\n");
    assert!(out.ends_with(&end), "{out}");
    let aside = s.data().join("ulov.db.damaged");
    assert_eq!(std::fs::read(aside).unwrap(), damaged);
    assert_eq!(s.urls("a:a"), ["u1"]);
    assert_eq!(s.run(&[]).0, 0);
    // Копия — на месте, её взяли не насовсем.
    assert!(s.copy(2).exists());
}

/// Порча, которая чтению пока не мешает: её видит только проверка файла.
#[test]
fn a_file_damage_that_only_the_check_sees() {
    let s = Stand::new();
    // Число свободных страниц в заголовке файла.
    let mut bytes = std::fs::read(s.file()).unwrap();
    bytes[36..40].copy_from_slice(&7_u32.to_be_bytes());
    std::fs::write(s.file(), bytes).unwrap();
    assert_eq!(s.urls("a:a"), ["u1"]);
    let (code, out) = s.run(&[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("Data/ulov.db is damaged:\n  "), "{out}");
}

/// Файл, который не база вовсе, и файл, которого нет.
#[test]
fn no_database_at_all() {
    let s = Stand::new();
    std::fs::write(s.file(), "not a database at all".repeat(1000)).unwrap();
    assert_eq!(s.run(&[]).0, 0);
    std::fs::remove_file(s.file()).unwrap();
    let (code, out) = s.run(&[]);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("Data/ulov.db is damaged:\n  the file is missing\n"),
        "{out}"
    );
    assert_eq!(s.run(&["--mode=restore"]).0, 0);
    assert_eq!(s.urls("a:a"), ["u1", "u3"]);

    // Копий нет: чинить нечем.
    std::fs::remove_dir_all(s.data().join("backup")).unwrap();
    std::fs::write(s.file(), "not a database at all".repeat(1000)).unwrap();
    let (code, out) = s.run(&[]);
    assert!(code == 1 && out.ends_with("\n\nNO SOUND COPY\n"), "{out}");
    std::fs::remove_file(s.file()).unwrap();
    for dir in [s.dir.path(), s.data().as_path()] {
        let (code, out, err) = maintain(dir, &["--mode=restore"]);
        assert_eq!((code, out.as_str()), (2, ""));
        assert!(
            err.starts_with("maintain: no Data/ulov.db here\nRun this from"),
            "{err}"
        );
    }
    // Команда базу не заводит.
    assert!(!s.file().exists());
}

/// База другой версии — не порча: копия на её место не встаёт.
#[test]
fn a_base_of_a_newer_version_is_left_alone() {
    let s = Stand::new();
    sql(&s.file(), "PRAGMA user_version=99");
    let (code, out, err) = maintain(s.dir.path(), &["--mode=restore"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(
        err.starts_with("maintain: database: the file is of version 99"),
        "{err}"
    );
}
