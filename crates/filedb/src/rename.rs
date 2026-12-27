//! Перенос записей, которым парсер раньше давал неверное оригинальное имя.
//!
//! Ключ бакета строится из имён. Если в имя попадал номер серии («Nocturne
//! [01x01-09 из 10]»), с каждой новой серией раздача записывалась в новый бакет,
//! а прежняя копия оставалась в базе и в поиске навсегда.

use std::sync::Arc;

use regex::Regex;

use crate::bucket::BucketError;
use crate::db::Db;
use crate::gotime::GoTime;
use crate::keys::search_name;
use crate::value::{Torrent, as_string, torrent_key, torrent_time};

/// Изменённых бакетов в памяти, как у массовых обходов `/dev/*`.
const PORTION: usize = 500;

/// Как исправить записи одного трекера.
pub struct RenameRule<'a> {
    pub tracker: &'a str,
    /// Отбор по оригинальному имени в ключе (`search_name`): читать всю базу
    /// долго. Должен ловить всё, что меняет `original`.
    pub key: &'a Regex,
    /// Верное оригинальное имя; то же самое — запись не трогается.
    pub original: fn(&str) -> String,
    /// Номер раздачи из адреса; пустой — раздачу узнают только по адресу.
    pub id: fn(&str) -> String,
}

/// Итог [`Db::rename_originals`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Renamed {
    /// Записи, убранные из прежних бакетов.
    pub records: usize,
    /// Из них и из уже лежавших под новым именем — устаревшие копии, которые удалены.
    pub outdated: usize,
}

impl Db {
    /// Переносит записи трекера в бакеты с верным именем. Из копий одной раздачи
    /// остаётся новейшая по `createTime`: `updateTime` меняют и служебные обходы.
    ///
    /// Прежние бакеты меняются, только когда новые уже на диске, поэтому
    /// прерванный перенос записей не теряет, а повторный его заканчивает.
    pub fn rename_originals(&self, rule: &RenameRule<'_>) -> Renamed {
        let mut out = Renamed::default();
        let mut keys = self.master_keys_where(|key| {
            key.split_once(':')
                .is_some_and(|(_, original)| rule.key.is_match(original))
        });
        keys.sort_unstable();
        let mut moved = Vec::new();
        for key in keys {
            let Ok(bucket) = self.open_read_no_cache(&key) else {
                continue;
            };
            let mut urls = Vec::new();
            for (url, t) in &bucket {
                let Some((new_key, t)) = t.as_ref().and_then(|t| renamed(rule, t)) else {
                    continue;
                };
                if new_key == *key {
                    continue;
                }
                match self.put_renamed(rule, &new_key, url, t) {
                    Ok(outdated) => {
                        out.outdated += outdated;
                        urls.push(url.clone());
                    }
                    Err(e) => tracing::warn!("filedb: rename {key} to {new_key}: {e}"),
                }
            }
            if !urls.is_empty() {
                out.records += urls.len();
                moved.push((key, urls));
            }
            if self.dirty_count() >= PORTION {
                self.flush_dirty_buckets();
            }
        }
        if moved.is_empty() {
            return out;
        }
        self.flush_dirty_buckets();
        for (key, urls) in moved {
            let Ok((mut bucket, guard)) = self.open_read_or_empty_locked(&key) else {
                continue;
            };
            bucket.retain(|url, _| !urls.contains(url));
            let at = self.index_time(&key);
            self.save_bucket_locked(&guard, &key, bucket, at);
        }
        out
    }

    /// Кладёт запись под новым ключом и отдаёт, сколько копий раздачи оказалось
    /// лишними. Время бакета назад не идёт, но и «сейчас» не становится: раздача
    /// та же, и клиентам `/sync` скачивать её снова незачем.
    fn put_renamed(
        &self,
        rule: &RenameRule<'_>,
        key: &str,
        url: &str,
        t: Arc<Torrent>,
    ) -> Result<usize, BucketError> {
        let (mut bucket, guard) = self.open_read_or_empty_locked(key)?;
        let id = (rule.id)(url);
        let copies: Vec<String> = bucket
            .iter()
            .filter(|(u, old)| {
                *u == url
                    || (!id.is_empty()
                        && (rule.id)(u) == id
                        && old
                            .as_ref()
                            .is_some_and(|old| as_string(old.get("trackerName")) == rule.tracker))
            })
            .map(|(u, _)| u.clone())
            .collect();
        let newest = copies
            .iter()
            .filter_map(|u| bucket[u].as_deref())
            .all(|old| age(old) < age(&t));
        if !newest {
            return Ok(1);
        }
        for u in &copies {
            bucket.remove(u);
        }
        let at = self.index_time(key).max(torrent_time(&t, "updateTime"));
        bucket.insert(url.to_owned(), Some(t));
        self.save_bucket_locked(&guard, key, bucket, at);
        Ok(copies.len())
    }
}

fn age(t: &Torrent) -> (GoTime, GoTime) {
    (torrent_time(t, "createTime"), torrent_time(t, "updateTime"))
}

/// Запись с верным именем и её ключ; `None` — менять нечего.
fn renamed(rule: &RenameRule<'_>, t: &Arc<Torrent>) -> Option<(String, Arc<Torrent>)> {
    if as_string(t.get("trackerName")) != rule.tracker {
        return None;
    }
    let old = as_string(t.get("originalname"));
    let original = (rule.original)(&old);
    if original == *old {
        return None;
    }
    let mut t = Arc::clone(t);
    let fields = Arc::make_mut(&mut t);
    // Без оригинала, как у парсеров, ищут по имени.
    let searched = if original.is_empty() {
        search_name(&as_string(fields.get("name")))
    } else {
        search_name(&original)
    };
    fields.insert("_so".into(), searched.into());
    fields.insert("originalname".into(), original.into());
    let key = torrent_key(&t);
    (key != ":").then_some((key, t))
}
