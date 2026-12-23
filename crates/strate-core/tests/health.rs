//! What the engine says of its own trouble (#273), driven through the real
//! engine: the registry it can't read and the store it can't write.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use strate_core::engine::{Config, Engine, Progress};
use strate_core::health::{Cause, Listing};
use strate_core::registry::{Runner, cli_runner};
use strate_core::store::Store;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("strate-health-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("strate.db")
    }

    fn start(&self, runner: Runner, on_change: impl FnMut() + Send + 'static) -> Engine {
        let mut config = Config::new(self.0.join("home"), self.db());
        config.poll.every = Duration::from_millis(20);
        config.debounce = Duration::from_millis(20);
        config.registry = Some(runner);
        Engine::start(config, on_change).expect("start")
    }

    fn live_names(&self) -> Vec<String> {
        let conn = Store::open_reader(self.db()).expect("reader");
        conn.prepare("SELECT name FROM registry WHERE gone = 0 ORDER BY name")
            .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
            .expect("names")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(40), "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn listed(pid: u32, name: &str) -> String {
    format!(
        r#"{{"pid":{pid},"cwd":"/w","kind":"interactive","startedAt":{pid},"name":"{name}","status":"busy"}}"#
    )
}

type Answer = Arc<Mutex<Result<String, String>>>;

/// A runner that gives what `answer` holds when polled.
fn answering(answer: &Answer) -> Runner {
    let answer = answer.clone();
    Box::new(move || match &*answer.lock().expect("answer") {
        Ok(out) => Ok(out.clone().into_bytes()),
        Err(e) => Err(io::Error::other(e.clone())),
    })
}

fn say(answer: &Answer, next: Result<String, String>) {
    *answer.lock().expect("answer") = next;
}

fn error(progress: &Progress) -> Option<String> {
    progress.health().registry_error
}

#[test]
fn a_failing_registry_is_said_until_the_first_good_read_even_one_with_nothing_new() {
    let scratch = Scratch::new("registry");
    let answer: Answer = Arc::new(Mutex::new(Err("exited with exit status: 1".into())));
    let signals = Arc::new(AtomicUsize::new(0));
    let count = signals.clone();
    let engine = scratch.start(answering(&answer), move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let progress = engine.progress();
    assert_eq!(progress.health().listing(), Listing::Waiting, "not known");
    wait_for("the first failure", || error(&progress).is_some());
    assert_eq!(progress.health().listing(), Listing::Failing);
    let good = Ok(format!("[{}]", listed(1, "lorem")));
    say(&answer, good.clone());
    wait_for("a good read", || {
        progress.health().listing() == Listing::Read
    });
    // Until the baseline and the polls trailing it are out.
    std::thread::sleep(Duration::from_millis(300));

    let before = signals.load(Ordering::SeqCst);
    say(&answer, Ok("Lorem ipsum, no list".into()));
    wait_for("garbage", || error(&progress).is_some());
    wait_for("its signal", || signals.load(Ordering::SeqCst) > before);
    assert_eq!(progress.health().listing(), Listing::Failing);

    std::thread::sleep(Duration::from_millis(100));
    let before = signals.load(Ordering::SeqCst);
    say(&answer, good);
    wait_for("the same list again", || error(&progress).is_none());
    wait_for("its signal", || signals.load(Ordering::SeqCst) > before);
    assert_eq!(progress.health().listing(), Listing::Read);
    engine.stop();
}

#[test]
fn a_missing_claude_is_said() {
    let scratch = Scratch::new("missing");
    let engine = scratch.start(cli_runner(scratch.0.join("no-claude")), || {});
    let progress = engine.progress();
    wait_for("the failure", || error(&progress).is_some());
    engine.stop();
}

#[test]
fn a_registry_poll_that_ends_is_said() {
    let scratch = Scratch::new("panics");
    let engine = scratch.start(Box::new(|| panic!("lorem")), || {});
    let progress = engine.progress();
    wait_for("the poller's end", || error(&progress).is_some());
    drop(engine);
}

/// The names, folders and waits a listing holds stay out of the error.
#[test]
fn an_answer_that_is_no_list_is_not_quoted() {
    let scratch = Scratch::new("quoted");
    let answer: Answer = Arc::new(Mutex::new(Ok(
        r#"[{"cwd":"/w","kind":"interactive","startedAt":"dolor sit"}]"#.into(),
    )));
    let engine = scratch.start(answering(&answer), || {});
    let progress = engine.progress();
    wait_for("the failure", || error(&progress).is_some());
    let said = error(&progress).expect("standing");
    assert!(!said.contains("dolor"), "{said}");
    assert!(said.contains("line 1"), "{said}");
    engine.stop();
}

/// A lock held past the timeout: said, and once it goes nothing that came
/// meanwhile is lost, so what the window shows then is the truth.
#[test]
fn a_locked_store_is_said_and_what_came_meanwhile_is_stored_after() {
    let scratch = Scratch::new("locked");
    let answer: Answer = Arc::new(Mutex::new(Ok("[]".into())));
    let engine = scratch.start(answering(&answer), || {});
    let progress = engine.progress();
    wait_for("a stored listing", || {
        progress.health().listing() == Listing::Read
    });
    assert!(progress.health().writes.is_empty());

    let holder = rusqlite::Connection::open(scratch.db()).expect("db");
    holder.execute_batch("BEGIN IMMEDIATE").expect("lock");
    say(&answer, Ok(format!("[{}]", listed(1, "lorem"))));
    wait_for("the lock", || {
        let writes = progress.health().writes;
        writes.values().any(|e| e.cause == Cause::Locked)
    });
    say(
        &answer,
        Ok(format!("[{},{}]", listed(1, "lorem"), listed(2, "ipsum"))),
    );
    std::thread::sleep(Duration::from_millis(200));
    holder.execute_batch("ROLLBACK").expect("unlock");
    wait_for("the first good write", || {
        progress.health().writes.is_empty()
    });
    wait_for("both", || scratch.live_names() == ["ipsum", "lorem"]);
    engine.stop();
}
