//! The ingest engine: one background thread that owns the [`Store`] writer
//! and feeds it from the tailer, the registry poller, on-request GitHub
//! fetches and, when opted in, the hook receiver and the cloud roster
//! ([`crate::cloud`]), reread on a timer.
//!
//! rusqlite connections are not `Sync`, so the writer never leaves this
//! thread; a host reads through its own read-only connection
//! ([`Store::open_reader`]), which WAL lets query the last commit while a
//! write is open. Nothing here runs on the host's UI thread:
//! [`Engine::start`] only opens the store, starts the sources and spawns
//! the thread, which also does what an upgrade or an exit mid catch-up left
//! the store owing (#228).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::cloud::{self, Roster, Source};
use crate::discovery::{Graph, Link, Scanner};
use crate::github::{self, Fetched, Target};
use crate::health::{Cause, Health, HooksBusy, Part, WriteError};
use crate::history::History;
use crate::hooks::{Hook, HookOptions, HookReceiver};
use crate::registry::{PollOptions, RegistryEvent, RegistryPoller, Runner};
use crate::store::Store;
use crate::tail::{Batch, TailEvent, TailOptions, Tailer};
use crossbeam_channel::{Receiver, Sender, bounded, never, select, unbounded};
use serde::Serialize;

/// At most four change notifications a second.
pub const DEBOUNCE: Duration = Duration::from_millis(250);
/// Shortest gap between discovery passes for new subagents.
pub const REDISCOVER_AFTER: Duration = Duration::from_secs(2);

/// Discovery passes a subagent transcript may ask for before its link is
/// given up on (no `.meta.json`, or a `toolUseId` with no `tool_use`).
const DISCOVERY_TRIES: u8 = 3;

/// Longest a live burst holds the change signal: a hold this old rolls up
/// what is stale and lets the signal go, and the burst's next batch holds
/// again (#146).
const HOLD_CAP: Duration = Duration::from_secs(2);

/// The wait before a batch whose insert failed is tried again; it doubles
/// with each failure in a row, up to [`INSERT_RETRY_MAX`] (#192).
const INSERT_RETRY: Duration = Duration::from_secs(1);
const INSERT_RETRY_MAX: Duration = Duration::from_secs(30);
/// The most writes kept while the store takes none; past it the oldest hook
/// goes, else the oldest write.
const OWED_MAX: usize = 10_000;

/// How many polls of the registry in a row fail before it is said: a single
/// one is over within a second, and a notice for it would only flash.
const FAILED_POLLS: u32 = 2;

/// How long a batch's insert may keep failing before the batch is dropped,
/// so one the store never takes cannot stall ingest for good (#192).
const INSERT_GIVE_UP: Duration = Duration::from_secs(300);

/// How long one slice of settling runs before the loop takes what else came
/// in ([`Ingest::settle`], #227).
const SETTLE_SLICE: Duration = Duration::from_millis(100);

/// Longest the thread sleeps with nothing pending.
const IDLE: Duration = Duration::from_secs(3600);

/// How long between two tries for a hook port that was taken.
const HOOK_RETRY: Duration = Duration::from_secs(3);

/// What [`Engine::start`] runs. [`Config::new`] gives the host defaults; a
/// host then sets what it needs, e.g. `registry` and `poll.every`.
pub struct Config {
    /// The Claude Code config dir.
    pub root: PathBuf,
    /// The SQLite store.
    pub db: PathBuf,
    /// Runs `claude agents --json --all`; `None` leaves the registry off.
    pub registry: Option<Runner>,
    /// Runs `gh` for [`Refresher::request`]; `None` leaves GitHub off, so a
    /// request is done at once.
    pub github: Option<github::Runner>,
    /// How often, and with what buffering, the registry is polled. Used
    /// only when `registry` is `Some`.
    pub poll: PollOptions,
    /// `Some` starts the hook receiver (opt-in). A port that is taken is
    /// tried again while the engine runs ([`Health::hooks_busy`]).
    pub hooks: Option<HookOptions>,
    /// `Some` reads the cloud roster from its source at start and every
    /// `every` (opt-in). `None` fetches nothing, and drops at start the
    /// rows an earlier run stored, as does a different source.
    pub cloud: Option<cloud::Options>,
    /// `Some` bounds the history read to sessions with a transcript modified
    /// at or after this instant; `None`, the default, reads every transcript
    /// under `root`. For a host that needs only the live views and
    /// `spend_today`: set it to today's local midnight or earlier.
    ///
    /// A session is read whole or not at all, so one written since has its
    /// full cost however old its start. Also read, however old, are a session
    /// the registry lists as not finished and the earlier `/clear` links of
    /// any session read (a link whose first 256 KiB never name its process
    /// is not traced back). One left out is read once it is written to or
    /// listed. The first scan, and so the engine going live, waits for a
    /// first registry poll that succeeds, 15 s at most: a host whose polls
    /// all fail goes live after that.
    ///
    /// `spend_today` and each live session's own state and requests are then
    /// those of an unbounded engine, but for what passes between a live
    /// session and one left out. A session launched or first messaged by one
    /// left out is drawn as a root, or under the next session that fits, and
    /// can be named differently; so is one that reuses the name of a left-out
    /// session. A tab counts what is nested under it, so its state and
    /// needs-you count can differ with that. A resume of one left out is charged for the
    /// requests it replays, for good: the original lacks them if it is read
    /// later, as when it is listed only after the start or after that wait.
    /// The Audit views show only what was read.
    ///
    /// The bound is fixed for the engine's life. It removes nothing: what an
    /// earlier run stored stays, and a later run without it reads the rest.
    pub history_since: Option<SystemTime>,
    /// How the transcript tailer reads: batch and chunk sizes and the rescan
    /// interval.
    pub tail: TailOptions,
    /// Shortest gap between two change notifications. A live burst's capped
    /// release (`HOLD_CAP`, 2 s) ignores it: that signal goes at the cap
    /// even when the last one was less than `debounce` ago, so a `debounce`
    /// at or above the cap cannot delay it to a later cap (#180). Nothing is
    /// clamped or rejected.
    pub debounce: Duration,
    /// Shortest gap between two discovery passes.
    pub rediscover_after: Duration,
}

impl Config {
    /// The config dir at `root` and the store at `db`, with the registry,
    /// GitHub, hooks and cloud off, the default poll and tail options, and the
    /// [`DEBOUNCE`] and [`REDISCOVER_AFTER`] gaps, reading all history.
    pub fn new(root: PathBuf, db: PathBuf) -> Self {
        Self {
            root,
            db,
            registry: None,
            github: None,
            poll: PollOptions::default(),
            hooks: None,
            cloud: None,
            history_since: None,
            tail: TailOptions::default(),
            debounce: DEBOUNCE,
            rediscover_after: REDISCOVER_AFTER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The initial scan is still running, or what it or an earlier run left
    /// to do: after an upgrade that is a re-read of every stored event, a
    /// rebuild of the agent model and a rollup of every session (#228).
    /// Until it ends the views read each session's last rollup.
    Indexing,
    /// Caught up, and rolled up but for what failed ([`Progress::health`]
    /// says that); changes arrive as they happen. The first
    /// discovery pass starts here, so its dispatch and teammate edges come
    /// with a later change.
    Live,
}

/// What the engine thread publishes for the host to read from any thread,
/// e.g. a Tauri command.
#[derive(Debug, Default)]
pub struct Progress {
    live: AtomicBool,
    bytes_read: AtomicU64,
    health: Mutex<Health>,
    hook_addr: Mutex<Option<SocketAddr>>,
}

impl Progress {
    /// [`Status::Live`] once the initial scan has caught up and every rollup
    /// owed ran, or failed (that is logged and in [`Self::health`], and it is
    /// tried again on its own), which can be before the first discovery pass's edges are
    /// stored; else [`Status::Indexing`]. It never goes back to indexing in this
    /// run.
    pub fn status(&self) -> Status {
        if self.live.load(Ordering::Acquire) {
            Status::Live
        } else {
            Status::Indexing
        }
    }

    /// Transcript bytes this run's tailer has read.
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }

    /// What the engine can't read or write right now. A change to it is
    /// notified as one to the store is.
    pub fn health(&self) -> Health {
        self.health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn hook_addr(&self) -> Option<SocketAddr> {
        *self
            .hook_addr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_hook_addr(&self, addr: Option<SocketAddr>) {
        *self
            .hook_addr
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = addr;
    }
}

/// The hook receiver could not listen; the store and the rest were fine.
#[derive(Debug)]
pub struct HooksFailed(io::Error);

impl std::fmt::Display for HooksFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for HooksFailed {}

/// A running engine. Dropping it stops it as [`Engine::stop`] does, which
/// leaves a discovery pass still reading to end on its own.
pub struct Engine {
    stop: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
    progress: Arc<Progress>,
    refresher: Refresher,
}

/// Asks the engine to refresh the GitHub cache. Cheap to clone and safe to
/// call from any thread.
#[derive(Debug, Clone)]
pub struct Refresher(Sender<Waiter>);

/// Told once the fetch that covers its request is stored (or none will run).
type Waiter = Sender<()>;

impl Refresher {
    /// Requests a refresh and returns at once with a receiver that gets
    /// `()`, or disconnects, once it is done: the fetch it started, or the
    /// one after the fetch it came during, is stored, or GitHub is off, has
    /// no repos to fetch or failed to list them. Requests made while a fetch
    /// runs coalesce into one more after it. One made after the engine
    /// stopped is done at once (the receiver disconnects). Nothing here can
    /// fail: GitHub trouble is stored per repo, never raised.
    pub fn request(&self) -> Receiver<()> {
        let (waiter, done) = bounded(1);
        let _stopped = self.0.send(waiter);
        done
    }

    /// [`Self::request`], then blocks until it is done.
    pub fn refresh(&self) {
        let _done_or_stopped = self.request().recv();
    }
}

impl Engine {
    /// Opens the store at `config.db` (creating it), starts the tailer from
    /// its committed offsets, the registry poller and the opted-in hook
    /// receiver, and spawns the thread that writes what they deliver.
    /// It returns with the store migrated, so a [`Store::open_reader`]
    /// connection works from here on, but it does not wait for the re-read
    /// and rollups an upgrade, a new zone or an exit mid catch-up left owed
    /// (#228): the thread does them once caught up, in slices, with registry
    /// polls and hooks stored between them, and [`Progress::status`] reads
    /// [`Status::Indexing`] until then. If they fail, that is logged and in
    /// [`Progress::health`], not returned here. The rebuild a new agent-model version owes goes with
    /// them, as one slice (#244). What it does wait for is the migrations.
    /// `on_change` runs on the engine thread after the store changed, at
    /// most once per `config.debounce`.
    /// A hook port that is taken does not fail the start: it runs without
    /// hooks and tries the port again every few seconds (`HOOK_RETRY`, 3 s).
    /// The error of a port that cannot be listened on for another reason
    /// holds [`HooksFailed`]: a start without `config.hooks` gets past it.
    ///
    /// Once another build takes the store over, the receiver stops and stays
    /// stopped, which frees the port for that build.
    pub fn start(config: Config, on_change: impl FnMut() + Send + 'static) -> io::Result<Self> {
        let root = std::path::absolute(&config.root)?;
        let mut store = Store::open_pending(&config.db).map_err(io::Error::other)?;
        let cloud_source = config.cloud.as_ref().map(|c| c.source.clone());
        store
            .cloud_retain(cloud_source.as_ref().map(Source::to_string).as_deref())
            .map_err(io::Error::other)?;
        let offsets = store.offsets().map_err(io::Error::other)?;
        let history = config.history_since.map(|t| Arc::new(History::new(t)));
        let (tailer, batches) = Tailer::start_within(&root, offsets, config.tail, history.clone())?;
        let mut rebind = None;
        let mut hooks_busy = None;
        let (receiver, hooks) = match config.hooks {
            Some(options) => match HookReceiver::start(options.clone()) {
                Ok((receiver, hooks)) => (Some(receiver), hooks),
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                    hooks_busy = Some(HooksBusy {
                        port: options.port,
                        error: e.to_string(),
                    });
                    rebind = Some(Rebind {
                        options,
                        at: Instant::now() + HOOK_RETRY,
                    });
                    (None, never())
                }
                Err(e) => return Err(io::Error::new(e.kind(), HooksFailed(e))),
            },
            None => (None, never()),
        };
        let (poller, registry) = match config.registry {
            Some(runner) => {
                let (poller, events) = RegistryPoller::start(runner, config.poll)?;
                (Some(poller), events)
            }
            None => {
                if let Some(history) = &history {
                    history.registry_answered();
                }
                (None, never())
            }
        };
        let (fetcher, fetched) = match config.github {
            Some(runner) => {
                let (jobs, fetched) = spawn_fetcher(runner)?;
                (Some(jobs), fetched)
            }
            None => (None, never()),
        };
        let (cloud_alive, cloud) = match config.cloud {
            Some(options) => {
                let (alive, rosters) = spawn_cloud(options)?;
                (Some(alive), rosters)
            }
            None => (None, never()),
        };
        // Last of what can fail, but for the thread: see `Store::merge_wal`.
        store.merge_wal().map_err(io::Error::other)?;
        let (request, refresh) = unbounded();
        let progress = Arc::new(Progress::default());
        progress.set_hook_addr(receiver.as_ref().map(HookReceiver::local_addr));
        // Before the thread runs, so a host's first read has it.
        progress
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hooks_busy = hooks_busy.clone();
        let (stop, stop_rx) = bounded(0);
        let ingest = Ingest {
            root,
            history,
            store,
            progress: progress.clone(),
            notify: Throttle::new(config.debounce),
            hold_cap: HOLD_CAP,
            settling: Settling::Idle,
            slice: SETTLE_SLICE,
            unstored: None,
            discovery: Discovery::new(config.rediscover_after),
            fetcher,
            fetching: false,
            pending: false,
            waiters: Vec::new(),
            registry_error: None,
            failed_polls: 0,
            owed: VecDeque::new(),
            blocked: None,
            overflowed: false,
            again: None,
            writes: BTreeMap::new(),
            listed: false,
            cloud_source,
            cloud_error: None,
            hooks_busy,
            on_change,
        };
        let sources = Sources {
            tailer,
            poller,
            receiver,
            rebind,
            batches,
            registry,
            hooks,
            refresh,
            fetched,
            cloud,
            _cloud_alive: cloud_alive,
            stop: stop_rx,
        };
        let worker = thread::Builder::new()
            .name("strate-ingest".into())
            .spawn(move || ingest.run(sources))?;
        Ok(Self {
            stop: Some(stop),
            worker: Some(worker),
            progress,
            refresher: Refresher(request),
        })
    }

    /// The handle the engine thread publishes its [`Status`] and bytes read
    /// through. Clones share the same state, so a host keeps one after the
    /// engine is stopped.
    pub fn progress(&self) -> Arc<Progress> {
        self.progress.clone()
    }

    /// The handle that requests a GitHub refresh.
    pub fn refresher(&self) -> Refresher {
        self.refresher.clone()
    }

    /// Where the hook receiver listens now; `None` while it is off.
    pub fn hook_addr(&self) -> Option<SocketAddr> {
        self.progress.hook_addr()
    }

    /// Stops the poller, the hook receiver and the tailer, then the engine
    /// thread, once any write in flight commits. A discovery pass still
    /// reading is left to end on its own; its graph is dropped.
    pub fn stop(mut self) {
        self.stop.take();
        let worker = self.worker.take().expect("worker runs until stop");
        worker.join().unwrap_or_else(|panic| resume_unwind(panic));
    }
}

/// The log line, if any, for one registry event. A failed poll used to be
/// dropped unlogged, which hid why live sessions went missing
/// (edge-deck#16). `last` remembers the error already logged, so a failure
/// that persists logs once, and the next event of a good poll logs the
/// recovery once.
fn registry_error_line(last: &mut Option<String>, event: &RegistryEvent) -> Option<String> {
    match (event, last.as_ref()) {
        (RegistryEvent::Error { message, .. }, Some(seen)) if message == seen => None,
        (RegistryEvent::Error { message, .. }, _) => {
            *last = Some(message.clone());
            Some(format!("strate: registry poll failed: {message}"))
        }
        (_, Some(_)) => {
            *last = None;
            Some("strate: registry poll recovered".to_string())
        }
        (_, None) => None,
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _panicked = worker.join();
        }
    }
}

struct Sources {
    tailer: Tailer,
    poller: Option<RegistryPoller>,
    receiver: Option<HookReceiver>,
    /// Set while the hook port is taken and to be tried again.
    rebind: Option<Rebind>,
    batches: Receiver<Batch>,
    registry: Receiver<RegistryEvent>,
    hooks: Receiver<Hook>,
    refresh: Receiver<Waiter>,
    fetched: Receiver<Vec<Fetched>>,
    /// Each cloud roster read, good or failed.
    cloud: Receiver<Result<Roster, String>>,
    /// Held while the engine runs; dropping it wakes the cloud thread to end.
    _cloud_alive: Option<Sender<()>>,
    stop: Receiver<()>,
}

/// The next try for a hook port that was taken.
struct Rebind {
    options: HookOptions,
    at: Instant,
}

/// The fetch thread's ends: jobs in, fetched repos out.
type Fetcher = (Sender<Vec<Target>>, Receiver<Vec<Fetched>>);

/// Runs `runner` on its own thread, so a slow `gh` never holds up the
/// engine thread. Jobs go in one at a time (the engine sends none while one
/// is out). The thread ends when the engine drops the jobs channel, after
/// the fetch in flight; it is not joined, so stopping never waits on `gh`.
fn spawn_fetcher(mut runner: github::Runner) -> io::Result<Fetcher> {
    let (jobs, queue) = bounded::<Vec<Target>>(1);
    let (done, fetched) = bounded(1);
    thread::Builder::new()
        .name("strate-github".into())
        .spawn(move || {
            for targets in queue {
                if done.send(fetch_guarded(&mut runner, &targets)).is_err() {
                    break;
                }
            }
        })?;
    Ok((jobs, fetched))
}

/// [`github::fetch_all`], with a panic failing every target instead of
/// ending the fetch thread.
fn fetch_guarded(runner: &mut github::Runner, targets: &[Target]) -> Vec<Fetched> {
    catch_unwind(AssertUnwindSafe(|| github::fetch_all(runner, targets))).unwrap_or_else(|_| {
        targets
            .iter()
            .map(|t| Fetched::Failed {
                slug: t.slug.clone(),
                owner: t.owner.clone(),
                error: "the GitHub fetch panicked".into(),
            })
            .collect()
    })
}

/// One cloud roster read: the roster, or why it failed.
type CloudRead = Result<Roster, String>;

/// Reads the roster on its own thread at once and then every
/// `options.every`, so a slow `gh` never holds up the engine thread. The
/// thread ends when the engine drops the returned sender (it wakes from its
/// wait) or the receiver (its next send fails); it is not joined.
fn spawn_cloud(mut options: cloud::Options) -> io::Result<(Sender<()>, Receiver<CloudRead>)> {
    let (alive, stopped) = bounded::<()>(0);
    let (done, rosters) = bounded(1);
    thread::Builder::new()
        .name("strate-cloud".into())
        .spawn(move || {
            loop {
                if done.send(cloud_guarded(&mut options)).is_err() {
                    break;
                }
                if stopped
                    .recv_timeout(options.every)
                    .is_err_and(|e| e.is_disconnected())
                {
                    break;
                }
            }
        })?;
    Ok((alive, rosters))
}

/// [`cloud::fetch`], with a panic failing the read instead of ending the
/// thread.
fn cloud_guarded(options: &mut cloud::Options) -> Result<Roster, String> {
    catch_unwind(AssertUnwindSafe(|| {
        cloud::fetch(&mut options.runner, &options.source)
    }))
    .unwrap_or_else(|_| Err("the roster fetch panicked".into()))
}

/// The log line, if any, for one roster read: a failure once until it
/// changes, then the recovery once (as [`registry_error_line`]).
fn cloud_error_line(last: &mut Option<String>, read: &Result<Roster, String>) -> Option<String> {
    match (read, last.as_ref()) {
        (Err(error), Some(seen)) if error == seen => None,
        (Err(error), _) => {
            *last = Some(error.clone());
            Some(format!("strate: cloud roster read failed: {error}"))
        }
        (Ok(_), Some(_)) => {
            *last = None;
            Some("strate: cloud roster read recovered".to_string())
        }
        (Ok(_), None) => None,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Sources {
    fn stop(self) {
        if let Some(poller) = self.poller {
            poller.stop();
        }
        if let Some(receiver) = self.receiver {
            receiver.stop();
        }
        self.tailer.stop();
    }
}

/// At most one notification per `every`, sent as soon as one is due:
/// the first change notifies at once, a burst after it once per window.
/// While held, nothing is due; a mark waits for the release. The hold has
/// no limit here: [`Ingest`] caps it ([`HOLD_CAP`]).
struct Throttle {
    every: Duration,
    last: Option<Instant>,
    dirty: bool,
    /// Since when it is held.
    held: Option<Instant>,
}

impl Throttle {
    fn new(every: Duration) -> Self {
        Self {
            every,
            last: None,
            dirty: false,
            held: None,
        }
    }

    fn mark(&mut self) {
        self.dirty = true;
    }

    /// Whether to notify at `now`; a notification clears the mark.
    fn take(&mut self, now: Instant) -> bool {
        let due = self.dirty
            && self.held.is_none()
            && self.last.is_none_or(|last| now >= last + self.every);
        if due {
            self.dirty = false;
            self.last = Some(now);
        }
        due
    }

    /// How long until a marked change is due; `None` when nothing is.
    fn wait(&self, now: Instant) -> Option<Duration> {
        (self.dirty && self.held.is_none()).then(|| {
            self.last.map_or(Duration::ZERO, |last| {
                (last + self.every).saturating_duration_since(now)
            })
        })
    }
}

/// When to run discovery, which supplies subagent meta and the dispatch
/// and teammate edges that transcripts alone do not carry: once after the
/// initial scan, then when a subagent transcript it has not linked yet, or
/// another transcript of that session, gets records, a few tries per
/// transcript, no more often than `after`.
struct Discovery {
    after: Duration,
    last: Option<Instant>,
    due: bool,
    linked: HashSet<PathBuf>,
    tries: HashMap<PathBuf, u8>,
    /// Keeps what each transcript gave the last pass, so a pass reads only
    /// what changed since (#121). Each engine owns its own (#137). The pass
    /// running has it.
    scanner: Scanner,
    /// Where the pass running hands back the scanner and what it found;
    /// `None` with none running. A first pass reads every transcript, so
    /// passes run on a thread of their own (#227).
    scanning: Option<Receiver<Scan>>,
}

/// A finished discovery pass.
type Scan = (Scanner, io::Result<Graph>);

impl Discovery {
    fn new(after: Duration) -> Self {
        Self {
            after,
            last: None,
            due: false,
            linked: HashSet::new(),
            tries: HashMap::new(),
            scanner: Scanner::new(),
            scanning: None,
        }
    }

    /// A batch for `path` arrived after the initial scan.
    fn saw(&mut self, path: &Path) {
        let parent = path.parent();
        let subagent = parent
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == "subagents");
        // Where the session's subagents are: `<project>/<session>/subagents`.
        let subagents = match parent {
            Some(dir) if subagent => dir.to_path_buf(),
            _ => path.with_extension("").join("subagents"),
        };
        let unlinked = subagent && !self.linked.contains(path);
        if unlinked && !self.tries.contains_key(path) {
            // A new worker: its dispatcher may have used its tries up on
            // ones that are never linked.
            let main = subagents.parent().map(|s| s.with_extension("jsonl"));
            let linked = &self.linked;
            self.tries.retain(|seen, _| {
                let sibling = seen.parent() == Some(&*subagents) && linked.contains(seen);
                !sibling && Some(seen) != main.as_ref()
            });
        }
        // The line that dispatched a worker can be written after the pass
        // the worker asked for, so its dispatcher's batches ask too.
        let waiting = unlinked
            || self.tries.keys().any(|seen| {
                seen != path && seen.parent() == Some(&*subagents) && !self.linked.contains(seen)
            });
        if !waiting {
            return;
        }
        let tries = self.tries.entry(path.to_path_buf()).or_default();
        if *tries < DISCOVERY_TRIES {
            *tries += 1;
            self.due = true;
        }
    }

    /// The wait before the next pass; `None` with none due or one running.
    fn wait(&self, now: Instant) -> Option<Duration> {
        (self.due && self.scanning.is_none()).then(|| {
            self.last.map_or(Duration::ZERO, |last| {
                (last + self.after).saturating_duration_since(now)
            })
        })
    }
}

/// A batch not stored yet, as its insert failed or older writes are owed:
/// the tailer has moved past it, so it is not delivered again in this run
/// (#192).
struct Unstored {
    batch: Batch,
    /// Since when its insert fails with the store taking other writes.
    since: Instant,
    /// The wait after its last failure.
    after: Duration,
    /// When it is tried again.
    at: Instant,
}

/// How far the catch-up's rollups, and the work an earlier run left owed,
/// are ([`Ingest::settle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settling {
    /// Not begun, or done.
    Idle,
    /// Under way: the loop runs a slice each time round. Meanwhile it takes
    /// no batch from the tailer, so none adds to them.
    Running,
    /// A slice failed with work left: the next roll-up goes on with it.
    Failed,
}

/// A write the store refused as a whole ([`crate::health::Cause::blocks`]).
enum Write {
    Registry(Vec<RegistryEvent>),
    Hook(Hook),
    GitHub(Vec<Fetched>, i64),
    Cloud(Result<Roster, String>, i64),
    Links(Graph),
}

impl Write {
    fn part(&self) -> Part {
        match self {
            Self::Registry(_) => Part::Registry,
            Self::Hook(_) => Part::Hooks,
            Self::GitHub(..) => Part::GitHub,
            Self::Cloud(..) => Part::Cloud,
            Self::Links(_) => Part::Links,
        }
    }

    /// Whether it holds all that the older `owed` does: a graph or a roster
    /// is whole, but a failed read of the roster says only that it failed.
    fn supersedes(&self, owed: &Self) -> bool {
        match (self, owed) {
            (Self::Links(_), Self::Links(_)) => true,
            (Self::Cloud(new, _), Self::Cloud(old, _)) => new.is_ok() || old.is_err(),
            _ => false,
        }
    }
}

/// When what the store refused is tried again.
struct Again {
    after: Duration,
    at: Instant,
}

struct Ingest<F> {
    root: PathBuf,
    /// `Config::history_since`, shared with the tailer.
    history: Option<Arc<History>>,
    store: Store,
    progress: Arc<Progress>,
    notify: Throttle,
    /// [`HOLD_CAP`]; shorter in tests.
    hold_cap: Duration,
    settling: Settling,
    /// [`SETTLE_SLICE`]; shorter in tests.
    slice: Duration,
    /// The batch to try again, if any. While it is kept the loop takes no
    /// batch from the tailer, which waits, so it costs one batch of memory
    /// and every file's batches are stored in order. It is stored after all
    /// that is `owed`.
    unstored: Option<Unstored>,
    discovery: Discovery,
    /// Feeds the GitHub fetch thread; `None` with GitHub off or after the
    /// thread ended.
    fetcher: Option<Sender<Vec<Target>>>,
    /// A fetch is out.
    fetching: bool,
    /// A request came while a fetch was out: one more runs after it, so a
    /// window named meanwhile is fetched too.
    pending: bool,
    /// The requests not done yet; all are told once no fetch is out or due.
    waiters: Vec<Waiter>,
    /// The last registry poll error logged, so a failure that persists logs
    /// once, and the poll that recovers logs once (edge-deck#16).
    registry_error: Option<String>,
    /// How many polls in a row failed, the last one included.
    failed_polls: u32,
    /// The writes the store refused, in order; a later one waits behind them,
    /// and so does a batch: a record that answers a refused request must not
    /// be stored before it, or the request would stand for good.
    owed: VecDeque<Write>,
    /// Why the store refused the first of `owed`; `None` with none owed.
    blocked: Option<WriteError>,
    /// Some of `owed` were dropped ([`OWED_MAX`]) since it last was empty.
    overflowed: bool,
    /// Set while a write is owed or the last roll-up failed.
    again: Option<Again>,
    /// What could not be stored, without what is owed ([`Self::publish`]).
    writes: BTreeMap<Part, WriteError>,
    /// This run stored a whole poll.
    listed: bool,
    /// The cloud roster's source; `None` with cloud off.
    cloud_source: Option<Source>,
    /// The last cloud read error logged, as `registry_error`.
    cloud_error: Option<String>,
    /// Why hooks asked for are off for now.
    hooks_busy: Option<HooksBusy>,
    on_change: F,
}

impl<F: FnMut()> Ingest<F> {
    fn run(mut self, mut sources: Sources) {
        let (mut batches, mut registry, mut hooks, mut refresh, mut fetched, mut cloud) = (
            sources.batches.clone(),
            sources.registry.clone(),
            sources.hooks.clone(),
            sources.refresh.clone(),
            sources.fetched.clone(),
            sources.cloud.clone(),
        );
        let paused = never();
        loop {
            let now = Instant::now();
            let cap = self
                .notify
                .held
                .map(|since| (since + self.hold_cap).saturating_duration_since(now));
            let settling = self.settling == Settling::Running;
            let wait = [
                self.notify.wait(now),
                self.discovery.wait(now),
                cap,
                self.insert_wait(now),
                self.again_wait(now),
                self.store.trim_wait(now),
                sources
                    .rebind
                    .as_ref()
                    .map(|r| r.at.saturating_duration_since(now)),
                settling.then_some(Duration::ZERO),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(IDLE);
            let scanning = self.discovery.scanning.clone().unwrap_or_else(never);
            let taking = if self.unstored.is_some() || settling {
                &paused
            } else {
                &batches
            };
            select! {
                recv(sources.stop) -> _ => break,
                recv(taking) -> batch => match batch {
                    Ok(batch) => self.batch(&batch, !batches.is_empty()),
                    Err(_) => batches = never(),
                },
                recv(registry) -> event => match event {
                    Ok(event) => {
                        let events: Vec<_> = std::iter::once(event).chain(registry.try_iter()).collect();
                        self.registry(&events);
                    }
                    Err(_) => {
                        registry = never();
                        self.registry_error = Some("strate's poll of it stopped".into());
                        self.failed_polls = FAILED_POLLS; // No second one comes.
                        if let Some(history) = &self.history {
                            history.registry_answered();
                        }
                    }
                },
                recv(hooks) -> hook => match hook {
                    Ok(hook) => self.hook(&hook),
                    Err(_) => hooks = never(),
                },
                recv(refresh) -> request => match request {
                    Ok(waiter) => {
                        self.waiters.push(waiter);
                        self.waiters.extend(refresh.try_iter());
                        self.refresh();
                    }
                    Err(_) => refresh = never(),
                },
                recv(fetched) -> done => match done {
                    Ok(fetched) => self.fetched(&fetched),
                    Err(_) => {
                        self.fetcher_gone();
                        fetched = never();
                    }
                },
                recv(cloud) -> read => match read {
                    Ok(read) => self.cloud(&read),
                    Err(_) => cloud = never(),
                },
                recv(scanning) -> scan => self.discovered(scan.ok()),
                default(wait) => {}
            }
            self.progress
                .bytes_read
                .store(sources.tailer.bytes_read(), Ordering::Relaxed);
            let now = Instant::now();
            self.retry(now, !batches.is_empty());
            if settling {
                self.settle();
            }
            if self.discovery.wait(now) == Some(Duration::ZERO) {
                self.discover(now);
            }
            self.lift_hold(Instant::now());
            if self.taken_over() {
                self.stop_hooks(&mut sources);
            } else if let Some(receiving) = self.rebind(&mut sources, Instant::now()) {
                hooks = receiving;
            }
            self.publish();
            if self.notify.take(Instant::now()) {
                (self.on_change)();
            }
            self.store.trim_wal(Instant::now());
        }
        sources.stop();
    }

    /// Whether a write was refused as another build has the store now.
    fn taken_over(&self) -> bool {
        let refused = self.blocked.iter().chain(self.writes.values());
        refused.into_iter().any(|e| e.cause == Cause::TakenOver)
    }

    /// Stops the receiver and tries for its port no more: the newer build
    /// wants it, and this one would answer `204` and drop the events. What
    /// the channel holds stays receivable.
    fn stop_hooks(&mut self, sources: &mut Sources) {
        sources.rebind = None;
        self.hooks_busy = None;
        if let Some(receiver) = sources.receiver.take() {
            self.progress.set_hook_addr(None);
            receiver.stop();
        }
    }

    /// Tries the taken hook port again when due at `now`; the new receiver's
    /// events once it is had.
    fn rebind(&mut self, sources: &mut Sources, now: Instant) -> Option<Receiver<Hook>> {
        let rebind = sources.rebind.as_mut().filter(|r| now >= r.at)?;
        match HookReceiver::start(rebind.options.clone()) {
            Ok((receiver, hooks)) => {
                sources.rebind = None;
                self.hooks_busy = None;
                self.progress.set_hook_addr(Some(receiver.local_addr()));
                sources.receiver = Some(receiver);
                Some(hooks)
            }
            Err(e) => {
                if let Some(busy) = &mut self.hooks_busy {
                    busy.error = e.to_string();
                }
                rebind.at = now + HOOK_RETRY;
                None
            }
        }
    }

    /// Stores one batch. While indexing, and inside a live burst (`more`
    /// batches queued behind it), it leaves its sessions' rollups stale: a
    /// burst recomputes each session once, at caught-up or at its last
    /// batch. A live burst holds the change signal, every source's, until
    /// that rollup ran, so no signal finds a live session stale (#114); so
    /// does a failed caught-up or live rollup, until one succeeds. The hold
    /// lasts [`HOLD_CAP`] at most ([`Self::lift_hold`], #146). A batch
    /// commits before its rollup runs, in a transaction of its own: the
    /// tailer has moved past it, so a rollup that fails, even one that ends
    /// its transaction, must not take the batch with it (#185). A batch
    /// whose insert fails, or that finds writes still owed, is kept and
    /// tried again ([`Self::retry`], #192); a hold it leaves still ends at
    /// the cap.
    fn batch(&mut self, batch: &Batch, more: bool) {
        if batch.events.contains(&TailEvent::CaughtUp) {
            self.settle();
            return;
        }
        if self.progress.live.load(Ordering::Acquire) {
            self.discovery.saw(&batch.path);
        }
        if !self.drain() {
            self.keep(batch);
            return;
        }
        if let Err(e) = self.store.ingest_deferred(batch) {
            eprintln!(
                "strate: ingest of {} failed, retrying: {e}",
                batch.path.display()
            );
            self.refused(Part::Transcripts, &e);
            self.keep(batch);
            return;
        }
        self.stored(more);
    }

    /// Keeps `batch` for [`Self::retry`].
    fn keep(&mut self, batch: &Batch) {
        let now = Instant::now();
        self.unstored = Some(Unstored {
            batch: batch.clone(),
            since: now,
            after: INSERT_RETRY,
            at: now + INSERT_RETRY,
        });
    }

    /// Does one slice of what the store owes: the re-read of an older
    /// build's store (#228) or the rebuild of its model (#244), then what
    /// the catch-up or an earlier run left stale. That is seconds of work on
    /// a large config dir, so registry polls and hooks land between the
    /// slices (#227). With none left, or on a failure of the whole slice,
    /// which holds the signal, the engine is live and the first discovery is
    /// due. A session or a step that fails alone counts as done here, and is
    /// tried again on its own ([`Store::roll_up_for`]). Returns whether none
    /// is left.
    fn settle(&mut self) -> bool {
        self.notify.mark();
        match self.store.roll_up_for(self.slice) {
            Ok(true) => {
                self.settling = Settling::Running;
                self.writes.remove(&Part::Costs); // A slice is stored.
                return false;
            }
            Ok(false) => {
                self.settling = Settling::Idle;
                self.writes.remove(&Part::Costs);
                self.notify.held = None;
            }
            Err(e) => {
                eprintln!("strate: rollup failed: {e}");
                self.settling = Settling::Failed;
                self.costs_refused(&e);
                self.hold();
            }
        }
        if !self.progress.live.swap(true, Ordering::AcqRel) {
            self.discovery.due = true;
        }
        self.settling == Settling::Idle
    }

    /// Tries what is due at `now` again: the owed writes, then the batch
    /// behind them.
    fn retry(&mut self, now: Instant, more: bool) {
        if self.again_wait(now) == Some(Duration::ZERO) {
            self.try_again(now);
        }
        if self.insert_wait(now) == Some(Duration::ZERO) {
            self.retry_insert(now, more);
        }
    }

    /// How long until the kept batch is due; `None` with none, or while it
    /// waits for the owed writes ([`Self::try_again`] makes it due).
    fn insert_wait(&self, now: Instant) -> Option<Duration> {
        let unstored = self.unstored.as_ref().filter(|_| self.owed.is_empty());
        unstored.map(|u| u.at.saturating_duration_since(now))
    }

    /// Tries the kept batch's insert again at `now`. A failure backs it off
    /// again, doubling the wait up to [`INSERT_RETRY_MAX`], unless it has
    /// failed for [`INSERT_GIVE_UP`]: then it is dropped, as every failed
    /// batch was before #192, and the tailer's next batch goes on.
    /// Content cannot fail an insert (#199, pinned by
    /// `hostile_content_never_fails_an_insert`), so a failure is the
    /// store's own and worth the retry.
    fn retry_insert(&mut self, now: Instant, more: bool) {
        let Some(mut unstored) = self.unstored.take() else {
            return;
        };
        let path = unstored.batch.path.display();
        match self.store.ingest_deferred(&unstored.batch) {
            Ok(()) => {
                eprintln!("strate: ingest of {path} recovered");
                self.stored(more);
            }
            Err(e) if !Cause::of(&e).blocks() && now >= unstored.since + INSERT_GIVE_UP => {
                eprintln!("strate: ingest of {path} gave up, dropping a batch: {e}");
                self.refused(Part::Transcripts, &e);
            }
            Err(e) => {
                if Cause::of(&e).blocks() {
                    unstored.since = now; // Not the batch's own failure.
                }
                self.refused(Part::Transcripts, &e);
                unstored.after = (unstored.after * 2).min(INSERT_RETRY_MAX);
                unstored.at = now + unstored.after;
                self.unstored = Some(unstored);
            }
        }
    }

    /// After a batch is stored, with `more` queued behind it: marks the
    /// change and, once live, rolls up or holds the signal ([`Self::batch`]).
    fn stored(&mut self, more: bool) {
        self.notify.mark();
        self.writes.remove(&Part::Transcripts);
        let live = self.progress.live.load(Ordering::Acquire);
        if live && more {
            self.hold();
        } else if live {
            // Rolls up every stale session: the batch's and the burst's.
            if self.roll_up() {
                self.notify.held = None;
            } else {
                self.hold();
            }
        }
    }

    /// Holds the change signal, from now unless it is held already.
    fn hold(&mut self) {
        self.notify.held.get_or_insert_with(Instant::now);
    }

    /// Ends a hold [`HOLD_CAP`] old at `now`: rolls up what is stale and
    /// lets the signal go, even when that rollup fails, so a long burst
    /// signals once per cap; its next batch holds again (#146). The release
    /// bypasses the debounce: a `debounce` at or above the cap would else
    /// refuse it (#180).
    fn lift_hold(&mut self, now: Instant) {
        if self
            .notify
            .held
            .is_some_and(|since| now >= since + self.hold_cap)
        {
            self.roll_up();
            self.notify.held = None;
            // Only a capped signal skips the debounce: with nothing dirty no
            // signal goes, and the next one keeps its debounce (#180).
            if self.notify.dirty {
                self.notify.last = None;
            }
        }
    }

    /// Recomputes every session a deferred batch left stale; whether that
    /// ran. A session whose own rollup fails stays stale without failing
    /// it, and is skipped until its own records arrive or its backoff runs
    /// out ([`Store::roll_up`], #173). With settling unfinished it goes on
    /// with that instead, a slice at a time, and so with an upgrade's step
    /// failing, which a slice tries again when it is due (#244).
    fn roll_up(&mut self) -> bool {
        if self.settling != Settling::Idle || self.store.step_behind().is_some() {
            return self.settle();
        }
        match self.store.roll_up() {
            Ok(_) => {
                self.writes.remove(&Part::Costs);
                true
            }
            Err(e) => {
                eprintln!("strate: rollup failed: {e}");
                self.costs_refused(&e);
                false
            }
        }
    }

    /// `part` could not be stored, until its next good write; a change to
    /// the registry until a restart, whose first poll lists all again.
    fn refused(&mut self, part: Part, e: &rusqlite::Error) {
        self.writes.insert(part, e.into());
    }

    /// The roll-up as a whole failed: tried again on the clock, so its
    /// trouble ends without waiting for a batch.
    fn costs_refused(&mut self, e: &rusqlite::Error) {
        self.refused(Part::Costs, e);
        self.wait_again();
    }

    fn wait_again(&mut self) {
        self.again.get_or_insert_with(|| Again {
            after: INSERT_RETRY,
            at: Instant::now() + INSERT_RETRY,
        });
    }

    /// How long until the owed writes, or a failing session's rollup or
    /// upgrade step, are due.
    fn again_wait(&self, now: Instant) -> Option<Duration> {
        let at = match &self.again {
            Some(again) => Some(again.at),
            None if self.settling == Settling::Running => None,
            None => self.store.next_retry(),
        };
        at.map(|at| at.saturating_duration_since(now))
    }

    /// Stores what is owed, in order, up to the first the store refuses,
    /// which stays first; whether none is left.
    fn drain(&mut self) -> bool {
        while let Some(write) = self.owed.pop_front() {
            if let Some(refused) = self.store_now(write) {
                self.owed.push_front(refused);
                return false;
            }
        }
        self.blocked = None;
        self.overflowed = false;
        true
    }

    /// Stores what is owed, then, once live, rolls up what is stale and makes the batch
    /// that waited due. What is still refused waits twice as long.
    fn try_again(&mut self, now: Instant) {
        let before = self.again.take();
        let waited = !self.owed.is_empty();
        if self.drain() {
            // Before the engine is live, settling does it in slices.
            if self.progress.live.load(Ordering::Acquire) {
                self.roll_up();
            }
            if let Some(unstored) = self.unstored.as_mut().filter(|_| waited) {
                unstored.at = now;
                unstored.since = now; // It waited for the store, not for itself.
            }
            if !self.writes.contains_key(&Part::Costs) {
                self.again = None;
                return;
            }
        }
        let after = before.map_or(INSERT_RETRY, |b| (b.after * 2).min(INSERT_RETRY_MAX));
        self.again = Some(Again {
            after,
            at: Instant::now() + after,
        });
    }

    /// Stores `write`, or keeps it behind what the store refused before it.
    fn write(&mut self, write: Write) {
        let refused = if self.owed.is_empty() {
            self.store_now(write)
        } else {
            Some(write)
        };
        let Some(write) = refused else {
            return;
        };
        self.owed.retain(|owed| !write.supersedes(owed));
        self.owed.push_back(write);
        if self.owed.len() > OWED_MAX {
            self.drop_owed();
        }
        self.wait_again();
    }

    /// Drops the oldest hook owed, else the oldest write: the registry's
    /// hold only what changed, so without one the live sessions would be
    /// wrong until a restart.
    fn drop_owed(&mut self) {
        let hook = self.owed.iter().position(|w| w.part() == Part::Hooks);
        let lost = self.owed.remove(hook.unwrap_or(0));
        if let (Some(Write::Registry(_)), Some(why)) = (lost, &self.blocked) {
            let cause = Cause::Other; // Not tried again.
            let message = why.message.clone();
            self.writes
                .insert(Part::Registry, WriteError { cause, message });
        }
        if !std::mem::replace(&mut self.overflowed, true) {
            eprintln!("strate: over {OWED_MAX} writes wait for the store, dropping the oldest");
        }
    }

    /// Stores `write` now; gives it back when the store takes no write. One
    /// refused for what is in it is logged and dropped.
    fn store_now(&mut self, write: Write) -> Option<Write> {
        let part = write.part();
        let stored = match &write {
            Write::Registry(events) => self.store.apply_registry(events),
            Write::Hook(hook) => self.store.apply_hook(hook),
            Write::GitHub(fetched, at) => github::store_fetched(&mut self.store, fetched, *at),
            Write::Cloud(read, at) => match &self.cloud_source {
                Some(source) => cloud::store_fetched(&mut self.store, source, read, *at),
                None => Ok(()),
            },
            Write::Links(graph) => self.store.ingest_graph(graph),
        };
        match stored {
            Ok(()) => {
                self.listed |= matches!(&write, Write::Registry(events)
                    if events.iter().any(|e| matches!(e, RegistryEvent::Polled { .. })));
                // The poll sends a change once: a lost one stands till a restart.
                if part != Part::Registry {
                    self.writes.remove(&part);
                }
                self.notify.mark();
                None
            }
            Err(e) => {
                let blocks = Cause::of(&e).blocks();
                if !blocks || self.blocked.is_none() {
                    eprintln!("strate: storing {part:?} failed: {e}");
                }
                if blocks {
                    self.blocked = Some((&e).into());
                    return Some(write);
                }
                self.refused(part, &e);
                None
            }
        }
    }

    /// Tells the host what stands, signalling a change to it. What waits
    /// behind a refused write waits for that one's cause.
    fn publish(&mut self) {
        let mut writes = self.writes.clone();
        if let Some(why) = &self.blocked {
            let waiting: BTreeSet<_> = self.owed.iter().map(Write::part).collect();
            let batch = self.unstored.as_ref().map(|_| Part::Transcripts);
            let waiting = waiting.into_iter().chain(batch);
            writes.extend(waiting.map(|part| (part, why.clone())));
        }
        let said = self.failed_polls >= FAILED_POLLS;
        // A failed read keeps the last count.
        let dropped_lines = self
            .store
            .dropped_lines()
            .unwrap_or_else(|_| self.progress.health().dropped_lines);
        let health = Health {
            dropped_lines,
            registry_error: self.registry_error.clone().filter(|_| said),
            listed: self.listed,
            writes,
            costs_behind: self.store.costs_behind(),
            step_behind: self.store.step_behind(),
            hooks_busy: self.hooks_busy.clone(),
        };
        let mut told = self
            .progress
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *told != health {
            *told = health;
            self.notify.mark();
        }
    }

    fn registry(&mut self, events: &[RegistryEvent]) {
        for event in events {
            self.failed_polls = match event {
                RegistryEvent::Error { .. } => self.failed_polls.saturating_add(1),
                _ => 0,
            };
            if let Some(line) = registry_error_line(&mut self.registry_error, event) {
                eprintln!("{line}");
            }
        }
        self.keep_listed(events);
        let changes = events
            .iter()
            .any(|e| !matches!(e, RegistryEvent::Error { .. }));
        if !changes {
            return;
        }
        self.write(Write::Registry(events.to_vec()));
    }

    /// Has the history bound keep each session these events list as not
    /// finished: the tailer's next rescan reads one it had left out, and
    /// discovery supplies what its transcripts don't say. Ends the tailer's
    /// wait once these hold a good poll's end (`Polled`), so at the first:
    /// not at the baseline, which takes a second. A failed poll listed
    /// nothing, so the wait goes on to the next.
    fn keep_listed(&mut self, events: &[RegistryEvent]) {
        let Some(history) = &self.history else {
            return;
        };
        for event in events {
            match event {
                RegistryEvent::Appeared { entry, .. } | RegistryEvent::Changed { entry, .. }
                    if !entry.finished() =>
                {
                    if let Some(session_id) = &entry.session_id {
                        // Going live makes the first pass due.
                        let live = self.progress.live.load(Ordering::Acquire);
                        self.discovery.due |= history.list(session_id) && live;
                    }
                }
                RegistryEvent::Polled { .. } => history.registry_answered(),
                _ => {}
            }
        }
    }

    fn hook(&mut self, hook: &Hook) {
        self.write(Write::Hook(hook.clone()));
    }

    /// Hands the fetch thread the repos of the stored windows, unless
    /// GitHub is off. While a fetch is out, requests coalesce into one more
    /// after it. With no fetch out after this, the waiters are done.
    fn refresh(&mut self) {
        if self.fetching {
            self.pending = true;
            return;
        }
        self.start_fetch();
        if !self.fetching {
            self.release_waiters();
        }
    }

    fn start_fetch(&mut self) {
        let Some(fetcher) = &self.fetcher else {
            return;
        };
        let targets = self
            .store
            .charge_slugs()
            .and_then(|slugs| github::targets(&self.store, &slugs));
        match targets {
            Ok(targets) if targets.is_empty() => {}
            Ok(targets) => match fetcher.send(targets) {
                Ok(()) => self.fetching = true,
                Err(_) => self.fetcher_gone(),
            },
            Err(e) => eprintln!("strate: reading the repos to fetch failed: {e}"),
        }
    }

    /// Stores a finished fetch (new rows, or the error per failed repo),
    /// then runs the one requested meanwhile, or tells the waiters.
    fn fetched(&mut self, fetched: &[Fetched]) {
        self.fetching = false;
        self.write(Write::GitHub(fetched.to_vec(), now_ms()));
        if std::mem::take(&mut self.pending) {
            self.refresh();
        } else {
            self.release_waiters();
        }
    }

    /// Stores a cloud roster read: a roster replaces the stored one, a
    /// failure is recorded on it and keeps its sessions.
    fn cloud(&mut self, read: &Result<Roster, String>) {
        if let Some(line) = cloud_error_line(&mut self.cloud_error, read) {
            eprintln!("{line}");
        }
        if self.cloud_source.is_some() {
            self.write(Write::Cloud(read.clone(), now_ms()));
        }
    }

    /// The fetch thread ended: GitHub refresh is off from here on, and no
    /// request waits on it.
    fn fetcher_gone(&mut self) {
        if self.fetcher.take().is_some() {
            eprintln!("strate: the GitHub fetch thread ended; GitHub refresh is off");
        }
        self.fetching = false;
        self.pending = false;
        self.release_waiters();
    }

    /// Tells every waiter its request is done; one that stopped waiting is
    /// skipped.
    fn release_waiters(&mut self) {
        for waiter in self.waiters.drain(..) {
            let _stopped_waiting = waiter.try_send(());
        }
    }

    /// Starts a discovery pass on its own thread; [`Self::discovered`] takes
    /// what it found.
    fn discover(&mut self, now: Instant) {
        self.discovery.due = false;
        self.discovery.last = Some(now);
        let mut scanner = std::mem::take(&mut self.discovery.scanner);
        let root = self.root.clone();
        let history = self.history.clone();
        let (done, scanning) = bounded(1);
        self.discovery.scanning = Some(scanning);
        let started = thread::Builder::new()
            .name("strate-discover".into())
            .spawn(move || {
                let graph = scanner.discover_within(&root, history.as_deref());
                let _engine_stopped = done.send((scanner, graph));
            });
        // Its end of the channel went with it: `discovered` hears that next.
        if let Err(e) = started {
            eprintln!("strate: starting discovery failed: {e}");
        }
    }

    /// Takes back the scanner and stores what the pass found; `None` when
    /// its thread ended without a result, and the scanner went with it.
    fn discovered(&mut self, scan: Option<Scan>) {
        self.discovery.scanning = None;
        let Some((scanner, graph)) = scan else {
            eprintln!("strate: the discovery thread ended without a result");
            return;
        };
        self.discovery.scanner = scanner;
        let graph = match graph {
            Ok(graph) => graph,
            Err(e) => {
                eprintln!("strate: discovery failed: {e}");
                return;
            }
        };
        self.discovery.linked = graph
            .subagents
            .iter()
            .filter(|s| matches!(s.link, Link::Dispatch { .. } | Link::Teammate { .. }))
            .map(|s| s.path.clone())
            .collect();
        if graph.sessions.is_empty() && graph.subagents.is_empty() && graph.teams.is_empty() {
            return; // Nothing to store, so no change to signal.
        }
        self.write(Write::Links(graph));
    }
}

#[cfg(test)]
mod tests {

    fn registry_error(message: &str) -> RegistryEvent {
        RegistryEvent::Error {
            message: message.to_string(),
            at_ms: 0,
        }
    }

    #[test]
    fn a_failed_registry_poll_logs_once_until_it_recovers() {
        let mut last = None;
        assert_eq!(
            registry_error_line(&mut last, &registry_error("exit 1")).as_deref(),
            Some("strate: registry poll failed: exit 1")
        );
        // The same failure again stays quiet.
        assert_eq!(
            registry_error_line(&mut last, &registry_error("exit 1")),
            None
        );
        // A different failure is news.
        assert_eq!(
            registry_error_line(&mut last, &registry_error("bad json")).as_deref(),
            Some("strate: registry poll failed: bad json")
        );
        // The end of a good poll after a failure logs the recovery once.
        let back = RegistryEvent::Polled { vouched_ms: None };
        assert_eq!(
            registry_error_line(&mut last, &back).as_deref(),
            Some("strate: registry poll recovered")
        );
        assert_eq!(registry_error_line(&mut last, &back), None);
    }
    use super::*;
    use crate::health::{Listing, Step};
    use crate::hooks::HookEvent;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_failed_cloud_read_logs_once_until_it_recovers_and_a_panic_is_a_failure() {
        let roster = || {
            Ok(Roster {
                comment_id: 1,
                written_at: "2026-12-03T10:00:00Z".into(),
                written_at_ms: 0,
                sessions: vec![],
            })
        };
        let mut last = None;
        assert_eq!(cloud_error_line(&mut last, &roster()), None);
        let down: Result<Roster, String> = Err("gh: lorem".into());
        assert_eq!(
            cloud_error_line(&mut last, &down).as_deref(),
            Some("strate: cloud roster read failed: gh: lorem")
        );
        assert_eq!(cloud_error_line(&mut last, &down), None);
        assert_eq!(
            cloud_error_line(&mut last, &roster()).as_deref(),
            Some("strate: cloud roster read recovered")
        );
        let mut options = cloud::Options::new(
            "lorem/ledger#7".parse().expect("source"),
            Box::new(|_| panic!("lorem")),
        );
        assert_eq!(
            cloud_guarded(&mut options),
            Err("the roster fetch panicked".into())
        );
        // With cloud off a stray read stores nothing.
        let mut off = ingest("cloud-off", None);
        off.cloud(&down);
        assert!(!off.notify.dirty);
        off.cloud_source = Some(options.source.clone());
        off.cloud(&down);
        assert!(off.notify.dirty, "a failure is recorded on the store");
    }

    #[test]
    fn status_serializes_as_the_webview_expects() {
        let json = |s: Status| serde_json::to_string(&s).expect("json");
        assert_eq!(json(Status::Indexing), "\"indexing\"");
        assert_eq!(json(Status::Live), "\"live\"");
        assert_eq!(Progress::default().status(), Status::Indexing);
    }

    #[test]
    fn the_throttle_notifies_at_once_then_once_per_window() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut throttle = Throttle::new(Duration::from_millis(250));
        assert!(!throttle.take(t0), "nothing marked");
        assert_eq!(throttle.wait(t0), None);

        throttle.mark();
        assert_eq!(throttle.wait(t0), Some(Duration::ZERO));
        assert!(throttle.take(t0));
        throttle.mark();
        throttle.mark();
        assert_eq!(throttle.wait(ms(100)), Some(Duration::from_millis(150)));
        assert!(!throttle.take(ms(100)));
        assert!(throttle.take(ms(250)));
        assert!(!throttle.take(ms(600)), "the mark was spent");
    }

    #[test]
    fn a_panicking_fetch_fails_each_target_instead_of_ending_the_thread() {
        let mut runner: github::Runner = Box::new(|_| panic!("lorem"));
        let targets = [
            Target {
                slug: "a".into(),
                owner: Some("o".into()),
            },
            Target {
                slug: "b".into(),
                owner: None,
            },
        ];
        let failed = |slug: &str, owner: Option<&str>| Fetched::Failed {
            slug: slug.into(),
            owner: owner.map(Into::into),
            error: "the GitHub fetch panicked".into(),
        };
        assert_eq!(
            fetch_guarded(&mut runner, &targets),
            [failed("a", Some("o")), failed("b", None)]
        );
    }

    /// An engine-thread state over an empty store (so a refresh has no repos
    /// to fetch), with GitHub on through `fetcher`.
    fn ingest(name: &str, fetcher: Option<Sender<Vec<Target>>>) -> Ingest<impl FnMut()> {
        ingest_in(temp(name), fetcher, || {})
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("strate-ingest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn ingest_in<F: FnMut()>(
        dir: PathBuf,
        fetcher: Option<Sender<Vec<Target>>>,
        on_change: F,
    ) -> Ingest<F> {
        Ingest {
            store: Store::open_pending(dir.join("strate.db")).expect("store"),
            root: dir,
            history: None,
            progress: Arc::default(),
            notify: Throttle::new(Duration::ZERO),
            hold_cap: HOLD_CAP,
            settling: Settling::Idle,
            slice: SETTLE_SLICE,
            unstored: None,
            discovery: Discovery::new(Duration::ZERO),
            fetcher,
            fetching: false,
            pending: false,
            waiters: Vec::new(),
            registry_error: None,
            failed_polls: 0,
            owed: VecDeque::new(),
            blocked: None,
            overflowed: false,
            again: None,
            writes: BTreeMap::new(),
            listed: false,
            cloud_source: None,
            cloud_error: None,
            hooks_busy: None,
            on_change,
        }
    }

    /// A one-record batch on session `s1` under `root`, at `10:<at>`.
    fn s1_batch(root: &Path, offset: u64, at: &str) -> Batch {
        session_batch(root, "s1", offset, at)
    }

    /// A one-record batch on session `sid` under `root`, at `10:<at>`.
    fn session_batch(root: &Path, sid: &str, offset: u64, at: &str) -> Batch {
        let path: Arc<Path> = root.join(format!("projects/-work-x/{sid}.jsonl")).into();
        Batch {
            path: path.clone(),
            events: vec![TailEvent::Record {
                path,
                offset,
                value: serde_json::json!({"type": "user", "uuid": format!("{sid}-u{offset}"),
                    "timestamp": format!("2026-10-03T10:{at}.000Z"),
                    "message": {"content": "Lorem."}}),
            }],
            checkpoint: None,
        }
    }

    /// A registry poll listing one live session.
    fn appeared() -> RegistryEvent {
        let entry = crate::registry::parse_snapshot(
            br#"[{"pid":1,"cwd":"/w","kind":"interactive","startedAt":1,"status":"busy"}]"#,
        )
        .expect("entry")
        .remove(0);
        RegistryEvent::Appeared { entry, at_ms: 1 }
    }

    fn caught_up(root: &Path) -> Batch {
        Batch {
            path: root.into(),
            events: vec![TailEvent::CaughtUp],
            checkpoint: None,
        }
    }

    /// Drives the real loop through caught-up and a queued live burst:
    /// every change signal it sends finds no session rollup-stale, and the
    /// burst still signals once its rollup ran (#114).
    #[test]
    fn the_loop_sends_no_change_signal_while_a_live_burst_leaves_a_rollup_stale() {
        let dir = temp("signal");
        let db = dir.join("strate.db");
        let (seen, signals) = unbounded();
        let on_change = move || {
            let db = Store::open_reader(&db).expect("reader");
            let stale: i64 = db
                .query_row(
                    "SELECT count(*) FROM meta WHERE key GLOB 'rollup_stale:*'",
                    [],
                    |r| r.get(0),
                )
                .expect("stale");
            let run_ms: Option<i64> = db
                .query_row(
                    "SELECT run_ms FROM sessions WHERE session_id = 's1'",
                    [],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            let _ = seen.send((stale, run_ms));
        };
        let ingest = ingest_in(dir.clone(), None, on_change);
        let (feed, batches) = unbounded();
        for batch in [
            caught_up(&dir),
            s1_batch(&dir, 0, "00:00"),
            s1_batch(&dir, 10, "00:30"),
            s1_batch(&dir, 20, "01:00"),
        ] {
            feed.send(batch).expect("queued");
        }
        let (stop, worker) = run_loop(ingest, &dir, batches);
        let mut observed = Vec::new();
        while observed
            .last()
            .is_none_or(|&(_, run_ms)| run_ms != Some(60_000))
        {
            observed.push(
                signals
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the burst signals once rolled up"),
            );
        }
        drop(stop);
        worker.join().expect("loop");
        assert!(
            observed.iter().all(|&(stale, _)| stale == 0),
            "a signal fired with a rollup stale: {observed:?}"
        );
    }

    /// The rollup backlog of a catch-up goes a slice at a time: a registry
    /// poll that comes while some sessions are rolled up and others still
    /// stale is stored before the rest are, and the engine reads live only
    /// once none is stale (#227).
    #[test]
    fn a_registry_poll_lands_between_the_rollups_of_a_catch_up() {
        let dir = temp("settle");
        let db = Store::open(dir.join("strate.db")).map(drop);
        db.expect("store");
        let reader = Store::open_reader(dir.join("strate.db")).expect("reader");
        let count =
            move |sql: &str| -> i64 { reader.query_row(sql, [], |r| r.get(0)).expect("count") };
        let (poll, registry) = unbounded();
        let (seen, signals) = unbounded();
        let progress = Arc::new(Progress::default());
        let status = progress.clone();
        let mut polled = false;
        let on_change = move || {
            let stale = count("SELECT count(*) FROM meta WHERE key GLOB 'rollup_stale:*'");
            let rolled = count("SELECT count(*) FROM sessions WHERE run_ms IS NOT NULL");
            let listed = count("SELECT count(*) FROM registry");
            if stale > 0 && rolled > 0 && !polled {
                polled = true;
                poll.send(appeared()).expect("polled");
            }
            let _ = seen.send((stale, listed, status.status()));
        };
        let mut ingest = ingest_in(dir.clone(), None, on_change);
        ingest.progress = progress;
        ingest.slice = Duration::ZERO;
        let (feed, batches) = unbounded();
        for n in 0..5 {
            feed.send(session_batch(&dir, &format!("s{n}"), 0, "00:00"))
                .expect("queued");
        }
        feed.send(caught_up(&dir)).expect("queued");
        let (stop, worker) = run_loop_with(ingest, &dir, batches, registry);
        let mut observed = Vec::new();
        while observed.last().is_none_or(|&(_, _, s)| s != Status::Live) {
            let signal = signals.recv_timeout(Duration::from_secs(10));
            observed.push(signal.expect("goes live"));
        }
        drop(stop);
        worker.join().expect("loop");
        assert!(
            observed
                .iter()
                .any(|&(stale, listed, _)| stale > 0 && listed == 1),
            "the poll waited for every rollup: {observed:?}"
        );
        assert!(
            observed
                .iter()
                .all(|&(stale, _, s)| s == Status::Indexing || stale == 0),
            "live with a rollup stale: {observed:?}"
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// An older build's store is re-read a slice at a time too: a registry
    /// poll is stored before every event is, and the engine reads live only
    /// once all are and no session is stale (#228).
    #[test]
    fn a_registry_poll_lands_before_an_older_store_is_all_re_read() {
        let dir = temp("re-read");
        let mut store = Store::open(dir.join("strate.db")).expect("store");
        for n in 0..5 {
            store
                .ingest(&session_batch(&dir, &format!("s{n}"), 0, "00:00"))
                .expect("stored");
        }
        drop(store);
        rusqlite::Connection::open(dir.join("strate.db"))
            .expect("db")
            .execute_batch(
                "UPDATE meta SET value = '0' WHERE key = 'rollup';
                 UPDATE events SET prompt = NULL;",
            )
            .expect("outdated");
        let reader = Store::open_reader(dir.join("strate.db")).expect("reader");
        let count =
            move |sql: &str| -> i64 { reader.query_row(sql, [], |r| r.get(0)).expect("count") };
        let (poll, registry) = unbounded();
        let (seen, signals) = unbounded();
        let progress = Arc::new(Progress::default());
        let status = progress.clone();
        let mut polled = false;
        let on_change = move || {
            let unread = count("SELECT count(*) FROM events WHERE prompt IS NULL");
            let stale = count("SELECT count(*) FROM meta WHERE key GLOB 'rollup_stale:*'");
            let listed = count("SELECT count(*) FROM registry");
            if !polled {
                polled = true;
                poll.send(appeared()).expect("polled");
            }
            let _ = seen.send((unread, stale, listed, status.status()));
        };
        let mut ingest = ingest_in(dir.clone(), None, on_change);
        ingest.progress = progress;
        ingest.slice = Duration::ZERO;
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        let (stop, worker) = run_loop_with(ingest, &dir, batches, registry);
        let mut observed: Vec<(i64, i64, i64, Status)> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while observed.last().is_none_or(|&(.., s)| s != Status::Live) {
            assert!(Instant::now() < deadline, "never live: {observed:?}");
            let signal = signals.recv_timeout(Duration::from_secs(10));
            observed.push(signal.expect("goes live"));
        }
        drop(stop);
        worker.join().expect("loop");
        assert!(
            observed
                .iter()
                .any(|&(unread, _, listed, _)| unread > 0 && listed == 1),
            "the poll waited for the re-read: {observed:?}"
        );
        assert!(
            observed
                .iter()
                .all(|&(unread, stale, _, s)| s == Status::Indexing || unread + stale == 0),
            "live with work owed: {observed:?}"
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// Settling that failed goes on in slices too: the failure's hold ends
    /// with one slice, not with all that is left at once (#228).
    #[test]
    fn a_failed_settling_goes_on_a_slice_at_a_time() {
        let mut ingest = ingest("settle-resumes", None);
        ingest.slice = Duration::ZERO;
        let root = ingest.root.clone();
        for sid in ["s1", "s2", "s3"] {
            ingest.batch(&session_batch(&root, sid, 0, "00:00"), false);
        }
        fail_s1_rollups(&root);
        ingest.batch(&caught_up(&root), false);
        assert_eq!(ingest.progress.status(), Status::Live, "live past it");
        heal_s1_rollups(&root);
        let reader = Store::open_reader(root.join("strate.db")).expect("reader");
        let rolled = || -> i64 {
            reader
                .query_row(
                    "SELECT count(*) FROM sessions WHERE run_ms IS NOT NULL",
                    [],
                    |r| r.get(0),
                )
                .expect("rolled")
        };
        assert_eq!(rolled(), 0);
        ingest.lift_hold(Instant::now() + HOLD_CAP);
        assert_eq!(rolled(), 1, "one slice");
        assert!(ingest.notify.take(Instant::now()), "the signal goes");
    }

    /// Settling that failed holds the signal until the last slice is done,
    /// then lets it go without waiting for the cap; a live batch's rollup
    /// that leaves work owed releases nothing. The first discovery is due
    /// once, not again when that settling ends (#244).
    #[test]
    fn a_failed_settling_holds_the_signal_until_its_last_slice_and_discovers_once() {
        let mut ingest = ingest("settle-holds", None);
        ingest.slice = Duration::ZERO;
        ingest.store.set_retry_after(Duration::ZERO);
        let root = ingest.root.clone();
        for sid in ["s1", "s2", "s3"] {
            ingest.batch(&session_batch(&root, sid, 0, "00:00"), false);
        }
        fail_s1_rollups(&root);
        assert!(!ingest.discovery.due, "not before it settles");
        ingest.batch(&caught_up(&root), false);
        assert_eq!(ingest.settling, Settling::Failed);
        assert!(ingest.discovery.due, "live: the first pass is due");
        ingest.discovery.due = false; // As the pass starting leaves it.
        heal_s1_rollups(&root);

        let now = Instant::now();
        ingest.batch(&s1_batch(&root, 10, "00:30"), false);
        assert_eq!(ingest.settling, Settling::Running, "s2 and s3 are left");
        assert!(!ingest.notify.take(now), "held with two stale");
        assert!(!ingest.settle(), "s3 is left");
        assert!(!ingest.notify.take(now), "held with one stale");
        assert!(ingest.settle(), "none is left");
        assert!(
            ingest.notify.take(now),
            "the signal goes, no cap waited for"
        );
        assert!(!ingest.discovery.due, "no second first pass");
    }

    /// Runs `ingest`'s real loop on its own thread over `batches`, with no
    /// other source. Dropping the sender stops it.
    fn run_loop<F: FnMut() + Send + 'static>(
        ingest: Ingest<F>,
        dir: &Path,
        batches: Receiver<Batch>,
    ) -> (Sender<()>, JoinHandle<()>) {
        run_loop_with(ingest, dir, batches, never())
    }

    /// [`run_loop`] with registry polls from `registry`.
    fn run_loop_with<F: FnMut() + Send + 'static>(
        ingest: Ingest<F>,
        dir: &Path,
        batches: Receiver<Batch>,
        registry: Receiver<RegistryEvent>,
    ) -> (Sender<()>, JoinHandle<()>) {
        let (tailer, _tailed) =
            Tailer::start(dir, Default::default(), TailOptions::default()).expect("tailer");
        let (stop, stop_rx) = bounded(0);
        let (_request, refresh) = unbounded();
        let sources = Sources {
            tailer,
            poller: None,
            receiver: None,
            rebind: None,
            batches,
            registry,
            hooks: never(),
            refresh,
            fetched: never(),
            cloud: never(),
            _cloud_alive: None,
            stop: stop_rx,
        };
        (stop, thread::spawn(move || ingest.run(sources)))
    }

    /// Drives the real loop through a live burst kept queued for longer
    /// than several hold caps: each cap rolls up what is stale and signals,
    /// and the burst holds again, so the signals come one cap apart and none
    /// finds a rollup stale (#146).
    #[test]
    fn a_burst_longer_than_the_hold_cap_signals_once_per_cap() {
        const CAP: Duration = Duration::from_millis(200);
        let dir = temp("cap");
        let db = dir.join("strate.db");
        let (seen, signals) = unbounded();
        let on_change = move || {
            let db = Store::open_reader(&db).expect("reader");
            let stale: i64 = db
                .query_row(
                    "SELECT count(*) FROM meta WHERE key GLOB 'rollup_stale:*'",
                    [],
                    |r| r.get(0),
                )
                .expect("stale");
            let _ = seen.send((Instant::now(), stale));
        };
        let mut ingest = ingest_in(dir.clone(), None, on_change);
        ingest.hold_cap = CAP;
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        // Keeps the burst queued until told to stop (or for 15 s at most).
        let feeding = Arc::new(AtomicBool::new(true));
        let feeder = {
            let (feeding, dir) = (feeding.clone(), dir.clone());
            let end = Instant::now() + Duration::from_secs(15);
            let mut offset = 0;
            let mut top_up = move || {
                while feed.len() < 64 {
                    feed.send(s1_batch(&dir, offset, "00:00")).expect("queued");
                    offset += 10;
                }
            };
            top_up();
            thread::spawn(move || {
                while feeding.load(Ordering::Acquire) && Instant::now() < end {
                    top_up();
                    thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let (stop, worker) = run_loop(ingest, &dir, batches);
        let mut observed = vec![
            signals
                .recv_timeout(Duration::from_secs(10))
                .expect("caught-up signals"),
        ];
        while observed.len() < 4 {
            observed.push(
                signals
                    .recv_timeout(Duration::from_secs(5))
                    .expect("a held burst signals at each cap"),
            );
        }
        feeding.store(false, Ordering::Release);
        feeder.join().expect("feeder");
        drop(stop);
        worker.join().expect("loop");
        assert!(
            observed.iter().all(|&(_, stale)| stale == 0),
            "a signal fired with a rollup stale: {observed:?}"
        );
        for pair in observed.windows(2) {
            let gap = pair[1].0 - pair[0].0;
            assert!(gap >= CAP, "the burst held again for a cap: {gap:?}");
        }
    }

    /// Drives the real loop with a debounce far above the hold cap: the
    /// capped release signals anyway, at the cap and not at a later one
    /// (#180).
    #[test]
    fn a_debounce_above_the_cap_does_not_delay_the_capped_signal() {
        const CAP: Duration = Duration::from_millis(200);
        let dir = temp("cap-debounce");
        let (seen, signals) = unbounded();
        let mut ingest = ingest_in(dir.clone(), None, move || {
            let _ = seen.send(Instant::now());
        });
        ingest.hold_cap = CAP;
        ingest.notify = Throttle::new(Duration::from_secs(3600));
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        let feeding = Arc::new(AtomicBool::new(true));
        let feeder = {
            let (feeding, dir) = (feeding.clone(), dir.clone());
            let end = Instant::now() + Duration::from_secs(15);
            let mut offset = 0;
            let mut top_up = move || {
                while feed.len() < 64 {
                    feed.send(s1_batch(&dir, offset, "00:00")).expect("queued");
                    offset += 10;
                }
            };
            top_up();
            thread::spawn(move || {
                while feeding.load(Ordering::Acquire) && Instant::now() < end {
                    top_up();
                    thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let (stop, worker) = run_loop(ingest, &dir, batches);
        let first = signals
            .recv_timeout(Duration::from_secs(10))
            .expect("caught-up signals");
        let capped = signals.recv_timeout(Duration::from_secs(5));
        feeding.store(false, Ordering::Release);
        feeder.join().expect("feeder");
        drop(stop);
        worker.join().expect("loop");
        let capped = capped.expect("the capped release signals despite the debounce");
        assert!(capped - first >= CAP, "held until the cap");
    }

    /// Writes a trigger into the store at `root` that rolls back the whole
    /// transaction of any rollup of `s1`, so `Store::roll_up` fails.
    fn fail_s1_rollups(root: &Path) {
        fail_s1_rollups_with(root, "ROLLBACK");
    }

    /// Makes every rollup of `s1` in the store at `root` fail: `raise` is
    /// `ABORT` (only s1's rollup fails) or `ROLLBACK` (the whole transaction).
    fn fail_s1_rollups_with(root: &Path, raise: &str) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch(&format!(
                "CREATE TRIGGER fail_s1 BEFORE UPDATE OF run_ms ON sessions
                 WHEN NEW.session_id = 's1'
                 BEGIN SELECT RAISE({raise}, 'lorem'); END;"
            ))
            .expect("trigger");
    }

    fn heal_s1_rollups(root: &Path) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch("DROP TRIGGER fail_s1")
            .expect("heal");
    }

    /// What a change signal finds in the store at `db`.
    #[derive(Debug)]
    struct Seen {
        at: Instant,
        s1_stale: bool,
        s1_run_ms: Option<i64>,
        s2_events: i64,
    }

    fn seen(db: &Path) -> Seen {
        let db = Store::open_reader(db).expect("reader");
        let one = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).expect(sql) };
        Seen {
            at: Instant::now(),
            s1_stale: one("SELECT count(*) FROM meta WHERE key = 'rollup_stale:s1'") == 1,
            s1_run_ms: db
                .query_row(
                    "SELECT run_ms FROM sessions WHERE session_id = 's1'",
                    [],
                    |r| r.get(0),
                )
                .expect("s1"),
            s2_events: one("SELECT count(*) FROM events WHERE session_id = 's2'"),
        }
    }

    /// The real loop over a store with s1 left stale and every rollup of it
    /// failing on its own, its retries `first` apart at first; the loop's
    /// caught-up rollup has failed it once, then it was healed, so any retry
    /// from here rolls it up. Returns the batch feed, the signals, the
    /// loop's stop and thread, and when it started.
    fn failed_s1_loop(name: &str, first: Duration) -> FailedLoop {
        let dir = temp(name);
        let db = dir.join("strate.db");
        let (tell, signals) = unbounded();
        let mut ingest = ingest_in(dir.clone(), None, move || {
            let _ = tell.send(seen(&db));
        });
        ingest.store.set_retry_after(first);
        ingest
            .store
            .ingest_deferred(&s1_batch(&dir, 0, "00:00"))
            .expect("s1 left stale");
        fail_s1_rollups_with(&dir, "ABORT");
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        let started = Instant::now();
        let (stop, worker) = run_loop(ingest, &dir, batches);
        let caught_up = signals
            .recv_timeout(Duration::from_secs(10))
            .expect("caught-up signals");
        assert!(caught_up.s1_stale, "s1's caught-up rollup failed");
        heal_s1_rollups(&dir);
        FailedLoop {
            dir,
            feed,
            signals,
            stop,
            worker,
            started,
        }
    }

    struct FailedLoop {
        dir: PathBuf,
        feed: Sender<Batch>,
        signals: Receiver<Seen>,
        stop: Sender<()>,
        worker: JoinHandle<()>,
        started: Instant,
    }

    impl FailedLoop {
        /// The signals up to and including the first `until` accepts.
        fn signals_until(&self, until: impl Fn(&Seen) -> bool) -> Vec<Seen> {
            let mut observed = Vec::new();
            while observed.last().is_none_or(|s| !until(s)) {
                observed.push(
                    self.signals
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap_or_else(|_| panic!("no such signal; saw {observed:?}")),
                );
            }
            observed
        }

        fn stop(self) {
            drop(self.stop);
            self.worker.join().expect("loop");
        }
    }

    /// Drives the real loop: a session whose rollup failed is not retried
    /// with every live batch of another session while it waits out its
    /// backoff, and is retried with its own next records (#173).
    #[test]
    fn a_failed_rollup_is_not_retried_with_every_live_batch() {
        let run = failed_s1_loop("retry-batches", Duration::from_secs(3600));
        for n in 1..=3 {
            run.feed
                .send(session_batch(&run.dir, "s2", n as u64 * 10, "00:00"))
                .expect("queued");
            let observed = run.signals_until(|s| s.s2_events == n);
            assert!(
                observed.iter().all(|s| s.s1_stale),
                "s2's batch {n} retried s1: {observed:?}"
            );
        }
        run.feed
            .send(s1_batch(&run.dir, 10, "00:30"))
            .expect("queued");
        let observed = run.signals_until(|s| !s.s1_stale);
        assert_eq!(
            observed.last().and_then(|s| s.s1_run_ms),
            Some(30_000),
            "its own records retried it"
        );
        run.stop();
    }

    /// Drives the real loop: once its backoff runs out, a failed session is
    /// retried with the next live batch of any session, and not before
    /// (#173). Only a lower bound on time is asserted, so a slow runner can
    /// not fail it.
    #[test]
    fn a_failed_rollup_is_retried_once_its_backoff_runs_out() {
        const FIRST: Duration = Duration::from_millis(300);
        let run = failed_s1_loop("retry-backoff", FIRST);
        // s2 batches, one at a time, until told to stop (or for 15 s at most).
        let feeding = Arc::new(AtomicBool::new(true));
        let feeder = {
            let (feeding, feed, dir) = (feeding.clone(), run.feed.clone(), run.dir.clone());
            let end = Instant::now() + Duration::from_secs(15);
            thread::spawn(move || {
                let mut offset = 0;
                while feeding.load(Ordering::Acquire) && Instant::now() < end {
                    if feed.is_empty() {
                        offset += 10;
                        feed.send(session_batch(&dir, "s2", offset, "00:00"))
                            .expect("queued");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let observed = run.signals_until(|s| !s.s1_stale);
        feeding.store(false, Ordering::Release);
        feeder.join().expect("feeder");
        let retried = observed.last().expect("the retry's signal");
        assert_eq!(retried.s1_run_ms, Some(0), "rolled up");
        assert!(
            retried.at - run.started >= FIRST,
            "retried before its backoff ran out: {:?}",
            retried.at - run.started
        );
        run.stop();
    }

    /// A failed caught-up rollup, and a live batch's failed rollup, keep
    /// the signal held instead of claiming the stale session fresh; the
    /// next live batch that rolls it up lets it go (#146). With no backoff,
    /// so each roll-up here retries s1; with one, the live rollup would
    /// skip the s1 that just failed (#173).
    #[test]
    fn a_failed_rollup_keeps_the_signal_held_until_one_succeeds() {
        let mut ingest = ingest("rollup-fails", None);
        ingest.store.set_retry_after(Duration::ZERO);
        let root = ingest.root.clone();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        fail_s1_rollups(&root);
        ingest.batch(&caught_up(&root), false);
        let now = Instant::now();
        assert_eq!(ingest.notify.wait(now), None, "s1 is still stale");
        assert!(!ingest.notify.take(now));
        ingest.batch(&s1_batch(&root, 10, "00:30"), false);
        assert!(!ingest.notify.take(now), "its rollup failed too");

        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch("DROP TRIGGER fail_s1")
            .expect("heal");
        ingest.batch(&s1_batch(&root, 20, "01:00"), false);
        assert!(ingest.notify.take(now), "rolled up: the signal goes");
    }

    /// A hold the cap ends lets the signal go even when its rollup fails
    /// again: the cap bounds the hold (#146).
    #[test]
    fn the_cap_ends_a_hold_whose_rollup_keeps_failing() {
        let mut ingest = ingest("cap-fails", None);
        let root = ingest.root.clone();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        fail_s1_rollups(&root);
        ingest.batch(&caught_up(&root), false);
        let held = Instant::now();
        ingest.lift_hold(held);
        assert!(!ingest.notify.take(held), "not a cap old yet");
        let capped = held + HOLD_CAP;
        ingest.lift_hold(capped);
        assert!(ingest.notify.take(capped), "the cap lets it go");
    }

    /// With nothing else to wake it, the real loop wakes for the cap: a
    /// failed caught-up rollup holds the signal, and with no batch after it
    /// the signal still goes one cap later (#146).
    #[test]
    fn the_loop_wakes_for_the_cap_with_nothing_else_pending() {
        const CAP: Duration = Duration::from_millis(200);
        let dir = temp("cap-wake");
        let (seen, signals) = unbounded();
        let mut ingest = ingest_in(dir.clone(), None, move || {
            let _ = seen.send(Instant::now());
        });
        ingest.hold_cap = CAP;
        ingest
            .store
            .ingest_deferred(&s1_batch(&dir, 0, "00:00"))
            .expect("s1 left stale");
        fail_s1_rollups(&dir);
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        let started = Instant::now();
        let (stop, worker) = run_loop(ingest, &dir, batches);
        let signalled = signals
            .recv_timeout(CAP + Duration::from_secs(2))
            .expect("the cap wakes the loop and signals");
        drop(stop);
        worker.join().expect("loop");
        assert!(
            signalled - started >= CAP,
            "held until the cap: {:?}",
            signalled - started
        );
    }

    /// Drives the real loop: a live batch whose rollup rolls back the whole
    /// transaction is still stored, its session left stale for a retry, so
    /// nothing the tailer has moved past is lost (#185). The failed rollup
    /// holds the signal until the cap, as a failed caught-up one does.
    #[test]
    fn a_live_batch_is_stored_when_its_rollup_rolls_back_the_transaction() {
        const CAP: Duration = Duration::from_millis(200);
        let dir = temp("rollback-batch");
        let (tell, signals) = unbounded();
        let mut ingest = ingest_in(dir.clone(), None, move || {
            let _ = tell.send(Instant::now());
        });
        ingest.hold_cap = CAP;
        fail_s1_rollups(&dir);
        let (feed, batches) = unbounded();
        feed.send(caught_up(&dir)).expect("queued");
        let (stop, worker) = run_loop(ingest, &dir, batches);
        signals
            .recv_timeout(Duration::from_secs(10))
            .expect("caught-up signals");
        let sent = Instant::now();
        feed.send(s1_batch(&dir, 0, "00:00")).expect("queued");
        // Only the s1 batch can mark a change from here, so a signal means
        // the loop has handled it; with none, the store says why.
        let signalled = signals.recv_timeout(Duration::from_secs(10)).ok();
        drop(stop);
        worker.join().expect("loop");
        let db = Store::open_reader(dir.join("strate.db")).expect("reader");
        let one = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).expect(sql) };
        assert_eq!(
            one("SELECT count(*) FROM events WHERE session_id = 's1'"),
            1,
            "the live batch is stored"
        );
        assert_eq!(
            one("SELECT count(*) FROM meta WHERE key = 'rollup_stale:s1'"),
            1,
            "its rollup is owed"
        );
        let signalled = signalled.expect("the cap lets the held signal go");
        assert!(
            signalled - sent >= CAP,
            "held until the cap: {:?}",
            signalled - sent
        );
    }

    /// Makes every insert of the event `uuid` into the store at `root` fail,
    /// failing the batch's whole transaction, until [`heal_inserts`].
    fn fail_inserts_of(root: &Path, uuid: &str) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch(&format!(
                "CREATE TRIGGER fail_insert BEFORE INSERT ON events
                 WHEN NEW.uuid = '{uuid}'
                 BEGIN SELECT RAISE(ABORT, 'lorem'); END;"
            ))
            .expect("trigger");
    }

    fn heal_inserts(root: &Path) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch("DROP TRIGGER fail_insert")
            .expect("heal");
    }

    /// s1's stored event uuids, in insert order.
    fn s1_uuids(db: &Path) -> Vec<String> {
        let db = Store::open_reader(db).expect("reader");
        let mut stmt = db
            .prepare("SELECT uuid FROM events WHERE session_id = 's1' ORDER BY id")
            .expect("query");
        stmt.query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("uuids")
    }

    /// Drives the real loop: a live batch whose insert fails is kept and
    /// tried again, and the tailer's next batch waits behind it, so once
    /// the store takes it the batch is stored, in its file's order (#192).
    #[test]
    fn a_live_batch_whose_insert_fails_is_stored_on_a_retry() {
        const GUARD: Duration = Duration::from_secs(10);
        let dir = temp("insert-retry");
        let db = dir.join("strate.db");
        let (tell, signals) = unbounded();
        let ingest = ingest_in(dir.clone(), None, {
            let db = db.clone();
            move || {
                let _ = tell.send(s1_uuids(&db));
            }
        });
        fail_inserts_of(&dir, "s1-u0");
        // Unbuffered, so a send returns once the loop has taken the batch.
        let (feed, batches) = bounded(0);
        let (stop, worker) = run_loop(ingest, &dir, batches);
        feed.send_timeout(caught_up(&dir), GUARD).expect("taken");
        signals.recv_timeout(GUARD).expect("caught-up signals");
        feed.send_timeout(s1_batch(&dir, 0, "00:00"), GUARD)
            .expect("taken");
        // Taken at once unless the loop holds the tailer back.
        let next = feed.send_timeout(s1_batch(&dir, 10, "00:30"), Duration::from_millis(300));
        let waited = next.is_err();
        heal_inserts(&dir);
        if let Err(next) = next {
            feed.send_timeout(next.into_inner(), GUARD)
                .expect("taken once the failed batch is stored");
        }
        let mut observed = Vec::new();
        while observed
            .last()
            .is_none_or(|uuids: &Vec<String>| !uuids.contains(&"s1-u10".to_string()))
        {
            observed.push(
                signals
                    .recv_timeout(GUARD)
                    .unwrap_or_else(|_| panic!("the next batch is stored; saw {observed:?}")),
            );
        }
        drop(stop);
        worker.join().expect("loop");
        assert_eq!(
            s1_uuids(&db),
            ["s1-u0", "s1-u10"],
            "the failed batch is stored on a retry, before the next one"
        );
        assert!(waited, "the next batch waited behind the failed one");
    }

    /// Drives the real loop: a live burst holds the signal, and its next
    /// batch's insert fails and keeps failing; the cap still lets the
    /// signal go, with the stored batch rolled up (#146, #192).
    #[test]
    fn a_hold_ends_at_the_cap_while_a_failed_insert_waits() {
        const CAP: Duration = Duration::from_millis(200);
        let dir = temp("insert-cap");
        let (tell, signals) = unbounded();
        let mut ingest = ingest_in(dir.clone(), None, {
            let db = dir.join("strate.db");
            move || {
                let db = Store::open_reader(&db).expect("reader");
                let s2_stale: i64 = db
                    .query_row(
                        "SELECT count(*) FROM meta WHERE key = 'rollup_stale:s2'",
                        [],
                        |r| r.get(0),
                    )
                    .expect("stale");
                let _ = tell.send((Instant::now(), s2_stale));
            }
        });
        ingest.hold_cap = CAP;
        fail_inserts_of(&dir, "s1-u0");
        let (feed, batches) = unbounded();
        // Queued together, so the s2 batch holds for the s1 one behind it.
        for batch in [
            caught_up(&dir),
            session_batch(&dir, "s2", 0, "00:00"),
            s1_batch(&dir, 0, "00:00"),
        ] {
            feed.send(batch).expect("queued");
        }
        let sent = Instant::now();
        let (stop, worker) = run_loop(ingest, &dir, batches);
        signals
            .recv_timeout(Duration::from_secs(10))
            .expect("caught-up signals");
        let (signalled, s2_stale) = signals
            .recv_timeout(Duration::from_secs(10))
            .expect("the cap lets the held signal go");
        drop(stop);
        worker.join().expect("loop");
        assert_eq!(
            s1_uuids(&dir.join("strate.db")),
            Vec::<String>::new(),
            "s1 still fails"
        );
        assert_eq!(s2_stale, 0, "the cap rolled up the stored batch");
        assert!(
            signalled - sent >= CAP,
            "held until the cap: {:?}",
            signalled - sent
        );
    }

    /// A batch whose insert keeps failing is retried on a backoff that
    /// doubles up to its max, and is dropped only once it has failed for
    /// the give-up; the next batch is then stored (#192).
    #[test]
    fn a_batch_whose_insert_keeps_failing_is_dropped_after_the_give_up() {
        let mut ingest = ingest("give-up", None);
        let root = ingest.root.clone();
        let db = root.join("strate.db");
        fail_inserts_of(&root, "s1-u0");
        let before = Instant::now();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        let after = Instant::now();
        assert!(!ingest.notify.dirty, "nothing stored");
        let kept = ingest.unstored.as_ref().expect("kept");
        assert!(kept.at >= before + INSERT_RETRY && kept.at <= after + INSERT_RETRY);
        // It first failed at or after `before`, so it is kept until then.
        let mut now = kept.at;
        let mut waits = Vec::new();
        while now < before + INSERT_GIVE_UP {
            ingest.retry_insert(now, false);
            let kept = ingest.unstored.as_ref().expect("kept until the give-up");
            assert_eq!(kept.at, now + kept.after);
            waits.push(kept.after.as_secs());
            now = kept.at;
        }
        assert_eq!(waits[..5], [2, 4, 8, 16, 30]);
        assert!(waits[5..].iter().all(|&w| w == 30), "{waits:?}");
        ingest.retry_insert(after + INSERT_GIVE_UP, false);
        assert!(ingest.unstored.is_none(), "dropped");
        assert!(s1_uuids(&db).is_empty());
        ingest.batch(&s1_batch(&root, 10, "00:30"), false);
        assert_eq!(s1_uuids(&db), ["s1-u10"], "the next batch goes on");
        assert!(ingest.notify.dirty);
    }

    /// A mark from another source mid-burst waits for the burst's rollup
    /// too; with nothing deferred it is due at once (#114).
    #[test]
    fn a_mark_from_another_source_mid_burst_waits_for_the_rollup() {
        let mut ingest = ingest("held", None);
        let root = ingest.root.clone();
        ingest.batch(&caught_up(&root), false);
        let now = Instant::now();
        assert!(ingest.notify.take(now), "caught-up signals at once");
        ingest.fetched(&[]);
        assert!(ingest.notify.take(now), "nothing deferred: due at once");

        ingest.batch(&s1_batch(&root, 0, "00:00"), true);
        ingest.fetched(&[]);
        assert_eq!(ingest.notify.wait(now), None, "held while a burst is out");
        assert!(!ingest.notify.take(now));
        ingest.batch(&s1_batch(&root, 10, "00:30"), false);
        assert_eq!(ingest.notify.wait(now), Some(Duration::ZERO));
        assert!(
            ingest.notify.take(now),
            "the burst's last batch releases it"
        );
    }

    fn waiter(ingest: &mut Ingest<impl FnMut()>) -> Receiver<()> {
        let (waiter, done) = bounded(1);
        ingest.waiters.push(waiter);
        done
    }

    /// While indexing, a batch leaves its session's rollup to caught-up; a
    /// live burst rolls up at its last batch, before the change signal
    /// (#114).
    #[test]
    fn a_catch_up_rolls_up_at_caught_up_and_a_live_burst_at_its_last_batch() {
        let mut ingest = ingest("rollups", None);
        let root = ingest.root.clone();
        let db = Store::open_reader(root.join("strate.db")).expect("reader");
        let run_ms = || -> Option<i64> {
            db.query_row(
                "SELECT run_ms FROM sessions WHERE session_id = 's1'",
                [],
                |r| r.get(0),
            )
            .expect("s1")
        };
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        ingest.batch(&s1_batch(&root, 10, "00:30"), false);
        assert_eq!(run_ms(), None, "indexing leaves the rollup to caught-up");
        ingest.batch(&caught_up(&root), false);
        assert_eq!(run_ms(), Some(30_000), "rolled up at caught-up");
        ingest.batch(&s1_batch(&root, 20, "01:00"), true);
        assert_eq!(run_ms(), Some(30_000), "mid-burst: more batches queued");
        ingest.batch(&s1_batch(&root, 30, "01:30"), false);
        assert_eq!(run_ms(), Some(90_000), "the burst's last batch rolls up");
    }

    #[test]
    fn a_request_is_done_at_once_when_no_fetch_runs_for_it() {
        let mut off = ingest("off", None);
        let done = waiter(&mut off);
        off.refresh();
        assert_eq!(done.try_recv(), Ok(()), "GitHub off");

        let (jobs, queue) = bounded(1);
        let mut empty = ingest("empty", Some(jobs));
        let done = waiter(&mut empty);
        empty.refresh();
        assert_eq!(done.try_recv(), Ok(()), "no repos to fetch");
        assert!(queue.is_empty(), "nothing fetched");
        assert!(!empty.fetching);
    }

    #[test]
    fn waiters_are_told_once_the_fetch_chain_covering_them_is_stored() {
        let (jobs, _queue) = bounded(1);
        let mut ingest = ingest("chain", Some(jobs));
        ingest.fetching = true;
        let first = waiter(&mut ingest);
        ingest.refresh();
        assert!(
            ingest.pending,
            "a request during a fetch runs one more after it"
        );
        let second = waiter(&mut ingest);
        ingest.refresh();
        assert!(first.try_recv().is_err() && second.try_recv().is_err());

        // The trailing fetch has no repos here, so the chain ends with this one.
        ingest.fetched(&[]);
        assert_eq!((first.try_recv(), second.try_recv()), (Ok(()), Ok(())));
        assert!(!ingest.pending && !ingest.fetching);

        ingest.fetching = true;
        let third = waiter(&mut ingest);
        ingest.fetched(&[]);
        assert_eq!(third.try_recv(), Ok(()), "no trailing fetch due");
    }

    #[test]
    fn waiters_are_told_when_the_fetch_thread_ends() {
        let (jobs, _queue) = bounded(1);
        let mut ingest = ingest("gone", Some(jobs));
        ingest.fetching = true;
        ingest.pending = true;
        let done = waiter(&mut ingest);
        let (gave_up, _) = bounded(1);
        ingest.waiters.push(gave_up);
        ingest.fetcher_gone();
        assert_eq!(done.try_recv(), Ok(()));
        assert!(ingest.fetcher.is_none() && !ingest.pending);
    }

    #[test]
    fn a_request_after_the_engine_stopped_never_hangs() {
        let (request, refresh) = unbounded();
        let refresher = Refresher(request);
        drop(refresh);
        assert!(
            refresher.request().recv().is_err(),
            "disconnected, not blocked"
        );
        refresher.refresh();

        let (request, refresh) = unbounded::<Waiter>();
        let refresher = Refresher(request);
        let done = refresher.request();
        drop(refresh);
        assert!(
            done.recv().is_err(),
            "a queued request dies with the engine"
        );
    }

    /// Each engine keeps its own scanner, so one discovering another root
    /// costs the other's next pass nothing (#137).
    #[test]
    fn each_engine_discovers_with_its_own_scanner() {
        let [mut a, mut b] = ["scanner-a", "scanner-b"].map(|name| {
            let dir = temp(name);
            let transcript = dir.join("projects/-work-x/s1.jsonl");
            std::fs::create_dir_all(transcript.parent().expect("parent")).expect("dirs");
            std::fs::write(&transcript, "{\"type\":\"user\"}\n").expect("write");
            ingest_in(dir, None, || {})
        });
        let now = Instant::now();
        let pass = |ingest: &mut Ingest<_>| {
            ingest.discover(now);
            let scan = ingest.discovery.scanning.clone().expect("a pass runs");
            ingest.discovered(Some(scan.recv().expect("the pass ends")));
        };
        pass(&mut a);
        let read = a.discovery.scanner.bytes_read();
        assert!(read > 0, "a first pass reads the transcript");
        pass(&mut b);
        pass(&mut a);
        assert_eq!(a.discovery.scanner.bytes_read(), read, "nothing changed");
        let dirs = [a.root.clone(), b.root.clone()];
        drop((a, b));
        for dir in dirs {
            std::fs::remove_dir_all(dir).expect("cleanup");
        }
    }

    #[test]
    fn discovery_retries_an_unlinked_subagent_a_few_times_only() {
        let t0 = Instant::now();
        let mut discovery = Discovery::new(Duration::from_secs(2));
        let sub = Path::new("/cfg/projects/p/s1/subagents/agent-a1.jsonl");
        discovery.saw(Path::new("/cfg/projects/p/s1.jsonl"));
        assert_eq!(discovery.wait(t0), None, "a session transcript never asks");

        for _ in 0..DISCOVERY_TRIES {
            discovery.saw(sub);
            assert_eq!(discovery.wait(t0), Some(Duration::ZERO));
            discovery.due = false;
        }
        discovery.saw(sub);
        assert_eq!(discovery.wait(t0), None, "given up");

        // In a session with no unlinked worker it could have dispatched.
        let linked = Path::new("/cfg/projects/p/s2/subagents/agent-a2.jsonl");
        discovery.linked.insert(linked.to_path_buf());
        discovery.saw(linked);
        assert_eq!(discovery.wait(t0), None, "already linked");

        discovery.due = true;
        discovery.last = Some(t0);
        assert_eq!(
            discovery.wait(t0 + Duration::from_millis(500)),
            Some(Duration::from_millis(1500))
        );
    }

    /// Whether a batch for `path` makes a pass due; takes the request.
    fn asks_for_a_pass(discovery: &mut Discovery, path: &str) -> bool {
        discovery.saw(Path::new(path));
        std::mem::take(&mut discovery.due)
    }

    #[test]
    fn a_dispatchers_batch_retries_its_sessions_unlinked_subagents_a_few_times_only() {
        let mut discovery = Discovery::new(Duration::ZERO);
        let main = "/cfg/projects/p/s1.jsonl";
        let worker = "/cfg/projects/p/s1/subagents/agent-a1.jsonl";
        let sibling = "/cfg/projects/p/s1/subagents/agent-a2.jsonl";
        discovery.linked.insert(sibling.into());
        assert!(!asks_for_a_pass(&mut discovery, main), "no worker yet");
        assert!(asks_for_a_pass(&mut discovery, worker));

        let other = "/cfg/projects/p/s2.jsonl";
        assert!(!asks_for_a_pass(&mut discovery, other), "another session");
        for dispatcher in [main, sibling] {
            for _ in 0..DISCOVERY_TRIES {
                assert!(asks_for_a_pass(&mut discovery, dispatcher), "{dispatcher}");
            }
            assert!(!asks_for_a_pass(&mut discovery, dispatcher), "given up");
        }

        discovery.linked.insert(worker.into());
        discovery.tries.remove(Path::new(main));
        assert!(!asks_for_a_pass(&mut discovery, main), "all linked");
    }

    /// Some subagents are never linked, so the tries they used up must not
    /// count against a later one.
    #[test]
    fn a_new_subagent_gives_its_dispatchers_their_tries_again() {
        let mut discovery = Discovery::new(Duration::ZERO);
        let main = "/cfg/projects/p/s1.jsonl";
        let sibling = "/cfg/projects/p/s1/subagents/agent-a2.jsonl";
        discovery.linked.insert(sibling.into());
        assert!(asks_for_a_pass(
            &mut discovery,
            "/cfg/projects/p/s1/subagents/agent-a1.jsonl"
        ));
        for dispatcher in [main, sibling] {
            while asks_for_a_pass(&mut discovery, dispatcher) {}
        }

        let new = "/cfg/projects/p/s1/subagents/agent-a3.jsonl";
        assert!(asks_for_a_pass(&mut discovery, new));
        for dispatcher in [main, sibling] {
            assert!(asks_for_a_pass(&mut discovery, dispatcher), "{dispatcher}");
        }
        // More of a worker already seen renews nothing.
        for dispatcher in [main, sibling] {
            while asks_for_a_pass(&mut discovery, dispatcher) {}
        }
        while asks_for_a_pass(&mut discovery, new) {}
        assert!(!asks_for_a_pass(&mut discovery, main));
        assert!(!asks_for_a_pass(&mut discovery, sibling));
    }

    /// 2026-10-03T10:00:00Z in unix ms, when [`s1_batch`]'s records start.
    const TEN: i64 = 1_791_021_600_000;

    /// s1 asking for permission to use `tool`, at `received_ms`.
    fn asks(tool: &str, received_ms: i64) -> Hook {
        Hook {
            received_ms,
            event: HookEvent::PermissionRequest {
                session_id: "s1".into(),
                agent_id: None,
                tool_name: Some(tool.into()),
            },
        }
    }

    /// The tool each open wait names.
    fn waits(root: &Path) -> Vec<Option<String>> {
        let db = Store::open_reader(root.join("strate.db")).expect("reader");
        let waits = crate::store::views::needs_you(&db).expect("waits");
        waits.into_iter().map(|w| w.waiting_for).collect()
    }

    fn failing(ingest: &mut Ingest<impl FnMut()>) -> bool {
        ingest.publish();
        ingest.progress.health().registry_error.is_some()
    }

    /// Polls that came while the store was busy are read together: the last
    /// one says how the registry is (#273).
    #[test]
    fn the_last_of_several_polls_says_whether_the_registry_is_read() {
        let mut ingest = ingest("last-poll", None);
        let good = || RegistryEvent::Polled { vouched_ms: None };
        let bad = || registry_error("exit 1");
        ingest.registry(&[bad(), bad(), good()]);
        assert!(!failing(&mut ingest), "good at last");
        ingest.registry(&[good(), bad(), bad()]);
        assert!(failing(&mut ingest), "bad at last");
        ingest.registry(&[good()]);
        assert!(!failing(&mut ingest), "good again");
    }

    /// A request the store refused is stored before the record that answers
    /// it, so it does not stand as a wait for good (#273).
    #[test]
    fn a_refused_request_is_stored_before_the_batch_that_answers_it() {
        let mut ingest = ingest("order-batch", None);
        let root = ingest.root.clone();
        ingest.batch(&caught_up(&root), false);
        ingest.store.pragma("query_only", 1);
        ingest.hook(&asks("Lorem", TEN - 1_000));
        ingest.store.pragma("query_only", 0);
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        assert_eq!(s1_uuids(&root.join("strate.db")), ["s1-u0"], "at once");
        ingest.retry(Instant::now() + INSERT_RETRY_MAX, false);
        assert_eq!(waits(&root), []);
        assert!(ingest.owed.is_empty() && ingest.again.is_none());
    }

    /// A batch that comes while writes are owed waits behind them, and is
    /// stored with them at the first good try, after them.
    #[test]
    fn a_batch_waits_behind_the_writes_owed() {
        let mut ingest = ingest("order-retry", None);
        let root = ingest.root.clone();
        let db = root.join("strate.db");
        ingest.batch(&caught_up(&root), false);
        ingest.store.pragma("query_only", 1);
        ingest.hook(&asks("Lorem", TEN - 1_000));
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        assert!(ingest.unstored.is_some() && ingest.owed.len() == 1);
        // Long enough to give up on a batch that fails on its own.
        let later = Instant::now() + INSERT_GIVE_UP * 2;
        ingest.retry(later, false);
        assert!(ingest.unstored.is_some() && ingest.owed.len() == 1);

        ingest.store.pragma("query_only", 0);
        fail_inserts_of(&root, "s1-u0");
        ingest.retry(later + INSERT_RETRY_MAX, false);
        assert!(ingest.owed.is_empty(), "the request is stored");
        assert_eq!(waits(&root), [Some("Lorem".into())]);
        assert!(
            ingest.unstored.is_some(),
            "its own failing counts from here"
        );
        heal_inserts(&root);
        ingest.retry(later + INSERT_RETRY_MAX * 2, false);
        assert_eq!(s1_uuids(&db), ["s1-u0"]);
        assert_eq!(waits(&root), []);
    }

    /// A store that takes only some of what is owed stores up to the first
    /// it refuses; that and all after it keep their order.
    #[test]
    fn a_partly_refused_try_keeps_the_rest_in_order() {
        let mut ingest = ingest("order-partly", None);
        let root = ingest.root.clone();
        let db = root.join("strate.db");
        ingest.batch(&caught_up(&root), false);
        ingest.store.pragma("query_only", 1);
        ingest.registry(&[appeared(), RegistryEvent::Polled { vouched_ms: None }]);
        ingest.hook(&asks(&"Lorem ".repeat(200_000), TEN - 3_000));
        ingest.write(Write::Links(Graph::default()));
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);

        ingest.store.pragma("query_only", 0);
        let pages: i64 = Store::open_reader(&db)
            .and_then(|db| db.query_row("PRAGMA page_count", [], |r| r.get(0)))
            .expect("pages");
        ingest.store.pragma("max_page_count", pages + 20);
        let now = Instant::now() + INSERT_RETRY_MAX;
        ingest.retry(now, false);
        ingest.publish();
        let health = ingest.progress.health();
        assert!(health.listed, "the poll before it is stored");
        assert_eq!(health.writes[&Part::Hooks].cause, Cause::Full);
        let owed: Vec<_> = ingest.owed.iter().map(Write::part).collect();
        assert_eq!(owed, [Part::Hooks, Part::Links]);
        assert!(s1_uuids(&db).is_empty(), "the batch waits");

        ingest.store.pragma("max_page_count", pages + 10_000);
        ingest.retry(now + INSERT_RETRY_MAX, false);
        assert!(ingest.owed.is_empty());
        assert_eq!(s1_uuids(&db), ["s1-u0"]);
        assert_eq!(waits(&root), []);
    }

    /// The tool each owed write names, in order; `None` for one that is no
    /// permission request.
    fn owed_tools(ingest: &Ingest<impl FnMut()>) -> Vec<Option<&str>> {
        fn tool(write: &Write) -> Option<&str> {
            match write {
                Write::Hook(hook) => match &hook.event {
                    HookEvent::PermissionRequest { tool_name, .. } => tool_name.as_deref(),
                    _ => None,
                },
                _ => None,
            }
        }
        ingest.owed.iter().map(tool).collect()
    }

    /// Past the most that is kept the oldest hook goes, as a registry write
    /// holds only what changed: one lost would leave the live sessions wrong
    /// until a restart.
    #[test]
    fn a_full_queue_drops_its_oldest_hook_and_keeps_the_registrys_changes() {
        let mut ingest = ingest("overflow-hooks", None);
        ingest.store.pragma("query_only", 1);
        ingest.registry(&[appeared()]);
        for n in 1..OWED_MAX {
            ingest.hook(&asks(&n.to_string(), TEN));
        }
        assert!(!ingest.overflowed);
        ingest.hook(&asks("Lorem", TEN));
        assert!(ingest.overflowed);
        ingest.registry(&[appeared()]);
        let owed = owed_tools(&ingest);
        assert_eq!(owed.len(), OWED_MAX);
        assert_eq!(owed[..2], [None, Some("3")], "1 and 2 went");
        assert_eq!(owed[OWED_MAX - 2..], [Some("Lorem"), None]);
    }

    /// With no hook to drop the oldest write goes, and one that went is no
    /// longer said to wait.
    #[test]
    fn a_full_queue_without_a_hook_drops_its_oldest_write() {
        let mut ingest = ingest("overflow-registry", None);
        ingest.store.pragma("query_only", 1);
        ingest.hook(&asks("Lorem", TEN));
        ingest.registry(&[appeared(), registry_error("lorem")]);
        for _ in 1..OWED_MAX {
            ingest.registry(&[appeared()]);
        }
        let first_events = |ingest: &Ingest<_>| match ingest.owed.front() {
            Some(Write::Registry(events)) => events.len(),
            _ => 0,
        };
        assert_eq!(first_events(&ingest), 2, "the hook went");
        ingest.registry(&[appeared()]);
        assert_eq!(ingest.owed.len(), OWED_MAX);
        assert_eq!(first_events(&ingest), 1, "then the oldest");
        ingest.publish();
        let writes = ingest.progress.health().writes;
        assert_eq!(writes.into_keys().collect::<Vec<_>>(), [Part::Registry]);

        ingest.store.pragma("query_only", 0);
        ingest.try_again(Instant::now());
        ingest.publish();
        let writes = ingest.progress.health().writes;
        assert!(
            writes.values().all(|e| !e.cause.blocks()),
            "none waits: {writes:?}"
        );
        assert!(!ingest.overflowed, "the next outage says so again");
    }

    /// A failed read of the roster says only that it failed: it leaves a
    /// roster that waits to be stored.
    #[test]
    fn an_owed_roster_is_replaced_by_a_newer_one_only() {
        let mut ingest = ingest("owed-roster", None);
        ingest.cloud_source = Some("lorem/ledger#7".parse().expect("source"));
        let read = |comment_id| {
            Ok(Roster {
                comment_id,
                written_at: "2026-12-03T10:00:00Z".into(),
                written_at_ms: 0,
                sessions: vec![],
            })
        };
        let owed = |ingest: &Ingest<_>| -> Vec<Result<i64, String>> {
            let read = |write: &Write| match write {
                Write::Cloud(read, _) => read.as_ref().map(|r| r.comment_id).map_err(Clone::clone),
                _ => Err("no roster".into()),
            };
            ingest.owed.iter().map(read).collect()
        };
        ingest.store.pragma("query_only", 1);
        ingest.cloud(&Err("a".into()));
        ingest.cloud(&read(1));
        assert_eq!(owed(&ingest), [Ok(1)], "a roster replaces a failure");
        ingest.cloud(&Err("b".into()));
        ingest.cloud(&Err("c".into()));
        assert_eq!(owed(&ingest), [Ok(1), Err("c".into())]);
        ingest.cloud(&read(2));
        assert_eq!(owed(&ingest), [Ok(2)], "and both");
    }

    /// The listing is not known while a change to it waits, also behind
    /// another kind of write.
    #[test]
    fn a_listing_that_waits_to_be_stored_is_not_read() {
        let mut ingest = ingest("owed-listing", None);
        let listing = |ingest: &mut Ingest<_>| {
            ingest.publish();
            ingest.progress.health().listing()
        };
        ingest.registry(&[appeared(), RegistryEvent::Polled { vouched_ms: None }]);
        assert_eq!(listing(&mut ingest), Listing::Read);
        ingest.store.pragma("query_only", 1);
        ingest.hook(&asks("Lorem", TEN));
        assert_eq!(listing(&mut ingest), Listing::Read, "no change waits");
        ingest.registry(&[appeared()]);
        assert_eq!(listing(&mut ingest), Listing::Failing);
        ingest.store.pragma("query_only", 0);
        ingest.try_again(Instant::now());
        assert_eq!(listing(&mut ingest), Listing::Read);
    }

    /// One failed poll, as when `claude` updates itself, is not said: the
    /// notice would come and go within a second.
    #[test]
    fn a_registry_failure_is_said_at_the_second_failed_poll_in_a_row() {
        let mut ingest = ingest("second-poll", None);
        let good = RegistryEvent::Polled { vouched_ms: None };
        ingest.registry(&[appeared(), good.clone()]);
        for _ in 0..2 {
            ingest.registry(&[registry_error("exit 1")]);
            assert!(!failing(&mut ingest), "one");
            assert_eq!(ingest.progress.health().listing(), Listing::Read);
            ingest.registry(std::slice::from_ref(&good));
        }
        ingest.registry(&[registry_error("exit 1")]);
        ingest.registry(&[registry_error("bad json")]);
        ingest.publish();
        let health = ingest.progress.health();
        assert_eq!(health.registry_error.as_deref(), Some("bad json"));
        assert_eq!(health.listing(), Listing::Failing);
        ingest.registry(&[good]);
        assert!(!failing(&mut ingest), "good again");
    }

    /// Runs the real loop over one stored session and hands `check` its
    /// progress and home.
    fn with_live_s1(name: &'static str, prepare: impl Fn(&Path), check: impl Fn(&Progress, &Path)) {
        let mut ingest = ingest(name, None);
        ingest.store.set_retry_after(Duration::from_millis(50));
        let root = ingest.root.clone();
        ingest.batch(&caught_up(&root), false);
        prepare(&root);
        let progress = ingest.progress.clone();
        let (feed, batches) = unbounded();
        feed.send(s1_batch(&root, 0, "00:00")).expect("queued");
        let (stop, worker) = run_loop(ingest, &root, batches);
        check(&progress, &root);
        drop(stop);
        worker.join().expect("loop");
    }

    #[track_caller]
    fn until(progress: &Progress, what: &str, holds: impl Fn(&Health) -> bool) {
        let started = Instant::now();
        while !holds(&progress.health()) {
            let waited = started.elapsed();
            assert!(waited < Duration::from_secs(20), "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// One session's failed cost update is said, and ends by itself: no
    /// batch wakes the loop for its retry (#273), whether it failed alone
    /// or took the roll-up with it.
    #[test]
    fn a_sessions_failed_cost_update_is_said_until_its_retry_is_good() {
        for (name, raise) in [("costs-alone", "ABORT"), ("costs-all", "ROLLBACK")] {
            let fail = |root: &Path| fail_s1_rollups_with(root, raise);
            with_live_s1(name, fail, |progress, root| {
                until(progress, "behind", |h| {
                    h.costs_behind.as_ref().is_some_and(|c| c.sessions == 1)
                });
                heal_s1_rollups(root);
                until(progress, "caught up", |h| *h == Health::default());
            });
        }
    }

    /// Leaves the agent model owed, and its rebuild failing on its own.
    fn fail_model(root: &Path) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch(
                "UPDATE meta SET value = '0' WHERE key = 'model';
                 CREATE TRIGGER fail_model BEFORE INSERT ON meta WHEN NEW.key = 'model'
                 BEGIN SELECT RAISE(ABORT, 'lorem'); END;",
            )
            .expect("trigger");
    }

    fn heal_model(root: &Path) {
        rusqlite::Connection::open(root.join("strate.db"))
            .expect("db")
            .execute_batch("DROP TRIGGER fail_model")
            .expect("heal");
    }

    /// An upgrade's step that keeps failing is said, and stops nothing that
    /// doesn't need it: the engine is live, its signals go, and each live
    /// batch has its cost, without a try of the step per batch (#244).
    #[test]
    fn a_failing_step_is_said_and_live_batches_go_on_without_it() {
        let mut ingest = ingest("step-fails", None);
        ingest.store.set_retry_after(Duration::from_secs(3600));
        let root = ingest.root.clone();
        fail_model(&root);
        ingest.batch(&caught_up(&root), false);
        assert_eq!(ingest.progress.status(), Status::Live);
        ingest.publish();
        let behind = ingest.progress.health().step_behind.expect("said");
        assert_eq!(behind.step, Step::Model);
        assert!(behind.error.message.contains("lorem"), "{behind:?}");
        let now = Instant::now();
        assert!(ingest.notify.take(now), "no signal waits for it");

        heal_model(&root);
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        assert!(ingest.notify.take(now), "nor the batch's");
        let reader = Store::open_reader(root.join("strate.db")).expect("reader");
        let run_ms = "SELECT run_ms FROM sessions WHERE session_id = 's1'";
        let run_ms: Option<i64> = reader.query_row(run_ms, [], |r| r.get(0)).expect("s1");
        assert_eq!(run_ms, Some(0), "s1 is rolled up");
        ingest.publish();
        let health = ingest.progress.health();
        assert!(health.step_behind.is_some(), "its backoff is not over");
        assert!(health.writes.is_empty(), "{:?}", health.writes);
        assert!(ingest.again_wait(now).is_some(), "the clock retries it");
    }

    /// No batch is needed for a failing step to be tried again and done.
    #[test]
    fn a_failing_step_is_done_on_the_clock_once_it_can_be() {
        let mut ingest = ingest("step-clock", None);
        ingest.store.set_retry_after(Duration::from_millis(50));
        let root = ingest.root.clone();
        fail_model(&root);
        let progress = ingest.progress.clone();
        let (feed, batches) = unbounded();
        feed.send(caught_up(&root)).expect("queued");
        let (stop, worker) = run_loop(ingest, &root, batches);
        until(&progress, "behind", |h| h.step_behind.is_some());
        heal_model(&root);
        until(&progress, "done", |h| *h == Health::default());
        drop(stop);
        worker.join().expect("loop");
    }

    /// A write refused for what is in it is not tried again, and holds up
    /// none behind it.
    #[test]
    fn a_write_that_fails_on_its_own_is_dropped() {
        let mut ingest = ingest("own-fault", None);
        let root = ingest.root.clone();
        let db = || rusqlite::Connection::open(root.join("strate.db")).expect("db");
        db().execute_batch(
            "CREATE TRIGGER fail_registry BEFORE INSERT ON registry
             BEGIN SELECT RAISE(ABORT, 'lorem'); END;",
        )
        .expect("trigger");
        ingest.registry(&[appeared()]);
        assert!(ingest.owed.is_empty() && ingest.again.is_none());

        ingest.store.pragma("query_only", 1);
        ingest.registry(&[appeared()]);
        ingest.hook(&asks("Lorem", TEN));
        assert_eq!(ingest.owed.len(), 2);
        ingest.store.pragma("query_only", 0);
        ingest.try_again(Instant::now());
        assert!(ingest.owed.is_empty() && ingest.again.is_none());
        assert_eq!(waits(&root), [Some("Lorem".into())]);
        assert_eq!(ingest.writes[&Part::Registry].cause, Cause::Other);

        db().execute_batch("DROP TRIGGER fail_registry")
            .expect("heal");
        ingest.refused(Part::Hooks, &rusqlite::Error::InvalidQuery);
        ingest.hook(&asks("Lorem", TEN));
        assert!(
            !ingest.writes.contains_key(&Part::Hooks),
            "until the next good one"
        );
    }

    /// The poll sends a change once, so one that is lost leaves the sessions
    /// wrong whatever is stored after it: it is said until strate restarts.
    #[test]
    fn a_lost_registry_change_stays_said() {
        let good = || RegistryEvent::Polled { vouched_ms: None };
        let lost = |ingest: &mut Ingest<_>| {
            ingest.publish();
            let health = ingest.progress.health();
            assert_eq!(health.listing(), Listing::Failing);
            assert_eq!(health.writes[&Part::Registry].cause, Cause::Other);
        };
        let mut own = ingest("lost-own", None);
        let db = rusqlite::Connection::open(own.root.join("strate.db")).expect("db");
        db.execute_batch(
            "CREATE TRIGGER fail_registry BEFORE INSERT ON registry
             BEGIN SELECT RAISE(ABORT, 'lorem'); END;",
        )
        .expect("trigger");
        own.registry(&[appeared(), good()]);
        own.registry(&[good()]);
        lost(&mut own);

        let mut full = ingest("lost-full", None);
        full.store.pragma("query_only", 1);
        for _ in 0..=OWED_MAX {
            full.registry(&[good()]);
        }
        full.store.pragma("query_only", 0);
        full.try_again(Instant::now());
        assert!(full.owed.is_empty());
        lost(&mut full);
    }

    /// The roll-up of all that is stale waits for the engine to be live, as
    /// settling does it in slices (#227).
    #[test]
    fn owed_writes_stored_before_the_engine_is_live_roll_up_nothing() {
        let mut ingest = ingest("owed-early", None);
        let root = ingest.root.clone();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        let reader = Store::open_reader(root.join("strate.db")).expect("reader");
        let rolled = || -> i64 {
            let sql = "SELECT count(*) FROM sessions WHERE run_ms IS NOT NULL";
            reader.query_row(sql, [], |r| r.get(0)).expect("rolled")
        };
        for (live, expected) in [(false, 0), (true, 1)] {
            ingest.progress.live.store(live, Ordering::Release);
            ingest.store.pragma("query_only", 1);
            ingest.hook(&asks("Lorem", TEN));
            ingest.store.pragma("query_only", 0);
            ingest.try_again(Instant::now());
            assert!(ingest.owed.is_empty());
            assert_eq!(rolled(), expected, "live: {live}");
        }
    }

    /// Only a whole poll says which sessions are live.
    #[test]
    fn sessions_are_listed_once_a_whole_poll_is_stored() {
        let mut ingest = ingest("whole-poll", None);
        let listing = |ingest: &mut Ingest<_>| {
            ingest.publish();
            ingest.progress.health().listing()
        };
        ingest.hook(&asks("Lorem", TEN));
        assert_eq!(listing(&mut ingest), Listing::Waiting, "a hook");
        ingest.registry(&[appeared()]);
        assert_eq!(listing(&mut ingest), Listing::Waiting, "part of a poll");
        ingest.registry(&[RegistryEvent::Polled { vouched_ms: None }]);
        assert_eq!(listing(&mut ingest), Listing::Read);
    }

    /// A roll-up that can't begin is tried again on the clock, and the first
    /// slice stored says that writes work, with more slices left.
    #[test]
    fn a_refused_roll_up_is_tried_again_and_said_until_a_slice_is_stored() {
        let mut ingest = ingest("slice-stored", None);
        ingest.slice = Duration::ZERO;
        let root = ingest.root.clone();
        for sid in ["s1", "s2", "s3"] {
            ingest.batch(&session_batch(&root, sid, 0, "00:00"), false);
        }
        ingest.store.pragma("query_only", 1);
        assert!(!ingest.settle());
        assert_eq!(ingest.writes[&Part::Costs].cause, Cause::ReadOnly);
        assert!(ingest.again.is_some(), "on the clock");
        ingest.store.pragma("query_only", 0);
        assert!(!ingest.settle(), "s2 and s3 are left");
        assert!(ingest.writes.is_empty(), "a slice is stored");
        assert!(!ingest.settle(), "s3 is left");
        ingest.store.pragma("query_only", 1);
        assert!(!ingest.settle());
        assert!(ingest.writes.contains_key(&Part::Costs));
        ingest.store.pragma("query_only", 0);
        assert!(ingest.settle(), "none is left");
        assert!(ingest.writes.is_empty(), "the last slice is stored");
    }

    /// Settling goes through every stale session, so a failing one's own
    /// retry adds nothing until it is done.
    #[test]
    fn a_failing_session_wakes_the_loop_only_once_settled() {
        let mut ingest = ingest("settling-wait", None);
        let root = ingest.root.clone();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        fail_s1_rollups_with(&root, "ABORT");
        ingest.store.roll_up().expect("s1 alone fails");
        ingest.settling = Settling::Running;
        assert_eq!(ingest.again_wait(Instant::now()), None);
        ingest.settling = Settling::Idle;
        assert!(ingest.again_wait(Instant::now()).is_some());
    }

    /// The costs that are behind are told with the error of a session that
    /// is still failing, and end with the last one that is stale.
    #[test]
    fn costs_behind_tell_only_of_sessions_still_failing() {
        let mut ingest = ingest("behind-whose", None);
        let root = ingest.root.clone();
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        ingest.batch(&session_batch(&root, "s2", 0, "00:00"), false);
        fail_s1_rollups_with(&root, "ABORT");
        let db = rusqlite::Connection::open(root.join("strate.db")).expect("db");
        db.execute_batch(
            "CREATE TRIGGER fail_s2 BEFORE UPDATE OF run_ms ON sessions
             WHEN NEW.session_id = 's2' BEGIN SELECT RAISE(ABORT, 'ipsum'); END;",
        )
        .expect("trigger");
        ingest.store.roll_up().expect("each fails alone");
        assert_eq!(ingest.store.costs_behind().expect("behind").sessions, 2);

        db.execute_batch("DROP TRIGGER fail_s2").expect("heal");
        ingest.batch(&session_batch(&root, "s2", 10, "00:30"), false);
        ingest.store.roll_up().expect("s2 is good");
        let behind = ingest.store.costs_behind().expect("s1 is");
        assert_eq!(behind.sessions, 1);
        assert!(behind.error.contains("lorem"), "{behind:?}");

        let unmark = "DELETE FROM meta WHERE key = 'rollup_stale:s1'";
        assert_eq!(db.execute(unmark, []).expect("no longer stale"), 1);
        ingest.store.roll_up().expect("nothing to do");
        assert_eq!(ingest.store.costs_behind(), None);
    }

    /// The time a batch is refused with every other write is not its own
    /// failing: it is given up only for what comes after.
    #[test]
    fn a_batch_is_not_given_up_for_the_time_the_store_took_no_write() {
        let mut ingest = ingest("not-its-own", None);
        let root = ingest.root.clone();
        ingest.store.pragma("query_only", 1);
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        let blocked = Instant::now() + INSERT_GIVE_UP * 2;
        ingest.retry_insert(blocked, false);
        ingest.store.pragma("query_only", 0);
        fail_inserts_of(&root, "s1-u0");
        ingest.retry_insert(blocked + INSERT_RETRY_MAX, false);
        assert!(ingest.unstored.is_some(), "30 s of its own");
        ingest.retry_insert(blocked + INSERT_GIVE_UP, false);
        assert!(ingest.unstored.is_none(), "then it is");
    }

    #[test]
    fn the_wait_for_owed_writes_doubles_up_to_its_cap() {
        let mut ingest = ingest("again-cap", None);
        ingest.store.pragma("query_only", 1);
        ingest.registry(&[appeared()]);
        let mut waits = Vec::new();
        for _ in 0..7 {
            let again = ingest.again.as_ref().expect("owed");
            waits.push(again.after.as_secs());
            ingest.try_again(again.at);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
    }

    /// A roll-up that failed as a whole is retried without a batch too.
    #[test]
    fn a_failed_roll_up_is_said_until_a_good_one() {
        let fail = |root: &Path| fail_s1_rollups_with(root, "ROLLBACK");
        with_live_s1("rollup-said", fail, |progress, root| {
            until(progress, "failed", |h| h.writes.contains_key(&Part::Costs));
            heal_s1_rollups(root);
            until(progress, "good", |h| *h == Health::default());
        });
    }

    /// While the store takes no write, each kind is kept in order, the
    /// latest roster or graph only; the first good try stores them all.
    #[test]
    fn a_read_only_store_owes_its_writes_until_it_takes_them() {
        let mut ingest = ingest("owed", None);
        let root = ingest.root.clone();
        ingest.batch(&caught_up(&root), false);
        ingest.store.pragma("query_only", 1);
        ingest.registry(&[appeared(), RegistryEvent::Polled { vouched_ms: None }]);
        for _ in 0..2 {
            ingest.write(Write::Links(Graph::default()));
        }
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        ingest.publish();
        let writes = ingest.progress.health().writes;
        for part in [Part::Registry, Part::Transcripts] {
            assert_eq!(writes[&part].cause, Cause::ReadOnly, "{part:?}");
        }
        assert_eq!(ingest.owed.len(), 2, "one graph");
        assert!(!ingest.progress.health().listed);

        let now = Instant::now();
        ingest.try_again(now);
        let again = ingest.again.as_ref().expect("still owed");
        assert_eq!(again.after, INSERT_RETRY * 2, "backs off");
        // Not the batch's fault, however long it lasts.
        ingest.retry_insert(now + INSERT_GIVE_UP * 2, false);
        assert!(ingest.unstored.is_some(), "never dropped for it");

        ingest.store.pragma("query_only", 0);
        ingest.try_again(now);
        assert!(ingest.owed.is_empty() && ingest.again.is_none());
        let due = ingest.unstored.as_ref().expect("kept").at;
        assert!(due <= now, "the batch is due with them");
        ingest.retry_insert(now, false);
        ingest.publish();
        let health = ingest.progress.health();
        assert!(health.writes.is_empty(), "{health:?}");
        assert!(health.listed);
        assert!(ingest.notify.take(Instant::now()), "signalled");
    }

    #[test]
    fn a_full_store_is_said_as_full() {
        let mut ingest = ingest("full", None);
        let root = ingest.root.clone();
        ingest.store.pragma("max_page_count", 1);
        let mut from = 0;
        while ingest.unstored.is_none() {
            assert!(from < 5_000, "never full");
            ingest.batch(&s1_batch(&root, from, "00:00"), false);
            from += 1;
        }
        assert_eq!(ingest.writes[&Part::Transcripts].cause, Cause::Full);
    }

    /// Another build opens the store while this one runs: this one says so,
    /// stores nothing more and keeps what it had to, for the case that the
    /// store is its own again.
    #[test]
    fn a_store_another_build_took_over_is_said_and_left_alone() {
        let mut ingest = ingest("taken-over", None);
        let root = ingest.root.clone();
        ingest.batch(&caught_up(&root), false);
        let db = rusqlite::Connection::open(root.join("strate.db")).expect("db");
        db.execute_batch("UPDATE meta SET value = '99' WHERE key = 'pricing_logic'")
            .expect("taken over");
        ingest.registry(&[appeared(), RegistryEvent::Polled { vouched_ms: None }]);
        ingest.batch(&s1_batch(&root, 0, "00:00"), false);
        ingest.retry_insert(Instant::now() + INSERT_GIVE_UP * 2, false);
        ingest.publish();
        let writes = ingest.progress.health().writes;
        for part in [Part::Registry, Part::Transcripts] {
            assert_eq!(writes[&part].cause, Cause::TakenOver, "{part:?}");
        }
        assert!(ingest.unstored.is_some(), "never dropped for it");
        let events = || db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0));
        assert_eq!(events(), Ok(0));

        db.execute_batch("UPDATE meta SET value = '1' WHERE key = 'pricing_logic'")
            .expect("its own again");
        ingest.try_again(Instant::now());
        ingest.retry_insert(Instant::now(), false);
        ingest.publish();
        assert!(ingest.progress.health().writes.is_empty());
        assert_eq!(events(), Ok(1));
    }

    /// The loop gives the -wal back by itself once the reader that kept it
    /// is done, with nothing more to store.
    #[test]
    fn an_idle_engine_gives_the_wal_back() {
        let mut ingest = ingest("wal", None);
        let root = ingest.root.clone();
        ingest.store.set_wal_limit(0);
        let size = || std::fs::metadata(root.join("strate.db-wal")).map_or(0, |wal| wal.len());
        let reader = rusqlite::Connection::open(root.join("strate.db")).expect("reader");
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM events;")
            .expect("reading");
        let (batches_tx, batches) = unbounded();
        let (stop, worker) = run_loop(ingest, &root, batches);
        // Not caught up, so no discovery wakes the loop.
        batches_tx.send(s1_batch(&root, 0, "00:00")).expect("sent");
        // The first try is over by then, and only its next one is to come.
        thread::sleep(Duration::from_millis(2_500));
        assert!(size() > 0, "the reader keeps it");
        reader.execute_batch("COMMIT").expect("done reading");
        let started = Instant::now();
        while size() > 0 {
            assert!(started.elapsed() < Duration::from_secs(20), "never");
            thread::sleep(Duration::from_millis(20));
        }
        drop((stop, batches_tx));
        worker.join().expect("stopped");
    }
}
