//! Замер: база раздач в SQLite против файлов `Data/fdb`. Каждый замер — свой процесс,
//! чтобы память и кэши не смешивались. Команды — в `main`.

mod files;
mod store;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["import", data, db, body] => store::import(data, db, body)?,
        ["check", data, db] => store::check(data, db)?,
        ["sample", db, queries, pages] => store::sample(db, queries, pages)?,
        ["search", "files", data, queries] => files::search(data, queries)?,
        ["search", how, db, queries] => store::search(how, db, queries)?,
        ["write", "files", data, pages] => files::write(data, pages)?,
        ["write", "sqlite", db, pages] => store::write(db, pages)?,
        ["stats", "files", data] => files::stats(data)?,
        ["stats", "sqlite", db] => store::stats(db)?,
        ["busy", db, queries, pages, copy] => store::busy(db, queries, pages, copy)?,
        ["crash-writer", db] => store::crash_writer(db)?,
        ["crash", db, rounds] => store::crash(db, rounds.parse()?)?,
        _ => bail!("неизвестная команда: {args:?}"),
    }
    Ok(())
}

/// Память процесса сейчас и на пике, МБ.
pub fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mb = |name: &str| {
        let line = status.lines().find(|l| l.starts_with(name));
        line.and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    format!("память {} МБ, пик {}", mb("VmRSS"), mb("VmHWM"))
}

/// Записано процессом (мегабайты, уходящие на диск) и время процессора.
pub fn written() -> (u64, f64) {
    let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let bytes = io
        .lines()
        .find_map(|l| l.strip_prefix("write_bytes: ")?.parse::<u64>().ok())
        .unwrap_or(0);
    // SAFETY: структура из нулей годна, указатель на неё верный.
    #[cfg(unix)]
    let cpu = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        s(u.ru_utime) + s(u.ru_stime)
    };
    #[cfg(not(unix))]
    let cpu = 0.0;
    (bytes / 1_000_000, cpu)
}

/// Середина, 95% и наибольшее, в миллисекундах.
pub fn spread(mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    let ms = |i: usize| times[i.min(times.len() - 1)].as_secs_f64() * 1e3;
    format!(
        "середина {:.1} мс, 95% {:.1}, худшее {:.1}",
        ms(times.len() / 2),
        ms(times.len() * 95 / 100),
        ms(times.len())
    )
}

pub fn lines(path: impl AsRef<Path>) -> Result<Vec<String>> {
    Ok(std::fs::read_to_string(path)?
        .lines()
        .map(Into::into)
        .collect())
}

/// Страница парсера: полсотни раздач, у которых поменялись сиды.
pub struct Seen {
    pub key: String,
    pub tracker: String,
    pub url: String,
}

pub fn pages(path: &str) -> Result<Vec<Vec<Seen>>> {
    let all: Vec<Seen> = lines(path)?
        .iter()
        .filter_map(|l| {
            let mut f = l.split('\t').map(str::to_owned);
            Some(Seen {
                key: f.next()?,
                tracker: f.next()?,
                url: f.next()?,
            })
        })
        .collect();
    let mut out = Vec::new();
    let mut rest = all.into_iter().peekable();
    while rest.peek().is_some() {
        out.push(rest.by_ref().take(50).collect());
    }
    Ok(out)
}

/// Итог поиска: сколько раздач нашёл каждый запрос. По нему способы сверяются.
pub fn report_search(
    what: &str,
    start: Instant,
    times: Vec<Duration>,
    found: &BTreeMap<String, usize>,
) {
    println!(
        "{what}: {} запросов, {} раздач, {}, всего {:.1} с, {}",
        times.len(),
        found.values().sum::<usize>(),
        spread(times),
        start.elapsed().as_secs_f64(),
        memory()
    );
}
