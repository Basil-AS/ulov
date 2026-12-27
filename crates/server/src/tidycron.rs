//! Порядок в базе раз в неделю: верные имена и одна копия у каждой раздачи
//! ([`Db::tidy`]). Парсеры пишут верные имена сами; лишнее остаётся от прежних
//! версий, от смены адреса трекера и от `/sync`.
//!
//! Когда проход кончился, помнит `Data/temp/tidy.json`; прерванный начинается
//! заново.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::watch;
use ulov_filedb::gotime::{self, GoTime};
use ulov_filedb::{Db, TIDY_RULES};

/// После запуска — когда загрузка базы и первый пересчёт `stats.json` позади.
const FIRST_CHECK: Duration = Duration::from_secs(300);
const CHECK: Duration = Duration::from_secs(3600);
const PERIOD_SECONDS: i64 = 7 * 24 * 3600;

pub async fn run_tidy_cron(db: Arc<Db>, data_dir: PathBuf, mut stop: watch::Receiver<bool>) {
    let state = data_dir.join("temp").join("tidy.json");
    let mut wait = FIRST_CHECK;
    loop {
        tokio::select! {
            _ = stop.wait_for(|s| *s) => return,
            _ = tokio::time::sleep(wait) => {}
        }
        wait = CHECK;
        if is_due(&state, GoTime::now()) {
            run_once(&db, &state, &mut stop).await;
        }
    }
}

/// Пора ли: правила сменились, прошла неделя или проход ещё не кончался ни разу.
fn is_due(state: &Path, now: GoTime) -> bool {
    let state: Value = std::fs::read(state)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let at = state["at"].as_str().and_then(gotime::parse_rfc3339_strict);
    state["rules"] != TIDY_RULES
        || at.is_none_or(|at| {
            let passed = now.unix_seconds() - at.unix_seconds();
            // Время из будущего — часы шли неверно.
            !(0..PERIOD_SECONDS).contains(&passed)
        })
}

/// Проход целиком; остановка сервера его прерывает.
async fn run_once(db: &Arc<Db>, state: &Path, stop: &mut watch::Receiver<bool>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut work = tokio::task::spawn_blocking({
        let (db, state, cancel) = (db.clone(), state.to_owned(), cancel.clone());
        move || {
            let start = Instant::now();
            let done = match db.tidy(&cancel) {
                Ok(Some(done)) => done,
                Ok(None) => return,
                Err(e) => return tracing::error!("filedb: tidy: {e}"),
            };
            tracing::info!(
                "filedb: {} names corrected, {} outdated copies removed in {:.0?}",
                done.renamed,
                done.outdated,
                start.elapsed()
            );
            let at = gotime::format_rfc3339_nano(GoTime::now());
            let saved = json!({"at": at, "rules": TIDY_RULES}).to_string();
            let _ = std::fs::create_dir_all(state.parent().unwrap_or(Path::new(".")));
            if let Err(e) = std::fs::write(&state, saved) {
                tracing::warn!("filedb: write {}: {e}", state.display());
            }
        }
    });
    let done = tokio::select! {
        done = &mut work => done,
        () = async { let _ = stop.wait_for(|s| *s).await; } => {
            cancel.store(true, Ordering::Relaxed);
            work.await
        }
    };
    if let Err(e) = done {
        tracing::warn!("filedb: tidy: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> GoTime {
        gotime::parse_rfc3339_strict(s).unwrap()
    }

    #[test]
    fn once_a_week_and_after_new_rules() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("tidy.json");
        let now = at("2026-12-27T10:00:00Z");
        assert!(is_due(&state, now), "ни разу");
        let write = |s: Value| std::fs::write(&state, s.to_string()).unwrap();
        for (done, due) in [
            ("2026-12-27T09:00:00Z", false),
            ("2026-12-20T10:00:01Z", false),
            ("2026-12-20T10:00:00Z", true),
            ("2026-12-28T10:00:00Z", true),
            ("вчера", true),
        ] {
            write(json!({"at": done, "rules": TIDY_RULES}));
            assert_eq!(is_due(&state, now), due, "{done}");
        }
        write(json!({"at": "2026-12-27T09:00:00Z", "rules": TIDY_RULES + 1}));
        assert!(is_due(&state, now), "другие правила");
        std::fs::write(&state, "{").unwrap();
        assert!(is_due(&state, now), "файл испорчен");
    }

    /// Остановка сервера ждёт прохода, но прерывает его, и он не считается
    /// сделанным.
    #[test]
    fn a_stopped_pass_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(ulov_config::Config::default(), dir.path()).unwrap());
        let release = json!({"url": "https://rutor.test/1", "title": "Имя", "name": "Имя"});
        let release = std::sync::Arc::new(release.as_object().unwrap().clone());
        let bucket = [("https://rutor.test/1".to_owned(), Some(release))].into();
        db.save_bucket("имя:имя", bucket, GoTime::now()).unwrap();
        let state = dir.path().join("tidy.json");
        // Один поток: проход не начнётся, пока тот занят.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, busy) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || busy.recv());
            let (_tx, mut stop) = watch::channel(true);
            let pass = tokio::spawn({
                let (db, state) = (db.clone(), state.clone());
                async move { run_once(&db, &state, &mut stop).await }
            });
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(!pass.is_finished());
            release.send(()).unwrap();
            busy.await.unwrap().unwrap();
            pass.await.unwrap();
        });
        assert!(!state.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn checked_every_hour() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(ulov_config::Config::default(), dir.path()).unwrap());
        let state = dir.path().join("temp/tidy.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let write = |at: &str| {
            let done = json!({"at": at, "rules": TIDY_RULES}).to_string();
            std::fs::write(&state, &done).unwrap();
            done
        };
        let read = || std::fs::read_to_string(&state).unwrap();
        let (_tx, stop) = watch::channel(false);
        tokio::spawn(run_tidy_cron(db, dir.path().into(), stop));

        // Сделан только что: первая проверка его не повторяет.
        let recent = write(&gotime::format_rfc3339_nano(GoTime::now()));
        tokio::time::sleep(FIRST_CHECK + Duration::from_secs(1)).await;
        assert_eq!(read(), recent);
        let old = write("2020-01-01T00:00:00Z");
        tokio::time::sleep(CHECK - Duration::from_secs(10)).await;
        assert_eq!(read(), old);
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert_ne!(read(), old);
    }

    #[tokio::test]
    async fn a_finished_pass_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(ulov_config::Config::default(), dir.path()).unwrap());
        let Value::Object(t) = json!({
            "url": "https://toloka.to/t1", "trackerName": "toloka", "title": "Чаки / Chucky",
            "name": "Чаки (Сезон 1)", "originalname": "Chucky (Season 1)",
        }) else {
            unreachable!()
        };
        let mut bucket = ulov_filedb::Bucket::new();
        bucket.insert("https://toloka.to/t1".into(), Some(Arc::new(t)));
        db.save_bucket("чакисезон1:chuckyseason1", bucket, GoTime::now())
            .unwrap();

        let state = dir.path().join("temp/tidy.json");
        let (tx, mut stop) = watch::channel(false);
        run_once(&db, &state, &mut stop).await;
        assert!(!is_due(&state, GoTime::now()));
        assert!(db.has_key("чаки:chucky") && !db.has_key("чакисезон1:chuckyseason1"));

        // Остановка сервера заканчивает и ожидание.
        tx.send(true).unwrap();
        run_tidy_cron(db, dir.path().into(), stop).await;
    }
}
