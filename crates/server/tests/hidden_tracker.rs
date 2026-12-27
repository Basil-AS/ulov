//! Предупреждение о трекере, раздачи которого собирает парсер, но не показывает
//! поиск. Свой файл — потому что журнал у процесса один.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, Method};
use ulov_config::Config;
use ulov_cron::Cron;
use ulov_fetch::flare::{BoxFuture, V1Request, V1Response};
use ulov_fetch::{Fetcher, FlareBackend};
use ulov_filedb::Db;
use ulov_filedb::tracks::TracksDb;
use ulov_server::{Request, Server, VersionInfo};

struct NoFlare;

impl FlareBackend for NoFlare {
    fn request(&self, _req: V1Request, _timeout: Duration) -> BoxFuture<'_, V1Response> {
        Box::pin(async { V1Response::error("no browser in tests") })
    }
    fn recycle<'a>(&'a self, _reason: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

#[derive(Clone, Default)]
struct Journal(Arc<Mutex<Vec<u8>>>);

impl Write for Journal {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Journal {
    /// Строки предупреждений с прошлого раза.
    fn take(&self) -> Vec<String> {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap()))
            .unwrap()
            .lines()
            .filter(|l| l.contains("search does not show"))
            .map(|l| l.split(": ").nth(1).unwrap().to_string())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_tracker_is_reported_once() {
    let journal = Journal::default();
    let writer = journal.clone();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    let mut cfg = Config::defaults();
    // Сайта нет: важно только то, что парсер работал.
    cfg.trackers.anibelka.host = "http://127.0.0.1:1".into();
    cfg.trackers.anibelka.parse_delay = 0;
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(cfg.clone(), dir.path()).unwrap());
    let fetcher = Fetcher::new(cfg.clone(), dir.path(), Arc::new(NoFlare));
    let s = Server::new(
        cfg.clone(),
        db.clone(),
        Arc::new(TracksDb::new(dir.path())),
        VersionInfo {
            version: String::new(),
            git_sha: String::new(),
            git_branch: String::new(),
            build_date: String::new(),
        },
    );
    s.set_cron(Cron::new(cfg.clone(), db, fetcher, dir.path()));
    let run = async |target: &str| {
        let target = format!("http://127.0.0.1{target}");
        let from = Some("127.0.0.1".parse().unwrap());
        let r = Request::from_target(Method::GET, &target, HeaderMap::new(), from).unwrap();
        s.handle(r).await;
        journal.take()
    };
    let parse = "/cron/anibelka/parse";

    assert!(run(parse).await.is_empty());
    let mut listed = cfg.clone();
    listed.sync_trackers = vec!["Rutor".into()];
    s.update_config(listed.clone());
    assert_eq!(run(parse).await, ["anibelka"]);
    assert!(run(parse).await.is_empty());
    // Настройки исправили, потом снова испортили.
    s.update_config(cfg.clone());
    assert!(run(parse).await.is_empty());
    s.update_config(listed);
    assert_eq!(run(parse).await, ["anibelka"]);

    // Отключённый парсер ничего не собирает, и говорить не о чем.
    cfg.disable_trackers = vec!["Bitru".into()];
    s.update_config(cfg);
    assert!(run("/cron/bitru/parse").await.is_empty());
}
