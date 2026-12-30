import json,sys,glob
root=sys.argv[1]
live=json.load(open(root+"/agents.json"))[0]["sessionId"]
p=glob.glob(root+"/projects/*/%s.jsonl"%live)[0]
l=open(p).read().split("\n")[:-1]
i=[i for i,x in enumerate(l) if '"type":"assistant"' in x][3]
r=json.loads(l[i]); r["timestamp"]="1970-01-01T00:00:00.000Z"; l[i]=json.dumps(r,separators=(",",":"))
open(p,"w").write("\n".join(l)+"\n"); print(p)
