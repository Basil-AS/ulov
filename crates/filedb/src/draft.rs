//! Черновик бакета для парсеров.
//!
//! Парсер читает бакет, качает magnet и страницы раздач (секунды и минуты), и
//! только потом сохраняет. Другой парсер за это время мог записать под тот же ключ
//! своё: одно и то же аниме есть на нескольких трекерах, а cron запускает их в одну
//! минуту. Go сохраняет свою копию целиком, и чужая запись пропадает. Осознанное
//! отличие: [`Db::save_draft`] пишет только то, что поменял сам парсер.

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::Db;
use crate::gotime::GoTime;
use crate::store::{Change, DbError};
use crate::value::Bucket;

/// Бакет, каким его прочитал и поправил парсер, и то, каким он был при чтении.
#[derive(Default)]
pub struct Draft {
    base: Bucket,
    bucket: Bucket,
}

impl Deref for Draft {
    type Target = Bucket;

    fn deref(&self) -> &Bucket {
        &self.bucket
    }
}

impl DerefMut for Draft {
    fn deref_mut(&mut self) -> &mut Bucket {
        &mut self.bucket
    }
}

impl Db {
    /// [`Db::open_read`] для парсера, который сохранит бакет позже.
    pub fn open_draft(&self, key: &str) -> Result<Draft, DbError> {
        let base = self.open_read(key)?;
        Ok(Draft {
            bucket: base.clone(),
            base,
        })
    }

    /// Записывает то, что парсер поменял в черновике. Остальные записи ключа —
    /// какими их оставили другие. Одну и ту же запись поменяли оба — остаётся
    /// последняя.
    pub fn save_draft(&self, key: &str, draft: Draft, updated_at: GoTime) -> Result<(), DbError> {
        let Draft { base, mut bucket } = draft;
        let removed: Vec<&str> = base
            .keys()
            .filter(|url| !bucket.contains_key(*url))
            .map(String::as_str)
            .collect();
        bucket.retain(|url, t| base.get(url) != Some(t));
        self.prepare_details(bucket.values_mut().flatten());
        let mut changes: BTreeMap<&str, Change<'_>> = bucket
            .iter()
            .map(|(url, t)| (url.as_str(), Change::Set(t.as_deref())))
            .collect();
        changes.extend(removed.into_iter().map(|url| (url, Change::Remove)));
        let _guard = self.lock_key(key);
        self.save(key, &changes, false, Some(updated_at))
    }

    /// [`Db::save_draft`] для раздач, прочитанных на самом трекере: у новой удаляются
    /// копии под прежним именем и адресом. Клиенту `/sync` это не подходит: старую
    /// копию сервер может прислать и позже новой.
    pub fn save_crawled(&self, key: &str, draft: Draft, updated_at: GoTime) -> Result<(), DbError> {
        let new = draft.bucket.iter().filter_map(|(url, t)| {
            let t = t.as_ref().filter(|_| !draft.base.contains_key(url))?;
            Some((url.clone(), Arc::clone(t)))
        });
        let new: Vec<_> = new.collect();
        self.save_draft(key, draft, updated_at)?;
        for (url, t) in new {
            self.drop_copies(key, &url, &t)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "draft_tests.rs"]
mod tests;
