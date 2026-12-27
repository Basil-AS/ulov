//! Примеры — с прода, кроме отмеченных.

use serde_json::json;

use super::*;

/// Имя, которое было в базе, и верное; название раздачи для них не нужно.
fn check(types: &[&str], cases: &[(&str, &str)]) {
    for (old, want) in cases {
        let (name, original) = clean("", old, old, types);
        assert_eq!((&*name, &*original), (*want, *want), "{old:?} {types:?}");
        let again = clean("", &name, &original, types);
        assert_eq!(again, (name, original), "второй раз {old:?}");
    }
}

#[test]
fn seasons_and_episodes_in_brackets() {
    let cases = [
        ("Turn of the Tide [01х01-07 из 07]", "Turn of the Tide"),
        ("Nocturne [01x01 из 10]", "Nocturne"),
        ("Dexter [02x01-07 их 10]", "Dexter"),
        ("Show [01-02х01-18 из 20]", "Show"),
        (
            "Garo: Hagane o Tsugu Mono [S01x01-09]",
            "Garo: Hagane o Tsugu Mono",
        ),
        ("One Piece [S02]", "One Piece"),
        ("One Piece [s01-02]", "One Piece"),
        ("One Piece [S01-S02]", "One Piece"),
        ("Show [S01] [01x01-08 из 08]", "Show"),
        ("Matlock [01-16 из 16]", "Matlock"),
        ("Опасный поворот [1-3]", "Опасный поворот"),
        ("Повседневность [00]", "Повседневность"),
        ("Школа [3 серии из 3]", "Школа"),
        ("Мажор [5 сезон: 1-3 серия из 8]", "Мажор"),
        (
            "Animal Planet: В дебрях [ 5 из 5]",
            "Animal Planet: В дебрях",
        ),
        ("DV: Введение [11 выпуск]", "DV: Введение"),
        ("Кістки (Сезон 7)", "Кістки"),
        ("Книга друзів Нацуме (3 cезон)", "Книга друзів Нацуме"),
        (
            "Привілеї багатих дівчат (1-ий сезон)",
            "Привілеї багатих дівчат",
        ),
        ("Величне століття (Сезон 2, серії 1-20)", "Величне століття"),
        ("Chip 'n' Dale (65 серій з 65)", "Chip 'n' Dale"),
        ("Таємна лабораторія (20 епізодів)", "Таємна лабораторія"),
        (
            "Brooklyn Nine-Nine (Season 7, Episodes 1-3)",
            "Brooklyn Nine-Nine",
        ),
        ("Созданный в Бездне [ТВ-2]", "Созданный в Бездне"),
        ("Akagami no Shirayukihime [OVA]", "Akagami no Shirayukihime"),
        ("Охотник х Охотник (фильм первый)", "Охотник х Охотник"),
        ("Маша и медведь [07х01]", "Маша и медведь"),
        ("Show [01-02х01-18]", "Show"),
        ("Digimon Ghost Game [01-43 + Special]", "Digimon Ghost Game"),
        ("Невеста (12 з 24)", "Невеста"),
        ("Невеста [1-5 from 12]", "Невеста"),
        (
            "Shingeki no Kyojin (The Final Season)",
            "Shingeki no Kyojin",
        ),
        ("Клиника [Первый сезон]", "Клиника"),
        ("Senyuu [TV1-TV2]", "Senyuu"),
        ("Naruto Story Cut [144]", "Naruto Story Cut"),
        (
            "Cyberpunk Edgerunners - (Season 02)",
            "Cyberpunk Edgerunners",
        ),
        // Скобка в середине имени, в начале и вплотную.
        ("Дельта [S01] Начало", "Дельта Начало"),
        ("[S01] Дельта", "Дельта"),
        ("[Show][1080p][CHS]", "[Show] [CHS]"),
        // Скобка обрезана вместе с названием.
        ("Show [01x01", "Show"),
        ("Пастка (серії 1-5", "Пастка"),
    ];
    check(&["serial"], &cases);
    // Скобки говорят сами за себя, даже если трекер счёл раздачу фильмом.
    check(&["movie"], &cases);
}

#[test]
fn year_quality_and_voice_in_brackets() {
    check(
        &["serial"],
        &[
            (
                "Дивергент (1 сезон) [+13 серия] [Ultradox] [400p]",
                "Дивергент",
            ),
            ("Битва пикников (7 сезон) [Оригинал]", "Битва пикников"),
            ("Кроличья нора (2026)", "Кроличья нора"),
            ("Дельта (2010-2021)", "Дельта"),
            ("Дельта (2010-)", "Дельта"),
            ("Дельта [WEB-DL 1080p]", "Дельта"),
            ("Дельта (Дубляж)", "Дельта"),
            ("4 Blocks (Сезон 1-3) WEB-DLRip", "4 Blocks"),
            ("Дельта 720р", "Дельта"),
        ],
    );
}

#[test]
fn other_brackets_stay() {
    let names = [
        "Blade Runner [Final Cut]",
        "Evangelion [1.0]",
        "Sudoku [9 x 9]",
        "Берлин (Бумажный дом: Берлин)",
        "Bloodhounds (Sayanggaedeul)",
        "(Не)везучие сёстры",
        "[251105][Seonuiui Gyeongjaeng]",
        // От этих имён не осталось бы ничего.
        "(2008)",
        // Не с прода: число в круглых скобках — не номер серии.
        "Фаренгейт (451)",
    ];
    check(&["serial"], &names.map(|n| (n, n)));
}

#[test]
fn seasons_without_brackets() {
    check(
        &["serial"],
        &[
            ("Доктор Блейк 2 cезон", "Доктор Блейк"),
            ("Переворот 6 сезон", "Переворот"),
            ("Зачарованные 1 - 8 сезон", "Зачарованные"),
            ("Елементарно. 7 сезонів", "Елементарно"),
            ("Легенды и герои 4 сезона", "Легенды и герои"),
            ("Призрак в доспехах 2й сезон", "Призрак в доспехах"),
            ("Кэнган Асура 2 сезон. Часть 2", "Кэнган Асура"),
            ("Доктор Стоун 3 Сезон 2 Часть: Новый мир", "Доктор Стоун"),
            ("Re:Zero. Жизнь 2 сезон - Часть 2", "Re:Zero. Жизнь"),
            ("Фубар 2 сезон ДУБЛЯЖ", "Фубар"),
            ("Голос 12 сезон 02 выпуск от 2024.01.26", "Голос"),
            (
                "Говорящая с призраками 1 сезон 1-22",
                "Говорящая с призраками",
            ),
            ("Клуб 2 Сезон 1-15 Серии из 15", "Клуб"),
            ("Дефективи. Сезон 2", "Дефективи"),
            ("Красный карлик, сезон 4, эпизоды 1-6", "Красный карлик"),
            ("История. Сезон 6. Серия 4", "История"),
            ("Ангел Сезон 1 Серия 1-22", "Ангел"),
            ("Шпионка Сезоны 1 - 5", "Шпионка"),
            ("Spy x Family Season 2", "Spy x Family"),
            ("Spy×Family Season2", "Spy×Family"),
            ("Medaka Box 2st Season", "Medaka Box"),
            ("Kimi ni Todoke 3rd Season", "Kimi ni Todoke"),
            ("Kengan Ashura Season 2 Part 2", "Kengan Ashura"),
            (
                "Kimetsu no Yaiba 3rd Season: Katanakaji",
                "Kimetsu no Yaiba",
            ),
            (
                "WWE Rivalries - Season 1, Episode 5: Hogan",
                "WWE Rivalries",
            ),
            ("Kingdom S5", "Kingdom"),
            ("Saint Seiya S2 Part 2", "Saint Seiya"),
            ("Tokyo Revengers TV-2", "Tokyo Revengers"),
            ("Кулак Севера ТВ-1", "Кулак Севера"),
            ("Days of our Lives S61E019 Thursday", "Days of our Lives"),
            ("Гонка за счастьем: 50-58 серии из 127", "Гонка за счастьем"),
            ("Моя вторая мама. 13 и 14 серии из 200", "Моя вторая мама"),
            ("Сердце Бонивура серия 1", "Сердце Бонивура"),
        ],
    );
}

#[test]
fn season_can_be_a_part_of_the_name() {
    let names = [
        "Open Season 2",
        "Mating Season",
        "Брачный сезон",
        "Сезон охоты 3",
        "Смешарики. Новый сезон",
        "Формула 1. Сезон 2026. Этап 01 из 24. Гран-При",
        "Формула 1 Сезон 1984 ГП Монако",
        "9-1-1",
        "1923",
        "24",
        "AMA Motocross Race Day Live 1080p60 mkv",
        // Одни серии вместо имени: без них не осталось бы ничего.
        "1-5 сезон",
        "Season 2",
    ];
    check(&["serial"], &names.map(|n| (n, n)));
}

/// У фильма номер в конце может быть его частью, но не всякий.
#[test]
fn movies_keep_more() {
    check(
        &["movie"],
        &[
            ("Аста Нильсен. S1", "Аста Нильсен. S1"),
            ("Loving Season 2", "Loving Season 2"),
            ("Хейн 1 сезон", "Хейн"),
            ("One Piece S01E1171 The Heinous", "One Piece"),
            ("Друг мой, Колька!.. HDRip", "Друг мой, Колька!"),
            ("WITCH 576p MuLTi-MMXX", "WITCH"),
            ("Знак качества 2009г. TVRip, UA", "Знак качества 2009г"),
        ],
    );
    // Два типа — уже не фильм.
    check(&["movie", "serial"], &[("Loving Season 2", "Loving")]);
}

#[test]
fn entities_and_spaces() {
    check(
        &["movie"],
        &[
            ("Law &amp; Order", "Law & Order"),
            ("W&#039;z", "W'z"),
            ("Хан Син  1 сезон", "Хан Син"),
            ("Normandy &amp;amp; Brittany", "Normandy & Brittany"),
            ("Беверлі Хілс (Сезони 1-8, 9 (серії 2-10))", "Беверлі Хілс"),
        ],
    );
}

/// (название, имя, оригинал) → (имя, оригинал).
type Case = (
    &'static str,
    (&'static str, &'static str),
    (&'static str, &'static str),
);

fn check_titles(types: &[&str], cases: &[Case]) {
    for (title, (name, original), want) in cases {
        let got = clean(title, name, original, types);
        assert_eq!((&*got.0, &*got.1), *want, "{title}");
        assert_eq!(
            clean(title, &got.0, &got.1, types),
            got,
            "второй раз {title}"
        );
    }
}

#[test]
fn several_names_become_one() {
    check_titles(
        &["anime"],
        &[
            (
                "Детектив Конан / Detective Conan / Meitantei Conan — Серия 5",
                ("Детектив Конан", "Detective Conan / Meitantei Conan"),
                ("Детектив Конан", "Detective Conan"),
            ),
            (
                "Синий экзорцист: За снегом / Синий экзорцист [ТВ-4] / Ao no Exorcist — Серия 1",
                (
                    "Синий экзорцист: За снегом",
                    "Синий экзорцист [ТВ-4] / Ao no Exorcist",
                ),
                ("Синий экзорцист: За снегом", "Ao no Exorcist"),
            ),
            // В ключ иероглифы не попадают: от первого имени осталась бы двойка.
            (
                "赛博朋克 2 / Cyberpunk 2 | knaben",
                ("赛博朋克 2 / Cyberpunk 2", "赛博朋克 2 / Cyberpunk 2"),
                ("Cyberpunk 2", "Cyberpunk 2"),
            ),
            // Оригинал иероглифами и без пары остаётся.
            (
                "Игра Джокера",
                ("Игра Джокера", "ジョーカー"),
                ("Игра Джокера", "ジョーカー"),
            ),
            (
                "[LoliHouse] 超超喜歡你的100個女朋友 / Hyakkano - 28 [WebRip 1080p]",
                (
                    "超超喜歡你的100個女朋友 / Hyakkano",
                    "超超喜歡你的100個女朋友 / Hyakkano",
                ),
                ("Hyakkano", "Hyakkano"),
            ),
            ("", ("- / Дельта", "- / Delta"), ("Дельта", "Delta")),
            // «Серии» вместо оригинала.
            ("Вдова", ("Вдова", "Серии 1-8 из 8"), ("Вдова", "Вдова")),
            ("", ("Вдова", "Серии 1-8 из 8"), ("Вдова", "Вдова")),
            ("Вдова", ("Вдова", ""), ("Вдова", "")),
            ("Ванда/Вижн (2021)", ("Ванда/Вижн", ""), ("Ванда/Вижн", "")),
        ],
    );
}

#[test]
fn names_cut_at_a_slash_are_restored() {
    check_titles(
        &["movie"],
        &[
            (
                "За гранью З/Л/А / V/H/S/Beyond (2024) BDRip | P",
                ("За гранью З", "За гранью З"),
                ("За гранью З/Л/А", "V/H/S/Beyond"),
            ),
            (
                "Рождение/перерождение / Birth/Rebirth (2022) WEB-DL 1080p",
                ("Рождение", "Рождение"),
                ("Рождение/перерождение", "Birth/Rebirth"),
            ),
            (
                "Ванда/Вижн / WandaVision [S01] (2021) WEB-DL 1080p",
                ("Ванда", "Ванда"),
                ("Ванда/Вижн", "WandaVision"),
            ),
            (
                "Первые 9 1/2 недель / The First 9 1/2 Weeks (1998) DVDRip | A, P",
                ("Первые 9 1", "Первые 9 1"),
                ("Первые 9 1/2 недель", "The First 9 1/2 Weeks"),
            ),
            (
                "Ранма 1/2 (2024) ТВ-2 / Ranma 1/2 (2024) TV-2 [12 из 12]",
                ("Ранма 1", "2 (2024) ТВ-2 / Ranma 1/2 (2024) TV-2"),
                ("Ранма 1/2", "Ranma 1/2"),
            ),
            (
                "National Geographic. 24/7 на станции / 24/7 On a Station / 2014 / ПМ",
                ("National Geographic. 24", "National Geographic. 24"),
                ("National Geographic. 24/7 на станции", "24/7 On a Station"),
            ),
            (
                "Любовь онлайн/оффлайн / Wei wei yi xiao / 2016 / ЛД, СТ / HDTVRip",
                ("Любовь онлайн", "Любовь онлайн"),
                ("Любовь онлайн/оффлайн", "Wei wei yi xiao"),
            ),
            (
                "Кубок России 2024/25 (Финал) / 2025 / РУ / HDTVRip",
                ("Кубок России 2024", "Кубок России 2024"),
                ("Кубок России 2024/25", "Кубок России 2024/25"),
            ),
            // Сначала оригинал.
            (
                "Z/X: Ignition / Зет: Зажигание (12 из 12) Complete [720p]",
                ("X: Ignition", "Z"),
                ("Зет: Зажигание", "Z/X: Ignition"),
            ),
            (
                "11/22/63 / 11.22.63 / Сезон: 1 / Серии 1-8 (8) (Кевин Макдональд) [2016]",
                ("11", "11"),
                ("11/22/63", "11/22/63"),
            ),
            (
                "Без обличчя / Face/Off (1997) BDRip-AVC 3xUkr/Eng | Sub Ukr/Eng",
                ("Без обличчя", "Off"),
                ("Без обличчя", "Face/Off"),
            ),
            (
                "9/11 (Мартин Гиги / Martin Guigui) [2017, США, драма, WEB-DL 1080p] MVO",
                ("9", "9"),
                ("9/11", "9/11"),
            ),
            (
                "Голый пистолет 33 1/3 / Naked Gun 33 1/3 (Питер Сигал /Peter Segal) [1994, США]",
                ("Голый пистолет 33 1", "Голый пистолет 33 1"),
                ("Голый пистолет 33 1/3", "Naked Gun 33 1/3"),
            ),
            // Так имена разделяет baibako.
            (
                "Поворотный момент: 9/11 и война /Turning Point: 9/11 and the War /s01e01-05 /WEBRip",
                ("Поворотный момент:", "11 и война"),
                (
                    "Поворотный момент: 9/11 и война",
                    "Turning Point: 9/11 and the War",
                ),
            ),
            // Не с прода: второе русское имя вместо оригинала.
            (
                "Ванда/Вижн / Ванда и Вижн / WandaVision (2021) WEB-DL",
                ("Ванда", "Ванда и Вижн"),
                ("Ванда/Вижн", "WandaVision"),
            ),
            // Порвано одно, второе верное и остаётся.
            (
                "Большой. Плохой. Волк / Волк / Big/Bad/Wolf / 2023 [WEB-DLRip]",
                ("Большой. Плохой. Волк", "Big"),
                ("Большой. Плохой. Волк", "Big/Bad/Wolf"),
            ),
            (
                "Мать/андроид / Мать против / Mother/Android (2021) WEB-DL",
                ("Мать", "Mother Android"),
                ("Мать/андроид", "Mother Android"),
            ),
        ],
    );
}

#[test]
fn a_slash_between_two_names_stays_a_separator() {
    check_titles(
        &["serial"],
        &[
            (
                "Джанет Кинг/Janet King / Сезон: 1 / Серии: 1-8 из 8 (Grant Brown) [2014]",
                ("Джанет Кинг", "Джанет Кинг"),
                ("Джанет Кинг", "Janet King"),
            ),
            (
                "Кунг-фу Панда/Kung Fu Panda/Сезон:1/Серии:1-26 из 26",
                ("Кунг-фу Панда", "Кунг-фу Панда"),
                ("Кунг-фу Панда", "Kung Fu Panda"),
            ),
            (
                "Форсаж 7/ Furious Seven (Джеймс Ван / James Wan) [2015, США, боевик]",
                ("Форсаж 7", "Форсаж 7"),
                ("Форсаж 7", "Furious Seven"),
            ),
            (
                "Guardian Dog/ Цепной пес (2005) [1-22 гл.] [Манга]",
                ("Guardian Dog", "Guardian Dog"),
                ("Цепной пес", "Guardian Dog"),
            ),
            // Дальше сезона имён нет.
            (
                "Клуб/S01E01 (2010) WEBRip",
                ("Клуб", "Клуб"),
                ("Клуб", "Клуб"),
            ),
            // Два русских имени рядом: которое верное, не понять.
            (
                "Похищенные сердца/Потерянные сердца / Lost hearts (Clark) [1973]",
                ("Похищенные сердца", "Похищенные сердца"),
                ("Похищенные сердца", "Похищенные сердца"),
            ),
            (
                "Клуб /O Clube/s01e01-08 /WEBRip XviD",
                ("Клуб", "O Clube"),
                ("Клуб", "O Clube"),
            ),
            (
                "Мертве Листя/Dead Leaves (2004) DVDRip",
                ("Мертве Листя", "Dead Leaves"),
                ("Мертве Листя", "Dead Leaves"),
            ),
        ],
    );
}

#[test]
fn a_wrong_original_is_taken_from_the_title() {
    check_titles(
        &["serial"],
        &[
            (
                "Кістки (Сезон 7) / Bones (Season 7) (2011) WEB-DL 720p Ukr/Eng",
                ("Кістки (Сезон 7)", "Eng"),
                ("Кістки", "Bones"),
            ),
            (
                "Мислити (Сезон 3) / Criminal Minds (Season 3) (2007-2008) DVDRip Ukr / Eng",
                ("Мислити (Сезон 3)", "Eng"),
                ("Мислити", "Criminal Minds"),
            ),
            (
                "Рассвет / Dawn Of The Dead [Расширенная версия / Extended Cut] (1978) BDRip",
                ("Рассвет", "Extended Cut]"),
                ("Рассвет", "Dawn Of The Dead"),
            ),
            (
                "Парад Победы (г. Самара / Волгоград) (2025) WEB-DL",
                ("Парад Победы", "Волгоград)"),
                ("Парад Победы", "Парад Победы"),
            ),
            (
                "Мусорщик / Wasteman (Макмау / McMau) [2025, США, WEB-DLRip] Dub + Original Eng | rutracker",
                (
                    "Мусорщик / Wasteman Dub + Original Eng",
                    "Мусорщик / Wasteman Dub + Original Eng",
                ),
                ("Мусорщик", "Wasteman"),
            ),
            (
                "ATP Madrid / 3-й круг / Медведев - Синнер [2026, WEB-DL]",
                ("ATP Madrid / 3-й круг", "ATP Madrid / 3-й круг"),
                ("ATP Madrid", "ATP Madrid"),
            ),
            // Год в скобках — конец имён, хотя язык стоит дальше.
            (
                "Кіборг. Дилогія / Cyborg. Dilogy (1989, 1993) BDRip / DVDRip Ukr/Eng",
                ("Кіборг. Дилогія", "Eng"),
                ("Кіборг. Дилогія", "Cyborg. Dilogy"),
            ),
            (
                "Тлеющие угли / Kor / 2016 / СТ / DVDRip",
                ("Тлеющие угли", "Kor"),
                ("Тлеющие угли", "Тлеющие угли"),
            ),
            (
                "Рассвет [Расширенная версия / Extended Cut] (1978) BDRip",
                ("Рассвет", "Extended Cut]"),
                ("Рассвет", "Рассвет"),
            ),
            (
                "Огнем и мечом / Ogniem i Mieczem / 1-2 серии из 4 (Ежи Гофман) [1999]",
                ("Огнем и мечом", "1-2 серии из 4"),
                ("Огнем и мечом", "Ogniem i Mieczem"),
            ),
            (
                "20/22 / Серии: 1-4 из 4 (Андрей Симонов) [2024, драма, WEBRip]",
                ("20", "20"),
                ("20/22", "20/22"),
            ),
            (
                "Служба спасения / 9-1-1 / S9E1-17 of 18 (Брэдли Букер) [2025]",
                ("Служба спасения / 9-1-1", "Служба спасения / 9-1-1"),
                ("Служба спасения", "Служба спасения"),
            ),
            (
                "Tour de France 2026 / Men Elite / Stage 1-6 (04.07) [WEB-DL]",
                (
                    "Tour de France / Men Elite / Stage 1-6",
                    "Tour de France / Men Elite / Stage 1-6",
                ),
                ("Tour de France 2026", "Tour de France 2026"),
            ),
            // Имена разные, но в каждом лишнего нет: порвано не название.
            (
                "Исука / Иска / Клест / イスカ 2015 [1080p]",
                ("Исука / Иска / Клест", "イスカ"),
                ("Исука", "イスカ"),
            ),
            (
                "Animals (2026\\Animals (2026) 2160p H265",
                ("Animals (2026\\Animals", "Animals (2026\\Animals"),
                ("Animals", "Animals"),
            ),
            // Смайлик — не скобка: имя то же.
            (
                "Ребята;) (2014)",
                ("Ребята;)", "Ребята;)"),
                ("Ребята;)", "Ребята;)"),
            ),
        ],
    );
}

#[test]
fn sport_is_not_restored() {
    let title = "Кубок России 2024/25 (Финал) / 2025 / РУ";
    let torn = ("Кубок России 2024", "Кубок России 2024");
    check_titles(&["sport"], &[(title, torn, torn)]);
}

#[test]
fn a_record_keeps_its_other_fields() {
    let record = |v: serde_json::Value| match v {
        serde_json::Value::Object(m) => m,
        _ => unreachable!(),
    };
    let mut t = record(json!({
        "title": "Чаки / Chucky [02x01-04 из 08]", "types": ["serial"], "sid": 5,
        "name": "Чаки", "originalname": "Chucky [02x01-04 из 08]",
        "_sn": "чаки", "_so": "chucky02x0104из08",
    }));
    clean_record(&mut t);
    let want = record(json!({
        "title": "Чаки / Chucky [02x01-04 из 08]", "types": ["serial"], "sid": 5,
        "name": "Чаки", "originalname": "Chucky", "_sn": "чаки", "_so": "chucky",
    }));
    assert_eq!(t, want);
    assert!(cleaned(&t).is_none());

    // Без оригинала ищут по имени; лишних полей не появляется.
    let mut t = record(json!({"name": "Тьма (2026)", "_sn": "тьма2026", "_so": "тьма2026"}));
    clean_record(&mut t);
    assert_eq!(
        t,
        record(json!({"name": "Тьма", "_sn": "тьма", "_so": "тьма"}))
    );
    let mut t = record(json!({"name": "Тьма (2026)"}));
    clean_record(&mut t);
    assert_eq!(t, record(json!({"name": "Тьма"})));
}
