//! A tab's $ and its graph header's (#143): the sessions' stored rollups
//! once they are current, a sum over the request records while a session
//! waits for its recompute, and the same figure either way.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;
use strate_core::discovery::discover;
use strate_core::store::{Store, views};
use strate_core::tail::{Batch, ResetReason, TailEvent};

mod common;

use common::{Temp, batch, fixture_home, transcripts};

/// The synthetic homes whose every line is a record.
const HOMES: [&str; 13] = [
    "audit-home",
    "chain-home",
    "cost-home",
    "directs-home",
    "lanes-home",
    "model-home",
    "nest-home",
    "peer-home",
    "peers-home",
    "perf-home",
    "sender-home",
    "teams-home",
    "workstreams-home",
];

/// `home` stored as a catch-up does, before its rollups: every session is
/// stale.
fn unrolled(t: &Temp, home: &str) -> (Store, Connection) {
    let home = fixture_home(home);
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store
        .ingest_graph(&discover(&home).expect("discover"))
        .expect("graph");
    for path in transcripts(&home) {
        store.ingest_deferred(&batch(&path)).expect("ingest");
    }
    let reader = Store::open_reader(t.db()).expect("reader");
    (store, reader)
}

/// $ in billionths, so the order a sum runs in does not show.
fn nano(usd: Option<f64>) -> Option<i64> {
    usd.map(|usd| (usd * 1e9).round() as i64)
}

type Costs = BTreeMap<i64, (Option<i64>, i64)>;

/// Each tab's $ and unpriced requests, summed over the request records of
/// its process root; none for a tab with no request.
fn summed(db: &Connection, tabs: &[views::Workstream]) -> Costs {
    let mut stmt = db
        .prepare(
            "SELECT sum(r.cost_usd), count(*) - count(r.cost_usd), count(*)
             FROM requests AS r JOIN sessions AS s ON s.session_id = r.session_id
             WHERE ifnull(s.process_root, s.session_id) = (
                 SELECT ifnull(o.process_root, o.session_id)
                 FROM sessions AS o JOIN agents AS a ON a.session_id = o.session_id
                 WHERE a.id = ?1)",
        )
        .expect("prepare");
    tabs.iter()
        .filter_map(|w| {
            let (usd, unpriced, requests): (_, _, i64) = stmt
                .query_row([w.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .expect("sum");
            (requests > 0).then_some((w.id, (nano(usd), unpriced)))
        })
        .collect()
}

/// The two per-tab reads and every graph header agree with [`summed`].
/// The header covers the links up to the drawn one, which with no live
/// session is the whole chain. Returns the tabs' $.
fn check(db: &Connection, what: &str) -> Costs {
    let tabs = views::workstreams(db).expect("workstreams");
    let want = summed(db, &tabs);
    let costs: Costs = views::workstream_costs(db)
        .expect("costs")
        .into_iter()
        .map(|c| (c.workstream, (nano(c.cost_usd), c.unpriced)))
        .collect();
    assert_eq!(costs, want, "{what}");
    for w in &tabs {
        let (usd, unpriced) = want.get(&w.id).copied().unwrap_or((None, 0));
        assert_eq!((nano(w.cost_usd), w.unpriced), (usd, unpriced), "{what}");
        let graph = views::live_graph(db, w.id).expect("query").expect("tab");
        assert_eq!(nano(graph.session_cost_usd), usd, "{what}");
    }
    want
}

#[test]
fn a_tabs_cost_is_the_sum_of_its_requests_before_and_after_the_rollup() {
    let mut priced = 0;
    for home in HOMES {
        let t = Temp::new(&format!("tab-costs-{home}"));
        let (mut store, db) = unrolled(&t, home);
        let stale = check(&db, &format!("{home}, stale"));
        assert!(store.roll_up().expect("roll up") > 0, "{home}");
        assert_eq!(check(&db, &format!("{home}, rolled up")), stale, "{home}");
        priced += stale.len();
    }
    assert!(priced > HOMES.len(), "{priced}");
}

/// One priced request of session `sid`, stored under `offset`.
fn request(sid: &str, offset: u64) -> Batch {
    let path: Arc<Path> = Path::new("/cfg/projects/-work-x")
        .join(format!("{sid}.jsonl"))
        .into();
    Batch {
        path: path.clone(),
        events: vec![TailEvent::Record {
            path,
            offset,
            value: json!({"type": "assistant", "uuid": format!("{sid}-{offset}"),
                "timestamp": "2026-10-03T10:00:00.000Z", "requestId": format!("{sid}-r{offset}"),
                "message": {"id": "m", "model": "claude-haiku-4-5", "content": [],
                    "usage": {"input_tokens": 1000, "output_tokens": 100}}}),
        }],
        checkpoint: None,
    }
}

/// Each tab's $ by its session, and its graph header's.
fn shown(db: &Connection) -> BTreeMap<String, (Option<i64>, Option<i64>)> {
    views::workstreams(db)
        .expect("workstreams")
        .into_iter()
        .map(|w| {
            let graph = views::live_graph(db, w.id).expect("query").expect("tab");
            let costs = (nano(w.cost_usd), nano(graph.session_cost_usd));
            (w.session_id.expect("drawn"), costs)
        })
        .collect()
}

#[test]
fn a_rolled_up_tabs_cost_is_read_from_the_rollup_not_its_request_records() {
    let t = Temp::new("tab-costs-rollup");
    let (mut store, db) = t.open();
    store.ingest(&request("a", 0)).expect("a");
    store.ingest(&request("b", 0)).expect("b");
    let before = shown(&db);
    let one = before["a"].0;
    assert!(one > Some(0));
    assert_eq!(before["a"], (one, one));
    // No batch does this: it moves the records under a current rollup, so
    // a read that sums them shows it.
    Connection::open(t.db())
        .expect("raw")
        .execute("UPDATE events SET cost_usd = 1000", [])
        .expect("moved");
    assert_eq!(shown(&db), before);
}

#[test]
fn a_tab_whose_rollup_is_owed_shows_its_newest_request() {
    let t = Temp::new("tab-costs-stale");
    let (mut store, db) = t.open();
    store.ingest(&request("a", 0)).expect("a");
    store.ingest(&request("b", 0)).expect("b");
    let one = shown(&db)["a"].0.expect("priced");
    store.ingest_deferred(&request("a", 100)).expect("deferred");
    let twice = (Some(2 * one), Some(2 * one));
    let owed = shown(&db);
    assert_eq!((owed["a"], owed["b"]), (twice, (Some(one), Some(one))));
    store.roll_up().expect("roll up");
    assert_eq!(shown(&db), owed);
}

/// An unpriced request is a request: its tab reads as unpriced, not as a tab
/// that has spent nothing.
#[test]
fn a_tab_with_only_unpriced_requests_counts_them_once_rolled_up() {
    let t = Temp::new("tab-costs-unpriced");
    let (mut store, db) = t.open();
    let mut batch = request("a", 0);
    if let TailEvent::Record { value, .. } = &mut batch.events[0] {
        value["message"]["model"] = json!("lorem-1");
    }
    store.ingest_deferred(&batch).expect("a");
    for what in ["stale", "rolled up"] {
        let costs = check(&db, what);
        assert_eq!(costs.into_values().collect::<Vec<_>>(), [(None, 1)]);
        store.roll_up().expect("roll up");
    }
}

/// Session a's copy of a request is the fuller one, so it is charged there.
/// Once a's file is rewritten without it, b's copy is, though b's own file
/// did not move. (A rewrite only removes records without a uuid.)
#[test]
fn a_request_lost_to_a_rewritten_file_is_charged_to_the_session_still_holding_it() {
    let t = Temp::new("tab-costs-reset");
    let (mut store, db) = t.open();
    store.ingest(&request("a", 100)).expect("a's own");
    let own = shown(&db)["a"].0;
    let mut fuller = request("a", 0);
    if let TailEvent::Record { value, .. } = &mut fuller.events[0] {
        value.as_object_mut().expect("record").remove("uuid");
        value["requestId"] = json!("b-r0");
        value["message"]["usage"]["output_tokens"] = json!(200);
    }
    store.ingest(&fuller).expect("a");
    store.ingest(&request("b", 0)).expect("b");
    let before = shown(&db);
    assert!(before["a"].0 > own, "{before:?}");
    assert_eq!(before["b"], (None, None), "charged to a");

    let path = fuller.path.clone();
    let rewritten = Batch {
        path: path.clone(),
        events: vec![TailEvent::Reset {
            path,
            reason: ResetReason::Truncated,
        }],
        checkpoint: None,
    };
    store.ingest(&rewritten).expect("reset");
    let after = shown(&db);
    // Both requests now have the same usage.
    assert_eq!((after["a"], after["b"]), ((own, own), (own, own)));
    check(&db, "after the reset");
}
