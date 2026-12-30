//! Records stamped far off (year 0000, 1970, 2100, 9999): a broken clock or
//! a corrupt line. Such a stamp still orders, matches and links as any
//! other, and its tokens and cost stay on its own day, but it stretches no
//! timeline, elapsed time or day list. Seeded random histories (resumes,
//! forks, `/clear` links, launches, subagents and teammates, some stamps
//! missing) go through the tailer into a store in a temp dir, days in UTC,
//! and are compared with `far_stamps.txt`, recorded before the window on
//! time existed. Every value is synthetic.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Value, json};
use strate_core::cost::PRICES_JSON;
use strate_core::discovery::discover;
use strate_core::hooks::{Hook, HookEvent};
use strate_core::registry::{RegistryEvent, parse_snapshot};
use strate_core::store::Store;
use strate_core::store::views::{
    AuditFilter, AuditNode, NodeKind, audit, audit_timeline, live_graph_with_done, needs_you,
    performance, search, spend_today, tabs,
};
use strate_core::tail::{Batch, Offsets, TailEvent, TailOptions, Tailer};
use strate_core::time::parse_timestamp;

mod common;

use common::Temp;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
/// 2026-10-05T00:00:00Z.
const BASE: i64 = 1_791_158_400_000;
const YEAR_0: &str = "0000-01-01T00:00:00.000Z";
const EPOCH: &str = "1970-01-01T00:00:00.000Z";
const LATE: &str = "2100-01-01T00:00:00.000Z";
const YEAR_9999: &str = "9999-12-31T23:59:59.999Z";

const NORMAL: std::ops::Range<u64> = 0..4;
const FAR: std::ops::Range<u64> = 100..110;

fn text(ms: i64) -> String {
    let at = jiff::Timestamp::from_millisecond(ms).expect("a timestamp");
    format!("{at:.3}")
}

fn ms(stamp: &str) -> i64 {
    parse_timestamp(stamp).expect("a timestamp")
}

/// The first model of the price list.
fn model() -> String {
    let prices: Value = serde_json::from_str(PRICES_JSON).expect("prices");
    let models = prices["models"].as_object().expect("models");
    models.keys().next().expect("a model").clone()
}

// ---- the random histories -------------------------------------------------

/// `SplitMix64`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("small")
    }

    fn between(&mut self, lo: i64, hi: i64) -> i64 {
        let span = u64::try_from(hi - lo).expect("lo < hi");
        lo + i64::try_from(self.next() % span).expect("small")
    }

    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

/// One agent's clock: right, or started again at 1970 with the agent.
struct Clock {
    behind: i64,
}

/// One made-up Claude Code home.
struct World {
    rng: Rng,
    /// The stamps a corrupt record can hold; none in a normal history.
    far: Vec<&'static str>,
    /// Whether a far stamp is left out instead.
    strip: bool,
    model: String,
    ids: usize,
    /// Each file's records, by path under the home.
    files: BTreeMap<PathBuf, Vec<Value>>,
    metas: Vec<(PathBuf, Value)>,
    registry: Vec<Value>,
    /// The days each session has records on: the real day of each, and that
    /// of its stamp.
    days: BTreeMap<String, BTreeSet<String>>,
}

struct Session {
    id: String,
    repo: &'static str,
    records: Vec<Value>,
    /// When its last record was written.
    end: i64,
    clock: Clock,
}

impl World {
    /// `strip` leaves a far-off stamp out, and changes nothing else.
    fn new(seed: u64, strip: bool) -> Self {
        let mut world = Self::empty(seed, strip);
        for _ in 0..3 {
            world.family();
        }
        world
    }

    fn empty(seed: u64, strip: bool) -> Self {
        let far = match seed {
            ..100 => vec![],
            // The worst case is slow to record, so one seed has it.
            100 => vec![YEAR_0, YEAR_9999],
            _ if seed % 2 == 0 => vec![EPOCH, LATE],
            _ => vec![EPOCH, "1970-01-02T03:04:05.678Z"],
        };
        Self {
            rng: Rng(seed),
            far,
            strip,
            model: model(),
            ids: 0,
            files: BTreeMap::new(),
            metas: Vec::new(),
            registry: Vec::new(),
            days: BTreeMap::new(),
        }
    }

    fn id(&mut self, kind: &str) -> String {
        self.ids += 1;
        format!("{kind}{:03}", self.ids)
    }

    /// A session id that sorts anywhere among the others.
    fn session_id(&mut self) -> String {
        self.ids += 1;
        let head = self.rng.next() >> 32;
        format!("{head:08x}-0000-4000-8000-{:012}", self.ids)
    }

    fn clock(&mut self, at: i64) -> Clock {
        let broken = self.rng.chance(25) && !self.far.is_empty();
        Clock {
            behind: if broken { at } else { 0 },
        }
    }

    /// The stamp of a record written at `at`: 1 in 16 is missing, and in a
    /// history with far stamps 1 in 8 is one.
    fn stamp(&mut self, session: &str, clock: &Clock, at: i64) -> Option<String> {
        let (missing, corrupt) = (self.rng.chance(6), self.rng.chance(12));
        let days = self.days.entry(session.into()).or_default();
        days.insert(text(at)[..10].into());
        if missing {
            return None;
        }
        let stamp = if corrupt && !self.far.is_empty() {
            (*self.rng.pick(&self.far)).to_string()
        } else {
            text(at - clock.behind)
        };
        if self.strip && !stamp.starts_with("2026") {
            return None;
        }
        let days = self.days.entry(session.into()).or_default();
        days.insert(stamp[..10].into());
        Some(stamp)
    }

    fn record(&mut self, s: &Session, clock: &Clock, at: i64, body: Value) -> Value {
        let mut record = json!({"uuid": self.id("u"), "sessionId": s.id,
            "cwd": format!("/work/{}", s.repo)});
        if let Some(stamp) = self.stamp(&s.id, clock, at) {
            record["timestamp"] = json!(stamp);
        }
        let fields = record.as_object_mut().expect("an object");
        fields.extend(body.as_object().expect("an object").clone());
        record
    }

    fn user(&mut self, s: &Session, clock: &Clock, at: i64, content: Value) -> Value {
        self.record(
            s,
            clock,
            at,
            json!({"type": "user", "message": {"role": "user", "content": content}}),
        )
    }

    fn request(&mut self, s: &Session, clock: &Clock, at: i64, content: Value) -> Value {
        let id = self.id("r");
        let model = self.model.clone();
        self.record(
            s,
            clock,
            at,
            json!({"type": "assistant", "requestId": id, "message": {"id": format!("m-{id}"),
                "role": "assistant", "model": model, "content": [content],
                "usage": {"input_tokens": 1000, "output_tokens": 100}}}),
        )
    }

    /// Minutes to a few hours: never a whole day.
    fn step(&mut self) -> i64 {
        if self.rng.chance(30) {
            self.rng.between(HOUR, 9 * HOUR)
        } else {
            self.rng.between(MIN / 3, 20 * MIN)
        }
    }

    /// `n` turns more of `s`, some of them starting a subagent, a teammate
    /// or a background session.
    fn grow(&mut self, s: &mut Session, n: usize) {
        for _ in 0..n {
            let clock = Clock {
                behind: s.clock.behind,
            };
            s.end += self.step();
            let mut prompt = self.user(s, &clock, s.end, json!("Lorem ipsum."));
            prompt["origin"] = json!({"kind": "human"});
            s.records.push(prompt);
            s.end += self.rng.between(MIN / 3, 4 * MIN);
            match self.rng.below(6) {
                0 => self.subagent(s, &clock),
                1 => self.teammate(s, &clock),
                2 => self.launch(s, &clock),
                _ => {
                    let reply =
                        self.request(s, &clock, s.end, json!({"type": "text", "text": "Lorem."}));
                    s.records.push(reply);
                }
            }
        }
    }

    fn worker(&mut self, s: &Session, meta: Value, report: &str) -> (String, i64, Option<String>) {
        let agent = self.id("a");
        let start = s.end + 1_000;
        let clock = self.clock(start);
        let mut at = start;
        let mut records = vec![self.user(s, &clock, at, json!("Lorem ipsum."))];
        for _ in 0..=self.rng.below(3) {
            at += self.rng.between(MIN / 3, 90 * MIN);
            let reply = self.request(s, &clock, at, json!({"type": "text", "text": report}));
            records.push(reply);
        }
        for r in &mut records {
            r["agentId"] = json!(agent);
        }
        let last = records.last().expect("a record")["timestamp"]
            .as_str()
            .map(str::to_string);
        let dir = PathBuf::from(format!("projects/-work-{}/{}/subagents", s.repo, s.id));
        self.files
            .insert(dir.join(format!("agent-{agent}.jsonl")), records);
        self.metas
            .push((dir.join(format!("agent-{agent}.meta.json")), meta));
        (agent, at, last)
    }

    fn subagent(&mut self, s: &mut Session, clock: &Clock) {
        let call = self.id("toolu_");
        let dispatch = self.request(
            s,
            clock,
            s.end,
            json!({"type": "tool_use", "id": call, "name": "Agent",
                "input": {"subagent_type": "recon", "description": "Lorem task"}}),
        );
        s.records.push(dispatch);
        let meta = json!({"agentType": "recon", "description": "Lorem task",
            "toolUseId": call, "spawnDepth": 1});
        let report = *self.rng.pick(&["Lorem.", "NEEDS_CONTEXT: lorem"]);
        let (agent, end, _) = self.worker(s, meta, report);
        s.end = end + 2_000;
        if self.rng.chance(70) {
            let status = *self.rng.pick(&["completed", "completed", "failed"]);
            let mut note = self.user(
                s,
                clock,
                s.end,
                json!(format!(
                    "<task-notification>\n<task-id>{agent}</task-id>\n<status>{status}</status>\n\
                     <summary>Lorem</summary>\n</task-notification>"
                )),
            );
            note["origin"] = json!({"kind": "task-notification"});
            s.records.push(note);
        }
    }

    fn teammate(&mut self, s: &mut Session, clock: &Clock) {
        // A name taken twice: the newest of the two is the one meant.
        let name = *self.rng.pick(&["lorem-mate", "ipsum-mate"]);
        let meta = json!({"agentType": name, "name": name, "description": "Lorem task",
            "spawnDepth": 0, "requestShape": "teammate", "taskKind": "in_process_teammate",
            "teamName": "team-lorem", "customAgentType": "implementer"});
        let (_, end, last) = self.worker(s, meta, "Lorem.");
        s.end = end + 2_000;
        if self.rng.chance(70) {
            // The teammate's own clock stamps the notice.
            let at = last.unwrap_or_else(|| text(end));
            let notice = json!({"type": "idle_notification", "from": name, "timestamp": at,
                "idleReason": "available"});
            let read = self.user(
                s,
                clock,
                s.end,
                json!(format!(
                    "<teammate-message teammate_id=\"{name}\">\n{notice}\n</teammate-message>"
                )),
            );
            s.records.push(read);
        }
    }

    /// A background session launched by name; the two of one name are told
    /// apart by when they started.
    fn launch(&mut self, s: &mut Session, clock: &Clock) {
        let name = *self.rng.pick(&["issue_alpha-7", "issue_beta-8"]);
        let call = self.id("toolu_");
        let run = self.request(
            s,
            clock,
            s.end,
            json!({"type": "tool_use", "id": call, "name": "Bash",
                "input": {"command": format!("claude --bg -n {name}"), "description": "Lorem"}}),
        );
        s.records.push(run);
        let start = s.end + 3_000;
        let mut unit = self.session(s.repo, start);
        unit.records
            .push(json!({"type": "custom-title", "customTitle": name}));
        let clock = Clock {
            behind: unit.clock.behind,
        };
        for _ in 0..=self.rng.below(3) {
            unit.end += self.rng.between(MIN / 3, 3 * HOUR);
            let reply = self.request(
                &unit,
                &clock,
                unit.end,
                json!({"type": "text", "text": "Lorem."}),
            );
            unit.records.push(reply);
        }
        self.save(&unit);
        self.list(&unit, "background");
    }

    fn session(&mut self, repo: &'static str, start: i64) -> Session {
        Session {
            id: self.session_id(),
            repo,
            records: Vec::new(),
            end: start,
            clock: self.clock(start),
        }
    }

    fn save(&mut self, s: &Session) {
        let path = PathBuf::from(format!("projects/-work-{}/{}.jsonl", s.repo, s.id));
        self.files.insert(path, s.records.clone());
    }

    fn list(&mut self, s: &Session, kind: &str) {
        if !self.rng.chance(60) {
            return;
        }
        let n = self.registry.len();
        let status = *self.rng.pick(&["busy", "idle", "waiting"]);
        let cwd = format!("/work/{}", s.repo);
        self.registry.push(if kind == "background" {
            json!({"id": format!("bg-{n}"), "cwd": cwd, "kind": kind, "startedAt": BASE,
                "sessionId": s.id, "state": "running"})
        } else if status == "waiting" {
            json!({"pid": 4000 + n, "cwd": cwd, "kind": kind, "startedAt": BASE,
                "sessionId": s.id, "status": status, "waitingFor": "permission prompt"})
        } else {
            json!({"pid": 4000 + n, "cwd": cwd, "kind": kind, "startedAt": BASE,
                "sessionId": s.id, "status": status})
        });
    }

    /// One session, and what came of it: a resume that replays its records
    /// and goes on, a fork it outlived, a `/clear`, or nothing.
    fn family(&mut self) {
        let repo = *self.rng.pick(&["alpha", "beta"]);
        let start = BASE + self.rng.between(0, 6 * DAY);
        let mut s = self.session(repo, start);
        let turns = 2 + self.rng.below(4);
        self.grow(&mut s, turns);
        let mut next = self.session(repo, s.end);
        match self.rng.below(5) {
            0 | 1 => {
                self.replay(&s, &mut next);
                self.grow(&mut next, 2);
            }
            2 => {
                self.replay(&s, &mut next);
                self.grow(&mut next, 1);
                s.end = next.end;
                self.grow(&mut s, 2);
            }
            3 => {
                let clock = Clock {
                    behind: next.clock.behind,
                };
                let mut hook = self.record(
                    &next,
                    &clock,
                    next.end,
                    json!({"type": "system", "subtype": "hook"}),
                );
                hook["session_id"] = json!(s.id);
                next.records.push(hook);
                self.grow(&mut next, 2);
            }
            _ => {
                self.save(&s);
                self.list(&s, "interactive");
                return;
            }
        }
        self.save(&s);
        self.save(&next);
        self.list(&s, "interactive");
        self.list(&next, "interactive");
    }

    fn replay(&mut self, from: &Session, to: &mut Session) {
        to.records = from.records.clone();
        for r in &mut to.records {
            r["sessionId"] = json!(to.id);
        }
        let days = self.days.get(&from.id).cloned().unwrap_or_default();
        self.days.entry(to.id.clone()).or_default().extend(days);
    }

    /// [`Self::read_in`] the tailer's order.
    fn read(&self, t: &Temp) -> Connection {
        self.read_in(t, None).0
    }

    /// The home on disk, read by the tailer from the start, as an engine's
    /// first scan is, or each transcript whole in `order`; and the order
    /// they were read in.
    fn read_in(&self, t: &Temp, order: Option<&[PathBuf]>) -> (Connection, Vec<PathBuf>) {
        let write = |path: &Path, text: String| {
            let path = t.path().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, text).expect("write");
        };
        for (path, records) in &self.files {
            let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
            write(path, lines);
        }
        for (path, meta) in &self.metas {
            write(path, meta.to_string());
        }
        let mut store = Store::open_in(t.db(), "UTC").expect("open");
        store
            .ingest_graph(&discover(t.path()).expect("discover"))
            .expect("graph");
        let mut read = Vec::new();
        if let Some(order) = order {
            for path in order {
                let batch = common::batch(&t.path().join(path));
                store.ingest_deferred(&batch).expect("ingest");
            }
        } else {
            let (_tailer, batches) =
                Tailer::start(t.path(), Offsets::default(), TailOptions::default()).expect("tail");
            while read.len() < self.files.len() {
                let batch = batches
                    .recv_timeout(Duration::from_secs(30))
                    .expect("a batch");
                store.ingest_deferred(&batch).expect("ingest");
                let size = fs::metadata(&batch.path).expect("size").len();
                if batch.checkpoint.as_ref().is_some_and(|c| c.offset == size) {
                    let path = batch.path.strip_prefix(t.path()).expect("under the home");
                    read.push(path.to_path_buf());
                }
            }
        }
        store.roll_up().expect("roll up");
        let listed = parse_snapshot(json!(self.registry).to_string().as_bytes()).expect("registry");
        let events: Vec<_> = listed
            .into_iter()
            .map(|entry| RegistryEvent::Appeared { entry, at_ms: BASE })
            .collect();
        store.apply_registry(&events).expect("listed");
        (Store::open_reader(t.db()).expect("reader"), read)
    }
}

// ---- what is read back ----------------------------------------------------

/// Every row of `sql`, one line each.
fn rows(db: &Connection, sql: &str) -> Vec<String> {
    use rusqlite::types::Value as Sql;
    let mut stmt = db.prepare(sql).expect("query");
    let columns = stmt.column_count();
    stmt.query_map([], |r| {
        let cells: Vec<String> = (0..columns)
            .map(|i| {
                Ok(match r.get::<_, Sql>(i)? {
                    Sql::Null => "-".into(),
                    Sql::Integer(n) => n.to_string(),
                    Sql::Real(n) => usd(n),
                    Sql::Text(t) => t,
                    Sql::Blob(_) => "blob".into(),
                })
            })
            .collect::<rusqlite::Result<_>>()?;
        Ok(cells.join(" "))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("rows")
}

/// A cost in requests: every one here has the same tokens and price, so
/// the recorded values outlive a price change.
fn usd(cost: f64) -> String {
    use strate_core::cost::{Usage, prices};
    let usage = Usage::from_json(&json!({"input_tokens": 1000, "output_tokens": 100}));
    let one = prices().price(&usage, &model()).expect("a price");
    format!("{:.0}req", cost / one)
}

fn whole() -> AuditFilter {
    range("0000-01-01", "9999-12-31")
}

/// Performance lists every day of its range, so not [`whole`].
fn century() -> AuditFilter {
    range("1970-01-01", "2100-12-31")
}

fn range(from: &str, to: &str) -> AuditFilter {
    AuditFilter {
        from: from.into(),
        to: to.into(),
        repos: vec![],
    }
}

fn walk<'a>(node: &'a AuditNode, depth: usize, each: &mut impl FnMut(&'a AuditNode, usize)) {
    each(node, depth);
    for child in &node.children {
        walk(child, depth + 1, each);
    }
}

/// Order, links, states, tokens and cost.
fn facts(db: &Connection) -> String {
    let mut out = String::new();
    let names: HashMap<i64, String> = rows(
        db,
        "SELECT id, session_id, ifnull(agent_id, 'main') FROM agents",
    )
    .iter()
    .map(|r| {
        let (id, name) = r.split_once(' ').expect("two");
        (id.parse().expect("an id"), name.replace(' ', "/"))
    })
    .collect();
    let all = tabs(db).expect("tabs");
    let tab_name = |id: Option<i64>| {
        let tab = id.and_then(|id| all.iter().find(|t| t.id == id));
        tab.map_or("-".into(), |t| {
            t.session_id.clone().unwrap_or(t.name.clone())
        })
    };
    for t in &all {
        let cost = t.cost_usd.map(usd);
        writeln!(
            out,
            "tab {} {:?} {:?} live={} needs={} start={:?} cost={cost:?} under={}",
            tab_name(Some(t.id)),
            t.name,
            t.state,
            t.live,
            t.needs_you,
            t.started_at,
            tab_name(t.director)
        )
        .expect("write");
        let Some(graph) = live_graph_with_done(db, t.id).expect("graph") else {
            continue;
        };
        for a in &graph.agents {
            let links: Vec<_> = a.links.iter().map(|l| &names[l]).collect();
            writeln!(
                out,
                "  agent {} {} {:?} {:?} cost={:?} depth={:?} charge={:?} up={:?} links={links:?}",
                names[&a.id],
                a.kind,
                a.name,
                a.state,
                a.cost_usd.map(usd),
                a.context_tokens,
                a.charge_key,
                a.parent.map(|p| &names[&p]),
            )
            .expect("write");
        }
        for e in &graph.edges {
            writeln!(
                out,
                "  edge {} {} > {}",
                e.kind, names[&e.parent], names[&e.child]
            )
            .expect("write");
        }
    }
    for n in needs_you(db).expect("needs you") {
        writeln!(out, "asks {:?} {:?} {}", n.session_id, n.agent_id, n.source).expect("write");
    }
    for r in search(db, "", 100).expect("search") {
        let at = |ms: Option<i64>| ms.map_or("-".into(), text);
        writeln!(
            out,
            "found {} {} to {}",
            names[&r.id],
            at(r.first_ms),
            at(r.last_ms)
        )
        .expect("write");
    }
    for sql in [
        "SELECT 'session', session_id, started_at, cost_usd, unpriced FROM sessions
         ORDER BY session_id",
        "SELECT 'state', session_id, agent_id, outcome, followups, cost_usd FROM agents
         ORDER BY session_id, agent_id",
        "SELECT 'cell', session_id, agent_id, day, cost_usd, unpriced, input_tokens,
             output_tokens, peer_messages
         FROM audit_cells WHERE cost_usd IS NOT NULL OR unpriced + peer_messages > 0
         ORDER BY session_id, agent_id, day",
        "SELECT 'edge', e.kind, p.session_id, p.agent_id, c.session_id, c.agent_id
         FROM edges AS e JOIN agents AS p ON p.id = e.parent JOIN agents AS c ON c.id = e.child
         ORDER BY 2, 3, 4, 5, 6",
    ] {
        for row in rows(db, sql) {
            writeln!(out, "{row}").expect("write");
        }
    }
    for day in 0..12 {
        let spend = spend_today(db, BASE + day * DAY + HOUR).expect("spend");
        let cost = spend.cost_usd.map(usd);
        writeln!(out, "spent {} {cost:?} {}", spend.day, spend.unpriced).expect("write");
    }
    let tree = audit(db, &whole()).expect("audit");
    walk(&tree.root, 0, &mut |n, depth| {
        let m = &n.metrics;
        let days = m.by_day.iter().filter(|d| d.cost_usd > 0.0);
        let days: Vec<_> = days
            .map(|d| format!("{}={}", d.key, usd(d.cost_usd)))
            .collect();
        writeln!(
            out,
            "{:depth$}{:?} {} {:?} cost={} tokens={}/{} sessions={} agents={} days={days:?}",
            "",
            n.kind,
            n.key,
            n.label,
            usd(m.cost_usd),
            m.tokens.input,
            m.tokens.output,
            m.sessions,
            m.agents,
        )
        .expect("write");
    });
    let p = performance(db, &century()).expect("performance");
    for a in &p.agents {
        writeln!(
            out,
            "role {} main={} n={} done={} blocked={} failed={} silent={} running={} cost={}",
            a.role,
            a.main,
            a.dispatches,
            a.completed,
            a.blocked,
            a.failed,
            a.no_report,
            a.running,
            usd(a.cost_usd)
        )
        .expect("write");
    }
    out.replace(&model(), "MODEL")
}

/// Each session's, agent's and day's time as stored, and the timeline.
fn times(db: &Connection) -> String {
    let mut out = String::new();
    for sql in [
        "SELECT 'session', session_id, run_ms, active_ms, wait_ms, agent_ms FROM sessions
         ORDER BY session_id",
        "SELECT 'agent', session_id, agent_id, run_ms, wait_ms FROM agents
         ORDER BY session_id, agent_id",
        "SELECT 'cell', session_id, agent_id, day, wall_ms, active_ms, wait_ms, ask_ms
         FROM audit_cells WHERE wall_ms > 0 ORDER BY session_id, agent_id, day",
    ] {
        for row in rows(db, sql) {
            writeln!(out, "time {row}").expect("write");
        }
    }
    for day in audit_timeline(db, &whole(), &[(NodeKind::Root, String::new())]).expect("timeline") {
        let spans: Vec<_> = day
            .spans
            .iter()
            .map(|s| format!("{:?} {}+{}", s.kind, s.start_ms, s.end_ms - s.start_ms))
            .collect();
        if !spans.is_empty() {
            writeln!(out, "day {} {spans:?}", day.day).expect("write");
        }
    }
    out
}

/// The elapsed and working times the Audit and Performance views show.
fn shown(db: &Connection) -> String {
    let mut out = String::new();
    let tree = audit(db, &whole()).expect("audit");
    walk(&tree.root, 0, &mut |n, depth| {
        let m = &n.metrics;
        writeln!(
            out,
            "{:depth$}{:?} {} elapsed={:?} agents={} active={} wait={}",
            "", n.kind, n.key, m.elapsed_ms, m.agent_ms, m.active_ms, m.wait_ms
        )
        .expect("write");
    });
    let p = performance(db, &century()).expect("performance");
    for d in &p.bottleneck.days {
        writeln!(
            out,
            "bottleneck {} {:?} {} {} {} {}",
            d.day, d.repo, d.ask_ms, d.prompt_wait_ms, d.blocked_ms, d.active_ms
        )
        .expect("write");
    }
    out
}

fn expected_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/far_stamps.txt")
}

/// The recorded value of `seed`.
fn expected(seed: u64) -> String {
    let file = fs::read_to_string(expected_path()).expect("the recorded values");
    let file = file.replace("\r\n", "\n");
    let (_, rest) = file
        .split_once(&format!("== seed {seed}\n"))
        .expect("the seed is recorded");
    rest.split("== seed ").next().expect("a section").into()
}

fn read(seed: u64, name: &str) -> String {
    let t = Temp::new(&format!("far-stamps-{name}-{seed}"));
    let db = World::new(seed, false).read(&t);
    if NORMAL.contains(&seed) {
        facts(&db) + &times(&db) + &shown(&db)
    } else {
        facts(&db)
    }
}

/// The first line two dumps differ in.
#[track_caller]
fn same(seed: u64, got: &str, want: &str) {
    for (n, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "seed {seed}, line {n}");
    }
    assert_eq!(got.lines().count(), want.lines().count(), "seed {seed}");
}

/// Records `far_stamps.txt` from the code as it is. Only for a deliberate
/// change of what a store reads out of these histories.
#[test]
#[ignore = "rewrites the recorded values"]
fn record() {
    let mut out = String::new();
    for seed in NORMAL.chain(FAR) {
        write!(out, "== seed {seed}\n{}", read(seed, "record")).expect("write");
    }
    fs::write(expected_path(), out).expect("write");
}

#[test]
fn normal_histories_read_as_recorded() {
    for seed in NORMAL {
        same(seed, &read(seed, "normal"), &expected(seed));
    }
}

/// All that reads differently from the recorded values, per seed: what only
/// the rows on days with no record brought about. The sums over a session,
/// its tokens and its cost are the recorded ones.
const FILLER: [(u64, &str, &str); 10] = [
    // A session counts on its first row, now its subagent's: the main
    // agent's earlier rows were filler.
    (
        100,
        "tokens=5000/500 sessions=1",
        "tokens=5000/500 sessions=0",
    ),
    (
        100,
        "a032 \"Lorem task\" cost=2req tokens=2000/200 sessions=0",
        "a032 \"Lorem task\" cost=2req tokens=2000/200 sessions=1",
    ),
    (
        102,
        "tokens=6000/600 sessions=1",
        "tokens=6000/600 sessions=0",
    ),
    (
        102,
        "\"lorem-mate\" cost=3req tokens=3000/300 sessions=0",
        "\"lorem-mate\" cost=3req tokens=3000/300 sessions=1",
    ),
    (108, "tokens=0/0 sessions=1", "tokens=0/0 sessions=0"),
    (
        108,
        "a054 \"Lorem task\" cost=2req tokens=2000/200 sessions=0",
        "a054 \"Lorem task\" cost=2req tokens=2000/200 sessions=1",
    ),
    // As above, and the row takes its name from the resume, whose row is
    // now the first of the two sessions.
    (
        107,
        "\"04d5cdaa-0000-4000-8000-000000000090\" cost=5req tokens=5000/500 sessions=2",
        "\"a9172bfa-0000-4000-8000-000000000133\" cost=5req tokens=5000/500 sessions=1",
    ),
    (
        107,
        "a105 \"Lorem task\" cost=2req tokens=2000/200 sessions=0",
        "a105 \"Lorem task\" cost=2req tokens=2000/200 sessions=1",
    ),
    // The main agent has no request and no usable time, so no row.
    (
        109,
        "  Agent 9d426203-0000-4000-8000-000000000001/ \"9d426203-0000-4000-8000-000000000001\" \
         cost=0req tokens=0/0 sessions=1 agents=0 days=[]\n  \
         Agent 9d426203-0000-4000-8000-000000000001/a011 \"lorem-mate\" cost=3req \
         tokens=3000/300 sessions=0",
        "  Agent 9d426203-0000-4000-8000-000000000001/a011 \"lorem-mate\" cost=3req \
         tokens=3000/300 sessions=1",
    ),
    // Performance reads no day before year 1, and a failed dispatch's only
    // other rows were filler. Its outcome is stored as before.
    (
        100,
        "n=7 done=2 blocked=2 failed=2",
        "n=6 done=2 blocked=2 failed=1",
    ),
];

#[test]
fn far_stamps_order_match_and_cost_as_recorded() {
    for seed in FAR {
        let mut want = expected(seed);
        for (_, was, now) in FILLER.iter().filter(|(s, ..)| *s == seed) {
            assert_eq!(want.matches(was).count(), 1, "seed {seed}: {was}");
            want = want.replacen(was, now, 1);
        }
        same(seed, &read(seed, "far"), &want);
    }
}

#[test]
fn far_stamps_take_the_time_of_missing_ones_and_no_more_rows_than_days() {
    for seed in FAR {
        let t = Temp::new(&format!("far-stamps-rows-{seed}"));
        let world = World::new(seed, false);
        let (db, order) = world.read_in(&t, None);
        let cells = rows(
            &db,
            "SELECT DISTINCT session_id, day FROM audit_cells WHERE day IS NOT NULL",
        );
        for cell in &cells {
            let (session, day) = cell.split_once(' ').expect("two");
            assert!(
                world.days[session].contains(day),
                "seed {seed}: {session} has a row and no record on {day}, one of {} rows",
                cells.len()
            );
        }
        // No history here lasts a month.
        let tree = audit(&db, &whole()).expect("audit");
        walk(&tree.root, 0, &mut |n, _| {
            let elapsed = n.metrics.elapsed_ms.unwrap_or(0);
            assert!(elapsed < 30 * DAY, "seed {seed}: {} {elapsed}", n.key);
        });
        let t = Temp::new(&format!("far-stamps-missing-{seed}"));
        // In the same order: which copy of a replayed record counts is the
        // first read, and far-off stamps still order that.
        let (missing, _) = World::new(seed, true).read_in(&t, Some(&order));
        same(seed, &times(&db), &times(&missing));
    }
}

// ---- one far stamp at a time ----------------------------------------------

const S: &str = "s-lorem";
const W: &str = "a1";

/// 2026-10-06 at `time`.
fn at(time: &str) -> String {
    format!("2026-10-06T{time}.000Z")
}

fn user(stamp: &str) -> Value {
    json!({"type": "user", "timestamp": stamp, "cwd": "/work/lorem",
        "message": {"role": "user", "content": "Lorem."}})
}

fn request(stamp: &str, id: &str) -> Value {
    json!({"type": "assistant", "timestamp": stamp, "cwd": "/work/lorem", "requestId": id,
        "message": {"id": format!("m-{id}"), "role": "assistant", "model": model(),
            "content": [{"type": "text", "text": "Lorem."}],
            "usage": {"input_tokens": 1000, "output_tokens": 100}}})
}

/// `records` of `S` (its subagent `agent`), from record `from` on.
fn batch(agent: Option<&str>, from: u64, records: &[Value]) -> Batch {
    let project = Path::new("/cfg/projects/-work-lorem");
    let path: Arc<Path> = match agent {
        None => project.join(format!("{S}.jsonl")),
        Some(a) => project.join(format!("{S}/subagents/agent-{a}.jsonl")),
    }
    .into();
    let events = (from..)
        .zip(records)
        .map(|(n, value)| TailEvent::Record {
            path: path.clone(),
            offset: n * 100,
            value: value.clone(),
        })
        .collect();
    Batch {
        path,
        events,
        checkpoint: None,
    }
}

fn built(t: &Temp, main: &[Value], worker: &[Value]) -> (Store, Connection) {
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store.ingest(&batch(None, 0, main)).expect("main");
    store.ingest(&batch(Some(W), 0, worker)).expect("worker");
    let reader = Store::open_reader(t.db()).expect("reader");
    (store, reader)
}

fn elapsed(db: &Connection, kind: NodeKind) -> Vec<Option<i64>> {
    let tree = audit(db, &whole()).expect("audit");
    let mut out = Vec::new();
    walk(&tree.root, 0, &mut |n, _| {
        if n.kind == kind {
            out.push(n.metrics.elapsed_ms);
        }
    });
    out
}

/// The fault as it was found: year 0000 and year 9999 in one transcript.
#[test]
fn a_session_with_both_ends_far_off_lasts_from_its_first_to_its_last_usable_record() {
    for (lo, hi) in [(YEAR_0, YEAR_9999), (EPOCH, LATE)] {
        let t = Temp::new(&format!("far-ends-{}", &lo[..4]));
        let main = [
            request(lo, "r1"),
            user(&at("10:00:00")),
            request(&at("10:03:00"), "r2"),
            request(hi, "r3"),
        ];
        let worker = [
            user(&at("10:01:00")),
            request(lo, "w1"),
            request(&at("10:02:00"), "w2"),
            request(hi, "w3"),
        ];
        let (_store, db) = built(&t, &main, &worker);
        assert_eq!(elapsed(&db, NodeKind::Root), [Some(3 * MIN)], "{lo}");
        assert_eq!(
            rows(&db, "SELECT agent_id, run_ms FROM agents ORDER BY agent_id"),
            [format!("- {}", 3 * MIN), format!("{W} {MIN}")]
        );
        // Each request is on its own day still; the last of 9999 is past
        // the days there are.
        let hi_day = if hi == YEAR_9999 { "none" } else { &hi[..10] };
        assert_eq!(
            rows(
                &db,
                "SELECT agent_id, ifnull(day, 'none'), cost_usd, wall_ms FROM audit_cells
                 ORDER BY agent_id, day IS NULL, day"
            ),
            [
                format!("- {} 1req 0", &lo[..10]),
                format!("- 2026-10-06 1req {}", 3 * MIN),
                format!("- {hi_day} 1req 0"),
                format!("{W} {} 1req 0", &lo[..10]),
                format!("{W} 2026-10-06 1req {MIN}"),
                format!("{W} {hi_day} 1req 0"),
            ]
        );
    }
}

#[test]
fn a_session_with_only_far_stamps_has_a_cost_and_no_time() {
    let t = Temp::new("far-only");
    let (_store, db) = built(
        &t,
        &[user(EPOCH), request(LATE, "r1")],
        &[request(YEAR_0, "w1"), request(YEAR_9999, "w2")],
    );
    assert_eq!(
        rows(
            &db,
            "SELECT run_ms, wait_ms, cost_usd FROM agents ORDER BY agent_id"
        ),
        ["- - 1req", "- - 2req"]
    );
    assert_eq!(
        rows(
            &db,
            "SELECT started_at, run_ms, agent_ms, cost_usd FROM sessions"
        ),
        [format!("{EPOCH} - 0 3req")]
    );
    assert_eq!(rows(&db, "SELECT count(*) FROM audit_cells"), ["3"]);
    let longest = elapsed(&db, NodeKind::Root)[0].unwrap_or(0);
    assert_eq!(longest, 0);
    let root = [(NodeKind::Root, String::new())];
    assert_eq!(audit_timeline(&db, &whole(), &root).expect("timeline"), []);
}

/// An issue closed on 2026-10-06 at noon by the PR of a session that began
/// at 10:00, one of its records far off.
#[test]
fn a_far_stamp_does_not_age_a_closed_issue() {
    for far in [EPOCH, YEAR_9999] {
        let t = Temp::new(&format!("far-issue-{}", &far[..4]));
        let mut store = Store::open_in(t.db(), "UTC").expect("open");
        let named = json!({"type": "custom-title", "customTitle": "ticket-lorem-7"});
        let main = [
            named,
            request(far, "r1"),
            user(&at("10:00:00")),
            request(&at("10:03:00"), "r2"),
        ];
        store.ingest(&batch(None, 0, &main)).expect("main");
        Connection::open(t.db())
            .expect("writer")
            .execute_batch(&format!(
                "INSERT INTO gh_repos (slug) VALUES ('lorem');
                 INSERT INTO gh_issues (repo, number, title, state, state_reason, created_at,
                     closed_at, sub_total, sub_completed)
                 VALUES ('lorem', 7, 'Lorem', 'CLOSED', 'COMPLETED', '{}', '{}', 0, 0);",
                at("09:00:00"),
                at("12:00:00")
            ))
            .expect("issue");
        let db = Store::open_reader(t.db()).expect("reader");
        let head = audit(&db, &whole()).expect("audit").headline;
        assert_eq!(head.issues_closed, 1, "{far}");
        assert_eq!(head.median_elapsed_ms, Some(2 * HOUR), "{far}");
    }
}

/// A blocked dispatch waits from its report to its parent's next prompt,
/// less the parent's own wait for that prompt, here from 10:02:10 on.
#[test]
fn a_blocked_report_with_a_far_answer_has_no_length() {
    for (report, answer, want) in [
        (at("10:02:00"), at("10:05:00"), 10_000),
        (at("10:02:00"), YEAR_9999.to_string(), 0),
        (EPOCH.to_string(), at("10:05:00"), 0),
    ] {
        let t = Temp::new(&format!("far-blocked-{}{}", &report[..4], &answer[..4]));
        let mut world = World::empty(0, false);
        let project = PathBuf::from("projects/-work-lorem");
        let mut dispatch = request(&at("10:00:00"), "r1");
        dispatch["message"]["content"] =
            json!([{"type": "tool_use", "id": "toolu_1", "name": "Agent", "input": {}}]);
        let mut note = user(&at("10:02:10"));
        note["message"]["content"] = json!(format!(
            "<task-notification>\n<task-id>{W}</task-id>\n<status>completed</status>\n\
             </task-notification>"
        ));
        note["origin"] = json!({"kind": "task-notification"});
        let mut prompt = user(&answer);
        prompt["origin"] = json!({"kind": "human"});
        let mut last = request(&report, "w1");
        last["message"]["content"][0]["text"] = json!("NEEDS_CONTEXT: lorem");
        world.files.insert(
            project.join(format!("{S}.jsonl")),
            vec![dispatch, note, prompt],
        );
        let worker = project.join(format!("{S}/subagents/agent-{W}"));
        world
            .files
            .insert(worker.with_extension("jsonl"), vec![last]);
        world.metas.push((
            worker.with_extension("meta.json"),
            json!({"agentType": "recon", "toolUseId": "toolu_1", "spawnDepth": 1}),
        ));
        let db = world.read(&t);
        let p = performance(&db, &century())
            .expect("performance")
            .bottleneck;
        let (waited, reports) = p.days.iter().fold((0, 0), |(ms, n), d| {
            (ms + d.blocked_ms, n + d.blocked_reports)
        });
        assert_eq!((waited, reports), (want, 1), "{report} to {answer}");
    }
}

/// A prompt a far-stamped record ended, or whose own time is far off, has
/// no length; it still counts as a prompt.
#[test]
fn a_permission_wait_with_a_far_end_has_no_length() {
    for (asked, ended, want) in [
        (at("10:00:20"), at("10:00:50"), 30_000),
        (at("10:00:20"), YEAR_9999.to_string(), 0),
        (EPOCH.to_string(), at("10:00:50"), 0),
    ] {
        let t = Temp::new(&format!("far-wait-{}{}", &asked[..4], &ended[..4]));
        let (mut store, db) = built(&t, &[user(&at("10:00:00"))], &[user(&at("10:00:10"))]);
        store
            .apply_hook(&Hook {
                received_ms: ms(&asked),
                event: HookEvent::PermissionRequest {
                    session_id: S.into(),
                    agent_id: Some(W.into()),
                    tool_name: Some("Bash".into()),
                },
            })
            .expect("asks");
        store
            .ingest(&batch(Some(W), 1, &[user(&ended)]))
            .expect("ends");
        let p = performance(&db, &century())
            .expect("performance")
            .bottleneck;
        let (waited, prompts) = p.days.iter().fold((0, 0), |(ms, n), d| {
            (ms + d.permission_ms, n + d.permission_prompts)
        });
        assert_eq!((waited, prompts), (want, 1), "{asked} to {ended}");
        assert_eq!(
            rows(&db, "SELECT start_ms, end_ms FROM permission_waits"),
            [format!("{} {}", ms(&asked), ms(&ended))],
            "stored as it was"
        );
    }
}
