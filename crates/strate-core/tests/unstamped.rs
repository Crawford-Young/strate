//! Which day a dispatch counts on when some of its records have no usable
//! timestamp: the local days from its first stamped record to its last, so
//! one with a stamped prompt and an unstamped reply counts on the prompt's
//! day, with its outcome or report and no cost, tokens or time. (One stamped
//! in full, all at one instant, still counts on none.) Checked over random
//! histories in the Audit and Performance reads, with every other figure
//! held to what those reads gave before the rule. Every transcript is
//! synthetic and every db lives in a temp dir.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{Timestamp, tz::TimeZone};
use rusqlite::Connection;
use serde_json::{Value, json};
use strate_core::discovery::discover;
use strate_core::store::Store;
use strate_core::store::views::{
    AgentRow, Audit, AuditFilter, AuditNode, NodeKind, Performance, audit, performance,
};
use strate_core::tail::{Batch, Checkpoint, FileIdentity, TailEvent};
use strate_core::time::local_day;

mod common;

use common::Temp;

const TORONTO: &str = "America/Toronto";
const HAIKU: &str = "claude-haiku-4-5";
const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
/// 2026-10-01T04:00:00Z: midnight in Toronto. Records are stamped at 30 s
/// past a minute, so none is on a midnight.
const T0: i64 = 1_790_827_200_000 + 30_000;
const ALL: (&str, &str) = ("2026-09-01", "2026-11-30");

/// SplitMix64: the histories of a seed never change.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as i64
    }

    fn one_in(&mut self, n: i64) -> bool {
        self.below(n) == 0
    }
}

/// How a made-up worker ended.
#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Completed,
    Blocked,
    Failed,
    Killed,
    /// Its result came back in the foreground: finished, no notification.
    Returned,
    /// Nothing says it finished.
    Silent,
}

/// A worker as generated: what the reads must say of it.
#[derive(Debug)]
struct Worker {
    /// `<session>/<agent>`, its Audit node's key.
    key: String,
    end: End,
    /// The local days of its first and last stamped record; `None` with no
    /// stamped record.
    days: Option<(String, String)>,
    /// One stamped record and no request with it: a dispatch the rule adds.
    bare: bool,
}

fn stamp(ms: i64) -> String {
    Timestamp::from_millisecond(ms)
        .expect("in range")
        .to_string()
}

fn user(uuid: String, at: i64, content: Value) -> Value {
    json!({"type": "user", "uuid": uuid, "timestamp": stamp(at), "message": {"content": content}})
}

/// An assistant text record: a priced request, or (`model` `<synthetic>`) an
/// error message, which carries no usage the store counts.
fn says(uuid: String, at: i64, model: &str, text: &str) -> Value {
    json!({"type": "assistant", "uuid": uuid, "requestId": format!("req-{uuid}"),
        "timestamp": stamp(at), "message": {"id": format!("msg-{uuid}"), "model": model,
            "usage": {"input_tokens": 1000, "output_tokens": 200},
            "content": [{"type": "text", "text": text}]}})
}

fn notified(uuid: String, at: i64, agent: &str, status: &str) -> Value {
    let text = format!(
        "<task-notification>\n<task-id>{agent}</task-id>\n<status>{status}</status>\n\
         </task-notification>"
    );
    let mut r = user(uuid, at, text.into());
    r["origin"] = json!({"kind": "task-notification"});
    r
}

/// A prompt you typed.
fn typed(uuid: String, at: i64) -> Value {
    let mut r = user(uuid, at, "Amet.".into());
    r["origin"] = json!({"kind": "human"});
    r
}

/// The main agent's dispatch `id`, and its result: with `launched`, only that
/// the worker started.
fn dispatch(id: &str, at: i64) -> Value {
    json!({"type": "assistant", "uuid": format!("{id}-call"), "timestamp": stamp(at),
        "message": {"id": format!("msg-{id}"), "model": "<synthetic>",
            "content": [{"type": "tool_use", "id": id, "name": "Agent", "input": {}}]}})
}

fn result(id: &str, at: i64, launched: bool) -> Value {
    let mut r = user(
        format!("{id}-result"),
        at,
        json!([{"type": "tool_result", "tool_use_id": id, "content": "Lorem."}]),
    );
    r["toolUseResult"] = json!({"status": if launched { "async_launched" } else { "completed" }});
    r
}

/// Writes and ingests `path`'s records; a worker's meta.json ties it to its
/// `dispatch`.
fn ingest(store: &mut Store, path: &Path, dispatch: Option<&str>, records: Vec<Value>) {
    std::fs::create_dir_all(path.parent().expect("a dir")).expect("dir");
    let text: String = records.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(path, text).expect("transcript");
    if let Some(id) = dispatch {
        let meta = json!({"agentType": "impl", "toolUseId": id});
        std::fs::write(path.with_extension("meta.json"), meta.to_string()).expect("meta");
    }
    store.ingest(&batch(path, records)).expect("ingest");
}

/// Reads the agent graph off the files [`ingest`] wrote.
fn finish(t: &Temp, mut store: Store) -> Connection {
    store
        .ingest_graph(&discover(t.path()).expect("discover"))
        .expect("graph");
    drop(store);
    Store::open_reader(t.db()).expect("reader")
}

fn transcript(t: &Temp, sid: &str, agent: Option<&str>) -> PathBuf {
    let project = t.path().join("projects").join("-work-lorem");
    match agent {
        None => project.join(format!("{sid}.jsonl")),
        Some(a) => project
            .join(sid)
            .join("subagents")
            .join(format!("agent-{a}.jsonl")),
    }
}

/// `lines` as one batch, each record 100 bytes past the last.
fn batch(path: &Path, lines: Vec<Value>) -> Batch {
    let path: Arc<Path> = path.into();
    let offset = lines.len() as u64 * 100;
    let events = lines.into_iter().enumerate().map(|(i, value)| {
        let path = path.clone();
        TailEvent::Record {
            path,
            offset: i as u64 * 100,
            value,
        }
    });
    Batch {
        events: events.collect(),
        path: path.clone(),
        checkpoint: Some(Checkpoint {
            offset,
            identity: FileIdentity {
                volume: 0,
                index: 0,
            },
            check: None,
        }),
    }
}

/// Takes the usable stamp off some of `records`: often off every reply.
fn drop_stamps(rng: &mut Rng, records: &mut [Value]) {
    let replies = rng.one_in(2);
    for (i, r) in records.iter_mut().enumerate() {
        if !(replies && i > 0 || rng.one_in(4)) {
            continue;
        }
        match rng.below(4) {
            0 => r["timestamp"] = json!("not a time"),
            1 => r["timestamp"] = json!(""),
            _ => drop(r.as_object_mut().expect("a record").remove("timestamp")),
        }
    }
}

/// A made-up history: 1 to 3 sessions, two in three on an issue, each with
/// 1 to 5 workers of any outcome, over about a week. Every worker has a
/// prompt and at least one reply; with `holes`, some records have no usable
/// stamp.
fn history(t: &Temp, seed: u64, holes: bool) -> (Connection, Vec<Worker>) {
    let tz = TimeZone::get(TORONTO).expect("zone");
    let mut rng = Rng(seed);
    // Holes come from a stream of their own: a seed has the same workers
    // with and without them.
    let mut hole = Rng(!seed);
    let mut store = Store::open_in(t.db(), TORONTO).expect("open");
    let mut workers = Vec::new();
    for s in 0..=rng.below(3) {
        let sid = format!("5e55e1e1-0000-4000-8000-0000000000a{s}");
        let start = T0 + rng.below(4 * DAY / MIN) * MIN;
        let mut main = Vec::new();
        if !rng.one_in(3) {
            main.push(json!({"type": "custom-title", "customTitle": format!("issue_lorem-{s}")}));
        }
        main.push(user(format!("{s}-p"), start, "Lorem.".into()));
        main.push(says(format!("{s}-r"), start + MIN, HAIKU, "Ipsum."));
        for w in 0..=rng.below(5) {
            let agent = format!("a{s}{w}00000000000001");
            let id = |n: i64| format!("{s}-{w}-{n}");
            let mut at = start + (1 + rng.below(2 * 24 * 60)) * MIN;
            let ends = [
                End::Completed,
                End::Blocked,
                End::Failed,
                End::Killed,
                End::Returned,
                End::Silent,
            ];
            let began = at;
            let end = ends[rng.below(6) as usize];
            let mut records = vec![user(id(0), at, "Dolor.".into())];
            let replies = 1 + rng.below(4);
            for n in 1..=replies {
                let longest = if rng.one_in(4) { 900 } else { 9 };
                at += (1 + rng.below(longest)) * MIN;
                let model = if rng.one_in(3) { "<synthetic>" } else { HAIKU };
                let text = match end {
                    End::Blocked if n == replies => "NEEDS_CONTEXT: sit amet.",
                    _ => "Sit amet.",
                };
                records.push(says(id(n), at, model, text));
            }
            let status = match end {
                End::Completed | End::Blocked => Some("completed"),
                End::Failed => Some("failed"),
                End::Killed => Some("killed"),
                End::Returned | End::Silent => None,
            };
            let call = format!("toolu-{s}-{w}");
            main.push(dispatch(&call, began));
            main.push(match end {
                End::Returned => result(&call, at + MIN, false),
                _ => result(&call, began + 1000, true),
            });
            main.extend(status.map(|status| notified(id(99), at + MIN, &agent, status)));
            if !rng.one_in(3) {
                let next = at + (2 + rng.below(90)) * MIN;
                main.push(typed(id(100), next));
            }
            if holes {
                drop_stamps(&mut hole, &mut records);
            }
            let stamped: Vec<(i64, bool)> = records
                .iter()
                .filter_map(|r| {
                    let at = r["timestamp"].as_str()?.parse::<Timestamp>().ok()?;
                    Some((at.as_millisecond(), r["message"]["model"] == HAIKU))
                })
                .collect();
            let days: Vec<String> = stamped
                .iter()
                .filter_map(|&(at, _)| local_day(&tz, at))
                .collect();
            workers.push(Worker {
                key: format!("{sid}/{agent}"),
                end,
                days: days.first().cloned().zip(days.last().cloned()),
                bare: matches!(stamped[..], [(_, false)]),
            });
            ingest(
                &mut store,
                &transcript(t, &sid, Some(&agent)),
                Some(&call),
                records,
            );
        }
        // The title first, then in order of time.
        main.sort_by(|a, b| a["timestamp"].as_str().cmp(&b["timestamp"].as_str()));
        ingest(&mut store, &transcript(t, &sid, None), None, main);
    }
    (finish(t, store), workers)
}

fn read(db: &Connection, from: &str, to: &str) -> (Audit, Performance) {
    let filter = AuditFilter {
        from: from.into(),
        to: to.into(),
        repos: Vec::new(),
    };
    (
        audit(db, &filter).expect("audit"),
        performance(db, &filter).expect("performance"),
    )
}

/// The keys of the subagent nodes under `node`, each checked to count one
/// agent.
fn worker_nodes(node: &AuditNode, out: &mut Vec<String>) {
    // A main agent's key ends in its charge, or in `/` with none.
    let last = node.key.rsplit('/').next().unwrap_or_default();
    if node.kind == NodeKind::Agent && last.starts_with('a') {
        assert_eq!(node.metrics.agents, 1, "{}", node.key);
        out.push(node.key.clone());
    }
    for child in &node.children {
        worker_nodes(child, out);
    }
}

/// How `workers` count in a Performance read: all, completed, blocked,
/// failed, and never notified (running or not).
fn tally<'a>(workers: impl Iterator<Item = &'a Worker>) -> [i64; 5] {
    let mut out = [0; 5];
    for w in workers {
        out[0] += 1;
        out[match w.end {
            End::Completed => 1,
            End::Blocked => 2,
            End::Failed | End::Killed => 3,
            End::Returned | End::Silent => 4,
        }] += 1;
    }
    out
}

fn counted(p: &Performance) -> [i64; 5] {
    let mut out = [0; 5];
    for a in &p.agents {
        out[0] += a.dispatches;
        out[1] += a.completed;
        out[2] += a.blocked;
        out[3] += a.failed;
        out[4] += a.no_report + a.running;
    }
    assert_eq!(out[0], p.waste.dispatches);
    assert_eq!(out[2], p.waste.blocked);
    out
}

#[test]
fn a_dispatch_counts_once_in_any_range_with_a_day_of_its_stamped_records() {
    let mut late = 0;
    for seed in 0..60 {
        let t = Temp::new(&format!("unstamped-{seed}"));
        let holes = seed % 4 != 0;
        let (db, workers) = history(&t, seed, holes);
        let mut ranges = vec![(ALL.0.to_string(), ALL.1.to_string())];
        for (first, last) in workers.iter().filter_map(|w| w.days.as_ref()) {
            // Just its days, and its first and last alone.
            ranges.extend([(first, last), (first, first), (last, last)].map(|(a, b)| {
                late += i64::from(a != b);
                (a.clone(), b.clone())
            }));
        }
        for (from, to) in ranges {
            let within = |w: &&Worker| {
                w.days
                    .as_ref()
                    .is_some_and(|(first, last)| *first <= to && *last >= from)
            };
            let at = format!("seed {seed}, {from}..{to}: {workers:#?}");
            let (a, p) = read(&db, &from, &to);
            let mut nodes = Vec::new();
            worker_nodes(&a.root, &mut nodes);
            let want: BTreeSet<&str> = workers
                .iter()
                .filter(within)
                .map(|w| w.key.as_str())
                .collect();
            assert_eq!(nodes.len(), want.len(), "one node each, {at}");
            assert_eq!(
                nodes.iter().map(String::as_str).collect::<BTreeSet<_>>(),
                want,
                "{at}"
            );
            assert_eq!(a.root.metrics.agents, want.len() as i64, "{at}");
            assert_eq!(counted(&p), tally(workers.iter().filter(within)), "{at}");
        }
    }
    assert!(late > 0, "some workers run over midnight");
}

/// What the reads say that the rule must leave alone: sessions, $ (in
/// 1e-6), tokens, elapsed min, agent min, active min, waiting min, then the
/// spend and prompt waits (min) of the Performance days.
fn figures(a: &Audit, p: &Performance) -> [i64; 9] {
    let m = &a.root.metrics;
    let micro = |usd: f64| (usd * 1e6).round() as i64;
    [
        m.sessions,
        micro(m.cost_usd),
        m.tokens.input + m.tokens.output,
        m.elapsed_ms.unwrap_or(0) / MIN,
        m.agent_ms / MIN,
        m.active_ms / MIN,
        m.wait_ms / MIN,
        micro(p.outcome.days.iter().map(|d| d.spend_usd).sum()),
        p.bottleneck
            .days
            .iter()
            .map(|d| d.prompt_wait_ms)
            .sum::<i64>()
            / MIN,
    ]
}

/// How the dispatches ended: all, completed, blocked, failed, no report,
/// running, then the Bottleneck's blocked reports and blocked min.
fn endings(p: &Performance) -> [i64; 8] {
    let days = &p.bottleneck.days;
    let sum = |of: fn(&AgentRow) -> i64| p.agents.iter().map(of).sum::<i64>();
    [
        sum(|a| a.dispatches),
        sum(|a| a.completed),
        sum(|a| a.blocked),
        sum(|a| a.failed),
        sum(|a| a.no_report),
        sum(|a| a.running),
        days.iter().map(|d| d.blocked_reports).sum(),
        days.iter().map(|d| d.blocked_ms).sum::<i64>() / MIN,
    ]
}

/// What the rule adds to [`endings`]: each bare dispatch, how it ended, and
/// a blocked one's report. One the store never heard finish has no outcome
/// yet, however old its prompt; and no blocked time, as nothing says when it
/// went quiet.
fn added(workers: &[Worker]) -> [i64; 8] {
    let mut out = [0; 8];
    for w in workers.iter().filter(|w| w.bare) {
        out[0] += 1;
        out[match w.end {
            End::Completed => 1,
            End::Blocked => 2,
            End::Failed | End::Killed => 3,
            End::Returned => 4,
            End::Silent => 5,
        }] += 1;
        out[6] += i64::from(w.end == End::Blocked);
    }
    out
}

/// Per seed, [`figures`] and [`endings`] with every stamp in place, then with
/// holes, as main at a16799b (before the rule) read them.
type Reading = ([i64; 9], [i64; 8]);
const MAIN: [(Reading, Reading); 12] = [
    (
        (
            [3, 34000, 20400, 5880, 1233, 128, 20, 34000, 20],
            [8, 2, 1, 1, 4, 0, 1, 1],
        ),
        (
            [3, 22000, 13200, 5081, 289, 81, 13, 22000, 13],
            [6, 2, 0, 1, 3, 0, 0, 0],
        ),
    ),
    (
        (
            [1, 4000, 2400, 2707, 11, 18, 5, 4000, 5],
            [1, 0, 1, 0, 0, 0, 1, 1],
        ),
        (
            [1, 4000, 2400, 2707, 11, 18, 5, 4000, 5],
            [1, 0, 1, 0, 0, 0, 1, 1],
        ),
    ),
    (
        (
            [1, 6000, 3600, 2223, 1293, 21, 3, 6000, 3],
            [3, 0, 1, 1, 0, 1, 1, 28],
        ),
        (
            [1, 2000, 1200, 1759, 457, 15, 0, 2000, 0],
            [1, 0, 1, 0, 0, 0, 1, 28],
        ),
    ),
    (
        (
            [1, 18000, 10800, 3115, 2173, 52, 5, 18000, 5],
            [5, 3, 0, 1, 1, 0, 0, 0],
        ),
        (
            [1, 12000, 7200, 3067, 2156, 35, 5, 12000, 5],
            [4, 2, 0, 1, 1, 0, 0, 0],
        ),
    ),
    (
        (
            [2, 34000, 20400, 2802, 2013, 86, 0, 34000, 0],
            [6, 2, 0, 2, 2, 0, 0, 0],
        ),
        (
            [2, 26000, 15600, 2560, 887, 53, 0, 26000, 0],
            [5, 2, 0, 1, 2, 0, 0, 0],
        ),
    ),
    (
        (
            [3, 42000, 25200, 7113, 5165, 147, 27, 42000, 27],
            [11, 1, 5, 3, 2, 0, 5, 147],
        ),
        (
            [3, 16000, 9600, 4461, 1855, 72, 8, 16000, 8],
            [5, 0, 2, 2, 1, 0, 2, 81],
        ),
    ),
    (
        (
            [2, 30000, 18000, 3134, 1549, 97, 17, 30000, 17],
            [7, 1, 1, 4, 1, 0, 1, 0],
        ),
        (
            [2, 22000, 13200, 2576, 1126, 70, 17, 22000, 17],
            [4, 0, 1, 2, 1, 0, 0, 0],
        ),
    ),
    (
        (
            [3, 46000, 27600, 4314, 4506, 129, 15, 46000, 15],
            [10, 3, 1, 3, 2, 1, 1, 1],
        ),
        (
            [3, 24000, 14400, 2478, 2385, 67, 15, 24000, 15],
            [4, 2, 0, 1, 1, 0, 0, 0],
        ),
    ),
    (
        (
            [3, 42000, 25200, 4468, 2481, 123, 9, 42000, 9],
            [10, 2, 2, 4, 2, 0, 2, 69],
        ),
        (
            [3, 20000, 12000, 4468, 1216, 70, 9, 20000, 9],
            [7, 2, 1, 2, 2, 0, 1, 39],
        ),
    ),
    (
        (
            [1, 16000, 9600, 2087, 1348, 41, 3, 16000, 3],
            [4, 0, 1, 1, 2, 0, 1, 15],
        ),
        (
            [1, 2000, 1200, 0, 0, 8, 3, 2000, 3],
            [0, 0, 0, 0, 0, 0, 0, 0],
        ),
    ),
    (
        (
            [1, 8000, 4800, 602, 281, 13, 0, 8000, 0],
            [1, 0, 0, 1, 0, 0, 0, 0],
        ),
        (
            [1, 2000, 1200, 0, 0, 1, 0, 2000, 0],
            [0, 0, 0, 0, 0, 0, 0, 0],
        ),
    ),
    (
        (
            [3, 30000, 18000, 4494, 2306, 76, 0, 30000, 0],
            [8, 3, 2, 0, 3, 0, 2, 2409],
        ),
        (
            [3, 14000, 8400, 4403, 1069, 32, 0, 14000, 0],
            [2, 2, 0, 0, 0, 0, 0, 0],
        ),
    ),
];

#[test]
fn everything_but_the_new_dispatches_reads_as_before() {
    let (mut got, mut want) = (Vec::new(), Vec::new());
    let mut new = [0; 8];
    for seed in 100..112 {
        let t = Temp::new(&format!("as-before-{seed}"));
        let (db, _) = history(&t, seed, false);
        let (a, p) = read(&db, ALL.0, ALL.1);
        let t = Temp::new(&format!("as-before-holes-{seed}"));
        let (db, workers) = history(&t, seed, true);
        let (b, q) = read(&db, ALL.0, ALL.1);
        got.push((
            (figures(&a, &p), endings(&p)),
            (figures(&b, &q), endings(&q)),
        ));
        let add = added(&workers);
        let (all, (holed, mut ends)) = MAIN[seed as usize - 100];
        for i in 0..add.len() {
            ends[i] += add[i];
            new[i] += add[i];
        }
        want.push((all, (holed, ends)));
    }
    assert_eq!(got, want);
    assert!(new[..7].iter().all(|&n| n > 0), "every ending: {new:?}");
}

/// The worker of a session that opened 2026-10-02 09:50, dispatched at 10:00
/// and answered at 14:05, that replied at 14:00 with `at` as the stamp; two
/// hours later the session goes on. Its Performance.
fn answered(name: &str, at: Option<&str>, status: Option<&str>) -> Performance {
    let t = Temp::new(name);
    let sid = "5e55e1e1-0000-4000-8000-0000000000c1";
    let agent = "ac000000000000001";
    let ten = T0 + DAY + 10 * 60 * MIN;
    let mut reply = says("w-1".into(), ten + 240 * MIN, HAIKU, "NEEDS_CONTEXT: sit.");
    match at {
        Some(at) => reply["timestamp"] = at.into(),
        None => drop(reply.as_object_mut().expect("a record").remove("timestamp")),
    }
    let mut main = vec![
        user("p".into(), ten - 10 * MIN, "Lorem.".into()),
        dispatch("toolu-1", ten),
        result("toolu-1", ten + 1000, true),
    ];
    main.extend(status.map(|s| notified("n".into(), ten + 241 * MIN, agent, s)));
    main.push(typed("q".into(), ten + 245 * MIN));
    main.push(says("r".into(), ten + 365 * MIN, HAIKU, "Dolor."));
    let mut store = Store::open_in(t.db(), TORONTO).expect("open");
    let records = vec![user("w-0".into(), ten, "Dolor.".into()), reply];
    ingest(
        &mut store,
        &transcript(&t, sid, Some(agent)),
        Some("toolu-1"),
        records,
    );
    ingest(&mut store, &transcript(&t, sid, None), None, main);
    read(&finish(&t, store), "2026-10-02", "2026-10-02").1
}

#[test]
fn an_unstamped_blocked_reply_is_a_report_with_no_blocked_time() {
    let stamped = stamp(T0 + DAY + 14 * 60 * MIN);
    let read = |name, at| endings(&answered(name, at, Some("completed")));
    // To the notification at 14:01; then the session waits for your prompt.
    assert_eq!(read("blocked", Some(&stamped)), [1, 0, 1, 0, 0, 0, 1, 1]);
    let unknown = [1, 0, 1, 0, 0, 0, 1, 0];
    assert_eq!(read("blocked-missing", None), unknown);
    assert_eq!(read("blocked-empty", Some("")), unknown);
    assert_eq!(read("blocked-junk", Some("not a time")), unknown);
}

/// Its prompt's age says nothing of a worker whose reply has no stamp.
#[test]
fn an_unstamped_reply_with_no_outcome_is_not_yet_a_missing_report() {
    let stamped = stamp(T0 + DAY + 14 * 60 * MIN);
    let read = |name, at, status| endings(&answered(name, at, status));
    let (no_report, running) = ([1, 0, 0, 0, 1, 0, 0, 0], [1, 0, 0, 0, 0, 1, 0, 0]);
    assert_eq!(read("quiet", Some(&stamped), None), no_report);
    assert_eq!(read("quiet-missing", None, None), running);
    assert_eq!(read("quiet-junk", Some("not a time"), None), running);
    // Notified with a status that is no outcome: finished all the same.
    assert_eq!(read("quiet-finished", None, Some("stopped")), no_report);
}

/// A session with $1 of work on `lab`#1, closed, and three empty worker
/// cells: `a1` (failed) charged #2, closed, and `a2` (no outcome yet) charged
/// #3, open, each with an unstamped reply; and `a3`, stamped in full and
/// never answered.
const ELSEWHERE: &str = "
    INSERT INTO sessions (session_id, path, started_at) VALUES
        ('s1', '/p/s1.jsonl', '2026-10-02T10:00:00.000Z');
    INSERT INTO charges (id, key, kind, repo, number) VALUES
        (1, 'issue_lab-1', 'issue', 'lab', 1), (2, 'issue_lab-2', 'issue', 'lab', 2),
        (3, 'issue_lab-3', 'issue', 'lab', 3);
    INSERT INTO agents (session_id, agent_id, kind, outcome, own_charge, own_charge_source) VALUES
        ('s1', NULL, 'orchestrator', NULL, 1, 'name'), ('s1', 'a1', 'subagent', 'failed', 2, 'name'),
        ('s1', 'a2', 'subagent', NULL, 3, 'name'), ('s1', 'a3', 'subagent', NULL, 3, 'name');
    INSERT INTO events (session_id, agent_id, file, byte_offset, raw, timestamp, type) VALUES
        ('s1', NULL, '/p/s1.jsonl', 0, '{}', '2026-10-02T10:00:00.000Z', 'user'),
        ('s1', NULL, '/p/s1.jsonl', 1, '{}', '2026-10-02T10:30:00.000Z', 'assistant'),
        ('s1', 'a1', '/p/a1.jsonl', 0, '{}', '2026-10-02T10:20:00.000Z', 'user'),
        ('s1', 'a1', '/p/a1.jsonl', 1, '{}', NULL, 'assistant'),
        ('s1', 'a2', '/p/a2.jsonl', 0, '{}', '2026-10-02T10:25:00.000Z', 'user'),
        ('s1', 'a2', '/p/a2.jsonl', 1, '{}', 'not a time', 'assistant'),
        ('s1', 'a3', '/p/a3.jsonl', 0, '{}', '2026-10-02T10:26:00.000Z', 'user'),
        ('s1', 'a3', '/p/a3.jsonl', 1, '{}', NULL, 'mode');
    INSERT INTO audit_cells (session_id, agent_id, day, model, wall_ms, active_ms, wait_ms,
        cost_usd, unpriced, input_tokens, output_tokens, cache_read_tokens,
        cache_write_tokens) VALUES
        ('s1', NULL, '2026-10-02', 'm', 1800000, 1800000, 0, 1.0, 0, 10, 1, 0, 0),
        ('s1', 'a1', NULL, 'm', 0, 0, 0, 4.0, 0, 10, 1, 0, 0),
        ('s1', 'a1', '2026-10-02', NULL, 0, 0, 0, NULL, 0, 0, 0, 0, 0),
        ('s1', 'a2', '2026-10-02', NULL, 0, 0, 0, NULL, 0, 0, 0, 0, 0),
        ('s1', 'a3', '2026-10-02', NULL, 0, 0, 0, NULL, 0, 0, 0, 0, 0);
    INSERT INTO gh_repos (slug, owner, name, fetched_at) VALUES ('lab', 'example', 'lab', 1);
    INSERT INTO gh_issues (repo, number, title, state, state_reason, created_at, closed_at,
        parent, sub_total, sub_completed) VALUES
        ('lab', 1, 'Lorem', 'CLOSED', 'COMPLETED', '2026-10-01T00:00:00Z', '2026-10-02T11:00:00Z', NULL, 0, 0),
        ('lab', 2, 'Ipsum', 'CLOSED', 'COMPLETED', '2026-10-01T00:00:00Z', '2026-10-02T12:00:00Z', NULL, 0, 0),
        ('lab', 3, 'Dolor', 'OPEN', NULL, '2026-10-01T00:00:00Z', NULL, NULL, 0, 0);
";

#[test]
fn an_unstamped_reply_adds_its_dispatch_and_nothing_else() {
    let load = |name: &str, more: &str| {
        let t = Temp::new(name);
        drop(Store::open_in(t.db(), "UTC").expect("open"));
        let db = Connection::open(t.db()).expect("raw");
        db.execute_batch(ELSEWHERE).expect("rows");
        db.execute_batch(more).expect("more");
        read(&db, "2026-10-02", "2026-10-02")
    };
    let (mut a, p) = load("elsewhere", "");
    let (without, q) = load(
        "elsewhere-without",
        "DELETE FROM audit_cells WHERE agent_id IS NOT NULL",
    );

    let mut nodes = Vec::new();
    worker_nodes(&a.root, &mut nodes);
    assert_eq!(nodes, ["s1/a1", "s1/a2"]);
    assert_eq!(p.waste.dispatches, 2);
    assert_eq!(p.agents.iter().map(|a| a.failed).sum::<i64>(), 1);

    // Not #2's close, #3 being open, a session, a slice or the $4 of the
    // reply with no day.
    assert_eq!(a.root.metrics.agents, 2);
    a.root.metrics.agents = 0;
    assert_eq!(json!(a.root.metrics), json!(without.root.metrics));
    assert_eq!(json!(a.headline), json!(without.headline));
    assert_eq!(json!(p.outcome), json!(q.outcome));
}
