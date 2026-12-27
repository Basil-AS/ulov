//! Порядок в базе: верные имена у прежних записей и одна копия у каждой раздачи.
//!
//! Ключ бакета строится из имён. Сменилось имя или адрес трекера — раздача
//! записывается заново, а прежняя копия остаётся в базе и в поиске навсегда. У Go и
//! C# так и есть: на проде из 3,4 млн записей устаревшими были около 520 тысяч.
//! Парсеры прежнюю копию убирают сами ([`Db::save_crawled`]), проход нужен базам
//! прежних версий и раздачам, пришедшим через `/sync`.
//!
//! Проход идёт в фоне рядом с парсерами. Прерванный записей не теряет, а повторный
//! его заканчивает: из прежнего бакета запись уходит, только когда уже лежит в новом.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::db::{Db, whole};
use crate::gotime::GoTime;
use crate::keys::Key;
use crate::names;
use crate::store::{Change, DbError};
use crate::value::{Bucket, Torrent, as_string, torrent_key, torrent_time};

/// Адреса у него чужие, на каждом хосте свои раздачи.
const SEARCH_ENGINE: &str = "knaben";

/// Меняется вместе с правилами [`names`]: проход после обновления идёт сразу.
pub const RULES: u32 = 1;

/// Итог [`Db::tidy`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tidied {
    /// Записи, получившие другое имя.
    pub renamed: usize,
    /// Удалённые устаревшие копии.
    pub outdated: usize,
}

/// Какая из копий раздачи лучше: целая (не [`is_mojibake`]), с magnet, от парсера
/// самого трекера, а не поисковика knaben, с нынешнего хоста ([`Hosts`]), новее по
/// `createTime`. `updateTime` — последним: его меняют и служебные обходы.
type Rank = (bool, bool, bool, bool, i64, i64);

/// Копия раздачи: ключ, адрес и запись.
type Copy = (Key, String, Arc<Torrent>);

impl Db {
    /// Исправляет имена и удаляет устаревшие копии. `None` — остановлен флагом `stop`.
    pub fn tidy(&self, stop: &AtomicBool) -> Result<Option<Tidied>, DbError> {
        let hosts = self.hosts()?;
        let mut done = Tidied::default();
        for (entry, bucket) in self.buckets() {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if records(&bucket).any(|(_, t)| names::cleaned(t).is_some()) {
                self.rename_records(&entry.key, &hosts, &mut done)?;
            }
        }
        for release in self.store.copied_releases()? {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            done.outdated += self.drop_outdated(self.store.copies(release)?, &hosts)?;
        }
        Ok(Some(done))
    }

    /// Нынешний хост каждого трекера.
    fn hosts(&self) -> Result<Hosts, DbError> {
        let urls = self.store.newest_urls(GoTime::now().unix_seconds())?;
        Ok(Hosts(urls))
    }

    /// Записи ключа с верными именами — под свои ключи.
    fn rename_records(&self, key: &str, hosts: &Hosts, done: &mut Tidied) -> Result<(), DbError> {
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (url, t) in records(&self.open_read(key)?) {
            if let Some(t) = renamed(t) {
                found.entry(torrent_key(&t)).or_default().push(url.clone());
            }
        }
        for (to, urls) in found {
            let _locks = self.lock_keys(key, &to);
            let stay = to == key;
            let old = self.open_read(key)?;
            let there = if stay {
                Bucket::new()
            } else {
                self.open_read(&to)?
            };
            let (mut put, mut gone) = (Bucket::new(), BTreeMap::new());
            // Время ключа назад не идёт, но и «сейчас» не становится: раздача та же,
            // и клиентам `/sync` скачивать её снова незачем.
            let mut at = self.key_time(&to);
            for url in &urls {
                // Парсер мог успеть записать под этим адресом верное имя.
                let t = old.get(url).and_then(|t| renamed(t.as_deref()?));
                let Some(t) = t.filter(|t| torrent_key(t) == to) else {
                    continue;
                };
                gone.insert(url.as_str(), Change::Remove);
                if let Some(Some(other)) = there.get(url) {
                    done.outdated += 1;
                    if hosts.rank(url, other) >= hosts.rank(url, &t) {
                        continue;
                    }
                }
                if !stay {
                    let mut updated = torrent_time(&t, "updateTime");
                    if updated.is_zero() {
                        // У korsars этого поля нет.
                        updated = self.key_time(key);
                    }
                    at = at.max(updated.min(GoTime::now()));
                }
                put.insert(url.clone(), Some(Arc::new(t)));
            }
            done.renamed += gone.len();
            self.prepare_details(put.values_mut().flatten());
            if !put.is_empty() {
                self.save(&to, &whole(&put), false, Some(at))?;
            }
            if !stay && !gone.is_empty() {
                self.save(key, &gone, false, None)?;
            }
        }
        Ok(())
    }

    /// Раздача записана под `key` и `url`: копии под прежним именем или адресом
    /// удаляются сразу, а не раз в неделю.
    pub(crate) fn drop_copies(&self, key: &str, url: &str, t: &Torrent) -> Result<(), DbError> {
        let tracker = as_string(t.get("trackerName"));
        let Some(release) = self.store.release(&tracker, url)? else {
            return Ok(());
        };
        let copies = self.store.copies(release)?;
        let written = |copy: &Copy| *copy.0 == *key && copy.1 == url;
        // Парсер записал раздачу дважды, и эту копию уже убрали.
        if !copies.iter().any(written) {
            return Ok(());
        }
        for (key, url, _) in copies.iter().filter(|copy| !written(copy)) {
            let _guard = self.lock_key(key);
            let gone = BTreeMap::from([(url.as_str(), Change::Remove)]);
            self.save(key, &gone, false, None)?;
        }
        Ok(())
    }

    /// Удаляет все копии раздачи, кроме лучшей; отдаёт, сколько удалено.
    fn drop_outdated(&self, copies: Vec<Copy>, hosts: &Hosts) -> Result<usize, DbError> {
        let mut ranked: Vec<(Rank, &str, &str)> = copies
            .iter()
            .map(|(key, url, t)| (hosts.rank(url, t), &**key, url.as_str()))
            .collect();
        ranked.sort_unstable();
        let Some(((best, ..), rest)) = ranked.split_last() else {
            return Ok(0);
        };
        let mut removed = 0;
        for (_, key, url) in rest {
            let _guard = self.lock_key(key);
            let now = self.store.record(key, url)?;
            // Запись, которую парсер успел обновить, лучше той, что была лучшей.
            if now.is_some_and(|t| hosts.rank(url, &t) <= *best) {
                let gone = BTreeMap::from([(*url, Change::Remove)]);
                self.save(key, &gone, false, None)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn records(bucket: &Bucket) -> impl Iterator<Item = (&String, &Torrent)> {
    bucket
        .iter()
        .filter_map(|(url, t)| Some((url, t.as_deref()?)))
}

/// Запись с верными именами; `None` — они и так верны.
fn renamed(t: &Torrent) -> Option<Torrent> {
    names::cleaned(t)?;
    let mut t = t.clone();
    names::clean_record(&mut t);
    Some(t)
}

/// Адрес самой новой раздачи каждого трекера: её хост и есть нынешний. У раздачи,
/// записанной под двумя хостами, на прежнем бывает более поздний `createTime`: вместо
/// «сегодня» kinozal пишется время прогона, а дата — это полночь.
#[derive(Default)]
struct Hosts(HashMap<String, String>);

impl Hosts {
    fn rank(&self, url: &str, t: &Torrent) -> Rank {
        let tracker = as_string(t.get("trackerName"));
        (
            !is_mojibake(&as_string(t.get("title"))),
            !as_string(t.get("magnet")).trim().is_empty(),
            tracker != SEARCH_ENGINE,
            self.0
                .get(&*tracker)
                .is_some_and(|new| host(new) == host(url)),
            torrent_time(t, "createTime").unix_seconds(),
            torrent_time(t, "updateTime").unix_seconds(),
        )
    }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default()
}

/// Кириллица в UTF-8, прочитанная как CP1251: «Р¤РёР»СЊРј» вместо «Фильм».
static MOJIBAKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"[РС][\x{80}-\x{bf}\x{400}-\x{40f}\x{450}-\x{45f}\x{490}\x{491}"#,
        r#"\x{2010}-\x{2030}\x{20ac}\x{2116}\x{2122}"'<>]"#
    ))
    .expect("regex")
});

fn is_mojibake(s: &str) -> bool {
    let pairs = MOJIBAKE.find_iter(s).count();
    pairs >= 2 && pairs * 5 >= s.chars().filter(|c| c.is_alphabetic()).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use ulov_config::Config;

    fn record(url: &str, created: &str) -> Bucket {
        let serde_json::Value::Object(t) = json!({
            "url": url, "trackerName": "kinozal", "magnet": "magnet:?xt=1",
            "title": "Чаки", "name": "Чаки", "createTime": created,
        }) else {
            unreachable!()
        };
        Bucket::from([(url.to_owned(), Some(Arc::new(t)))])
    }

    /// Между чтением базы и удалением парсер обновил запись — она и есть лучшая.
    #[test]
    fn a_record_updated_meanwhile_stays() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(Config::default(), dir.path()).unwrap();
        let url = "https://kinozal.guru/details.php?id=1";
        for (key, created) in [
            ("чаки:a", "2026-10-01T00:00:00Z"),
            ("чаки:b", "2026-10-02T00:00:00Z"),
        ] {
            db.save_bucket(key, record(url, created), GoTime::now())
                .unwrap();
        }
        let releases = db.store.copied_releases().unwrap();
        assert_eq!(releases.len(), 1);
        let copies = db.store.copies(releases[0]).unwrap();
        assert_eq!(copies.len(), 2);
        let newer = record(url, "2026-10-03T00:00:00Z");
        db.save_bucket("чаки:a", newer, GoTime::now()).unwrap();
        assert_eq!(db.drop_outdated(copies, &Hosts::default()).unwrap(), 0);
        assert!(db.has_key("чаки:a") && db.has_key("чаки:b"));
    }

    #[test]
    fn a_stopped_pass_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(Config::default(), dir.path()).unwrap();
        let url = "https://kinozal.guru/details.php?id=1";
        for key in ["чакиs01:чакиs01", "другое:имя"] {
            let mut bucket = record(url, "2026-10-01T00:00:00Z");
            let t = Arc::make_mut(bucket.get_mut(url).unwrap().as_mut().unwrap());
            t.insert("name".into(), "Чаки [S01]".into());
            db.save_bucket(key, bucket, GoTime::now()).unwrap();
        }
        assert_eq!(db.tidy(&AtomicBool::new(true)).unwrap(), None);
        assert_eq!(db.key_count(), 2);
        assert_eq!(db.open_read("чакиs01:чакиs01").unwrap().len(), 1);
    }

    #[test]
    fn mojibake() {
        for bad in [
            "Р¤РёР»СЊРј",
            "Р\u{a0}СѓСЃР°Р»РєР° / Mermaid",
            "РўСЊРјР° (2026) WEB-DL 1080p",
        ] {
            assert!(is_mojibake(bad), "{bad}");
        }
        for good in [
            "",
            "Фильм",
            "СССР",
            "РЖД",
            "Р. С. Иванов",
            "Матч команд \"С\" и \"Р\" на Кубок города",
            "The Office",
            "Русалка",
        ] {
            assert!(!is_mojibake(good), "{good}");
        }
    }
}
