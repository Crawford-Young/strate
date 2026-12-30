# usage: killup.sh BIN SRC_DB t...: upgrade a copy of SRC_DB, kill -9 at each t, restart, compare
S=/tmp/claude-0/s/804301548370/scratchpad; BIN=$1 SRC=$2; shift 2
. $S/wait.sh
for t in "$@"; do
  rm -f db/k.db*; cp $SRC db/k.db
  P=$(bash /home/user/strate/qa-robustness/app.sh $BIN med db/k.db); sleep $t; import -window root kill-$(basename $BIN)-$t.png; kill -9 $P; sleep 1
  echo "t=$t after kill: $(python3 /home/user/strate/qa-robustness/fp.py db/k.db)"
  P=$(bash /home/user/strate/qa-robustness/app.sh $BIN med db/k.db); sleep 8; import -window root restart-$(basename $BIN)-$t.png; wait_live db/k.db med; sleep 10
  echo "t=$t after restart: $(python3 /home/user/strate/qa-robustness/fp.py db/k.db med)"; kill $P; sleep 2
done
