//! Cloud sessions started with `claude --cloud` (#113): the agent under its
//! launcher, what its result and the roster say of it, and what draws
//! nothing. Synthetic records and rosters, and the fixture home
//! `launch-home`, go into a store in a temp dir.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use strate_core::cloud::{self, Status};
use strate_core::discovery::{AgentRef, Graph, Link, SubagentMeta, SubagentNode, discover};
use strate_core::store::Store;
use strate_core::store::views::{self, AgentState, GraphAgent, Lane, LiveGraph};
use strate_core::tail::{Batch, TailEvent};

mod common;
use common::{Temp, batch, fixture_home, transcripts};

/// `2026-12-03T10:01:00Z`, a minute after the rosters are written.
const NOW_MS: i64 = 1_796_292_060_000;
const PAGE: &str = "https://claude.ai/code/session_lorem1";
const LAUNCH: &str = "claude --cloud 'Lorem ipsum\ndolor'";
const PRINTED: &str =
    "Session ID: session_lorem1\nView: https://claude.ai/code/session_lorem1?from=cli&m=0";

fn shell(id: &str, command: &str) -> Value {
    json!({"type": "assistant", "timestamp": "2026-12-03T10:00:00.000Z", "message": {
        "role": "assistant", "content": [{"type": "tool_use", "id": id, "name": "Bash",
            "input": {"command": command}}]}})
}

fn result(id: &str, text: &str) -> Value {
    json!({"type": "user", "timestamp": "2026-12-03T10:00:05.000Z", "message": {"role": "user",
        "content": [{"type": "tool_result", "tool_use_id": id, "content": text}]},
        "toolUseResult": {"stdout": text, "stderr": "", "interrupted": false}})
}

fn path(t: &Temp, agent: Option<&str>) -> PathBuf {
    let project = t.path().join("projects/-work-x");
    match agent {
        None => project.join("s1.jsonl"),
        Some(a) => project.join(format!("s1/subagents/agent-{a}.jsonl")),
    }
}

fn feed(store: &mut Store, t: &Temp, agent: Option<&str>, from: u64, lines: &[Value]) {
    let path: Arc<Path> = path(t, agent).into();
    let events = lines
        .iter()
        .zip(from..)
        .map(|(value, at)| TailEvent::Record {
            path: path.clone(),
            offset: at * 100,
            value: value.clone(),
        });
    let batch = Batch {
        events: events.collect(),
        path: path.clone(),
        checkpoint: None,
    };
    store.ingest(&batch).expect("ingest");
}

fn open(t: &Temp) -> Store {
    Store::open_in(t.db(), "UTC").expect("open")
}

fn graph(t: &Temp) -> LiveGraph {
    let db = Store::open_reader(t.db()).expect("reader");
    let id = db
        .query_row(
            "SELECT id FROM agents WHERE agent_id IS NULL AND session_id = 's1'",
            [],
            |r| r.get(0),
        )
        .expect("s1");
    views::live_graph(&db, id).expect("graph").expect("some")
}

fn cloud_of(g: &LiveGraph) -> Vec<&GraphAgent> {
    g.agents.iter().filter(|a| a.lane == Lane::Cloud).collect()
}

/// The titles drawn when `command` prints `text`.
fn titles(name: &str, command: &str, text: &str) -> Vec<String> {
    let t = Temp::new(name);
    feed(
        &mut open(&t),
        &t,
        None,
        0,
        &[shell("t1", command), result("t1", text)],
    );
    let g = graph(&t);
    cloud_of(&g)
        .iter()
        .map(|a| a.name.clone().expect("name"))
        .collect()
}

/// Reads a roster listing `session` (none when empty) into `store`.
fn roster(store: &mut Store, session: &str) {
    let sessions = if session.is_empty() {
        json!([])
    } else {
        json!([{"id": session, "parent_id": null, "title": "Dolor", "status_bucket": "working",
            "model": "claude-opus-4-6", "tags": ["sit"], "updated_at": "2026-12-03T09:00:00Z"}])
    };
    let roster = json!({"schema": 1, "written_at": "2026-12-03T10:00:00Z", "sessions": sessions});
    let body = format!("<!-- strate-roster -->\n```json\n{roster}\n```");
    let page = serde_json::to_vec(&json!([{"id": 9, "updated_at": "2026-12-03T10:00:30Z",
        "author_association": "COLLABORATOR", "body": body}]))
    .expect("json");
    let mut runner: cloud::Runner = Box::new(move |_| Ok(page.clone()));
    let source = "lorem/ledger#7".parse().expect("source");
    cloud::refresh(store, &mut runner, &source, NOW_MS).expect("refresh");
}

#[test]
fn a_launch_is_drawn_under_its_launcher_with_only_what_is_known() {
    for late in [true, false] {
        let t = Temp::new("claunch-one");
        let mut store = open(&t);
        let mut lines = [shell("t1", LAUNCH), result("t1", PRINTED)];
        if !late {
            lines.reverse();
        }
        feed(&mut store, &t, None, 0, &lines[..1]);
        let before = graph(&t);
        assert!(cloud_of(&before).is_empty(), "nothing named yet");
        feed(&mut store, &t, None, 1, &lines[1..]);
        let g = graph(&t);
        let [a] = cloud_of(&g)[..] else {
            panic!("one: {:?}", g.agents)
        };
        let main = g.agents[0].id;
        assert_eq!((a.id, a.parent), (-(1 << 40) - 1, Some(main)));
        assert_eq!(a.name.as_deref(), Some("Lorem ipsum"));
        assert_eq!(
            (a.session_id.as_str(), a.state),
            ("session_lorem1", AgentState::Idle)
        );
        assert_eq!(
            (&a.model, a.cost_usd, a.context_tokens),
            (&None, None, None)
        );
        let c = a.cloud.as_ref().expect("cloud");
        assert_eq!(
            (c.status, c.url.as_deref(), &c.updated_at),
            (None, Some(PAGE), &None)
        );
        assert!(
            g.edges
                .iter()
                .any(|e| (e.parent, e.child) == (main, a.id) && e.kind == "directs")
        );
        assert_eq!(
            (g.live, g.session_cost_usd),
            (before.live, before.session_cost_usd)
        );
        assert!(g.roster.is_none());
    }
}

#[test]
fn a_launch_that_names_no_session_draws_nothing() {
    for (command, text) in [
        (LAUNCH, r#"{"ok":false,"error":"lorem"}"#),
        (LAUNCH, "Lorem ipsum"),
        (LAUNCH, "https://evil.example/code/session_lorem1"),
        ("claude -p 'Lorem' --cloud session_lorem1", PRINTED),
        ("claude --bg 'Lorem'", PRINTED),
    ] {
        assert_eq!(
            titles("claunch-none", command, text),
            [""; 0],
            "{command} {text}"
        );
    }
    let t = Temp::new("claunch-error");
    let mut failed = result("t1", PRINTED);
    failed["message"]["content"][0]["is_error"] = json!(true);
    feed(&mut open(&t), &t, None, 0, &[shell("t1", LAUNCH), failed]);
    assert!(cloud_of(&graph(&t)).is_empty());
}

#[test]
fn the_launches_of_one_command_pair_with_its_sessions_in_order() {
    let two = "claude -n lorem --cloud 'A'; claude --cloud 'Ipsum'";
    let (a, b) = (
        "https://claude.ai/code/session_a1",
        "https://claude.ai/code/session_b2",
    );
    assert_eq!(
        titles("claunch-two", two, &format!("{a}\n{a}\n{b}")),
        ["lorem", "Ipsum"]
    );
    let failed = format!("{{\"ok\":false}}\n{b}");
    assert_eq!(
        titles("claunch-half", two, &failed),
        ["session_b2"],
        "whose it is, is a guess"
    );
    assert_eq!(titles("claunch-same", two, a), ["session_a1"]);
}

/// `git log` prints the session link of a commit trailer beside the
/// launch's own output.
#[test]
fn a_session_the_result_only_mentions_is_not_taken_for_the_launch() {
    let command = "git log -1; claude --cloud 'Lorem'";
    let log = "Claude-Session: https://claude.ai/code/session_old";
    assert_eq!(
        titles("claunch-log", command, &format!("{log}\n{PRINTED}")),
        ["Lorem"],
        "the CLI's own answer says which"
    );
    let bare = format!("{log}\n{PAGE}");
    assert_eq!(titles("claunch-bare", command, &bare), [""; 0], "a guess");
    let g = {
        let t = Temp::new("claunch-log-id");
        let lines = [
            shell("t1", command),
            result("t1", &format!("{log}\n{PRINTED}")),
        ];
        feed(&mut open(&t), &t, None, 0, &lines);
        graph(&t)
    };
    assert_eq!(cloud_of(&g)[0].session_id, "session_lorem1");
}

#[test]
fn a_subagents_launch_hangs_off_the_subagent() {
    let t = Temp::new("claunch-sub");
    let mut store = open(&t);
    let dispatch = json!({"type": "assistant", "timestamp": "2026-12-03T09:59:00.000Z", "message": {
        "role": "assistant", "content": [{"type": "tool_use", "id": "toolu_w1", "name": "Agent",
            "input": {"description": "Lorem"}}]}});
    feed(&mut store, &t, None, 0, &[dispatch]);
    let lines = [shell("t1", LAUNCH), result("t1", PRINTED)];
    feed(&mut store, &t, Some("w1"), 0, &lines);
    let node = SubagentNode {
        session_id: "s1".into(),
        agent_id: "w1".into(),
        path: path(&t, Some("w1")),
        meta: Some(SubagentMeta::default()),
        link: Link::Dispatch {
            parent: AgentRef::Session {
                session_id: "s1".into(),
            },
            tool_use_id: "toolu_w1".into(),
        },
    };
    let found = Graph {
        subagents: vec![node],
        ..Graph::default()
    };
    store.ingest_graph(&found).expect("graph");
    let g = graph(&t);
    let main = g.agents[0].id;
    assert_eq!(cloud_of(&g)[0].parent, Some(main), "the worker is done");
    let db = Store::open_reader(t.db()).expect("reader");
    let g = views::live_graph_with_done(&db, main)
        .expect("graph")
        .expect("some");
    let worker = g
        .agents
        .iter()
        .find(|a| a.agent_id.as_deref() == Some("w1"));
    assert_eq!(cloud_of(&g)[0].parent, Some(worker.expect("w1").id));
}

#[test]
fn the_rosters_facts_win_while_it_lists_the_session_and_the_launch_outlives_it() {
    let t = Temp::new("claunch-roster");
    let mut store = open(&t);
    let again = [shell("t2", "claude --cloud 'Sit'"), result("t2", PAGE)];
    feed(
        &mut store,
        &t,
        None,
        0,
        &[shell("t1", LAUNCH), result("t1", PRINTED)],
    );
    feed(&mut store, &t, None, 2, &again);
    let id = cloud_of(&graph(&t))[0].id;
    let facts = |g: &LiveGraph| {
        let [a] = cloud_of(g)[..] else { panic!("once") };
        assert_eq!(a.id, id);
        (
            a.name.clone().expect("name"),
            a.cloud.as_ref().expect("cloud").status,
            g.roster.is_some(),
        )
    };
    roster(&mut store, "session_lorem1");
    assert_eq!(
        facts(&graph(&t)),
        ("Dolor".into(), Some(Status::Working), true)
    );
    roster(&mut store, "session_other");
    assert_eq!(facts(&graph(&t)), ("Lorem ipsum".into(), None, false));
    roster(&mut store, "session_lorem1");
    store.cloud_retain(None).expect("off");
    assert_eq!(facts(&graph(&t)), ("Lorem ipsum".into(), None, false));
}

#[test]
fn a_v28_store_derives_its_cloud_launches_on_upgrade() {
    let t = Temp::new("claunch-upgrade");
    let two = "claude --cloud 'Lorem'; claude --remote 'Ipsum'";
    let out = "https://claude.ai/code/session_a1 https://claude.ai/code/session_b2";
    feed(
        &mut open(&t),
        &t,
        None,
        0,
        &[shell("t1", two), result("t1", out)],
    );
    let want = format!("{:?}", graph(&t).agents);
    let old = rusqlite::Connection::open(t.db()).expect("old");
    old.execute_batch("DROP TABLE cloud_launches; PRAGMA user_version = 28; UPDATE meta SET value = '3' WHERE key = 'model';")
        .expect("v28");
    drop(old);
    let mut store = open(&t);
    store.rebuild_model().expect("rebuild");
    let g = graph(&t);
    assert_eq!((cloud_of(&g).len(), format!("{:?}", g.agents)), (2, want));
}

/// `launch-home`: a main agent and its subagent each start one session. The
/// main agent's failed launch, and its message to a running session, start
/// none.
#[test]
fn the_fixture_home_draws_each_launch_under_the_agent_that_ran_it() {
    let t = Temp::new("claunch-fixture");
    let home = fixture_home("launch-home");
    let mut store = open(&t);
    store
        .ingest_graph(&discover(&home).expect("discover"))
        .expect("graph");
    for path in transcripts(&home) {
        store.ingest(&batch(&path)).expect("ingest");
    }
    let db = Store::open_reader(t.db()).expect("reader");
    let main = views::workstreams(&db).expect("tabs")[0].id;
    let g = views::live_graph_with_done(&db, main)
        .expect("graph")
        .expect("some");
    let name_of = |id: Option<i64>| {
        let a = g.agents.iter().find(|a| Some(a.id) == id).expect("parent");
        a.agent_id.as_deref()
    };
    let mut drawn: Vec<_> = cloud_of(&g)
        .into_iter()
        .map(|a| {
            let c = a.cloud.as_ref().expect("cloud");
            assert_eq!((c.status, &c.updated_at), (None, &None));
            (
                a.session_id.as_str(),
                a.name.as_deref().expect("name"),
                c.url.as_deref().expect("url"),
                name_of(a.parent),
            )
        })
        .collect();
    drawn.sort_unstable();
    assert_eq!(
        drawn,
        [
            (
                "session_launch1",
                "Lorem ipsum dolor.",
                "https://claude.ai/code/session_launch1",
                None
            ),
            (
                "session_launch2",
                "Dolor title",
                "https://claude.ai/code/session_launch2",
                Some("a9200000000000001")
            ),
        ]
    );
}
