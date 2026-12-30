# usage: two.sh BIN DB [stagger_s]: start two copies; report which have an ingest thread
BIN=$1 DB=$2
A=$(bash /home/user/strate/qa-robustness/app.sh $BIN small $DB); sleep ${3:-0}; B=$(bash /home/user/strate/qa-robustness/app.sh $BIN small $DB); sleep 9
ok=""; for p in $A $B; do if cat /proc/$p/task/*/comm 2>/dev/null | grep -q strate-ingest; then ok="$ok up"; else ok="$ok FAILED"; fi; done
echo "stagger ${3:-0}: $ok"; kill $A $B; sleep 1
