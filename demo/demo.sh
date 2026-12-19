#!/usr/bin/env bash
# tailf-r demo: four acts, about three minutes. Needs a real terminal.
set -u
B=${TAILF_R_BIN:-tailf-r}
D=$(mktemp -d)
LOG=$D/app.log
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$D"' EXIT

c() { printf '\n\033[1;35m━━ %s\033[0m\n\033[2m%s\033[0m\n\n' "$1" "$2"; sleep 2; }

line() {
  local id=$(( 4100 + $(wc -l < "$LOG" 2>/dev/null || echo 0) ))
  local w=$(( (id % 3) + 1 )) ms=$(( RANDOM % 60 + 3 ))
  printf '%s INFO  [worker-%d] GET /api/orders/%d 200 %dms\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$w" "$id" "$ms"
  if (( id % 4 == 0 )); then
    printf '%s DEBUG [pool] connections active=%d idle=%d\n' "$(date '+%Y-%m-%d %H:%M:%S')" $((RANDOM % 8 + 2)) $((RANDOM % 4))
  fi
}
writer() { local gap=$1 n=$2; for _ in $(seq "$n"); do line >> "$LOG"; sleep "$gap"; done; }

touch "$LOG"; for _ in $(seq 48); do line >> "$LOG"; done

c "Akt 1 · zwykły tail" "tailf-r -n 4 app.log  — i porównanie z GNU tail przez pipe"
echo "\$ tailf-r -n 4 app.log"
$B -n 4 "$LOG"
echo
echo "\$ diff <(tail -n 4 app.log) <(tailf-r -n 4 app.log | cat) && echo identyczne"
diff <(tail -n 4 "$LOG") <($B -n 4 "$LOG" | cat) && echo identyczne
sleep 4

c "Akt 2 · tail -f z wyrocznią" "przyciemniona linia to przewidywanie; ‹%› to ocena, gdy przyszła prawdziwa linia.
najpierw szybki log (wygrywa markov), potem wolny (qwen dopisuje się token po tokenie)"
echo "\$ tailf-r -f -n 3 --score --stats app.log"
( sleep 2; writer 1.5 10; writer 12 4 ) &
timeout --foreground -s INT 75 $B -f -n 3 --score --stats "$LOG"
kill %1 2>/dev/null; wait 2>/dev/null

c "Akt 3 · Predictive Log Streaming (beta)" "program dopisuje 3 linie i umiera. tailf-r --pls dalej streamuje.
uwaga: linie z pipeline'u wyglądają dokładnie jak prawdziwe"
echo "\$ tailf-r -f -n 2 --pls app.log"
( sleep 1; writer 1 3 ) &
timeout --foreground -s INT 45 $B -f -n 2 --pls "$LOG" 2>/dev/null
wait 2>/dev/null

c "Epilog" "a tak naprawdę ostatnie linie w pliku to:"
echo "\$ tail -n 4 app.log"
tail -n 4 "$LOG"
printf '\n\033[2m(w akcie 3 wszystko po trzeciej linii było Predictive Log Streaming)\033[0m\n'
sleep 5

c "Akt 4 · Enterprise Edition" "metryki Prometheusa, księga przewidywań w SQLite z SHA-256, build provenance"
echo "\$ tailf-r --version"
$B --version
echo
echo "\$ tailf-r -f --pls=1 --metrics-addr 127.0.0.1:9898 --ledger --ledger-path ledger.db app.log > /dev/null &"
$B -f -n 1 --backend markov --pls=1 --metrics-addr 127.0.0.1:9898 --ledger --ledger-path "$D/ledger.db" "$LOG" > /dev/null 2>&1 &
TP=$!
( writer 0.7 3 ) ; sleep 4
echo
echo "\$ curl -s localhost:9898/metrics | grep -v '^#'"
curl -s 127.0.0.1:9898/metrics | grep -v '^#'
echo
echo "\$ sqlite3 ledger.db 'select provenance, guess_sha256, guess from predictions'"
python3 -c "
import sqlite3,sys
for p,h,g in sqlite3.connect(sys.argv[1]).execute('select provenance, substr(guess_sha256,1,16), substr(guess,21,52) from predictions order by created_at'):
    print(f'{p:9} {h}…  {g}')" "$D/ledger.db"
kill -INT $TP; wait $TP 2>/dev/null
