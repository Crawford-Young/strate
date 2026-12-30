//! Records stamped outside 2020 to 2100 (a broken clock, a corrupt line):
//! the record, its tokens and its $ count as any other's, and its stamp is
//! no time, so it stretches no span, day list or wait. Synthetic records in
//! a store in a temp dir, days in UTC.

use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{Value, json};
use strate_core::hooks::{Hook, HookEvent};
use strate_core::store::Store;
use strate_core::store::views::{
    AuditFilter, NodeKind, SearchResult, audit, audit_timeline, performance, search, spend_today,
    tabs,
};
use strate_core::tail::{Batch, TailEvent};
use strate_core::time::parse_timestamp;

mod common;

use common::Temp;

const S: &str = "s-lorem";
const W: &str = "a1";
const YEAR_0: &str = "0000-01-01T00:00:00.000Z";
const EPOCH: &str = "1970-01-01T00:00:00.000Z";
const LATE: &str = "2100-01-01T00:00:00.000Z";
const YEAR_9999: &str = "9999-12-31T23:59:59.999Z";
const MIN: i64 = 60_000;

fn user(stamp: &str) -> Value {
    json!({"type": "user", "timestamp": stamp, "cwd": "/work/lorem",
        "message": {"role": "user", "content": "Lorem."}})
}

/// Request `id`: 100 input and 10 output tokens.
fn request(stamp: &str, id: &str) -> Value {
    json!({"type": "assistant", "timestamp": stamp, "cwd": "/work/lorem", "requestId": id,
        "message": {"id": format!("msg-{id}"), "role": "assistant", "model": "claude-opus-5-5",
            "content": [{"type": "text", "text": "Lorem."}],
            "usage": {"input_tokens": 100, "output_tokens": 10}}})
}

/// `records` of session `S` (its subagent `agent`), 100 bytes apart from
/// record `from` on.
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

/// A store of `S`'s own records and `W`'s, and a reader on it.
fn built(t: &Temp, main: &[Value], worker: &[Value]) -> (Store, Connection) {
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store.ingest(&batch(None, 0, main)).expect("main");
    store.ingest(&batch(Some(W), 0, worker)).expect("worker");
    let reader = Store::open_reader(t.db()).expect("reader");
    (store, reader)
}

/// 2026-10-06 at `time`.
fn at(time: &str) -> String {
    format!("2026-10-06T{time}.000Z")
}

fn ms(stamp: &str) -> i64 {
    parse_timestamp(stamp).expect("a timestamp")
}

/// Three requests of `S`, the second stamped `second`, and two of `W`, the
/// second stamped `worker`.
fn session(second: &str, worker: &str) -> (Vec<Value>, Vec<Value>) {
    let main = vec![
        user(&at("10:00:00")),
        request(&at("10:01:00"), "r1"),
        request(second, "r2"),
        request(&at("10:03:00"), "r3"),
    ];
    let worker = vec![
        user(&at("10:01:10")),
        request(worker, "w1"),
        request(&at("10:02:10"), "w2"),
    ];
    (main, worker)
}

/// Every row of `sql`, as text.
fn rows(db: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = db.prepare(sql).expect("query");
    let columns = stmt.column_count();
    stmt.query_map([], |r| {
        (0..columns)
            .map(|i| r.get::<_, rusqlite::types::Value>(i))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map(|v| format!("{v:?}"))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("rows")
}

/// The stored rollups, without row ids.
fn rollups(db: &Connection) -> Vec<String> {
    [
        "SELECT session_id, started_at, cost_usd, unpriced, run_ms, active_ms, wait_ms, agent_ms
         FROM sessions",
        "SELECT agent_id, cost_usd, unpriced, run_ms, wait_ms, first_ms, last_ms
         FROM agents ORDER BY agent_id",
        "SELECT agent_id, day, model, wall_ms, active_ms, wait_ms, cost_usd, unpriced,
             input_tokens, output_tokens, peer_messages
         FROM audit_cells ORDER BY agent_id, day, model",
    ]
    .iter()
    .flat_map(|sql| rows(db, sql))
    .collect()
}

fn filter(from: &str, to: &str) -> AuditFilter {
    AuditFilter {
        from: from.into(),
        to: to.into(),
        repos: Vec::new(),
    }
}

/// (input tokens, $) of the Audit's root over `from..=to`.
fn spent(db: &Connection, from: &str, to: &str) -> (i64, f64) {
    let root = audit(db, &filter(from, to)).expect("audit").root.metrics;
    (root.tokens.input, root.cost_usd)
}

fn found(db: &Connection) -> Vec<SearchResult> {
    let mut found = search(db, "2026-10-06", 50).expect("search");
    found.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    found
}

#[test]
fn a_far_stamp_stretches_no_time_and_loses_no_money() {
    let clean = Temp::new("far-clean");
    // The far records left where they are, with no time of their own.
    let (main, worker) = session(&at("10:01:00"), &at("10:01:10"));
    let (_store, clean) = built(&clean, &main, &worker);
    let want = rollups(&clean);
    let day = ("2026-10-06", "2026-10-06");
    let (tokens, usd) = spent(&clean, day.0, day.1);
    assert_eq!(tokens, 500);
    assert!(usd > 0.0);

    for (i, (second, first)) in [(EPOCH, LATE), (LATE, EPOCH), (YEAR_0, YEAR_9999)]
        .into_iter()
        .enumerate()
    {
        let t = Temp::new(&format!("far-{i}"));
        let (main, worker) = session(second, first);
        let (_store, db) = built(&t, &main, &worker);
        let cells: i64 = db
            .query_row("SELECT count(*) FROM audit_cells", [], |r| r.get(0))
            .expect("cells");
        assert_eq!(cells, 2, "{second}: one day of each agent");
        assert_eq!(rollups(&db), want, "{second}");
        assert_eq!(spent(&db, day.0, day.1), (tokens, usd), "{second}");
        let today = spend_today(&db, ms(&at("12:00:00"))).expect("today");
        assert_eq!(today.cost_usd, Some(usd), "{second}");
        let elapsed = audit(&db, &filter("2020-01-01", "2100-12-31"))
            .expect("audit")
            .root
            .metrics
            .elapsed_ms;
        assert_eq!(elapsed, Some(3 * MIN), "{second}");
        let days: Vec<String> = audit_timeline(
            &db,
            &filter("0001-01-01", "9999-12-31"),
            &[(NodeKind::Root, String::new())],
        )
        .expect("timeline")
        .into_iter()
        .map(|d| d.day)
        .collect();
        assert_eq!(days, ["2026-10-06"], "{second}");
        // Its text is stored as it came.
        let kept = rows(
            &db,
            "SELECT timestamp FROM events WHERE request_key IN ('r2', 'w1')
             AND json_extract(raw, '$.timestamp') = timestamp ORDER BY request_key",
        );
        assert_eq!(
            kept,
            [second, first].map(|s| format!("[Text({s:?})]")),
            "{second}"
        );
    }
}

#[test]
fn a_far_stamped_request_counts_on_the_day_of_the_record_before_it() {
    let t = Temp::new("far-day");
    let main = [
        // None before it: the first after it.
        request(EPOCH, "r1"),
        user("2026-10-06T10:00:00.000Z"),
        request("2026-10-07T10:00:00.000Z", "r2"),
        request(LATE, "r3"),
        request(EPOCH, "r4"),
        request("2026-10-08T10:00:00.000Z", "r5"),
    ];
    let (_store, db) = built(&t, &main, &[user(&at("10:00:30"))]);
    let tokens: Vec<i64> = ["2026-10-06", "2026-10-07", "2026-10-08"]
        .iter()
        .map(|day| spent(&db, day, day).0)
        .collect();
    assert_eq!(tokens, [100, 300, 100]);
}

#[test]
fn a_session_waiting_for_its_rollup_reads_the_same_span() {
    let (main, worker) = session(EPOCH, LATE);
    let settled = Temp::new("far-settled");
    let (_store, settled) = built(&settled, &main, &worker);
    let want = found(&settled);
    let spans: Vec<_> = want.iter().map(|r| (r.first_ms, r.last_ms)).collect();
    let span = |from: &str, to: &str| (Some(ms(&at(from))), Some(ms(&at(to))));
    assert_eq!(
        spans,
        [span("10:00:00", "10:03:00"), span("10:01:10", "10:02:10")]
    );

    let t = Temp::new("far-stale");
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store.ingest_deferred(&batch(None, 0, &main)).expect("main");
    store
        .ingest_deferred(&batch(Some(W), 0, &worker))
        .expect("worker");
    let db = Store::open_reader(t.db()).expect("reader");
    assert_eq!(found(&db), want, "read from the records");
}

/// `S`'s tokens in, and its cells with a request, per day.
fn by_day(db: &Connection) -> Vec<String> {
    rows(
        db,
        "SELECT day, sum(input_tokens), count(*) FROM audit_cells
         WHERE input_tokens > 0 GROUP BY day ORDER BY day",
    )
}

#[test]
fn an_agent_with_only_far_stamps_counts_near_its_sessions_main_agent() {
    let t = Temp::new("far-worker");
    let main = [
        user(&at("10:00:00")),
        request("2026-10-08T10:00:00.000Z", "r1"),
    ];
    let worker = [user(EPOCH), request(EPOCH, "w1"), request(YEAR_9999, "w2")];
    let (_store, db) = built(&t, &main, &worker);
    assert_eq!(
        by_day(&db),
        [
            r#"[Text("2026-10-06"), Integer(100), Integer(1)]"#,
            r#"[Text("2026-10-08"), Integer(200), Integer(2)]"#,
        ]
    );
}

#[test]
fn a_session_with_only_far_stamps_has_no_time_and_keeps_its_cost() {
    // The last day jiff can place in every zone.
    let last = "9999-12-30T00:00:00.000Z";
    let main = [user(EPOCH), request(LATE, "r1"), request(last, "r2")];
    let worker = [user(LATE), request(EPOCH, "w1")];
    let t = Temp::new("far-only");
    let (_store, db) = built(&t, &main, &worker);
    // Each request on its own day, with no cell for the days between.
    let cells = [
        r#"[Text("1970-01-01"), Integer(100), Integer(1)]"#,
        r#"[Text("2100-01-01"), Integer(100), Integer(1)]"#,
        r#"[Text("9999-12-30"), Integer(100), Integer(1)]"#,
    ];
    assert_eq!(by_day(&db), cells);
    assert_eq!(
        rows(&db, "SELECT count(*), sum(wall_ms) FROM audit_cells"),
        ["[Integer(3), Integer(0)]"]
    );
    assert_eq!(spent(&db, "0001-01-01", "9999-12-31").0, 300);
    assert_eq!(
        rows(
            &db,
            "SELECT first_ms, last_ms, run_ms, cost_usd > 0 FROM agents ORDER BY agent_id"
        ),
        ["[Null, Null, Null, Integer(1)]"; 2]
    );
    // Neither stretches a list of days, nor when waits were first recorded.
    let all = filter("0001-01-01", "9999-12-31");
    let days = audit_timeline(&db, &all, &[(NodeKind::Root, String::new())]).expect("timeline");
    assert_eq!(days, []);
    let p = performance(&db, &all).expect("performance");
    assert_eq!(p.bottleneck.permission_waits.recorded_since, None);
    // Sessions are matched and ordered by the stamp; a tab shows no start.
    assert_eq!(
        rows(&db, "SELECT started_at, run_ms FROM sessions"),
        [format!("[Text({EPOCH:?}), Null]")]
    );
    for tab in tabs(&db).expect("tabs") {
        assert_eq!(tab.started_at, None);
    }
}

#[test]
fn a_far_stamped_record_does_not_end_a_permission_wait() {
    let t = Temp::new("far-wait");
    let (mut store, db) = built(&t, &[user(&at("10:00:00"))], &[user(&at("10:00:10"))]);
    let asked = ms(&at("10:00:20"));
    store
        .apply_hook(&Hook {
            received_ms: asked,
            event: HookEvent::PermissionRequest {
                session_id: S.into(),
                agent_id: Some(W.into()),
                tool_name: Some("Bash".into()),
            },
        })
        .expect("asks");
    let wait = |db: &Connection| rows(db, "SELECT start_ms, end_ms FROM permission_waits");
    store
        .ingest(&batch(Some(W), 1, &[user(YEAR_9999)]))
        .expect("far");
    assert_eq!(wait(&db), [format!("[Integer({asked}), Null]")]);
    // The next record's time is the agent's.
    store
        .ingest(&batch(Some(W), 2, &[user(&at("10:00:50"))]))
        .expect("next");
    let ended = ms(&at("10:00:50"));
    assert_eq!(wait(&db), [format!("[Integer({asked}), Integer({ended})]")]);
}

/// Running is judged by the store's newest record and the agent's own.
#[test]
fn a_far_stamp_does_not_move_the_clock_running_is_judged_by() {
    for (i, (main_last, worker_last)) in [(YEAR_9999, None), (EPOCH, Some(LATE))]
        .into_iter()
        .enumerate()
    {
        let t = Temp::new(&format!("far-running-{i}"));
        let main = [user(&at("10:00:00")), user(main_last)];
        let mut worker = vec![user(&at("10:00:10")), request(&at("10:01:00"), "w1")];
        worker.extend(worker_last.map(user));
        let (_store, db) = built(&t, &main, &worker);
        let p = performance(&db, &filter("2026-10-06", "2026-10-06")).expect("performance");
        let running: i64 = p.agents.iter().map(|a| a.running).sum();
        assert_eq!(running, 1, "{main_last}");
    }
}

/// Rows an earlier build stored under a far stamp stay as they are until
/// the session's next record.
#[test]
fn stored_rows_of_a_far_stamp_go_at_the_sessions_next_record() {
    let (main, worker) = session(EPOCH, LATE);
    let next = [user(&at("10:04:00"))];
    let clean = Temp::new("far-stored-clean");
    let (mut store, clean) = built(&clean, &main, &worker);
    store.ingest(&batch(None, 9, &next)).expect("next");

    let t = Temp::new("far-stored");
    let (store, db) = built(&t, &main, &worker);
    drop(store);
    Connection::open(t.db())
        .expect("writer")
        .execute_batch(
            "UPDATE sessions SET started_at = '1970-01-01T00:00:00.000Z', run_ms = 1791280980000;
             UPDATE agents SET first_ms = 0;
             INSERT INTO audit_cells (session_id, day, wall_ms, active_ms, wait_ms, unpriced,
                 input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
             VALUES ('s-lorem', '1970-01-01', 1, 0, 0, 0, 0, 0, 0, 0);",
        )
        .expect("an earlier build's rows");
    let stored = rollups(&db);
    let mut store = Store::open_in(t.db(), "UTC").expect("reopen");
    assert_eq!(rollups(&db), stored, "opening rewrites nothing");
    store.ingest(&batch(None, 9, &next)).expect("next");
    assert_eq!(rollups(&db), rollups(&clean));
}

/// GitHub's own stamps are not a broken clock's.
#[test]
fn a_revert_merged_before_2020_still_counts() {
    let t = Temp::new("far-github");
    let (_store, db) = built(&t, &[user(&at("10:00:00"))], &[]);
    Connection::open(t.db())
        .expect("writer")
        .execute_batch(
            "INSERT INTO gh_repos (slug) VALUES ('lorem');
             INSERT INTO gh_reverts (repo, number, merged_at)
             VALUES ('lorem', 1, '2019-06-01T10:00:00Z');",
        )
        .expect("revert");
    let p = performance(&db, &filter("2019-06-01", "2019-06-01")).expect("performance");
    assert_eq!(p.waste.reverted_prs, 1);
}
