//! Имена в эталоне Go → чистые (`ulov_filedb::names`, осознанное отличие): без
//! сезона, серий, года, качества и сущностей HTML, а оригинал — одно имя.
//!
//! Отличия перечислены в `names.json`: трекер → строки `[название раздачи, имя и
//! оригинал у Go, имя и оригинал здесь]`. Список просмотрен по одной строке.

use serde_json::Value;
use ulov_filedb::{name_to_hash, search_name};

/// Переводит разделы `buckets`, `bucketsEnd` (`ключ → адрес → запись`) и `index`
/// (`ключ → время`): от имён зависит и ключ бакета. Строка списка, которая не
/// подошла ни к одной записи, роняет тест: устаревший список не проходит молча.
pub fn translate(tracker: &str, golden: &mut Value) {
    let list: Value = serde_json::from_str(include_str!("names.json")).unwrap();
    let list = list[tracker].as_array().expect("трекера нет в names.json");
    let mut used = vec![false; list.len()];
    for section in ["buckets", "bucketsEnd"] {
        let Some(buckets) = golden.get_mut(section).and_then(Value::as_object_mut) else {
            continue;
        };
        let mut moves = Vec::new();
        for (key, bucket) in std::mem::take(buckets) {
            let Value::Object(bucket) = bucket else {
                unreachable!()
            };
            for (url, mut row) in bucket {
                let is = |r: &Value| {
                    r[0] == row["title"] && r[1] == row["name"] && r[2] == row["originalname"]
                };
                let mut to = key.clone();
                if let Some(i) = list.iter().position(is) {
                    used[i] = true;
                    let (name, original) = (&list[i][3], &list[i][4]);
                    let text = |v: &Value| v.as_str().unwrap().to_owned();
                    to = name_to_hash(&text(name), &text(original));
                    row["name"] = name.clone();
                    row["originalname"] = original.clone();
                    row["_sn"] = search_name(&text(name)).into();
                    row["_so"] = search_name(&text(original)).into();
                    moves.push((key.clone(), to.clone()));
                }
                let bucket = buckets
                    .entry(to)
                    .or_insert_with(|| Value::Object(Default::default()));
                let was = bucket.as_object_mut().unwrap().insert(url, row);
                assert!(was.is_none(), "{tracker}: две записи под одним адресом");
            }
        }
        let left: Vec<String> = buckets.keys().cloned().collect();
        let Some(index) = golden.get_mut("index").and_then(Value::as_object_mut) else {
            continue;
        };
        for (from, to) in &moves {
            // Время ключа — позднейшее из бакетов, которые сошлись.
            let time = index[from].clone();
            let at = index.entry(to.clone()).or_insert_with(|| time.clone());
            if at.as_str() < time.as_str() {
                *at = time;
            }
        }
        index.retain(|key, _| left.contains(key));
    }
    let unused: Vec<_> = list.iter().zip(&used).filter(|(_, used)| !**used).collect();
    assert!(
        unused.is_empty(),
        "{tracker}: лишнее в names.json: {unused:?}"
    );
}
