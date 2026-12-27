//! Бакет, который не читается. В Go на месте его файла стоит каталог, а здесь —
//! запись, тело которой не BLOB: испорченная запись просто пропускалась бы.

use rusqlite::Connection;
use ulov_filedb::{DB_FILE, Db};

fn base(db: &Db) -> Connection {
    Connection::open(db.data_dir().join(DB_FILE)).unwrap()
}

pub fn add(db: &Db, key: &str) {
    let base = base(db);
    base.execute("INSERT INTO names(key, updated) VALUES(?1, 1)", [key])
        .unwrap();
    base.execute(
        "INSERT INTO releases(id, tracker, created, url, body)
         VALUES(last_insert_rowid() << 20, 0, 0, 'broken', 'broken')",
        [],
    )
    .unwrap();
    assert!(db.open_read(key).is_err());
}

/// Убирает такие бакеты: у Go их нет в индексе, и в эталоне — тоже.
#[allow(dead_code)]
pub fn remove(db: &Db) {
    let base = base(db);
    let removed = base
        .execute(
            "DELETE FROM names WHERE id IN
             (SELECT id >> 20 FROM releases WHERE typeof(body) = 'text')",
            [],
        )
        .unwrap();
    assert_eq!(removed, 1);
    base.execute("DELETE FROM releases WHERE typeof(body) = 'text'", [])
        .unwrap();
}
