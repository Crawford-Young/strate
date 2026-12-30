//! The SQLite store: strate's long-term record, which outlives Claude
//! Code's transcript cleanup (`cleanupPeriodDays`).
//!
//! One writer ([`Store`]) and any number of read-only connections
//! ([`Store::open_reader`]) share a WAL-mode db. The store is also the
//! offset store: the consumer of a [`crate::tail::Tailer`] stores each
//! [`Batch`]'s events and its checkpoint in one transaction, and restarts the
//! tailer from [`Store::offsets`]. A crash before commit keeps neither, the
//! batch is re-delivered, and re-ingesting it writes no duplicates (events
//! are unique on `uuid`, else on file + byte offset).

mod account;
mod audit;
mod cloud;
mod cloud_launch;
mod github;
mod ingest;
mod live;
mod migrate;
mod model;
mod names;
pub mod startup;
mod transcript;
pub mod views;

pub use github::{GhRepo, gh_issues, gh_repos, gh_reverts};

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::discovery::Graph;
use crate::health::{CostsBehind, Step, StepBehind};
use crate::hooks::Hook;
use crate::registry::RegistryEvent;
use crate::tail::{Batch, Checkpoint, FileIdentity, Offsets};

pub type Result<T> = rusqlite::Result<T>;

/// How long one transaction of [`Store::open`]'s re-read and rollups runs,
/// so how much of them an interrupted open loses.
const OPEN_SLICE: Duration = Duration::from_secs(1);

/// The writer connection.
pub struct Store {
    conn: Connection,
    /// The sessions whose rollup failed, and when each is retried (#173).
    retries: RefCell<account::Retries>,
    /// The same for the steps of an upgrade, each by its [`step_key`] (#244).
    steps: RefCell<account::Retries>,
    /// The -wal's path, and how long it may get: [`Store::trim_wal`].
    wal: PathBuf,
    wal_limit: u64,
    /// When to try the trim again that a reader blocked.
    trim_at: Option<Instant>,
}

/// An open write transaction. Dropping it without [`Ingest::commit`] rolls
/// everything in it back.
pub struct Ingest<'a> {
    tx: Transaction<'a>,
    retries: &'a RefCell<account::Retries>,
    steps: &'a RefCell<account::Retries>,
}

/// What a failing step is logged and backed off as.
fn step_key(step: Step) -> &'static str {
    match step {
        Step::Reread => "the re-read of the stored records",
        Step::Model => "the agent model's rebuild",
    }
}

/// SQLite's own default.
const CHECKPOINT_PAGES: i64 = 1000;

/// Merges the -wal at a commit that leaves it `pages` long; never at 0.
fn checkpoint_every(conn: &Connection, pages: i64) -> Result<()> {
    conn.pragma_update_and_check(None, "wal_autocheckpoint", pages, |_| Ok(()))
}

/// How long to wait for a lock: rusqlite's own default.
const BUSY: Duration = Duration::from_secs(5);

/// Puts the db in WAL mode. Two copies that switch a new db together would
/// each wait for the other, so SQLite fails one at once, without the busy
/// timeout: that one asks again.
fn use_wal(conn: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        let switched =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0));
        match switched {
            Err(e)
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                    && started.elapsed() < BUSY =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            switched => return switched.map(|_| ()),
        }
    }
}

/// How long the -wal gets before [`Store::trim_wal`] gives it back: well
/// past what SQLite's own merges leave it at when no reader is in the way.
const WAL_LIMIT: u64 = 64 << 20;
/// How long a trim waits for the readers of older pages to end; the host's
/// take tens of milliseconds. Past [`FAR`] limits it is four times that, for
/// reads that would keep every shorter wait from ending.
const TRIM_WAIT: Duration = Duration::from_millis(250);
const FAR: u64 = 4;
/// How long after a trim a reader blocked the next one waits.
const TRIM_AGAIN: Duration = Duration::from_secs(2);

impl Store {
    /// Opens (or creates) the db at `path` in WAL mode with
    /// `synchronous=NORMAL` and foreign keys on. When it returns:
    ///
    /// - every migration is applied;
    /// - every event's accounting fields, every rollup and audit cell and
    ///   the agent model are what this build makes of the stored records, at
    ///   its prices and in the machine's zone, whatever build, price list or
    ///   zone the store was last written with and wherever that run stopped;
    /// - except a session whose rollup failed: it was tried once, fails
    ///   nothing else, keeps its last rollup and stays stale
    ///   ([`Store::roll_up`]).
    ///
    /// So it blocks for as long as that takes: seconds per GB of transcripts
    /// after an upgrade that re-reads the events, next to nothing once
    /// current. The re-read and the rollups commit about once a second, so
    /// an open that is killed or fails (as it does when the re-read or the
    /// model's rebuild does) goes on from there at the next one,
    /// and a reader meanwhile finds some sessions recomputed and others at
    /// their last rollup (#228). [`crate::engine::Engine::start`] does not
    /// wait for them.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_in(path, &account::system_zone())
    }

    /// [`Store::open`] with audit days in `zone`, an IANA name such as
    /// `America/Toronto`. A store last accounted in another zone has every
    /// rollup recomputed. Fails, opening nothing, on a zone jiff cannot load.
    pub fn open_in(path: impl AsRef<Path>, zone: &str) -> Result<Self> {
        let mut store = Self::open_pending_in(path, zone)?;
        store.merge_wal()?;
        store.settle_all(OPEN_SLICE)?;
        Ok(store)
    }

    /// [`Store::open`] without the re-read, the model's rebuild and the
    /// rollups: the store owes them, on disk, until [`Store::roll_up_for`]
    /// returns false. Until then its rollups and agent model are those of
    /// the last run, or of another build, and only
    /// [`Store::ingest_deferred`] may store batches. It leaves the -wal
    /// unmerged until [`Store::merge_wal`].
    pub(crate) fn open_pending(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_pending_in(path, &account::system_zone())
    }

    fn open_pending_in(path: impl AsRef<Path>, zone: &str) -> Result<Self> {
        jiff::tz::TimeZone::get(zone).map_err(|e| {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                Some(format!("unknown time zone {zone:?}: {e}")),
            )
        })?;
        let mut conn = Connection::open(&path)?;
        // SQLite's own name for the file, which has any link resolved.
        let mut wal = match conn.path() {
            Some(real) => real.into(),
            None => path.as_ref().as_os_str().to_owned(),
        };
        wal.push("-wal");
        // A start that fails leaves the database file as it was, and a -wal
        // beside it with all it held: `startup` may set them aside.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        checkpoint_every(&conn, 0)?;
        use_wal(&conn)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        // Before the migrations too: a build that has the newer prices but
        // not this schema could not open the store after them. Meta is v3's,
        // and what a newer schema keeps there is for `migrate` to refuse.
        if (3..=migrate::MIGRATIONS.len() as i64).contains(&version) {
            account::refuse_newer(&conn)?;
        }
        migrate::migrate(&mut conn, migrate::MIGRATIONS)?;
        let mut store = Self {
            conn,
            retries: RefCell::default(),
            steps: RefCell::default(),
            wal: wal.into(),
            wal_limit: WAL_LIMIT,
            trim_at: None,
        };
        let tx = store.begin()?;
        // A v1 store holds events but no session starts or /clear links yet.
        if version == 1 {
            ingest::relink_all(&tx.tx)?;
        }
        // A store from before v3 or v6, or accounted with another price list,
        // in another zone or at another rollup version.
        account::owe(&tx.tx, zone)?;
        tx.commit()?;
        Ok(store)
    }

    /// Lets SQLite merge the -wal into the database, as it goes and on close:
    /// for once the start has read all it reads, and nothing is damaged.
    pub(crate) fn merge_wal(&self) -> Result<()> {
        let keep_wal = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        self.conn.set_db_config(keep_wal, false)?;
        checkpoint_every(&self.conn, CHECKPOINT_PAGES)
    }

    /// Merges and empties a -wal past its limit, if that is due at `now`.
    /// SQLite's own merge at a commit starts the file over only when no
    /// reader is on it at that moment, so a host whose reads overlap made it
    /// grow by all that a first read stored. This one holds writes back and
    /// waits for those readers, [`TRIM_WAIT`] each time; readers that begin
    /// meanwhile read the database itself, and none is kept waiting. One
    /// that takes longer leaves the file as it is until [`TRIM_AGAIN`]
    /// later. A failure is only that: the next write says what is wrong.
    pub(crate) fn trim_wal(&mut self, now: Instant) {
        if self.trim_at.is_some_and(|at| at > now) {
            return;
        }
        let len = std::fs::metadata(&self.wal).map_or(0, |wal| wal.len());
        let wait = TRIM_WAIT * if len > self.wal_limit * FAR { 4 } else { 1 };
        let trimmed = len <= self.wal_limit || self.truncate_wal(wait).unwrap_or(false);
        // From when it gave up, or a loop would do little else.
        self.trim_at = (!trimmed).then(|| Instant::now().max(now) + TRIM_AGAIN);
    }

    /// Whether every reader ended in time. The truncating merge alone would
    /// wait on a lock that readers of the newest pages keep taking over from
    /// each other; one that waits for nothing sees which are in the way. Once
    /// all is merged no new reader takes one, so the last wait is short.
    fn truncate_wal(&self, wait: Duration) -> Result<bool> {
        let merge = |mode: &str| -> Result<(bool, i64, i64)> {
            self.conn
                .query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
        };
        let started = Instant::now();
        loop {
            let (_, pages, merged) = merge("PASSIVE")?;
            if merged == pages {
                break;
            }
            if started.elapsed() >= wait {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.conn.busy_timeout(wait)?;
        let truncated = merge("TRUNCATE");
        self.conn.busy_timeout(BUSY)?;
        Ok(!truncated?.0)
    }

    /// How long until a trim a reader blocked is due again.
    pub(crate) fn trim_wait(&self, now: Instant) -> Option<Duration> {
        self.trim_at.map(|at| at.saturating_duration_since(now))
    }

    /// A read-only connection to the db at `path`. Under WAL it queries
    /// the last committed state while the writer holds a transaction.
    pub fn open_reader(path: impl AsRef<Path>) -> Result<Connection> {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }

    /// Every committed checkpoint: where a restarted tailer resumes.
    pub fn offsets(&self) -> Result<Offsets> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, byte_offset, volume, file_index, check_hash FROM offsets")?;
        let rows = stmt.query_map([], |r| {
            let index: String = r.get(3)?;
            let index = index.parse().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e))
            })?;
            let checkpoint = Checkpoint {
                offset: r.get::<_, i64>(1)? as u64,
                identity: FileIdentity {
                    volume: r.get::<_, i64>(2)? as u64,
                    index,
                },
                check: r.get::<_, Option<i64>>(4)?.map(|h| h as u64),
            };
            Ok((r.get::<_, String>(0)?.into(), checkpoint))
        })?;
        rows.collect()
    }

    /// Begins a write transaction. Fails, writing nothing, once another
    /// build has taken the store over: it is at another schema, price list
    /// or rollup version than this build left it at when it opened it.
    /// Every write but the open's own goes through here.
    pub fn transaction(&mut self) -> Result<Ingest<'_>> {
        let tx = self.begin()?;
        account::still_ours(&tx.tx)?;
        Ok(tx)
    }

    fn begin(&mut self) -> Result<Ingest<'_>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Ok(Ingest {
            tx,
            retries: &self.retries,
            steps: &self.steps,
        })
    }

    /// Stores one batch and its checkpoint in one transaction, with what
    /// it changes (see [`Ingest::batch`]). A rollup failure that ends the
    /// transaction stores none of the batch; a caller that cannot deliver
    /// it again, as the engine cannot, stores it with
    /// [`Store::ingest_deferred`] and then calls [`Store::roll_up`] (#185).
    pub fn ingest(&mut self, batch: &Batch) -> Result<()> {
        let tx = self.transaction()?;
        tx.batch(batch)?;
        tx.commit()
    }

    /// [`Store::ingest`] for a catch-up: the sessions the batch touches are
    /// marked stale instead of rolled up, so a burst of batches on one
    /// session costs one rollup ([`Store::roll_up`]), not one per batch
    /// (#114). The marks commit with the batch.
    pub fn ingest_deferred(&mut self, batch: &Batch) -> Result<()> {
        let tx = self.transaction()?;
        tx.batch_deferred(batch)?;
        tx.commit()
    }

    /// Recomputes, in one transaction, the rollups of every session a
    /// deferred batch left stale; returns how many it recomputed. A session
    /// whose recompute fails is not counted: it keeps its last rollup and
    /// stays stale, and the others still commit (#146). It is skipped from
    /// then on until its own stored events move or its backoff runs out: 1 s
    /// after the first failure, doubling with each failure in a row, at
    /// most 5 min (#173), or 30 s while the store takes no write at all.
    /// Fails only when the transaction itself does.
    pub fn roll_up(&mut self) -> Result<usize> {
        let tx = self.transaction()?;
        let n = tx.roll_up()?;
        tx.commit()?;
        Ok(n)
    }

    /// One slice of what the store owes, in one transaction: a part of the
    /// re-read [`Store::open_pending`] left (#228), once that is done the
    /// rebuild of a model of another version (#244), then a part of
    /// [`Store::roll_up`] (#227). Starts no event's re-read or session's
    /// recompute once `budget` is spent, but always does one; the model's
    /// rebuild is one step, however long. Returns whether any is left to do
    /// now.
    ///
    /// The re-read or the rebuild that fails is undone and backed off as a
    /// session's rollup is ([`Store::roll_up`]), and the rollups that don't
    /// need it go on: every one without the model, and without the re-read
    /// those of the sessions it is through with ([`Store::step_behind`],
    /// #244). A failure that ends the transaction is returned, backed off
    /// too, so the next slice goes on past it.
    pub(crate) fn roll_up_for(&mut self, budget: Duration) -> Result<bool> {
        self.settle(budget, Instant::now())
    }

    /// [`Self::roll_up_for`], with the sessions due at `now`.
    fn settle(&mut self, budget: Duration, now: Instant) -> Result<bool> {
        let tx = self.transaction()?;
        // The model reads the event fields a re-read fills.
        let did = match tx.step(Step::Reread, now, |conn| account::reread(conn, budget))? {
            Some(false) => tx.step(Step::Model, now, model::refresh)?,
            did => did,
        };
        let more = did == Some(true) || tx.roll_up_for(budget, now)?.1;
        tx.commit()?;
        Ok(more)
    }

    /// Settles all the store owes, a `slice` per transaction; fails when the
    /// re-read or the model's rebuild does.
    fn settle_all(&mut self, slice: Duration) -> Result<()> {
        loop {
            let tx = self.transaction()?;
            let did = account::reread(&tx.tx, slice)? || model::refresh(&tx.tx)?;
            tx.commit()?;
            self.trim_wal(Instant::now());
            if !did {
                break;
            }
        }
        // One `now` for every slice, so a session that fails is not due again.
        let now = Instant::now();
        loop {
            let more = self.settle(slice, now)?;
            self.trim_wal(Instant::now());
            if !more {
                return Ok(());
            }
        }
    }

    /// Backs a first failed rollup or step off for `first` instead of 1 s.
    #[cfg(test)]
    pub(crate) fn set_retry_after(&mut self, first: Duration) {
        self.retries = RefCell::new(account::Retries::new(first));
        self.steps = RefCell::new(account::Retries::new(first));
    }

    /// The transcript lines that could not be read, counted since this count
    /// was first kept: lines passed by before then are not in it.
    pub(crate) fn dropped_lines(&self) -> Result<i64> {
        ingest::dropped_lines(&self.conn)
    }

    /// The sessions whose rollup is failing (#273).
    pub(crate) fn costs_behind(&self) -> Option<CostsBehind> {
        self.retries.borrow().behind()
    }

    /// The step of an upgrade that is failing (#244).
    pub(crate) fn step_behind(&self) -> Option<StepBehind> {
        let steps = self.steps.borrow();
        // The model waits for the re-read, so one at most fails.
        [Step::Reread, Step::Model].into_iter().find_map(|step| {
            let error = steps.error(step_key(step))?.clone();
            Some(StepBehind { step, error })
        })
    }

    /// When the first failing session or step is due again.
    pub(crate) fn next_retry(&self) -> Option<Instant> {
        let (sessions, steps) = (self.retries.borrow(), self.steps.borrow());
        sessions.next().into_iter().chain(steps.next()).min()
    }

    #[cfg(test)]
    pub(crate) fn set_wal_limit(&mut self, limit: u64) {
        self.wal_limit = limit;
    }

    /// Runs `pragma` on the writer's connection, for a test to make the
    /// store take no writes: `query_only` (read-only), `max_page_count` (full).
    #[cfg(test)]
    pub(crate) fn pragma(&self, pragma: &str, value: i64) {
        self.conn
            .pragma_update_and_check(None, pragma, value, |_| Ok(()))
            .or_else(|_| self.conn.pragma_update(None, pragma, value))
            .expect("pragma");
    }

    /// Stores a discovery graph's sessions, agents and edges in one
    /// transaction.
    pub fn ingest_graph(&mut self, graph: &Graph) -> Result<()> {
        let tx = self.transaction()?;
        tx.graph(graph)?;
        tx.commit()
    }

    /// Applies registry poll events in one transaction: each entry's row in
    /// `registry` (a session it names gets a stub session and orchestrator
    /// until its transcript arrives). The row is the only copy of the
    /// `claude agents` listing's name and state: no agent stores them, and
    /// the views read the row as its process's latest /clear link's. An
    /// entry no longer waiting, in a poll stamped at or after the request,
    /// answers its orchestrator's permission prompt, ending the wait at the
    /// poll; a session no live row lists any more exited, so its prompt
    /// ends when it was last seen. A poll's end stores the time it vouches
    /// for (meta `registry_polled`). Error events change nothing.
    pub fn apply_registry(&mut self, events: &[RegistryEvent]) -> Result<()> {
        let tx = self.transaction()?;
        for event in events {
            live::registry(&tx.tx, event)?;
        }
        tx.commit()
    }

    /// Applies one hook event: creates the session, orchestrator and agent
    /// rows it names when missing (merging with later discovery and tail
    /// ingest), and sets the agent's `hook_state`. A PermissionRequest opens
    /// a permission wait (a repeat while one is open is the same wait), and
    /// any other hook on the agent ends it, as its next user or assistant
    /// record, or the next `/clear` link's first record, does at that
    /// record's time. A TeammateIdle with no agent id that names no stored
    /// teammate of its session writes nothing.
    pub fn apply_hook(&mut self, hook: &Hook) -> Result<()> {
        let tx = self.transaction()?;
        live::hook(&tx.tx, hook)?;
        tx.commit()
    }

    /// Rebuilds the agent model (#107) from the stored rows, in one
    /// transaction: every agent's role, own charge and dispatch result, the
    /// `claude --bg` launches re-read from the stored events, and the
    /// launch and message edges (#108). Ingest keeps it current on its own,
    /// so this is only for a rebuild; it is idempotent.
    pub fn rebuild_model(&mut self) -> Result<()> {
        let tx = self.transaction()?;
        model::rebuild(&tx.tx)?;
        tx.commit()
    }
}

impl Ingest<'_> {
    /// Writes a batch's events and checkpoint into this transaction, then
    /// relinks the batch's session: its start (an orchestrator's batch only,
    /// since no other holds the records it is read from) and its process
    /// root's continuation edges. Then it re-resolves the agents the batch
    /// touched in the agent model, recomputes the cost, time and context rollups of
    /// that session, of any session sharing one of the batch's requests and
    /// of every session a deferred batch left stale (one whose rollup failed
    /// waits out its backoff unless the batch touched it:
    /// [`Store::roll_up`]), and rebuilds the
    /// `launch` edges (when the batch stored a `claude --bg` launch or its
    /// result, or moved its session orchestrator's name, start or process
    /// root) and the `message` edges (with the launch edges, or when the
    /// batch stored a cross-session message). All of
    /// these are functions of the stored rows, so batches in any order
    /// converge to a cold build. Meta.json `finished` is the exception,
    /// read from disk: a subagent's batch re-reads it until it is set, but
    /// the meta is mostly written after the last record, so a discovery
    /// pass usually reads it.
    pub fn batch(&self, batch: &Batch) -> Result<()> {
        self.batch_deferred(batch)?;
        self.roll_up().map(drop)
    }

    /// [`Ingest::batch`], marking the sessions it touches stale instead of
    /// recomputing their rollups ([`Store::ingest_deferred`]). A touched
    /// session whose rollup failed is due again at the next roll-up.
    pub fn batch_deferred(&self, batch: &Batch) -> Result<()> {
        let touched = ingest::batch(&self.tx, batch)?;
        account::defer(&self.tx, touched.iter().map(String::as_str))?;
        self.retries
            .borrow_mut()
            .touch(touched.iter().map(String::as_str));
        Ok(())
    }

    /// Recomputes the stale sessions that are due ([`Store::roll_up`]).
    fn roll_up(&self) -> Result<usize> {
        self.roll_up_for(Duration::MAX, Instant::now())
            .map(|(done, _)| done)
    }

    /// The stale sessions due at `now`, within `budget`: how many it
    /// recomputed, and whether any is left.
    fn roll_up_for(&self, budget: Duration, now: Instant) -> Result<(usize, bool)> {
        let mut retries = self.retries.borrow_mut();
        account::roll_up_stale(&self.tx, &mut retries, now, budget)
    }

    /// Runs `step` under a savepoint, unless it failed and its backoff has
    /// not run out at `now`; what it returned, or `None` when it did not run
    /// or failed. A failure that ends the transaction is returned.
    fn step(
        &self,
        step: Step,
        now: Instant,
        run: impl FnOnce(&Connection) -> Result<bool>,
    ) -> Result<Option<bool>> {
        let started = Instant::now();
        let mut steps = self.steps.borrow_mut();
        let key = step_key(step);
        if !steps.due(key, now) {
            return Ok(None);
        }
        self.tx.execute_batch("SAVEPOINT step")?;
        let did = match run(&self.tx) {
            Ok(did) => {
                steps.succeeded(key);
                Some(did)
            }
            Err(e) => {
                // From here, not `now`: a step can take longer than its wait.
                if steps.failed(key, now + started.elapsed(), (&e).into()) {
                    eprintln!("strate: {key} failed, retrying: {e}");
                }
                // As in `account::rollup`: the savepoint can be gone.
                if self.tx.execute_batch("ROLLBACK TO step").is_err() {
                    return Err(e);
                }
                None
            }
        };
        self.tx.execute_batch("RELEASE step")?;
        Ok(did)
    }

    /// Writes a discovery graph into this transaction.
    pub fn graph(&self, graph: &Graph) -> Result<()> {
        ingest::graph(&self.tx, graph)
    }

    pub fn commit(self) -> Result<()> {
        self.tx.commit()
    }
}

/// Each step of `sql`'s query plan, every parameter "".
#[cfg(test)]
pub(crate) fn query_plan(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("plan");
    let params = vec![""; stmt.parameter_count()];
    stmt.query_map(rusqlite::params_from_iter(params), |r| {
        r.get::<_, String>(3)
    })
    .expect("steps")
    .collect::<Result<_>>()
    .expect("detail")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::Cause;
    use crate::tail::{TailEvent, test_dir};
    use crate::time;
    use std::sync::Arc;

    /// The start holds merging back (#272): once open, the -wal is merged as
    /// it goes instead of growing until the app stops.
    #[test]
    fn an_open_store_keeps_its_wal_small() {
        const BLOB: u32 = 1 << 20;
        let dir = test_dir("store-wal-size");
        let db = dir.join("strate.db");
        let store = Store::open(&db).expect("opens");
        store
            .conn
            .execute_batch("CREATE TABLE lorem (ipsum BLOB)")
            .expect("table");
        for _ in 0..24 {
            store
                .conn
                .execute("INSERT INTO lorem VALUES (zeroblob(?1))", [BLOB])
                .expect("insert");
        }
        let wal = std::fs::metadata(dir.join("strate.db-wal")).expect("wal");
        assert!(wal.len() < 8 * u64::from(BLOB), "{} bytes", wal.len());
    }

    /// Overlapping readers keep SQLite's own merges from ever starting the
    /// -wal over, so it grew by all that was written. Trimmed, it stays near
    /// its limit under them and is given back, with no long wait.
    #[test]
    fn readers_that_overlap_do_not_make_the_wal_grow_for_good() {
        const BLOB: u32 = 256 << 10;
        const LIMIT: u64 = 2 << 20;
        let dir = test_dir("store-wal-readers");
        let db = dir.join("strate.db");
        let wal = dir.join("strate.db-wal");
        let size = || std::fs::metadata(&wal).expect("wal").len();
        let mut store = Store::open(&db).expect("opens");
        store.wal_limit = LIMIT;
        store
            .conn
            .execute_batch("CREATE TABLE lorem (ipsum BLOB)")
            .expect("table");
        let done = std::sync::atomic::AtomicBool::new(false);
        let (mut largest, mut longest) = (0, Duration::ZERO);
        std::thread::scope(|s| {
            for at in 0..3 {
                let (db, done) = (&db, &done);
                s.spawn(move || {
                    let reader = Store::open_reader(db).expect("reader");
                    std::thread::sleep(Duration::from_millis(at * 7));
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        let tx = reader.unchecked_transaction().expect("begun");
                        tx.query_row("SELECT count(*) FROM lorem", [], |r| r.get::<_, i64>(0))
                            .expect("read");
                        std::thread::sleep(Duration::from_millis(20));
                    }
                });
            }
            for i in 1..=100 {
                let tx = store.transaction().expect("begun");
                tx.tx
                    .execute("INSERT INTO lorem VALUES (zeroblob(?1))", [BLOB])
                    .expect("insert");
                tx.commit().expect("stored");
                let started = Instant::now();
                // Past any back-off, which lets the file grow by design and
                // has its own test below.
                store.trim_wal(started + TRIM_AGAIN * 2 * i);
                longest = longest.max(started.elapsed());
                largest = largest.max(size());
                std::thread::sleep(Duration::from_millis(5));
            }
            store.wal_limit = 0;
            for _ in 0..50 {
                store.trim_wal(Instant::now() + TRIM_AGAIN * 2);
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert_eq!(size(), 0, "given back while it is read");
        assert!(largest < LIMIT * 4, "{largest} bytes");
        // Short of the store's own lock timeout, which a trim that waited on
        // these readers for good would sit out. Not tighter: the time takes in
        // flushing to disk, seconds on a busy machine.
        assert!(longest < BUSY, "{longest:?}");
    }

    /// One reader that never ends: a trim gives up soon and waits before
    /// the next. One that is through leaves the store's own timeout as it was.
    #[test]
    fn a_trim_a_reader_blocks_gives_up_soon_and_backs_off() {
        let mut s1 = S1::new("store-wal-blocked");
        let reader = s1.db();
        reader.execute_batch("BEGIN").expect("begun");
        let read = || reader.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0));
        assert_eq!(read(), Ok(0));
        s1.stale(0);
        let wal = s1.dir.join("strate.db-wal");
        s1.store.wal_limit = std::fs::metadata(&wal).expect("wal").len() / 2;
        let now = Instant::now();
        s1.store.trim_wal(now);
        let took = now.elapsed();
        assert!(took >= TRIM_WAIT / 2, "waits for readers: {took:?}");
        assert!(took < Duration::from_secs(1), "{took:?}");
        let wait = s1.store.trim_wait(now).expect("owed");
        assert!(wait >= TRIM_AGAIN && wait < TRIM_AGAIN * 2, "{wait:?}");
        // Not due yet: no wait at all.
        let again = Instant::now();
        s1.store.trim_wal(now);
        assert!(again.elapsed() < TRIM_WAIT / 2);
        assert_eq!(read(), Ok(0), "the reader kept its snapshot");

        reader.execute_batch("COMMIT").expect("ended");
        s1.store.trim_wal(now + wait);
        assert_eq!(s1.store.trim_wait(now), None);
        assert_eq!(std::fs::metadata(wal).expect("wal").len(), 0);
        let timeout: i64 = s1
            .store
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .expect("timeout");
        assert_eq!(timeout, 5_000);
    }

    /// Reads longer than the usual wait would keep every trim from ending:
    /// far past the limit one waits for them.
    #[test]
    fn a_trim_far_past_the_limit_waits_longer() {
        // A reader of older pages holds the merge up, one of the newest the
        // emptying after it.
        for older in [true, false] {
            let mut s1 = S1::new("store-wal-far");
            s1.store.wal_limit = 0;
            s1.stale(0);
            let reader = s1.db();
            reader.execute_batch("BEGIN").expect("begun");
            reader
                .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
                .expect("read");
            if older {
                s1.stale(10);
            }
            std::thread::scope(|s| {
                s.spawn(move || {
                    std::thread::sleep(TRIM_WAIT * 2);
                    reader.execute_batch("COMMIT").expect("ended");
                });
                s1.store.trim_wal(Instant::now());
            });
            assert_eq!(s1.store.trim_wait(Instant::now()), None, "older: {older}");
        }
    }

    /// SQLite writes the -wal beside the file a link leads to.
    #[cfg(unix)]
    #[test]
    fn the_wal_of_a_linked_db_is_trimmed() {
        let dir = test_dir("store-wal-link");
        std::fs::create_dir(dir.join("real")).expect("dir");
        let link = dir.join("strate.db");
        std::os::unix::fs::symlink(dir.join("real/lorem.db"), &link).expect("link");
        let mut store = Store::open(&link).expect("opens");
        store.wal_limit = 0;
        store
            .gh_record_error("lorem", None, "ipsum")
            .expect("stored");
        let wal = dir.join("real/lorem.db-wal");
        let size = || std::fs::metadata(&wal).expect("wal").len();
        assert!(size() > 0);
        store.trim_wal(Instant::now());
        assert_eq!(size(), 0);
    }

    /// An open that settles a long upgrade trims as it goes: after the
    /// re-read, here alone since the rollups fail, and after the rollups.
    #[test]
    fn settling_all_that_is_owed_trims_the_wal() {
        for rollups_fail in [true, false] {
            let mut s1 = S1::outdated("store-wal-settle");
            s1.reopen_pending();
            s1.store.wal_limit = 0;
            if rollups_fail {
                s1.fail("ROLLBACK");
            }
            let settled = s1.store.settle_all(SLICE);
            assert_eq!(settled.is_err(), rollups_fail, "{settled:?}");
            let wal = std::fs::metadata(s1.dir.join("strate.db-wal")).expect("wal");
            assert_eq!(wal.len(), 0, "rollups fail: {rollups_fail}");
        }
    }

    /// SQLite can fail the switch to WAL at once, whatever the timeout.
    #[test]
    fn a_switch_to_wal_that_fails_at_once_is_asked_again() {
        let db = test_dir("store-wal-switch").join("strate.db");
        let other = Connection::open(&db).expect("db");
        other
            .execute_batch("CREATE TABLE lorem (ipsum); BEGIN IMMEDIATE")
            .expect("begun");
        std::thread::scope(|s| {
            let switch = s.spawn(|| {
                let conn = Connection::open(&db).expect("db");
                conn.busy_timeout(Duration::ZERO).expect("timeout");
                use_wal(&conn)
            });
            std::thread::sleep(Duration::from_millis(200));
            assert!(!switch.is_finished(), "asks again");
            other.execute_batch("COMMIT").expect("ended");
            assert_eq!(switch.join().expect("no panic"), Ok(()));
        });
    }

    /// Copies of the app started together on a new store: one creates it,
    /// the others wait and carry on.
    #[test]
    fn copies_that_open_a_new_store_together_all_open_it() {
        for round in 0..10 {
            let dir = test_dir(&format!("store-together-{round}"));
            let db = dir.join("strate.db");
            let together = std::sync::Barrier::new(6);
            let failed: Vec<String> = std::thread::scope(|s| {
                let copies: Vec<_> = (0..6)
                    .map(|_| {
                        s.spawn(|| {
                            together.wait();
                            Store::open(&db).err().map(|e| e.to_string())
                        })
                    })
                    .collect();
                copies
                    .into_iter()
                    .filter_map(|copy| copy.join().expect("no panic"))
                    .collect()
            });
            assert_eq!(failed, Vec::<String>::new(), "round {round}");
        }
    }

    /// The first wait in the retry tests: long enough that only a roll-up
    /// at a chosen `now` can outwait it.
    const FIRST: Duration = Duration::from_secs(10);
    /// A slice no test outlasts.
    const SLICE: Duration = Duration::from_secs(3600);

    /// A store whose session `s1` a test can leave stale, make fail and
    /// heal, rolled up at a chosen time.
    struct S1 {
        dir: std::path::PathBuf,
        store: Store,
    }

    impl S1 {
        fn new(name: &str) -> Self {
            let dir = test_dir(name);
            let mut store = Store::open(dir.join("strate.db")).expect("open");
            store.set_retry_after(FIRST);
            Self { dir, store }
        }

        /// Stores a record of s1 at `offset` and leaves its rollup stale.
        fn stale(&mut self, offset: u64) {
            let path: Arc<Path> = self.dir.join("projects/-work-x/s1.jsonl").into();
            let value = serde_json::json!({"type": "user", "uuid": format!("u{offset}"),
                "timestamp": "2026-10-03T10:00:00.000Z", "message": {"content": "Lorem."}});
            let events = vec![TailEvent::Record {
                path: path.clone(),
                offset,
                value,
            }];
            let batch = Batch {
                path,
                events,
                checkpoint: None,
            };
            self.store.ingest_deferred(&batch).expect("s1 left stale");
        }

        fn sql(&self, sql: &str) {
            Connection::open(self.dir.join("strate.db"))
                .expect("db")
                .execute_batch(sql)
                .expect(sql);
        }

        /// Makes every rollup of s1 fail: `raise` is `ABORT` (s1 alone) or
        /// `ROLLBACK` (the whole transaction).
        fn fail(&self, raise: &str) {
            self.sql(&format!(
                "CREATE TRIGGER fail_s1 BEFORE UPDATE OF run_ms ON sessions
                 WHEN NEW.session_id = 's1' BEGIN SELECT RAISE({raise}, 'lorem'); END;"
            ));
        }

        fn heal(&self) {
            self.sql("DROP TRIGGER fail_s1");
        }

        /// [`Store::roll_up`] as if at `now`.
        fn roll_up_at(&mut self, now: Instant) -> Result<usize> {
            let tx = self.store.transaction()?;
            let retries = &mut tx.retries.borrow_mut();
            let (n, _) = account::roll_up_stale(&tx.tx, retries, now, Duration::MAX)?;
            tx.commit()?;
            Ok(n)
        }
    }

    /// `json`, a price list or window table, checked on another day.
    fn verified(json: &str, day: &str) -> String {
        let mut table: serde_json::Value = serde_json::from_str(json).expect("json");
        table["verified"] = day.into();
        table.to_string()
    }

    /// What a build newer than this one leaves in `meta`, by key.
    fn newer() -> Vec<(&'static str, String)> {
        vec![
            ("prices", verified(crate::cost::PRICES_JSON, "2099-01-01")),
            ("windows", verified(crate::cost::WINDOWS_JSON, "2099-01-01")),
            ("pricing_logic", "99".into()),
            ("rollup", "99".into()),
            ("rollup", "99@3".into()),
            ("model", "99".into()),
        ]
    }

    impl S1 {
        fn db(&self) -> Connection {
            Connection::open(self.dir.join("strate.db")).expect("db")
        }

        fn set(&self, key: &str, value: &str) {
            account::set_meta(&self.db(), key, value).expect("meta");
        }

        /// Every row a build writes on its own, or for a record or a fetch.
        fn stored(&self) -> Vec<String> {
            [
                "meta",
                "events",
                "sessions",
                "agents",
                "gh_repos",
                "cloud_roster",
            ]
            .iter()
            .flat_map(|table| {
                let db = self.db();
                let mut stmt = db.prepare(&format!("SELECT * FROM {table}")).expect(table);
                let width = stmt.column_count();
                stmt.query_map([], |r| {
                    (0..width)
                        .map(|i| Ok(format!("{:?}", r.get::<_, rusqlite::types::Value>(i)?)))
                        .collect::<Result<Vec<_>>>()
                })
                .expect(table)
                .map(|row| format!("{table}: {:?}", row.expect("row")))
                .collect::<Vec<_>>()
            })
            .collect()
        }

        /// Every way in to write, each with what it said.
        fn try_every_write(&mut self) -> Vec<Result<()>> {
            let path: Arc<Path> = self.dir.join("projects/-work-x/s1.jsonl").into();
            let value = serde_json::json!({"type": "user", "uuid": "late",
                "timestamp": "2026-10-03T11:00:00.000Z", "message": {"content": "Lorem."}});
            let event = TailEvent::Record {
                path: path.clone(),
                offset: 900,
                value,
            };
            let batch = Batch {
                path,
                events: vec![event],
                checkpoint: None,
            };
            let store = &mut self.store;
            vec![
                store.ingest(&batch),
                store.ingest_deferred(&batch),
                store.roll_up().map(drop),
                store.gh_record_error("lorem", None, "ipsum"),
                store.cloud_record_error("lorem", "ipsum", 1),
            ]
        }
    }

    /// A build that opens the store after this one re-prices it: a write of
    /// this one's from then on would keep its own prices for good.
    #[test]
    fn a_running_copy_writes_nothing_into_a_store_another_build_took_over() {
        let mut others = newer();
        // An older build that is out already takes it over as well.
        others.push(("prices", verified(crate::cost::PRICES_JSON, "2026-01-01")));
        others.push(("pricing_logic", "0".into()));
        for (key, value) in others {
            let mut s1 = S1::outdated("taken-over");
            s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
            let ours = account::meta(&s1.db(), key).expect("meta").expect("set");
            s1.set(key, &value);
            let before = s1.stored();
            for (at, tried) in s1.try_every_write().into_iter().enumerate() {
                let refused = tried.expect_err(&format!("{key}, write {at}"));
                assert_eq!(Cause::of(&refused), Cause::TakenOver, "{key}: {refused}");
            }
            assert_eq!(s1.stored(), before, "{key}");
            // Its own again, as when the other build's start was undone.
            s1.set(key, &ours);
            assert!(s1.try_every_write().iter().all(Result::is_ok), "{key}");
        }
    }

    #[test]
    fn a_running_copy_writes_nothing_into_a_store_of_a_newer_schema() {
        let mut s1 = S1::outdated("taken-over-schema");
        s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
        s1.sql("PRAGMA user_version = 99");
        let before = s1.stored();
        for tried in s1.try_every_write() {
            assert_eq!(Cause::of(&tried.expect_err("refused")), Cause::TakenOver);
        }
        assert_eq!(s1.stored(), before);
    }

    /// The other build commits while this one's write waits for the lock.
    #[test]
    fn a_write_that_waited_out_a_take_over_is_refused() {
        let mut s1 = S1::new("taken-over-wait");
        let other = s1.db();
        other.execute_batch("BEGIN IMMEDIATE").expect("begun");
        account::set_meta(&other, "pricing_logic", "99").expect("meta");
        let tried = std::thread::scope(|s| {
            let write = s.spawn(|| s1.store.gh_record_error("lorem", None, "ipsum"));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!write.is_finished(), "waits for the lock");
            other.execute_batch("COMMIT").expect("committed");
            write.join().expect("no panic")
        });
        assert_eq!(Cause::of(&tried.expect_err("refused")), Cause::TakenOver);
    }

    /// An older build started on a newer one's store would price every
    /// record back to its own list: it leaves the store alone and says why.
    #[test]
    fn a_store_a_newer_build_has_written_is_not_opened() {
        for (key, value) in newer() {
            let s1 = S1::outdated("newer-first");
            drop(Store::open(s1.dir.join("strate.db")).expect("open"));
            s1.set(key, &value);
            let before = s1.stored();
            let refused = Store::open(s1.dir.join("strate.db")).err().expect(key);
            assert_eq!(Cause::of(&refused), Cause::TakenOver, "{key}");
            assert_eq!(
                refused.to_string(),
                "A newer version of strate has updated this database, so only that version or a \
                 later one can open it"
            );
            assert_eq!(s1.stored(), before, "{key}");
        }
    }

    /// A newer build can commit between an open's first look and its own
    /// transaction, which looks again.
    #[test]
    fn what_a_store_owes_is_not_written_over_a_newer_build() {
        for (key, value) in newer() {
            let s1 = S1::new("newer-between");
            s1.set(key, &value);
            let before = s1.stored();
            let refused = account::owe(&s1.db(), "UTC").expect_err(key);
            assert_eq!(Cause::of(&refused), Cause::TakenOver, "{key}");
            assert_eq!(s1.stored(), before, "{key}");
        }
    }

    /// A newer schema may keep its versions elsewhere: its number is enough.
    #[test]
    fn a_newer_schema_is_told_by_its_number_alone() {
        let mut s1 = S1::new("newer-schema-alone");
        s1.sql("DROP TABLE meta; PRAGMA user_version = 99");
        let refused = s1.store.roll_up().expect_err("refused");
        assert_eq!(Cause::of(&refused), Cause::TakenOver, "{refused}");
        let refused = Store::open(s1.dir.join("strate.db")).err().expect("newer");
        assert!(
            refused.to_string().contains("newer than this build"),
            "{refused}"
        );
    }

    /// Before the migrations too, or neither build could open it after.
    #[test]
    fn a_store_newer_in_part_is_not_migrated() {
        let dir = test_dir("newer-in-part");
        let db = dir.join("strate.db");
        let mut conn = Connection::open(&db).expect("db");
        migrate::migrate(&mut conn, &migrate::MIGRATIONS[..29]).expect("v29");
        account::set_meta(&conn, "pricing_logic", "99").expect("meta");
        assert!(Store::open(&db).is_err());
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, 29);
    }

    /// The user records of s1 an older build's re-read has not reached: only
    /// `account::fields` sets `prompt`.
    const UNREAD: &str = "SELECT count(*) FROM events WHERE prompt IS NULL";
    /// The records re-read before the marker, and not again since: a re-read
    /// clears `model`.
    const MARKED: &str = "SELECT count(*) FROM events WHERE model = 'marker'";
    const STALE: &str = "SELECT count(*) FROM meta WHERE key LIKE 'rollup_stale:%'";

    impl S1 {
        /// Three records of s1, as a build at another rollup version left
        /// them: rolled up, without the event fields this build reads.
        fn outdated(name: &str) -> Self {
            let mut s1 = Self::new(name);
            for offset in [0, 10, 20] {
                s1.stale(offset);
            }
            assert_eq!(s1.store.roll_up(), Ok(1));
            s1.sql(
                "UPDATE meta SET value = '0' WHERE key = 'rollup';
                 UPDATE events SET prompt = NULL;
                 UPDATE sessions SET run_ms = 99;",
            );
            s1
        }

        fn reopen_pending(&mut self) {
            self.store = Store::open_pending(self.dir.join("strate.db")).expect("pending");
        }

        /// One record re-read and marked, two left.
        fn stopped_part_way(&mut self) {
            self.reopen_pending();
            assert_eq!(self.one(UNREAD), 3, "opening re-read nothing");
            assert_eq!(self.store.roll_up_for(Duration::ZERO), Ok(true));
            assert_eq!(self.one(UNREAD), 2, "a slice re-reads one at least");
            self.sql("UPDATE events SET model = 'marker' WHERE prompt = 1");
        }

        fn one(&self, sql: &str) -> i64 {
            self.store.conn.query_row(sql, [], |r| r.get(0)).expect(sql)
        }
    }

    impl Drop for S1 {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_store_from_before_the_agent_spans_opens_owing_them() {
        const SPANS: &str = "SELECT count(*) FROM agents WHERE last_ms IS NOT NULL";
        let mut s1 = S1::new("spans-owed");
        s1.stale(0);
        assert_eq!(s1.store.roll_up(), Ok(1));
        let found = |s1: &S1| {
            let hits = views::search(&s1.store.conn, "2026-10-03", 5).expect("search");
            hits.iter().map(|h| h.last_ms).collect::<Vec<_>>()
        };
        let want = vec![time::parse_timestamp("2026-10-03T10:00:00.000Z")];
        assert_eq!((found(&s1), s1.one(SPANS)), (want.clone(), 1));
        s1.sql(
            "DROP TABLE cloud_launches; ALTER TABLE agents DROP COLUMN first_ms; ALTER TABLE agents DROP COLUMN last_ms;
             PRAGMA user_version = 27;",
        );

        s1.reopen_pending();
        assert_eq!((s1.one(SPANS), s1.one(STALE)), (0, 1), "opening did not");
        assert_eq!(found(&s1), want, "a search reads the records meanwhile");
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(false));
        assert_eq!((s1.one(SPANS), s1.one(STALE)), (1, 0));
        assert_eq!(found(&s1), want);
    }

    /// A roll-up records each session's outcome in its backoff (#173): a
    /// failure backs it off, and a success forgets it, so a session that
    /// recovers and fails again waits the first backoff, not a doubled one.
    #[test]
    fn a_roll_up_records_each_sessions_outcome_in_its_backoff() {
        let mut s1 = S1::new("retry-wiring");
        let t0 = Instant::now();
        s1.stale(0);
        s1.fail("ABORT");
        assert_eq!(s1.roll_up_at(t0), Ok(0), "failed");
        s1.heal();
        assert_eq!(s1.roll_up_at(t0 + FIRST), Ok(1), "recovered");

        s1.stale(10);
        s1.fail("ABORT");
        let t1 = t0 + FIRST;
        assert_eq!(s1.roll_up_at(t1), Ok(0), "failed again");
        s1.heal();
        assert_eq!(s1.roll_up_at(t1 + FIRST), Ok(1), "the backoff started over");
    }

    /// A failure that rolls back the whole transaction backs its session
    /// off too, though nothing it wrote is kept (#173).
    #[test]
    fn a_failure_that_ends_the_transaction_backs_its_session_off() {
        let mut s1 = S1::new("retry-rollback");
        let t0 = Instant::now();
        s1.stale(0);
        s1.fail("ROLLBACK");
        assert!(s1.roll_up_at(t0).is_err(), "the transaction is gone");
        s1.heal();
        assert_eq!(s1.roll_up_at(t0), Ok(0), "backing off");
        assert_eq!(s1.roll_up_at(t0 + FIRST), Ok(1), "retried after it");
    }

    thread_local! {
        static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// A failed rollup is logged when a run of failures starts: through
    /// fail, fail again, recover, fail, a session is logged twice (#181).
    #[test]
    fn a_session_that_recovers_and_fails_again_is_logged_twice() {
        let mut s1 = S1::new("retry-log");
        s1.store.retries = RefCell::new(
            account::Retries::new(FIRST)
                .logging_to(|line| LOGGED.with(|l| l.borrow_mut().push(line.to_string()))),
        );
        let t0 = Instant::now();
        s1.stale(0);
        s1.fail("ABORT");
        assert_eq!(s1.roll_up_at(t0), Ok(0), "failed: logged");
        s1.stale(10);
        assert_eq!(s1.roll_up_at(t0), Ok(0), "its records retried it: quiet");
        s1.heal();
        s1.stale(20);
        assert_eq!(s1.roll_up_at(t0), Ok(1), "recovered");
        s1.stale(30);
        s1.fail("ABORT");
        assert_eq!(s1.roll_up_at(t0), Ok(0), "failed again: logged again");

        let logged = LOGGED.with(|l| l.take());
        assert_eq!(logged.len(), 2, "{logged:?}");
        assert!(
            logged
                .iter()
                .all(|l| l.starts_with("strate: rollup of session s1 failed")),
            "{logged:?}"
        );
    }

    #[test]
    fn a_new_rollup_version_recomputes_every_cell_once() {
        let dir = test_dir("store-v7-upgrade");
        let db = dir.join("strate.db");
        let mut v7 = Connection::open(&db).expect("v7 db");
        migrate::migrate(&mut v7, &migrate::MIGRATIONS[..7]).expect("v7");
        // Accounted at today's prices and zone, by a build before ask_ms.
        v7.execute(
            "INSERT INTO meta (key, value) VALUES ('prices', ?1), ('tz', 'UTC')",
            [crate::cost::PRICES_JSON],
        )
        .expect("meta");
        v7.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
               INSERT INTO agents (session_id, kind) VALUES ('s1', 'orchestrator');
               INSERT INTO events (session_id, type, uuid, timestamp, file, byte_offset, raw,
                       request_key, tool_uses, tool_results, prompt)
               VALUES ('s1', 'user', 'u1', '2026-10-03T10:00:00.000Z', '/p/s1.jsonl', 0,
                       '{"type":"user","message":{"content":"Lorem."}}', NULL, NULL, NULL, 1),
                      ('s1', 'assistant', 'u2', '2026-10-03T10:00:05.000Z', '/p/s1.jsonl', 50,
                       '{"type":"assistant","requestId":"req_1","message":{"content":[
                         {"type":"tool_use","id":"toolu_1","name":"AskUserQuestion"}]}}',
                       'req_1', '[["toolu_1","AskUserQuestion"]]', NULL, NULL),
                      ('s1', 'user', 'u3', '2026-10-03T10:01:05.000Z', '/p/s1.jsonl', 300,
                       '{"type":"user","message":{"content":[
                         {"type":"tool_result","tool_use_id":"toolu_1"}]}}',
                       NULL, NULL, '["toolu_1"]', NULL);
               INSERT INTO audit_cells (session_id, day, wall_ms, active_ms, wait_ms,
                       unpriced, input_tokens, output_tokens, cache_read_tokens,
                       cache_write_tokens)
               VALUES ('s1', '2026-10-03', 65000, 65000, 60000, 0, 0, 0, 0, 0);"#,
        )
        .expect("v7 rows");
        drop(v7);

        let ask = |store: &Store| -> i64 {
            store
                .conn
                .query_row("SELECT sum(ask_ms) FROM audit_cells", [], |r| r.get(0))
                .expect("ask_ms")
        };
        // The question ran 10:00:05 -> 10:01:05.
        let store = Store::open_in(&db, "UTC").expect("upgrade");
        assert_eq!(ask(&store), 60_000);

        // Once recomputed at this version, open leaves the cells alone.
        store
            .conn
            .execute("UPDATE audit_cells SET ask_ms = 99", [])
            .expect("marker");
        drop(store);
        let store = Store::open_in(&db, "UTC").expect("reopen");
        assert_eq!(ask(&store), 99);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// The re-read commits its place with each slice, so one a stop cut
    /// short goes on from there, whoever opens the store next (#228). A
    /// record stored meanwhile is never re-read: this build wrote it.
    #[test]
    fn a_re_read_cut_short_goes_on_where_it_stopped() {
        let mut s1 = S1::outdated("re-read-resumes");
        s1.stopped_part_way();
        s1.stale(30);
        s1.sql("UPDATE events SET model = 'marker' WHERE byte_offset = 30");

        s1.reopen_pending();
        assert_eq!(s1.one(UNREAD), 2, "opening re-read nothing");
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(true));
        assert_eq!(s1.one(UNREAD), 1);
        assert_eq!(
            s1.one("SELECT run_ms FROM sessions"),
            99,
            "rolled up only once every event is re-read"
        );

        s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
        assert_eq!((s1.one(UNREAD), s1.one(STALE)), (0, 0), "open finished it");
        assert_eq!(s1.one("SELECT run_ms FROM sessions"), 0, "rolled up");
        assert_eq!(s1.one(MARKED), 2, "neither re-read again");
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(false), "all done");
    }

    /// An open that takes several slices fails a session once, not once per
    /// slice its backoff ran out in: each failure doubles the wait (#244).
    #[test]
    fn a_failing_session_is_tried_once_however_many_slices_settling_takes() {
        const FIRST: Duration = Duration::from_nanos(1);
        let mut s1 = S1::new("settle-one-now");
        s1.store.set_retry_after(FIRST);
        s1.stale(0);
        s1.sql(
            "INSERT INTO sessions (session_id, path) VALUES ('s2', '/p/s2'), ('s3', '/p/s3');
             INSERT INTO meta (key, value) VALUES ('rollup_stale:s2', ''), ('rollup_stale:s3', '');",
        );
        s1.fail("ABORT");
        s1.store.settle_all(Duration::ZERO).expect("settled");
        assert_eq!(s1.one(STALE), 1, "s1 alone is left");
        let retries = s1.store.retries.borrow();
        assert_eq!(retries.wait("s1"), Some(FIRST), "failed once");
    }

    /// A re-read another build left part-way read other fields or prices,
    /// so none of it counts.
    #[test]
    fn a_re_read_another_build_left_part_way_starts_over() {
        for (name, other) in [
            ("version", "value = 'x' || value WHERE key = 'rollup'"),
            ("prices", "value = 'other' WHERE key = 'prices'"),
            ("logic", "value = 'other' WHERE key = 'pricing_logic'"),
        ] {
            let mut s1 = S1::outdated(&format!("re-read-{name}"));
            s1.stopped_part_way();
            s1.sql(&format!("UPDATE meta SET {other}"));
            s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
            assert_eq!((s1.one(UNREAD), s1.one(MARKED)), (0, 0), "{name}");
        }
    }

    /// Each tab's $, its graph header's, and the sum over its request
    /// records, in billionths.
    fn tab_costs(conn: &Connection) -> Vec<[Option<i64>; 3]> {
        let nano = |usd: Option<f64>| usd.map(|usd| (usd * 1e9).round() as i64);
        let summed = "SELECT sum(cost_usd) FROM requests WHERE session_id = ?1";
        views::tabs(conn)
            .expect("tabs")
            .into_iter()
            .map(|tab| {
                let header = views::live_graph(conn, tab.id).expect("query");
                let requests = conn
                    .query_row(summed, [&tab.session_id], |r| r.get(0))
                    .expect("sum");
                [
                    nano(tab.cost_usd),
                    nano(header.expect("tab").session_cost_usd),
                    nano(requests),
                ]
            })
            .collect()
    }

    /// A re-read moves the events' $ a slice at a time, so no rollup from
    /// before it is current until it ends (#143): not from its start, and
    /// not in one an earlier build left part-way without the stale marks.
    #[test]
    fn a_tabs_cost_is_the_sum_of_its_requests_throughout_a_re_read() {
        let mut s1 = S1::new("re-read-costs");
        for (sid, offset) in [("s1", 0), ("s1", 10), ("s2", 0), ("s2", 10)] {
            let path: Arc<Path> = s1.dir.join(format!("projects/-work-x/{sid}.jsonl")).into();
            let value = serde_json::json!({"type": "assistant", "uuid": format!("{sid}-{offset}"),
                "requestId": format!("{sid}-r{offset}"), "timestamp": "2026-10-03T10:00:00.000Z",
                "message": {"id": "m", "model": "claude-haiku-4-5", "content": [],
                    "usage": {"input_tokens": 1000, "output_tokens": 100}}});
            let batch = Batch {
                path: path.clone(),
                events: vec![TailEvent::Record {
                    path,
                    offset,
                    value,
                }],
                checkpoint: None,
            };
            s1.store.ingest(&batch).expect("ingest");
        }
        let current = tab_costs(&s1.store.conn);
        assert_eq!(current.len(), 2);
        assert!(current.iter().all(|c| c[0] > Some(0)), "{current:?}");
        // As a build with ten times today's prices left it.
        s1.sql(
            "UPDATE meta SET value = 'other' WHERE key = 'prices';
             UPDATE events SET cost_usd = cost_usd * 10;
             UPDATE sessions SET cost_usd = cost_usd * 10;",
        );
        s1.reopen_pending();
        let mut slices = 0;
        loop {
            for costs in tab_costs(&s1.store.conn) {
                let [tab, header, requests] = costs;
                assert_eq!((tab, header), (requests, requests), "slice {slices}");
            }
            if !s1.store.roll_up_for(Duration::ZERO).expect("slice") {
                break;
            }
            slices += 1;
            if slices == 1 {
                s1.sql("DELETE FROM meta WHERE key LIKE 'rollup_stale:%'");
                s1.reopen_pending();
            }
        }
        assert!(slices > 4, "each event is a slice: {slices}");
        assert_eq!(tab_costs(&s1.store.conn), current);
    }

    /// A new store owes nothing, so the first catch-up is not re-read.
    #[test]
    fn a_new_store_owes_no_re_read() {
        let dir = test_dir("re-read-new");
        let store = Store::open_pending(dir.join("strate.db")).expect("pending");
        let mut s1 = S1 { dir, store };
        s1.stale(0);
        s1.sql("UPDATE events SET model = 'marker'");
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(false));
        assert_eq!((s1.one(MARKED), s1.one(STALE)), (1, 0));
    }

    /// What another zone owes is written down when the store is opened, so
    /// it survives a stop before any of it is done (#228).
    #[test]
    fn a_new_zones_rollups_wait_for_a_slice_and_survive_a_stop() {
        const DAY: &str = "SELECT CAST(substr(max(day), 9) AS INTEGER) FROM audit_cells";
        let mut s1 = S1::new("rezone-pending");
        let db = s1.dir.join("strate.db");
        s1.stale(0);
        s1.store = Store::open_in(&db, "UTC").expect("UTC");
        assert_eq!(s1.one(DAY), 3);
        for _ in 0..2 {
            s1.store = Store::open_pending_in(&db, "Pacific/Kiritimati").expect("pending");
            assert_eq!((s1.one(DAY), s1.one(STALE)), (3, 1), "left for a slice");
        }
        s1.store = Store::open_in(&db, "Pacific/Kiritimati").expect("open");
        assert_eq!((s1.one(DAY), s1.one(STALE)), (4, 0));
    }

    /// The model reads the event fields a re-read fills, so a store behind
    /// on both is re-read first.
    #[test]
    fn a_model_rebuild_waits_for_the_re_read() {
        let mut s1 = S1::outdated("model-after-re-read");
        s1.sql(
            r#"INSERT INTO agents (id, session_id, agent_id, kind)
                   VALUES (9, 's1', 'a1', 'subagent');
               INSERT INTO edges (kind, parent, child, tool_use_id)
                   SELECT 'dispatch', min(id), 9, 'toolu_1' FROM agents;
               UPDATE events SET raw = '{"type":"user","message":{"content":[
                   {"type":"tool_result","tool_use_id":"toolu_1"}]}}' WHERE byte_offset = 0;
               UPDATE meta SET value = '0' WHERE key = 'model';"#,
        );
        s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
        assert_eq!(
            s1.one("SELECT dispatch_result = 'answered' FROM agents WHERE id = 9"),
            1
        );
    }

    /// A new model version alone is owed too: opening rebuilds nothing, so
    /// an engine's start does not wait for it, and it survives a stop before
    /// a slice did it (#244).
    #[test]
    fn a_new_model_version_waits_for_a_slice_and_survives_a_stop() {
        const OLD_ROLES: &str = "SELECT count(*) FROM agents WHERE role = 'marker'";
        let mut s1 = S1::new("remodel-pending");
        s1.stale(0);
        assert_eq!(s1.store.roll_up(), Ok(1));
        let outdate = "UPDATE meta SET value = '0' WHERE key = 'model';
                       UPDATE agents SET role = 'marker';";
        s1.sql(outdate);
        for _ in 0..2 {
            s1.reopen_pending();
            assert_eq!(s1.one(OLD_ROLES), 1, "left for a slice");
        }
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(true), "its own");
        assert_eq!(s1.one(OLD_ROLES), 0, "rebuilt");
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(false), "once");

        s1.sql(outdate);
        s1.store = Store::open(s1.dir.join("strate.db")).expect("open");
        assert_eq!(s1.one(OLD_ROLES), 0, "Store::open finishes it");
    }

    /// Makes `step` of an upgrade fail: `raise` is `ABORT` (the statement) or
    /// `ROLLBACK` (the whole transaction).
    fn fail_step(s1: &S1, step: Step, raise: &str) {
        let what = match step {
            Step::Reread => "UPDATE OF prompt ON events WHEN OLD.byte_offset = 10",
            Step::Model => "INSERT ON meta WHEN NEW.key = 'model'",
        };
        s1.sql(&format!(
            "CREATE TRIGGER fail_step BEFORE {what} BEGIN SELECT RAISE({raise}, 'lorem'); END;"
        ));
    }

    fn heal_step(s1: &S1) {
        s1.sql("DROP TRIGGER fail_step");
    }

    fn step_behind(s1: &S1) -> Option<(Step, String)> {
        let behind = s1.store.step_behind()?;
        Some((behind.step, behind.error.message))
    }

    /// A model that can't be rebuilt keeps no session from its rollup, which
    /// doesn't read it: it is left as it was, said, and backed off (#244).
    #[test]
    fn a_failing_model_rebuild_backs_off_and_costs_no_session_its_rollup() {
        const OLD_ROLES: &str = "SELECT count(*) FROM agents WHERE role = 'marker'";
        for raise in ["ABORT", "ROLLBACK"] {
            let mut s1 = S1::new(&format!("model-fails-{raise}"));
            s1.stale(0);
            s1.sql(
                "UPDATE meta SET value = '0' WHERE key = 'model';
                 UPDATE agents SET role = 'marker';",
            );
            fail_step(&s1, Step::Model, raise);
            let t0 = Instant::now();
            if raise == "ROLLBACK" {
                assert!(s1.store.settle(SLICE, t0).is_err(), "it took all with it");
            }
            assert_eq!(s1.store.settle(SLICE, t0), Ok(false), "{raise}");
            assert_eq!((s1.one(STALE), s1.one(OLD_ROLES)), (0, 1), "{raise}");
            assert_eq!(step_behind(&s1), Some((Step::Model, "lorem".into())));
            let t1 = s1.store.next_retry().expect("backed off");
            assert!((t0 + FIRST..t0 + 2 * FIRST).contains(&t1));

            let again = s1.store.settle(SLICE, t1);
            assert_eq!(again.is_err(), raise == "ROLLBACK", "tried again");
            let t2 = s1.store.next_retry().expect("backed off");
            assert!((t1 + 2 * FIRST..t1 + 3 * FIRST).contains(&t2), "doubled");
            heal_step(&s1);
            assert_eq!(s1.store.settle(SLICE, t1), Ok(false));
            assert_eq!(s1.one(OLD_ROLES), 1, "not before its backoff ran out");
            assert_eq!(s1.store.settle(SLICE, t2), Ok(true), "rebuilt");
            assert_eq!((s1.one(OLD_ROLES), step_behind(&s1)), (0, None));
            assert_eq!(s1.store.settle(SLICE, t2), Ok(false), "once");
            assert_eq!(s1.store.next_retry(), None);
        }
    }

    /// A slow step that fails is backed off from its failure, not its start,
    /// or one longer than its wait would run again at once.
    #[test]
    fn a_slow_step_backs_off_from_when_it_failed() {
        const TOOK: Duration = Duration::from_millis(30);
        let mut s1 = S1::new("step-slow");
        s1.store.set_retry_after(FIRST);
        let t0 = Instant::now();
        let tx = s1.store.transaction().expect("begun");
        let did = tx.step(Step::Model, t0, |_| {
            std::thread::sleep(TOOK);
            Err(rusqlite::Error::InvalidQuery)
        });
        assert_eq!(did, Ok(None));
        tx.commit().expect("committed");
        assert!(s1.store.next_retry() >= Some(t0 + TOOK + FIRST));
    }

    /// The end of a re-read that fails undoes none of the events read before
    /// it, whatever the budget.
    #[test]
    fn a_re_read_whose_end_fails_keeps_what_it_read() {
        let mut s1 = S1::outdated("re-read-end-fails");
        s1.sql(
            "CREATE TRIGGER fail_step BEFORE INSERT ON meta
             WHEN NEW.key = 'rollup' AND NEW.value NOT LIKE '%@%'
             BEGIN SELECT RAISE(ABORT, 'lorem'); END;",
        );
        s1.reopen_pending();
        s1.store.set_retry_after(FIRST);
        let t0 = Instant::now();
        while s1.store.settle(SLICE, t0).expect("goes on") {}
        assert_eq!(step_behind(&s1), Some((Step::Reread, "lorem".into())));
        assert_eq!((s1.one(UNREAD), s1.one(STALE)), (0, 0));
    }

    /// A re-read that can't go on holds up only the sessions it has not
    /// reached, whose figures would mix two builds' (#143): one it is
    /// through with, or stored since it began, is rolled up (#244).
    #[test]
    fn a_failing_re_read_backs_off_and_holds_up_only_the_sessions_it_has_not_reached() {
        const RUN: &str = "SELECT ifnull(run_ms, -1) FROM sessions WHERE session_id = ";
        let mut s1 = S1::outdated("re-read-fails");
        s1.sql(
            r#"INSERT INTO sessions (session_id, path, run_ms) VALUES ('s2', '/p/s2', 99);
               INSERT INTO events (session_id, type, timestamp, file, byte_offset, raw)
               VALUES ('s2', 'user', '2026-10-03T10:00:00.000Z', '/p/s2', 0,
                   '{"type":"user","message":{"content":"Lorem."}}');
               UPDATE meta SET value = '0' WHERE key = 'model';"#,
        );
        fail_step(&s1, Step::Reread, "ABORT");
        s1.reopen_pending();
        s1.store.set_retry_after(FIRST);
        s1.stale(30);
        s1.sql(
            "INSERT INTO sessions (session_id, path) VALUES ('s3', '/p/s3');
             INSERT INTO meta (key, value) VALUES ('rollup_stale:s3', '');
             INSERT INTO events (session_id, type, timestamp, file, byte_offset, raw, prompt)
             VALUES ('s3', 'user', '2026-10-03T10:00:00.000Z', '/p/s3', 0, '{}', 1);",
        );
        let run = |s1: &S1, sid: &str| s1.one(&format!("{RUN}'{sid}'"));
        let t0 = Instant::now();
        // s2's record, then s1's last, each a slice.
        for _ in 0..2 {
            assert_eq!(s1.store.settle(Duration::ZERO, t0), Ok(true));
        }
        assert_eq!(run(&s1, "s2"), 99, "rolled up once the re-read is over");
        assert_eq!(s1.store.settle(Duration::ZERO, t0), Ok(true), "s2 or s3");
        assert_eq!(s1.store.settle(Duration::ZERO, t0), Ok(false), "the other");
        let runs = ["s1", "s2", "s3"].map(|sid| run(&s1, sid));
        assert_eq!(runs, [99, 0, 0]);
        assert_eq!((s1.one(STALE), s1.one(UNREAD)), (1, 2));
        assert_eq!(step_behind(&s1), Some((Step::Reread, "lorem".into())));
        let t1 = s1.store.next_retry().expect("backed off");
        assert!((t0 + FIRST..t0 + 2 * FIRST).contains(&t1));

        heal_step(&s1);
        assert_eq!(s1.store.settle(SLICE, t0), Ok(false));
        assert_eq!(s1.one(UNREAD), 2, "not before its backoff ran out");
        while s1.store.settle(SLICE, t1).expect("goes on") {}
        assert_eq!((s1.one(STALE), s1.one(UNREAD)), (0, 0));
        assert_eq!((run(&s1, "s1"), step_behind(&s1)), (0, None));
        assert_eq!(
            s1.one("SELECT value = '0' FROM meta WHERE key = 'model'"),
            0
        );
    }

    /// A model that can't be rebuilt doesn't keep the re-read before it from
    /// ending, or it would keep every session from its rollup.
    #[test]
    fn a_re_read_ends_without_the_model_after_it() {
        let mut s1 = S1::outdated("re-read-then-model");
        s1.sql("UPDATE meta SET value = '0' WHERE key = 'model'");
        fail_step(&s1, Step::Model, "ABORT");
        s1.reopen_pending();
        while s1.store.settle(SLICE, Instant::now()).expect("settles") {}
        assert_eq!((s1.one(STALE), s1.one(UNREAD)), (0, 0));
        assert_eq!(step_behind(&s1), Some((Step::Model, "lorem".into())));
    }

    /// [`Store::open`] promises both steps done, so it fails with either.
    #[test]
    fn an_open_whose_upgrade_fails_fails() {
        for step in [Step::Reread, Step::Model] {
            let mut s1 = S1::outdated(&format!("open-{step:?}"));
            s1.sql("UPDATE meta SET value = '0' WHERE key = 'model'");
            fail_step(&s1, step, "ABORT");
            let db = s1.dir.join("strate.db");
            let e = Store::open(&db).err().expect("fails").to_string();
            assert!(e.contains("lorem"), "{step:?}: {e}");
            heal_step(&s1);
            s1.store = Store::open(&db).expect("goes on from there");
            assert_eq!((s1.one(STALE), s1.one(UNREAD)), (0, 0));
        }
    }

    /// What a re-read does after its last event, the edges and the version
    /// that closes it, waits for the next slice (#244). Its stale marks do not: they are there from its start (#143).
    #[test]
    fn the_end_of_a_re_read_is_a_slice_of_its_own() {
        const OPEN: &str = "SELECT count(*) FROM meta WHERE key = 'rollup' AND value LIKE '%@%'";
        let mut s1 = S1::outdated("re-read-end");
        s1.reopen_pending();
        for left in [2, 1, 0] {
            assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(true));
            assert_eq!((s1.one(UNREAD), s1.one(OPEN)), (left, 1));
            assert_eq!(s1.one(STALE), 1, "stale from its start");
        }
        assert_eq!(s1.store.roll_up_for(Duration::ZERO), Ok(true));
        assert_eq!(s1.one(OPEN), 0, "the end is a slice of its own");
        assert_eq!(s1.one(STALE), 1, "rolled up in a later one");
    }

    #[test]
    fn a_populated_v8_store_reads_its_messages_and_builds_message_edges_on_upgrade() {
        let dir = test_dir("store-v8-upgrade");
        let db = dir.join("strate.db");
        let mut v8 = Connection::open(&db).expect("v8 db");
        migrate::migrate(&mut v8, &migrate::MIGRATIONS[..8]).expect("v8");
        // Fully accounted by the build before rollup 4. The sender has no
        // director's name: any first messager parents a session (#107).
        v8.execute(
            "INSERT INTO meta (key, value) VALUES ('prices', ?1), ('tz', 'UTC'), ('rollup', '3')",
            [crate::cost::PRICES_JSON],
        )
        .expect("meta");
        v8.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('d1', '/p/d1.jsonl'),
                   ('u1', '/p/u1.jsonl');
               INSERT INTO agents (id, session_id, kind) VALUES (1, 'd1', 'orchestrator'),
                   (2, 'u1', 'orchestrator');
               INSERT INTO events (session_id, type, uuid, timestamp, file, byte_offset, raw)
               VALUES ('d1', 'user', 'd1-1', '2026-10-07T10:00:01.000Z', '/p/d1.jsonl', 0,
                       '{"type":"user","message":{"content":[{"type":"tool_result",
                         "tool_use_id":"toolu_1"}]},"toolUseResult":{"msg_id":"m1"}}'),
                      ('u1', 'user', 'u1-1', '2026-10-07T10:00:02.000Z', '/p/u1.jsonl', 0,
                       '{"type":"user","message":{"content":"Lorem."},
                         "origin":{"kind":"peer","msg_id":"m1","name":"lorem"}}');"#,
        )
        .expect("v8 rows");
        drop(v8);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let edges: Vec<(String, i64, i64)> = store
            .conn
            .prepare("SELECT kind, parent, child FROM edges")
            .expect("edges")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("edges");
        assert_eq!(edges, [("message".into(), 1, 2)]);
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, migrate::MIGRATIONS.len() as i64, "the latest");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v10_store_keeps_an_unanswered_permission_request_of_a_live_session_as_an_open_wait() {
        let dir = test_dir("store-v10-upgrade");
        let db = dir.join("strate.db");
        let mut v10 = Connection::open(&db).expect("v10 db");
        migrate::migrate(&mut v10, &migrate::MIGRATIONS[..10]).expect("v10");
        v10.execute_batch(
            "INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
             INSERT INTO agents (session_id, agent_id, kind, hook_state, hook_waiting_for,
                     hook_at_ms)
             VALUES ('s1', NULL, 'orchestrator', 'needs_you', 'Bash', 1000),
                    ('s1', 'a1', 'subagent', 'running', NULL, 900),
                    ('s1', 'a2', 'subagent', 'needs_you', NULL, 1200);
             -- s2 exited mid-prompt: its registry row is gone.
             INSERT INTO sessions (session_id, path) VALUES ('s2', '/p/s2.jsonl');
             INSERT INTO registry (key, kind, session_id, cwd, started_at_ms, status,
                     first_seen_ms, last_seen_ms, gone)
             VALUES ('pid:1:1', 'interactive', 's2', '/work/x', 1, 'waiting', 500, 1500, 1);
             INSERT INTO agents (session_id, agent_id, kind, hook_state, hook_waiting_for,
                     hook_at_ms)
             VALUES ('s2', NULL, 'orchestrator', 'needs_you', 'Bash', 1100);",
        )
        .expect("v10 rows");
        drop(v10);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        type Wait = (Option<String>, Option<String>, i64, Option<i64>);
        let waits: Vec<Wait> = store
            .conn
            .prepare(
                "SELECT a.agent_id, w.tool_name, w.start_ms, w.end_ms
                 FROM permission_waits AS w JOIN agents AS a ON a.id = w.agent
                 ORDER BY w.start_ms",
            )
            .expect("waits")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("waits");
        assert_eq!(
            waits,
            [
                (None, Some("Bash".into()), 1000, None),
                (Some("a2".into()), None, 1200, None),
            ]
        );
        let gone: Option<String> = store
            .conn
            .query_row(
                "SELECT hook_state FROM agents WHERE session_id = 's2' AND agent_id IS NULL",
                [],
                |r| r.get(0),
            )
            .expect("s2");
        assert_eq!(gone, None, "a gone session needs nothing");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v13_store_drops_the_unwritten_registry_columns_and_keeps_its_agents() {
        let dir = test_dir("store-v13-upgrade");
        let db = dir.join("strate.db");
        let mut v13 = Connection::open(&db).expect("v13 db");
        migrate::migrate(&mut v13, &migrate::MIGRATIONS[..13]).expect("v13");
        // A copy a build before #68 left on the first /clear link.
        v13.execute_batch(
            "INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
             INSERT INTO agents (session_id, kind, name, registry_name, registry_state)
             VALUES ('s1', 'orchestrator', 'lorem', 'ipsum', 'busy');",
        )
        .expect("v13 rows");
        drop(v13);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let columns: Vec<String> = store
            .conn
            .prepare("SELECT name FROM pragma_table_info('agents') WHERE name LIKE 'registry%'")
            .expect("columns")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("names");
        assert_eq!(columns, Vec::<String>::new());
        let name: String = store
            .conn
            .query_row("SELECT name FROM agents WHERE session_id = 's1'", [], |r| {
                r.get(0)
            })
            .expect("s1");
        assert_eq!(name, "lorem");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v18_teammate_typed_by_its_name_reads_teammate_after_upgrade() {
        // A build before #86 stored each teammate's name as its type. One
        // whose meta.json is gone is never rescanned, so the upgrade itself
        // retypes it; a typed teammate and a subagent are left alone.
        let dir = test_dir("store-v18-teammate-type");
        let db = dir.join("strate.db");
        let mut v18 = Connection::open(&db).expect("v18 db");
        migrate::migrate(&mut v18, &migrate::MIGRATIONS[..18]).expect("v18");
        v18.execute_batch(
            "INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
             INSERT INTO agents (session_id, agent_id, kind, name, agent_type) VALUES
                 ('s1', 'a1', 'teammate', 'lorem-mate', 'lorem-mate'),
                 ('s1', 'a2', 'teammate', 'ipsum-mate', 'reviewer'),
                 ('s1', 'a3', 'subagent', 'recon', 'recon');",
        )
        .expect("v18 rows");
        drop(v18);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let types: Vec<(String, String)> = store
            .conn
            .prepare("SELECT agent_id, agent_type FROM agents ORDER BY agent_id")
            .expect("types")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("types");
        let want = [("a1", "teammate"), ("a2", "reviewer"), ("a3", "recon")];
        assert_eq!(types, want.map(|(a, t)| (a.to_string(), t.to_string())));
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v19_store_drops_its_gear_and_keeps_its_other_rows() {
        // Strate v2 is visibility only (#106): stored gear rows go by design.
        let dir = test_dir("store-v19-drop-gear");
        let db = dir.join("strate.db");
        let mut v19 = Connection::open(&db).expect("v19 db");
        migrate::migrate(&mut v19, &migrate::MIGRATIONS[..19]).expect("v19");
        v19.execute_batch(
            "INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
             INSERT INTO agents (id, session_id, kind, name) VALUES (1, 's1', 'orchestrator', 'lorem');
             INSERT INTO gear_settings (agent, nudge_pct, hard_stop_pct) VALUES (1, 70, 90);",
        )
        .expect("v19 rows");
        drop(v19);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let gear: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE name LIKE 'gear%' ORDER BY name")
            .expect("schema")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("names");
        assert_eq!(gear, Vec::<String>::new(), "table, view and triggers gone");
        let name: String = store
            .conn
            .query_row("SELECT name FROM agents WHERE session_id = 's1'", [], |r| {
                r.get(0)
            })
            .expect("s1 kept");
        assert_eq!(name, "lorem");
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, migrate::MIGRATIONS.len() as i64, "the latest");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v20_store_gets_its_agent_model_built_on_upgrade_and_keeps_its_edges() {
        let dir = test_dir("store-v20-model");
        let db = dir.join("strate.db");
        let mut v20 = Connection::open(&db).expect("v20 db");
        migrate::migrate(&mut v20, &migrate::MIGRATIONS[..20]).expect("v20");
        // s2's orchestrator received m1, which s1's subagent a1 sent.
        v20.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl'),
                   ('s2', '/p/s2.jsonl');
               INSERT INTO agents (id, session_id, agent_id, kind, name, description) VALUES
                   (1, 's1', NULL, 'orchestrator', 'impl_issue_strate-5', NULL),
                   (2, 's1', 'a1', 'subagent', NULL, 'review_pr_strate-3'),
                   (3, 's2', NULL, 'orchestrator', NULL, NULL);
               INSERT INTO edges (id, kind, parent, child, tool_use_id) VALUES
                   (7, 'dispatch', 1, 2, 'toolu_1');
               INSERT INTO events (session_id, agent_id, type, uuid, timestamp, file,
                       byte_offset, raw)
               VALUES ('s1', 'a1', 'user', 'e1', '2026-10-20T10:00:01.000Z', '/p/a1.jsonl', 0,
                       '{"type":"user","message":{"content":[{"type":"tool_result",
                         "tool_use_id":"toolu_2"}]},"toolUseResult":{"msg_id":"m1"}}'),
                      ('s2', NULL, 'user', 'e2', '2026-10-20T10:00:02.000Z', '/p/s2.jsonl', 0,
                       '{"type":"user","message":{"content":"Lorem."},
                         "origin":{"kind":"peer","msg_id":"m1","name":"lorem"}}');"#,
        )
        .expect("v20 rows");
        drop(v20);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        type Row = (i64, Option<String>, Option<String>, Option<String>);
        let agents: Vec<Row> = store
            .conn
            .prepare(
                "SELECT a.id, a.role, c.key, a.own_charge_source FROM agents AS a
                 LEFT JOIN charges AS c ON c.id = a.own_charge ORDER BY a.id",
            )
            .expect("agents")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("agents");
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            agents,
            [
                (1, some("impl"), some("issue_strate-5"), some("name")),
                (2, some("review"), some("pr_strate-3"), some("name")),
                (3, None, None, None),
            ]
        );
        let edges: Vec<(i64, String, i64, i64, Option<String>)> = store
            .conn
            .prepare("SELECT id, kind, parent, child, tool_use_id FROM edges ORDER BY kind")
            .expect("edges")
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .expect("rows")
            .collect::<Result<_>>()
            .expect("edges");
        assert_eq!(edges.len(), 2, "{edges:?}");
        assert_eq!(
            edges[0],
            (7, "dispatch".into(), 1, 2, some("toolu_1")),
            "kept"
        );
        assert_eq!(
            (edges[1].1.as_str(), edges[1].2, edges[1].3),
            ("message", 2, 3)
        );
        let (holder, source): (i64, String) = store
            .conn
            .query_row(
                "SELECT holder, source FROM agent_charges WHERE agent = 3",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("s2's charge");
        assert_eq!(
            (holder, source.as_str()),
            (2, "parent"),
            "s2 takes a1's charge, by its message"
        );
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn the_writer_runs_wal_with_synchronous_normal_and_foreign_keys() {
        let dir = test_dir("store-pragmas");
        let store = Store::open(dir.join("strate.db")).expect("open");
        let pragma = |name: &str| -> String {
            store
                .conn
                .query_row(&format!("PRAGMA {name}"), [], |r| {
                    r.get::<_, rusqlite::types::Value>(0)
                })
                .map(|v| format!("{v:?}"))
                .expect(name)
        };
        assert_eq!(pragma("journal_mode"), "Text(\"wal\")");
        // NORMAL is 1.
        assert_eq!(pragma("synchronous"), "Integer(1)");
        assert_eq!(pragma("foreign_keys"), "Integer(1)");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_unknown_zone_is_refused_before_the_db_is_created() {
        let dir = test_dir("store-bad-zone");
        let db = dir.join("strate.db");
        let err = Store::open_in(&db, "Lorem/Ipsum")
            .err()
            .expect("unknown zone");
        assert!(
            matches!(&err, rusqlite::Error::SqliteFailure(_, Some(msg))
                if msg.contains("Lorem/Ipsum")),
            "{err:?}"
        );
        assert!(!db.exists());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn opening_a_v1_store_backfills_its_events_and_links_its_clear_chains() {
        let dir = test_dir("store-v1-upgrade");
        let db = dir.join("strate.db");
        let mut v1 = Connection::open(&db).expect("v1 db");
        migrate::migrate(&mut v1, &migrate::MIGRATIONS[..1]).expect("v1");
        // s2 is s1's /clear successor: its records name s1 as process root.
        v1.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl'),
                   ('s2', '/p/s2.jsonl');
               INSERT INTO agents (id, session_id, kind) VALUES (1, 's1', 'orchestrator'),
                   (2, 's2', 'orchestrator');
               INSERT INTO events (session_id, type, uuid, timestamp, file, byte_offset, raw)
               VALUES ('s1', 'user', 'u1', '2026-10-02T10:00:00.000Z', '/p/s1.jsonl', 0,
                       '{"type":"user","cwd":"/work/x","gitBranch":"main","session_id":"s1"}'),
                      ('s1', 'custom-title', NULL, NULL, '/p/s1.jsonl', 90,
                       '{"type":"custom-title","customTitle":"demo-1"}'),
                      ('s2', 'user', 'u2', '2026-10-02T11:00:00.000Z', '/p/s2.jsonl', 0,
                       '{"type":"user","cwd":"/work/x","session_id":"s1"}');"#,
        )
        .expect("v1 rows");
        drop(v1);

        let store = Store::open(&db).expect("upgrade");
        let sessions: Vec<(String, String, String)> = store
            .conn
            .prepare("SELECT session_id, process_root, started_at FROM sessions ORDER BY 1")
            .expect("sessions")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("sessions");
        let link = |s: &str, at: &str| (s.to_string(), "s1".to_string(), at.to_string());
        assert_eq!(
            sessions,
            [
                link("s1", "2026-10-02T10:00:00.000Z"),
                link("s2", "2026-10-02T11:00:00.000Z")
            ]
        );
        let (cwd, edge): (String, (i64, i64)) = store
            .conn
            .query_row(
                "SELECT (SELECT cwd FROM events WHERE uuid = 'u1'), parent, child FROM edges
                 WHERE kind = 'continuation'",
                [],
                |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))),
            )
            .expect("linked");
        assert_eq!((cwd.as_str(), edge), ("/work/x", (1, 2)));
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v21_store_drops_its_workstreams_and_keeps_its_rows() {
        let dir = test_dir("store-v21-drop-workstreams");
        let db = dir.join("strate.db");
        let mut v21 = Connection::open(&db).expect("v21 db");
        migrate::migrate(&mut v21, &migrate::MIGRATIONS[..21]).expect("v21");
        // A grouped store: a workstream merged into another, a segment that
        // a subagent and an audit cell point at, and a directs edge.
        v21.execute_batch(
            "INSERT INTO workstreams (id, name) VALUES (1, 'demo-1'), (2, 'demo-2');
             UPDATE workstreams SET merged_into = 1 WHERE id = 2;
             INSERT INTO sessions (session_id, path, workstream_id) VALUES
                 ('s1', '/p/s1.jsonl', 2), ('s2', '/p/s2.jsonl', NULL);
             INSERT INTO segments (id, session_id, start_offset, workstream_id) VALUES
                 (10, 's1', 0, 2);
             INSERT INTO agents (id, session_id, agent_id, kind, segment_id) VALUES
                 (1, 's1', NULL, 'orchestrator', NULL), (2, 's1', 'a1', 'subagent', 10),
                 (3, 's2', NULL, 'orchestrator', NULL);
             INSERT INTO directs (child, parent, msg_id) VALUES ('s2', 's1', 'm1');
             INSERT INTO audit_cells (session_id, agent_id, segment_id, day, wall_ms, active_ms,
                     wait_ms, unpriced, input_tokens, output_tokens, cache_read_tokens,
                     cache_write_tokens)
             VALUES ('s1', 'a1', 10, '2026-10-20', 5, 5, 0, 0, 0, 0, 0, 0);",
        )
        .expect("v21 rows");
        drop(v21);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let schema: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE name LIKE '%workstream%' OR name LIKE '%segment%' OR name LIKE 'directs%'
                 ORDER BY name",
            )
            .expect("schema")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("names");
        assert_eq!(
            schema,
            Vec::<String>::new(),
            "tables, views and indexes gone"
        );
        let columns: i64 = store
            .conn
            .query_row(
                "SELECT (SELECT count(*) FROM pragma_table_info('agents')
                         WHERE name = 'segment_id')
                     + (SELECT count(*) FROM pragma_table_info('sessions')
                         WHERE name = 'workstream_id')
                     + (SELECT count(*) FROM pragma_table_info('audit_cells')
                         WHERE name = 'segment_id')",
                [],
                |r| r.get(0),
            )
            .expect("columns");
        assert_eq!(columns, 0, "no column names a segment or workstream");
        let agents: i64 = store
            .conn
            .query_row("SELECT count(*) FROM agents", [], |r| r.get(0))
            .expect("agents");
        assert_eq!(agents, 3, "every agent kept");
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, migrate::MIGRATIONS.len() as i64, "the latest");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_v22_store_derives_its_launches_and_dispatch_results_on_upgrade() {
        let dir = test_dir("store-v22-every-lane");
        let db = dir.join("strate.db");
        let mut v22 = Connection::open(&db).expect("v22 db");
        migrate::migrate(&mut v22, &migrate::MIGRATIONS[..22]).expect("v22");
        // s1 dispatched w1 in the background and ran `claude --bg`, which
        // printed s2's short id: s2's only link is that launch.
        v22.execute_batch(
            r#"INSERT INTO sessions (session_id, path, started_at) VALUES
                   ('s1', '/p/s1.jsonl', '2026-10-20T10:00:00.000Z'),
                   ('s2', '/p/s2.jsonl', '2026-10-20T10:01:05.000Z');
               INSERT INTO agents (id, session_id, agent_id, kind) VALUES
                   (1, 's1', NULL, 'orchestrator'), (2, 's1', 'w1', 'subagent'),
                   (3, 's2', NULL, 'orchestrator');
               INSERT INTO edges (id, kind, parent, child, tool_use_id) VALUES
                   (7, 'dispatch', 1, 2, 'toolu_w1');
               INSERT INTO registry (key, kind, session_id, bg_id, cwd, started_at_ms,
                       first_seen_ms, last_seen_ms)
               VALUES ('bg:abcd1234', 'background', 's2', 'abcd1234', '/work/x', 1, 1, 1);
               INSERT INTO events (session_id, agent_id, type, uuid, timestamp, file,
                       byte_offset, raw, tool_uses, tool_results)
               VALUES ('s1', NULL, 'user', 'e1', '2026-10-20T10:00:30.000Z', '/p/s1.jsonl', 0,
                       '{"type":"user","message":{"content":[{"type":"tool_result",
                         "tool_use_id":"toolu_w1","content":"Lorem."}]},
                         "toolUseResult":{"status":"async_launched"}}', NULL, '["toolu_w1"]'),
                      ('s1', NULL, 'assistant', 'e2', '2026-10-20T10:01:00.000Z',
                       '/p/s1.jsonl', 100,
                       '{"type":"assistant","message":{"content":[{"type":"tool_use",
                         "id":"toolu_l1","name":"Bash",
                         "input":{"command":"claude --bg -n lorem"}}]}}',
                       '[["toolu_l1","Bash"]]', NULL),
                      ('s1', NULL, 'user', 'e3', '2026-10-20T10:01:01.000Z', '/p/s1.jsonl', 200,
                       '{"type":"user","message":{"content":[{"type":"tool_result",
                         "tool_use_id":"toolu_l1","content":"Started abcd1234."}]}}',
                       NULL, '["toolu_l1"]');"#,
        )
        .expect("v22 rows");
        drop(v22);

        let store = Store::open_in(&db, "UTC").expect("upgrade");
        let launch: (i64, String, Option<String>, Option<String>) = store
            .conn
            .query_row(
                "SELECT agent, tool_use_id, name, result FROM launches",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("one launch");
        assert_eq!(
            launch,
            (
                1,
                "toolu_l1".into(),
                Some("lorem".into()),
                Some("Started abcd1234.".into())
            )
        );
        let model = views::agent_model(&store.conn).expect("model");
        let s2 = model.iter().find(|a| a.id == 3).expect("s2");
        assert_eq!(
            (s2.parent, s2.parent_via.as_deref()),
            (Some(1), Some("launch"))
        );
        let w1 = model.iter().find(|a| a.id == 2).expect("w1");
        assert_eq!((w1.finished, w1.background), (false, true));
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, migrate::MIGRATIONS.len() as i64, "the latest");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn charge_costs_sum_each_request_under_its_agents_effective_charge() {
        let dir = test_dir("store-charge-costs");
        let store = Store::open_in(dir.join("strate.db"), "UTC").expect("open");
        // a1 has its own charge; a2 takes its dispatcher a1's; the
        // orchestrator and the request with no agent row are Unlinked. k3
        // streamed twice (its fuller record counts, once); k4 is unpriced.
        store
            .conn
            .execute_batch(
                "INSERT INTO charges (id, key, kind, repo, number) VALUES
                     (7, 'issue_demo-5', 'issue', 'demo', 5);
                 INSERT INTO sessions (session_id) VALUES ('s1');
                 INSERT INTO agents (id, session_id, agent_id, kind, own_charge,
                         own_charge_source) VALUES
                     (1, 's1', NULL, 'orchestrator', NULL, NULL),
                     (2, 's1', 'a1', 'subagent', 7, 'name'),
                     (3, 's1', 'a2', 'subagent', NULL, NULL);
                 INSERT INTO edges (kind, parent, child, tool_use_id) VALUES
                     ('dispatch', 2, 3, 't1');
                 INSERT INTO events (session_id, agent_id, file, byte_offset, raw, request_key,
                         usage, output_tokens, cost_usd) VALUES
                     ('s1', NULL, 'p', 0, '{}', 'k1', '{}', 1, 1.0),
                     ('s1', 'a1', 'a1', 0, '{}', 'k2', '{}', 1, 2.0),
                     ('s1', 'a2', 'a2', 0, '{}', 'k3', '{}', 1, 4.0),
                     ('s1', 'a2', 'a2', 10, '{}', 'k3', '{}', 9, 8.0),
                     ('s1', 'a2', 'a2', 20, '{}', 'k4', '{}', 1, NULL),
                     ('s1', 'gone', 'g', 0, '{}', 'k5', '{}', 1, 16.0);",
            )
            .expect("rows");
        let costs: Vec<(Option<i64>, Option<f64>, i64)> = store
            .conn
            .prepare("SELECT charge, cost_usd, unpriced FROM charge_costs ORDER BY charge")
            .expect("costs")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("costs");
        assert_eq!(costs, [(None, Some(17.0), 0), (Some(7), Some(10.0), 1)]);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn opening_a_v2_store_accounts_it_and_a_new_price_list_reaccounts() {
        let dir = test_dir("store-v2-upgrade");
        let db = dir.join("strate.db");
        let mut v2 = Connection::open(&db).expect("v2 db");
        migrate::migrate(&mut v2, &migrate::MIGRATIONS[..2]).expect("v2");
        v2.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
               INSERT INTO agents (session_id, kind) VALUES ('s1', 'orchestrator');
               INSERT INTO events (session_id, type, uuid, timestamp, file, byte_offset, raw)
               VALUES ('s1', 'user', 'u1', '2026-10-03T10:00:00.000Z', '/p/s1.jsonl', 0,
                       '{"type":"user","message":{"content":"Lorem."}}'),
                      ('s1', 'assistant', 'u2', '2026-10-03T10:00:30.000Z', '/p/s1.jsonl', 50,
                       '{"type":"assistant","requestId":"req_1","message":{"model":"claude-haiku-4-5",
                         "usage":{"input_tokens":1000,"output_tokens":200}}}');"#,
        )
        .expect("v2 rows");
        drop(v2);

        let rollup = |store: &Store| -> (f64, i64, i64) {
            store
                .conn
                .query_row(
                    "SELECT s.cost_usd, s.run_ms, a.context_tokens FROM sessions AS s
                     JOIN agents AS a ON a.session_id = s.session_id",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .expect("rollup")
        };
        let store = Store::open(&db).expect("upgrade");
        // haiku: (1000 * 1 + 200 * 5) / 1e6 = $0.002; records 30 s apart;
        // depth 1000 input.
        let (usd, run_ms, depth) = rollup(&store);
        assert!((usd - 0.002).abs() < 1e-12, "{usd}");
        assert_eq!((run_ms, depth), (30_000, 1000));

        // Priced with another list: open re-accounts.
        store
            .conn
            .execute_batch(
                "UPDATE meta SET value = 'stale' WHERE key = 'prices';
                 UPDATE events SET cost_usd = 99 WHERE cost_usd IS NOT NULL;
                 UPDATE sessions SET cost_usd = 99;",
            )
            .expect("stale");
        drop(store);
        let store = Store::open(&db).expect("reopen");
        assert!((rollup(&store).0 - 0.002).abs() < 1e-12);

        // At the current list, open leaves the rollups alone.
        store
            .conn
            .execute("UPDATE sessions SET cost_usd = 99", [])
            .expect("marker");
        drop(store);
        let store = Store::open(&db).expect("reopen");
        assert_eq!(rollup(&store).0, 99.0);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_pricing_logic_change_alone_reprices_stored_events() {
        let dir = test_dir("store-pricing-logic");
        let db = dir.join("strate.db");
        let mut v2 = Connection::open(&db).expect("v2 db");
        migrate::migrate(&mut v2, &migrate::MIGRATIONS[..2]).expect("v2");
        v2.execute_batch(
            r#"INSERT INTO sessions (session_id, path) VALUES ('s1', '/p/s1.jsonl');
               INSERT INTO agents (session_id, kind) VALUES ('s1', 'orchestrator');
               INSERT INTO events (session_id, type, uuid, timestamp, file, byte_offset, raw)
               VALUES ('s1', 'assistant', 'u2', '2026-10-03T10:00:30.000Z', '/p/s1.jsonl', 0,
                       '{"type":"assistant","requestId":"req_1","message":{"model":"claude-haiku-4-5",
                         "usage":{"input_tokens":1000,"output_tokens":200}}}');"#,
        )
        .expect("v2 rows");
        drop(v2);
        let cost = |store: &Store| -> f64 {
            store
                .conn
                .query_row("SELECT cost_usd FROM events WHERE uuid = 'u2'", [], |r| {
                    r.get(0)
                })
                .expect("cost")
        };
        let store = Store::open(&db).expect("account");
        assert!((cost(&store) - 0.002).abs() < 1e-12);

        // Same prices.json bytes, but accounted by older pricing logic.
        store
            .conn
            .execute_batch(
                "UPDATE meta SET value = 'older' WHERE key = 'pricing_logic';
                 UPDATE events SET cost_usd = 99;",
            )
            .expect("stale logic");
        drop(store);
        let store = Store::open(&db).expect("reopen");
        assert!((cost(&store) - 0.002).abs() < 1e-12, "{}", cost(&store));

        // At the current logic, open leaves the stored $ alone.
        store
            .conn
            .execute("UPDATE events SET cost_usd = 99", [])
            .expect("marker");
        drop(store);
        let store = Store::open(&db).expect("reopen");
        assert_eq!(cost(&store), 99.0);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
