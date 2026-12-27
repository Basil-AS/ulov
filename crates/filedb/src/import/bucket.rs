//! Чтение бакета старой базы: gzip с одним JSON-объектом `{url: запись}`.
//!
//! Чтение повторяет снисходительность Go: берётся первое JSON-значение, а то,
//! что после него, не проверяется (в том числе контрольная сумма gzip, если
//! JSON уже прочитан). Неверный UTF-8 и одиночные суррогаты `\ud800` в строках
//! заменяются на U+FFFD, как делает `encoding/json`.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::value::Bucket;

/// Читает файл бакета. Верхний `null` читается как пустой бакет.
pub(crate) fn read_bucket_file(path: &Path) -> io::Result<Bucket> {
    let bad = |e: String| io::Error::new(io::ErrorKind::InvalidData, e);
    let raw = fs::read(path)?;
    if !raw.starts_with(&[0x1f, 0x8b]) {
        return Err(bad("not gzip".into()));
    }
    let mut data = Vec::with_capacity(raw.len() * 8);
    let gzip = MultiGzDecoder::new(&raw[..]).read_to_end(&mut data);
    match decode_first_value(&data) {
        Ok(bucket) => Ok(bucket.unwrap_or_default()),
        Err(e) => Err(gzip.err().unwrap_or_else(|| bad(e.to_string()))),
    }
}

/// Первое JSON-значение из байтов; хвост после него не проверяется (как
/// `json.Decoder.Decode`).
fn decode_first_value(data: &[u8]) -> Result<Option<Bucket>, serde_json::Error> {
    let text = String::from_utf8_lossy(data);
    // Go сначала проверяет синтаксис всего значения и только потом типы, поэтому
    // `{"a": "b": "c"}` для него — синтаксическая ошибка (порча файла), а не
    // ошибка типа, на которую serde наткнулся бы раньше.
    IgnoredAny::deserialize(&mut serde_json::Deserializer::from_str(&text))?;
    let typed = |s: &str| Option::<Bucket>::deserialize(&mut serde_json::Deserializer::from_str(s));
    match typed(&text) {
        Err(e) if e.is_syntax() => match replace_lone_surrogates(&text) {
            Some(fixed) => typed(&fixed),
            None => Err(e),
        },
        other => other,
    }
}

/// Заменяет в строках JSON экранированные одиночные суррогаты (`\ud800` без
/// пары) на `\ufffd`, как `encoding/json`. `None`, если заменять нечего.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    fn hex4(b: &[u8]) -> Option<u16> {
        let s = std::str::from_utf8(b.get(..4)?).ok()?;
        u16::from_str_radix(s, 16).ok()
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut in_string = false;
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => {
                if b.get(i + 1) == Some(&b'u')
                    && let Some(cu) = hex4(&b[i + 2..])
                {
                    let paired = (0xD800..0xDC00).contains(&cu)
                        && b.get(i + 6..i + 8) == Some(b"\\u")
                        && hex4(&b[i + 8..]).is_some_and(|lo| (0xDC00..0xE000).contains(&lo));
                    if paired {
                        i += 12;
                        continue;
                    }
                    if (0xD800..0xE000).contains(&cu) {
                        out.push_str(&text[last..i]);
                        out.push_str("\\ufffd");
                        changed = true;
                        i += 6;
                        last = i;
                        continue;
                    }
                }
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[last..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_surrogates_become_replacement_chars() {
        let src = r#"{"a":"x\ud800y\udc00z\ud83d\ude00w\\ud800v\u0041","\ud800":1}"#;
        let fixed = replace_lone_surrogates(src).unwrap();
        assert_eq!(
            fixed,
            r#"{"a":"x\ufffdy\ufffdz\ud83d\ude00w\\ud800v\u0041","\ufffd":1}"#
        );
        assert_eq!(replace_lone_surrogates(r#"{"a":"\ud83d\ude00"}"#), None);
        assert_eq!(replace_lone_surrogates(r#"{"a":"\\ud800"}"#), None);
    }
}
