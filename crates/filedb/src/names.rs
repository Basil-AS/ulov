//! Чистка имён раздачи: сезон, серии, год и качество в них не нужны.
//!
//! Из имён строится ключ бакета, по ним же ищут точные совпадения Lampa, Radarr и
//! Sonarr. Имя «Чаки [02x01-04 из 08]» никто не ищет, а с каждой новой серией
//! раздача записывалась заново, под новым именем. У Go и C# так и есть.
//!
//! Правило одно на все трекеры: сами названия раздач ([`crate::seasonfilter`]
//! читает сезон из них) не меняются.

use std::sync::LazyLock;

use regex::Regex;

use serde_json::Value;

use crate::keys::search_name;
use crate::value::{Torrent, as_string};

fn re(s: &str) -> Regex {
    Regex::new(s).expect("regex")
}

/// Скобки без вложенных; закрывающей может не быть, если имя обрезано.
static BRACKETS: LazyLock<Regex> =
    LazyLock::new(|| re(r"\s*(?:\[([^\[\]()]*)(?:\]|$)|\(([^\[\]()]*)(?:\)|$))"));

/// Содержимое скобок, которое к имени не относится.
static JUNK: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^\s*(?:",
        // S01, S01-S03, 01x01-09 из 10
        r"S\d{1,2}(?:\s*-\s*S?\d{1,2})?",
        r"|S?\d+(?:-\d+)?[xх]\d.*",
        // 1-12 из 12, 2 часть из 2, 01-43 + Special
        r"|.*\d\D{0,8}(?:из|з|of|from)\s*\d+.*",
        r"|\d+\s*-\s*\d+(?:\s*\+.*)?",
        // 2 сезон, Сезон 1, Серії 1-5, The Final Season
        r"|.*\d.*(?:[сc]езон|season|серi|сері|сери[яийю]|эпизод|епізод|episode|выпуск).*",
        r"|.*(?:сезон|season|серi|сері|сери[яийю]|эпизод|епізод|episode|выпуск).*\d.*",
        r"|(?:перв|втор|трет|четв[её]рт|пят|the\s+final|final|first|second|third)\S*\s+(?:сезон|season)",
        // ТВ-2, TV1-TV2, OVA, Фильм
        r"|(?:ТВ|TV|OVA|ОВА|OAD|ОАД|ONA|SP|Specials?|Спешлы?|Спэшлы?|Спецвыпуск|Фильм|Movie)",
        r"[-\s\d]*(?:(?:ТВ|TV)[-\s\d]*)?",
        r"|фильм\s+(?:перв|втор|трет|четв[её]рт|пят|шест)\S*",
        // 2024, 2010-2021
        r"|(?:19|20)\d\d(?:\s*[-–]\s*(?:(?:19|20)?\d\d)?)?",
        // качество и озвучка
        r"|.*\b(?:\d{3,4}p|WEB-?DL|WEB-?DLRip|BDRip|BDRemux|HDRip|HDTV|HDTVRip|DVDRip|WEBRip)\b.*",
        r"|ПМ|ЛМ|ЛО|Дубляж|Дубляж\s.*|Оригинал|Ultradox",
        r")\s*$"
    ))
});

/// Только цифры: `[00]` — серия, а `(451)` может быть частью имени.
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\d{1,3}\s*$"));

/// Сезон и серии в конце имени без скобок. Число не длиннее двух цифр: «Сезон
/// 2026» у гонок — год.
static SEASON_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^(.*?[^\s.,:;–—-])[\s.,:;–—-]+(?:",
        r"\d{1,2}(?:\s*-\s*\d{1,2})?(?:-?[йяи])?\s*[сc]езон(?:[аиы]|ів|ов)?(?:(?:[.,:]|\s+(?:[-–—]|сери|част|дубляж)).*|\s+\d{1,2}(?:\D.*)?)?",
        r"|сезон[иы]?[\s:]*\d{1,2}(?:\s*-\s*\d{1,2})?(?:[\s.,:].*)?",
        r"|(?:season\s*\d{1,2}|\d{1,2}(?:st|nd|rd|th)\s+season)(?:(?:[.,:]|\s+(?:part|cour)\b).*)?",
        r"|(?:ТВ|TV)\s*-?\s*\d{1,2}",
        r"|S\d{1,2}(?:\s+(?:part|cour)\s*\d+)?",
        r")$"
    ))
});

/// Серии в конце имени без скобок.
static EPISODE_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^(.*?[^\s.,:;–—-])[\s.,:;–—-]+(?:",
        r"\d+(?:\s*(?:-|,|и)\s*\d+)*\s*сери[яийю](?:[\s.,].*)?",
        r"|сери[яи]\s*\d+(?:\b.*)?",
        r")$"
    ))
});

/// Номер серии или сезона, с которым не спутать и имя фильма: «S01E05 …», «2 сезон».
static SURE_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^(.*?[^\s.,:;–—-])[\s.,:;–—-]+(?:",
        r"S\d{1,3}E\d+(?:\b.*)?",
        r"|\d{1,2}(?:\s*-\s*\d{1,2})?\s*сезоны?",
        r")$"
    ))
});

/// Сезон или серии вместо имени: «1-5 сезон», «Season 2», «4 серии из 4».
static ONLY_SEASON: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^\s*(?:\d+(?:\s*-\s*\d+)?\s*(?:сезон|сери[яийю])\S*",
        r"|(?:сезон[иы]?|сери[яи]|season)\s*\d+(?:\s*-\s*\d+)?)(?:\s+(?:из|з|of)\s*\d+)?\s*$"
    ))
});

/// Качество и всё, что после него.
static QUALITY_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^(.*?[^\s.,-])[\s.,-]+(?:\d{3,4}[pр]|WEB-?DL(?:Rip)?|BDRip|BDRemux|HDRip|HDTV(?:Rip)?",
        r"|DVDRip|TVRip|WEBRip|SATRip|IPTVRip)(?:[^\p{L}\d].*)?$"
    ))
});

/// «Open Season 2»: сезон — часть имени.
static SEASON_IS_A_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^open$"));

static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s{2,}"));

/// Чистит имена записи: `name`, `originalname` и их поисковые `_sn` и `_so`.
pub fn clean_record(t: &mut Torrent) {
    let Some((name, original)) = cleaned(t) else {
        return;
    };
    let searched = if original.is_empty() {
        &name
    } else {
        &original
    };
    for (k, v) in [("_sn", search_name(&name)), ("_so", search_name(searched))] {
        if t.contains_key(k) {
            t.insert(k.into(), v.into());
        }
    }
    for (k, v) in [("name", name), ("originalname", original)] {
        if as_string(t.get(k)) != v {
            t.insert(k.into(), v.into());
        }
    }
}

/// Верные имя и оригинальное имя записи; `None` — они такие и есть.
pub fn cleaned(t: &Torrent) -> Option<(String, String)> {
    let text = |k: &str| as_string(t.get(k));
    let types: Vec<&str> = t
        .get("types")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let (name, original) = (text("name"), text("originalname"));
    let new = clean(&text("title"), &name, &original, &types);
    (new.0 != name || new.1 != original).then_some(new)
}

/// Верные имя и оригинальное имя раздачи `title`.
pub fn clean(title: &str, name: &str, original: &str, types: &[&str]) -> (String, String) {
    // «Кубок 2022/23» у спорта не чинится: по таким именам не ищут.
    let whole = (types != ["sport"])
        .then(|| rejoin(title, name, original))
        .flatten();
    let (name, original) = whole.as_ref().map_or((name, original), |(n, o)| (n, o));
    let movie = types == ["movie"];
    // Скобка в скобке, «&amp;amp;»: одного раза мало.
    let (name, original) = strip(name, original, movie);
    strip(&name, &original, movie)
}

/// Имя и оригинальное имя без сезона, серий, года и качества. `movie` — у фильма
/// «Season 2» в конце имени может быть его частью.
///
/// Имя, от которого ничего не осталось бы, не меняется.
fn strip(name: &str, original: &str, movie: bool) -> (String, String) {
    let new_name = one(first_part(name), movie).unwrap_or_else(|| name.to_owned());
    // Оригинал без латиницы и кириллицы (японский, иврит) в ключ не попадает.
    if search_name(original).is_empty() {
        return (new_name, original.to_owned());
    }
    // «1 сезон» вместо оригинала.
    let new_original = one(latin_part(original), movie).unwrap_or_else(|| new_name.clone());
    (new_name, new_original)
}

/// Из имён через « / » — первое.
fn first_part(s: &str) -> &str {
    parts(s).next().unwrap_or(s)
}

/// Из имён через « / » — первое на латинице: оригинал бывает вторым, после ещё
/// одного русского имени.
fn latin_part(s: &str) -> &str {
    parts(s)
        .find(|p| is_latin(p))
        .unwrap_or_else(|| first_part(s))
}

/// Имена через « / », по которым можно искать.
fn parts(s: &str) -> impl Iterator<Item = &str> {
    s.split(" / ").map(str::trim).filter(|p| is_searchable(p))
}

/// Остаётся ли от имени что-то в ключе. От «赛博朋克 2» осталась бы одна двойка.
fn is_searchable(name: &str) -> bool {
    let key = search_name(name);
    !key.is_empty()
        && (key.chars().any(char::is_alphabetic) || !name.chars().any(char::is_alphabetic))
}

/// `None` — от имени ничего не осталось.
fn one(s: &str, movie: bool) -> Option<String> {
    let mut out = BRACKETS
        .replace_all(&htmlize::unescape(s), |c: &regex::Captures<'_>| {
            let square = c.get(1);
            let text = square.or(c.get(2)).map_or("", |m| m.as_str());
            if JUNK.is_match(text) || (square.is_some() && DIGITS.is_match(text)) {
                " ".to_owned()
            } else {
                c[0].to_owned()
            }
        })
        .into_owned();
    if out != s {
        out = SPACES.replace_all(&out, " ").into_owned();
    }
    while let Some(cut) = cut_tail(&out, movie) {
        out = cut;
    }
    if out != s {
        out = out
            .trim_end_matches([':', ';', ',', '-', '–', '—', ' '])
            .to_owned();
    }
    (!search_name(&out).is_empty() && !ONLY_SEASON.is_match(&out)).then_some(out)
}

/// Имя без последнего хвоста; `None` — отрезать нечего.
fn cut_tail(s: &str, movie: bool) -> Option<String> {
    let tails: &[&LazyLock<Regex>] = if movie {
        &[&QUALITY_TAIL, &SURE_TAIL]
    } else {
        &[&QUALITY_TAIL, &SURE_TAIL, &SEASON_TAIL, &EPISODE_TAIL]
    };
    if ONLY_SEASON.is_match(s) {
        return None;
    }
    tails.iter().find_map(|re| {
        let c = re.captures(s)?;
        (!SEASON_IS_A_WORD.is_match(&c[1])).then(|| c[1].to_owned())
    })
}

/// Имена, которые парсер вырезал из названия раздачи не там: по косой черте внутри
/// имени («З/Л/О / V/H/S», «Ранма 1/2») или внутри скобок («Dawn Of The Dead
/// [Расширенная версия / Extended Cut]»), язык дорожки вместо оригинала
/// («Ukr/Eng»), несколько имён разом. Собираются из названия заново; `None` —
/// менять нечего.
fn rejoin(title: &str, name: &str, original: &str) -> Option<(String, String)> {
    let title = htmlize::unescape(title);
    let wrong = |x: &str| is_torn(&title, x) || is_unbalanced(x) || LANGUAGE.is_match(x);
    // «Друзья / Friends / Серии 1-24 из 24»: взяты серии вместо имени.
    let wrong_original = wrong(original) || ONLY_SEASON.is_match(original);
    if !(wrong(name) || wrong_original || (name == original && name.contains(" / "))) {
        return None;
    }
    let parts = title_names(&title);
    let slashes = parts.iter().filter(|p| p.contains('/')).count();
    let mut names: Vec<&str> = Vec::new();
    for part in parts {
        if !part.contains('/') || FRACTION.is_match(part) {
            names.push(part);
        } else if part.split('/').any(is_latin) && part.split('/').any(is_cyrillic) {
            // «Джанет Кинг/Janet King» — два имени.
            names.extend(
                part.split('/')
                    .map(str::trim)
                    .take_while(|p| !NOT_A_NAME.is_match(p)),
            );
        } else if slashes > 1 || SLASH_IN_NAME.is_match(part) {
            names.push(part);
        } else {
            return None;
        }
    }
    names.retain(|p| is_searchable(p));
    let first = *names.first()?;
    // «Ranma 1/2 / Ранма 1/2»: сначала оригинал.
    if let [_, russian, ..] = names[..]
        && !has_cyrillic(first)
        && has_cyrillic(russian)
        && !russian.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some((russian.to_owned(), first.to_owned()));
    }
    let original = if is_latin(original) && !wrong_original && original != name {
        original
    } else {
        names.iter().find(|p| is_latin(p)).unwrap_or(&first)
    };
    Some((first.to_owned(), original.to_owned()))
}

/// Год, сезон, серии: имена в названии кончились.
static NOT_A_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:$|(?:19|20)\d\d\b|сезон|сери[ия]|season|s\d+)"));

/// Язык дорожки.
static LANGUAGE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:eng|ukr|rus|jap|jpn|fre|fra|ger|deu|spa|ita|tur|pol|kor|chi|укр|рус|англ)\.?$")
});

/// «Ранма 1/2», «24/7».
static FRACTION: LazyLock<Regex> = LazyLock::new(|| re(r"\d/\d"));

/// Черта — часть имени: слова по одному, второе со строчной буквы или первое из
/// одной буквы («Z/X: Ignition»).
static SLASH_IN_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[^\s/]+(?:/[^\s/]+)+$|/\p{Ll}|^\p{L}/"));

static YEAR_IN_BRACKETS: LazyLock<Regex> = LazyLock::new(|| re(r"[(\[][^()\[\]]*(?:19|20)\d\d"));

/// Имя `x` в названии стоит вплотную к косой черте: «Ванда/Вижн», «Бегемот/ Behemoth».
fn is_torn(title: &str, x: &str) -> bool {
    !x.is_empty()
        && title.match_indices(x).any(|(i, _)| {
            let (before, after) = (&title[..i], &title[i + x.len()..]);
            let left = before.strip_suffix('/').and_then(|b| b.chars().next_back());
            left.is_some_and(|c| !c.is_whitespace())
                || (after.starts_with('/') && (before.is_empty() || before.ends_with("/ ")))
        })
}

/// Имена из названия: части через « / » вне скобок, без скобок, до года или сезона.
/// У baibako — через « /»: «Ванда/Вижн /WandaVision /s01e01-09».
fn title_names(title: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0_u32, 0);
    for (i, c) in title.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '/' if depth == 0 && title[..i].ends_with(' ') => {
                parts.push(&title[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&title[start..]);
    let mut names = Vec::new();
    for (i, part) in parts.into_iter().enumerate() {
        let name = part.split(['(', '[', '|']).next().unwrap_or(part).trim();
        if NOT_A_NAME.is_match(name) || LANGUAGE.is_match(name) {
            break;
        }
        names.push(name);
        // После года имён уже нет: «… (2010) DVDRip Ukr / Eng».
        if i > 0 && YEAR_IN_BRACKETS.is_match(part) {
            break;
        }
    }
    names
}

/// Скобка закрыта, но не открыта, или наоборот.
fn is_unbalanced(s: &str) -> bool {
    let count = |c: char| s.matches(c).count();
    count('(') != count(')') || count('[') != count(']')
}

fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c))
}

fn has_latin(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_latin(s: &str) -> bool {
    has_latin(s) && !has_cyrillic(s)
}

fn is_cyrillic(s: &str) -> bool {
    has_cyrillic(s) && !has_latin(s)
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
