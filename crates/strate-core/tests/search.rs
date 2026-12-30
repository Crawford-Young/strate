//! Finding a past agent (#20), over the synthetic
//! `tests/fixtures/search-home`: by name, registry name, task text and day,
//! newest first, with a `/clear` chain as one result. Every db lives in a
//! temp dir.

use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use strate_core::discovery::discover;
use strate_core::registry::{RegistryEvent, parse_snapshot};
use strate_core::store::Store;
use strate_core::store::views::{SearchResult, search};
use strate_core::tail::{Batch, TailEvent};
use strate_core::time::parse_timestamp;

mod common;

use common::{Temp, batch, fixture_home, transcripts};

/// The chain's links: director_topic_lorem-1, director_topic_dolor-2, then
/// an unnamed one.
const H1: &str = "5e55f0f0-0000-4000-8000-0000000000a1";
const H2: &str = "5e55f0f0-0000-4000-8000-0000000000a2";
const H3: &str = "5e55f0f0-0000-4000-8000-0000000000a3";
/// ticket_repo_ipsum-7.
const T: &str = "5e55f0f0-0000-4000-8000-0000000000b1";
/// Unnamed, but for a registry row.
const G: &str = "5e55f0f0-0000-4000-8000-0000000000c1";
/// The subagents of H1 ("Lorem index sit"), H2 ("Dolor layout amet") and T
/// ("Amet INDEX elit").
const W1: &str = "a9000000000000001";
const W2: &str = "a9000000000000002";
const W3: &str = "a9000000000000003";

/// A cold build in `tz`, G listed as `amet-registry`, and a reader on it.
fn build(t: &Temp, tz: &str) -> (Store, Connection) {
    let home = fixture_home("search-home");
    let mut store = Store::open_in(t.db(), tz).expect("open");
    store
        .ingest_graph(&discover(&home).expect("discover"))
        .expect("graph");
    for path in transcripts(&home) {
        store.ingest(&batch(&path)).expect("ingest");
    }
    list(&mut store, 1, G, "amet-registry", 5000);
    let reader = Store::open_reader(t.db()).expect("reader");
    (store, reader)
}

/// Lists `session` in the registry as `name`, under pid `pid`.
fn list(store: &mut Store, pid: u32, session: &str, name: &str, at_ms: i64) {
    let json = format!(
        r#"[{{"pid":{pid},"cwd":"/work/hub","kind":"interactive","startedAt":1791000000000,
             "sessionId":"{session}","name":"{name}","status":"busy"}}]"#
    );
    let entry = parse_snapshot(json.as_bytes()).expect("entry").remove(0);
    store
        .apply_registry(&[RegistryEvent::Changed { entry, at_ms }])
        .expect("registry");
}

fn find(db: &Connection, query: &str) -> Vec<SearchResult> {
    search(db, query, 50).expect("search")
}

/// What `query` finds: a worker's agent id, an orchestrator's session id.
fn found(db: &Connection, query: &str) -> Vec<String> {
    find(db, query)
        .into_iter()
        .map(|r| r.agent_id.unwrap_or(r.session_id))
        .collect()
}

fn orchestrator(db: &Connection, session: &str) -> i64 {
    db.query_row(
        "SELECT id FROM agents WHERE session_id = ?1 AND agent_id IS NULL",
        [session],
        |r| r.get(0),
    )
    .expect("orchestrator")
}

fn ms(at: &str) -> Option<i64> {
    Some(parse_timestamp(at).expect("timestamp"))
}

#[test]
fn finds_agents_by_task_text_newest_first() {
    let t = Temp::new("search-text");
    let (_store, db) = build(&t, "UTC");
    let all = find(&db, "index");
    assert_eq!(found(&db, "index"), [W3, W1], "any case, newest first");
    assert_eq!(found(&db, "sit INDEX"), [W1], "every word, in any order");
    assert_eq!(found(&db, "index nowhere"), [""; 0]);
    assert_eq!(
        all[0],
        SearchResult {
            id: all[0].id,
            kind: "subagent".into(),
            name: None,
            agent_type: Some("implementer".into()),
            description: Some("Amet INDEX elit".into()),
            cwd: Some("/work/ipsum".into()),
            session_id: T.into(),
            agent_id: Some(W3.into()),
            first_ms: ms("2026-12-07T09:00:00.000Z"),
            last_ms: ms("2026-12-07T09:10:00.000Z"),
            links: vec![],
        }
    );
}

#[test]
fn finds_agents_by_their_own_and_their_registry_name() {
    let t = Temp::new("search-name");
    let (_store, db) = build(&t, "UTC");
    assert_eq!(found(&db, "Ipsum-7"), [T]);
    let listed = find(&db, "amet-reg");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, G);
    assert_eq!(listed[0].name.as_deref(), Some("amet-registry"));
    assert_eq!(listed[0].links, [listed[0].id], "a chain of one");
}

#[test]
fn a_clear_chain_is_one_result_under_its_latest_name() {
    let t = Temp::new("search-chain");
    let (mut store, db) = build(&t, "UTC");
    let links = [H1, H2, H3].map(|s| orchestrator(&db, s));
    for query in ["director_topic", "lorem-1", "dolor-2"] {
        let hits = find(&db, query);
        assert_eq!(hits.len(), 1, "{query}");
        let chain = &hits[0];
        assert_eq!(chain.kind, "orchestrator");
        assert_eq!(chain.name.as_deref(), Some("director_topic_dolor-2"));
        assert_eq!((chain.id, &*chain.session_id), (links[2], H3));
        assert_eq!(chain.links, links, "every link, in start order");
        assert_eq!(chain.first_ms, ms("2026-12-05T09:00:00.000Z"));
        assert_eq!(chain.last_ms, ms("2026-12-10T10:05:00.000Z"));
    }

    // The drawn link has no title, so a registry row still naming the first
    // session names the chain, ahead of the earlier links' titles.
    list(&mut store, 2, H1, "director_topic_sit-3", 6000);
    for query in ["sit-3", "lorem-1"] {
        let hits = find(&db, query);
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].name.as_deref(), Some("director_topic_sit-3"));
        assert_eq!(hits[0].links, links);
    }
    // The newest registry row is the chain's name, whichever link it names.
    list(&mut store, 3, H3, "director_topic_amet-4", 7000);
    let hits = find(&db, "lorem-1");
    assert_eq!(hits[0].name.as_deref(), Some("director_topic_amet-4"));
}

#[test]
fn an_empty_registry_name_is_no_name() {
    let t = Temp::new("search-empty-name");
    let (mut store, db) = build(&t, "UTC");
    list(&mut store, 2, G, "", 6000);
    let hits = find(&db, "2026-12-06 amet-registry");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name.as_deref(), Some("amet-registry"));
    list(&mut store, 1, G, "", 7000);
    let names: Vec<_> = find(&db, "2026-12-06")
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, [Some("director_topic_dolor-2".into()), None]);
}

#[test]
fn finds_agents_running_on_a_day_or_in_a_range() {
    let t = Temp::new("search-day");
    let (_store, db) = build(&t, "UTC");
    assert_eq!(found(&db, "2026-12-07"), [H3, T, W3], "the chain spans it");
    let range = [H3, T, W3, G];
    assert_eq!(found(&db, "2026-12-06..2026-12-07"), range);
    assert_eq!(found(&db, "2026-12-07..2026-12-06"), range, "either way");
    assert_eq!(found(&db, "index 2026-12-05"), [W1], "with text");
    assert_eq!(found(&db, "2026-12-04"), [""; 0]);
    assert_eq!(found(&db, "2026-12-11"), [""; 0]);
    for text in ["2026-13-01", "2026-12-07..", "2026-12"] {
        assert_eq!(found(&db, text), [""; 0], "{text} is text, not a day");
    }
}

#[test]
fn a_day_is_the_stores_local_day() {
    let utc = Temp::new("search-utc");
    let (_store, db) = build(&utc, "UTC");
    assert_eq!(found(&db, "layout 2026-12-08"), [W2]);
    assert_eq!(found(&db, "layout 2026-12-09"), [""; 0]);
    let paris = Temp::new("search-paris");
    let (_store, db) = build(&paris, "Europe/Paris");
    assert_eq!(found(&db, "layout 2026-12-08"), [W2]);
    assert_eq!(found(&db, "layout 2026-12-09"), [W2], "00:20 in Paris");
}

#[test]
fn returns_at_most_limit_and_nothing_for_a_blank_query() {
    let t = Temp::new("search-limit");
    let (_store, db) = build(&t, "UTC");
    let first = search(&db, "index", 1).expect("search");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].agent_id.as_deref(), Some(W3), "the newest");
    assert_eq!(search(&db, "index", 0), Ok(vec![]));
    for blank in ["", " \t"] {
        assert_eq!(find(&db, blank), [], "no browsable history list");
    }
}

/// Every result of a query for all six agents.
fn everything(db: &Connection) -> Vec<SearchResult> {
    find(db, "2026-01-01..2026-12-31")
}

#[test]
fn a_session_waiting_for_its_rollup_reads_right() {
    let t = Temp::new("search-settled");
    let (_store, db) = build(&t, "UTC");
    let settled = everything(&db);
    assert_eq!(settled.len(), 6);

    let t = Temp::new("search-stale");
    let home = fixture_home("search-home");
    let mut store = Store::open_in(t.db(), "UTC").expect("open");
    store
        .ingest_graph(&discover(&home).expect("discover"))
        .expect("graph");
    for path in transcripts(&home) {
        store.ingest_deferred(&batch(&path)).expect("ingest");
    }
    list(&mut store, 1, G, "amet-registry", 5000);
    let db = Store::open_reader(t.db()).expect("reader");
    let owed: i64 = db
        .query_row(
            "SELECT count(*) FROM agents WHERE last_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .expect("owed");
    assert_eq!(owed, 8, "no span is stored yet");
    assert_eq!(everything(&db), settled, "read from the records");
}

#[test]
fn a_bookkeeping_record_is_not_part_of_a_span() {
    let t = Temp::new("search-bookkeeping");
    let (mut store, db) = build(&t, "UTC");
    let before = everything(&db);
    let path: Arc<Path> = transcripts(&fixture_home("search-home"))
        .into_iter()
        .find(|p| p.ends_with(format!("{T}.jsonl")))
        .expect("T's transcript")
        .into();
    for (n, kind) in ["custom-title", "ai-title", "cost-state"]
        .iter()
        .enumerate()
    {
        let value = serde_json::json!({"type": kind, "sessionId": T,
            "customTitle": "ticket_repo_ipsum-7", "aiTitle": "Lorem", "totalCostUSD": 0.5,
            "modelUsage": {}, "timestamp": format!("2026-12-2{n}T10:00:00.000Z")});
        let record = TailEvent::Record {
            path: path.clone(),
            offset: 1_000_000 + n as u64,
            value,
        };
        store
            .ingest_deferred(&Batch {
                path: path.clone(),
                events: vec![record],
                checkpoint: None,
            })
            .expect("ingest");
        assert_eq!(everything(&db), before, "{kind}, read from the records");
        assert_eq!(store.roll_up(), Ok(1));
        assert_eq!(everything(&db), before, "{kind}, rolled up");
    }
}

#[test]
fn a_store_from_before_the_spans_gets_them() {
    let t = Temp::new("search-upgrade");
    let (store, db) = build(&t, "UTC");
    let settled = everything(&db);
    assert_eq!(settled.len(), 6);
    drop((store, db));
    let old = Connection::open(t.db()).expect("old");
    old.execute_batch(
        "DROP TABLE cloud_launches; ALTER TABLE agents DROP COLUMN first_ms; ALTER TABLE agents DROP COLUMN last_ms;
         PRAGMA user_version = 27;",
    )
    .expect("a v27 store");
    drop(old);
    let _store = Store::open(t.db()).expect("upgrade");
    let db = Store::open_reader(t.db()).expect("reader");
    assert_eq!(everything(&db), settled);
}
