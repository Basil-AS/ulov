//! Нынешняя база: `ulov-filedb`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use serde_json::json;
use ulov_filedb::{Db, GoTime, as_int, as_string, torrent_time};

use crate::{lines, memory, pages, report_search, written};

pub fn open(data: &str) -> Result<Db> {
    let start = Instant::now();
    let db = Db::new(ulov_config::Config::defaults(), data);
    db.rebuild_indexes()?;
    db.rebuild_ordered_cache();
    println!(
        "файлы: открыта за {:.2} с, {}",
        start.elapsed().as_secs_f64(),
        memory()
    );
    Ok(db)
}

pub fn search(data: &str, queries: &str) -> Result<()> {
    let db = open(data)?;
    let (start, mut times, mut found) = (Instant::now(), Vec::new(), BTreeMap::new());
    for q in lines(queries)? {
        let at = Instant::now();
        let mut n = 0;
        for key in db.master_keys_where(|k| k.contains(&q)) {
            n += db
                .open_read(&key)
                .map_or(0, |b| b.values().flatten().count());
        }
        times.push(at.elapsed());
        found.insert(q, n);
    }
    report_search("файлы", start, times, &found);
    Ok(())
}

pub fn write(data: &str, path: &str) -> Result<()> {
    let db = open(data)?;
    let pages = pages(path)?;
    let (start, (io, cpu)) = (Instant::now(), written());
    let mut times = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let at = Instant::now();
        for seen in page {
            let mut draft = db.open_draft(&seen.key)?;
            if let Some(Some(t)) = draft.get_mut(&seen.url) {
                let t = Arc::make_mut(t);
                t.insert("sid".into(), json!(as_int(t.get("sid")) + 1));
            }
            db.save_draft(&seen.key, draft, GoTime::now());
        }
        times.push(at.elapsed());
        // Как на сервере: запись раз в 30 с. Там за это время — около 250 раздач.
        if i % 5 == 4 {
            db.flush_dirty_buckets();
        }
    }
    db.flush_dirty_buckets();
    db.save_changes_to_file()?;
    let (io2, cpu2) = written();
    println!(
        "файлы: {} страниц за {:.1} с, процессор {:.1} с, записано {} МБ, {}",
        pages.len(),
        start.elapsed().as_secs_f64(),
        cpu2 - cpu,
        io2 - io,
        memory()
    );
    Ok(())
}

/// То же, что считает `stats.json`: сколько раздач у трекера и сколько новых за сутки.
pub fn stats(data: &str) -> Result<()> {
    let db = open(data)?;
    let start = Instant::now();
    let day = GoTime::now().unix_seconds() - 24 * 3600;
    let mut out: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for key in db.master_keys_where(|_| true) {
        let Ok(bucket) = db.open_read_no_cache(&key) else {
            continue;
        };
        for t in bucket.values().flatten() {
            let n = out
                .entry(as_string(t.get("trackerName")).into_owned())
                .or_default();
            n.0 += 1;
            n.1 += u64::from(torrent_time(t, "createTime").unix_seconds() >= day);
        }
    }
    println!(
        "файлы: {} трекеров, раздач {}, новых {}, за {:.2} с, {}",
        out.len(),
        out.values().map(|n| n.0).sum::<u64>(),
        out.values().map(|n| n.1).sum::<u64>(),
        start.elapsed().as_secs_f64(),
        memory()
    );
    Ok(())
}
