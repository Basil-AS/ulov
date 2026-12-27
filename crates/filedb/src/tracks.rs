//! Дорожки раздач — `DB` из пакета `tracks` jacred-go (`GetByMagnet`, `Put`,
//! `Languages`). Лежат в базе, таблица `tracks`; у прежних версий — файлами
//! `Data/tracks`, их переносит `import/tracks.rs`. Сам анализ (очередь, ffprobe по
//! раздаче) — крейт `ulov-tracks`.

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::db::{Db, or_empty};
use crate::store::DbError;
use crate::{go_decode_struct, gojson};

/// Дорожка — поля `FFStream` из jacred-go. `Serialize` пишет то же, что
/// `json.Marshal` этой структуры: поля по порядку, пустые необязательные
/// опускаются, `index` и три поля кодека есть всегда. Число за указателем
/// опускается, только если его нет: `width: 0` пишется.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FfStream {
    pub index: i64,
    pub codec_name: String,
    pub codec_long_name: String,
    pub codec_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coded_width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coded_height: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sample_fmt: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sample_rate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub channel_layout: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bit_rate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<FfTags>,
}

go_decode_struct!(FfStream, "an ffprobe stream", {
    "index" => index,
    "codec_name" => codec_name,
    "codec_long_name" => codec_long_name,
    "codec_type" => codec_type,
    "width" => width,
    "height" => height,
    "coded_width" => coded_width,
    "coded_height" => coded_height,
    "sample_fmt" => sample_fmt,
    "sample_rate" => sample_rate,
    "channels" => channels,
    "channel_layout" => channel_layout,
    "bit_rate" => bit_rate,
    "tags" => tags,
});

/// Теги дорожки (`FFTags`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FfTags {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(rename = "BPS", skip_serializing_if = "String::is_empty")]
    pub bps: String,
    #[serde(rename = "DURATION", skip_serializing_if = "String::is_empty")]
    pub duration: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
}

go_decode_struct!(FfTags, "ffprobe stream tags", {
    "language" => language,
    "BPS" => bps,
    "DURATION" => duration,
    "title" => title,
});

/// Вывод `ffprobe -show_streams` и содержимое файла `Data/tracks` (`FFProbeModel`).
#[derive(Default)]
struct FfProbeModel {
    streams: Vec<FfStream>,
}

go_decode_struct!(FfProbeModel, "an ffprobe result", {
    "streams" => streams,
});

/// `json.Unmarshal` в `FFProbeModel`: дорожки из вывода ffprobe, из базы
/// или файла `Data/tracks` прежних версий. Дорожек может и не быть — это не ошибка.
pub fn parse_model(body: &[u8]) -> Result<Vec<FfStream>, String> {
    gojson::unmarshal::<FfProbeModel>(body)
        .map(|m| m.streams)
        .map_err(|e| e.to_string())
}

/// `json.Marshal(FFProbeModel{Streams: streams})`.
pub(crate) fn marshal_model(streams: &[FfStream]) -> String {
    #[derive(Serialize)]
    struct Model<'a> {
        streams: &'a [FfStream],
    }
    let text =
        serde_json::to_string(&Model { streams }).expect("в структуре только строки и числа");
    gojson::escape_html(&text)
}

impl FfStream {
    /// Дорожка как значение JSON — для ответов сервера.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("в структуре только строки и числа")
    }
}

impl Db {
    /// Дорожки раздачи по infohash (`GetByInfoHash`).
    pub fn tracks(&self, infohash: &str) -> Option<Vec<FfStream>> {
        or_empty(self.store.tracks(&info_hash(infohash)?))
    }

    /// `GetByMagnet(magnet, types, true)`: для раздачи с плохими типами
    /// (`TheBad`) — ничего. `types` — `None`, если в записи их нет вовсе.
    pub fn tracks_by_magnet(
        &self,
        magnet: &str,
        types: Option<&[String]>,
    ) -> Option<Vec<FfStream>> {
        if types.is_some_and(the_bad) {
            return None;
        }
        self.tracks(&info_hash_from_magnet(magnet)?)
    }

    pub fn has_tracks(&self, infohash: &str) -> bool {
        info_hash(infohash).is_some_and(|hash| or_empty(self.store.has_tracks(&hash)))
    }

    /// У скольких раздач есть дорожки.
    pub fn track_count(&self) -> usize {
        or_empty(self.store.track_count())
    }

    /// Записывает дорожки раздачи (`Put`). Тексты отказов — Go.
    pub fn save_tracks(&self, infohash: &str, streams: &[FfStream]) -> Result<(), SaveTracksError> {
        if streams.is_empty() {
            return Err(SaveTracksError::Empty);
        }
        let infohash = infohash.trim();
        let hash = info_hash(infohash).ok_or(SaveTracksError::InfoHash(infohash.len()))?;
        self.store
            .save_tracks(&hash, marshal_model(streams).as_bytes())
            .map_err(SaveTracksError::Db)?;
        self.note_written();
        Ok(())
    }
}

/// Почему дорожки не записались.
#[derive(Debug)]
pub enum SaveTracksError {
    Empty,
    /// Это не infohash; число — его длина.
    InfoHash(usize),
    Db(DbError),
}

impl fmt::Display for SaveTracksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveTracksError::Empty => f.write_str("empty ffprobe streams"),
            SaveTracksError::InfoHash(len) => write!(f, "invalid infohash length: {len}"),
            SaveTracksError::Db(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SaveTracksError {}

/// Infohash байтами.
pub type InfoHash = [u8; 20];

/// Infohash из 40 шестнадцатеричных знаков в любом регистре.
pub fn info_hash(infohash: &str) -> Option<InfoHash> {
    let (digits, rest) = infohash.as_bytes().as_chunks::<2>();
    let mut hash = [0; 20];
    if digits.len() != hash.len() || !rest.is_empty() {
        return None;
    }
    let digit = |c: u8| char::from(c).to_digit(16);
    for (byte, [high, low]) in hash.iter_mut().zip(digits) {
        *byte = (digit(*high)? << 4 | digit(*low)?) as u8;
    }
    Some(hash)
}

/// Infohash текстом, в нижнем регистре.
pub fn hash_text(infohash: &InfoHash) -> String {
    infohash.iter().map(|b| format!("{b:02x}")).collect()
}

/// `TheBad`: без типов, спорт, ТВ-шоу и документальные сериалы не анализируются.
pub fn the_bad(types: &[String]) -> bool {
    types.is_empty()
        || types.iter().any(|t| {
            matches!(
                crate::gostr::to_lower(t.trim()).as_str(),
                "sport" | "tvshow" | "docuserial"
            )
        })
}

/// Infohash из magnet, а если его нет — `None` ([`parse_info_hash`]).
pub fn info_hash_from_magnet(magnet: &str) -> Option<String> {
    parse_info_hash(magnet).ok()
}

/// `InfoHashFromMagnet`: 40 шестнадцатеричных знаков или 32 знака base32 после
/// `xt=urn:btih:`, в нижнем регистре. Ошибки — тексты Go.
pub fn parse_info_hash(magnet: &str) -> Result<String, &'static str> {
    let magnet = magnet.trim();
    if magnet.is_empty() {
        return Err("empty magnet");
    }
    let (_, rest) = magnet.split_once("xt=urn:btih:").ok_or("btih not found")?;
    let rest = rest.split('&').next().unwrap_or("").trim();
    if rest.len() == 40 && rest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Ok(rest.to_ascii_lowercase());
    }
    if rest.len() == 32
        && let Some(decoded) = base32_decode(&rest.to_ascii_uppercase())
    {
        return Ok(decoded.iter().map(|b| format!("{b:02x}")).collect());
    }
    Err("unsupported btih format")
}

/// Base32 (RFC 4648) без выравнивания `=`.
fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = acc << 5 | u32::from(v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `Languages`: языки записи и языки звуковых дорожек, в нижнем регистре, без
/// повторов, по алфавиту. Пусто — `None` (в Go nil-срез).
pub fn languages(existing: &[String], streams: &[FfStream]) -> Option<Vec<String>> {
    let mut uniq = BTreeSet::new();
    for l in existing {
        let l = crate::gostr::to_lower(l.trim());
        if !l.is_empty() {
            uniq.insert(l);
        }
    }
    for s in streams {
        if s.codec_type != "audio" {
            continue;
        }
        let Some(tags) = &s.tags else { continue };
        let l = crate::gostr::to_lower(tags.language.trim());
        if !l.is_empty() {
            uniq.insert(l);
        }
    }
    (!uniq.is_empty()).then(|| uniq.into_iter().collect())
}
