//! `Config::history_since` over synthetic transcripts written to temp dirs
//! at test time: which sessions a bounded engine reads, and that its live
//! views and today's spend are an unbounded engine's. Every date is fixed;
//! `spend_today` is asked for [`NOON`]'s day.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use jiff::civil::date;
use jiff::tz::TimeZone;
use rusqlite::Connection;
use serde_json::json;
use strate_core::engine::{Config, Engine, Status};
use strate_core::registry::{PollOptions, Runner};
use strate_core::store::Store;
use strate_core::store::views::{self, AgentState};
use strate_core::tail::TailOptions;

const PATIENCE: Duration = Duration::from_secs(10);
const RESCAN: Duration = Duration::from_millis(100);
/// How long a slow registry takes: past the first scan of a small home.
const SLOW: Duration = Duration::from_millis(400);
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Ms from local midnight.
const NOON: i64 = 12 * HOUR;
/// One request's price: 1000 input and 100 output tokens of Haiku 4.5.
const REQUEST_USD: f64 = 0.0015;

/// `offset` ms from "today"'s local midnight, in the zone the store counts
/// days in: epoch ms.
fn at(offset: i64) -> i64 {
    let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
    let midnight = date(2026, 10, 15)
        .to_zoned_datetime(zone)
        .expect("midnight");
    midnight.timestamp().as_millisecond() + offset
}

fn stamp(offset: i64) -> String {
    jiff::Timestamp::from_millisecond(at(offset))
        .expect("timestamp")
        .to_string()
}

fn time(offset: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(at(offset).unsigned_abs())
}

fn user(session: &str, offset: i64) -> String {
    let record = json!({"type": "user", "uuid": format!("{session}-u{offset}"),
        "timestamp": stamp(offset), "cwd": "/work/alpha",
        "message": {"role": "user", "content": "Lorem ipsum."}});
    format!("{record}\n")
}

/// A request priced [`REQUEST_USD`].
fn request(session: &str, offset: i64) -> String {
    let id = format!("{session}-{offset}");
    let record = json!({"type": "assistant", "uuid": id, "timestamp": stamp(offset),
        "requestId": format!("req-{id}"),
        "message": {"id": format!("m-{id}"), "model": "claude-haiku-4-5",
            "content": [{"type": "tool_use", "id": format!("toolu-{session}"),
                "name": "Agent", "input": {}}],
            "usage": {"input_tokens": 1000, "output_tokens": 100}}});
    format!("{record}\n")
}

/// The record naming the process a session runs in by its first session.
fn process(root: &str, offset: i64) -> String {
    let record = json!({"type": "system", "subtype": "hook", "uuid": format!("p{offset}"),
        "timestamp": stamp(offset), "session_id": root});
    format!("{record}\n")
}

fn listed(pid: u32, session: &str, state: &str) -> String {
    json!({"pid": pid, "cwd": "/work/alpha", "kind": "interactive", "startedAt": at(-DAY),
        "sessionId": session, "name": session, "status": state})
    .to_string()
}

/// A config dir and the state dirs of the engines run over it.
struct Home {
    dir: PathBuf,
    /// The entries the fake registry lists.
    registry: Arc<Mutex<Vec<String>>>,
}

impl Home {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("strate-history-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("claude/projects")).expect("root");
        Self {
            dir,
            registry: Arc::default(),
        }
    }

    fn list(&self, entry: String) {
        self.registry.lock().expect("registry").push(entry);
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join("claude/projects/-work-alpha").join(rel)
    }

    /// Writes `rel`, last modified `modified` ms from local midnight.
    fn write(&self, rel: &str, text: &str, modified: i64) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(&path, text).expect("write");
        let file = File::options().write(true).open(&path).expect("open");
        file.set_modified(time(modified)).expect("mtime");
    }

    fn append(&self, rel: &str, text: &str) {
        let mut file = OpenOptions::new()
            .append(true)
            .open(self.path(rel))
            .expect("open");
        file.write_all(text.as_bytes()).expect("append");
    }

    fn subagent(&self, session: &str, agent: &str, offset: i64) {
        let dir = format!("{session}/subagents/agent-{agent}");
        let meta = json!({"agentType": "implementer", "description": "Lorem ipsum",
            "toolUseId": format!("toolu-{session}")});
        self.write(&format!("{dir}.meta.json"), &meta.to_string(), offset);
        self.write(&format!("{dir}.jsonl"), &request(agent, offset), offset);
    }

    /// Starts an engine with its own store, and waits until it is live.
    fn run(&self, history_since: Option<SystemTime>) -> Run {
        self.run_with(&self.state(), history_since, self.runner(Duration::ZERO))
    }

    /// A new store's path.
    fn state(&self) -> PathBuf {
        static STATES: AtomicUsize = AtomicUsize::new(0);
        let state = STATES.fetch_add(1, Ordering::Relaxed);
        let db = self.dir.join(format!("state-{state}/strate.db"));
        fs::create_dir_all(db.parent().expect("parent")).expect("state");
        db
    }

    /// The fake registry, taking `delay` to answer.
    fn runner(&self, delay: Duration) -> Runner {
        let registry = self.registry.clone();
        Box::new(move || {
            thread::sleep(delay);
            let entries = registry.lock().expect("registry").join(",");
            Ok(format!("[{entries}]").into_bytes())
        })
    }

    fn run_with(
        &self,
        db: &Path,
        history_since: Option<SystemTime>,
        registry: impl Into<Option<Runner>>,
    ) -> Run {
        let config = Config {
            registry: registry.into(),
            hooks: None,
            history_since,
            poll: PollOptions {
                every: Duration::from_millis(50),
                ..PollOptions::default()
            },
            tail: TailOptions {
                rescan_every: RESCAN,
                ..TailOptions::default()
            },
            debounce: Duration::from_millis(50),
            rediscover_after: Duration::from_millis(100),
            ..Config::new(self.dir.join("claude"), db.to_path_buf())
        };
        let engine = Engine::start(config, || {}).expect("start");
        let progress = engine.progress();
        wait_for("live", || progress.status() == Status::Live);
        Run {
            _engine: engine,
            reader: Store::open_reader(db).expect("reader"),
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Run {
    _engine: Engine,
    reader: Connection,
}

/// What a host draws of one live tab. Row ids are left out: they differ
/// between stores by what else each holds.
#[derive(Debug, PartialEq)]
struct Tab {
    session: Option<String>,
    name: String,
    state: AgentState,
    cost_usd: Option<f64>,
    needs_you: i64,
    /// The drawn agents: session, agent id, state, $, and whether nested.
    agents: BTreeSet<String>,
}

impl Run {
    /// The sessions with a transcript read, by the store's tail offsets.
    fn read(&self) -> BTreeSet<String> {
        let mut stmt = self
            .reader
            .prepare("SELECT path FROM offsets")
            .expect("offsets");
        let paths = stmt.query_map([], |r| r.get::<_, String>(0)).expect("rows");
        paths
            .map(|p| {
                let path = PathBuf::from(p.expect("path"));
                path.file_stem()
                    .expect("stem")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn live(&self) -> Vec<Tab> {
        let tabs = views::tabs(&self.reader).expect("tabs");
        let mut live: Vec<Tab> = tabs
            .into_iter()
            .filter(|w| w.live)
            .map(|w| {
                let graph = views::live_graph(&self.reader, w.id).expect("graph");
                let agents = graph.map(|g| g.agents).unwrap_or_default();
                Tab {
                    session: w.session_id,
                    name: w.name,
                    state: w.state,
                    cost_usd: w.cost_usd,
                    needs_you: w.needs_you,
                    agents: agents
                        .into_iter()
                        .map(|a| {
                            format!(
                                "{} {:?} {:?} {:?} {}",
                                a.session_id,
                                a.agent_id,
                                a.state,
                                a.cost_usd,
                                a.parent.is_some()
                            )
                        })
                        .collect(),
                }
            })
            .collect();
        live.sort_by(|a, b| a.session.cmp(&b.session));
        live
    }

    /// Who waits on the user: session and what for.
    fn needs_you(&self) -> Vec<(Option<String>, Option<String>)> {
        let rows = views::needs_you(&self.reader).expect("needs you");
        rows.into_iter()
            .map(|n| (n.session_id, n.waiting_for))
            .collect()
    }

    /// Today's requests, by their one price.
    fn requests_today(&self) -> i64 {
        let spend = views::spend_today(&self.reader, at(NOON)).expect("spend");
        assert_eq!((spend.day.as_str(), spend.unpriced), ("2026-10-15", 0));
        #[allow(clippy::cast_possible_truncation, reason = "a handful of requests")]
        let requests = (spend.cost_usd.unwrap_or(0.0) / REQUEST_USD).round() as i64;
        requests
    }

    /// Each live tab's cost in requests, by session.
    fn live_requests(&self) -> Vec<(Option<String>, i64)> {
        #[allow(clippy::cast_possible_truncation, reason = "a handful of requests")]
        let requests = |usd: Option<f64>| (usd.unwrap_or(0.0) / REQUEST_USD).round() as i64;
        let live = self.live().into_iter();
        live.map(|t| (t.session, requests(t.cost_usd))).collect()
    }

    fn wait_read(&self, sessions: &[&str]) {
        let want = set(sessions);
        wait_for(&format!("{want:?} read"), || self.read() == want);
    }

    /// [`Self::wait_read`], and nothing else after a few more rescans.
    fn reads_only(&self, sessions: &[&str]) {
        self.wait_read(sessions);
        thread::sleep(RESCAN * 4);
        assert_eq!(self.read(), set(sessions));
    }
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(ToString::to_string).collect()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn without_a_bound_every_transcript_is_read() {
    let home = Home::new("unbounded");
    home.write("s-old.jsonl", &request("s-old", -30 * DAY), -30 * DAY);
    home.write("s-new.jsonl", &request("s-new", HOUR), HOUR);
    home.run(None).reads_only(&["s-old", "s-new"]);
}

#[test]
fn a_session_last_modified_before_the_bound_is_not_read() {
    let home = Home::new("bounded");
    home.write("s-old.jsonl", &request("s-old", -30 * DAY), -30 * DAY);
    home.write("s-new.jsonl", &request("s-new", HOUR), HOUR);
    let run = home.run(Some(time(0)));
    run.reads_only(&["s-new"]);
    let sessions: i64 = run
        .reader
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .expect("sessions");
    assert_eq!(sessions, 1, "discovery leaves it out too");
}

/// The bound's own instant is inside it. Both files hold a request a
/// millisecond either side of midnight, so an mtime edge that was off would
/// show in what is read and one in the day's cells in the spend.
#[test]
fn at_local_midnight_the_bound_and_the_day_start_together() {
    let home = Home::new("midnight");
    home.write("s-before.jsonl", &request("s-before", -1), -1);
    home.write("s-at.jsonl", &request("s-at", 0), 0);
    let across = [request("s-across", -1), request("s-across", 0)].concat();
    home.write("s-across.jsonl", &across, 0);

    let all = home.run(None);
    all.wait_read(&["s-before", "s-at", "s-across"]);
    let bounded = home.run(Some(time(0)));
    bounded.reads_only(&["s-at", "s-across"]);
    wait_for("today's two requests, unbounded", || {
        all.requests_today() == 2
    });
    wait_for("today's two requests, bounded", || {
        bounded.requests_today() == 2
    });
}

#[test]
fn a_session_started_before_the_bound_and_written_since_is_read_whole() {
    let home = Home::new("straddles");
    let text = [
        user("s-long", -3 * DAY),
        request("s-long", -3 * DAY),
        request("s-long", -DAY),
        request("s-long", 9 * HOUR),
    ];
    home.write("s-long.jsonl", &text.concat(), 9 * HOUR);
    home.list(listed(4101, "s-long", "busy"));
    let bounded = home.run(Some(time(0)));
    wait_for("the whole session's cost on its tab", || {
        let cost = bounded.live().first().and_then(|t| t.cost_usd);
        cost.is_some_and(|c| (c - 3.0 * REQUEST_USD).abs() < 1e-9)
    });
    assert_eq!(bounded.requests_today(), 1);
}

/// A session waits on a background worker, so only the worker's transcript
/// has been written to since.
#[test]
fn a_session_with_one_transcript_since_the_bound_is_read_with_all_of_them() {
    let home = Home::new("subagents");
    home.write("s-waits.jsonl", &request("s-waits", -DAY), -DAY);
    home.subagent("s-waits", "a-fresh", HOUR);
    home.subagent("s-waits", "a-stale", -DAY);
    home.write("s-old.jsonl", &request("s-old", -DAY), -DAY);
    home.subagent("s-old", "a-old", -DAY);
    let run = home.run(Some(time(0)));
    run.reads_only(&["s-waits", "agent-a-fresh", "agent-a-stale"]);
}

#[test]
fn the_earlier_clear_links_of_a_session_are_read_with_it() {
    let home = Home::new("chain");
    // The first link never names its process: it is the root.
    home.write("s-first.jsonl", &request("s-first", -2 * DAY), -2 * DAY);
    let second = [process("s-first", -DAY), request("s-second", -DAY)].concat();
    home.write("s-second.jsonl", &second, -DAY);
    let third = [process("s-first", HOUR), request("s-third", HOUR)].concat();
    home.write("s-third.jsonl", &third, HOUR);
    let other = [process("s-gone", -DAY), request("s-other", -DAY)].concat();
    home.write("s-other.jsonl", &other, -DAY);
    let run = home.run(Some(time(0)));
    run.reads_only(&["s-first", "s-second", "s-third"]);
    let tabs = views::tabs(&run.reader).expect("tabs");
    assert_eq!(tabs.len(), 1, "{tabs:?}");
}

#[test]
fn a_session_the_registry_lists_is_read_however_long_idle_unless_finished() {
    let home = Home::new("listed");
    home.write("s-idle.jsonl", &request("s-idle", -9 * DAY), -9 * DAY);
    home.write("s-done.jsonl", &request("s-done", -9 * DAY), -9 * DAY);
    home.list(listed(4101, "s-idle", "idle"));
    home.list(
        json!({"id": "bg1", "cwd": "/work/alpha", "kind": "background",
            "startedAt": at(-9 * DAY), "sessionId": "s-done", "state": "done"})
        .to_string(),
    );
    home.run(Some(time(0))).reads_only(&["s-idle"]);
}

#[test]
fn a_session_resumed_or_listed_after_the_start_is_read_from_then_on() {
    let home = Home::new("later");
    home.write("s-resumed.jsonl", &request("s-resumed", -DAY), -DAY);
    home.write("s-listed.jsonl", &request("s-listed", -DAY), -DAY);
    home.subagent("s-listed", "a-listed", -DAY);
    let run = home.run(Some(time(0)));
    run.reads_only(&[]);

    home.append("s-resumed.jsonl", &request("s-resumed", 10 * HOUR));
    run.wait_read(&["s-resumed"]);
    wait_for("the resumed session's request", || {
        run.requests_today() == 1
    });

    home.list(listed(4102, "s-listed", "busy"));
    run.wait_read(&["s-resumed", "s-listed", "agent-a-listed"]);
    wait_for("the listed session's worker under it", || {
        run.live().iter().any(|t| {
            t.agents
                .iter()
                .any(|a| a.contains("a-listed") && a.ends_with("true"))
        })
    });
}

/// The watcher names a file the moment it lands, before any listing: a
/// transcript copied in with its old date is asked about like any other.
#[test]
fn an_old_transcript_moved_in_after_the_start_is_not_read() {
    let home = Home::new("moved");
    home.write("s-old.jsonl", &request("s-old", -DAY), -DAY);
    let aside = home.dir.join("aside.jsonl");
    fs::rename(home.path("s-old.jsonl"), &aside).expect("aside");
    let run = home.run(Some(time(0)));
    fs::rename(&aside, home.path("s-old.jsonl")).expect("in");
    run.reads_only(&[]);
}

/// The live views and today's spend of a home with every kind of session,
/// with no bound and with one that covers today.
#[test]
fn the_live_views_and_todays_spend_are_those_of_an_unbounded_engine() {
    let home = Home::new("same");
    for n in 0..5 {
        let session = format!("s-past{n}");
        let day = -(n + 2) * DAY;
        home.write(&format!("{session}.jsonl"), &request(&session, day), day);
    }
    let long = [
        user("s-long", -3 * DAY),
        request("s-long", -3 * DAY),
        request("s-long", HOUR),
    ];
    home.write("s-long.jsonl", &long.concat(), HOUR);
    home.subagent("s-long", "a-one", HOUR + 1);
    home.write("s-root.jsonl", &request("s-root", -DAY), -DAY);
    let cleared = [process("s-root", HOUR), request("s-cleared", 2 * HOUR)].concat();
    home.write("s-cleared.jsonl", &cleared, 2 * HOUR);
    home.write("s-asks.jsonl", &request("s-asks", -DAY), -DAY);
    home.write("s-ended.jsonl", &request("s-ended", 3 * HOUR), 3 * HOUR);
    home.list(listed(4101, "s-long", "busy"));
    home.list(listed(4102, "s-cleared", "idle"));
    home.list(
        json!({"pid": 4103, "cwd": "/work/alpha", "kind": "interactive",
            "startedAt": at(-DAY), "sessionId": "s-asks", "name": "s-asks",
            "status": "waiting", "waitingFor": "permission prompt"})
        .to_string(),
    );

    let all = home.run(None);
    let bounded = home.run(Some(time(0)));
    all.wait_read(&[
        "s-past0",
        "s-past1",
        "s-past2",
        "s-past3",
        "s-past4",
        "s-long",
        "agent-a-one",
        "s-root",
        "s-cleared",
        "s-asks",
        "s-ended",
    ]);
    bounded.wait_read(&[
        "s-long",
        "agent-a-one",
        "s-root",
        "s-cleared",
        "s-asks",
        "s-ended",
    ]);
    for run in [&all, &bounded] {
        wait_for("four requests today", || run.requests_today() == 4);
        wait_for("three live tabs and the worker's edge", || {
            let live = run.live();
            live.len() == 3
                && live.iter().any(|t| {
                    t.agents
                        .iter()
                        .any(|a| a.contains("a-one") && a.ends_with("true"))
                })
        });
    }
    wait_for("the same live tabs", || all.live() == bounded.live());
    assert_eq!(
        bounded.needs_you(),
        [(
            Some("s-asks".to_string()),
            Some("permission prompt".to_string())
        )]
    );
    assert_eq!(all.needs_you(), bounded.needs_you());
}

/// A session idle since yesterday and one resumed from it, which replays its
/// two requests and sorts before it. The store charges a replayed request to
/// the first copy read.
fn resumed(home: &Home, modified: i64) {
    let original = [request("s-orig", -DAY), request("s-orig", -DAY + HOUR)].concat();
    home.write("s-orig.jsonl", &original, -DAY + HOUR);
    let resume = [original, request("s-fork", modified)].concat();
    home.write("s-fork.jsonl", &resume, modified);
}

/// What [`resumed`]'s tabs cost with every transcript read.
fn resumed_costs() -> Vec<(Option<String>, i64)> {
    vec![(Some("s-fork".into()), 1), (Some("s-orig".into()), 2)]
}

/// The first scan waits for the registry, so an idle session it lists is
/// read before a resume of it, and both are there when the engine is live.
#[test]
fn a_listed_session_keeps_its_cost_from_its_resume_however_slow_the_registry() {
    let home = Home::new("slow");
    resumed(&home, HOUR);
    home.list(listed(4101, "s-orig", "idle"));
    home.list(listed(4102, "s-fork", "busy"));
    let run = home.run_with(&home.state(), Some(time(0)), home.runner(SLOW));
    assert_eq!(run.read(), set(&["s-orig", "s-fork"]), "read by live");
    wait_for("each tab's own cost", || {
        run.live_requests() == resumed_costs()
    });
}

#[test]
fn sessions_listed_together_after_the_start_are_read_oldest_first() {
    let home = Home::new("together");
    resumed(&home, -DAY + 2 * HOUR);
    let run = home.run(Some(time(0)));
    run.reads_only(&[]);
    {
        let mut registry = home.registry.lock().expect("registry");
        registry.push(listed(4101, "s-orig", "idle"));
        registry.push(listed(4102, "s-fork", "idle"));
    }
    run.wait_read(&["s-orig", "s-fork"]);
    wait_for("each tab's own cost", || {
        run.live_requests() == resumed_costs()
    });
}

/// A slow CLI at login: the first poll times out, the next one answers.
#[test]
fn a_failed_first_poll_does_not_end_the_wait_for_the_registry() {
    let home = Home::new("fails-once");
    resumed(&home, HOUR);
    home.list(listed(4101, "s-orig", "idle"));
    home.list(listed(4102, "s-fork", "busy"));
    let mut answers = home.runner(Duration::ZERO);
    let mut failed = false;
    let fails_once: Runner = Box::new(move || {
        if std::mem::replace(&mut failed, true) {
            return answers();
        }
        Err(std::io::ErrorKind::TimedOut.into())
    });
    let run = home.run_with(&home.state(), Some(time(0)), fails_once);
    wait_for("each tab's own cost", || {
        run.live_requests() == resumed_costs()
    });
}

/// The first good poll is the registry's answer: the start does not wait
/// for the second.
#[test]
fn one_good_poll_ends_the_wait_for_the_registry() {
    let home = Home::new("once");
    home.write("s-idle.jsonl", &request("s-idle", -DAY), -DAY);
    home.list(listed(4101, "s-idle", "idle"));
    let mut answers = home.runner(Duration::ZERO);
    let mut answered = false;
    let once: Runner = Box::new(move || {
        if std::mem::replace(&mut answered, true) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        answers()
    });
    let run = home.run_with(&home.state(), Some(time(0)), once);
    assert_eq!(run.read(), set(&["s-idle"]), "read by live");
}

#[test]
fn a_registry_that_is_off_or_gone_does_not_hold_the_start() {
    let home = Home::new("gone");
    home.write("s-new.jsonl", &request("s-new", HOUR), HOUR);
    let dies: Runner = Box::new(|| panic!("a host's runner that panics"));
    for registry in [None, Some(dies)] {
        let run = home.run_with(&home.state(), Some(time(0)), registry);
        run.wait_read(&["s-new"]);
    }
}

/// The resume replays its original's process record before its own, so only
/// its file name says it is the session the clear's process started with.
#[test]
fn an_earlier_clear_link_that_was_itself_resumed_is_read() {
    let home = Home::new("resumed-link");
    let original = [process("s-orig", -2 * DAY), request("s-orig", -2 * DAY)].concat();
    home.write("s-orig.jsonl", &original, -2 * DAY);
    let resume = [original, process("s-fork", -DAY), request("s-fork", -DAY)].concat();
    home.write("s-fork.jsonl", &resume, -DAY);
    let cleared = [process("s-fork", HOUR), request("s-clear", HOUR)].concat();
    home.write("s-clear.jsonl", &cleared, HOUR);
    home.run(Some(time(0)))
        .reads_only(&["s-orig", "s-fork", "s-clear"]);
}

/// An earlier run without a bound stored a worker as running; its meta said
/// finished only after that. No record follows, so only discovery can tell.
#[test]
fn a_worker_finished_between_runs_is_drawn_finished_once_its_session_is_listed() {
    let home = Home::new("finished");
    home.write("s-idle.jsonl", &request("s-idle", -DAY), -DAY);
    home.subagent("s-idle", "a-worker", -DAY);
    home.list(listed(4101, "s-idle", "idle"));
    let state = |run: &Run, state: &str| {
        run.live().iter().any(|t| {
            t.agents
                .iter()
                .any(|a| a.contains("a-worker") && a.contains(state))
        })
    };
    let db = home.state();
    let all = home.run_with(&db, None, home.runner(Duration::ZERO));
    wait_for("the worker drawn running", || state(&all, "Working"));
    drop(all);
    home.registry.lock().expect("registry").clear();
    let meta = json!({"agentType": "implementer", "toolUseId": "toolu-s-idle", "finished": true});
    let meta_path = "s-idle/subagents/agent-a-worker.meta.json";
    home.write(meta_path, &meta.to_string(), -DAY + 5);

    let run = home.run_with(&db, Some(time(0)), home.runner(Duration::ZERO));
    thread::sleep(RESCAN * 4);
    home.list(listed(4101, "s-idle", "idle"));
    wait_for("the worker drawn finished", || {
        run.live().len() == 1 && !state(&run, "Working")
    });
}

/// A session whose clock was far off, and one resumed from it, which replays
/// its request, reads the same whether both are there at the first scan or
/// the resume comes later: the original keeps its own.
#[test]
fn a_far_stamped_original_keeps_its_requests_from_its_resume() {
    let far = |record: String, day: &str| {
        let mut v: serde_json::Value = serde_json::from_str(&record).expect("record");
        v["timestamp"] = json!(day);
        format!("{v}\n")
    };
    for (i, (first, later)) in [
        ("1970-01-01T00:00:00.000Z", None),
        ("9999-12-30T00:00:00.000Z", Some("9999-12-31T00:00:00.000Z")),
    ]
    .into_iter()
    .enumerate()
    {
        let original = far(request("s-orig", 0), first);
        let own = request("s-fork", HOUR);
        let own = later.map_or(own.clone(), |day| far(own, day));
        let resume = [original.clone(), own].concat();
        let costs = |fresh: bool| {
            let home = Home::new(&format!("far-{i}-{fresh}"));
            home.write("s-orig.jsonl", &original, 0);
            if fresh {
                home.write("s-fork.jsonl", &resume, HOUR);
            }
            home.list(listed(4101, "s-orig", "idle"));
            home.list(listed(4102, "s-fork", "idle"));
            let run = home.run(None);
            if !fresh {
                run.wait_read(&["s-orig"]);
                home.write("s-fork.jsonl", &resume, HOUR);
            }
            run.wait_read(&["s-orig", "s-fork"]);
            run.reader
                .prepare("SELECT session_id, count(*) FROM requests GROUP BY 1 ORDER BY 1")
                .expect("query")
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .expect("rows")
                .collect::<rusqlite::Result<Vec<(String, i64)>>>()
                .expect("rows")
        };
        let want = [("s-fork".to_string(), 1), ("s-orig".to_string(), 1)];
        assert_eq!(costs(true), want, "{first}, first scan");
        assert_eq!(costs(false), want, "{first}, resumed later");
    }
}
