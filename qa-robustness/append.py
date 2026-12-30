# append N assistant records to each live session file, spaced by `gap` seconds
import json,sys,glob,uuid,time
root,n,gap=sys.argv[1],int(sys.argv[2]),float(sys.argv[3])
files=[glob.glob(root+"/projects/*/%s.jsonl"%a["sessionId"])[0] for a in json.load(open(root+"/agents.json"))]
tmpl={p:json.loads([x for x in open(p).read().split("\n") if '"type":"assistant"' in x][-1]) for p in files}
for i in range(n):
    for p in files:
        r=tmpl[p]; r["uuid"]=str(uuid.uuid4()); r["timestamp"]=time.strftime("%Y-%m-%dT%H:%M:%S.000Z",time.gmtime()); r["requestId"]="req_"+uuid.uuid4().hex; r["message"]["id"]="msg_"+uuid.uuid4().hex; r["message"]["model"]="claude-opus-5-5"
        r["message"]["usage"]={"input_tokens":1000,"output_tokens":1000}
        open(p,"a").write(json.dumps(r,separators=(",",":"))+"\n")
    time.sleep(gap)
