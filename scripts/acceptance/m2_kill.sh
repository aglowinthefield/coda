#!/bin/bash
# Start coda-server on kill.db, kill -9 it while a discovery job is running.
set -a; . /home/redbean/code/coda/.env; set +a; unset CODA_SLSKD_API_KEY
cd /tmp/acc
CODA_BIND=127.0.0.1:8783 CODA_DB=/tmp/acc/kill.db CODA_SLSKD_URL=http://127.0.0.1:9 CODA_NO_AUTH=1 RUST_LOG=info \
  /home/redbean/code/coda/.worktrees/acceptance/target/debug/coda-server > /tmp/acc/kill-1.log 2>&1 &
pid=$!
for i in $(seq 1 600); do
  n=$(grep -c "job completed" /tmp/acc/kill-1.log)
  if [ "$n" -ge 8 ]; then
    r=$(sqlite3 /tmp/acc/kill.db "select id||' '||payload from job where kind='discover_watch' and status='running'")
    if [ -n "$r" ]; then kill -9 $pid; echo "killed $pid after $n completed jobs; running at kill: $r"; break; fi
  fi
  sleep 0.05
done
wait $pid 2>/dev/null; echo "exit $?"
