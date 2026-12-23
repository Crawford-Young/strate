//! Performance inputs (#51) over the synthetic `tests/fixtures/perf-home`:
//! each dispatch's outcome from its task notifications and final report,
//! follow-ups by SendMessage, context peaks, and the API-error and
//! SendMessage columns of `events`, and the performance read over them
//! with the GitHub cache from `tests/fixtures/github/perf-home.json`; and a
//! background dispatch's state on the canvas from its launch to its
//! notification (#42). Every db lives in a temp dir.

use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use strate_core::cost::context_pct;
use strate_core::discovery::discover;
use strate_core::github::{Runner, refresh};
use strate_core::hooks::{Hook, HookEvent};
use strate_core::registry::{RegistryEvent, parse_snapshot};
use strate_core::store::Store;
use strate_core::store::views::{
    self, AgentState, AuditFilter, Performance, PermissionWaits, Tokens, performance,
};
use strate_core::tail::{Batch, Checkpoint, FileIdentity, TailEvent};
use strate_core::time::parse_timestamp;

const SID: &str = "5e55e1e1-0000-4000-8000-0000000000e1";
/// perf-1 again on 2026-10-05: issue #1's earlier work.
const G2: &str = "5e55e1e1-0000-4000-8000-0000000000e2";
/// perf-3 on 2026-10-13: b7 (no report) and b8 (running).
const G3: &str = "5e55e1e1-0000-4000-8000-0000000000e3";
/// Never named, G3's /clear successor: Unlinked.
const G4: &str = "5e55e1e1-0000-4000-8000-0000000000e4";
const B: [&str; 6] = [
    "a6000000000000001",
    "a6000000000000002",
    "a6000000000000003",
    "a6000000000000004",
    "a6000000000000005",
    "a6000000000000006",
];

mod common;

use common::{Temp, batch, fixture_home, records, transcripts as transcripts_in};

fn root() -> PathBuf {
    fixture_home("perf-home")
}

/// Every transcript under `root/projects`, sorted: the orchestrator first.
fn transcripts() -> Vec<PathBuf> {
    transcripts_in(&root())
}

/// Lines `range` of `path` as one batch, each a record at its byte offset,
/// checkpointed at the end of the last: a transcript as it grows.
fn lines(path: &Path, range: Range<usize>) -> Batch {
    let (events, ends): (Vec<_>, Vec<_>) = records(path, range).into_iter().unzip();
    Batch {
        path: path.into(),
        events,
        checkpoint: Some(Checkpoint {
            offset: ends.last().copied().unwrap_or(0),
            identity: FileIdentity {
                volume: 0,
                index: 0,
            },
            check: None,
        }),
    }
}

/// The discovery graph, then each transcript as one batch in `order`.
fn build(t: &Temp, order: &[PathBuf]) -> Connection {
    build_home(t, &root(), order)
}

/// The same over the home at `root`.
fn build_home(t: &Temp, root: &Path, order: &[PathBuf]) -> Connection {
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store
        .ingest_graph(&discover(root).expect("discover"))
        .expect("graph");
    for path in order {
        store.ingest(&batch(path)).expect("ingest");
    }
    drop(store);
    Connection::open(t.db()).expect("db")
}

/// An agent's (outcome, followups, context_peak_pct); `None` is the
/// orchestrator.
type Perf = (Option<String>, Option<i64>, Option<f64>);

fn perf(db: &Connection, agent: Option<&str>) -> Perf {
    db.query_row(
        "SELECT outcome, followups, context_peak_pct FROM agents
         WHERE session_id = ?1 AND agent_id IS ?2",
        params![SID, agent],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .expect("agent")
}

fn outcomes(db: &Connection) -> Vec<Option<String>> {
    B.iter().map(|b| perf(db, Some(b)).0).collect()
}

fn event_column(db: &Connection, column: &str, uuid: &str) -> Option<String> {
    db.query_row(
        &format!("SELECT {column} FROM events WHERE uuid = ?1"),
        [uuid],
        |r| r.get(0),
    )
    .optional()
    .expect(column)
    .flatten()
}

#[test]
fn an_outcome_is_the_worst_notified_status_and_a_needs_context_report_is_blocked() {
    let t = Temp::new("outcomes");
    let db = build(&t, &transcripts());
    let s = |v: &str| Some(v.to_string());
    // b1 completed four times over; b2 completed then failed; b3 killed; b4
    // completed with a NEEDS_CONTEXT: line in its handback; b5 completed,
    // quoting NEEDS_CONTEXT mid-line in its last text; b6 never notified.
    assert_eq!(
        outcomes(&db),
        vec![
            s("completed"),
            s("failed"),
            s("killed"),
            s("blocked"),
            s("completed"),
            None
        ]
    );
    assert_eq!(perf(&db, None).0, None, "the orchestrator has no outcome");
}

#[test]
fn notifications_are_read_from_their_carriers_only() {
    let t = Temp::new("carriers");
    let db = build(&t, &transcripts());
    let rows = |task: &str| -> Vec<(Option<String>, Option<String>)> {
        db.prepare(
            "SELECT type, notification_status FROM events
             WHERE notification_task = ?1 ORDER BY timestamp, byte_offset",
        )
        .expect("rows")
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<rusqlite::Result<_>>()
        .expect("rows")
    };
    let row = |kind: &str, status: &str| (Some(kind.to_string()), Some(status.to_string()));
    // Two queue operations, the queued_command attachment and the prompt.
    assert_eq!(
        rows(B[0]),
        vec![
            row("queue-operation", "completed"),
            row("queue-operation", "completed"),
            row("attachment", "completed"),
            row("user", "completed"),
        ]
    );
    // A typed-looking prompt with no origin is a notification by its text.
    assert_eq!(rows(B[2]), vec![row("user", "killed")]);
    // Quoted in a Bash command and its output: not a notification.
    assert_eq!(rows(B[5]), vec![]);
    // A background shell's is stored, and matches no agent.
    assert_eq!(rows("bshell001"), vec![row("queue-operation", "failed")]);
}

#[test]
fn followups_count_send_messages_by_agent_id_or_name() {
    let t = Temp::new("followups");
    let db = build(&t, &transcripts());
    // b1 by id from the orchestrator; b2 (perf-helper) by name from the
    // orchestrator and from b1; "nobody" matches no agent.
    let followups: Vec<Option<i64>> = B.iter().map(|b| perf(&db, Some(b)).1).collect();
    assert_eq!(
        followups,
        vec![Some(1), Some(2), Some(0), Some(0), Some(0), Some(0)]
    );
    assert_eq!(
        perf(&db, None).1,
        None,
        "the orchestrator is not followed up"
    );
    assert_eq!(
        event_column(&db, "message_to", "g-23").as_deref(),
        Some(r#"["perf-helper","nobody"]"#)
    );
    assert_eq!(
        event_column(&db, "message_to", "g-21").as_deref(),
        Some(r#"["a6000000000000001"]"#)
    );
    assert_eq!(event_column(&db, "message_to", "g-18"), None);
}

#[test]
fn the_context_peak_is_the_deepest_request_not_the_latest() {
    let t = Temp::new("peak");
    let db = build(&t, &transcripts());
    // b1: input 1000 + cache read 99000 = 100k, then 500 + 9500 = 10k.
    let sonnet = |depth| context_pct(depth, "claude-sonnet-5-5").expect("window");
    let (_, _, peak) = perf(&db, Some(B[0]));
    assert_eq!(peak, Some(sonnet(100_000)));
    let latest: f64 = db
        .query_row(
            "SELECT context_pct FROM agents WHERE agent_id = ?1",
            [B[0]],
            |r| r.get(0),
        )
        .expect("latest");
    assert_eq!(latest, sonnet(10_000));
    // Every orchestrator request is 1000 input + 10000 cache read.
    let opus = context_pct(11_000, "claude-opus-5-5").expect("window");
    assert_eq!(perf(&db, None).2, Some(opus));
}

#[test]
fn api_errors_split_into_prompt_too_long_and_other() {
    let t = Temp::new("api-errors");
    let db = build(&t, &transcripts());
    assert_eq!(
        event_column(&db, "api_error", "g-24").as_deref(),
        Some("prompt_too_long")
    );
    assert_eq!(
        event_column(&db, "api_error", "g-25").as_deref(),
        Some("other")
    );
    let flagged: i64 = db
        .query_row(
            "SELECT count(*) FROM events WHERE api_error IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(flagged, 2);
}

#[test]
fn any_ingest_order_converges() {
    let t = Temp::new("order-fwd");
    let forward = build(&t, &transcripts());
    let r = Temp::new("order-rev");
    let mut reversed: Vec<PathBuf> = transcripts();
    reversed.reverse();
    let backward = build(&r, &reversed);
    let all = |db: &Connection| -> Vec<Perf> {
        std::iter::once(None)
            .chain(B.iter().map(|b| Some(*b)))
            .map(|a| perf(db, a))
            .collect()
    };
    assert_eq!(all(&forward), all(&backward));
}

#[test]
fn opening_a_store_from_an_older_rollup_version_backfills_every_column() {
    let t = Temp::new("backfill");
    let db = build(&t, &transcripts());
    let want = outcomes(&db);
    db.execute_batch(
        "UPDATE events SET notification_task = NULL, notification_status = NULL,
             message_to = NULL, api_error = NULL;
         UPDATE agents SET outcome = NULL, followups = NULL, context_peak_pct = NULL;
         UPDATE meta SET value = '2' WHERE key = 'rollup';",
    )
    .expect("an older store");
    drop(db);
    drop(Store::open_in(t.db(), "UTC").expect("reopen"));
    let db = Connection::open(t.db()).expect("db");
    assert_eq!(outcomes(&db), want);
    assert_eq!(perf(&db, Some(B[1])).1, Some(2));
    assert_eq!(
        event_column(&db, "api_error", "g-24").as_deref(),
        Some("prompt_too_long")
    );
}

/// Each dispatch's state on perf-1's canvas (its chain's tab, named by its
/// charge), in `B` order: `None` once done, as the canvas leaves a
/// finished worker to the Audit (#81).
fn states(reader: &Connection) -> Vec<Option<AgentState>> {
    let rows = views::workstreams(reader).expect("workstreams");
    let graph = rows
        .iter()
        .filter(|w| w.name == "issue_perf-1")
        .filter_map(|w| views::live_graph(reader, w.id).expect("query"))
        .find(|g| g.session_id == SID)
        .expect("perf-1's graph");
    B.iter()
        .map(|b| {
            let agent = graph
                .agents
                .iter()
                .find(|a| a.agent_id.as_deref() == Some(b))?;
            assert_ne!(agent.state, AgentState::Done, "{b} drawn done");
            Some(agent.state)
        })
        .collect()
}

#[test]
fn a_background_dispatch_works_from_its_launch_until_its_notification() {
    const WORKING: Option<AgentState> = Some(AgentState::Working);
    let t = Temp::new("background");
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store
        .ingest_graph(&discover(&root()).expect("discover"))
        .expect("graph");
    let entry = format!(
        r#"[{{"pid":4101,"cwd":"/work/perf","kind":"interactive","startedAt":1791000000000,
             "sessionId":"{SID}","name":"perf-1","status":"busy"}}]"#
    );
    store
        .apply_registry(&[RegistryEvent::Appeared {
            entry: parse_snapshot(entry.as_bytes()).expect("entry").remove(0),
            at_ms: 1000,
        }])
        .expect("live");
    let reader = Store::open_reader(t.db()).expect("reader");
    let main = root().join(format!("projects/-work-perf/{SID}.jsonl"));
    let b1 = root().join(format!(
        "projects/-work-perf/{SID}/subagents/agent-{}.jsonl",
        B[0]
    ));

    // The title, the prompt, b1's dispatch and its immediate launch result.
    store.ingest(&lines(&main, 0..4)).expect("launch");
    assert_eq!(states(&reader)[0], WORKING, "a launch result is no answer");
    // b1's transcript grows: its task, then two requests.
    for n in 0..3 {
        store.ingest(&lines(&b1, n..n + 1)).expect("b1 grows");
        assert_eq!(states(&reader)[0], WORKING, "b1 record {n}");
    }
    // The other launches, then every notification: b6 is never notified.
    store
        .ingest(&lines(&main, 4..usize::MAX))
        .expect("notifications");
    assert_eq!(
        states(&reader),
        [None, None, None, None, None, WORKING],
        "a notification of any status ends a dispatch"
    );
    // b6's SubagentStop hook ends it too.
    store
        .apply_hook(&Hook {
            received_ms: 2000,
            event: HookEvent::SubagentStop {
                session_id: SID.into(),
                agent_id: B[5].into(),
                agent_type: Some("implementer".into()),
            },
        })
        .expect("stop");
    assert_eq!(states(&reader), [None; 6]);
}

/// The store built from every transcript, with `perf`'s GitHub cache
/// (`gh api user`, then the issues query).
fn built(t: &Temp) -> Connection {
    drop(build(t, &transcripts()));
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github");
    let mut script = ["user.json", "perf-home.json"]
        .map(|f| dir.join(f))
        .into_iter();
    let mut runner: Runner = Box::new(move |_| match script.next() {
        Some(path) => fs::read(path),
        None => Err(io::Error::other("script exhausted")),
    });
    refresh(&mut store, &mut runner, &["perf"], 1).expect("gh refresh");
    drop(store);
    Connection::open(t.db()).expect("db")
}

fn filter(from: &str, to: &str, repos: &[&str]) -> AuditFilter {
    AuditFilter {
        from: from.into(),
        to: to.into(),
        repos: repos.iter().map(|r| r.to_string()).collect(),
    }
}

/// The 2026-10-06..13 read, over every repo or `repos`.
fn read(db: &Connection, repos: &[&str]) -> Performance {
    performance(db, &filter("2026-10-06", "2026-10-13", repos)).expect("performance")
}

/// `total(column)` over the `audit_cells` rows matching `filter` (SQL).
fn cells_total(db: &Connection, column: &str, filter: &str) -> f64 {
    db.query_row(
        &format!("SELECT total({column}) FROM audit_cells WHERE {filter}"),
        [],
        |r| r.get(0),
    )
    .expect(column)
}

fn usd(db: &Connection, filter: &str) -> f64 {
    cells_total(db, "cost_usd", filter)
}

fn ms(db: &Connection, column: &str, filter: &str) -> i64 {
    cells_total(db, column, filter) as i64
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn sessions(ids: &[&str]) -> String {
    let quoted: Vec<String> = ids.iter().map(|id| format!("'{id}'")).collect();
    format!("session_id IN ({})", quoted.join(", "))
}

#[test]
fn a_closed_issue_counts_on_its_close_day_at_its_whole_life_cost() {
    let t = Temp::new("outcome");
    let db = built(&t);
    let o = read(&db, &[]).outcome;
    let perf1 = sessions(&[SID, G2]);
    let life = usd(&db, &perf1);
    let oct6 = usd(&db, &sessions(&[SID]));
    assert!(
        life > oct6,
        "G2's 10-05 work is outside the range but in the cost"
    );

    let days: Vec<&str> = o.days.iter().map(|d| d.day.as_str()).collect();
    assert_eq!(
        days,
        [
            "2026-10-06",
            "2026-10-07",
            "2026-10-08",
            "2026-10-09",
            "2026-10-10",
            "2026-10-11",
            "2026-10-12",
            "2026-10-13"
        ]
    );
    let d = &o.days[0];
    assert_eq!((d.issues_closed, d.prs_merged), (1, 1));
    assert!(d.usd_per_closed_issue.is_some_and(|u| close(u, life)));
    assert!(d.usd_per_merged_pr.is_some_and(|u| close(u, life)));
    assert_eq!(
        d.active_ms_per_closed_issue,
        Some(ms(
            &db,
            "active_ms",
            &format!("agent_id IS NULL AND {perf1}")
        )),
        "orchestrator time only"
    );
    assert!(close(d.spend_usd, oct6));
    let d = &o.days[7];
    assert_eq!((d.issues_closed, d.prs_merged), (0, 0));
    assert_eq!(d.usd_per_closed_issue, None);
    assert_eq!(d.active_ms_per_closed_issue, None);
    assert_eq!(d.usd_per_merged_pr, None);
    assert!(close(d.spend_usd, usd(&db, &sessions(&[G3, G4]))));
    let quiet = &o.days[3];
    assert_eq!((quiet.issues_closed, quiet.prs_merged), (0, 0));
    assert_eq!(quiet.spend_usd, 0.0, "a day with nothing is still a point");

    assert!(close(o.unlinked_usd, usd(&db, &sessions(&[G4]))));
    assert_eq!(o.unlinked_charges, 1);
    assert!(close(o.open_usd, usd(&db, &sessions(&[G3]))));
    assert_eq!(o.open_issues, 1);

    // Closed on 10-06: a range that ends before it has no closed issue.
    let before = performance(&db, &filter("2026-10-01", "2026-10-05", &[])).expect("read");
    assert!(before.outcome.days.iter().all(|d| d.issues_closed == 0));
}

#[test]
fn outcome_has_one_point_per_calendar_day_of_any_range_across_dst() {
    let t = Temp::new("outcome-days");
    let db = built(&t);
    drop(Store::open_in(t.db(), "America/Toronto").expect("reopen in Toronto"));
    let days = |from: &str, to: &str| -> Vec<String> {
        let o = performance(&db, &filter(from, to, &[]))
            .expect("read")
            .outcome;
        o.days.into_iter().map(|d| d.day).collect()
    };
    // The store is in Toronto, whose clocks go back on 2026-11-01 (a 25 h
    // day) and forward on 2026-03-08 (23 h): each is one day, in order,
    // whatever its length.
    assert_eq!(
        days("2026-10-30", "2026-11-03"),
        [
            "2026-10-30",
            "2026-10-31",
            "2026-11-01",
            "2026-11-02",
            "2026-11-03"
        ]
    );
    assert_eq!(
        days("2026-03-07", "2026-03-09"),
        ["2026-03-07", "2026-03-08", "2026-03-09"]
    );
    // Issue #1 closes, and its PR merges, at 23:30 local on the last
    // hour-repeating day (04:30Z the next UTC day), then on the 23 h day.
    let close_at = |iso: &str| {
        db.execute(
            "UPDATE gh_issues SET closed_at = ?1 WHERE repo = 'perf' AND number = 1",
            [iso],
        )
        .expect("close");
        db.execute(
            "UPDATE gh_prs SET merged_at = ?1 WHERE repo = 'perf' AND issue = 1",
            [iso],
        )
        .expect("merge");
    };
    let closed_on = |from: &str, to: &str| -> Vec<(String, i64, i64)> {
        let o = performance(&db, &filter(from, to, &[]))
            .expect("read")
            .outcome;
        let on = |d: &strate_core::store::views::OutcomeDay| {
            (d.day.clone(), d.issues_closed, d.prs_merged)
        };
        o.days.iter().map(on).filter(|d| d.1 + d.2 > 0).collect()
    };
    close_at("2026-11-02T04:30:00.000Z");
    assert_eq!(
        closed_on("2026-10-30", "2026-11-03"),
        [("2026-11-01".to_string(), 1, 1)]
    );
    close_at("2026-03-09T03:30:00.000Z");
    assert_eq!(
        closed_on("2026-03-07", "2026-03-09"),
        [("2026-03-08".to_string(), 1, 1)]
    );
    assert_eq!(days("2026-10-13", "2026-10-13"), ["2026-10-13"]);
    assert_eq!(days("2026-09-14", "2026-10-13").len(), 30);
    assert!(days("2026-10-13", "2026-10-12").is_empty());
}

#[test]
fn agents_roll_up_per_role_and_model_with_root_agent_rows_flagged() {
    let t = Temp::new("agents");
    let db = built(&t);
    let p = read(&db, &[]);
    let rows: Vec<(&str, &str, bool)> = p
        .agents
        .iter()
        .map(|a| (a.role.as_str(), a.model.as_str(), a.main))
        .collect();
    // No name in perf-home parses to a role: main agents read `main`, the
    // subagents their type.
    assert_eq!(
        rows,
        [
            ("main", "claude-opus-5-5", true),
            ("implementer", "claude-sonnet-5-5", false),
        ]
    );
    let range = "day BETWEEN '2026-10-06' AND '2026-10-13'";
    let o = &p.agents[0];
    assert_eq!(
        (o.dispatches, o.completed, o.followups, o.usd_per_dispatch),
        (0, 0, 0, None)
    );
    assert!(close(
        o.cost_usd,
        usd(&db, &format!("agent_id IS NULL AND {range}"))
    ));
    // Every main agent request reads 10000 cached of 11000 input tokens.
    assert!(
        o.cache_hit_pct
            .is_some_and(|h| close(h, 100.0 * 10.0 / 11.0))
    );
    let i = &p.agents[1];
    // b1 b5 completed, b4 blocked, b2 failed, b3 killed, b6 b7 never
    // notified, b8 still running.
    assert_eq!(
        (
            i.dispatches,
            i.completed,
            i.blocked,
            i.failed,
            i.no_report,
            i.running
        ),
        (8, 2, 1, 2, 2, 1)
    );
    assert_eq!(i.followups, 3);
    let subagents = format!("agent_id IS NOT NULL AND {range}");
    let sub = usd(&db, &subagents);
    assert!(close(i.cost_usd, sub));
    assert!(i.usd_per_dispatch.is_some_and(|u| close(u, sub / 8.0)));
    let tokens = |column: &str| ms(&db, column, &subagents);
    assert_eq!(
        i.tokens,
        Tokens {
            input: tokens("input_tokens"),
            output: tokens("output_tokens"),
            cache_read: tokens("cache_read_tokens"),
            cache_write: tokens("cache_write_tokens"),
        }
    );
}

#[test]
fn the_bottleneck_splits_your_time_per_day_and_repo_with_a_blocked_proxy() {
    let t = Temp::new("bottleneck");
    let db = built(&t);
    let b = read(&db, &[]).bottleneck;
    // No hook ever recorded a permission prompt.
    assert_eq!(
        b.permission_waits,
        PermissionWaits {
            recorded_since: None,
            open: 0
        }
    );
    assert!(
        b.days
            .iter()
            .all(|d| d.permission_ms == 0 && d.permission_prompts == 0)
    );
    let keys: Vec<(&str, Option<&str>)> = b
        .days
        .iter()
        .map(|d| (d.day.as_str(), d.repo.as_deref()))
        .collect();
    assert_eq!(
        keys,
        [
            ("2026-10-06", Some("perf")),
            ("2026-10-13", Some("perf")),
            ("2026-10-13", None),
        ]
    );
    let oct6 = &b.days[0];
    let main = format!("agent_id IS NULL AND session_id = '{SID}' AND day = '2026-10-06'");
    // The AskUserQuestion 10:13:00 to its answer 10:14:00.
    assert_eq!(oct6.ask_ms, 60_000);
    assert_eq!(
        oct6.prompt_wait_ms,
        ms(&db, "wait_ms", &main) - ms(&db, "ask_ms", &main)
    );
    assert_eq!(oct6.active_ms, ms(&db, "active_ms", &main));
    // b4's last record 10:01:05 to the orchestrator's next dispatch, its
    // SendMessage at 10:10:00 (b4's own notification is no answer).
    assert_eq!((oct6.blocked_ms, oct6.blocked_reports), (535_000, 1));
    assert!(
        b.days[1..]
            .iter()
            .all(|d| d.blocked_ms == 0 && d.blocked_reports == 0)
    );
}

#[test]
fn waste_counts_rework_and_errors_in_the_range() {
    let t = Temp::new("waste");
    let db = built(&t);
    let w = read(&db, &[]).waste;
    // SendMessage: to b1 by id, to perf-helper twice, to nobody.
    assert_eq!((w.followups, w.send_messages), (3, 4));
    assert_eq!((w.dispatches, w.blocked, w.no_report), (8, 1, 2));
    let top = w.no_report_top.expect("a top no-report lane");
    assert_eq!(
        (top.role.as_str(), top.model.as_str(), top.count),
        ("implementer", "claude-sonnet-5-5", 2)
    );
    assert_eq!((w.compactions, w.clears), (1, 1));
    let deepest = w.deepest_peak.expect("a peak");
    let b8 = context_pct(850_000, "claude-sonnet-5-5").expect("window");
    assert_eq!(deepest.model, "claude-sonnet-5-5");
    assert!(close(deepest.pct, b8));
    assert_eq!(w.context_peaks_over_80, 1);
    assert_eq!((w.api_retries, w.api_errors, w.prompt_too_long), (1, 2, 1));
    assert_eq!((w.reopened_issues, w.reverted_prs, w.repos), (1, 1, 1));

    // From 10-07: none of the 10-06 work, so no follow-up, compaction, API
    // error, reopened issue (#1's work is all before) or revert (merged
    // 10-06); G3's retry and G4's /clear remain.
    let later = performance(&db, &filter("2026-10-07", "2026-10-13", &[]))
        .expect("read")
        .waste;
    assert_eq!(
        (later.followups, later.send_messages, later.compactions),
        (0, 0, 0)
    );
    assert_eq!(
        (later.api_errors, later.api_retries, later.clears),
        (0, 1, 1)
    );
    assert_eq!(
        (later.reopened_issues, later.reverted_prs, later.dispatches),
        (0, 0, 2)
    );
}

#[test]
fn the_repo_filter_applies_to_every_section() {
    let t = Temp::new("repos");
    let db = built(&t);
    let p = read(&db, &["perf"]);
    assert_eq!(
        (p.outcome.unlinked_usd, p.outcome.unlinked_charges),
        (0.0, 0)
    );
    assert!(close(
        p.outcome.days[7].spend_usd,
        usd(&db, &sessions(&[G3]))
    ));
    assert!(
        p.bottleneck
            .days
            .iter()
            .all(|d| d.repo.as_deref() == Some("perf"))
    );
    assert_eq!(p.waste.clears, 0, "the /clear successor is Unlinked");
    assert_eq!(p.waste.repos, 1);

    let none = read(&db, &["other"]);
    assert!(
        none.outcome
            .days
            .iter()
            .all(|d| d.spend_usd == 0.0 && d.issues_closed == 0)
    );
    assert_eq!((none.outcome.open_issues, none.outcome.open_usd), (0, 0.0));
    assert!(none.agents.is_empty() && none.bottleneck.days.is_empty());
    let w = &none.waste;
    assert_eq!(
        (w.dispatches, w.send_messages, w.compactions, w.api_retries),
        (0, 0, 0, 0)
    );
    assert_eq!((w.reopened_issues, w.reverted_prs, w.repos), (0, 0, 0));
    assert!(w.deepest_peak.is_none() && w.no_report_top.is_none());
}

#[test]
fn the_repo_filter_takes_the_empty_slug_as_unlinked() {
    let t = Temp::new("unlinked");
    let db = built(&t);
    let all = read(&db, &[]);
    let p = read(&db, &[""]);
    assert!(p.outcome.unlinked_usd > 0.0);
    assert_eq!(
        (p.outcome.unlinked_usd, p.outcome.unlinked_charges),
        (all.outcome.unlinked_usd, all.outcome.unlinked_charges)
    );
    assert!(close(
        p.outcome.days.iter().map(|d| d.spend_usd).sum(),
        p.outcome.unlinked_usd
    ));
    assert!(!p.bottleneck.days.is_empty());
    assert!(p.bottleneck.days.iter().all(|d| d.repo.is_none()));
    assert_eq!(p.waste.repos, 0, "no GitHub repo is Unlinked");
}

#[test]
fn performance_serializes_in_camel_case_and_a_bad_day_is_an_error() {
    let t = Temp::new("json");
    let db = built(&t);
    let json = serde_json::to_value(read(&db, &[])).expect("json");
    assert_eq!(
        json["bottleneck"]["permissionWaits"],
        serde_json::json!({ "recordedSince": null, "open": 0 })
    );
    assert_eq!(json["bottleneck"]["days"][0]["permissionMs"], 0);
    assert_eq!(json["bottleneck"]["days"][0]["permissionPrompts"], 0);
    assert!(json["outcome"]["days"][0]["usdPerClosedIssue"].is_number());
    assert_eq!(
        json["waste"]["noReportTop"],
        serde_json::json!({ "role": "implementer", "model": "claude-sonnet-5-5", "count": 2 })
    );
    assert!(json["agents"][1]["cacheHitPct"].is_number());
    assert_eq!(
        (&json["agents"][0]["role"], &json["agents"][0]["main"]),
        (&serde_json::json!("main"), &serde_json::json!(true))
    );
    let row = json["agents"][0].as_object().expect("row");
    assert!(!row.contains_key("agentType") && !row.contains_key("orchestrator"));
    assert!(!row.contains_key("root"), "#110's key, now main");
    assert_eq!(json["waste"]["contextPeaksOver80"], 1);
    assert!(performance(&db, &filter("October", "2026-10-13", &[])).is_err());
}

fn at(iso: &str) -> i64 {
    parse_timestamp(iso).expect("timestamp")
}

fn permission(iso: &str, session: &str, agent_id: Option<&str>) -> Hook {
    asking(iso, session, agent_id, "Bash")
}

fn asking(iso: &str, session: &str, agent_id: Option<&str>, tool: &str) -> Hook {
    Hook {
        received_ms: at(iso),
        event: HookEvent::PermissionRequest {
            session_id: session.into(),
            agent_id: agent_id.map(Into::into),
            tool_name: Some(tool.into()),
        },
    }
}

/// The registry listing `session` busy at `iso`: its orchestrator's
/// permission prompt is answered.
fn busy(iso: &str, session: &str, pid: u32) -> RegistryEvent {
    let entry = parse_snapshot(
        format!(
            r#"[{{"pid":{pid},"cwd":"/work/perf","kind":"interactive","startedAt":1791000000000,
                "sessionId":"{session}","status":"busy"}}]"#
        )
        .as_bytes(),
    )
    .expect("entry")
    .remove(0);
    RegistryEvent::Appeared {
        entry,
        at_ms: at(iso),
    }
}

/// (day, repo, permission ms, permission prompts) of each bottleneck row.
fn permission_rows(p: &Performance) -> Vec<(String, Option<String>, i64, i64)> {
    p.bottleneck
        .days
        .iter()
        .map(|d| {
            (
                d.day.clone(),
                d.repo.clone(),
                d.permission_ms,
                d.permission_prompts,
            )
        })
        .collect()
}

fn row(day: &str, repo: Option<&str>, ms: i64, prompts: i64) -> (String, Option<String>, i64, i64) {
    (day.into(), repo.map(Into::into), ms, prompts)
}

#[test]
fn permission_waits_count_on_the_day_they_started_in_their_charge_repo() {
    let t = Temp::new("permission");
    drop(built(&t));
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    // G2 (10-05, before the range): 10 s.
    store
        .apply_hook(&permission("2026-10-05T09:00:10.000Z", G2, None))
        .expect("g2");
    store
        .apply_registry(&[busy("2026-10-05T09:00:20.000Z", G2, 4102)])
        .expect("g2 busy");
    // The orchestrator: 2 min; its dispatch b1: 15 s, until it stopped.
    store
        .apply_hook(&permission("2026-10-06T10:05:00.000Z", SID, None))
        .expect("sid");
    store
        .apply_registry(&[busy("2026-10-06T10:07:00.000Z", SID, 4101)])
        .expect("sid busy");
    store
        .apply_hook(&permission("2026-10-06T10:00:30.000Z", SID, Some(B[0])))
        .expect("b1");
    store
        .apply_hook(&Hook {
            received_ms: at("2026-10-06T10:00:45.000Z"),
            event: HookEvent::SubagentStop {
                session_id: SID.into(),
                agent_id: B[0].into(),
                agent_type: None,
            },
        })
        .expect("b1 stop");
    // Questions and plan approvals are ask time already: b2's answered
    // AskUserQuestion and b3's open ExitPlanMode count nowhere here.
    store
        .apply_hook(&asking(
            "2026-10-06T10:02:00.000Z",
            SID,
            Some(B[1]),
            "AskUserQuestion",
        ))
        .expect("b2 asks");
    store
        .apply_hook(&Hook {
            received_ms: at("2026-10-06T10:09:00.000Z"),
            event: HookEvent::SubagentStop {
                session_id: SID.into(),
                agent_id: B[1].into(),
                agent_type: None,
            },
        })
        .expect("b2 stop");
    store
        .apply_hook(&asking(
            "2026-10-06T10:03:00.000Z",
            SID,
            Some(B[2]),
            "ExitPlanMode",
        ))
        .expect("b3 plans");
    // G3 (perf-3) still waiting: its request comes after both links'
    // transcripts were stored and no batch follows, so neither its own
    // reply (10:20) nor G4's first record (10:30) ends it (#78). G4
    // (Unlinked) 30 s.
    store
        .apply_hook(&permission("2026-10-13T10:00:00.000Z", G3, None))
        .expect("g3");
    store
        .apply_hook(&permission("2026-10-13T10:30:10.000Z", G4, None))
        .expect("g4");
    store
        .apply_registry(&[busy("2026-10-13T10:30:40.000Z", G4, 4104)])
        .expect("g4 busy");
    drop(store);
    let db = Connection::open(t.db()).expect("db");

    let all = read(&db, &[]);
    assert_eq!(
        permission_rows(&all),
        [
            row("2026-10-06", Some("perf"), 135_000, 2),
            row("2026-10-13", Some("perf"), 0, 1),
            row("2026-10-13", None, 30_000, 1),
        ]
    );
    let since = Some("2026-10-05".to_string());
    assert_eq!(
        all.bottleneck.permission_waits,
        PermissionWaits {
            recorded_since: since.clone(),
            open: 1
        }
    );

    let perf = read(&db, &["perf"]);
    assert_eq!(
        permission_rows(&perf),
        [
            row("2026-10-06", Some("perf"), 135_000, 2),
            row("2026-10-13", Some("perf"), 0, 1),
        ]
    );
    assert_eq!(perf.bottleneck.permission_waits.open, 1);

    let other = read(&db, &["other"]);
    assert!(other.bottleneck.days.is_empty());
    assert_eq!(
        other.bottleneck.permission_waits,
        PermissionWaits {
            recorded_since: since,
            open: 0
        }
    );

    let later = performance(&db, &filter("2026-10-07", "2026-10-13", &[])).expect("read");
    assert!(later.bottleneck.days.iter().all(|d| d.day == "2026-10-13"));
}

#[test]
fn a_renamed_sessions_waits_count_under_its_one_charge() {
    let t = Temp::new("permission-renamed");
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    let path: Arc<Path> = Path::new("/cfg/projects/-work-x/s-rename.jsonl").into();
    let records = [
        r#"{"type":"custom-title","customTitle":"alpha-1"}"#,
        r#"{"type":"user","uuid":"u1","timestamp":"2026-10-07T10:00:00.000Z","message":{"content":"Lorem."}}"#,
        r#"{"type":"assistant","uuid":"u2","timestamp":"2026-10-07T10:00:05.000Z","message":{"content":[]}}"#,
        r#"{"type":"custom-title","customTitle":"beta-2"}"#,
        r#"{"type":"user","uuid":"u3","timestamp":"2026-10-07T11:00:00.000Z","message":{"content":"Ipsum."}}"#,
        r#"{"type":"assistant","uuid":"u4","timestamp":"2026-10-07T11:00:05.000Z","message":{"content":[]}}"#,
    ];
    let part = |range: Range<usize>| Batch {
        path: path.clone(),
        events: range
            .map(|i| TailEvent::Record {
                path: path.clone(),
                offset: i as u64 * 200,
                value: serde_json::from_str(records[i]).expect("json"),
            })
            .collect(),
        checkpoint: None,
    };
    // Each prompt is answered by the session's next record.
    store
        .apply_hook(&permission("2026-10-07T10:00:02.000Z", "s-rename", None))
        .expect("alpha");
    store.ingest(&part(0..3)).expect("named alpha-1");
    store
        .apply_hook(&permission("2026-10-07T11:00:01.000Z", "s-rename", None))
        .expect("beta");
    store.ingest(&part(3..6)).expect("renamed beta-2");
    drop(store);
    let db = Connection::open(t.db()).expect("db");
    let p = performance(&db, &filter("2026-10-07", "2026-10-07", &[])).expect("read");
    // One agent, one charge: its latest name's, beta#2. A rename no
    // longer splits the session.
    assert_eq!(
        permission_rows(&p),
        [row("2026-10-07", Some("beta"), 3_000 + 4_000, 2)]
    );
}

/// Chain s1: s1 (role manager) and its /clear successor s2 (no role); s3
/// (no role) its own chain. s1's subagents: a1 (role impl, type
/// implementer, never notified, quiet since 10:11), a2 (type recon) and a3
/// (neither), both completed. Every cell on model `m`. Cell $: s1 1, a1 2,
/// a2 3, a3 4, s2 5, s3 6.
const ROLES: &str = "
    INSERT INTO sessions (session_id, path, started_at, process_root) VALUES
        ('s1', '/p/s1.jsonl', '2026-10-02T10:00:00.000Z', 's1'),
        ('s2', '/p/s2.jsonl', '2026-10-02T12:00:00.000Z', 's1'),
        ('s3', '/p/s3.jsonl', '2026-10-02T11:00:00.000Z', 's3');
    INSERT INTO agents (session_id, agent_id, kind, role, agent_type, outcome) VALUES
        ('s1', NULL, 'orchestrator', 'manager', NULL, NULL),
        ('s1', 'a1', 'subagent', 'impl', 'implementer', NULL),
        ('s1', 'a2', 'subagent', NULL, 'recon', 'completed'),
        ('s1', 'a3', 'subagent', NULL, NULL, 'completed'),
        ('s2', NULL, 'orchestrator', NULL, NULL, NULL),
        ('s3', NULL, 'orchestrator', NULL, NULL, NULL);
    INSERT INTO events (session_id, agent_id, file, byte_offset, raw, timestamp, type) VALUES
        ('s1', 'a1', '/p/a1.jsonl', 1, '{}', '2026-10-02T10:11:00.000Z', 'assistant'),
        ('s2', NULL, '/p/s2.jsonl', 1, '{}', '2026-10-02T12:10:00.000Z', 'assistant');
    INSERT INTO audit_cells (session_id, agent_id, day, model, wall_ms, active_ms, wait_ms,
        cost_usd, unpriced, input_tokens, output_tokens, cache_read_tokens,
        cache_write_tokens) VALUES
        ('s1', NULL, '2026-10-02', 'm', 1000, 1000, 0, 1.0, 0, 10, 1, 0, 0),
        ('s1', 'a1', '2026-10-02', 'm', 1000, 1000, 0, 2.0, 0, 10, 1, 0, 0),
        ('s1', 'a2', '2026-10-02', 'm', 1000, 1000, 0, 3.0, 0, 10, 1, 0, 0),
        ('s1', 'a3', '2026-10-02', 'm', 1000, 1000, 0, 4.0, 0, 10, 1, 0, 0),
        ('s2', NULL, '2026-10-02', 'm', 1000, 1000, 0, 5.0, 0, 10, 1, 0, 0),
        ('s3', NULL, '2026-10-02', 'm', 1000, 1000, 0, 6.0, 0, 10, 1, 0, 0);
";

#[test]
fn agent_rows_key_on_the_role_with_the_tree_fallbacks() {
    let t = Temp::new("roles");
    drop(Store::open_in(t.db(), "UTC").expect("open"));
    Connection::open(t.db())
        .expect("raw")
        .execute_batch(ROLES)
        .expect("rows");
    let db = Store::open_reader(t.db()).expect("reader");
    let p = performance(&db, &filter("2026-10-02", "2026-10-02", &[])).expect("read");
    let rows: Vec<(&str, bool, f64, i64)> = p
        .agents
        .iter()
        .map(|a| (a.role.as_str(), a.main, a.cost_usd, a.dispatches))
        .collect();
    // Main agents first: their role, else `main`, with no dispatches. Then
    // subagents: their role, else their type, else unknown. Each by $.
    assert_eq!(
        rows,
        [
            ("main", true, 5.0 + 6.0, 0),
            ("manager", true, 1.0, 0),
            ("", false, 4.0, 1),
            ("recon", false, 3.0, 1),
            ("impl", false, 2.0, 1),
        ]
    );
    let top = p.waste.no_report_top.expect("a1 never reported");
    assert_eq!(
        (top.role.as_str(), top.model.as_str(), top.count),
        ("impl", "m", 1)
    );
}

/// A session of its own: the orchestrator W and its dispatches w1 to w4.
const W: &str = "5e55e1e1-0000-4000-8000-0000000000f1";
const WA: [&str; 4] = [
    "a7000000000000001",
    "a7000000000000002",
    "a7000000000000003",
    "a7000000000000004",
];

/// One record of W (`agent` `None`) or of a dispatch, at `iso`.
fn record(agent: Option<&str>, iso: &str, kind: &str, content: Value) -> Value {
    let mut r = json!({
        "parentUuid": null, "isSidechain": agent.is_some(), "timestamp": iso, "type": kind,
        "cwd": "/work/perf", "sessionId": W, "version": "2.1.294", "gitBranch": "main",
        "uuid": format!("{}-{iso}-{kind}", agent.unwrap_or("w")),
        "message": { "role": kind, "content": content },
    });
    if let Some(agent) = agent {
        r["agentId"] = agent.into();
    }
    if kind == "assistant" {
        r["requestId"] = format!("req-{iso}").into();
        r["message"]["id"] = format!("msg-{iso}").into();
        r["message"]["model"] = "claude-opus-5-5".into();
        r["message"]["usage"] = json!({ "input_tokens": 10, "output_tokens": 1 });
    }
    r
}

fn says(agent: Option<&str>, iso: &str, text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text }]);
    record(agent, iso, "assistant", content)
}

fn calls(iso: &str, id: &str, name: &str) -> Value {
    let content = json!([{ "type": "tool_use", "id": id, "name": name, "input": {} }]);
    record(None, iso, "assistant", content)
}

fn returns(iso: &str, id: &str) -> Value {
    let content = json!([{ "type": "tool_result", "tool_use_id": id, "content": "Lorem." }]);
    record(None, iso, "user", content)
}

fn typed(iso: &str) -> Value {
    let mut r = record(None, iso, "user", "Lorem ipsum.".into());
    r["origin"] = json!({ "kind": "human" });
    r
}

/// The notification that dispatch `n` of W completed.
fn completed(iso: &str, n: usize) -> Value {
    let text = format!(
        "<task-notification>\n<task-id>{}</task-id>\n<tool-use-id>toolu_w{n}</tool-use-id>\n\
         <status>completed</status>\n</task-notification>",
        WA[n]
    );
    let mut r = record(None, iso, "user", text.into());
    r["origin"] = json!({ "kind": "task-notification" });
    r
}

/// Dispatch `n` of W, from `start` to its final report at `end`.
fn dispatched(n: usize, start: &str, end: &str, report: &str) -> Vec<Value> {
    let brief = record(Some(WA[n]), start, "user", "Lorem ipsum.".into());
    vec![brief, says(Some(WA[n]), end, report)]
}

/// A home with W alone: its own records, then each dispatch's.
fn home_of(t: &Temp, main: &[Value], agents: &[Vec<Value>]) -> PathBuf {
    let write = |path: &Path, records: &[Value]| {
        fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        let text: String = records.iter().map(|r| format!("{r}\n")).collect();
        fs::write(path, text).expect("transcript");
    };
    let home = t.path().join("home");
    let project = home.join("projects/-work-perf");
    write(&project.join(format!("{W}.jsonl")), main);
    for (n, records) in agents.iter().enumerate() {
        let base = project.join(format!("{W}/subagents/agent-{}", WA[n]));
        write(&base.with_extension("jsonl"), records);
        let meta = json!({
            "agentType": "implementer", "description": "Lorem",
            "toolUseId": format!("toolu_w{n}"), "spawnDepth": 1,
        });
        fs::write(base.with_extension("meta.json"), meta.to_string()).expect("meta");
    }
    home
}

/// The store of [`home_of`].
fn waiting(t: &Temp, main: &[Value], agents: &[Vec<Value>]) -> Connection {
    let home = home_of(t, main, agents);
    build_home(t, &home, &transcripts_in(&home))
}

/// W's twin: the same records at the same times, under ids of its own.
const V: &str = "5e55e1e1-0000-4000-8000-0000000000f2";

fn twin(text: &str) -> String {
    [
        (W, V),
        ("a70000", "b70000"),
        ("toolu_w", "toolu_v"),
        ("\"w-", "\"v-"),
        ("\"req-", "\"req-v-"),
        ("\"msg-", "\"msg-v-"),
    ]
    .iter()
    .fold(text.into(), |s: String, (from, to)| s.replace(from, to))
}

const NEEDS: &str = "RESULT: lorem.\n- NEEDS_CONTEXT: lorem ipsum.";

/// Every wait of `days`: (ask, prompt wait, permission, blocked) ms.
fn waits(p: &Performance) -> Vec<(i64, i64, i64, i64)> {
    p.bottleneck
        .days
        .iter()
        .map(|d| (d.ask_ms, d.prompt_wait_ms, d.permission_ms, d.blocked_ms))
        .collect()
}

/// `agent` waits for a permission from `from` to `to`.
fn asked(store: &mut Store, session: &str, agent: &str, from: &str, to: &str) {
    store
        .apply_hook(&permission(from, session, Some(agent)))
        .expect("asks");
    store
        .apply_hook(&Hook {
            received_ms: at(to),
            event: HookEvent::SubagentStop {
                session_id: session.into(),
                agent_id: agent.into(),
                agent_type: None,
            },
        })
        .expect("stops");
}

#[test]
fn a_minute_of_an_agent_tree_is_waited_once() {
    let t = Temp::new("waited-once");
    let mut main = vec![typed("2026-10-06T09:50:00.000Z")];
    for n in 0..WA.len() {
        let id = format!("toolu_w{n}");
        main.push(calls(&format!("2026-10-06T09:50:1{n}.000Z"), &id, "Agent"));
        main.push(returns(&format!("2026-10-06T09:50:1{n}.500Z"), &id));
    }
    main.extend([
        completed("2026-10-06T10:00:05.000Z", 0),
        completed("2026-10-06T10:01:05.000Z", 1),
        calls("2026-10-06T10:02:00.000Z", "toolu_ask", "AskUserQuestion"),
        returns("2026-10-06T10:03:00.000Z", "toolu_ask"),
        says(None, "2026-10-06T10:03:10.000Z", "Lorem."),
        typed("2026-10-06T10:08:00.000Z"),
        says(None, "2026-10-06T10:12:00.000Z", "Lorem."),
    ]);
    let start = "2026-10-06T09:50:20.000Z";
    let long = "2026-10-06T10:11:00.000Z";
    drop(waiting(
        &t,
        &main,
        &[
            dispatched(0, start, "2026-10-06T10:00:00.000Z", NEEDS),
            dispatched(1, start, "2026-10-06T10:01:00.000Z", NEEDS),
            dispatched(2, start, long, "Lorem."),
            dispatched(3, start, long, "Lorem."),
        ],
    ));

    // w3 and w4 ask for permission: once while W waits for a prompt, then
    // 30 s each, 15 of them at the same time, while W works.
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    let mut wait = |n: usize, from: &str, to: &str| asked(&mut store, W, WA[n], from, to);
    wait(2, "2026-10-06T10:05:00.000Z", "2026-10-06T10:06:00.000Z");
    wait(2, "2026-10-06T10:08:30.000Z", "2026-10-06T10:09:00.000Z");
    wait(3, "2026-10-06T10:08:45.000Z", "2026-10-06T10:09:15.000Z");
    drop(store);
    let db = Connection::open(t.db()).expect("db");

    // The question 10:02:00 to 10:03:00; the prompt wait 10:03:10 to
    // 10:08:00; permission 10:08:30 to 10:09:15; and what is left of the
    // blocked reports' 10:00:00 to 10:08:00 is before the question and the
    // 10 s after it.
    let p = read(&db, &[]);
    assert_eq!(waits(&p), [(60_000, 290_000, 45_000, 130_000)]);
    let day = &p.bottleneck.days[0];
    assert_eq!((day.blocked_reports, day.permission_prompts), (2, 3));
}

#[test]
fn a_blocked_wait_past_midnight_leaves_out_a_wait_after_the_range() {
    let t = Temp::new("waited-midnight");
    let main = [
        typed("2026-10-06T23:50:00.000Z"),
        calls("2026-10-06T23:50:10.000Z", "toolu_w0", "Agent"),
        returns("2026-10-06T23:50:11.000Z", "toolu_w0"),
        completed("2026-10-06T23:58:05.000Z", 0),
        says(None, "2026-10-06T23:58:30.000Z", "Lorem."),
        typed("2026-10-07T00:06:00.000Z"),
        says(None, "2026-10-07T00:06:05.000Z", "Lorem."),
    ];
    let start = "2026-10-06T23:50:20.000Z";
    let agents = [dispatched(0, start, "2026-10-06T23:58:00.000Z", NEEDS)];
    let db = waiting(&t, &main, &agents);

    // Blocked 23:58:00 to 00:06:00, W waiting from 23:58:30 on.
    let first = performance(&db, &filter("2026-10-06", "2026-10-06", &[])).expect("first");
    assert_eq!(waits(&first), [(0, 90_000, 0, 30_000)]);
    let both = performance(&db, &filter("2026-10-06", "2026-10-07", &[])).expect("both");
    assert_eq!(waits(&both), [(0, 90_000, 0, 30_000), (0, 360_000, 0, 0)]);
}

#[test]
fn what_a_wait_is_left_with_is_the_same_in_any_range_and_beside_another_session() {
    let t = Temp::new("waited-ranges");
    // W works from its first prompt until it dispatches w4, so only its
    // dispatches wait.
    let mut main = vec![typed("2026-10-06T23:40:00.000Z")];
    for n in 0..3 {
        let id = format!("toolu_w{n}");
        main.push(calls(&format!("2026-10-06T23:40:1{n}.000Z"), &id, "Agent"));
        main.push(returns(&format!("2026-10-06T23:40:1{n}.500Z"), &id));
    }
    main.extend([
        calls("2026-10-06T23:44:00.000Z", "toolu_wb1", "Bash"),
        completed("2026-10-06T23:50:05.000Z", 0),
        returns("2026-10-06T23:52:00.000Z", "toolu_wb1"),
        calls("2026-10-06T23:52:01.000Z", "toolu_wb2", "Bash"),
        returns("2026-10-07T00:01:00.000Z", "toolu_wb2"),
        calls("2026-10-07T00:01:01.000Z", "toolu_wb3", "Bash"),
        completed("2026-10-07T00:02:05.000Z", 1),
        returns("2026-10-07T00:07:59.000Z", "toolu_wb3"),
        calls("2026-10-07T00:08:00.000Z", "toolu_w3", "Agent"),
        returns("2026-10-07T00:08:00.500Z", "toolu_w3"),
        says(None, "2026-10-07T00:08:10.000Z", "Lorem."),
    ]);
    let start = "2026-10-06T23:40:20.000Z";
    let end = "2026-10-07T00:09:00.000Z";
    let agents = [
        dispatched(0, start, "2026-10-06T23:50:00.000Z", NEEDS),
        dispatched(1, start, "2026-10-07T00:02:00.000Z", NEEDS),
        dispatched(2, start, end, "Lorem."),
        dispatched(3, "2026-10-07T00:08:01.000Z", end, "Lorem."),
    ];
    let home = home_of(&t, &main, &agents);
    for path in transcripts_in(&home) {
        let to = PathBuf::from(twin(path.to_str().expect("utf-8")));
        fs::create_dir_all(to.parent().expect("dir")).expect("dir");
        fs::write(to, twin(&fs::read_to_string(&path).expect("read"))).expect("twin");
        if let Ok(meta) = fs::read_to_string(path.with_extension("meta.json")) {
            let to = twin(path.with_extension("meta.json").to_str().expect("utf-8"));
            fs::write(to, twin(&meta)).expect("twin meta");
        }
    }
    drop(build_home(&t, &home, &transcripts_in(&home)));
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    for (session, agent) in [(W, WA[2].to_string()), (V, twin(WA[2]))] {
        let (from, to) = ("2026-10-07T00:03:00.000Z", "2026-10-07T00:05:00.000Z");
        asked(&mut store, session, &agent, from, to);
    }
    drop(store);
    let db = Connection::open(t.db()).expect("db");

    // Of each session: w1 blocked 23:50:00 to 00:08:00, less w3's
    // permission 00:03:00 to 00:05:00; w2 blocked from 00:02:00, all of it
    // inside w1's.
    let days = [(0, 0, 0, 2 * 960_000), (0, 0, 2 * 120_000, 0)];
    let of = |from: &str, to: &str| waits(&performance(&db, &filter(from, to, &[])).expect("read"));
    assert_eq!(of("2026-10-06", "2026-10-07"), days);
    assert_eq!(of("2026-10-06", "2026-10-06"), days[..1]);
    assert_eq!(of("2026-10-07", "2026-10-07"), days[1..]);
}

#[test]
fn waits_of_one_kind_take_their_minutes_in_order_of_start() {
    let t = Temp::new("waited-order");
    // W runs a command all along, so only its dispatches wait.
    let mut main = vec![typed("2026-10-06T23:40:00.000Z")];
    for n in 0..WA.len() {
        let id = format!("toolu_w{n}");
        main.push(calls(&format!("2026-10-06T23:40:1{n}.000Z"), &id, "Agent"));
        main.push(returns(&format!("2026-10-06T23:40:1{n}.500Z"), &id));
    }
    main.push(calls("2026-10-06T23:41:00.000Z", "toolu_wb", "Bash"));
    main.extend((0..WA.len()).map(|n| completed(&format!("2026-10-08T00:04:0{n}.000Z"), n)));
    main.push(returns("2026-10-08T00:09:59.000Z", "toolu_wb"));
    main.push(calls("2026-10-08T00:10:00.000Z", "toolu_ws", "SendMessage"));
    // Blocked over the second midnight, the last one first.
    let start = "2026-10-06T23:40:20.000Z";
    let mut agents = [
        dispatched(0, start, "2026-10-08T00:03:00.000Z", NEEDS),
        dispatched(1, start, "2026-10-08T00:02:00.000Z", NEEDS),
        dispatched(2, start, "2026-10-08T00:01:00.000Z", NEEDS),
        dispatched(3, start, "2026-10-07T23:50:00.000Z", NEEDS),
    ];
    // w4's own question, while w2 waits for a permission: not W's, so it
    // takes no minute.
    let question =
        json!([{ "type": "tool_use", "id": "toolu_wq", "name": "AskUserQuestion", "input": {} }]);
    let answer = json!([{ "type": "tool_result", "tool_use_id": "toolu_wq", "content": "Lorem." }]);
    let own = |iso, kind, content| record(Some(WA[3]), iso, kind, content);
    agents[3].splice(
        1..1,
        [
            own("2026-10-06T23:52:00.000Z", "assistant", question),
            own("2026-10-06T23:58:00.000Z", "user", answer),
        ],
    );
    drop(waiting(&t, &main, &agents));

    // Permissions over the first midnight; neither the order stored nor the
    // agents' is the order of start.
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    let mut wait = |n: usize, from: &str, to: &str| asked(&mut store, W, WA[n], from, to);
    wait(0, "2026-10-07T00:05:00.000Z", "2026-10-07T00:12:00.000Z");
    wait(1, "2026-10-06T23:50:00.000Z", "2026-10-07T00:10:00.000Z");
    wait(2, "2026-10-07T00:08:00.000Z", "2026-10-07T00:20:00.000Z");
    drop(store);
    let db = Connection::open(t.db()).expect("db");

    // Each night's first wait has all its 20 minutes, on the day it started.
    let days = [
        (0, 0, 1_200_000, 0),
        (0, 0, 600_000, 1_200_000),
        (0, 0, 0, 0),
    ];
    let all = filter("2026-10-06", "2026-10-08", &[]);
    // Hash maps are in another order on each read.
    for _ in 0..8 {
        let p = performance(&db, &all).expect("read");
        assert_eq!(waits(&p), days);
        assert_eq!(p.bottleneck.days[2].blocked_reports, 3);
    }
}
