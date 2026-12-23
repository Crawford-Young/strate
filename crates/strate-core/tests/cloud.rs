//! Cloud sessions from the company's roster comment (#178), over scripted
//! `gh` output: no real `gh` and no network is ever touched. Fixtures are
//! synthetic comment pages (`tests/fixtures/cloud`, from `generate.sh`).

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use strate_core::cloud::{self, Roster, STALE_AFTER, Source, Status, fetch, refresh};
use strate_core::store::views::{self, AgentState, GraphAgent, Lane, LiveGraph, Workstream};

mod common;

use common::{Temp, fixtures};

fn page(name: &str) -> io::Result<Vec<u8>> {
    let path = fixtures().join("cloud").join(name);
    Ok(fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}")))
}

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

/// A runner answering each call from `script` in order (an exhausted script
/// is an error), recording every argv.
fn scripted(script: Vec<io::Result<Vec<u8>>>) -> (cloud::Runner, Calls) {
    let calls: Calls = Arc::default();
    let seen = Arc::clone(&calls);
    let mut script: VecDeque<_> = script.into();
    let runner: cloud::Runner = Box::new(move |args| {
        seen.lock().expect("calls").push(args.to_vec());
        script
            .pop_front()
            .unwrap_or_else(|| Err(io::Error::other("script exhausted")))
    });
    (runner, calls)
}

/// The fixture's roster: both pages.
fn good() -> cloud::Runner {
    scripted(vec![page("page1.json"), page("page2.json")]).0
}

fn source() -> Source {
    "lorem/ledger#7".parse().expect("source")
}

/// `2026-12-03T10:00:00Z`, the fixture roster's `written_at`.
const WRITTEN_MS: i64 = 1_796_292_000_000;
/// A clock a minute after it.
const NOW_MS: i64 = WRITTEN_MS + 60_000;

fn cloud_tabs(db: &Connection) -> Vec<Workstream> {
    views::workstreams(db)
        .expect("workstreams")
        .into_iter()
        .filter(|w| w.cloud)
        .collect()
}

fn graph(db: &Connection, tab: i64) -> LiveGraph {
    views::live_graph(db, tab).expect("graph").expect("a tab")
}

fn by_session<'a>(graph: &'a LiveGraph, id: &str) -> &'a GraphAgent {
    graph
        .agents
        .iter()
        .find(|a| a.session_id == id)
        .unwrap_or_else(|| panic!("{id} not drawn"))
}

#[test]
fn a_source_is_owner_repo_and_issue_number() {
    let source = source();
    assert_eq!(
        (source.owner(), source.repo(), source.number()),
        ("lorem", "ledger", 7)
    );
    assert_eq!(source.to_string(), "lorem/ledger#7");
    assert_eq!(
        " Lorem-1/ledger.x_y#12 "
            .parse::<Source>()
            .expect("trimmed")
            .to_string(),
        "Lorem-1/ledger.x_y#12"
    );
    for bad in [
        "",
        "lorem",
        "lorem/ledger",
        "lorem/ledger#",
        "lorem/ledger#0",
        "lorem/ledger#x",
        "lorem/ledger#-1",
        "/ledger#1",
        "lorem/#1",
        "a/b/c#1",
        "lo rem/ledger#1",
        "lorem/led?ger#1",
    ] {
        let err = bad.parse::<Source>().expect_err(bad);
        assert!(err.contains("owner/repo#N"), "{bad:?}: {err}");
    }
}

#[test]
fn comment_pages_are_read_until_a_short_one_and_the_newest_trusted_roster_wins() {
    let (mut runner, calls) = scripted(vec![page("page1.json"), page("page2.json")]);
    let roster = fetch(&mut runner, &source()).expect("roster");
    let calls = calls.lock().expect("calls");
    assert_eq!(
        *calls,
        [1, 2].map(|n| vec![
            "api".to_string(),
            format!("repos/lorem/ledger/issues/7/comments?per_page=100&page={n}")
        ])
    );
    // Not the older roster, the outsider's newer one or the inline marker.
    assert_eq!(roster.comment_id, 3001);
    assert_eq!(roster.written_at, "2026-12-03T11:00:00+01:00");
    assert_eq!(roster.written_at_ms, WRITTEN_MS);
    let ids: Vec<&str> = roster.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "session_lorem1",
            "session_lorem2",
            "session_lorem3",
            "session_lorem4",
            "session_lorem5",
            "session_lorem6"
        ]
    );
    let director = &roster.sessions[0];
    assert_eq!(director.parent_id, None);
    assert_eq!(director.title, "Lorem director");
    assert_eq!(director.status, Status::Working);
    assert_eq!(director.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(director.tags, ["lorem", "company"]);
    assert_eq!(director.updated_at, "2026-12-03T09:59:00Z");
    assert_eq!(
        director.url.as_deref(),
        Some("https://claude.ai/code/session_lorem1")
    );
    let statuses: Vec<Status> = roster.sessions.iter().map(|s| s.status).collect();
    assert_eq!(
        statuses,
        [
            Status::Working,
            Status::Blocked,
            Status::ReviewReady,
            Status::Completed,
            Status::Failed,
            Status::Working
        ]
    );
    assert_eq!(roster.sessions[1].model, None);
    assert_eq!(
        roster.sessions[1].parent_id.as_deref(),
        Some("session_lorem1")
    );
    assert_eq!(roster.sessions[4].url, None, "a url off claude.ai/code");
}

#[test]
fn an_unreadable_roster_is_an_error_naming_why() {
    let cases: [(io::Result<Vec<u8>>, &str); 6] = [
        (page("schema2.json"), "unknown roster schema 2"),
        (page("no-marker.json"), "no roster comment"),
        (page("bad-json.json"), "bad roster JSON"),
        (Err(io::Error::other("lorem down")), "gh: lorem down"),
        (Ok(b"<html>".to_vec()), "bad gh response"),
        (
            Ok(br#"[{"id":1,"updated_at":"2026-12-03T10:00:00Z","author_association":"OWNER","body":"<!-- strate-roster -->\nno block"}]"#.to_vec()),
            "no ```json block",
        ),
    ];
    for (answer, why) in cases {
        let (mut runner, _) = scripted(vec![answer]);
        let err = fetch(&mut runner, &source()).expect_err(why);
        assert!(err.contains(why), "{why:?}: {err}");
    }
}

/// One-page comment JSON holding one trusted roster comment.
fn one_roster(roster: &str) -> io::Result<Vec<u8>> {
    let body = format!("<!-- strate-roster -->\n```json\n{roster}\n```");
    Ok(serde_json::to_vec(&serde_json::json!([{
        "id": 9, "updated_at": "2026-12-03T10:00:30Z", "author_association": "COLLABORATOR",
        "body": body,
    }]))
    .expect("json"))
}

#[test]
fn a_roster_that_breaks_the_contract_is_an_error() {
    let s = |id: &str, extra: &str| {
        format!(
            r#"{{"id":"{id}","parent_id":null,"title":"Lorem","status_bucket":"working",
                "model":null,"tags":[],"updated_at":"2026-12-03T10:00:00Z"{extra}}}"#
        )
    };
    let roster = |written: &str, sessions: &[String]| {
        format!(
            r#"{{"schema":1,"written_at":"{written}","sessions":[{}]}}"#,
            sessions.join(",")
        )
    };
    let ok = "2026-12-03T10:00:00Z";
    for (json, why) in [
        (roster("yesterday", &[s("session_a", "")]), "bad written_at"),
        (
            roster(ok, &[s("session_a", ""), s("session_a", "")]),
            "session_a twice",
        ),
        (roster(ok, &[s("", "")]), "empty session id"),
        (
            roster(ok, &[s("session_a", "")]).replace("working", "sleeping"),
            "bad roster JSON",
        ),
        (r#"{"written_at":"x"}"#.to_string(), "no roster schema"),
    ] {
        let (mut runner, _) = scripted(vec![one_roster(&json)]);
        let err = fetch(&mut runner, &source()).expect_err(why);
        assert!(err.contains(why), "{why:?}: {err}");
    }
    // Missing optional fields read as none; unknown ones are ignored.
    let (mut runner, _) = scripted(vec![one_roster(&format!(
        r#"{{"schema":1,"written_at":"{ok}","extra":1,"sessions":[{{"id":"session_b",
            "title":"Lorem","status_bucket":"failed","updated_at":"{ok}","lorem":true}}]}}"#
    ))]);
    let roster = fetch(&mut runner, &source()).expect("lenient");
    let b = &roster.sessions[0];
    assert_eq!((&b.parent_id, &b.model, &b.url), (&None, &None, &None));
    assert!(b.tags.is_empty());
}

#[test]
fn more_than_fifty_full_pages_is_an_error() {
    let full = fs::read(fixtures().join("cloud/page1.json")).expect("page1");
    let (mut runner, calls) = scripted((0..60).map(|_| Ok(full.clone())).collect());
    let err = fetch(&mut runner, &source()).expect_err("too many pages");
    assert!(err.contains("more than 50 pages"), "{err}");
    assert_eq!(calls.lock().expect("calls").len(), 50);
}

#[test]
fn the_roster_draws_as_cloud_tabs_each_root_over_its_tree() {
    let temp = Temp::new("cloud-tree");
    let (mut store, db) = temp.open();
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");

    let tabs = cloud_tabs(&db);
    let names: Vec<&str> = tabs.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["Lorem director", "Orphan lorem"], "each root a tab");
    let director = &tabs[0];
    assert!(director.id < 0, "a cloud id never names an agent row");
    assert!(director.live && !director.fallback);
    assert_eq!(director.director, None);
    assert_eq!(director.session_id.as_deref(), Some("session_lorem1"));
    assert_eq!(director.state, AgentState::NeedsYou, "lorem2 is blocked");
    assert_eq!(director.needs_you, 1);
    assert_eq!((director.cost_usd, director.unpriced), (None, 0));
    assert_eq!((director.pid, director.started_at_ms), (None, None));
    assert_eq!(tabs[1].state, AgentState::Working);
    assert_eq!(tabs[1].needs_you, 0);

    let g = graph(&db, director.id);
    assert_eq!(g.session_id, "session_lorem1");
    assert!(g.live);
    assert_eq!((g.session_cost_usd, g.run_ms), (None, None));
    let order: Vec<&str> = g.agents.iter().map(|a| a.session_id.as_str()).collect();
    assert_eq!(
        order,
        [
            "session_lorem1",
            "session_lorem2",
            "session_lorem3",
            "session_lorem4",
            "session_lorem5"
        ],
        "the root, then each subtree in roster order"
    );
    let id = |s: &str| by_session(&g, s).id;
    let mut edges: Vec<(i64, i64, &str)> = g
        .edges
        .iter()
        .map(|e| (e.parent, e.child, e.kind.as_str()))
        .collect();
    edges.sort();
    let mut want = vec![
        (id("session_lorem1"), id("session_lorem2"), "directs"),
        (id("session_lorem2"), id("session_lorem3"), "directs"),
        (id("session_lorem2"), id("session_lorem4"), "directs"),
        (id("session_lorem1"), id("session_lorem5"), "directs"),
    ];
    want.sort();
    assert_eq!(edges, want);
    assert_eq!(id("session_lorem1"), director.id);

    let states: Vec<AgentState> = g.agents.iter().map(|a| a.state).collect();
    assert_eq!(
        states,
        [
            AgentState::Working,
            AgentState::NeedsYou,
            AgentState::Idle,
            AgentState::Done,
            AgentState::Done
        ]
    );
    for a in &g.agents {
        assert_eq!(a.lane, Lane::Cloud);
        assert_eq!(a.kind, "orchestrator");
        assert_eq!(a.agent_id, None);
        assert_eq!(
            (a.cost_usd, a.context_tokens, a.context_pct),
            (None, None, None)
        );
        assert_eq!((&a.cwd, &a.git_branch), (&None, &None));
        assert!(a.id < 0);
    }
    let root = by_session(&g, "session_lorem1");
    assert_eq!(root.parent, None);
    assert_eq!(root.name.as_deref(), Some("Lorem director"));
    assert_eq!(root.model.as_deref(), Some("claude-opus-5-5"));
    let info = root.cloud.as_ref().expect("cloud info");
    assert_eq!(info.status, Some(Status::Working));
    assert_eq!(
        info.url.as_deref(),
        Some("https://claude.ai/code/session_lorem1")
    );
    assert_eq!(info.tags, ["lorem", "company"]);
    assert_eq!(info.updated_at.as_deref(), Some("2026-12-03T09:59:00Z"));
    let worker = by_session(&g, "session_lorem3");
    assert_eq!(worker.parent, Some(id("session_lorem2")));
    assert_eq!(worker.role.as_deref(), Some("implementer"));
    assert_eq!(worker.charge_key.as_deref(), Some("issue_lorem-7"));
    let unnamed = by_session(&g, "session_lorem4");
    assert_eq!((&unnamed.role, &unnamed.charge_key), (&None, &None));
    assert_eq!(
        by_session(&g, "session_lorem5")
            .cloud
            .as_ref()
            .expect("cloud")
            .url,
        None
    );

    let roster = g.roster.as_ref().expect("a cloud graph carries its roster");
    assert_eq!(roster.source, "lorem/ledger#7");
    assert_eq!(
        roster.written_at.as_deref(),
        Some("2026-12-03T11:00:00+01:00")
    );
    assert_eq!(roster.written_at_ms, Some(WRITTEN_MS));
    assert_eq!(roster.checked_at_ms, Some(NOW_MS));
    assert_eq!(roster.error, None);

    let orphan = graph(&db, tabs[1].id);
    assert_eq!(orphan.agents.len(), 1);
    assert_eq!(orphan.agents[0].parent, None, "its parent is in no roster");

    let waits = views::needs_you(&db).expect("needs you");
    assert_eq!(waits.len(), 1);
    let wait = &waits[0];
    assert_eq!(wait.source, "cloud");
    assert_eq!(wait.session_id.as_deref(), Some("session_lorem2"));
    assert_eq!(
        wait.workstream,
        Some(director.id),
        "counts on its root's tab"
    );
    assert_eq!(wait.waiting_for.as_deref(), Some("director_repo_lorem"));
    assert_eq!(wait.since_ms, Some(WRITTEN_MS - 10 * 60_000));
    assert_eq!(wait.agent_id, None);

    assert_eq!(views::live_graph(&db, -999).expect("graph"), None);
    let local = views::live_graph(&db, 1).expect("graph");
    assert_eq!(local, None, "no local tab");
}

/// A schema-1 roster of `(id, parent)` sessions, all working.
fn roster_of(sessions: &[(&str, Option<&str>)]) -> io::Result<Vec<u8>> {
    let sessions: Vec<serde_json::Value> = sessions
        .iter()
        .map(|(id, parent)| {
            serde_json::json!({"id": id, "parent_id": parent, "title": id,
                "status_bucket": "working", "model": null, "tags": [],
                "updated_at": "2026-12-03T10:00:00Z"})
        })
        .collect();
    one_roster(
        &serde_json::json!({"schema": 1, "written_at": "2026-12-03T10:00:00Z",
            "sessions": sessions})
        .to_string(),
    )
}

/// Each cloud tab's root session and id.
fn tab_ids(db: &Connection) -> Vec<(String, i64)> {
    cloud_tabs(db)
        .into_iter()
        .map(|w| (w.session_id.expect("a root"), w.id))
        .collect()
}

#[test]
fn a_departed_sessions_id_is_never_reused() {
    let temp = Temp::new("cloud-reuse");
    let (mut store, db) = temp.open();
    let write = |store: &mut strate_core::store::Store, roster, at| {
        let (mut runner, _) = scripted(vec![roster]);
        refresh(store, &mut runner, &source(), at).expect("refresh");
    };
    write(&mut store, roster_of(&[("a", None), ("b", None)]), NOW_MS);
    let first: Vec<i64> = tab_ids(&db).iter().map(|(_, id)| *id).collect();
    // b leaves and c arrives: c must not take b's id, or a selected tab or
    // node would silently become another session.
    write(
        &mut store,
        roster_of(&[("a", None), ("c", None)]),
        NOW_MS + 1,
    );
    let second = tab_ids(&db);
    let c = second.iter().find(|(s, _)| s == "c").expect("c").1;
    assert!(
        !first.contains(&c),
        "c took a departed id: {first:?} -> {second:?}"
    );
    // Nor after cloud is turned off and every row goes.
    store.cloud_retain(None).expect("off");
    write(&mut store, roster_of(&[("d", None)]), NOW_MS + 2);
    let d = tab_ids(&db)[0].1;
    assert!(!first.contains(&d) && d != c, "d took a departed id: {d}");
}

#[test]
fn cloud_tabs_keep_their_order_and_start_across_roster_writes() {
    let temp = Temp::new("cloud-order");
    let (mut store, db) = temp.open();
    let started = |db: &Connection| -> Vec<(String, Option<String>)> {
        cloud_tabs(db)
            .into_iter()
            .map(|w| (w.name, w.started_at))
            .collect()
    };
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    let first = started(&db);
    let seen = "2026-12-03T10:01:00.000Z";
    assert_eq!(
        first,
        [
            ("Lorem director".to_string(), Some(seen.to_string())),
            ("Orphan lorem".to_string(), Some(seen.to_string()))
        ],
        "started when strate first saw the root, in the transcripts' UTC format; roster order"
    );
    // A later write moves every updated_at; the tabs stay put.
    let later = String::from_utf8(page("page2.json").expect("page2"))
        .expect("utf8")
        .replace("2026-12-03T09:", "2026-12-03T11:");
    let (mut runner, _) = scripted(vec![page("page1.json"), Ok(later.into_bytes())]);
    refresh(&mut store, &mut runner, &source(), NOW_MS + 5 * 60_000).expect("refresh");
    assert_eq!(started(&db), first);
    // A root first seen later starts later, so it sorts first, as a newer
    // local tab does.
    let (mut runner, _) = scripted(vec![roster_of(&[
        ("session_lorem1", None),
        ("session_lorem6", None),
        ("session_new", None),
    ])]);
    refresh(&mut store, &mut runner, &source(), NOW_MS + 10 * 60_000).expect("refresh");
    let order: Vec<String> = cloud_tabs(&db).into_iter().map(|w| w.name).collect();
    assert_eq!(order, ["session_new", "session_lorem1", "session_lorem6"]);
}

#[test]
fn a_refresh_keeps_ids_and_a_session_that_left_the_roster_goes() {
    let temp = Temp::new("cloud-ids");
    let (mut store, db) = temp.open();
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    let before = graph(&db, cloud_tabs(&db)[0].id);
    let roster = r#"{"schema":1,"written_at":"2026-12-03T10:05:00Z","sessions":[
        {"id":"session_lorem1","parent_id":null,"title":"Lorem director","status_bucket":"completed",
         "model":null,"tags":[],"updated_at":"2026-12-03T10:05:00Z"},
        {"id":"session_lorem3","parent_id":"session_lorem1","title":"Lorem","status_bucket":"working",
         "model":null,"tags":[],"updated_at":"2026-12-03T10:05:00Z"}]}"#;
    let (mut runner, _) = scripted(vec![one_roster(roster)]);
    refresh(&mut store, &mut runner, &source(), NOW_MS + 1).expect("refresh");
    let tabs = cloud_tabs(&db);
    assert_eq!(tabs.len(), 1, "lorem6 left the roster");
    let after = graph(&db, tabs[0].id);
    assert_eq!(
        after.agents.iter().map(|a| a.id).collect::<Vec<_>>(),
        [
            by_session(&before, "session_lorem1").id,
            by_session(&before, "session_lorem3").id
        ],
        "a session keeps its id across rosters"
    );
    assert!(tabs[0].live, "a running child keeps a finished root's tab");
    assert_eq!(tabs[0].state, AgentState::Working);
}

#[test]
fn a_finished_tree_has_no_live_tab_and_a_parent_cycle_still_draws() {
    let temp = Temp::new("cloud-cycle");
    let (mut store, db) = temp.open();
    let roster = r#"{"schema":1,"written_at":"2026-12-03T10:00:00Z","sessions":[
        {"id":"session_done","parent_id":null,"title":"Done","status_bucket":"completed",
         "model":null,"tags":[],"updated_at":"2026-12-03T10:00:00Z"},
        {"id":"session_x","parent_id":"session_y","title":"X","status_bucket":"review_ready",
         "model":null,"tags":[],"updated_at":"2026-12-03T10:00:00Z"},
        {"id":"session_y","parent_id":"session_x","title":"Y","status_bucket":"working",
         "model":null,"tags":[],"updated_at":"2026-12-03T10:00:00Z"}]}"#;
    let (mut runner, _) = scripted(vec![one_roster(roster)]);
    refresh(&mut store, &mut runner, &source(), NOW_MS).expect("refresh");
    let tabs = cloud_tabs(&db);
    let summary: Vec<(&str, bool, AgentState)> = tabs
        .iter()
        .map(|w| (w.name.as_str(), w.live, w.state))
        .collect();
    assert_eq!(
        summary,
        [
            ("X", true, AgentState::Working),
            ("Done", false, AgentState::Done)
        ],
        "a cycle breaks at its first session; live tabs first"
    );
    let cycle = graph(&db, tabs[0].id);
    let drawn: Vec<(&str, Option<i64>)> = cycle
        .agents
        .iter()
        .map(|a| (a.session_id.as_str(), a.parent))
        .collect();
    assert_eq!(
        drawn,
        [("session_x", None), ("session_y", Some(tabs[0].id))]
    );
    assert!(!graph(&db, tabs[1].id).live);
}

#[test]
fn a_failed_refresh_keeps_the_rows_and_records_why_until_one_succeeds() {
    let temp = Temp::new("cloud-fail");
    let (mut store, db) = temp.open();
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    let tab = cloud_tabs(&db)[0].id;
    let first = graph(&db, tab);

    for (answer, why, at) in [
        (page("schema2.json"), "unknown roster schema 2", NOW_MS + 1),
        (
            Err(io::Error::other("lorem down")),
            "gh: lorem down",
            NOW_MS + 2,
        ),
        (page("no-marker.json"), "no roster comment", NOW_MS + 3),
    ] {
        let (mut runner, _) = scripted(vec![answer]);
        refresh(&mut store, &mut runner, &source(), at).expect("refresh");
        let g = graph(&db, tab);
        assert_eq!(g.agents, first.agents, "{why}: old rows kept");
        let roster = g.roster.expect("roster");
        assert!(
            roster.error.as_deref().is_some_and(|e| e.contains(why)),
            "{why}: {:?}",
            roster.error
        );
        assert_eq!(roster.written_at_ms, Some(WRITTEN_MS), "{why}");
        assert_eq!(roster.checked_at_ms, Some(at));
    }
    refresh(&mut store, &mut good(), &source(), NOW_MS + 4).expect("refresh");
    assert_eq!(graph(&db, tab).roster.expect("roster").error, None);
}

#[test]
fn a_failure_before_any_roster_draws_nothing_but_is_recorded() {
    let temp = Temp::new("cloud-first-fail");
    let (mut store, db) = temp.open();
    let (mut runner, _) = scripted(vec![Err(io::Error::other("lorem down"))]);
    refresh(&mut store, &mut runner, &source(), NOW_MS).expect("refresh");
    assert!(cloud_tabs(&db).is_empty());
    let status = views::cloud_roster(&db).expect("read").expect("recorded");
    assert_eq!(status.error.as_deref(), Some("gh: lorem down"));
    assert_eq!((status.written_at_ms, status.stale_at_ms), (None, None));
}

#[test]
fn a_stale_roster_is_marked_not_hidden() {
    let temp = Temp::new("cloud-stale");
    let (mut store, db) = temp.open();
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    let later = WRITTEN_MS + STALE_AFTER.as_millis() as i64;
    let tab = cloud_tabs(&db)[0].id;
    let roster = graph(&db, tab).roster.expect("roster");
    assert_eq!(roster.stale_at_ms, Some(later));
    assert!(!roster.stale(later - 1));
    assert!(roster.stale(later), "stale once written_at is that old");
    assert_eq!(graph(&db, tab).agents.len(), 5, "still drawn");
    assert_eq!(STALE_AFTER.as_secs(), 30 * 60);
}

#[test]
fn turning_cloud_off_or_onto_another_source_drops_the_old_rows() {
    let temp = Temp::new("cloud-off");
    let (mut store, db) = temp.open();
    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    store
        .cloud_retain(Some("lorem/ledger#7"))
        .expect("same source");
    assert_eq!(cloud_tabs(&db).len(), 2, "the same source keeps its rows");
    store
        .cloud_retain(Some("lorem/ledger#8"))
        .expect("another source");
    assert!(cloud_tabs(&db).is_empty());
    assert_eq!(views::cloud_roster(&db).expect("read"), None);

    refresh(&mut store, &mut good(), &source(), NOW_MS).expect("refresh");
    store.cloud_retain(None).expect("off");
    assert!(cloud_tabs(&db).is_empty());
    assert_eq!(views::cloud_roster(&db).expect("read"), None);
    assert!(views::needs_you(&db).expect("needs you").is_empty());
}

#[test]
fn the_roster_type_is_public_for_hosts() {
    let roster = Roster {
        comment_id: 1,
        written_at: "2026-12-03T10:00:00Z".into(),
        written_at_ms: WRITTEN_MS,
        sessions: vec![],
    };
    assert!(roster.sessions.is_empty());
    assert_eq!(cloud::MARKER, "<!-- strate-roster -->");
    assert_eq!(cloud::SCHEMA, 1);
    assert_eq!(cloud::EVERY.as_secs(), 60);
    assert_eq!(
        serde_json::to_value(Status::ReviewReady).expect("json"),
        "review_ready"
    );
    assert_eq!(serde_json::to_value(Lane::Cloud).expect("json"), "cloud");
}
