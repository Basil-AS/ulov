#!/usr/bin/env bash
# Запускает бинарник на пустом каталоге и проверяет ответы. Работает и в Git Bash
# на Windows. Сеть не нужна.
# Вызов: .github/smoke-binary.sh БИНАРНИК
set -euo pipefail
binary=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
old_base=$(cd "$(dirname "$0")" && pwd)/../crates/filedb/tests/golden/fdb
dir=$(mktemp -d)
cd "$dir"
# База прежних версий: при первом запуске она переносится в ulov.db.
mkdir Data
cp -r "$old_base" Data/fdb
mkdir -p Data/tracks/01/2
echo '{"streams": [{"index": 0, "codec_type": "video"}]}' > Data/tracks/01/2/3456789abcdef0123456789abcdef01234567
"$binary" --version
"$binary" > server.log 2>&1 &
pid=$!
finish() {
    status=$?
    kill "$pid" 2> /dev/null || true
    [[ $status == 0 ]] || cat server.log
    exit "$status"
}
trap finish EXIT

for _ in $(seq 60); do
    if curl -fsS http://127.0.0.1:9117/health 2> /dev/null; then break; fi
    sleep 1
done
echo
curl -fsS http://127.0.0.1:9117/version
echo
curl -fsS 'http://127.0.0.1:9117/torznab/api?t=caps' | grep '<searching>' > /dev/null
curl -fsS http://127.0.0.1:9117/settings | grep -i '<html' > /dev/null
curl -fsS http://127.0.0.1:9117/admin/config | grep '"listenport": 9117' > /dev/null
# Запись базы, настроек и расписания: здесь у каждой системы свои файлы.
curl -fsS http://127.0.0.1:9117/jsondb/save
echo
curl -fsS -X POST --data-binary '{"listenport": 9117, "scheduler": true}' http://127.0.0.1:9117/admin/config > /dev/null
grep '^scheduler: true' init.yaml
curl -fsS -o backup.tar.gz http://127.0.0.1:9117/admin/backup
tar -tzf backup.tar.gz | grep init.yaml
ls Data
"$binary" maintain | grep 'clean: no unreadable buckets'
grep -E 'moved [1-9][0-9]* releases' server.log
grep 'moved tracks of 1 releases' server.log
for _ in $(seq 20); do
    if ls Data/backup/ulov-*.db 2> /dev/null; then break; fi
    sleep 1
done
ls Data/backup/ulov-*.db > /dev/null
if [[ ${RUNNER_OS:-} != Windows ]]; then
    kill -TERM "$pid"
    wait "$pid"
    grep 'Ulov stopped' server.log
fi
echo "бинарник работает"
