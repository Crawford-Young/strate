//! Cost and time in the store (#14). [`fields`] reads what accounting needs
//! from each record as it is inserted. Rollups are a pure function of the
//! stored events, recomputed for every session a batch touches: in the
//! batch's transaction, or once at the end of a catch-up burst for the
//! sessions its batches marked stale ([`defer`], #114). So re-ingest is
//! idempotent and an incremental build converges to a cold one. A stale
//! session's mark is its own, so the views that show a tab's $ sum the
//! requests of that session alone and read the others' rollups (#255).
//! Every function runs inside the caller's transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Once;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{Result, migrate, model, transcript};
use crate::cost::{self, SYNTHETIC, Usage, truthy};
use crate::health::{CostsBehind, WriteError};
use crate::time::{self, Cat, IDLE_GAP_MS, Record, Split, Timed};

/// The accounting columns of one event (see `0003_cost_time.sql`,
/// `0008_performance.sql`, `0009_directs.sql` and `0026_peer_messages.sql`).
#[derive(Debug, Default, PartialEq)]
pub(super) struct Fields {
    pub request_key: Option<String>,
    pub model: Option<String>,
    pub usage: Option<String>,
    pub output_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    pub tool_uses: Option<String>,
    pub tool_results: Option<String>,
    pub prompt: Option<bool>,
    pub notification_task: Option<String>,
    pub notification_status: Option<String>,
    pub message_to: Option<String>,
    pub api_error: Option<String>,
    pub sent_msg_id: Option<String>,
    pub peer_msg_id: Option<String>,
    pub peer_name: Option<String>,
    /// How many peer messages the record holds ([`transcript::peer_messages`],
    /// #179, #197); `None` for none, so the partial index holds only them.
    pub peer_message: Option<i64>,
}

impl Fields {
    fn notified(text: Option<&str>) -> Self {
        let (task, status) = text.and_then(notification).unzip();
        Self {
            notification_task: task,
            notification_status: status,
            ..Self::default()
        }
    }
}

/// Reads one record's accounting fields, as audit-lib's `add` and
/// `timeRecord` read them, plus its task notification, SendMessage targets,
/// API error and the msg_id of a cross-session message it sent or received.
pub(super) fn fields(value: &Value) -> Fields {
    match value["type"].as_str() {
        Some("assistant") => assistant_fields(value),
        Some("user") => user_fields(value),
        Some("queue-operation") => Fields::notified(value["content"].as_str()),
        Some("attachment") if value["attachment"]["type"] == "queued_command" => {
            Fields::notified(value["attachment"]["prompt"].as_str())
        }
        _ => Fields::default(),
    }
}

fn blocks(value: &Value) -> &[Value] {
    value["message"]["content"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
}

fn assistant_fields(value: &Value) -> Fields {
    let message = &value["message"];
    let tool_uses = || blocks(value).iter().filter(|b| b["type"] == "tool_use");
    let request_key = [&value["requestId"], &message["id"], &value["uuid"]]
        .into_iter()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .map(str::to_string);
    let uses: Vec<Value> = tool_uses()
        .filter_map(|b| {
            let id = b["id"].as_str().filter(|s| !s.is_empty())?;
            Some(json!([id, b["name"].as_str()]))
        })
        .collect();
    let to: Vec<&str> = tool_uses()
        .filter(|b| b["name"] == "SendMessage")
        .filter_map(|b| b["input"]["to"].as_str().filter(|s| !s.is_empty()))
        .collect();
    let usage = &message["usage"];
    let model = message["model"]
        .as_str()
        .filter(|m| !m.is_empty() && *m != SYNTHETIC && usage.is_object());
    let tokens = Usage::from_json(usage);
    Fields {
        request_key,
        model: model.map(str::to_string),
        usage: model.map(|_| usage.to_string()),
        output_tokens: model.map(|_| i64::try_from(tokens.output).unwrap_or(i64::MAX)),
        cost_usd: model.and_then(|m| cost::prices().price(&tokens, m)),
        tool_uses: (!uses.is_empty()).then(|| Value::from(uses).to_string()),
        message_to: (!to.is_empty()).then(|| json!(to).to_string()),
        api_error: truthy(&value["isApiErrorMessage"]).then(|| api_error(value).to_string()),
        ..Fields::default()
    }
}

/// An API error's kind, by its text: Claude Code reports an over-long
/// context as "Prompt is too long".
fn api_error(value: &Value) -> &'static str {
    let text = message_text(value).to_ascii_lowercase();
    if text.contains("prompt is too long") {
        "prompt_too_long"
    } else {
        "other"
    }
}

fn user_fields(value: &Value) -> Fields {
    let results: Vec<Option<&str>> = blocks(value)
        .iter()
        .filter(|b| b["type"] == "tool_result")
        .map(|b| b["tool_use_id"].as_str())
        .collect();
    let prompt = (results.is_empty() && !truthy(&value["isMeta"])).then(|| is_human(value));
    // A prompt nobody typed may be a task notification.
    let text = (prompt == Some(false)).then(|| message_text(value));
    let id = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let origin = &value["origin"];
    let peer = origin["kind"] == "peer";
    Fields {
        tool_results: (!results.is_empty()).then(|| json!(results).to_string()),
        prompt,
        sent_msg_id: id(&value["toolUseResult"]["msg_id"]),
        peer_msg_id: peer.then(|| id(&origin["msg_id"])).flatten(),
        peer_name: peer.then(|| id(&origin["name"])).flatten(),
        peer_message: Some(transcript::peer_messages(value) as i64).filter(|&n| n > 0),
        ..Fields::notified(text.as_deref())
    }
}

/// The `<task-id>` and `<status>` of a text that is a task notification
/// (starts with one); `None` for anything else, a notification quoted in
/// prose or one with no status.
fn notification(text: &str) -> Option<(String, String)> {
    let body = text.trim_start().strip_prefix("<task-notification>")?;
    let body = body.split("</task-notification>").next().unwrap_or(body);
    let tag = |name: &str| {
        let (_, rest) = body.split_once(&format!("<{name}>"))?;
        let (inner, _) = rest.split_once(&format!("</{name}>"))?;
        Some(inner.trim().to_string()).filter(|s| !s.is_empty())
    };
    Some((tag("task-id")?, tag("status")?))
}

/// A record's message text: its string content, or its text parts joined.
fn message_text(value: &Value) -> String {
    match &value["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|p| p.as_str().or_else(|| p["text"].as_str()).unwrap_or(""))
            .collect(),
        _ => String::new(),
    }
}

/// A typed prompt, not a background agent's task notification: by
/// `origin.kind` when the record has one, else by its text.
fn is_human(value: &Value) -> bool {
    let kind = &value["origin"]["kind"];
    if truthy(kind) {
        return kind == "human";
    }
    !message_text(value)
        .trim_start()
        .starts_with("<task-notification")
}

/// The sessions a batch of `session_id` can change: its own, and any other
/// holding a record of one of the batch's requests (`keys`), whose share of
/// that request may have moved.
pub(super) fn touched(
    conn: &Connection,
    session_id: &str,
    keys: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::from([session_id.to_string()]);
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT session_id FROM events WHERE request_key = ?1 AND usage IS NOT NULL",
    )?;
    for key in keys {
        for sid in stmt.query_map([key], |r| r.get::<_, String>(0))? {
            out.insert(sid?);
        }
    }
    Ok(out)
}

/// The meta key prefix marking a session whose stored events moved since
/// its rollup: `rollup_stale:<session_id>` (#114).
const STALE: &str = "rollup_stale:";

/// The meta key marking `session_id` stale.
pub(super) fn stale_key(session_id: &str) -> String {
    format!("{STALE}{session_id}")
}

/// Every stale session's id, sorted.
pub(super) fn stale(conn: &Connection) -> Result<Vec<String>> {
    conn.prepare_cached(
        "SELECT substr(key, length(?1) + 1) FROM meta
         WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
    )?
    .query_map([STALE], |r| r.get(0))?
    .collect()
}

/// Marks the given sessions stale, for [`roll_up_stale`]: a catch-up
/// batch leaves its rollups to the end of the burst. The mark commits with
/// the batch, so one left by an exit is rolled up in the next run.
pub(super) fn defer<'a>(conn: &Connection, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut stmt =
        conn.prepare_cached("INSERT OR IGNORE INTO meta (key, value) VALUES (?1, '')")?;
    for id in ids {
        stmt.execute([stale_key(id)])?;
    }
    Ok(())
}

/// [`defer`] for every session.
fn defer_all(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) SELECT ?1 || session_id, '' FROM sessions",
        [STALE],
    )
    .map(drop)
}

/// Recomputes every session marked stale ([`rollup`]) whose retry is due
/// at `now` ([`Retries::due`]), starting none once `budget` is spent but
/// always one; returns how many it recomputed and whether any due session
/// is left. One with an event a re-read under way has yet to read waits for
/// that: its figures would mix two builds' (#143).
pub(super) fn roll_up_stale(
    conn: &Connection,
    retries: &mut Retries,
    now: Instant,
    budget: Duration,
) -> Result<(usize, bool)> {
    let started = Instant::now();
    let ids = stale(conn)?;
    // One no longer stale has nothing left to retry.
    retries.failing.retain(|id, _| ids.contains(id));
    let due: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| retries.due(id, now))
        .collect();
    let due = match reread_from(conn)? {
        Some(from) => through_with(conn, due, from)?,
        None => due,
    };
    let mut taken = 0;
    let slice = due.iter().copied().take_while(|_| {
        let take = taken == 0 || started.elapsed() < budget;
        taken += usize::from(take);
        take
    });
    let done = rollup(conn, slice, retries, now)?;
    Ok((done, taken < due.len()))
}

/// Those of `ids` with no event up to `from`.
fn through_with<'a>(conn: &Connection, ids: Vec<&'a str>, from: i64) -> Result<Vec<&'a str>> {
    let mut unread = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM events WHERE session_id = ?1 AND id <= ?2)",
    )?;
    let mut through = Vec::new();
    for id in ids {
        if !unread.query_row(params![id, from], |r| r.get(0))? {
            through.push(id);
        }
    }
    Ok(through)
}

/// Recomputes the rollups and audit cells of the given sessions and their
/// agents, with days in the zone under meta `tz`, and clears their stale
/// marks; returns how many it recomputed. Each session is recomputed under
/// its own savepoint (#146): one that fails at `now` is rolled back to its
/// last rollup, marked stale and backed off ([`Retries`]), and fails
/// neither the others nor the caller's transaction. Only a failure that
/// ends the transaction itself (the savepoint is gone) is returned; it
/// backs its session off too.
pub(super) fn rollup<'a>(
    conn: &Connection,
    ids: impl IntoIterator<Item = &'a str>,
    retries: &mut Retries,
    now: Instant,
) -> Result<usize> {
    let tz = zone(conn)?;
    let mut done = 0;
    for id in ids {
        conn.execute_batch("SAVEPOINT rollup")?;
        let recomputed = session(conn, id, &tz).and_then(|()| {
            conn.prepare_cached("DELETE FROM meta WHERE key = ?1")?
                .execute([stale_key(id)])
                .map(drop)
        });
        match recomputed {
            Ok(()) => {
                retries.succeeded(id);
                done += 1;
            }
            Err(e) => {
                let starts = retries.failed(id, now, (&e).into());
                // A failure that rolled back the whole transaction took the
                // savepoint with it; its "no such savepoint" would hide `e`.
                if conn.execute_batch("ROLLBACK TO rollup").is_err() {
                    return Err(e);
                }
                defer(conn, [id])?;
                if starts {
                    (retries.log)(&format!(
                        "strate: rollup of session {id} failed; it keeps its last rollup: {e}"
                    ));
                }
            }
        }
        conn.execute_batch("RELEASE rollup")?;
    }
    Ok(done)
}

/// The wait after a session's first failed rollup ([`Retries`]).
const RETRY_FIRST: Duration = Duration::from_secs(1);
/// The longest wait between retries of a failing rollup.
const RETRY_CAP: Duration = Duration::from_secs(300);
/// The longest while the store takes no write at all ([`Cause::blocks`]), as
/// for the engine's owed writes: its notice stands until one is tried.
///
/// [`Cause::blocks`]: crate::health::Cause::blocks
const BLOCKED_CAP: Duration = Duration::from_secs(30);

/// When a session whose rollup failed is recomputed again (#173). It stays
/// marked stale, but a roll-up skips it until its stored events move (a
/// batch of its own, or one sharing a request with it: [`Self::touch`]),
/// or its backoff runs out: [`RETRY_FIRST`] after the first failure,
/// doubling with each failure in a row, at most [`RETRY_CAP`], or
/// [`BLOCKED_CAP`] while the store takes no write at all. So a failing
/// session still being written to is retried with each of its own batches,
/// since new events can change the result; the backoff only spares the
/// batches of other sessions. The engine wakes for the first backoff to run
/// out ([`Self::next`]); any roll-up after it retries the session. A
/// success forgets it. This lives in memory, so a new [`super::Store`]
/// tries every stale session at once. A session is logged as it
/// starts failing, so one that recovers and fails again is logged again
/// (#181).
#[derive(Debug)]
pub(super) struct Retries {
    first: Duration,
    failing: HashMap<String, Retry>,
    /// Where a failure is logged: stderr outside tests.
    log: fn(&str),
}

#[derive(Debug)]
struct Retry {
    /// Its last failure's error, and when it was.
    error: WriteError,
    failed: Instant,
    /// The wait after its last failure.
    after: Duration,
    /// When the backoff runs out; `None` once its events moved, which
    /// makes it due at the next roll-up.
    at: Option<Instant>,
}

impl Default for Retries {
    fn default() -> Self {
        Self::new(RETRY_FIRST)
    }
}

impl Retries {
    /// Backs a first failure off for `first` ([`RETRY_FIRST`] outside
    /// tests).
    pub(super) fn new(first: Duration) -> Self {
        Self {
            first,
            failing: HashMap::new(),
            log: |line| eprintln!("{line}"),
        }
    }

    /// Logs each failure that starts a run to `log` instead of stderr.
    #[cfg(test)]
    pub(super) fn logging_to(self, log: fn(&str)) -> Self {
        Self { log, ..self }
    }

    /// The wait `id`'s last failure backed it off for; `None` when it is
    /// not failing.
    #[cfg(test)]
    pub(super) fn wait(&self, id: &str) -> Option<Duration> {
        self.failing.get(id).map(|r| r.after)
    }

    /// Whether a roll-up at `now` recomputes `id`: it is not failing, its
    /// events moved since it failed, or its backoff ran out.
    pub(super) fn due(&self, id: &str, now: Instant) -> bool {
        self.failing
            .get(id)
            .is_none_or(|r| r.at.is_none_or(|at| now >= at))
    }

    /// These sessions' stored events moved: a failing one is due at the
    /// next roll-up, and keeps its backoff for its next failure.
    pub(super) fn touch<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        for id in ids {
            if let Some(retry) = self.failing.get_mut(id) {
                retry.at = None;
            }
        }
    }

    /// Records a rollup of `id` that failed at `now` with `error` and backs it off; whether
    /// this failure starts a run of them (the one to log).
    pub(super) fn failed(&mut self, id: &str, now: Instant, error: WriteError) -> bool {
        let first = self.first;
        let mut starts = false;
        let retry = self.failing.entry(id.to_string()).or_insert_with(|| {
            starts = true;
            Retry {
                error: error.clone(),
                failed: now,
                after: first,
                at: None,
            }
        });
        if !starts {
            retry.after *= 2;
        }
        let cap = if error.cause.blocks() {
            BLOCKED_CAP
        } else {
            RETRY_CAP
        };
        retry.after = retry.after.min(cap);
        retry.at = Some(now + retry.after);
        retry.error = error;
        retry.failed = now;
        starts
    }

    /// How many sessions are failing, and the latest error of theirs; `None`
    /// with none.
    pub(super) fn behind(&self) -> Option<CostsBehind> {
        // By id among those of one roll-up, so the same one is always told.
        let latest = self.failing.iter().max_by_key(|(id, r)| (r.failed, *id));
        latest.map(|(_, retry)| CostsBehind {
            sessions: self.failing.len(),
            error: retry.error.message.clone(),
        })
    }

    /// `id`'s last failure; `None` when it is not failing.
    pub(super) fn error(&self, id: &str) -> Option<&WriteError> {
        self.failing.get(id).map(|r| &r.error)
    }

    /// When the first backoff runs out.
    pub(super) fn next(&self) -> Option<Instant> {
        self.failing.values().filter_map(|r| r.at).min()
    }

    pub(super) fn succeeded(&mut self, id: &str) {
        self.failing.remove(id);
    }
}

/// The machine's IANA zone; UTC when it has none to name (a fixed offset
/// or a POSIX `TZ`), since meta `tz` stores a name. The fallback is logged
/// once per process.
pub(super) fn system_zone() -> String {
    static WARNED: Once = Once::new();
    TimeZone::try_system()
        .ok()
        .and_then(|tz| tz.iana_name().map(str::to_string))
        .unwrap_or_else(|| {
            WARNED.call_once(|| {
                eprintln!("strate: the system time zone has no IANA name; audit days are in UTC");
            });
            "UTC".to_string()
        })
}

/// The zone the stored days are in. [`owe`] writes meta `tz` before any
/// rollup, so the UTC fallback only covers a name this build cannot load.
pub(super) fn zone(conn: &Connection) -> Result<TimeZone> {
    Ok(meta(conn, "tz")?
        .and_then(|name| TimeZone::get(&name).ok())
        .unwrap_or(TimeZone::UTC))
}

pub(super) fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()
}

pub(super) fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute([key, value])?;
    Ok(())
}

/// What the stored fields and cells hold, under meta `rollup`. Bump it when
/// [`fields`] or the cells gain something a store accounted by an older
/// build lacks: a store at another version is re-read and recomputed once
/// ([`owe`]).
/// 2: `audit_cells.ask_ms`. 3: the notification, SendMessage and API-error
/// event columns and the agents' outcome, follow-ups and context peak (v8).
/// 4: the sent and peer msg_id event columns, and `directs` from them (v9).
/// 5: cells per (session, agent, day, model), no longer cut at `/rename`
/// windows (#107). 6: `events.peer_message` and `audit_cells.peer_messages`
/// (v26, #179).
const ROLLUP_VERSION: &str = "6";

/// A store another build has taken over: it says `message` as
/// [`Cause::TakenOver`](crate::health::Cause::TakenOver).
fn taken_over(message: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(crate::health::TAKEN_OVER),
        Some(message.to_owned()),
    )
}

/// The version in a stored `rollup`, `pricing_logic` or `model`.
fn number(stored: &str) -> Option<u64> {
    let version = stored
        .split_once('@')
        .map_or(stored, |(version, _)| version);
    version.parse().ok()
}

/// Refuses a store whose stored accounting is newer than this build's: a
/// later rollup, pricing-logic or model version, or a price list or window
/// table checked on a later day (every edit of either moves its
/// `verified`). This build would put its own, older figures over them.
pub(super) fn refuse_newer(conn: &Connection) -> Result<()> {
    let verified = |table: &str| -> Option<String> {
        let table: Value = serde_json::from_str(table).ok()?;
        Some(table.get("verified")?.as_str()?.to_owned())
    };
    let mut newer = false;
    for (key, own) in [
        ("rollup", ROLLUP_VERSION),
        ("pricing_logic", cost::PRICING_LOGIC_VERSION),
        ("model", model::MODEL_VERSION),
    ] {
        newer |= meta(conn, key)?.and_then(|v| number(&v)) > number(own);
    }
    for (key, own) in [
        ("prices", cost::PRICES_JSON),
        ("windows", cost::WINDOWS_JSON),
    ] {
        // The day of the same table is its own: no need to read either.
        newer |= meta(conn, key)?.is_some_and(|v| v != own && verified(&v) > verified(own));
    }
    if newer {
        return Err(taken_over(
            "A newer version of strate has updated this database, so only that version or a \
             later one can open it",
        ));
    }
    Ok(())
}

/// Refuses a write to a store that is no longer as [`owe`] left it: at this
/// build's schema, prices, windows and rollup version, and a model no newer
/// than its own. Another build has
/// opened it since, so what this one would write is priced or shaped for a
/// store that is gone, and stays wrong for good. For the start of every
/// write transaction, which the other build's own then waits out.
pub(super) fn still_ours(conn: &Connection) -> Result<()> {
    let refused = || taken_over("Another version of strate has taken over this database");
    let schema: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    // First: another schema may not have the rest where this one looks.
    if schema != migrate::MIGRATIONS.len() as i64 {
        return Err(refused());
    }
    let rollup = meta(conn, "rollup")?;
    let ours = rollup.as_deref().and_then(number) == number(ROLLUP_VERSION)
        && meta(conn, "pricing_logic")?.as_deref() == Some(cost::PRICING_LOGIC_VERSION)
        && meta(conn, "prices")?.as_deref() == Some(cost::PRICES_JSON)
        && meta(conn, "windows")?.as_deref() == Some(cost::WINDOWS_JSON)
        // An older one's is rebuilt in a step of its own, so it can stand.
        && meta(conn, "model")?.and_then(|v| number(&v)) <= number(model::MODEL_VERSION);
    if ours { Ok(()) } else { Err(refused()) }
}

/// Writes down what the store owes when it was last accounted by a build
/// with another price list, [`cost::PRICING_LOGIC_VERSION`] or
/// [`ROLLUP_VERSION`] (or by none), in another zone than `zone` (an IANA
/// name), or under another context-window table ([`cost::WINDOWS_JSON`]):
/// the first three a re-read of every event ([`reread`]) and the stale
/// marks, the others the stale marks alone. A re-read marks every session
/// from its start, since each slice moves stored $ under the rollups
/// (#143). It does none of that work. The marks and meta commit together,
/// so a stop at any point leaves the rest owed (#228). A store a newer
/// build has written is refused ([`refuse_newer`]).
pub(super) fn owe(conn: &Connection, zone: &str) -> Result<()> {
    refuse_newer(conn)?;
    let differs =
        |key, want: &str| -> Result<bool> { Ok(meta(conn, key)?.as_deref() != Some(want)) };
    let repriced = differs("prices", cost::PRICES_JSON)?
        || differs("pricing_logic", cost::PRICING_LOGIC_VERSION)?;
    if repriced || (reread_from(conn)?.is_none() && differs("rollup", ROLLUP_VERSION)?) {
        let newest: i64 =
            conn.query_row("SELECT ifnull(max(id), 0) FROM events", [], |r| r.get(0))?;
        set_reread_from(conn, newest)?;
        set_meta(conn, "prices", cost::PRICES_JSON)?;
        set_meta(conn, "pricing_logic", cost::PRICING_LOGIC_VERSION)?;
        if newest == 0 {
            // A new store: with nothing to read, both steps end here.
            reread(conn, Duration::ZERO)?;
            model::refresh(conn)?;
        }
    }
    // Also one an earlier build began, which marked them only at its end.
    if reread_from(conn)?.is_some() {
        defer_all(conn)?;
    }
    // context_pct and the context peaks divide by the window table, so a new
    // table needs the rollups again but not a re-read of the events (#156).
    if differs("tz", zone)? || differs("windows", cost::WINDOWS_JSON)? {
        defer_all(conn)?;
        set_meta(conn, "tz", zone)?;
        set_meta(conn, "windows", cost::WINDOWS_JSON)?;
    }
    Ok(())
}

/// The newest event a re-read has yet to read; `None` with none under way
/// at this rollup version. Meta `rollup` holds it as `<version>@<id>` until
/// the re-read ends, so to any build at another version, or from before
/// #228, the store is simply not at its own.
fn reread_from(conn: &Connection) -> Result<Option<i64>> {
    Ok(meta(conn, "rollup")?.and_then(|v| {
        v.strip_prefix(ROLLUP_VERSION)?
            .strip_prefix('@')?
            .parse()
            .ok()
    }))
}

fn set_reread_from(conn: &Connection, id: i64) -> Result<()> {
    set_meta(conn, "rollup", &format!("{ROLLUP_VERSION}@{id}"))
}

/// How many events a re-read loads at once.
const REREAD_PAGE: i64 = 100;

/// Goes on with the re-read the store owes, if any: re-reads events'
/// accounting fields from `raw`, starting none once `budget` is spent but
/// always one, and writes down where it stopped. Returns whether one was
/// owed. It goes from the newest event to the oldest, so it never reaches
/// one stored since it began, which has this build's fields. After the
/// oldest, in a call of its own, so that failing there undoes no event's
/// re-read, it rebuilds what reads those fields: the message edges, or nothing if another version
/// built the model, which is then rebuilt whole in a step of its own
/// ([`model::refresh`], #244). It leaves every session stale.
pub(super) fn reread(conn: &Connection, budget: Duration) -> Result<bool> {
    let Some(mut from) = reread_from(conn)? else {
        return Ok(false);
    };
    let started = Instant::now();
    let mut any = false;
    loop {
        let rows: Vec<(i64, String)> = conn
            .prepare_cached(
                "SELECT id, raw FROM events
                 WHERE id <= ?1 AND type IN ('assistant', 'user', 'queue-operation', 'attachment')
                 ORDER BY id DESC LIMIT ?2",
            )?
            .query_map([from, REREAD_PAGE], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        if rows.is_empty() {
            if any {
                set_reread_from(conn, from)?;
                return Ok(true);
            }
            if model::current(conn)? {
                model::messages(conn)?;
            }
            defer_all(conn)?;
            set_meta(conn, "rollup", ROLLUP_VERSION)?;
            return Ok(true);
        }
        for (id, raw) in rows {
            if any && started.elapsed() >= budget {
                set_reread_from(conn, id)?;
                return Ok(true);
            }
            reread_event(conn, id, &raw)?;
            any = true;
            from = id - 1;
        }
    }
}

fn reread_event(conn: &Connection, id: i64, raw: &str) -> Result<()> {
    let f = fields(&serde_json::from_str(raw).unwrap_or(Value::Null));
    conn.prepare_cached(
        "UPDATE events SET request_key = ?2, model = ?3, usage = ?4, output_tokens = ?5,
             cost_usd = ?6, tool_uses = ?7, tool_results = ?8, prompt = ?9,
             notification_task = ?10, notification_status = ?11, message_to = ?12,
             api_error = ?13, sent_msg_id = ?14, peer_msg_id = ?15, peer_name = ?16,
             peer_message = ?17
         WHERE id = ?1",
    )?
    .execute(params![
        id,
        f.request_key,
        f.model,
        f.usage,
        f.output_tokens,
        f.cost_usd,
        f.tool_uses,
        f.tool_results,
        f.prompt,
        f.notification_task,
        f.notification_status,
        f.message_to,
        f.api_error,
        f.sent_msg_id,
        f.peer_msg_id,
        f.peer_name,
        f.peer_message
    ])
    .map(drop)
}

/// A stored event as the time model reads it.
fn timed(
    at: &str,
    kind: Option<&str>,
    key: Option<String>,
    uses: Option<&str>,
    results: Option<&str>,
    prompt: Option<bool>,
) -> Option<Timed> {
    let at = time::parse_timestamp(at)?;
    let record = match kind {
        Some("assistant") => Record::Assistant {
            request: key,
            tool_uses: uses
                .and_then(|u| serde_json::from_str(u).ok())
                .unwrap_or_default(),
        },
        Some("user") => Record::User {
            tool_results: results
                .and_then(|r| serde_json::from_str(r).ok())
                .unwrap_or_default(),
            prompt,
        },
        _ => Record::Other,
    };
    Some(Timed { at, record })
}

/// A bucket's key: agent (`None`: the orchestrator) and local day. A
/// bucket stores one audit cell per model of its requests.
type BucketKey = (Option<String>, Option<String>);

/// The requests of one model in one bucket.
#[derive(Default)]
struct Requests {
    count: usize,
    /// The ordinal of the latest one, in time order.
    latest: usize,
    cost_usd: Option<f64>,
    unpriced: i64,
    /// Input, output, cache read, cache write.
    tokens: [i64; 4],
}

/// One (agent, day) bucket: its time, its peer messages and its requests
/// per model.
#[derive(Default)]
struct Bucket {
    /// Wall, active, wait and ask ms.
    time: [i64; 4],
    peer_messages: i64,
    models: BTreeMap<Option<String>, Requests>,
}

/// One audit cell of a bucket: its model and requests, and whether it
/// carries the bucket's own time and peer messages.
type Cell<'a> = (Option<&'a str>, Option<&'a Requests>, bool);

impl Bucket {
    fn time(&mut self, split: &Split) {
        self.time[0] += split.wall_ms;
        self.time[1] += split.active_ms();
        self.time[2] += split.user_ms;
        self.time[3] += split.ask_ms;
    }

    /// Adds request number `n` (in time order).
    fn request(&mut self, n: usize, model: Option<String>, usage: &Usage, cost_usd: Option<f64>) {
        let r = self.models.entry(model).or_default();
        r.count += 1;
        r.latest = n;
        match cost_usd {
            Some(c) => r.cost_usd = Some(r.cost_usd.unwrap_or(0.0) + c),
            None => r.unpriced += 1,
        }
        let counts = [
            usage.input,
            usage.output,
            usage.cache_read,
            usage.cache_creation,
        ];
        for (sum, count) in r.tokens.iter_mut().zip(counts) {
            *sum = sum.saturating_add(i64::try_from(count).unwrap_or(i64::MAX));
        }
    }

    /// One cell per model, the time and peer messages on the model that
    /// took the most requests (the latest winning ties), so neither is
    /// split or repeated across a bucket's models; a bucket with no
    /// requests is one cell with no model.
    fn cells(&self) -> Vec<Cell<'_>> {
        let dominant = self
            .models
            .iter()
            .max_by_key(|(_, r)| (r.count, r.latest))
            .map(|(model, _)| model);
        if dominant.is_none() {
            return vec![(None, None, true)];
        }
        self.models
            .iter()
            .map(|(model, r)| (model.as_deref(), Some(r), Some(model) == dominant))
            .collect()
    }
}

fn add(a: Split, b: &Split) -> Split {
    Split {
        wall_ms: a.wall_ms + b.wall_ms,
        idle_ms: a.idle_ms + b.idle_ms,
        model_ms: a.model_ms + b.model_ms,
        tools_ms: a.tools_ms + b.tools_ms,
        user_ms: a.user_ms + b.user_ms,
        ask_ms: a.ask_ms + b.ask_ms,
        other_ms: a.other_ms + b.other_ms,
    }
}

/// `time::split` of a timeline, and the same cut at each local midnight in
/// `tz`: the whole, and the buckets that sum to it.
fn split_days(
    records: &[Timed],
    also: &[i64],
    tz: &TimeZone,
) -> Option<(Split, Vec<(i64, Split)>)> {
    let buckets = time::split_at(records, also, IDLE_GAP_MS, &day_cuts(records, also, tz)?)?;
    let whole = buckets.iter().map(|(_, s)| s).fold(Split::default(), add);
    Some((whole, buckets))
}

/// Each local midnight in `tz` inside the timeline; `None` with no
/// records.
fn day_cuts(records: &[Timed], also: &[i64], tz: &TimeZone) -> Option<Vec<i64>> {
    let times = records.iter().map(|t| t.at).chain(also.iter().copied());
    let (first, last) = (times.clone().min()?, times.max()?);
    Some(time::local_midnights(tz, first, last))
}

/// A session's timelines: what its cells and runs are cut from.
struct Lines {
    /// The orchestrator's records.
    main: Vec<Timed>,
    /// Each subagent's records.
    agents: BTreeMap<String, Vec<Timed>>,
}

/// A session's timed records, each agent's in transcript order, read from
/// the `events_timeline` index alone (v12, #61). Title, cost-state and
/// ai-title records are bookkeeping, not activity.
const LINES_SQL: &str =
    "SELECT agent_id, timestamp, type, request_key, tool_uses, tool_results, prompt
     FROM events
     WHERE session_id = ?1 AND timestamp IS NOT NULL
       AND ifnull(type, '') NOT IN ('custom-title', 'ai-title', 'cost-state')
     ORDER BY agent_id, byte_offset";

impl Lines {
    fn load(conn: &Connection, session_id: &str) -> Result<Self> {
        let mut timelines: BTreeMap<Option<String>, Vec<Timed>> = BTreeMap::new();
        let mut stmt = conn.prepare_cached(LINES_SQL)?;
        let mut rows = stmt.query([session_id])?;
        while let Some(r) = rows.next()? {
            let at: String = r.get(1)?;
            let kind: Option<String> = r.get(2)?;
            let uses: Option<String> = r.get(4)?;
            let results: Option<String> = r.get(5)?;
            if let Some(t) = timed(
                &at,
                kind.as_deref(),
                r.get(3)?,
                uses.as_deref(),
                results.as_deref(),
                r.get(6)?,
            ) {
                timelines.entry(r.get(0)?).or_default().push(t);
            }
        }
        let main = timelines.remove(&None).unwrap_or_default();
        let agents = timelines
            .into_iter()
            .filter_map(|(agent, records)| Some((agent?, records)))
            .collect();
        Ok(Self { main, agents })
    }

    /// The orchestrator's `also`: its subagents' record times, so a parent
    /// waiting on a running agent is not idle.
    fn also(&self) -> Vec<i64> {
        self.agents.values().flatten().map(|t| t.at).collect()
    }

    /// When `agent`'s own first and last timed records were (`None`: the
    /// orchestrator's), in epoch ms. `None` with no timed record.
    fn span(&self, agent: Option<&str>) -> Option<(i64, i64)> {
        let own = agent.map_or(Some(&self.main), |a| self.agents.get(a))?;
        let times = own.iter().map(|t| t.at);
        times.clone().min().zip(times.max())
    }
}

/// [`spans`]' query: [`LINES_SQL`]'s records, from the same index.
const SPANS_SQL: &str = concat!(
    "SELECT agent_id, min(timestamp), max(timestamp)
     FROM events
     WHERE session_id = ?1 AND timestamp IS NOT NULL AND ",
    time::in_window!("+timestamp"),
    "
       AND ifnull(type, '') NOT IN ('custom-title', 'ai-title', 'cost-state')
     GROUP BY agent_id"
);

/// The spans ([`Lines::span`]) of a session's agents, by agent id, read
/// from its records: what its rollup will store in `agents`. The stamps are
/// compared as text, a quarter of [`Lines::load`]'s time (#20), those outside
/// the window of a usable one left out, so an agent whose first or last one
/// left does not parse has no span until that rollup.
pub(super) fn spans(
    conn: &Connection,
    session_id: &str,
) -> Result<HashMap<Option<String>, (i64, i64)>> {
    let mut out = HashMap::new();
    let mut stmt = conn.prepare_cached(SPANS_SQL)?;
    let mut rows = stmt.query([session_id])?;
    while let Some(r) = rows.next()? {
        let (first, last): (String, String) = (r.get(1)?, r.get(2)?);
        if let Some(span) = time::parse_timestamp(&first).zip(time::parse_timestamp(&last)) {
            out.insert(r.get(0)?, span);
        }
    }
    Ok(out)
}

/// One run of a session's time (`time::runs`), placed as its audit cell
/// is: by agent (`None`: the orchestrator) and local day.
pub(super) struct Run {
    pub(super) agent: Option<String>,
    pub(super) day: Option<String>,
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) cat: Cat,
}

/// The runs of a timeline, cut at each local midnight in `tz`.
fn runs(records: &[Timed], also: &[i64], tz: &TimeZone) -> Vec<time::Span> {
    day_cuts(records, also, tz)
        .and_then(|cuts| time::runs(records, also, IDLE_GAP_MS, &cuts))
        .unwrap_or_default()
}

/// The orchestrator's runs alone, as [`session_runs`] has them.
pub(super) fn main_runs(
    conn: &Connection,
    session_id: &str,
    tz: &TimeZone,
) -> Result<Vec<time::Span>> {
    let lines = Lines::load(conn, session_id)?;
    Ok(runs(&lines.main, &lines.also(), tz))
}

/// The runs of `session_id`'s timelines in `tz`, cut where [`rollup`]
/// cuts its cells, so each lies in one cell's (agent, day) and a cell's
/// time is the sum of its runs.
pub(super) fn session_runs(conn: &Connection, session_id: &str, tz: &TimeZone) -> Result<Vec<Run>> {
    let lines = Lines::load(conn, session_id)?;
    let mut out = Vec::new();
    for (agent, records) in &lines.agents {
        out.extend(
            runs(records, &[], tz)
                .into_iter()
                .map(|(start, end, cat)| Run {
                    agent: Some(agent.clone()),
                    day: time::local_day(tz, start),
                    start,
                    end,
                    cat,
                }),
        );
    }
    let main = runs(&lines.main, &lines.also(), tz);
    out.extend(main.into_iter().map(|(start, end, cat)| Run {
        agent: None,
        day: time::local_day(tz, start),
        start,
        end,
        cat,
    }));
    Ok(out)
}

/// [`Near::load`]'s query: [`LINES_SQL`]'s records with a stamp in the
/// window, from the same index.
const NEAR_SQL: &str = concat!(
    "SELECT agent_id, byte_offset, timestamp
     FROM events
     WHERE session_id = ?1 AND timestamp IS NOT NULL AND ",
    time::in_window!("+timestamp"),
    "
       AND ifnull(type, '') NOT IN ('custom-title', 'ai-title', 'cost-state')
     ORDER BY agent_id, byte_offset"
);

/// (byte offset, epoch ms) of each agent's timed records, in transcript
/// order: about when a record stamped outside the window was written.
struct Near(HashMap<Option<String>, Vec<(i64, i64)>>);

impl Near {
    fn load(conn: &Connection, session_id: &str) -> Result<Self> {
        let mut out: HashMap<_, Vec<_>> = HashMap::new();
        let mut stmt = conn.prepare_cached(NEAR_SQL)?;
        let mut rows = stmt.query([session_id])?;
        while let Some(r) = rows.next()? {
            if let Some(ms) = time::parse_timestamp(&r.get::<_, String>(2)?) {
                out.entry(r.get(0)?).or_default().push((r.get(1)?, ms));
            }
        }
        Ok(Self(out))
    }

    /// The time of `agent`'s last timed record before `offset`, else of its
    /// first after it. For an agent with none, the time nearest `far` (the
    /// record's own) of the session's main agent, else `far`.
    fn at(&self, agent: &Option<String>, offset: i64, far: i64) -> i64 {
        if let Some(records) = self.0.get(agent) {
            let after = records.partition_point(|&(at, _)| at < offset);
            return records[after.saturating_sub(1)].1;
        }
        let main = self.0.get(&None).into_iter().flatten().map(|&(_, ms)| ms);
        main.min_by_key(|ms| ms.abs_diff(far)).unwrap_or(far)
    }
}

fn session(conn: &Connection, session_id: &str, tz: &TimeZone) -> Result<()> {
    let lines = Lines::load(conn, session_id)?;
    let main = &lines.main;

    let mut buckets: BTreeMap<BucketKey, Bucket> = BTreeMap::new();
    let mut agent_splits: BTreeMap<String, Split> = BTreeMap::new();
    for (agent, records) in &lines.agents {
        let Some((run, parts)) = split_days(records, &[], tz) else {
            continue;
        };
        for (at, split) in &parts {
            let key = (Some(agent.clone()), time::local_day(tz, *at));
            buckets.entry(key).or_default().time(split);
        }
        agent_splits.insert(agent.clone(), run);
    }
    let whole = split_days(main, &lines.also(), tz).map(|(whole, parts)| {
        for (at, split) in &parts {
            let key = (None, time::local_day(tz, *at));
            buckets.entry(key).or_default().time(split);
        }
        whole
    });
    // A request, and a record's peer messages, count on the day of their own
    // record. One stamped outside the window counts on the day of the record
    // near it: a cell with no day is in no Audit range, and its $ is real.
    let mut near: Option<Near> = None;
    let mut day_of = |agent: &Option<String>, at: Option<String>, offset: i64| {
        let at = at.as_deref();
        let ms = match (
            at.and_then(time::parse_timestamp),
            at.and_then(time::parse_any_year),
        ) {
            (Some(ms), _) => Some(ms),
            (None, None) => None,
            (None, Some(far)) => {
                let near = match &mut near {
                    Some(near) => near,
                    none => none.insert(Near::load(conn, session_id)?),
                };
                Some(near.at(agent, offset, far))
            }
        };
        Ok::<_, rusqlite::Error>(ms.and_then(|ms| time::local_day(tz, ms)))
    };
    let mut stmt = conn.prepare_cached(
        "SELECT agent_id, timestamp, model, usage, cost_usd, byte_offset FROM requests
         WHERE session_id = ?1
         ORDER BY timestamp, id",
    )?;
    let mut rows = stmt.query([session_id])?;
    let mut n = 0;
    // Each agent's deepest request, as a % of its model's window.
    let mut peaks: BTreeMap<Option<String>, f64> = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let agent: Option<String> = r.get(0)?;
        let model: Option<String> = r.get(2)?;
        let usage: String = r.get(3)?;
        let day = day_of(&agent, r.get(1)?, r.get(5)?)?;
        let usage = Usage::from_json(&serde_json::from_str(&usage).unwrap_or(Value::Null));
        if let Some(pct) = model
            .as_deref()
            .and_then(|m| cost::context_pct(usage.depth(), m))
        {
            let peak = peaks.entry(agent.clone()).or_insert(pct);
            *peak = peak.max(pct);
        }
        buckets
            .entry((agent, day))
            .or_default()
            .request(n, model, &usage, r.get(4)?);
        n += 1;
    }
    let mut stmt = conn.prepare_cached(
        "SELECT agent_id, timestamp, peer_message, byte_offset FROM events
         WHERE session_id = ?1 AND peer_message IS NOT NULL",
    )?;
    let mut rows = stmt.query([session_id])?;
    while let Some(r) = rows.next()? {
        let agent: Option<String> = r.get(0)?;
        let day = day_of(&agent, r.get(1)?, r.get(3)?)?;
        let count: i64 = r.get(2)?;
        buckets.entry((agent, day)).or_default().peer_messages += count;
    }
    conn.prepare_cached("DELETE FROM audit_cells WHERE session_id = ?1")?
        .execute([session_id])?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO audit_cells (session_id, agent_id, day, wall_ms, active_ms, wait_ms,
             ask_ms, cost_usd, unpriced, input_tokens, output_tokens, cache_read_tokens,
             cache_write_tokens, model, peer_messages)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )?;
    for ((agent, day), bucket) in &buckets {
        for (model, r, own) in bucket.cells() {
            let [wall, active, wait, ask] = if own { bucket.time } else { [0; 4] };
            let [input, output, cache_read, cache_write] = r.map_or([0; 4], |r| r.tokens);
            insert.execute(params![
                session_id,
                agent,
                day,
                wall,
                active,
                wait,
                ask,
                r.and_then(|r| r.cost_usd),
                r.map_or(0, |r| r.unpriced),
                input,
                output,
                cache_read,
                cache_write,
                model,
                if own { bucket.peer_messages } else { 0 }
            ])?;
        }
    }

    let agent_ms: i64 = agent_splits.values().map(|s| s.wall_ms).sum();
    conn.prepare_cached(
        "UPDATE sessions SET
             cost_usd = (SELECT sum(cost_usd) FROM requests WHERE session_id = ?1),
             unpriced = (SELECT count(*) - count(cost_usd) FROM requests WHERE session_id = ?1),
             run_ms = ?2, active_ms = ?3, wait_ms = ?4, agent_ms = ?5
         WHERE session_id = ?1",
    )?
    .execute(params![
        session_id,
        whole.map(|s| s.wall_ms),
        whole.map(|s| s.active_ms()),
        whole.map(|s| s.user_ms),
        agent_ms
    ])?;

    let agents: Vec<(i64, Option<String>, Option<String>)> = conn
        .prepare_cached("SELECT id, agent_id, name FROM agents WHERE session_id = ?1")?
        .query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_>>()?;
    for (id, agent_id, name) in agents {
        // The orchestrator runs over its own records and waits as long as
        // its session; a subagent's run is its own.
        let (first_ms, last_ms) = lines.span(agent_id.as_deref()).unzip();
        let (run_ms, wait_ms) = match &agent_id {
            None => {
                let wall = last_ms.zip(first_ms).map(|(last, first)| last - first);
                (wall, whole.map(|s| s.user_ms))
            }
            Some(a) => agent_splits.get(a).map(|s| (s.wall_ms, s.user_ms)).unzip(),
        };
        let latest: Option<(String, String)> = conn
            .prepare_cached(
                "SELECT model, usage FROM events
                 WHERE session_id = ?1 AND agent_id IS ?2 AND usage IS NOT NULL
                 ORDER BY byte_offset DESC LIMIT 1",
            )?
            .query_row(params![session_id, agent_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let depth = latest.as_ref().map(|(model, usage)| {
            let depth =
                Usage::from_json(&serde_json::from_str(usage).unwrap_or(Value::Null)).depth();
            (
                i64::try_from(depth).unwrap_or(i64::MAX),
                cost::context_pct(depth, model),
            )
        });
        conn.prepare_cached(
            "UPDATE agents SET
                 cost_usd = (SELECT sum(cost_usd) FROM requests
                     WHERE session_id = ?2 AND agent_id IS ?3),
                 unpriced = (SELECT count(*) - count(cost_usd) FROM requests
                     WHERE session_id = ?2 AND agent_id IS ?3),
                 run_ms = ?4, wait_ms = ?5, context_tokens = ?6, context_pct = ?7,
                 first_ms = ?8, last_ms = ?9
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            session_id,
            agent_id,
            run_ms,
            wait_ms,
            depth.map(|d| d.0),
            depth.and_then(|d| d.1),
            first_ms,
            last_ms
        ])?;
        let (outcome, followups) = match &agent_id {
            None => (None, None),
            Some(a) => (
                outcome(conn, session_id, a)?,
                Some(followups(conn, session_id, a, name.as_deref())?),
            ),
        };
        conn.prepare_cached(
            "UPDATE agents SET outcome = ?2, followups = ?3, context_peak_pct = ?4 WHERE id = ?1",
        )?
        .execute(params![id, outcome, followups, peaks.get(&agent_id)])?;
    }
    Ok(())
}

/// A subagent's outcome: the worst status of its task notifications in its
/// session (failed, then killed, then completed), and `blocked` when it
/// completed with a `NEEDS_CONTEXT:` line in its final report. `None`
/// when it was never notified (a background shell's notifications match no
/// agent).
fn outcome(conn: &Connection, session_id: &str, agent_id: &str) -> Result<Option<&'static str>> {
    const WORST_FIRST: [&str; 3] = ["failed", "killed", "completed"];
    let statuses: BTreeSet<String> = conn
        .prepare_cached(
            "SELECT DISTINCT notification_status FROM events
             WHERE session_id = ?1 AND notification_task = ?2",
        )?
        .query_map([session_id, agent_id], |r| r.get(0))?
        .collect::<Result<_>>()?;
    let worst = WORST_FIRST.into_iter().find(|s| statuses.contains(*s));
    if worst != Some("completed") {
        return Ok(worst);
    }
    let blocked = final_report(conn, session_id, agent_id)?.is_some_and(|r| reports_blocked(&r));
    Ok(Some(if blocked { "blocked" } else { "completed" }))
}

/// A subagent's final report: its last SubagentHandback message, else its
/// last assistant text.
fn final_report(conn: &Connection, session_id: &str, agent_id: &str) -> Result<Option<String>> {
    let handback: Option<String> = conn
        .prepare_cached(
            r#"SELECT raw FROM events
               WHERE session_id = ?1 AND agent_id = ?2 AND type = 'assistant'
                 AND tool_uses LIKE '%"SubagentHandback"%'
               ORDER BY byte_offset DESC LIMIT 1"#,
        )?
        .query_row([session_id, agent_id], |r| r.get(0))
        .optional()?;
    if let Some(raw) = handback {
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let message = blocks(&value)
            .iter()
            .rev()
            .filter(|b| b["type"] == "tool_use" && b["name"] == "SubagentHandback")
            .find_map(|b| b["input"]["message"].as_str());
        if let Some(m) = message {
            return Ok(Some(m.to_string()));
        }
    }
    let mut stmt = conn.prepare_cached(
        r#"SELECT raw FROM events
           WHERE session_id = ?1 AND agent_id = ?2 AND type = 'assistant'
             AND raw LIKE '%"type":"text"%'
           ORDER BY byte_offset DESC"#,
    )?;
    let mut rows = stmt.query([session_id, agent_id])?;
    while let Some(r) = rows.next()? {
        let value: Value = serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or(Value::Null);
        let text: String = blocks(&value)
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        if !text.is_empty() {
            return Ok(Some(text));
        }
    }
    Ok(None)
}

/// A report with a line opening (past list, quote and emphasis marks) on
/// `NEEDS_CONTEXT:`, the harness's blocked marker. A mention mid-line is
/// not one.
fn reports_blocked(report: &str) -> bool {
    report.lines().any(|line| {
        line.trim_start_matches(|c: char| c.is_whitespace() || "-*>_`#".contains(c))
            .strip_prefix("NEEDS_CONTEXT")
            .is_some_and(|rest| rest.trim_start_matches(['*', '_', '`']).starts_with(':'))
    })
}

/// SendMessage calls anywhere in the session to the agent's id or name.
fn followups(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    name: Option<&str>,
) -> Result<i64> {
    conn.prepare_cached(
        "SELECT count(*) FROM events AS e, json_each(e.message_to) AS t
         WHERE e.session_id = ?1 AND e.message_to IS NOT NULL AND t.value IN (?2, ?3)",
    )?
    .query_row(params![session_id, agent_id, name], |r| r.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::Cause;
    use crate::store::{Store, query_plan};
    use crate::tail::test_dir;

    fn lorem() -> WriteError {
        WriteError {
            cause: Cause::Other,
            message: "lorem".into(),
        }
    }

    /// Two requests near `i64::MAX` saturate the per-model sums instead of
    /// overflow-panicking, and a count above `i64::MAX` does not wrap (#201).
    #[test]
    fn rollup_token_sums_saturate_at_i64_max() {
        let near = u64::try_from(i64::MAX).unwrap() - 1;
        let usage = Usage {
            input: near,
            output: u64::MAX,
            cache_read: near,
            cache_creation: near,
            ..Usage::default()
        };
        let mut bucket = Bucket::default();
        bucket.request(0, None, &usage, None);
        bucket.request(1, None, &usage, None);
        assert_eq!(bucket.models[&None].tokens, [i64::MAX; 4]);
    }

    const MS: Duration = Duration::from_millis(1);

    /// A failing session waits 1 s, then twice as long after each failure
    /// in a row, at most 5 min; the others are unaffected (#173).
    #[test]
    fn a_failed_rollup_backs_off_doubling_up_to_a_cap() {
        let t0 = Instant::now();
        let mut retries = Retries::default();
        assert!(retries.due("s1", t0), "never failed");

        retries.failed("s1", t0, lorem());
        assert!(!retries.due("s1", t0));
        assert!(!retries.due("s1", t0 + RETRY_FIRST - MS));
        assert!(retries.due("s1", t0 + RETRY_FIRST));
        assert!(retries.due("s2", t0), "another session");

        let t1 = t0 + RETRY_FIRST;
        retries.failed("s1", t1, lorem());
        assert!(!retries.due("s1", t1 + RETRY_FIRST * 2 - MS));
        assert!(retries.due("s1", t1 + RETRY_FIRST * 2), "doubled");

        let mut t = t1;
        for _ in 0..12 {
            retries.failed("s1", t, lorem());
            t += RETRY_CAP;
        }
        let last = t - RETRY_CAP;
        assert!(!retries.due("s1", last + RETRY_CAP - MS));
        assert!(retries.due("s1", last + RETRY_CAP), "capped");
    }

    /// A write refused as the whole store takes none, such as on a full disk,
    /// is tried again within 30 s, so its notice soon goes once it can be.
    #[test]
    fn a_failure_of_the_whole_store_backs_off_for_30_s_at_most() {
        const BLOCKED: Duration = Duration::from_secs(30);
        let mut t = Instant::now();
        let mut retries = Retries::default();
        let full = WriteError {
            cause: Cause::Full,
            ..lorem()
        };
        for error in [lorem(), full] {
            for _ in 0..12 {
                t += RETRY_CAP;
                retries.failed("s1", t, error.clone());
            }
        }
        assert!(!retries.due("s1", t + BLOCKED - MS));
        assert!(retries.due("s1", t + BLOCKED));
    }

    /// A failing session whose stored events moved is due at the next
    /// roll-up, and keeps its backoff for its next failure (#173).
    #[test]
    fn a_failing_session_whose_events_moved_is_due_at_once() {
        let t0 = Instant::now();
        let mut retries = Retries::default();
        retries.failed("s1", t0, lorem());
        retries.touch(["s1", "s2"]);
        assert!(retries.due("s1", t0), "its events moved");
        assert!(retries.due("s2", t0), "not failing");

        retries.failed("s1", t0, lorem());
        assert!(!retries.due("s1", t0 + RETRY_FIRST * 2 - MS));
        assert!(retries.due("s1", t0 + RETRY_FIRST * 2), "still doubling");
        assert!(
            retries.failed("s2", t0, lorem()),
            "a touch made s2 no failure"
        );
    }

    /// A failure is logged as a run of them starts: a session that recovers
    /// and fails again is logged again, and starts its backoff over (#181).
    #[test]
    fn a_session_that_recovers_and_fails_again_is_logged_again() {
        let t0 = Instant::now();
        let mut retries = Retries::default();
        assert!(retries.failed("s1", t0, lorem()), "logged");
        assert!(
            !retries.failed("s1", t0, lorem()),
            "still failing: not logged"
        );
        retries.succeeded("s1");
        assert!(retries.due("s1", t0), "forgotten");
        assert!(
            retries.failed("s1", t0, lorem()),
            "failed again: logged again"
        );
        assert!(retries.due("s1", t0 + RETRY_FIRST), "backoff starts over");
    }

    /// `events` rows carry their whole record inline and the timing columns
    /// sit past it, so reading them from the rows reads every record: the
    /// timeline's replay of a session reads the v12 index alone instead, in
    /// its order (#61).
    #[test]
    fn a_sessions_replay_reads_its_index_alone() {
        let dir = test_dir("replay-plan");
        let db = dir.join("strate.db");
        drop(Store::open(&db).expect("open"));
        let conn = Store::open_reader(&db).expect("reader");
        for sql in [LINES_SQL, SPANS_SQL, NEAR_SQL] {
            assert_eq!(
                query_plan(&conn, sql).join("\n"),
                "SEARCH events USING COVERING INDEX events_timeline (session_id=?)"
            );
        }
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn output_tokens_past_i64_max_saturate_instead_of_wrapping_negative() {
        let f = fields(&json!({
            "type": "assistant", "uuid": "u1", "requestId": "req_1",
            "message": {"id": "msg_1", "model": "claude-haiku-4-5-20251001",
                "usage": {"input_tokens": 1, "output_tokens": u64::MAX}}
        }));
        assert_eq!(f.output_tokens, Some(i64::MAX));
    }

    #[test]
    fn a_request_record_carries_its_key_model_usage_cost_and_tools() {
        let f = fields(&json!({
            "type": "assistant", "uuid": "u1", "requestId": "req_1",
            "message": {"id": "msg_1", "model": "claude-haiku-4-5-20251001",
                "content": [
                    {"type": "text", "text": "Lorem."},
                    {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}},
                    {"type": "tool_use", "id": "", "name": "Read"},
                    {"type": "tool_use", "id": "toolu_2"}
                ],
                "usage": {"input_tokens": 1000, "output_tokens": 200}}
        }));
        // haiku: 1000 * 1 + 200 * 5 = 2000 / 1e6
        assert_eq!(f.request_key.as_deref(), Some("req_1"));
        assert_eq!(f.model.as_deref(), Some("claude-haiku-4-5-20251001"));
        assert_eq!(f.output_tokens, Some(200));
        assert!((f.cost_usd.expect("priced") - 0.002).abs() < 1e-12);
        assert_eq!(
            f.tool_uses.as_deref(),
            Some(r#"[["toolu_1","Bash"],["toolu_2",null]]"#)
        );
        let usage: Value = serde_json::from_str(f.usage.as_deref().expect("usage")).expect("json");
        assert_eq!(usage["input_tokens"], 1000);
    }

    #[test]
    fn the_request_key_falls_back_to_message_id_then_uuid() {
        let key = |v: Value| fields(&v).request_key;
        let msg =
            json!({"type": "assistant", "uuid": "u1", "requestId": "", "message": {"id": "msg_1"}});
        assert_eq!(key(msg).as_deref(), Some("msg_1"));
        let uuid = json!({"type": "assistant", "uuid": "u1", "message": {}});
        assert_eq!(key(uuid).as_deref(), Some("u1"));
    }

    #[test]
    fn synthetic_unpriced_and_usageless_records_are_kept_apart() {
        let synthetic = fields(&json!({
            "type": "assistant", "uuid": "u1",
            "message": {"id": "m", "model": SYNTHETIC, "usage": {"input_tokens": 0}}
        }));
        assert_eq!(synthetic.request_key.as_deref(), Some("m"), "still timed");
        assert_eq!(
            (synthetic.model, synthetic.usage),
            (None, None),
            "never a request"
        );
        let unpriced = fields(&json!({
            "type": "assistant", "uuid": "u1",
            "message": {"model": "claude-lorem-1", "usage": {"output_tokens": 9}}
        }));
        assert_eq!(unpriced.model.as_deref(), Some("claude-lorem-1"));
        assert_eq!((unpriced.output_tokens, unpriced.cost_usd), (Some(9), None));
        let usageless = fields(&json!({
            "type": "assistant", "uuid": "u1", "message": {"model": "claude-opus-5-5"}
        }));
        assert_eq!((usageless.model, usageless.usage), (None, None));
    }

    #[test]
    fn user_records_split_into_tool_results_and_prompts() {
        let result = fields(&json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "Lorem."},
            {"type": "tool_result"}
        ]}}));
        assert_eq!(result.tool_results.as_deref(), Some(r#"["toolu_1",null]"#));
        assert_eq!(result.prompt, None);
        let prompt = |v: Value| fields(&v).prompt;
        assert_eq!(
            prompt(json!({"type": "user", "message": {"content": "Lorem."}})),
            Some(true)
        );
        assert_eq!(
            prompt(json!({"type": "user", "origin": {"kind": "human"},
                "message": {"content": "<task-notification>x"}})),
            Some(true),
            "origin wins over the text"
        );
        assert_eq!(
            prompt(
                json!({"type": "user", "origin": {"kind": "task-notification"},
                "message": {"content": "Lorem."}})
            ),
            Some(false)
        );
        assert_eq!(
            prompt(json!({"type": "user", "message": {"content": [
                {"type": "text", "text": "  <task-notification>"}, "x"]}})),
            Some(false),
            "no origin: the text decides"
        );
        assert_eq!(
            prompt(json!({"type": "user", "isMeta": true, "message": {"content": "Lorem."}})),
            None
        );
        assert_eq!(
            fields(&json!({"type": "system", "uuid": "u"})),
            Fields::default()
        );
    }

    const NOTE: &str = "<task-notification>\n<task-id>a1</task-id>\n<tool-use-id>toolu_1\
        </tool-use-id>\n<status>failed</status>\n<summary>Lorem</summary>\n</task-notification>";

    fn notified(v: Value) -> (Option<String>, Option<String>) {
        let f = fields(&v);
        (f.notification_task, f.notification_status)
    }

    #[test]
    fn a_task_notification_is_read_from_each_of_its_carriers() {
        let want = (Some("a1".to_string()), Some("failed".to_string()));
        let queued = json!({"type": "queue-operation", "operation": "enqueue", "content": NOTE});
        assert_eq!(notified(queued), want);
        let attached = json!({"type": "attachment",
            "attachment": {"type": "queued_command", "prompt": NOTE}});
        assert_eq!(notified(attached), want);
        let prompt = json!({"type": "user", "origin": {"kind": "task-notification"},
            "message": {"content": NOTE}});
        assert_eq!(notified(prompt), want);
        let parts =
            json!({"type": "user", "message": {"content": [{"type": "text", "text": NOTE}]}});
        assert_eq!(notified(parts), want, "no origin: the text decides");
    }

    #[test]
    fn a_quoted_or_incomplete_notification_is_not_one() {
        let none = (None, None);
        let snapshot = json!({"type": "attachment",
            "attachment": {"type": "prompt_snapshot", "prompt": NOTE}});
        assert_eq!(notified(snapshot), none);
        let result = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": NOTE}]}});
        assert_eq!(notified(result), none);
        let typed = json!({"type": "user", "origin": {"kind": "human"},
            "message": {"content": format!("Lorem {NOTE}")}});
        assert_eq!(notified(typed), none);
        let quoted = json!({"type": "queue-operation", "content": format!("Lorem {NOTE}")});
        assert_eq!(notified(quoted), none);
        let no_status = "<task-notification>\n<task-id>a1</task-id>\n<summary>Lorem</summary>";
        assert_eq!(
            notified(json!({"type": "queue-operation", "content": no_status})),
            none
        );
        let tool_use = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": NOTE}}]}});
        assert_eq!(notified(tool_use), none);
    }

    #[test]
    fn send_messages_and_api_errors_are_read_from_assistant_records() {
        let f = fields(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "toolu_1", "name": "SendMessage", "input": {"to": "a1"}},
            {"type": "tool_use", "id": "toolu_2", "name": "SendMessage", "input": {"to": ""}},
            {"type": "tool_use", "id": "toolu_3", "name": "Bash", "input": {"to": "a2"}},
            {"type": "tool_use", "id": "toolu_4", "name": "SendMessage", "input": {"to": "lorem"}}
        ]}}));
        assert_eq!(f.message_to.as_deref(), Some(r#"["a1","lorem"]"#));
        assert_eq!(f.api_error, None);
        let error = |text: &str| {
            fields(
                &json!({"type": "assistant", "isApiErrorMessage": true, "error": "lorem",
                "message": {"model": SYNTHETIC, "content": [{"type": "text", "text": text}]}}),
            )
            .api_error
        };
        assert_eq!(
            error("Prompt is too long: 9 tokens > 8 maximum").as_deref(),
            Some("prompt_too_long")
        );
        assert_eq!(error("API Error: lorem").as_deref(), Some("other"));
    }

    #[test]
    fn cross_session_messages_are_read_from_user_records() {
        let sent = fields(&json!({"type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_1"}]},
            "toolUseResult": {"success": true, "message": "Lorem.", "msg_id": "m1"}}));
        assert_eq!(sent.sent_msg_id.as_deref(), Some("m1"));
        assert_eq!((sent.peer_msg_id, sent.peer_name), (None, None));

        let received = fields(&json!({"type": "user", "message": {"content": "Lorem."},
            "origin": {"kind": "peer", "from": "uds:lorem", "msg_id": "m1",
                "name": "director-demo", "fromMode": "prompting"}}));
        assert_eq!(received.peer_msg_id.as_deref(), Some("m1"));
        assert_eq!(received.peer_name.as_deref(), Some("director-demo"));
        assert_eq!(received.sent_msg_id, None);

        let none = |v: Value| {
            let f = fields(&v);
            (f.sent_msg_id, f.peer_msg_id, f.peer_name)
        };
        // A failed send's result is a string; an empty id is no id.
        assert_eq!(
            none(json!({"type": "user", "toolUseResult": "Error: lorem"})),
            (None, None, None)
        );
        assert_eq!(
            none(json!({"type": "user", "toolUseResult": {"msg_id": ""}})),
            (None, None, None)
        );
        // Only a peer origin is a received message.
        assert_eq!(
            none(json!({"type": "user", "message": {"content": "Lorem."},
                "origin": {"kind": "human", "msg_id": "m1", "name": "director-demo"}})),
            (None, None, None)
        );
        // Only user records carry either.
        assert_eq!(
            none(
                json!({"type": "assistant", "message": {}, "toolUseResult": {"msg_id": "m1"},
                "origin": {"kind": "peer", "msg_id": "m1"}})
            ),
            (None, None, None)
        );
    }

    #[test]
    fn a_report_is_blocked_by_a_needs_context_line() {
        for blocked in [
            "NEEDS_CONTEXT: lorem",
            "RESULT: lorem.\n- NEEDS_CONTEXT: lorem",
            "  > **NEEDS_CONTEXT**: lorem",
            "`NEEDS_CONTEXT: lorem`",
        ] {
            assert!(reports_blocked(blocked), "{blocked:?}");
        }
        for not in [
            "RESULT: lorem, no NEEDS_CONTEXT: raised",
            "NEEDS_CONTEXT lorem",
            "NEEDS_CONTEXTUAL: lorem",
            "",
        ] {
            assert!(!reports_blocked(not), "{not:?}");
        }
    }
}
