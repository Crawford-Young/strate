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
    drawn(name, command, result("t1", text))
        .into_iter()
        .map(|(_, title)| title)
        .collect()
}

/// [`titles`], the call being an error (its exit code is not 0).
fn titles_on_error(name: &str, command: &str, text: &str) -> Vec<String> {
    let mut failed = result("t1", text);
    failed["message"]["content"][0]["is_error"] = json!(true);
    drawn(name, command, failed)
        .into_iter()
        .map(|(_, title)| title)
        .collect()
}

/// The sessions, each with its title, drawn when `command` is answered by
/// record `result`: the same stored rows whether they come from the live
/// ingest, a rebuild over them, or a rebuild from the events alone.
fn drawn(name: &str, command: &str, result: Value) -> Vec<(String, String)> {
    let t = Temp::new(name);
    feed(&mut open(&t), &t, None, 0, &[shell("t1", command), result]);
    let live = rows(&t);
    for clear in ["", "DELETE FROM cloud_launches;"] {
        let db = rusqlite::Connection::open(t.db()).expect("db");
        db.execute_batch(&format!(
            "{clear} UPDATE meta SET value = '3' WHERE key = 'model';"
        ))
        .expect("an older model");
        drop(db);
        open(&t).rebuild_model().expect("rebuild");
        assert_eq!(rows(&t), live, "rebuilt {clear:?}: {command}");
    }
    let g = graph(&t);
    cloud_of(&g)
        .iter()
        .map(|a| (a.session_id.clone(), a.name.clone().expect("name")))
        .collect()
}

/// Every stored launch: its id, place, session, title and link.
fn rows(t: &Temp) -> Vec<String> {
    let db = Store::open_reader(t.db()).expect("reader");
    db.prepare("SELECT json_array(id, seq, session_id, title, url) FROM cloud_launches ORDER BY id")
        .expect("rows")
        .query_map([], |r| r.get(0))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Reads a roster listing `session` (none when empty) into `store`.
fn roster(store: &mut Store, session: &str) {
    roster_with(store, session, None);
}

/// [`roster`], the session's page being `url`.
fn roster_with(store: &mut Store, session: &str, url: Option<&str>) {
    let sessions = if session.is_empty() {
        json!([])
    } else {
        json!([{"id": session, "parent_id": null, "title": "Dolor", "status_bucket": "working",
            "model": "claude-opus-4-6", "tags": ["sit"], "updated_at": "2026-12-03T09:00:00Z",
            "url": url}])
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
}

/// `is_error` is the whole call's: a later command failed, say.
#[test]
fn an_error_leaves_the_clis_own_answer_and_drops_a_bare_link() {
    assert_eq!(
        titles_on_error("claunch-error", "claude --cloud 'Lorem'; ls nope", PRINTED),
        ["Lorem"]
    );
    assert_eq!(titles("claunch-link", LAUNCH, PAGE), ["Lorem ipsum"]);
    assert_eq!(titles_on_error("claunch-error-link", LAUNCH, PAGE), [""; 0]);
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
    assert_eq!(
        titles("claunch-half", two, &format!("{{\"ok\":false}}\n{b}")),
        [""; 0],
        "beside an answer, a link is no launch's"
    );
    assert_eq!(
        titles("claunch-same", two, a),
        ["session_a1"],
        "whose it is, is a guess"
    );
}

/// The CLI answers each launch, a failed one too, so each keeps its own.
#[test]
fn a_failed_launch_beside_a_good_one_leaves_the_good_one_its_name() {
    let two = "claude --cloud 'A' --output-format json; claude --cloud 'B' --output-format json";
    let (failed, good) = (
        r#"{"ok":false,"error":"lorem"}"#,
        r#"{"ok":true,"session_id":"session_b2"}"#,
    );
    for (text, want) in [
        (format!("{failed}\n{good}"), &["B"][..]),
        (format!("{good}\n{failed}"), &["A"]),
        (format!("{failed}\n{failed}"), &[]),
        // One of them said nothing: whose the answer is, is a guess.
        (good.to_string(), &["session_b2"]),
        (format!("lorem failed\n{good}\n{good}"), &["session_b2"]),
        // More answers than launches: some other command's are among them.
        (format!("{failed}\n{good}\nSession ID: session_c3"), &[]),
    ] {
        assert_eq!(titles("claunch-answers", two, &text), want, "{text}");
    }
    let titled = r#"{"ok":true,"session_id":"session_b2","title":"Sit"}"#;
    assert_eq!(titles("claunch-titled", two, titled), ["Sit"]);
}

#[test]
fn launches_run_side_by_side_are_drawn_without_a_guessed_name() {
    let out = "Session ID: session_b2\nSession ID: session_a1";
    for command in [
        "claude --cloud 'A' & claude --cloud 'B' & wait",
        "(claude --cloud 'A') & claude --cloud 'B'",
        "claude --cloud 'A' 2>&1 | tee a.log & claude --cloud 'B'",
    ] {
        assert_eq!(
            titles("claunch-parallel", command, out),
            ["session_b2", "session_a1"],
            "{command}"
        );
    }
    assert_eq!(
        titles(
            "claunch-operator",
            "& 'claude.exe' --cloud 'A' && & claude --cloud 'B'",
            out
        ),
        ["A", "B"],
        "PowerShell's call operator runs one after the other"
    );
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

/// The launch failed, or its output went elsewhere: the one session in the
/// result is another command's.
#[test]
fn a_link_another_command_may_have_printed_is_never_the_launch() {
    let old = "Claude-Session: https://claude.ai/code/session_old";
    for (command, text) in [
        (
            "claude --cloud 'Lorem'; git log -1",
            format!("lorem failed\n{old}"),
        ),
        ("claude --cloud 'Lorem' > out.txt; git log -1", old.into()),
        (
            "claude -p 'Lorem' --environment ccpool_lorem1 --output-format json; git log -1",
            format!("{{\"ok\":false}}\n{old}"),
        ),
        ("claude --cloud 'Lorem' $(git log -1)", old.into()),
        ("claude --cloud 'Lorem'; env", old.into()),
        ("claude --cloud 'Lorem'; tail -5 log.txt", old.into()),
        ("claude --cloud 'Lorem' | tail -5 log.txt", old.into()),
        ("claude --cloud 'Lorem' | tail -n 5 log.txt", old.into()),
        ("claude --cloud 'Lorem' | cat f", old.into()),
        ("claude --cloud 'Lorem' | cat - f", old.into()),
        ("claude --cloud 'Lorem' | cat -n 5", old.into()),
        ("claude --cloud 'Lorem' | cat < f", old.into()),
        ("claude --cloud 'Lorem' | tail -5 <f", old.into()),
        ("claude --cloud 'Lorem' | tee out.txt < f", old.into()),
        ("claude --cloud 'Lorem' | cat <(git log -1)", old.into()),
        ("claude --cloud 'Lorem'; cat", old.into()),
        ("claude --cloud 'Lorem' || tail -5", old.into()),
        ("claude --cloud 'Lorem' && tail -5", old.into()),
        ("claude --cloud 'Lorem'; git log | tail -5", old.into()),
        ("claude --cloud 'Lorem' | tail -5; git log -1", old.into()),
        ("claude --cloud 'Lorem' > out.txt | tail -5", old.into()),
        ("claude --cloud 'Lorem'; set", old.into()),
        ("claude --cloud 'Lorem'; export -p", old.into()),
        ("claude --cloud 'Lorem' >out.txt", old.into()),
        ("claude --cloud 'Lorem' 1>> out.txt", old.into()),
        ("claude --cloud 'Lorem' &> out.txt", old.into()),
        ("claude --cloud 'Lorem' >& out.txt", old.into()),
        ("claude --cloud 'Lorem' > >(cd x)", old.into()),
        ("claude --cloud 'Lorem'", format!("{old}\n{PAGE}")),
    ] {
        assert_eq!(
            titles("claunch-other", command, &text),
            [""; 0],
            "{command}"
        );
    }
    let two = "claude --cloud 'A'; claude --cloud 'B'; git log -1";
    let out = format!("lorem failed\nSession ID: session_b2\n{old}");
    assert_eq!(titles("claunch-other-two", two, &out), ["session_b2"]);
}

#[test]
fn one_huge_line_of_output_is_read_quickly() {
    let out = format!("{}\nSession ID: session_a1", "s".repeat(200_000));
    let start = std::time::Instant::now();
    let drawn = titles("claunch-huge-line", "claude --cloud 'Lorem'", &out);
    assert_eq!(drawn, ["Lorem"]);
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}

#[test]
fn a_bare_link_is_the_launchs_when_nothing_else_in_the_call_prints() {
    for command in [
        "claude --cloud 'Lorem'",
        "cd /work/x && claude --cloud 'Lorem' 2>&1 | tee out.txt",
        "set -e; export A=1; B=2 C=3; mkdir -p x; claude --cloud 'Lorem' || true; sleep 1",
        "claude --cloud 'Lorem' 2>/dev/null",
        "claude --cloud 'Lorem' >&2 2> err.txt",
        "claude --cloud 'Lorem' < /dev/null 2>&1",
        "claude --cloud 'Lorem' 2>&1 # git log",
        "claude --cloud 'Lorem' 2>&1 | tail -5",
        "claude --cloud 'Lorem' 2>&1 | tail -n 5",
        "claude --cloud 'Lorem' | tail -n5 | head -c 100",
        "claude --cloud 'Lorem' | head --lines 5 | cat",
        "claude --cloud 'Lorem' |& tee out.txt | cat -n > /dev/stdout",
        "claude --cloud 'Lorem' |\n  tail --lines=5",
        "(cd x; claude --cloud 'Lorem') | tail -5 2>/dev/null",
    ] {
        assert_eq!(
            titles("claunch-only", command, PAGE),
            ["Lorem"],
            "{command}"
        );
    }
}

#[test]
fn a_session_reads_through_colours_markdown_and_letter_case() {
    let command = "claude --cloud 'Lorem'; git status";
    for text in [
        "\u{1b}[1mSession ID:\u{1b}[0m \u{1b}[36msession_lorem1\u{1b}[0m",
        "session id: session_lorem1",
        "SESSION ID: session_lorem1",
        "- **Session ID:** `session_lorem1`",
        "\u{1b}]0;Lorem\u{7}Session ID: session_\u{1b}(B\u{1b}[mlorem1",
    ] {
        let got = drawn("claunch-look", command, result("t1", text));
        assert_eq!(got, [("session_lorem1".into(), "Lorem".into())], "{text:?}");
    }
    for text in [
        "The old session ID: session_lorem1",
        "x_session id: session_lorem1",
    ] {
        assert_eq!(titles("claunch-prose", command, text), [""; 0], "{text}");
    }
    for text in [
        "**https://claude.ai/code/session_lorem1**",
        "_https://claude.ai/code/session_lorem1_.",
        "\u{1b}[4mhttps://claude.ai/code/session_lorem1\u{1b}[24m",
    ] {
        let got = drawn("claunch-marks", LAUNCH, result("t1", text));
        assert_eq!(
            got,
            [("session_lorem1".into(), "Lorem ipsum".into())],
            "{text:?}"
        );
    }
}

/// Only an object the output prints by itself is the CLI's answer.
#[test]
fn a_session_inside_another_commands_json_is_no_answer() {
    let command = "claude --cloud 'Lorem'; curl -s https://lorem.example";
    for text in [
        r#"{"items":[{"session_id":"session_old"},{"ok":false}]}"#,
        "{\"items\": [\n  \"Session ID: session_old\"\n]}",
    ] {
        assert_eq!(titles("claunch-nested", command, text), [""; 0], "{text}");
    }
}

/// The failure is the message's to the running session, not the launch's.
#[test]
fn a_failed_message_to_a_running_session_is_not_the_launchs_answer() {
    let command = "claude -p 'Sit' --cloud session_a1 --output-format json; claude --cloud 'Lorem'";
    let text = format!("{{\"ok\":false,\"session_id\":\"session_a1\"}}\n{PRINTED}");
    assert_eq!(titles("claunch-message", command, &text), ["Lorem"]);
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
fn a_roster_that_gives_no_link_leaves_the_launchs_own() {
    let t = Temp::new("claunch-roster-url");
    let mut store = open(&t);
    let lines = [shell("t1", LAUNCH), result("t1", PRINTED)];
    feed(&mut store, &t, None, 0, &lines);
    let theirs = "https://claude.ai/code/session_lorem1/lorem";
    for (url, want) in [(None, PAGE), (Some(theirs), theirs)] {
        roster_with(&mut store, "session_lorem1", url);
        let g = graph(&t);
        let c = cloud_of(&g)[0].cloud.as_ref().expect("cloud");
        assert_eq!(c.url.as_deref(), Some(want));
        assert_eq!(
            (c.status, &c.tags[..], c.updated_at.as_deref()),
            (
                Some(Status::Working),
                &["sit".to_string()][..],
                Some("2026-12-03T09:00:00Z")
            )
        );
        assert_eq!(cloud_of(&g)[0].name.as_deref(), Some("Dolor"));
    }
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
