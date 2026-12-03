//! Peer messages per audit cell (#179), over the synthetic
//! `tests/fixtures/peer-home`, with days in UTC. A peer message is what the
//! console shows as one (#138): a user record of origin kind `peer` with a
//! cross-session or teammate block. A peer record that only quotes a tag, an
//! untagged hand-back and a non-peer record carrying a block are not. Each
//! (session, agent, day) counts its peer messages once, on the cell that
//! carries its time, never split or repeated across its model rows; Audit
//! sums them up the tree and filters them by day and repo like every other
//! count. Every db lives in a temp dir.

use rusqlite::Connection;
use strate_core::discovery::discover;
use strate_core::store::Store;
use strate_core::store::views::{Audit, AuditFilter, AuditNode, NodeKind, audit};

mod common;

use common::{Temp, batch, fixture_home, transcripts};

/// No title: Unlinked.
const P1: &str = "5e55c2c2-0000-4000-8000-0000000000f1";
/// Window repo_lorem, with subagent [`SUB`].
const P2: &str = "5e55c2c2-0000-4000-8000-0000000000f2";
/// Window repo_ipsum.
const P3: &str = "5e55c2c2-0000-4000-8000-0000000000f3";
/// Window repo_ipsum: one peer message on 2026-12-02 and nothing else.
const P4: &str = "5e55c2c2-0000-4000-8000-0000000000f4";
/// Window repo_ipsum: one peer record with two tagged blocks, 2026-12-03.
const P5: &str = "5e55c2c2-0000-4000-8000-0000000000f5";
const SUB: &str = "a7000000000000001";
const OPUS: &str = "claude-opus-5-5";
const SONNET: &str = "claude-sonnet-5-5";

/// Cold build in UTC: the discovery graph, then each transcript as one batch.
fn build(t: &Temp) -> Connection {
    let home = fixture_home("peer-home");
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store
        .ingest_graph(&discover(&home).expect("discover"))
        .expect("graph");
    for path in transcripts(&home) {
        store.ingest(&batch(&path)).expect("ingest");
    }
    Store::open_reader(t.db()).expect("reader")
}

type CellCount = (Option<String>, String, Option<String>, i64);

/// `session`'s cells as (agent, day, model, peer messages), in that order.
fn cells(db: &Connection, session: &str) -> Vec<CellCount> {
    db.prepare(
        "SELECT agent_id, day, model, peer_messages FROM audit_cells
         WHERE session_id = ?1 ORDER BY agent_id, day, model",
    )
    .expect("cells")
    .query_map([session], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .expect("rows")
    .collect::<rusqlite::Result<_>>()
    .expect("cells")
}

fn cell(agent: Option<&str>, day: &str, model: Option<&str>, peers: i64) -> CellCount {
    (
        agent.map(str::to_string),
        day.to_string(),
        model.map(str::to_string),
        peers,
    )
}

fn rollup(db: &Connection, from: &str, to: &str, repos: &[&str]) -> Audit {
    let filter = AuditFilter {
        from: from.into(),
        to: to.into(),
        repos: repos.iter().map(|r| r.to_string()).collect(),
    };
    audit(db, &filter).expect("audit")
}

/// The peer messages at the root of the whole fixture's range under `repos`.
fn total(db: &Connection, from: &str, to: &str, repos: &[&str]) -> i64 {
    rollup(db, from, to, repos).root.metrics.peer_messages
}

fn child<'a>(node: &'a AuditNode, kind: NodeKind, key: &str) -> &'a AuditNode {
    node.children
        .iter()
        .find(|c| c.kind == kind && c.key == key)
        .unwrap_or_else(|| {
            let have: Vec<_> = node.children.iter().map(|c| (c.kind, &c.key)).collect();
            panic!("no {kind:?} {key:?} under {:?}; have {have:?}", node.key)
        })
}

#[test]
fn each_cell_counts_its_tagged_peer_messages_once() {
    let t = Temp::new("audit-peers-cells");
    let db = build(&t);
    // p1-02 and p1-03; the hand-back, the quote, the non-peer block and
    // the untagged non-meta peer record are not peer messages.
    assert_eq!(cells(&db, P1), [cell(None, "2026-11-30", None, 2)]);
    assert_eq!(
        cells(&db, P2),
        [
            // The day's two peer messages ride on sonnet, which carries the
            // bucket's time, and only there: the opus row has none.
            cell(None, "2026-11-30", Some(OPUS), 0),
            cell(None, "2026-11-30", Some(SONNET), 2),
            cell(None, "2026-12-01", Some(OPUS), 1),
            // A bucket with no time (every record at one instant): its
            // count is still on one row, the later model of the tie.
            cell(Some(SUB), "2026-11-30", Some(OPUS), 0),
            cell(Some(SUB), "2026-11-30", Some(SONNET), 1),
        ],
        "one count per (agent, day), on one model row"
    );
    assert_eq!(cells(&db, P3), [cell(None, "2026-11-30", Some(OPUS), 1)]);
}

#[test]
fn audit_sums_peer_messages_and_filters_them_by_day_and_repo() {
    let t = Temp::new("audit-peers-filters");
    let db = build(&t);
    let (from, to) = ("2026-11-30", "2026-12-01");
    assert_eq!(total(&db, from, to, &[]), 7);
    assert_eq!(total(&db, from, from, &[]), 6, "Nov 30 alone");
    assert_eq!(total(&db, to, to, &[]), 1, "Dec 1 alone");
    assert_eq!(total(&db, from, to, &["lorem"]), 4);
    assert_eq!(total(&db, from, to, &["ipsum"]), 1);
    assert_eq!(total(&db, from, to, &[""]), 2, "Unlinked: P1");
    assert_eq!(total(&db, to, to, &["ipsum"]), 0);

    let root = rollup(&db, from, to, &[]).root;
    let lorem = child(&root, NodeKind::Repo, "lorem");
    assert_eq!(lorem.metrics.peer_messages, 4);
    let agents: Vec<(&str, i64)> = lorem
        .children
        .iter()
        .filter(|c| c.kind == NodeKind::Agent)
        .map(|c| (c.label.as_str(), c.metrics.peer_messages))
        .collect();
    assert_eq!(
        agents,
        [("repo_lorem", 3), ("Lorem task", 1)],
        "the main agent's two days, and its subagent's own"
    );
    let sub = child(lorem, NodeKind::Agent, &format!("{P2}/{SUB}"));
    assert_eq!(sub.metrics.peer_messages, 1);
    assert_eq!(
        child(&root, NodeKind::Repo, "ipsum").metrics.peer_messages,
        1
    );
    assert_eq!(
        child(&root, NodeKind::Unlinked, "").metrics.peer_messages,
        2
    );
}

#[test]
fn a_store_accounted_before_peer_counts_gets_them_on_open() {
    let t = Temp::new("audit-peers-backfill");
    drop(build(&t));
    // As a store from before #179 is once migrated: no event marked, no
    // cell counted, accounted at the previous rollup version.
    let raw = Connection::open(t.db()).expect("raw");
    raw.execute_batch(
        "UPDATE events SET peer_message = NULL;
         UPDATE audit_cells SET peer_messages = 0;
         UPDATE meta SET value = '5' WHERE key = 'rollup';",
    )
    .expect("age the store");
    drop(raw);
    drop(Store::open_in(t.db(), "UTC").expect("reopen"));
    let db = Store::open_reader(t.db()).expect("reader");
    assert_eq!(total(&db, "2026-11-30", "2026-12-01", &[]), 7);
    assert_eq!(cells(&db, P3), [cell(None, "2026-11-30", Some(OPUS), 1)]);
    // The re-read writes each record's count, two for two blocks.
    assert_eq!(marked(&db, &["p5-02"]), [Some(2)]);
    assert_eq!(cells(&db, P5), [cell(None, "2026-12-03", Some(OPUS), 2)]);
}

#[test]
fn a_cell_holding_only_peer_messages_is_not_idle() {
    let t = Temp::new("audit-peers-only");
    let db = build(&t);
    // No time, request or run: the count is all the cell holds.
    assert_eq!(cells(&db, P4), [cell(None, "2026-12-02", None, 1)]);
    let day = "2026-12-02";
    assert_eq!(total(&db, day, day, &[]), 1, "Audit keeps the cell");
    let root = rollup(&db, day, day, &["ipsum"]).root;
    let ipsum = child(&root, NodeKind::Repo, "ipsum");
    let agents: Vec<(&str, i64)> = ipsum
        .children
        .iter()
        .map(|c| (c.label.as_str(), c.metrics.peer_messages))
        .collect();
    assert_eq!(agents, [("repo_ipsum", 1)], "its main agent's row");
}

/// `events.peer_message` of each record `uuids` names, in that order.
fn marked(db: &Connection, uuids: &[&str]) -> Vec<Option<i64>> {
    let mut stmt = db
        .prepare("SELECT peer_message FROM events WHERE uuid = ?1")
        .expect("events");
    uuids
        .iter()
        .map(|u| stmt.query_row([u], |r| r.get(0)).expect(u))
        .collect()
}

#[test]
fn a_peer_record_counts_each_message_the_console_shows() {
    let t = Temp::new("audit-peers-blocks");
    let db = build(&t);
    // Two tagged blocks in one record: two messages, as the console shows.
    assert_eq!(
        marked(&db, &["p5-01", "p5-02", "p5-03"]),
        [None, Some(2), None]
    );
    assert_eq!(cells(&db, P5), [cell(None, "2026-12-03", Some(OPUS), 2)]);
    let day = "2026-12-03";
    assert_eq!(total(&db, day, day, &["ipsum"]), 2);
    // One block counts one; a quote, a hand-back and a non-peer block none.
    assert_eq!(
        marked(&db, &["p2-03", "p2-05", "p2-06", "p2-07", "p2-08"]),
        [Some(1), Some(1), None, None, None]
    );
}
