import json,sys,glob,sqlite3,uuid,time,os,shutil
root=sys.argv[1]; live=json.load(open(root+"/agents.json"))[0]["sessionId"]
p=glob.glob(root+"/projects/*/%s.jsonl"%live)[0]
db=sqlite3.connect("file:%s/strate.db?mode=ro"%root,uri=True)
def st():
    db.rollback()
    return db.execute("select count(*), count(distinct uuid) from events where session_id=? and agent_id is null",(live,)).fetchone(), db.execute("select round(cost_usd,6) from sessions where session_id=?",(live,)).fetchone()[0]
def rec(out=100):
    r=json.loads([x for x in open(p).read().split("\n") if '"type":"assistant"' in x][-1])
    r["uuid"]=str(uuid.uuid4()); r["timestamp"]=time.strftime("%Y-%m-%dT%H:%M:%S.000Z",time.gmtime()); r["requestId"]="req_"+uuid.uuid4().hex; r["message"]["id"]="msg_"+uuid.uuid4().hex; r["message"]["usage"]["output_tokens"]=out
    return json.dumps(r,separators=(",",":"))+"\n"
def step(name,wait=6):
    time.sleep(wait); print(name,"stored/distinct",st(),"lines",sum(1 for _ in open(p,"rb")) if os.path.exists(p) else None)
step("start",1)
s=rec(); open(p,"a").write(s[:200]); step("half line")
open(p,"a").write(s[200:]); step("completed")
lines=open(p).read().split("\n")[:-1]
open(p,"w").write("\n".join(lines[:len(lines)//2])+"\n"); step("truncated in place to half")
open(p,"a").write(rec()+rec()); step("appended after truncate")
open(p+".tmp","w").write("\n".join(lines)+"\n"); os.replace(p+".tmp",p); step("atomically replaced by the full original")
shutil.move(p,p+".gone"); step("deleted")
shutil.move(p+".gone",p); open(p,"a").write(rec()); step("restored+1",8)
a=open(root+"/agents.json").read()
for name,bad in [("garbage","not json"),("empty",""),("partial",a[:40]),("object",'{"a":1}'),("one bad entry",a[:-1]+',{"cwd":5}]')]:
    open(root+"/agents.json","w").write(bad); time.sleep(8)
    print("agents.json",name,"registry rows",db.execute("select count(*) from registry").fetchone()[0])
    os.system("import -window root reg-%s.png"%name.split()[0])
    open(root+"/agents.json","w").write(a); time.sleep(6)
