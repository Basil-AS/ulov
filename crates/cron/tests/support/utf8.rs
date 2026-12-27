//! Сайт, который перешёл с CP1251 на UTF-8: слой для поддельного сайта.

use axum::response::{IntoResponse, Response};

pub async fn utf8(r: Response) -> Response {
    let (head, body) = r.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (head, ulov_fetch::decode_cp1251(&body)).into_response()
}

/// Ключи базы, названия раздач и их magnet: одинаковы, в какой бы кодировке ни был
/// сайт.
pub fn titles(db: &ulov_filedb::Db) -> Vec<[String; 3]> {
    let mut out = Vec::new();
    for key in db.master_entries().into_keys() {
        for t in db.open_read(&key).unwrap().values().flatten() {
            let text = |k: &str| t[k].as_str().unwrap().to_owned();
            out.push([key.to_string(), text("title"), text("magnet")]);
        }
    }
    out.sort();
    out
}
