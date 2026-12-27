//! `ulov maintain` — проверка базы и восстановление из копий дня без сервера; у
//! jacred-go — `cmd/maintain.go`. То же с отдельными бакетами делают
//! `/dev/findcorrupt` и `/dev/restorebucket`; команда нужна, когда сервер не
//! поднимается или испорчен сам файл базы.

use std::io::Write;
use std::path::Path;

use ulov_filedb::{DB_FILE, Db, DbError};

const USAGE: &str = "ulov maintain — offline check and restore of the base (Data/ulov.db)

  ulov maintain [--mode=report|restore] [--date=DD-MM-YYYY] [--key=<key>]

  --mode=report    check the file and every record, print what could restore
                   the damaged ones. Changes nothing. The default.
  --mode=restore   restore every unreadable bucket from a daily copy, or just
                   --key if given. If the file itself is damaged, the newest
                   sound copy takes its place, and the file is kept as
                   Data/ulov.db.damaged.
  --date           restore from a chosen day instead of the newest.
  --key            act on one bucket key (as report prints it).

Run it from the directory that holds init.yaml and Data/, the same place the
server runs from. The server does not have to be stopped for --mode=report.
For --mode=restore, stop it.
";

struct Flags {
    mode: String,
    date: String,
    key: String,
}

/// `flag.FlagSet.Parse` для трёх строковых флагов: `-x`, `--x`, `x=значение` или
/// значение следующим словом; первое слово не флаг и `--` кончают разбор.
/// Ошибка — строка для stderr, у справки она пустая.
fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags {
        mode: "report".into(),
        date: String::new(),
        key: String::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(body) = arg.strip_prefix('-') else {
            break;
        };
        let body = body.strip_prefix('-').unwrap_or(body);
        if body.is_empty() {
            break;
        }
        if body.starts_with(['-', '=']) {
            return Err(format!("bad flag syntax: {arg}\n"));
        }
        let (name, value) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (body, None),
        };
        let slot = match name {
            "mode" => &mut f.mode,
            "date" => &mut f.date,
            "key" => &mut f.key,
            "h" | "help" => return Err(String::new()),
            _ => return Err(format!("flag provided but not defined: -{name}\n")),
        };
        *slot = match value.or_else(|| args.next().cloned()) {
            Some(value) => value,
            None => return Err(format!("flag needs an argument: -{name}\n")),
        };
    }
    Ok(f)
}

/// Выполняет команду в каталоге `dir` (там `init.yaml` и `Data/`) и возвращает
/// код выхода: 0 — всё читается (у отчёта — или есть годные снимки), 1 — что-то
/// осталось испорченным, 2 — неверный вызов.
pub fn run(
    args: &[String],
    dir: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> std::io::Result<i32> {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            write!(err, "{e}{USAGE}")?;
            return Ok(2);
        }
    };
    let restore = match flags.mode.to_lowercase().as_str() {
        "report" => false,
        "restore" => true,
        _ => {
            write!(err, "maintain: unknown mode {:?}\n\n{USAGE}", flags.mode)?;
            return Ok(2);
        }
    };

    let data = dir.join("Data");
    let db = match open_sound(&data) {
        Ok(db) => db,
        Err(Unfit::Missing) => {
            writeln!(
                err,
                "maintain: no Data/ulov.db here
Run this from the directory that holds init.yaml and Data/. The base of an
older version (Data/fdb) is moved when ulov starts."
            )?;
            return Ok(2);
        }
        Err(Unfit::Unavailable(e)) => {
            writeln!(err, "maintain: {e}")?;
            return Ok(1);
        }
        Err(Unfit::Damaged(what)) => {
            return whole_file(&data, &what, restore, &flags.date, out);
        }
    };
    let one = flags.key.trim();
    let keys = if one.is_empty() {
        writeln!(out, "scanning buckets…")?;
        db.unreadable_keys()
    } else {
        vec![one.into()]
    };
    if keys.is_empty() {
        writeln!(out, "clean: no unreadable buckets")?;
        return Ok(0);
    }

    writeln!(out, "{} unreadable bucket(s):", keys.len())?;
    let mut restorable = 0;
    for key in &keys {
        let (good, bad): (Vec<_>, Vec<_>) = db
            .snapshots_for_key(key)
            .into_iter()
            .partition(|c| c.readable);
        let good: Vec<String> = good
            .iter()
            .map(|c| format!("{} ({} records)", c.date, c.records))
            .collect();
        let bad: Vec<String> = bad.into_iter().map(|c| c.date).collect();
        writeln!(out, "  {key}")?;
        if !good.is_empty() {
            restorable += 1;
            writeln!(out, "      restorable from: {}", good.join(", "))?;
            if !bad.is_empty() {
                writeln!(out, "      also damaged in: {}", bad.join(", "))?;
            }
        } else if !bad.is_empty() {
            writeln!(
                out,
                "      NO READABLE SNAPSHOT; present but damaged in: {}",
                bad.join(", ")
            )?;
        } else {
            writeln!(
                out,
                "      NO SNAPSHOT at all; its records come back on the next sweep"
            )?;
        }
    }

    if !restore {
        writeln!(
            out,
            "\n{restorable} of {} have a readable snapshot. Re-run with --mode=restore to use it.",
            keys.len()
        )?;
        return Ok(i32::from(restorable < keys.len()));
    }

    writeln!(out)?;
    let results: Vec<_> = if one.is_empty() {
        db.restore_all_unreadable(&flags.date)
            .into_iter()
            .map(|r| {
                let done = r.restored.then_some((r.restored_from, r.records));
                (r.key, done.ok_or(r.error))
            })
            .collect()
    } else {
        let r = db.restore_bucket_from_snapshot(one, &flags.date);
        vec![(one.to_string(), r.map(|c| (c.date, c.records)))]
    };
    let mut done = 0;
    for (key, result) in &results {
        match result {
            Ok((date, records)) => {
                done += 1;
                writeln!(out, "  restored {key} from {date} ({records} records)")?;
            }
            Err(e) => writeln!(out, "  FAILED {key}: {e}")?,
        }
    }
    let failed = results.len() - done;
    let left = db.unreadable_keys().len();
    writeln!(
        out,
        "\n{done} restored, {failed} failed, {left} unreadable bucket(s) left"
    )?;
    Ok(i32::from(failed > 0 || left > 0))
}

/// Почему с базой нельзя работать.
enum Unfit {
    Missing,
    /// Файл испорчен: что именно.
    Damaged(String),
    /// Нет доступа, другая версия и тому подобное: копии тут не помогут.
    Unavailable(DbError),
}

/// Открывает базу, если файл цел.
fn open_sound(data: &Path) -> Result<Db, Unfit> {
    if !data.join(DB_FILE).exists() {
        // Файла нет, а копии есть — его можно вернуть.
        return Err(match Db::copies(data).is_empty() {
            true => Unfit::Missing,
            false => Unfit::Damaged("the file is missing".into()),
        });
    }
    let checked = Db::open(ulov_config::Config::defaults(), data).and_then(|db| {
        let found = db.check()?;
        Ok((db, found))
    });
    match checked {
        Ok((db, found)) if found.is_empty() => Ok(db),
        Ok((_, found)) => Err(Unfit::Damaged(found.join("\n  "))),
        Err(e) if e.is_damage() => Err(Unfit::Damaged(e.to_string())),
        Err(e) => Err(Unfit::Unavailable(e)),
    }
}

/// Испорчен сам файл: отчёт о копиях дня или самая новая целая на его место.
fn whole_file(
    data: &Path,
    what: &str,
    restore: bool,
    date: &str,
    out: &mut dyn Write,
) -> std::io::Result<i32> {
    writeln!(out, "Data/{DB_FILE} is damaged:\n  {what}")?;
    let copies = Db::copies(data);
    for (day, damage) in &copies {
        let state = damage.as_deref().unwrap_or("sound");
        writeln!(out, "copy of {day}: {state}")?;
    }
    if !restore {
        let sound = copies.iter().any(|(_, damage)| damage.is_none());
        let next = match sound {
            true => {
                "Stop ulov and re-run with --mode=restore to put the newest sound copy in place."
            }
            false => "NO SOUND COPY",
        };
        writeln!(out, "\n{next}")?;
        return Ok(i32::from(!sound));
    }
    match Db::restore_file(data, date) {
        Ok(Some(day)) => {
            writeln!(
                out,
                "\nrestored from the copy of {day}; the damaged file is Data/{DB_FILE}.damaged"
            )?;
            Ok(0)
        }
        Ok(None) => {
            writeln!(out, "\nFAILED: no sound copy")?;
            Ok(1)
        }
        Err(e) => {
            writeln!(out, "\nFAILED: {e}")?;
            Ok(1)
        }
    }
}
