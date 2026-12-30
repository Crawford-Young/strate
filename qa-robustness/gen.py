#!/usr/bin/env python3
"""Synthetic Claude Code config dir for strate robustness/perf work. Made-up data only.

usage: gen.py OUT --sessions N --mb M [--live K] [--subagents S] [--seed X]
Writes OUT/projects/..., OUT/agents.json (what the fake `claude` prints).
"""
import argparse, json, os, random, time, uuid

WORDS = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor".split()
MODELS = ["claude-opus-5-5", "claude-sonnet-5", "claude-haiku-4-5"]


def iso(ms):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(ms // 1000)) + ".%03dZ" % (ms % 1000)


class Gen:
    def __init__(self, rng):
        self.r = rng
        blob = " ".join(rng.choice(WORDS) for _ in range(200_000))
        self.blob = blob

    def text(self, n):
        i = self.r.randrange(0, len(self.blob) - n - 1) if n < len(self.blob) - 1 else 0
        return self.blob[i:i + n]

    def uid(self):
        return str(uuid.UUID(int=self.r.getrandbits(128), version=4))

    def hex(self, n=16):
        return "%0*x" % (n, self.r.getrandbits(n * 4))

    def transcript(self, f, sid, cwd, start_ms, end_ms, target, agent=None, spawns=()):
        """Writes about `target` bytes of turns; returns bytes written."""
        r = self.r
        env = {"isSidechain": agent is not None, "userType": "external", "entrypoint": "cli",
               "cwd": cwd, "sessionId": sid, "version": "2.1.294", "gitBranch": "main"}
        if agent:
            env["agentId"] = agent
        model = r.choice(MODELS)
        parent = None
        written = 0
        ms = start_ms
        step = max(1, (end_ms - start_ms) // max(1, target // 2500))
        spawns = list(spawns)

        def put(rec):
            nonlocal written, parent, ms
            ms = min(end_ms, ms + r.randrange(1, step * 2 + 1))
            u = self.uid()
            line = json.dumps({"parentUuid": parent, **env, "uuid": u, "timestamp": iso(ms), **rec},
                              separators=(",", ":")) + "\n"
            parent = u
            f.write(line)
            written += len(line)

        def asst(content, ctx):
            mid = self.hex()
            put({"type": "assistant", "requestId": "req_" + mid, "message": {
                "role": "assistant", "id": "msg_" + mid, "model": model, "content": content,
                "usage": {"input_tokens": r.randrange(2, 40), "cache_creation_input_tokens": r.randrange(100, 4000),
                          "cache_read_input_tokens": ctx, "output_tokens": r.randrange(20, 900)}}})

        put({"type": "user", "promptId": self.uid(), "message": {"role": "user", "content": self.text(300)}})
        ctx = 15000
        while written < target or spawns:
            ctx = 15000 + (ctx + r.randrange(500, 3000) - 15000) % 150000
            roll = r.random()
            if spawns and (roll < 0.15 or written >= target):
                tid, kind = spawns.pop(0)
                asst([{"type": "tool_use", "id": tid, "name": "Agent",
                       "input": {"subagent_type": kind, "description": self.text(30), "prompt": self.text(400)}}], ctx)
                put({"type": "user", "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": tid, "content": self.text(600)}]}})
                continue
            tid = "toolu_" + self.hex(24)
            if roll < 0.75:
                asst([{"type": "tool_use", "id": tid, "name": r.choice(["Read", "Bash", "Edit", "Grep"]),
                       "input": {"command": self.text(120)}}], ctx)
                size = r.choice([300, 800, 1500, 4000, 9000, 20000])
                body = self.text(size)
                put({"type": "user", "toolUseResult": {"stdout": body, "stderr": ""}, "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": tid, "content": body}]}})
            elif roll < 0.92:
                asst([{"type": "text", "text": self.text(r.randrange(100, 1500))}], ctx)
            else:
                asst([{"type": "text", "text": self.text(200)}], ctx)
                put({"type": "system", "subtype": "turn_duration", "durationMs": r.randrange(500, 90000), "messageCount": 4})
                put({"type": "user", "promptId": self.uid(), "message": {"role": "user", "content": self.text(200)}})
        return written


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--sessions", type=int, default=100)
    ap.add_argument("--mb", type=float, default=100)
    ap.add_argument("--live", type=int, default=3)
    ap.add_argument("--subagents", type=int, default=4, help="mean per session")
    ap.add_argument("--live-subagents", type=int, default=12)
    ap.add_argument("--repos", type=int, default=8)
    ap.add_argument("--days", type=int, default=90)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    rng = random.Random(a.seed)
    g = Gen(rng)
    now = int(time.time() * 1000)
    weights = [rng.lognormvariate(0, 1) for _ in range(a.sessions)]
    total = sum(weights)
    live, nsub, nbytes = [], 0, 0
    for i in range(a.sessions):
        is_live = i >= a.sessions - a.live
        budget = int(a.mb * 1e6 * weights[i] / total)
        repo = "repo-%d" % rng.randrange(a.repos)
        cwd = "/work/" + repo
        proj = os.path.join(a.out, "projects", "-work-" + repo)
        sid = g.uid()
        k = a.live_subagents if is_live else rng.randrange(0, 2 * a.subagents + 1)
        if is_live:
            start, end = now - 3 * 3600_000, now - 5000
        else:
            start = now - rng.randrange(1, a.days) * 86400_000 - rng.randrange(86400_000)
            end = start + rng.randrange(600_000, 5 * 3600_000)
        os.makedirs(os.path.join(proj, sid, "subagents"), exist_ok=True)
        subs = [("a" + g.hex(), "toolu_" + g.hex(24), rng.choice(["implementer", "reviewer", "recon", "tester"])) for _ in range(k)]
        sub_budget = int(budget * 0.4 / k) if k else 0
        with open(os.path.join(proj, sid + ".jsonl"), "w") as f:
            title = "%s-%d" % (repo, i)
            f.write(json.dumps({"type": "custom-title", "customTitle": title, "sessionId": sid}) + "\n")
            f.write(json.dumps({"type": "agent-name", "agentName": title, "sessionId": sid}) + "\n")
            nbytes += g.transcript(f, sid, cwd, start, end, budget - sub_budget * k, spawns=[(t, ty) for _, t, ty in subs])
        for agent, tid, kind in subs:
            base = os.path.join(proj, sid, "subagents", "agent-" + agent)
            with open(base + ".jsonl", "w") as f:
                nbytes += g.transcript(f, sid, cwd, start + 1000, end, sub_budget, agent=agent)
            with open(base + ".meta.json", "w") as f:
                json.dump({"agentType": kind, "description": g.text(30), "toolUseId": tid, "spawnDepth": 1,
                           "requestShape": "agent", "requestNonInteractive": True}, f)
            nsub += 1
        if is_live:
            live.append({"cwd": cwd, "kind": "interactive", "startedAt": start, "pid": 100000 + i, "sessionId": sid,
                         "name": title, "status": rng.choice(["busy", "busy", "idle"])})
    with open(os.path.join(a.out, "agents.json"), "w") as f:
        json.dump(live, f)
    print("sessions=%d subagents=%d bytes=%d live=%d" % (a.sessions, nsub, nbytes, len(live)))


if __name__ == "__main__":
    main()
