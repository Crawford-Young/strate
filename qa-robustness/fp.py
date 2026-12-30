#!/usr/bin/env python3
"""Fingerprint a strate store, and (with a root) compare it with the transcripts on disk.
usage: fp.py DB [ROOT]"""
import glob, json, sqlite3, sys

db = sqlite3.connect("file:%s?mode=ro" % sys.argv[1], uri=True, timeout=30)
q = lambda s: db.execute(s).fetchone()
out = {"user_version": q("pragma user_version")[0], "quick_check": q("pragma quick_check")[0]}
for t in ["sessions", "agents", "events", "requests", "edges", "audit_cells", "offsets", "registry", "agent_lanes"]:
    try:
        out[t] = q("select count(*) from %s" % t)[0]
    except sqlite3.Error as e:
        out[t] = str(e)
for name, sql in [
    ("session_cost", "select round(total(cost_usd),4) from sessions"),
    ("agent_cost", "select round(total(cost_usd),4) from agents"),
    ("event_cost", "select round(total(cost_usd),4) from events"),
    ("null_cost_sessions", "select count(*) from sessions where cost_usd is null"),
    ("stale", "select count(*) from meta where key like 'rollup_stale:%' or key like 'reread%'"),
    ("meta", "select group_concat(key||'='||substr(value,1,12),' ') from meta where key in ('rollup','model','pricing_logic','tz')"),
]:
    try:
        out[name] = q(sql)[0]
    except sqlite3.Error as e:
        out[name] = str(e)
if len(sys.argv) > 2:
    lines = 0
    for p in glob.glob(sys.argv[2] + "/projects/**/*.jsonl", recursive=True):
        with open(p, "rb") as f:
            for ln in f:
                if ln.endswith(b"\n") and ln.strip():
                    try:
                        json.loads(ln)
                        lines += 1
                    except (ValueError, RecursionError):
                        pass
    out["good_lines_on_disk"] = lines
print(json.dumps(out))
