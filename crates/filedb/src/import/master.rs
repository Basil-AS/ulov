//! Чтение индекса старой базы, `masterDb.bz`: ключ бакета → время обновления и
//! FILETIME.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::gotime::{self, GoTime};

pub(crate) type Master = HashMap<String, Info>;

/// Запись индекса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Info {
    pub update_time: GoTime,
    pub file_time: i64,
}

/// Разбор как у `json.Unmarshal` в структуру Go: имена полей без учёта
/// регистра, неизвестные поля пропускаются, `null` оставляет нулевое значение,
/// время — строгий RFC 3339 (`time.Time.UnmarshalJSON`). Любая ошибка — ошибка
/// всего файла, и индекс пересобирается по бакетам.
impl<'de> Deserialize<'de> for Info {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Info;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with updateTime and fileTime")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Info, A::Error> {
                let mut info = Info {
                    update_time: gotime::ZERO,
                    file_time: 0,
                };
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("updateTime") {
                        if let Some(s) = map.next_value::<Option<String>>()? {
                            info.update_time =
                                gotime::parse_rfc3339_strict(&s).ok_or_else(|| {
                                    de::Error::custom(format!("bad updateTime {s:?}"))
                                })?;
                        }
                    } else if key.eq_ignore_ascii_case("fileTime") {
                        if let Some(ft) = map.next_value::<Option<i64>>()? {
                            info.file_time = ft;
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(info)
            }
        }
        d.deserialize_map(V)
    }
}

/// Читает `masterDb.bz`: gzip с JSON, а если это не gzip — простой JSON (`readMasterDb`).
pub(crate) fn read_master_db(path: &Path) -> io::Result<Master> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 2];
    let n = file.read(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    let decoded = if n == 2 && magic == [0x1f, 0x8b] {
        let reader = BufReader::with_capacity(1 << 16, MultiGzDecoder::new(BufReader::new(file)));
        decode_master(reader)
    } else {
        let reader = BufReader::with_capacity(1 << 16, file);
        decode_master(reader)
    };
    decoded.map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("failed to decode masterDb: {e}"),
        )
    })
}

fn decode_master(reader: impl Read) -> serde_json::Result<Master> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Master;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Master, A::Error> {
            let mut out = Master::new();
            while let Some((key, info)) = map.next_entry::<String, Info>()? {
                out.insert(key, info);
            }
            Ok(out)
        }
    }
    serde_json::Deserializer::from_reader(reader).deserialize_map(V)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Время в индексе — по эталону Go (`time.Time.UnmarshalJSON`).
    #[test]
    fn time_is_read_like_go() {
        let golden = include_str!("../../tests/golden/functions.json");
        let golden: serde_json::Value = serde_json::from_str(golden).unwrap();
        let rows = golden["masterTime"].as_array().unwrap();
        assert!(!rows.is_empty());
        for r in rows {
            let input = r[0].as_str().unwrap();
            let parsed: Result<Info, _> =
                serde_json::from_str(&format!(r#"{{"updateTime":{input}}}"#));
            assert_eq!(parsed.is_ok(), r[1], "{input}");
            if let Ok(info) = parsed {
                let time = gotime::format_rfc3339_nano(info.update_time);
                assert_eq!(time, r[2], "{input}");
            }
        }
    }
}
