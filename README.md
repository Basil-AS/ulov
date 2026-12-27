# Ulov

Агрегатор торрентов с 23 трекеров. Собирает раздачи в свою базу и отдаёт их через
Jackett API, Torznab и простой JSON API: для Lampa, Radarr, Sonarr, Prowlarr.

Ulov — порт [jacred-go](https://github.com/trinity-aml/jacred-go) на Rust, а тот — порт
[jacred](https://github.com/jacred-fdb/jacred). Разработка jacred-go остановлена и продолжается здесь. `init.yaml`,
`crontab` и адреса те же, поэтому [перейти с jacred-go](#переход-с-jacred-go) можно заменой бинарника.

Раздачи и их дорожки лежат в одном файле SQLite, `Data/ulov.db`. Базу прежних версий, сотни тысяч файлов в
`Data/fdb` и `Data/tracks`, Ulov [переносит сам](#перенос-старой-базы) при первом запуске.

- [Установка](#установка)
- [Обновление](#обновление)
- [Переход с jacred-go](#переход-с-jacred-go)
- [База](#база)
- [Настройка](#настройка)
- [Подключение клиентов](#подключение-клиентов)
- [Обслуживание](#обслуживание)
- [Чего нет](#чего-нет)
- [Сборка](#сборка)

## Установка

Готовые бинарники — на странице [релизов](https://github.com/trinity-aml/ulov/releases). Установка
не нужна, это один файл.

| Система | amd64 | arm64 | 32-битные |
|---|---|---|---|
| Linux (любой дистрибутив) | `ulov-linux-amd64` | `ulov-linux-arm64` | `ulov-linux-386`, `ulov-linux-arm` (ARMv7) |
| Windows 10 и новее | `ulov-windows-amd64.exe` | `ulov-windows-arm64.exe` | `ulov-windows-386.exe` |
| macOS 11 и новее | `ulov-darwin-amd64` | `ulov-darwin-arm64` | |
| FreeBSD | `ulov-freebsd-amd64` | `ulov-freebsd-arm64` | |

Ulov работает в том каталоге, из которого запущен: там лежат `init.yaml`, `crontab` и `Data/`. Для пробы хватит
запустить файл и открыть `http://127.0.0.1:9117/settings`. `Data/` держите на локальном диске: в сетевой папке
(NFS, SMB) SQLite надёжно не работает.

**Linux, служба systemd:**

```bash
# в каталоге со скачанными файлами
sudo useradd --system --user-group --home-dir /opt/ulov --create-home ulov
sudo install -m 755 ulov-linux-amd64 /opt/ulov/ulov
sudo install -m 755 flaresolverr-linux-amd64 /opt/ulov/flaresolverr-rust
sudo install -o ulov -g ulov -m 600 init.yaml.example /opt/ulov/init.yaml   # впишите логины трекеров
sudo install -o ulov -g ulov -m 644 crontab /opt/ulov/crontab
sudo install -m 644 ulov.service /etc/systemd/system/
sudo systemctl enable --now ulov
curl http://127.0.0.1:9117/health
```

**macOS** не запускает скачанные программы без подписи, пока их не разрешить:
`xattr -d com.apple.quarantine ulov-darwin-arm64 && chmod +x ulov-darwin-arm64`.

**Браузер.** Трекеры за Cloudflare проходятся через браузер, а им управляет отдельная программа —
[flaresolverr-rust](https://github.com/trinity-aml/flaresolverr-rust/releases) (или
[flaresolverr-go](https://github.com/trinity-aml/flaresolverr-go/releases) 1.1.6 и новее). Её бинарник
кладут рядом с Ulov под именем `flaresolverr-rust` или `flaresolverr-go`; запускает и останавливает её
сам Ulov. Другой путь — в переменной `ULOV_FLARESOLVERR`. Браузер (CloakBrowser, около 700 МБ на диске)
Ulov скачивает сам. На сервере без экрана нужен Xvfb и библиотеки Chromium:

```bash
sudo apt install xvfb fonts-liberation libasound2t64 libgbm1 libgtk-3-0t64 libnss3   # Debian 13, Ubuntu 24.04
sudo apt install xvfb fonts-liberation libasound2 libgbm1 libgtk-3-0 libnss3         # Debian 12, Ubuntu 22.04
```

В Windows и macOS экран уже есть, Xvfb там не нужен, но проход Cloudflare там ещё не проверялся. Без этой
программы работает всё, кроме трекеров за Cloudflare.

**Docker.** В образе уже есть и служба браузера, и Xvfb:

```bash
mkdir data && sudo chown 1000 data
docker compose up -d        # compose.yaml; init.yaml, crontab и Data/ — в ./data
docker compose cp ulov:/usr/share/doc/ulov/crontab data/crontab
```

## Обновление

```bash
sudo install -m 755 ulov-linux-amd64 /opt/ulov/ulov
sudo systemctl restart ulov
journalctl -u ulov -f
```

В Docker: `docker compose pull && docker compose up -d`. Прерванный обход продолжится с того же места, когда
подойдёт его время по расписанию.

| С какой версии | Что переносится в `ulov.db` | Можно ли вернуться |
|---|---|---|
| 1.0.x | раздачи и дорожки | да, на старых файлах, но раздач, найденных после обновления, в них не будет |
| 1.1.0 | дорожки | да, на той же базе, пока цел каталог `Data/tracks`; дорожек, собранных после обновления, 1.1.0 не увидит |

Перед обновлением с 1.0.x прочитайте о [переносе старой базы](#перенос-старой-базы): сколько нужно места и что
потом можно удалить.

## Переход с jacred-go

Ниже jacred-go стоит в `/opt/jacred` и работает службой `jacred` от пользователя `jacred`. Каталог, службу и
пользователя можно оставить прежними.

1. Скачайте Ulov и службу браузера, как в [установке](#установка), и проверьте
   [место на диске](#перенос-старой-базы).
2. Остановите старый сервер: `sudo systemctl stop jacred`. Два сервера на одной базе работать не должны,
   а с одной учётной записью — делят её лимиты.
3. Сохраните настройки: `sudo cp -a /opt/jacred/init.yaml /opt/jacred/init.yaml.go`. Базу копировать не нужно:
   её файлы Ulov только читает.
4. Положите бинарники рядом: `sudo install -m 755 ulov-linux-amd64 /opt/jacred/ulov`, так же и `flaresolverr-rust`.
5. Укажите новый бинарник в `ExecStart` (`sudo systemctl edit --full jacred`) и запустите:
   `sudo systemctl start jacred`, затем `journalctl -u jacred -f`. Сначала Ulov перенесёт базу и только потом начнёт
   отвечать.
6. Один раз пересчитайте озвучки старых раздач: `curl http://127.0.0.1:9117/dev/updatedetails`
   (если задан `devkey` — с `?devkey=…`). Сервер при этом работает. Те, кто синхронизируется с вашим сервером,
   скачают изменённые раздачи заново.

`init.yaml`, `crontab`, сохранённые входы и адреса остаются прежними. Чтобы вернуться, верните старый бинарник: он
откроет старые файлы, но раздач, найденных после перехода, в них не будет.

Что заметно изменится:

- Radarr, Sonarr и Prowlarr теперь принимают Ulov как индексатор и находят фильмы и сериалы по номеру
  IMDb, сезону и серии.
- Имена чистые: без сезона, серий и года внутри. У раздачи одна запись в базе, а не новая с каждой серией.
- Озвучки ищутся по словарю, а не подстрокой: «Интерны» больше не дают озвучку «Интер».
- Rudub снова работает: Ulov сам находит рабочее зеркало и записывает его в `init.yaml`. Bitru читается через API
  сайта и собирается целиком.
- Личные ключи учётных записей (toloka, animelayer, lostfilm, korsars) больше не попадают в magnet. Раздачи,
  записанные раньше, сами не исправятся; у korsars ключ уйдёт, когда раздача встретится снова.
- Незнакомый аргумент командной строки — ошибка.
- Если браузер не указан в `init.yaml`, берётся CloakBrowser с окном: другие не проходят проверку rutracker.

## База

Всё лежит в `Data/ulov.db`; рядом SQLite держит свои `ulov.db-wal` и `ulov.db-shm`. База из 2,3 миллиона раздач и
260 тысяч списков дорожек занимает 1,1 ГБ.

**Копии** Ulov делает сам, раз в день, в `Data/backup/`, и хранит три дня. Каждая занимает столько же, сколько база,
так что места нужно на четыре таких файла. Если копируете базу куда-то ещё, берите готовую копию, а не сам
`ulov.db`: на ходу он может скопироваться испорченным.

**Проверка и восстановление:**

```bash
# цела ли база и есть ли её копии
sudo -u ulov sh -c 'cd /opt/ulov && ./ulov maintain'

# восстановить испорченное из копий
sudo systemctl stop ulov
sudo -u ulov sh -c 'cd /opt/ulov && ./ulov maintain --mode=restore'
sudo systemctl start ulov
```

В Docker: `docker compose stop`, затем `docker compose run --rm ulov maintain --mode=restore`.

Чтобы вернуть всю базу к копии определённого дня, перед восстановлением переименуйте `Data/ulov.db` и добавьте
`--date=ДД-ММ-ГГГГ`.

### Перенос старой базы

Нужен один раз: после jacred-go и Ulov 1.0.x — для раздач и дорожек, после Ulov 1.1.0 — только для дорожек.

- **Время.** Ulov переносит базу при первом запуске и до конца переноса не отвечает. База из 2,3 миллиона раздач
  (475 тысяч файлов) занимает от 40 секунд до двух минут, на медленном диске дольше. Если перенос прервать, он
  начнётся заново.
- **Место.** Те же раздачи и дорожки занимали 3,2 ГБ в старых файлах, а новая база — 1,1 ГБ. Но её копии полные, и
  за три дня вместе с ними наберётся 4,4 ГБ. Старые файлы, пока вы их не удалили, занимают своё место сверх этого.
- **Чистка.** После jacred-go и Ulov до 1.0.4 число записей заметно упадёт, например с 2,8 до 2,3 миллиона: через
  пять минут после запуска Ulov исправляет имена и убирает устаревшие копии раздач. Сами раздачи не пропадают.
- **Старые файлы** Ulov не меняет и больше не читает. Удалите их, когда возвращаться уже не нужно, а в `Data/backup/`
  появилась копия за следующий день:

  ```bash
  sudo rm -r /opt/ulov/Data/fdb /opt/ulov/Data/tracks /opt/ulov/Data/masterDb.bz
  ```

  Старые снимки `Data/backup/fdb-…` и `Data/masterDb_….bz` уйдут сами через три дня.

Если вы на время вернулись на jacred-go или Ulov 1.0.x, перед новым переходом удалите `Data/ulov.db`,
`Data/ulov.db-wal` и `Data/ulov.db-shm`: иначе переноса не будет, и раздач, найденных старой версией, вы не увидите.
После возврата на 1.1.0 удалять ничего нельзя: она работает с той же базой.

## Настройка

Все настройки — в `init.yaml`, пояснения — в [`init.yaml.example`](init.yaml.example). Их же можно менять в
браузере: `http://<адрес>:9117/settings`. Файл перечитывается сам.

Адреса `/admin/*`, `/dev/*`, `/cron/*` и `/jsondb/*` отвечают только локальной сети, поэтому извне страницы
настройки и расписания бесполезны. `apikey` закрывает поиск, `devkey` — служебные адреса.

**За обратным прокси (nginx, Caddy, туннель) задайте `devkey`:** Ulov видит адрес прокси, а не клиента, и все
запросы считает локальными. Страницы спросят ключи сами, встроенный планировщик их подставит, а заданиям системного
cron их нужно дописать в адрес: `/cron/rutor/parse?apikey=…&devkey=…`.

**Расписание.** Обходы запускаются только по расписанию из файла [`crontab`](crontab). Включите что-то одно:

- `scheduler: true` в `init.yaml` — задания запускает сам Ulov, править их можно на странице `/schedule`;
- системный cron: `sudo crontab -u ulov /opt/ulov/crontab`.

Время — местное (`TZ`).

Состояние трекеров — на странице `/trackers`, в JSON — `/stats/parsers`. Журнал — в stdout
(`journalctl -u ulov`), подробность задаёт `RUST_LOG`, например `RUST_LOG=debug`.

**Дорожки раздач.** `tracks: true` — Ulov сам узнаёт, какие в раздаче озвучки, языки и субтитры: качает по
BitTorrent в память начало самого большого видеофайла и показывает его `ffprobe`. Найденное хранится в базе. По
умолчанию это выключено. Прежде чем включать, учтите:

- это исходящие соединения с участниками раздач с вашего адреса и 1–40 МБ трафика на раздачу; назад ничего
  не раздаётся;
- видео качается только в оперативную память, не больше 32 МБ, на диск оно не пишется; весь анализ вместе с
  `ffprobe` может занять до 150 МБ;
- раздачи проверяются по одной, и большая старая база может занять недели;
- `ffprobe` берётся из PATH, а если его нет — на Linux скачивается в `Data/bin` (42 МБ), в других системах его
  нужно поставить самому;
- на FreeBSD анализа дорожек нет.

## Подключение клиентов

| Клиент | Адрес |
|---|---|
| Radarr, Sonarr (Torznab) | `http://<адрес>:9117`, путь API `/torznab/api` |
| Prowlarr (Generic Torznab) | `http://<адрес>:9117`, путь API `/torznab/api` |
| Lampa и другие (Jackett) | `http://<адрес>:9117` |
| Свои программы | `http://<адрес>:9117/api/v1.0/torrents?search=…` |

Ключ API — `apikey` из `init.yaml`; если он пуст, подойдёт любой. Один трекер вместо всех —
`/api/v2.0/indexers/<трекер>/results/torznab/api`.

В Radarr выберите в профиле качества язык «Any» или «Russian»: с языком по умолчанию («Original») он
отвергает русские раздачи.

Все адреса и параметры описаны в [документации jacred-go](https://github.com/trinity-aml/jacred-go/blob/main/README.ru.md).

## Обслуживание

- Версия — `./ulov --version` или `/version`, состояние — `/health`.
- Проверка базы, копии и восстановление — в разделе [«База»](#база).
- Настройки и входы сохраняются архивом: страница `/settings` или `GET /admin/backup?credentials=true`. В таком
  архиве — логины и куки. Раздач в нём нет.

## Чего нет

- Парсера viruseproject и адресов `/debug/*` (профилировщик Go).
- Настроек, которые ничего не меняли: `web`, `log` (общий, не у трекера), `memlimit`, `gcpercent`, `tracksdelay`,
  `trackscategory`, `tsuri`, `flaresolverr`, `reqMinute`, `BypassOnLocal`.
- Настроек `evercache` и `fdbPathLevels`: кэш и раскладка файлов новой базе не нужны. Вместо
  `evercache.validHour: 0` теперь `maxreadfile: 0` (искать без предела) и `trackerslist: true` (собирать
  `/trackers.txt`).
- Анализа дорожек на FreeBSD.

Старый `init.yaml` со всеми этими настройками читается, `validHour: 0` тоже понимается по-прежнему. При сохранении
из `/settings` лишние строки пропадут.

## Сборка

Нужны Rust 1.98 или новее, cmake, clang и perl: BoringSSL собирается из исходников.

```bash
cargo build --release               # target/release/ulov — для этой машины
cargo test
./build-all.sh                      # все платформы в dist/, на Linux x86_64
docker build -t ulov .
```

Для `build-all.sh` нужны ещё cargo-zigbuild, zig, nasm и цели Rust (`./build-all.sh --list`). Версии для macOS
собираются на самой macOS, там хватает cargo, cmake и Xcode.

Лицензия — [GPL-3.0](LICENSE).
