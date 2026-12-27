//! `DecodeCP1251` из jacred-go — своя таблица, а не стандартная windows-1251:
//! 0x91–0x94 дают прямые кавычки, а не типографские, 0x98 остаётся U+0098.
//! Совпадение с Go важнее точности: от этого зависят названия раздач в базе.

pub fn decode_cp1251(b: &[u8]) -> String {
    b.iter().map(|&c| map(c)).collect()
}

/// Страница сайта в CP1251. Браузер отдаёт её уже в UTF-8, и Go читал такую страницу
/// тоже как CP1251: на проде так испортились названия 148 тысяч раздач. Русский текст
/// в CP1251 негоден как UTF-8, поэтому спутать их нельзя.
pub fn decode_cp1251_page(b: &[u8]) -> String {
    let text = String::from_utf8_lossy(b);
    let broken = text.matches(char::REPLACEMENT_CHARACTER).count();
    // Сайты режут строки по байтам: оборванная буква ещё не делает страницу CP1251.
    // А в тексте CP1251 пары байтов, годные как UTF-8, почти не встречаются.
    if text.chars().filter(|c| !c.is_ascii()).count() > 2 * broken {
        return text.into_owned();
    }
    decode_cp1251(b)
}

fn map(c: u8) -> char {
    match c {
        0..=0x7F => c as char,
        0xC0..=0xFF => char::from_u32(0x0410 + (c - 0xC0) as u32).unwrap(),
        0xA8 => 'Ё',
        0xB8 => 'ё',
        0xAA => 'Є',
        0xBA => 'є',
        0xAF => 'Ї',
        0xBF => 'ї',
        0xB2 => 'І',
        0xB3 => 'і',
        0xA5 => 'Ґ',
        0xB4 => 'ґ',
        0x96 => '–',
        0x97 => '—',
        0x91 | 0x92 => '\'',
        0x93 | 0x94 => '"',
        0x85 => '…',
        0xA0 => '\u{a0}',
        0x80 => 'Ђ',
        0x81 => 'Ѓ',
        0x82 => '‚',
        0x83 => 'ѓ',
        0x84 => '„',
        0x86 => '†',
        0x87 => '‡',
        0x88 => '€',
        0x89 => '‰',
        0x8A => 'Љ',
        0x8B => '‹',
        0x8C => 'Њ',
        0x8D => 'Ќ',
        0x8E => 'Ћ',
        0x8F => 'Џ',
        0x90 => 'ђ',
        0x95 => '•',
        0x99 => '™',
        0x9A => 'љ',
        0x9B => '›',
        0x9C => 'њ',
        0x9D => 'ќ',
        0x9E => 'ћ',
        0x9F => 'џ',
        0xA1 => 'Ў',
        0xA2 => 'ў',
        0xA3 => 'Ј',
        0xA4 => '¤',
        0xA6 => '¦',
        0xA7 => '§',
        0xA9 => '©',
        0xAB => '«',
        0xAC => '¬',
        0xAD => '\u{ad}',
        0xAE => '®',
        0xB0 => '°',
        0xB1 => '±',
        0xB5 => 'µ',
        0xB6 => '¶',
        0xB7 => '·',
        0xB9 => '№',
        0xBB => '»',
        0xBC => 'ј',
        0xBD => 'Ѕ',
        0xBE => 'ѕ',
        _ => c as char,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn like_go() {
        assert_eq!(
            super::decode_cp1251(b"\xcc\xe0\xf2\xf0\xe8\xf6\xe0 \x93x\x94 \xb9\x98"),
            "Матрица \"x\" №\u{98}"
        );
    }

    #[test]
    fn a_page_in_utf8_stays_as_is() {
        let page = super::decode_cp1251_page;
        assert_eq!(page("Матрица №1".as_bytes()), "Матрица №1");
        assert_eq!(page(b"\xcc\xe0\xf2\xf0\xe8\xf6\xe0"), "Матрица");
        assert_eq!(page(b"Matrix"), "Matrix");
        // Описание обрезано посреди буквы.
        assert_eq!(page(b"\xd0\x9c\xd0\xb0\xd1"), "Ма\u{fffd}");
        // «Рђ» в CP1251 — годная пара байтов UTF-8.
        assert_eq!(page(b"\xd0\x90 \xcc\xe0\xf2"), "Рђ Мат");
    }
}
