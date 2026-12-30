#!/usr/bin/env python3
"""Damage a gen.py root in place, one kind of damage per session. usage: broken.py ROOT
Writes ROOT/damage.json: {kind: session_id}."""
import glob, json, os, shutil, sys

root = sys.argv[1]
live = [a["sessionId"] for a in json.load(open(root + "/agents.json"))]
files = sorted(p for p in glob.glob(root + "/projects/*/*.jsonl") if p.split("/")[-1][:-6] not in live)
used = {}


def take(kind):
    p = files.pop()
    used[kind] = p.split("/")[-1][:-6]
    return p, open(p, "rb").read().split(b"\n")[:-1]


def put(p, lines, tail=b""):
    open(p, "wb").write(b"".join(l + b"\n" for l in lines) + tail)


def assistant(lines):
    return [i for i, l in enumerate(lines) if b'"type":"assistant"' in l]


def usage(line, **kw):
    r = json.loads(line)
    r["message"]["usage"].update(kw)
    return json.dumps(r, separators=(",", ":")).encode()


p, l = take("garbage_middle")
l[len(l) // 2] = b"}{ not json"
put(p, l)
p, l = take("torn_last")
put(p, l[:-1], l[-1][: len(l[-1]) // 2])
p, l = take("nul_run")
l.insert(len(l) // 2, b"\0" * 4096)
put(p, l)
p, l = take("bad_utf8")
i = assistant(l)[0]
l[i] = l[i].replace(b'"role":"assistant"', b'"role":"assistant","x":"\xff\xfe"')
put(p, l)
p, l = take("neg_tokens")
i = assistant(l)[0]
l[i] = usage(l[i], output_tokens=-5, input_tokens=1.5)
put(p, l)
p, l = take("bad_time")
a = assistant(l)
for i, t in zip(a, ["yesterday", "9999-12-31T23:59:59.999Z", "0000-01-01T00:00:00Z", "2026-13-45T99:00:00Z", 12345]):
    r = json.loads(l[i])
    r["timestamp"] = t
    l[i] = json.dumps(r, separators=(",", ":")).encode()
put(p, l)
p, l = take("empty_file")
put(p, [])
p, l = take("only_newlines")
put(p, [b"", b"", b""])
p, l = take("not_objects")
put(p, l + [b"[1,2]", b"3", b'"x"', b"null"])
p, l = take("deep_json")
put(p, l + [b'{"type":"user","a":' + b"[" * 200000 + b"]" * 200000 + b"}"])
p, l = take("dup_copy")
dup = os.path.join(os.path.dirname(p), "00000000-0000-4000-8000-00000000dup0.jsonl")
shutil.copy(p, dup)
p, l = take("bad_meta")
sid = used["bad_meta"]
for j, m in enumerate(sorted(glob.glob(os.path.dirname(p) + "/" + sid + "/subagents/*.meta.json"))):
    open(m, "w").write(["", "{", "[]", '{"agentType":5,"toolUseId":{}}'][j % 4])
json.dump(used, open(root + "/damage.json", "w"), indent=1)
print(json.dumps(used))
