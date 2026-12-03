//! A session whose rollup fails is isolated to itself (#146): the other
//! sessions' rollups, the batch that asked for them and `Store::open` still
//! succeed, and the failed session keeps its last rollup and stays stale
//! for a retry (#173: with its own next records, or once its backoff runs
//! out). The failure is a trigger that aborts the rollup's write of the
//! session's run time.

use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension};
use serde_json::json;
use strate_core::store::Store;
use strate_core::tail::{Batch, TailEvent};

mod common;

use common::Temp;

/// A one-record batch on session `sid` under `root`, at `10:<at>`.
fn record(root: &Path, sid: &str, offset: u64, at: &str) -> Batch {
    let path: Arc<Path> = root.join(format!("projects/-work-x/{sid}.jsonl")).into();
    Batch {
        path: path.clone(),
        events: vec![TailEvent::Record {
            path,
            offset,
            value: json!({"type": "user", "uuid": format!("{sid}-{offset}"),
                "timestamp": format!("2026-10-03T10:{at}.000Z"),
                "message": {"content": "Lorem."}}),
        }],
        checkpoint: None,
    }
}

/// Makes every rollup of `sid` fail as it writes the session's run time,
/// after it rewrote the session's audit cells. `raise` is `ABORT` (the
/// statement fails) or `ROLLBACK` (SQLite rolls back the whole transaction).
fn fail_rollups_of(db: &Path, sid: &str, raise: &str) {
    Connection::open(db)
        .expect("db")
        .execute_batch(&format!(
            "CREATE TRIGGER fail_{sid} BEFORE UPDATE OF run_ms ON sessions
             WHEN NEW.session_id = '{sid}'
             BEGIN SELECT RAISE({raise}, 'lorem ipsum'); END;"
        ))
        .expect("trigger");
}

fn heal(db: &Path, sid: &str) {
    Connection::open(db)
        .expect("db")
        .execute_batch(&format!("DROP TRIGGER fail_{sid}"))
        .expect("drop trigger");
}

fn run_ms(db: &Connection, sid: &str) -> Option<i64> {
    db.query_row(
        "SELECT run_ms FROM sessions WHERE session_id = ?1",
        [sid],
        |r| r.get(0),
    )
    .optional()
    .expect("run_ms")
    .flatten()
}

/// The session's audit cells as (agent, day, wall ms).
fn cells(db: &Connection, sid: &str) -> Vec<(Option<String>, String, i64)> {
    db.prepare("SELECT agent_id, day, wall_ms FROM audit_cells WHERE session_id = ?1 ORDER BY 1, 2")
        .expect("cells")
        .query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("rows")
        .collect::<rusqlite::Result<_>>()
        .expect("collect")
}

fn stale(db: &Connection, sid: &str) -> bool {
    db.query_row(
        "SELECT count(*) FROM meta WHERE key = ?1",
        [format!("rollup_stale:{sid}")],
        |r| r.get::<_, i64>(0),
    )
    .expect("stale")
        == 1
}

/// `s1` and `s2` with two records each, left stale by a catch-up.
fn deferred(t: &Temp) -> (Store, Connection) {
    let (mut store, db) = t.open();
    for sid in ["s1", "s2"] {
        store
            .ingest_deferred(&record(t.path(), sid, 0, "00:00"))
            .expect("deferred");
        store
            .ingest_deferred(&record(t.path(), sid, 10, "00:30"))
            .expect("deferred");
    }
    (store, db)
}

#[test]
fn a_failing_session_leaves_the_others_rolled_up_and_itself_stale() {
    let t = Temp::new("isolation-roll-up");
    let (mut store, db) = deferred(&t);
    fail_rollups_of(&t.db(), "s2", "ABORT");

    assert_eq!(store.roll_up().expect("roll up"), 1, "s1 only");
    assert_eq!(run_ms(&db, "s1"), Some(30_000));
    assert!(!stale(&db, "s1"));
    // A first-ever rollup that failed leaves nothing to show.
    assert_eq!(run_ms(&db, "s2"), None);
    assert_eq!(cells(&db, "s2"), []);
    assert!(stale(&db, "s2"), "marked for a retry");
}

#[test]
fn a_failed_refresh_keeps_the_last_rollup_whole() {
    let t = Temp::new("isolation-refresh");
    let (mut store, db) = t.open();
    store
        .ingest(&record(t.path(), "s2", 0, "00:00"))
        .expect("live");
    store
        .ingest(&record(t.path(), "s2", 10, "00:30"))
        .expect("live");
    let before = cells(&db, "s2");
    assert_eq!(run_ms(&db, "s2"), Some(30_000));
    assert!(!before.is_empty());

    fail_rollups_of(&t.db(), "s2", "ABORT");
    store
        .ingest_deferred(&record(t.path(), "s2", 20, "01:00"))
        .expect("deferred");
    assert_eq!(store.roll_up().expect("roll up"), 0);
    assert_eq!(run_ms(&db, "s2"), Some(30_000), "the last rollup");
    assert_eq!(
        cells(&db, "s2"),
        before,
        "the cells rewritten before the failure are rolled back"
    );
    assert!(stale(&db, "s2"));
}

#[test]
fn a_live_batch_on_another_session_commits_past_a_failing_stale_one() {
    let t = Temp::new("isolation-live");
    let (mut store, db) = deferred(&t);
    fail_rollups_of(&t.db(), "s2", "ABORT");

    store
        .ingest(&record(t.path(), "s1", 20, "01:00"))
        .expect("the live batch commits");
    assert_eq!(run_ms(&db, "s1"), Some(60_000));
    assert!(!stale(&db, "s1"));
    assert!(stale(&db, "s2"));
}

#[test]
fn open_rolls_up_the_rest_past_a_failing_stale_session() {
    let t = Temp::new("isolation-open");
    let (store, db) = deferred(&t);
    drop(store);
    fail_rollups_of(&t.db(), "s2", "ABORT");

    let _store = Store::open(t.db()).expect("opens");
    assert_eq!(run_ms(&db, "s1"), Some(30_000));
    assert_eq!(run_ms(&db, "s2"), None);
    assert!(stale(&db, "s2"));
}

#[test]
fn a_full_recompute_on_open_marks_a_failing_session_stale() {
    let t = Temp::new("isolation-rezone");
    let (mut store, db) = t.open();
    for sid in ["s1", "s2"] {
        store
            .ingest(&record(t.path(), sid, 0, "00:00"))
            .expect("live");
        store
            .ingest(&record(t.path(), sid, 10, "00:30"))
            .expect("live");
    }
    drop(store);
    let s2_before = cells(&db, "s2");
    fail_rollups_of(&t.db(), "s2", "ABORT");

    // Another zone recomputes every rollup.
    let _store = Store::open_in(t.db(), "Pacific/Kiritimati").expect("opens");
    let day = |sid| cells(&db, sid).first().map(|c| c.1.clone());
    assert_eq!(
        day("s1").as_deref(),
        Some("2026-10-04"),
        "10:00 UTC is midnight there"
    );
    assert_eq!(cells(&db, "s2"), s2_before, "the last rollup");
    assert_eq!(run_ms(&db, "s2"), Some(30_000));
    assert!(stale(&db, "s2"), "marked for a retry");
}

/// Its own next records retry it at once, whatever its backoff (#173); the
/// backoff itself is driven through the engine loop in `engine.rs`.
#[test]
fn a_session_that_stops_failing_is_rolled_up_with_its_own_next_records() {
    let t = Temp::new("isolation-heal");
    let (mut store, db) = deferred(&t);
    fail_rollups_of(&t.db(), "s2", "ABORT");
    assert_eq!(store.roll_up().expect("roll up"), 1);

    heal(&t.db(), "s2");
    store
        .ingest(&record(t.path(), "s2", 20, "01:00"))
        .expect("live");
    assert_eq!(run_ms(&db, "s2"), Some(60_000));
    assert!(!stale(&db, "s2"));
}

#[test]
fn a_failure_that_rolls_back_the_transaction_is_returned_as_itself() {
    let t = Temp::new("isolation-rollback");
    let (mut store, db) = deferred(&t);
    fail_rollups_of(&t.db(), "s2", "ROLLBACK");

    let error = store
        .roll_up()
        .expect_err("nothing left to isolate")
        .to_string();
    assert!(error.contains("lorem ipsum"), "the original error: {error}");
    assert!(stale(&db, "s1") && stale(&db, "s2"), "nothing committed");
}
