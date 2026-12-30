#!/usr/bin/env python3
"""Adds cross-session 'launch' edges to a probe store (made-up data), so the spawn tree has work:
250 past links, and two live sessions under the biggest live one. usage: spawns.py DB"""
import random, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
random.seed(7)
orch = [r[0] for r in db.execute("""select a.id from agents a join sessions s using(session_id)
  where a.agent_id is null order by s.started_at""")]
live = [r[0] for r in db.execute("""select a.id from agents a join registry r on r.session_id=a.session_id
  where a.agent_id is null and r.gone=0 order by (select count(*) from agents b where b.session_id=a.session_id) desc""")]
past = [a for a in orch if a not in live]
for child in random.sample(past[1:], min(250, int(len(past) * 0.42))):
    parent = random.choice(past[:past.index(child)])
    db.execute("insert or ignore into edges(kind,parent,child) values('launch',?,?)", (parent, child))
for child in live[1:3]:
    db.execute("insert or ignore into edges(kind,parent,child) values('launch',?,?)", (live[0], child))
db.commit()
print("live", live, "edges", db.execute("select kind,count(*) from edges group by 1").fetchall())
