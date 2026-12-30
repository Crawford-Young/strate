import json,sys,glob,sqlite3
root=sys.argv[1]; db=sqlite3.connect("file:%s/strate.db?mode=ro"%root,uri=True)
dmg=json.load(open(root+"/damage.json"))
for k,sid in dmg.items():
    good=total=0; bad=0
    for p in glob.glob(root+"/projects/*/%s.jsonl"%sid):
        for ln in open(p,"rb"):
            total+=1
            try:
                json.loads(ln) if ln.endswith(b"\n") else None
                good+=ln.endswith(b"\n") and bool(ln.strip())
            except Exception: bad+=1
    n=db.execute("select count(*) from events where session_id=? and agent_id is null",(sid,)).fetchone()[0]
    c=db.execute("select cost_usd, unpriced from sessions where session_id=?",(sid,)).fetchone()
    print(k,sid[:8],"main lines",total,"good",good,"bad",bad,"stored",n,c)
