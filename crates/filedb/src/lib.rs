//! База раздач: `Data/ulov.db`, SQLite.
//!
//! Раздачи лежат под ключом `имя:оригинал` ([`name_to_hash`]); всё, что под одним
//! ключом, — бакет ([`Bucket`]). До версии 1.1 база была каталогом файлов, как у
//! jacred-go; [`Db::open`] переносит его сам.
//!
//! Записи — JSON-объекты ([`Torrent`]), а не структура: так сохраняются поля, о
//! которых этот код не знает.

mod backup;
mod db;
mod draft;
mod fdblog;
mod fsutil;
mod fulldetails;
pub mod gojson;
pub mod gostr;
pub mod gotime;
pub mod gourl;
mod import;
mod keys;
mod maintenance;
mod merge;
pub mod names;
mod search;
pub mod seasonfilter;
mod store;
mod tidy;
pub mod tracks;
mod value;
mod voicematch;
mod voices;

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub use db::{Db, KeyGuard, MasterEntry, TorrentInfo};
pub use draft::Draft;
pub use fdblog::FdbLog;
pub use fulldetails::{compute_seasons, compute_size, recompute_voices, update_full_details};
pub use gostr::go_errno_text;
pub use gotime::GoTime;
pub use keys::{Key, bucket_path, md5_hex, name_to_hash, search_name};
pub use maintenance::{BucketRestoreOutcome, SnapshotCandidate};
pub use merge::{MergeResult, find_by_tracker_id, merge_torrent, torrent_id_from_url};
pub use search::{
    IdTitles, JackettResult, QualityRow, Qualitys, SearchParams, TitleKind, TorrentsParams,
};
pub use store::{DbError, FILE as DB_FILE};
pub use tidy::{RULES as TIDY_RULES, Tidied};
pub use value::{
    Bucket, Torrent, as_float, as_int, as_string, as_string_slice, go_float_to_int, torrent_key,
    torrent_time, torrent_time_zoned,
};

// Паника в другом потоке не делает данные под замком негодными: всё, что под
// ними меняется, меняется целиком. Поэтому «отравление» замка не распространяем.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(PoisonError::into_inner)
}
