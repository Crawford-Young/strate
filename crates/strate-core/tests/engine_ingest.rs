//! The ingest engine over synthetic transcripts written to temp dirs at test
//! time, with a fake registry command and the hook receiver on a free port.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use strate_core::engine::{Config, Engine, Status};
use strate_core::github;
use strate_core::hooks::HookOptions;
use strate_core::registry::{PollOptions, Runner};
use strate_core::store::views::{self, AgentState};
use strate_core::store::{Store, gh_issues, gh_repos};
use strate_core::tail::TailOptions;

const PATIENCE: Duration = Duration::from_secs(10);

/// A config-dir root plus a state dir, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("strate-engine-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("claude/projects")).expect("root");
        fs::create_dir_all(dir.join("state")).expect("state");
        Self(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("claude")
    }

    fn db(&self) -> PathBuf {
        self.0.join("state/strate.db")
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root().join("projects/-work-alpha").join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(&path, text).expect("write");
        path
    }

    fn config(&self, registry: Option<Runner>, hooks: Option<HookOptions>) -> Config {
        self.config_with(registry, None, hooks)
    }

    fn config_with(
        &self,
        registry: Option<Runner>,
        github: Option<github::Runner>,
        hooks: Option<HookOptions>,
    ) -> Config {
        Config {
            root: self.root(),
            db: self.db(),
            registry,
            github,
            poll: PollOptions {
                every: Duration::from_millis(50),
                ..PollOptions::default()
            },
            hooks,
            cloud: None,
            history_since: None,
            tail: TailOptions {
                rescan_every: Duration::from_millis(100),
                ..TailOptions::default()
            },
            debounce: Duration::from_millis(100),
            rediscover_after: Duration::from_millis(100),
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(value: serde_json::Value) -> String {
    format!("{value}\n")
}

fn session_lines() -> String {
    [
        line(serde_json::json!({"type": "custom-title", "customTitle": "alpha-1"})),
        line(serde_json::json!({"type": "user", "uuid": "u1",
            "timestamp": "2026-10-08T10:00:00.000Z", "cwd": "/work/alpha",
            "message": {"role": "user", "content": "Lorem ipsum."}})),
        line(serde_json::json!({"type": "assistant", "uuid": "u2",
            "timestamp": "2026-10-08T10:00:10.000Z", "requestId": "req-1",
            "message": {"id": "m1", "model": "claude-haiku-4-5",
                "content": [{"type": "tool_use", "id": "toolu_1", "name": "Agent", "input": {}}],
                "usage": {"input_tokens": 1000, "output_tokens": 100}}})),
    ]
    .concat()
}

fn subagent(temp: &Temp, agent: &str, tool_use_id: &str, at: &str) {
    temp.write(
        &format!("s-alpha/subagents/agent-{agent}.meta.json"),
        &serde_json::json!({"agentType": "implementer", "description": "Lorem ipsum",
            "toolUseId": tool_use_id})
        .to_string(),
    );
    temp.write(
        &format!("s-alpha/subagents/agent-{agent}.jsonl"),
        &line(
            serde_json::json!({"type": "assistant", "uuid": format!("{agent}-1"),
            "timestamp": at, "requestId": format!("req-{agent}"),
            "message": {"id": format!("m-{agent}"), "model": "claude-haiku-4-5",
                "content": [], "usage": {"input_tokens": 10, "output_tokens": 1}}}),
        ),
    );
}

/// A registry command listing s-alpha as busy; counts its runs.
fn registry(runs: Arc<AtomicUsize>) -> Runner {
    Box::new(move || {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(
            br#"[{"pid":4101,"cwd":"/work/alpha","kind":"interactive","startedAt":1791000000000,
                "sessionId":"s-alpha","name":"alpha-1","status":"busy"}]"#
                .to_vec(),
        )
    })
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn counter() -> (Arc<AtomicUsize>, impl FnMut() + Send + 'static) {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    (count, move || {
        c.fetch_add(1, Ordering::SeqCst);
    })
}

#[test]
fn it_indexes_then_goes_live_with_registry_and_discovered_edges() {
    let temp = Temp::new("live");
    temp.write("s-alpha.jsonl", &session_lines());
    subagent(&temp, "a1", "toolu_1", "2026-10-08T10:00:20.000Z");
    let (changes, on_change) = counter();
    let runs = Arc::new(AtomicUsize::new(0));
    let engine =
        Engine::start(temp.config(Some(registry(runs.clone())), None), on_change).expect("start");
    let progress = engine.progress();

    wait_for("live", || progress.status() == Status::Live);
    wait_for("a change", || changes.load(Ordering::SeqCst) > 0);
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("the dispatch edge", || {
        let rows = views::tabs(&reader).expect("tabs");
        rows.first()
            .and_then(|w| views::live_graph(&reader, w.id).expect("graph"))
            .is_some_and(|g| g.live && g.edges.len() == 1)
    });
    let rows = views::tabs(&reader).expect("tabs");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "issue_alpha-1", "the charge key of its name");
    assert_eq!(rows[0].state, AgentState::Working);
    assert!(runs.load(Ordering::SeqCst) > 0);
    engine.stop();
}

#[test]
fn a_subagent_dispatched_after_catch_up_gets_its_edge() {
    let temp = Temp::new("late-subagent");
    temp.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    // s-alpha is live, so a2 (never answered) works and is drawn (#81).
    let runs = Arc::new(AtomicUsize::new(0));
    let engine = Engine::start(temp.config(Some(registry(runs)), None), on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);

    subagent(&temp, "a2", "toolu_1", "2026-10-08T10:00:30.000Z");
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("a2's edge", || {
        let rows = views::tabs(&reader).expect("tabs");
        rows.first()
            .and_then(|w| views::live_graph(&reader, w.id).expect("graph"))
            .is_some_and(|g| {
                g.agents
                    .iter()
                    .any(|a| a.agent_id.as_deref() == Some("a2") && a.parent.is_some())
            })
    });
    engine.stop();
}

#[test]
fn a_dispatch_line_written_after_its_subagents_discovery_pass_still_links_it() {
    let temp = Temp::new("late-call");
    let main = temp.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, None), on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);

    subagent(&temp, "a2", "toolu_2", "2026-10-08T10:00:30.000Z");
    let reader = Store::open_reader(temp.db()).expect("reader");
    let result = || -> Option<Option<String>> {
        reader
            .query_row(
                "SELECT dispatch_result FROM agents WHERE agent_id = 'a2'",
                [],
                |r| r.get(0),
            )
            .ok()
    };
    let linked = || -> bool {
        reader
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM edges AS e JOIN agents AS a ON a.id = e.child
                     WHERE a.agent_id = 'a2' AND e.kind = 'dispatch')",
                [],
                |r| r.get(0),
            )
            .expect("edges")
    };
    wait_for("a2's row", || result().is_some());
    // Several times `rediscover_after`: the pass a2 asked for is over.
    thread::sleep(Duration::from_secs(1));
    assert!(!linked(), "nothing names toolu_2 yet");

    let call = line(serde_json::json!({"type": "assistant", "uuid": "u3",
        "timestamp": "2026-10-08T10:00:29.000Z", "requestId": "req-2",
        "message": {"id": "m2", "model": "claude-haiku-4-5",
            "content": [{"type": "tool_use", "id": "toolu_2", "name": "Agent", "input": {}}],
            "usage": {"input_tokens": 1000, "output_tokens": 100}}}));
    let launched = line(serde_json::json!({"type": "user", "uuid": "u4",
        "timestamp": "2026-10-08T10:00:31.000Z",
        "toolUseResult": {"status": "async_launched"},
        "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "toolu_2", "content": "Lorem."}]}}));
    OpenOptions::new()
        .append(true)
        .open(&main)
        .expect("open")
        .write_all(format!("{call}{launched}").as_bytes())
        .expect("append");

    wait_for("a2's dispatch edge", linked);
    wait_for("a2's launch result", || {
        result() == Some(Some("async_launched".into()))
    });
    engine.stop();
}

/// Writes session `s-alpha` with a subagent whose meta is a named pipe,
/// which holds a discovery pass open until the test closes it. The
/// subagent's transcript is empty, so only discovery reads the meta.
#[cfg(unix)]
fn held_meta(temp: &Temp) -> PathBuf {
    temp.write("s-alpha.jsonl", &session_lines());
    let pipe = temp
        .write("s-alpha/subagents/agent-a1.jsonl", "")
        .with_file_name("agent-a1.meta.json");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.expect("mkfifo").success());
    pipe
}

/// Waits until a discovery pass is reading `pipe`, and returns its write
/// end: opening one waits for its reader.
#[cfg(unix)]
fn pass_in(pipe: PathBuf) -> std::fs::File {
    let (opened, pass) = std::sync::mpsc::channel();
    thread::spawn(move || opened.send(OpenOptions::new().write(true).open(pipe)));
    pass.recv_timeout(PATIENCE)
        .expect("a discovery pass reads the meta")
        .expect("pipe")
}

/// A discovery pass reads every transcript, seconds of work on a large
/// config dir; registry polls keep landing while one runs (#227).
#[cfg(unix)]
#[test]
fn registry_polls_are_applied_while_a_discovery_pass_runs() {
    use rusqlite::OptionalExtension;

    let temp = Temp::new("slow-discovery");
    let pipe = held_meta(&temp);

    // Each run lists s-alpha under a new name.
    let runs = Arc::new(AtomicUsize::new(0));
    let polled = runs.clone();
    let runner: Runner = Box::new(move || {
        let n = polled.fetch_add(1, Ordering::SeqCst);
        Ok(format!(
            r#"[{{"pid":4101,"cwd":"/work/alpha","kind":"interactive","startedAt":1791000000000,
                "sessionId":"s-alpha","name":"poll-{n}","status":"busy"}}]"#
        )
        .into_bytes())
    });
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(Some(runner), None), on_change).expect("start");

    let mut meta = pass_in(pipe);

    let reader = Store::open_reader(temp.db()).expect("reader");
    let listed = runs.load(Ordering::SeqCst);
    wait_for("a poll run during the pass", || {
        // No row until the first poll is stored.
        let name: Option<String> = reader
            .query_row("SELECT name FROM registry", [], |r| r.get(0))
            .optional()
            .expect("registry");
        name.is_some_and(|n| n["poll-".len()..].parse::<usize>().expect("run") > listed)
    });

    meta.write_all(br#"{"agentType":"implementer","toolUseId":"toolu_1"}"#)
        .expect("meta");
    drop(meta);
    wait_for("the pass's edge", || {
        reader
            .query_row("SELECT count(*) FROM edges", [], |r| r.get::<_, i64>(0))
            .expect("edges")
            == 1
    });
    engine.stop();
}

/// `stop` leaves a discovery pass still reading to end on its own (#227).
#[cfg(unix)]
#[test]
fn stop_returns_while_a_discovery_pass_runs() {
    let temp = Temp::new("stop-mid-discovery");
    let pipe = held_meta(&temp);
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, None), on_change).expect("start");
    let meta = pass_in(pipe);

    let (stopped, stop) = std::sync::mpsc::channel();
    thread::spawn(move || {
        engine.stop();
        stopped.send(())
    });
    stop.recv_timeout(PATIENCE)
        .expect("stop returns with the pass still held open");
    drop(meta);
}

/// A transcript truncated and regrown past its offset (#209) while a
/// discovery pass still reads (#227) is ingested again from 0 at once: its
/// session keeps its live tab, no record doubles, and the pass's edge lands
/// after.
#[cfg(unix)]
#[test]
fn a_transcript_regrown_while_a_discovery_pass_runs_is_read_again() {
    let temp = Temp::new("regrown-mid-discovery");
    let pipe = held_meta(&temp);
    let (_changes, on_change) = counter();
    let runs = Arc::new(AtomicUsize::new(0));
    let engine = Engine::start(temp.config(Some(registry(runs)), None), on_change).expect("start");
    let mut meta = pass_in(pipe);

    let reader = Store::open_reader(temp.db()).expect("reader");
    let tabs = || {
        let rows = views::tabs(&reader).expect("tabs");
        rows.into_iter().map(|w| (w.id, w.live)).collect::<Vec<_>>()
    };
    wait_for("the live tab", || matches!(tabs()[..], [(_, true)]));
    let before = tabs();

    // Over the old bytes in one write, so the file is never seen shorter:
    // only the check before the offset tells it from an append.
    let user = |uuid: &str| {
        line(serde_json::json!({"type": "user", "uuid": uuid,
            "timestamp": "2026-10-08T10:01:00.000Z", "cwd": "/work/alpha",
            "message": {"role": "user", "content": "Dolor sit amet."}}))
    };
    let regrown = [user("u3"), session_lines(), user("u4")].concat();
    OpenOptions::new()
        .write(true)
        .open(temp.root().join("projects/-work-alpha/s-alpha.jsonl"))
        .expect("open")
        .write_all(regrown.as_bytes())
        .expect("rewrite");

    let stored = || {
        let mut stmt = reader
            .prepare("SELECT ifnull(uuid, 'title') FROM events ORDER BY 1")
            .expect("prepare");
        let rows = stmt.query_map([], |r| r.get(0)).expect("query");
        rows.map(|u| u.expect("uuid")).collect::<Vec<String>>()
    };
    wait_for("the rewrite stored", || stored().contains(&"u4".into()));
    assert_eq!(stored(), ["title", "u1", "u2", "u3", "u4"], "each once");
    assert_eq!(tabs(), before, "the same live tab");

    let edges = || -> i64 {
        reader
            .query_row("SELECT count(*) FROM edges", [], |r| r.get(0))
            .expect("edges")
    };
    assert_eq!(edges(), 0, "the pass is still held open");
    meta.write_all(br#"{"agentType":"implementer","toolUseId":"toolu_1"}"#)
        .expect("meta");
    drop(meta);
    wait_for("the pass's edge", || edges() == 1);
    engine.stop();
}

#[test]
fn a_restart_reads_no_indexed_bytes() {
    let temp = Temp::new("restart");
    temp.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, None), on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    assert!(progress.bytes_read() > 0);
    engine.stop();

    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, None), on_change).expect("restart");
    let progress = engine.progress();
    wait_for("live again", || progress.status() == Status::Live);
    assert_eq!(progress.bytes_read(), 0);
    engine.stop();
}

/// Runs an engine to live over `s-alpha` and stops it, then applies `sql`
/// to its store: what an older build, or an exit mid catch-up, left behind.
fn left_behind(temp: &Temp, sql: &str) -> PathBuf {
    let session = temp.write("s-alpha.jsonl", &session_lines());
    let engine = Engine::start(temp.config(None, None), || {}).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    engine.stop();
    write_sql(temp, sql);
    session
}

fn write_sql(temp: &Temp, sql: &str) {
    rusqlite::Connection::open(temp.db())
        .expect("db")
        .execute_batch(sql)
        .expect(sql);
}

/// Starts an engine whose store owes work that a trigger, `fail`, makes
/// fail: `Engine::start` returns an engine only if it did not wait for that
/// work. Once healed, the next record has the engine finish it, which
/// `done` (SQL giving 1) sees.
fn starts_without_waiting(temp: &Temp, session: &PathBuf, done: &str) {
    let engine = Engine::start(temp.config(None, None), || {}).expect("start waited for the work");
    let progress = engine.progress();
    wait_for("live past the failure", || {
        progress.status() == Status::Live
    });
    let reader = Store::open_reader(temp.db()).expect("reader");
    let is_done = || {
        reader
            .query_row(done, [], |r| r.get::<_, i64>(0))
            .expect(done)
            == 1
    };
    assert!(!is_done(), "the work failed");

    write_sql(temp, "DROP TRIGGER fail");
    OpenOptions::new()
        .append(true)
        .open(session)
        .expect("append")
        .write_all(
            line(serde_json::json!({"type": "user", "uuid": "u3",
                "timestamp": "2026-10-08T10:01:00.000Z", "message": {"content": "Lorem."}}))
            .as_bytes(),
        )
        .expect("write");
    wait_for("the work done", is_done);
    engine.stop();
}

/// A store an older build accounted owes a re-read of every event. The
/// engine thread does it, not `Engine::start` (#228).
#[test]
fn start_does_not_wait_for_the_re_read_of_an_older_builds_store() {
    let temp = Temp::new("start-older");
    let session = left_behind(
        &temp,
        "UPDATE meta SET value = '0' WHERE key = 'rollup';
         UPDATE events SET cost_usd = NULL, request_key = NULL, usage = NULL;
         UPDATE sessions SET cost_usd = 99;
         CREATE TRIGGER fail BEFORE UPDATE OF request_key ON events
         BEGIN SELECT RAISE(ABORT, 'lorem'); END;",
    );
    // haiku: (1000 * 1 + 100 * 5) / 1e6 = $0.0015.
    starts_without_waiting(
        &temp,
        &session,
        "SELECT (SELECT abs(cost_usd - 0.0015) < 1e-9 FROM events WHERE uuid = 'u2') IS 1
             AND (SELECT abs(cost_usd - 0.0015) < 1e-9 FROM sessions) IS 1",
    );
}

/// The rollups an exit mid catch-up left stale are the engine thread's too
/// (#228, edge-deck#98).
#[test]
fn start_does_not_wait_for_rollups_an_exit_left_stale() {
    let temp = Temp::new("start-stale");
    let session = left_behind(
        &temp,
        "INSERT INTO meta (key, value) VALUES ('rollup_stale:s-alpha', '');
         UPDATE sessions SET cost_usd = 99;
         CREATE TRIGGER fail BEFORE UPDATE OF run_ms ON sessions
         BEGIN SELECT RAISE(ROLLBACK, 'lorem'); END;",
    );
    starts_without_waiting(
        &temp,
        &session,
        "SELECT abs(cost_usd - 0.0015) < 1e-9 FROM sessions",
    );
}

#[test]
fn a_burst_of_batches_notifies_at_most_once_per_debounce() {
    let temp = Temp::new("burst");
    let session = temp.write("s-alpha.jsonl", &session_lines());
    let (changes, on_change) = counter();
    let mut config = temp.config(None, None);
    config.debounce = Duration::from_millis(300);
    config.tail.batch_records = 1;
    let engine = Engine::start(config, on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    thread::sleep(Duration::from_millis(400));

    let before = changes.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut file = OpenOptions::new()
        .append(true)
        .open(&session)
        .expect("append");
    for n in 0..200 {
        let record = serde_json::json!({"type": "user", "uuid": format!("burst-{n}"),
            "timestamp": "2026-10-08T10:01:00.000Z", "message": {"content": "Lorem."}});
        file.write_all(line(record).as_bytes()).expect("write");
        file.flush().expect("flush");
        thread::sleep(Duration::from_millis(5));
    }
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("the burst stored", || {
        reader
            .query_row(
                "SELECT count(*) FROM events WHERE uuid LIKE 'burst-%'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .expect("count")
            == 200
    });
    // The trailing change lands one debounce later at most.
    thread::sleep(Duration::from_millis(400));
    let notified = changes.load(Ordering::SeqCst) - before;
    let windows = started.elapsed().as_millis() / 300 + 1;
    assert!(notified >= 1, "the burst was never notified");
    assert!(
        notified as u128 <= windows,
        "{notified} notifications in {windows} windows"
    );
    engine.stop();
}

fn post(addr: SocketAddr, body: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    write!(
        stream,
        "POST /hooks HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("send");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).expect("answer");
    answer
}

#[test]
fn hooks_are_off_unless_configured() {
    let temp = Temp::new("hooks-off");
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, None), on_change).expect("start");
    assert_eq!(engine.hook_addr(), None);
    engine.stop();
}

#[test]
fn an_opted_in_hook_receiver_feeds_the_store_and_stop_ends_everything() {
    let temp = Temp::new("hooks-on");
    let session = temp.write("s-alpha.jsonl", &session_lines());
    let (changes, on_change) = counter();
    let runs = Arc::new(AtomicUsize::new(0));
    let hooks = HookOptions::default();
    let engine = Engine::start(
        temp.config(Some(registry(runs.clone())), Some(hooks)),
        on_change,
    )
    .expect("start");
    let addr = engine.hook_addr().expect("receiver on");
    assert!(addr.ip().is_loopback());
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);

    let answer = post(
        addr,
        r#"{"hook_event_name":"PermissionRequest","session_id":"s-alpha","agent_id":"a9","tool_name":"Bash"}"#,
    );
    assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("needs-you", || {
        views::needs_you(&reader)
            .expect("needs_you")
            .iter()
            .any(|n| n.source == "hook")
    });
    wait_for("a change", || changes.load(Ordering::SeqCst) > 0);

    engine.stop();
    // The receiver's port is closed, the poller no longer runs and appends
    // are no longer ingested.
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err());
    let runs_at_stop = runs.load(Ordering::SeqCst);
    let events = |reader: &rusqlite::Connection| -> i64 {
        reader
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .expect("count")
    };
    let stored = events(&reader);
    fs::OpenOptions::new()
        .append(true)
        .open(&session)
        .expect("append")
        .write_all(
            line(serde_json::json!({"type": "user", "uuid": "after-stop",
                "message": {"content": "Lorem."}}))
            .as_bytes(),
        )
        .expect("write");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(runs.load(Ordering::SeqCst), runs_at_stop);
    assert_eq!(events(&reader), stored);
}

/// An older copy can still hold the port when a newer one starts: the newer
/// one runs without hooks, says so, and takes the port once it is free.
#[test]
fn a_taken_hook_port_is_retried_until_it_is_free() {
    let temp = Temp::new("hooks-busy");
    let holder = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = holder.local_addr().expect("addr");
    let (changes, on_change) = counter();
    let hooks = HookOptions {
        port: addr.port(),
        ..HookOptions::default()
    };
    let engine = Engine::start(temp.config(None, Some(hooks)), on_change).expect("start");
    assert_eq!(engine.hook_addr(), None);
    let progress = engine.progress();
    // Said from the start, not only once the thread has run.
    assert_eq!(
        progress.health().hooks_busy.map(|h| h.port),
        Some(addr.port())
    );
    wait_for("live", || progress.status() == Status::Live);

    let told = changes.load(Ordering::SeqCst);
    drop(holder);
    wait_for("the port taken", || engine.hook_addr() == Some(addr));
    wait_for("no notice", || progress.health().hooks_busy.is_none());
    wait_for("a change", || changes.load(Ordering::SeqCst) > told);
    let answer = post(
        addr,
        r#"{"hook_event_name":"PermissionRequest","session_id":"s-alpha","tool_name":"Bash"}"#,
    );
    assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("needs-you", || {
        !views::needs_you(&reader).expect("needs_you").is_empty()
    });
    engine.stop();
    assert!(TcpListener::bind(addr).is_ok());
}

#[test]
fn stopping_while_the_port_is_still_taken_is_prompt() {
    let temp = Temp::new("hooks-busy-stop");
    let holder = TcpListener::bind("127.0.0.1:0").expect("bind");
    let hooks = HookOptions {
        port: holder.local_addr().expect("addr").port(),
        ..HookOptions::default()
    };
    let (_changes, on_change) = counter();
    let engine = Engine::start(temp.config(None, Some(hooks)), on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    let stopping = Instant::now();
    engine.stop();
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "waits for no retry"
    );
}

/// The port goes to the newer copy: a receiver that kept it would answer
/// `204` and drop every event.
#[test]
fn a_taken_over_engine_gives_its_hook_port_up_for_good() {
    let temp = Temp::new("hooks-taken-over");
    let (_changes, on_change) = counter();
    let config = temp.config(None, Some(HookOptions::default()));
    let engine = Engine::start(config, on_change).expect("start");
    let addr = engine.hook_addr().expect("receiver on");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    rusqlite::Connection::open(temp.db())
        .and_then(|db| {
            db.execute(
                "UPDATE meta SET value = '99' WHERE key = 'pricing_logic'",
                [],
            )
        })
        .expect("taken over");

    // The write it refuses is how the engine finds out.
    post(
        addr,
        r#"{"hook_event_name":"PermissionRequest","session_id":"s-alpha","tool_name":"Bash"}"#,
    );
    wait_for("the port freed", || TcpListener::bind(addr).is_ok());
    assert_eq!(engine.hook_addr(), None);
    // Longer than a busy port's retry: it does not take the port back.
    thread::sleep(Duration::from_secs(4));
    assert!(TcpListener::bind(addr).is_ok());
    engine.stop();
}

fn gh_fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/github")
        .join(name);
    fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

/// A `gh` answering `api user` and the issue query from recorded JSON,
/// counting the issue queries and holding each on `gate` first.
fn recorded_gh(
    queries: Arc<AtomicUsize>,
    gate: Option<std::sync::mpsc::Receiver<()>>,
) -> github::Runner {
    Box::new(move |args| {
        if args.get(1).is_some_and(|a| a == "user") {
            return Ok(gh_fixture("user.json"));
        }
        queries.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &gate {
            let _ = gate.recv();
        }
        Ok(gh_fixture("audit-home.json"))
    })
}

/// Waits until the alpha-1 tab is stored, so a refresh has a repo.
fn wait_for_window(temp: &Temp) {
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("the window stored", || {
        views::tabs(&reader)
            .expect("tabs")
            .iter()
            .any(|w| w.name == "issue_alpha-1")
    });
}

fn cached_repos(temp: &Temp) -> Vec<strate_core::store::GhRepo> {
    gh_repos(&Store::open_reader(temp.db()).expect("reader")).expect("repos")
}

#[test]
fn a_refresh_request_caches_the_windows_repos_and_notifies() {
    let temp = Temp::new("gh-refresh");
    temp.write("s-alpha.jsonl", &session_lines());
    let (changes, on_change) = counter();
    let queries = Arc::new(AtomicUsize::new(0));
    let config = temp.config_with(None, Some(recorded_gh(queries.clone(), None)), None);
    let engine = Engine::start(config, on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    wait_for_window(&temp);
    assert!(cached_repos(&temp).is_empty(), "nothing is fetched unasked");

    let before = changes.load(Ordering::SeqCst);
    engine.refresher().request();
    wait_for("alpha cached", || {
        cached_repos(&temp)
            .first()
            .is_some_and(|r| r.fetched_at.is_some())
    });
    let repos = cached_repos(&temp);
    assert_eq!(
        (
            repos[0].slug.as_str(),
            repos[0].owner.as_deref(),
            repos[0].error.as_deref()
        ),
        ("alpha", Some("acme"), None)
    );
    let reader = Store::open_reader(temp.db()).expect("reader");
    let numbers: Vec<_> = gh_issues(&reader, "alpha")
        .expect("issues")
        .iter()
        .map(|i| i.number)
        .collect();
    assert_eq!(numbers, [8, 9, 10, 11]);
    wait_for("a change", || changes.load(Ordering::SeqCst) > before);
    engine.stop();
}

#[test]
fn requests_during_a_refresh_coalesce_and_never_block_the_other_sources() {
    let temp = Temp::new("gh-coalesce");
    temp.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    let queries = Arc::new(AtomicUsize::new(0));
    let (release, gate) = std::sync::mpsc::channel();
    let config = temp.config_with(None, Some(recorded_gh(queries.clone(), Some(gate))), None);
    let engine = Engine::start(config, on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    wait_for_window(&temp);

    let refresher = engine.refresher();
    let first = refresher.request();
    wait_for("the fetch to start", || queries.load(Ordering::SeqCst) == 1);
    let during: Vec<_> = (0..5).map(|_| refresher.request()).collect();
    // The held fetch blocks neither ingest nor discovery.
    temp.write(
        "s-beta.jsonl",
        &session_lines().replace("alpha-1", "alpha-2"),
    );
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("the second window", || {
        views::tabs(&reader).expect("tabs").len() == 2
    });
    assert!(cached_repos(&temp).is_empty(), "still fetching");
    assert!(first.try_recv().is_err(), "not done while its fetch runs");

    release.send(()).expect("release");
    wait_for("alpha cached", || {
        cached_repos(&temp)
            .first()
            .is_some_and(|r| r.fetched_at.is_some())
    });
    // The five requests made during the fetch run once more, after it.
    wait_for("the trailing fetch", || queries.load(Ordering::SeqCst) == 2);
    assert!(
        during.iter().all(|d| d.try_recv().is_err()),
        "a request made during a fetch waits for the one after it"
    );
    release.send(()).expect("release the trailing fetch");
    let done = Duration::from_secs(10);
    assert_eq!(first.recv_timeout(done), Ok(()));
    assert!(during.iter().all(|d| d.recv_timeout(done) == Ok(())));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        queries.load(Ordering::SeqCst),
        2,
        "six requests, two fetches"
    );

    release.send(()).expect("release the next");
    refresher.request();
    wait_for("a later request fetches again", || {
        queries.load(Ordering::SeqCst) == 3
    });
    engine.stop();
}

#[test]
fn a_request_during_a_fetch_runs_exactly_one_more_after_it() {
    let temp = Temp::new("gh-trailing");
    temp.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    let queries = Arc::new(AtomicUsize::new(0));
    let (release, gate) = std::sync::mpsc::channel();
    let config = temp.config_with(None, Some(recorded_gh(queries.clone(), Some(gate))), None);
    let engine = Engine::start(config, on_change).expect("start");
    wait_for_window(&temp);

    let refresher = engine.refresher();
    refresher.request();
    wait_for("the fetch to start", || queries.load(Ordering::SeqCst) == 1);
    // A window named while the fetch runs is not missed: one more fetch
    // follows.
    refresher.request();
    release.send(()).expect("release");
    wait_for("the trailing fetch", || queries.load(Ordering::SeqCst) == 2);
    release.send(()).expect("release the trailing fetch");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(queries.load(Ordering::SeqCst), 2, "no third fetch");
    engine.stop();
}

#[test]
fn a_failing_or_missing_gh_is_recorded_per_repo_and_the_engine_carries_on() {
    let temp = Temp::new("gh-failing");
    temp.write("s-alpha.jsonl", &session_lines());
    let (changes, on_change) = counter();
    let failing: github::Runner = Box::new(|_| Err(io::Error::other("gh: not logged in")));
    let engine =
        Engine::start(temp.config_with(None, Some(failing), None), on_change).expect("start");
    let progress = engine.progress();
    wait_for("live", || progress.status() == Status::Live);
    wait_for_window(&temp);

    engine.refresher().request();
    wait_for("the error recorded", || {
        cached_repos(&temp)
            .first()
            .is_some_and(|r| r.error.is_some())
    });
    let repos = cached_repos(&temp);
    assert_eq!(
        (repos[0].fetched_at, repos[0].owner.as_deref()),
        (None, None)
    );
    assert!(
        repos[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("not logged in"))
    );
    wait_for("a change", || changes.load(Ordering::SeqCst) > 0);

    temp.write(
        "s-beta.jsonl",
        &session_lines().replace("alpha-1", "alpha-2"),
    );
    let reader = Store::open_reader(temp.db()).expect("reader");
    wait_for("ingest still runs", || {
        views::tabs(&reader).expect("tabs").len() == 2
    });
    engine.stop();

    // No gh configured: a request is done at once, and one after the engine
    // stopped never blocks.
    let off = Temp::new("gh-off");
    off.write("s-alpha.jsonl", &session_lines());
    let (_changes, on_change) = counter();
    let engine = Engine::start(off.config(None, None), on_change).expect("start");
    let refresher = engine.refresher();
    refresher.refresh();
    engine.stop();
    assert!(refresher.request().recv().is_err());
    refresher.refresh();
}
