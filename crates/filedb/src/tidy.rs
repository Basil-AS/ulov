//! Порядок в базе: верные имена у прежних записей и одна копия у каждой раздачи.
//!
//! Ключ бакета строится из имён. Сменилось имя или адрес трекера — раздача
//! записывается заново, а прежняя копия остаётся в базе и в поиске навсегда. У Go и
//! C# так и есть: на проде из 3,4 млн записей устаревшими были около 520 тысяч.
//!
//! Проход идёт в фоне рядом с парсерами. Прерванный записей не теряет, а повторный
//! его заканчивает: прежний бакет меняется, только когда новый уже на диске.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread::ScopedJoinHandle;

use regex::Regex;

use crate::bucket::BucketError;
use crate::db::{Db, FLUSH_THREADS};
use crate::gotime::GoTime;
use crate::index::Key;
use crate::lock;
use crate::merge::torrent_id_from_url;
use crate::names;
use crate::value::{Bucket, Torrent, as_string, torrent_key, torrent_time};

/// Изменённых бакетов в памяти, как у массовых обходов `/dev/*`.
const PORTION: usize = 500;

/// Адреса у него чужие, на каждом хосте свои раздачи.
const SEARCH_ENGINE: &str = "knaben";

/// Потоков на чтение базы.
const SCAN_THREADS: usize = 4;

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

/// Копия раздачи, которая встретилась в базе не раз.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Copy {
    release: u64,
    rank: Rank,
    /// Хеш адреса: сами адреса заняли бы сотни мегабайт.
    url: u64,
    key: Key,
}

/// Перенос записи: адрес и остаётся ли она в своём бакете.
type Move = (String, bool);

impl Db {
    /// Исправляет имена и удаляет устаревшие копии. `None` — остановлен флагом `stop`.
    pub fn tidy(&self, stop: &AtomicBool) -> Option<Tidied> {
        // Сначала отмечаются раздачи, которые встретились дважды: сравнивать все
        // не хватило бы памяти. Перенос записи её адреса не меняет.
        let (seen, twice) = (Bits::new(), Bits::new());
        let hosts = Mutex::new(Hosts::default());
        let found = self.scan(stop, |out: &mut Vec<Key>, key, bucket| {
            // Пустой бакет в индексе — след прерванного прохода.
            let mut wrong = bucket.is_empty();
            for (url, t) in records(bucket) {
                wrong |= names::cleaned(t).is_some();
                lock(&hosts).see(url, t);
                if let Some(release) = release_id(url, t)
                    && seen.set(release)
                {
                    twice.set(release);
                }
            }
            if wrong {
                out.push(key.clone());
            }
        })?;
        drop(seen);
        let hosts = hosts.into_inner().unwrap_or_else(PoisonError::into_inner);
        let mut done = Tidied::default();
        let mut emptied = Vec::new();
        self.rename_records(found, &hosts, stop, &mut done, &mut emptied)?;

        let copies = self.scan(stop, |out: &mut Vec<Copy>, key, bucket| {
            for (url, t) in records(bucket) {
                if let Some(release) = release_id(url, t).filter(|r| twice.get(*r)) {
                    out.push(Copy {
                        release,
                        rank: hosts.rank(url, t),
                        url: hash(url),
                        key: key.clone(),
                    });
                }
            }
        })?;
        drop(twice);
        self.drop_outdated(copies, &hosts, stop, &mut done, &mut emptied)?;
        self.remove_empty_files(&emptied);
        Some(done)
    }

    /// Записи с верными именами — в свои бакеты.
    fn rename_records(
        &self,
        mut keys: Vec<Key>,
        hosts: &Hosts,
        stop: &AtomicBool,
        done: &mut Tidied,
        emptied: &mut Vec<Key>,
    ) -> Option<()> {
        keys.sort_unstable();
        for keys in keys.chunks(PORTION) {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let mut work: Vec<(Key, Vec<Move>)> = Vec::new();
            for key in keys {
                let Ok(bucket) = self.open_read_no_cache(key) else {
                    continue;
                };
                let empty = bucket.is_empty();
                let mut moves = Vec::new();
                for (url, t) in bucket {
                    let Some(mut t) = t.filter(|t| names::cleaned(t).is_some()) else {
                        continue;
                    };
                    names::clean_record(Arc::make_mut(&mut t));
                    let to = torrent_key(&t);
                    let stays = to == **key;
                    if !stays {
                        match self.put_renamed(key, &to, &url, t, hosts) {
                            Ok(outdated) => done.outdated += usize::from(outdated),
                            Err(e) => {
                                tracing::warn!("filedb: rename {key} to {to}: {e}");
                                continue;
                            }
                        }
                    }
                    moves.push((url, stays));
                }
                done.renamed += moves.len();
                if empty || !moves.is_empty() {
                    work.push((key.clone(), moves));
                }
            }
            // Сначала новые бакеты — на диск, и только потом меняются прежние.
            self.flush_dirty_buckets();
            emptied.extend(self.edit(&work, |moves, bucket| {
                for (url, stays) in moves {
                    // Парсер мог успеть записать под этим адресом верное имя.
                    let Some(t) = bucket
                        .get_mut(url)
                        .filter(|t| t.as_ref().is_some_and(|t| names::cleaned(t).is_some()))
                    else {
                        continue;
                    };
                    match t {
                        Some(t) if *stays => names::clean_record(Arc::make_mut(t)),
                        _ => {
                            bucket.remove(url);
                        }
                    }
                }
            }));
        }
        Some(())
    }

    /// Кладёт запись под новым ключом; `true` — под этим адресом там уже лежала
    /// другая копия, и осталась лучшая. Время бакета назад не идёт, но и «сейчас»
    /// не становится: раздача та же, и клиентам `/sync` скачивать её снова незачем.
    fn put_renamed(
        &self,
        from: &str,
        key: &str,
        url: &str,
        t: Arc<Torrent>,
        hosts: &Hosts,
    ) -> Result<bool, BucketError> {
        let (mut bucket, guard) = self.open_read_or_empty_locked(key)?;
        let old = bucket.get(url).cloned().flatten();
        let old = old.map(|old| hosts.rank(url, &old));
        if old.is_some_and(|old| old >= hosts.rank(url, &t)) {
            return Ok(true);
        }
        let mut at = torrent_time(&t, "updateTime");
        if at.is_zero() {
            // У korsars этого поля нет.
            at = self.index_time(from);
        }
        let at = at.min(GoTime::now()).max(self.index_time(key));
        bucket.insert(url.to_owned(), Some(t));
        self.save_bucket_locked(&guard, key, bucket, at);
        Ok(old.is_some())
    }

    /// Удаляет все копии раздачи, кроме лучшей.
    fn drop_outdated(
        &self,
        mut copies: Vec<Copy>,
        hosts: &Hosts,
        stop: &AtomicBool,
        done: &mut Tidied,
        emptied: &mut Vec<Key>,
    ) -> Option<()> {
        copies.sort_unstable();
        let mut outdated: BTreeMap<Key, Vec<(u64, Rank)>> = BTreeMap::new();
        for same in copies.chunk_by(|a, b| a.release == b.release) {
            let Some((best, rest)) = same.split_last() else {
                continue;
            };
            for old in rest {
                outdated
                    .entry(old.key.clone())
                    .or_default()
                    .push((old.url, best.rank));
            }
        }
        drop(copies);
        let work: Vec<_> = outdated.into_iter().collect();
        let removed = AtomicUsize::new(0);
        for work in work.chunks(PORTION) {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            emptied.extend(self.edit(work, |outdated, bucket| {
                let outdated: HashMap<u64, Rank> = outdated.iter().copied().collect();
                let before = bucket.len();
                bucket.retain(|url, t| {
                    let best = outdated.get(&hash(url));
                    // Запись, которую парсер успел обновить, лучше той, что была лучшей.
                    !best
                        .is_some_and(|best| t.as_ref().is_some_and(|t| hosts.rank(url, t) <= *best))
                });
                removed.fetch_add(before - bucket.len(), Ordering::Relaxed);
            }));
        }
        done.outdated += removed.into_inner();
        Some(())
    }

    /// Меняет последние версии бакетов и пишет их на диск; отдаёт ключи опустевших.
    /// Время в индексе прежнее. В несколько потоков: время уходит на `fsync`.
    fn edit<T: Sync>(
        &self,
        work: &[(Key, T)],
        change: impl Fn(&T, &mut Bucket) + Sync,
    ) -> Vec<Key> {
        let part = work.len().div_ceil(FLUSH_THREADS).max(1);
        let edit = |work: &[(Key, T)]| {
            let mut emptied = Vec::new();
            for (key, what) in work {
                let _guard = self.lock_key(key);
                let Ok(mut bucket) = self.open_read_no_cache(key) else {
                    continue;
                };
                change(what, &mut bucket);
                if bucket.is_empty() {
                    emptied.push(key.clone());
                }
                self.save_bucket_internal(key, bucket, self.index_time(key));
            }
            emptied
        };
        let emptied = std::thread::scope(|scope| {
            let threads: Vec<_> = work
                .chunks(part)
                .map(|work| scope.spawn(|| edit(work)))
                .collect();
            join(threads).into_iter().flatten().collect()
        });
        self.flush_dirty_buckets();
        emptied
    }

    /// Удаляет файлы опустевших бакетов — после записи индекса, чтобы в нём не
    /// осталось ключей без файлов.
    fn remove_empty_files(&self, keys: &[Key]) {
        if let Err(e) = self.save_changes_to_file_now() {
            tracing::warn!("filedb: save index: {e}");
            return;
        }
        for key in keys {
            let _guard = self.lock_key(key);
            // Парсер мог успеть записать в него новую раздачу.
            if self.open_read_no_cache(key).is_ok_and(|b| b.is_empty()) {
                let _ = std::fs::remove_file(self.path_db(key));
            }
        }
    }

    /// Читает все бакеты в несколько потоков. Бакет, который не читается,
    /// пропускается. `None` — остановлен.
    fn scan<T: Send>(
        &self,
        stop: &AtomicBool,
        each: impl Fn(&mut Vec<T>, &Key, &Bucket) + Sync,
    ) -> Option<Vec<T>> {
        let keys = self.master_keys_where(|_| true);
        let next = AtomicUsize::new(0);
        let work = || {
            let mut out = Vec::new();
            while let Some(key) = keys.get(next.fetch_add(1, Ordering::Relaxed)) {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(bucket) = self.open_read_no_cache(key) {
                    each(&mut out, key, &bucket);
                }
            }
            out
        };
        let out = std::thread::scope(|scope| {
            join((0..SCAN_THREADS).map(|_| scope.spawn(work)).collect())
        });
        (!stop.load(Ordering::Relaxed)).then(|| out.into_iter().flatten().collect())
    }
}

fn join<T>(threads: Vec<ScopedJoinHandle<'_, T>>) -> Vec<T> {
    threads
        .into_iter()
        .map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
        .collect()
}

fn records(bucket: &Bucket) -> impl Iterator<Item = (&String, &Torrent)> {
    bucket
        .iter()
        .filter_map(|(url, t)| Some((url, t.as_deref()?)))
}

/// Нынешний хост каждого трекера: с него самая новая раздача. У раздачи, записанной
/// под двумя хостами, на прежнем бывает более поздний `createTime`: вместо «сегодня»
/// kinozal пишется время прогона, а дата — это полночь.
#[derive(Default)]
struct Hosts(HashMap<String, (i64, u64)>);

impl Hosts {
    fn see(&mut self, url: &str, t: &Torrent) {
        let created = created(t);
        // Дата из будущего — ошибка сайта.
        if created > GoTime::now().unix_seconds() {
            return;
        }
        let tracker = as_string(t.get("trackerName"));
        match self.0.get_mut(&*tracker) {
            Some(newest) if newest.0 >= created => {}
            Some(newest) => *newest = (created, host(url)),
            None => {
                self.0.insert(tracker.into_owned(), (created, host(url)));
            }
        }
    }

    fn rank(&self, url: &str, t: &Torrent) -> Rank {
        let tracker = as_string(t.get("trackerName"));
        (
            !is_mojibake(&as_string(t.get("title"))),
            !as_string(t.get("magnet")).trim().is_empty(),
            tracker != SEARCH_ENGINE,
            self.0.get(&*tracker).is_some_and(|h| h.1 == host(url)),
            created(t),
            torrent_time(t, "updateTime").unix_seconds(),
        )
    }
}

fn created(t: &Torrent) -> i64 {
    torrent_time(t, "createTime").unix_seconds()
}

fn host(url: &str) -> u64 {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    hash(rest.split('/').next())
}

/// Раздача на трекере: номер, а у трекеров без номера в адресе — адрес без хоста
/// (зеркала меняются). `None` — по адресу раздачу не узнать.
fn release_id(url: &str, t: &Torrent) -> Option<u64> {
    let tracker = as_string(t.get("trackerName"));
    let number = torrent_id_from_url(&tracker, url);
    if number != 0 {
        return Some(hash((&*tracker, number)));
    }
    let (_, rest) = url.split_once("://")?;
    let place = if tracker == SEARCH_ENGINE {
        rest
    } else {
        rest.split_once('/')?.1
    };
    (!tracker.is_empty() && !place.is_empty()).then(|| hash((&*tracker, place)))
}

fn hash(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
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

/// Множество чисел с редкими ложными попаданиями: 16 МиБ при любой базе.
struct Bits(Vec<AtomicU64>);

impl Bits {
    const WORDS: u64 = 1 << 21;

    fn new() -> Bits {
        Bits((0..Self::WORDS).map(|_| AtomicU64::new(0)).collect())
    }

    fn at(&self, n: u64) -> (&AtomicU64, u64) {
        let word = (n >> 6) % Self::WORDS;
        (&self.0[word as usize], 1 << (n & 63))
    }

    /// `true` — число уже было.
    fn set(&self, n: u64) -> bool {
        let (word, bit) = self.at(n);
        word.fetch_or(bit, Ordering::Relaxed) & bit != 0
    }

    fn get(&self, n: u64) -> bool {
        let (word, bit) = self.at(n);
        word.load(Ordering::Relaxed) & bit != 0
    }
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
        let db = Db::new(Config::default(), dir.path());
        let url = "https://kinozal.guru/details.php?id=1";
        let hosts = Hosts::default();
        let mut copies = Vec::new();
        for (key, created) in [
            ("чаки:a", "2026-10-01T00:00:00Z"),
            ("чаки:b", "2026-10-02T00:00:00Z"),
        ] {
            let bucket = record(url, created);
            let t = bucket[url].clone().unwrap();
            copies.push(Copy {
                release: release_id(url, &t).unwrap(),
                rank: hosts.rank(url, &t),
                url: hash(url),
                key: key.into(),
            });
            db.save_bucket(key, bucket, GoTime::now());
        }
        db.save_bucket("чаки:a", record(url, "2026-10-03T00:00:00Z"), GoTime::now());
        let (mut done, mut emptied) = (Tidied::default(), Vec::new());
        db.drop_outdated(
            copies,
            &hosts,
            &AtomicBool::new(false),
            &mut done,
            &mut emptied,
        )
        .unwrap();
        assert_eq!((done, emptied.len()), (Tidied::default(), 0));
        assert!(db.has_key("чаки:a") && db.has_key("чаки:b"));
    }

    /// Опустевший бакет парсер успел занять снова.
    #[test]
    fn a_bucket_filled_meanwhile_stays() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(Config::default(), dir.path());
        let url = "https://kinozal.guru/details.php?id=1";
        db.save_bucket(
            "чаки:чаки",
            record(url, "2026-10-01T00:00:00Z"),
            GoTime::now(),
        );
        db.remove_empty_files(&["чаки:чаки".into()]);
        assert!(db.path_db("чаки:чаки").exists());
    }

    #[test]
    fn a_stopped_pass_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(Config::default(), dir.path());
        let url = "https://kinozal.guru/details.php?id=1";
        let mut bucket = record(url, "2026-10-01T00:00:00Z");
        let t = Arc::make_mut(bucket.get_mut(url).unwrap().as_mut().unwrap());
        t.insert("name".into(), "Чаки [S01]".into());
        let copy = |created| Copy {
            release: 1,
            rank: (true, true, true, true, created, 0),
            url: hash(url),
            key: "чакиs01:чакиs01".into(),
        };
        let copies = vec![copy(i64::MAX), copy(i64::MAX - 1)];
        db.save_bucket("чакиs01:чакиs01", bucket, GoTime::now());
        let (stop, hosts) = (AtomicBool::new(true), Hosts::default());
        let (mut done, mut emptied) = (Tidied::default(), Vec::new());
        let keys = vec!["чакиs01:чакиs01".into()];
        let renamed = db.rename_records(keys, &hosts, &stop, &mut done, &mut emptied);
        let dropped = db.drop_outdated(copies, &hosts, &stop, &mut done, &mut emptied);
        assert_eq!((renamed, dropped, done), (None, None, Tidied::default()));
        assert_eq!(db.open_read("чакиs01:чакиs01").unwrap().len(), 1);
    }

    #[test]
    fn numbers_seen_before() {
        let bits = Bits::new();
        for n in [0, 7, 64, u64::MAX] {
            assert_eq!(
                (bits.get(n), bits.set(n), bits.set(n), bits.get(n)),
                (false, false, true, true)
            );
        }
        assert!(!bits.get(8));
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

    #[test]
    fn a_release_is_known_by_its_number_or_address() {
        let id = |tracker: &str, url: &str| {
            let mut t = Torrent::new();
            t.insert("trackerName".into(), tracker.into());
            release_id(url, &t)
        };
        for (tracker, a, b, same) in [
            (
                "rutor",
                "http://rutor.is/torrent/12/x",
                "https://6tor.org/torrent/12/y",
                true,
            ),
            (
                "rutor",
                "http://rutor.is/torrent/12/x",
                "http://rutor.is/torrent/13/x",
                false,
            ),
            (
                "kinozal",
                "https://kinozal.tv/details.php?id=1",
                "https://kinozal.guru/details.php?id=1",
                true,
            ),
            (
                "kinozal",
                "https://kinozal.tv/details.php?id=1",
                "https://kinozal.tv/details.php?id=2",
                false,
            ),
            ("lostfilm", "https://a/x#1080p", "https://a/x#720p", false),
            ("knaben", "https://a/x", "https://b/x", false),
            ("knaben", "https://a/x", "http://a/x", true),
        ] {
            assert_eq!(id(tracker, a) == id(tracker, b), same, "{tracker} {a} {b}");
            assert!(id(tracker, a).is_some());
        }
        assert_ne!(id("kinozal", "https://a/x"), id("toloka", "https://a/x"));
        for (tracker, url) in [
            ("kinozal", "https://a"),
            ("kinozal", "https://a/"),
            ("kinozal", "a/x"),
            ("", "https://a/x"),
        ] {
            assert_eq!(id(tracker, url), None, "{tracker} {url}");
        }
    }
}
