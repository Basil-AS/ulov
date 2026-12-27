//! Прежняя копия раздачи, которой сменили имя: у Go она остаётся в базе, здесь её
//! удаляет `Db::save_crawled` (осознанное отличие). Поддельный сайт потом возвращает
//! прежнее имя, чего настоящий не делает. Поэтому копия проверяется и возвращается на
//! место, и дальше всё идёт как в эталоне.

use serde_json::{Map, Value};
use ulov_filedb::{Bucket, Db, GoTime};

#[allow(dead_code)]
pub struct Copy {
    key: String,
    bucket: Bucket,
    at: GoTime,
}

/// Копия до того, как раздачу переименовали: единственная под своим именем.
#[allow(dead_code)]
pub fn keep(db: &Db, key: &str) -> Copy {
    let bucket = db.open_read(key).unwrap();
    assert_eq!(bucket.len(), 1, "{key}");
    Copy {
        key: key.into(),
        bucket,
        at: db.master_entries()[key].update_time,
    }
}

#[allow(dead_code)]
impl Copy {
    /// Копия удалена; возвращает её.
    pub fn put_back(self, db: &Db) {
        assert!(!db.has_key(&self.key), "{}", self.key);
        db.save_bucket(&self.key, self.bucket, self.at).unwrap();
    }
}

/// Прибавляет к содержимому базы `other`. Прогон с другим хостом идёт на своей базе:
/// у Go раздача остаётся под обоими адресами, а здесь новый вытеснил бы прежний.
#[allow(dead_code)]
pub fn merge(all: &mut Map<String, Value>, other: Map<String, Value>) {
    for (key, rows) in other {
        let Value::Object(rows) = rows else {
            unreachable!()
        };
        let bucket = all.entry(key).or_insert_with(|| Map::new().into());
        bucket.as_object_mut().unwrap().extend(rows);
    }
}
