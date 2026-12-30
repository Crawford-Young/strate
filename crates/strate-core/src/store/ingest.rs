//! Writes tail batches and discovery graphs into the schema. Every function
//! runs inside the caller's transaction.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{Result, account, live, model};
use crate::cost::SYNTHETIC;
use crate::discovery::{AgentRef, Graph, Link, Unresolved, meta_finished, meta_of, scalar_text};
use crate::tail::{Batch, TailEvent};

/// The agent a transcript belongs to, read from where it sits in the
/// layout: `<project>/<sessionId>.jsonl` is the orchestrator,
/// `<project>/<sessionId>/subagents/agent-<agentId>.jsonl` a subagent.
struct Owner {
    session_id: String,
    agent_id: Option<String>,
    project_dir: Option<String>,
}

fn name_of(path: Option<&Path>) -> Option<String> {
    path.and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
}

fn text_of(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn owner_of(path: &Path) -> Owner {
    let file = name_of(Some(path)).unwrap_or_default();
    let parent = path.parent();
    if name_of(parent).as_deref() == Some("subagents") {
        let session_dir = parent.and_then(Path::parent);
        let agent = file
            .strip_prefix("agent-")
            .and_then(|rest| rest.strip_suffix(".jsonl"));
        if let (Some(agent), Some(session_id)) = (agent, name_of(session_dir)) {
            return Owner {
                session_id,
                agent_id: Some(agent.to_string()),
                project_dir: name_of(session_dir.and_then(Path::parent)),
            };
        }
    }
    Owner {
        session_id: file.strip_suffix(".jsonl").unwrap_or(&file).to_string(),
        agent_id: None,
        project_dir: name_of(parent),
    }
}

/// One `meta` key per line of a transcript that could not be read, so is not
/// stored: `dropped:<file>\u{1}<offset>`, kept across restarts. Keyed by
/// where the line is, it counts once however often it is delivered, as by two
/// copies of strate that tail on their own offsets. A reset, or a file with no
/// stored offset, first forgets the file's lines; they are added again as the
/// read reaches them.
fn count_unread(conn: &Connection, file: &str, unread: &[u64], reset: bool) -> Result<()> {
    let read_before = conn
        .prepare_cached("SELECT 1 FROM offsets WHERE path = ?1")?
        .exists([file])?;
    if reset || !read_before {
        conn.prepare_cached("DELETE FROM meta WHERE key >= ?1 AND key < ?2")?
            .execute([
                format!("dropped:{file}\u{1}"),
                format!("dropped:{file}\u{2}"),
            ])?;
    }
    let mut add = conn.prepare_cached("INSERT OR IGNORE INTO meta (key, value) VALUES (?1, '')")?;
    for offset in unread {
        add.execute([format!("dropped:{file}\u{1}{offset}")])?;
    }
    Ok(())
}

/// The lines left out of every transcript ([`count_unread`]).
pub(super) fn dropped_lines(conn: &Connection) -> Result<i64> {
    // `;` follows `:`, so the range is every `dropped:` key.
    conn.prepare_cached("SELECT count(*) FROM meta WHERE key >= 'dropped:' AND key < 'dropped;'")?
        .query_row([], |r| r.get(0))
}

/// Stores a batch's events and its checkpoint, then relinks the batch's
/// session ([`relink`]), ends the waits left open on its `/clear` chain's
/// earlier links, re-reads a subagent's meta `finished` until it is set,
/// re-resolves the agents it touched in the model, and rebuilds the launch
/// edges (when it stored a launch or its result, or changed what
/// [`launch_inputs`] reads) and the message edges (with the launch edges,
/// or when it stored a cross-session message). Returns the sessions whose
/// rollups it moved ([`account::touched`]), for the caller to recompute
/// now or mark stale.
pub(super) fn batch(conn: &Connection, batch: &Batch) -> Result<BTreeSet<String>> {
    let owner = owner_of(&batch.path);
    let file = text_of(&batch.path);
    let mut agent = None;
    let mut requests = BTreeSet::new();
    let mut messaged = false;
    let mut launched = false;
    let mut unread = Vec::new();
    let mut reset = false;
    let inputs = launch_inputs(conn, &owner.session_id)?;
    for event in &batch.events {
        match event {
            TailEvent::Record { offset, value, .. } => {
                let id = match agent {
                    Some(id) => id,
                    None => *agent.insert(ensure_owner(conn, &owner, &file)?),
                };
                let stored = record(conn, &owner, id, &file, *offset, value)?;
                requests.extend(stored.request);
                messaged |= stored.message;
                launched |= stored.launch;
            }
            // The file was rewritten: its uuid-less events would block the
            // new content at the same offsets. Events with a uuid stay and
            // dedupe against the re-read. Another session holding a deleted
            // request may now be the one charged for it.
            TailEvent::Reset { .. } => {
                reset = true;
                let mut delete = conn.prepare_cached(
                    "DELETE FROM events WHERE file = ?1 AND uuid IS NULL RETURNING request_key",
                )?;
                for key in delete.query_map([&file], |r| r.get::<_, Option<String>>(0))? {
                    requests.extend(key?);
                }
            }
            TailEvent::Malformed { offset, .. } => unread.push(*offset),
            TailEvent::Error { .. } | TailEvent::CaughtUp => {}
        }
    }
    // A subagent's batch moves none of the orchestrator's records. Skipping
    // the start saves walking all of a session with no orchestrator record.
    relink(conn, &owner.session_id, owner.agent_id.is_none())?;
    if agent.is_some() {
        end_cleared_waits(conn, &owner.session_id)?;
    }
    // A linked subagent's (not a teammate's) records start no discovery pass, so its batch
    // reads the meta's `finished` too (#108). The meta is mostly written
    // after its last record, so a later pass usually reads it first.
    if let (Some(id), Some(agent_id)) = (agent, owner.agent_id.as_deref()) {
        let (finished, subagent): (bool, bool) = conn
            .prepare_cached("SELECT finished IS 1, kind = 'subagent' FROM agents WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if subagent && !finished {
            set_finished(conn, id, meta_finished(&batch.path, agent_id))?;
        }
        if subagent {
            link_from_meta(conn, id, &owner.session_id, &batch.path, agent_id)?;
        }
    }
    model::batch(conn, &owner.session_id, agent)?;
    if launched || launch_inputs(conn, &owner.session_id)? != inputs {
        model::relaunch(conn)?;
    } else if messaged {
        model::messages(conn)?;
    }
    if let Some(c) = batch.checkpoint {
        // Before the offset is written: with none, the file is read from 0.
        count_unread(conn, &file, &unread, reset)?;
        conn.prepare_cached(
            "INSERT INTO offsets (path, byte_offset, volume, file_index, check_hash)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (path) DO UPDATE SET byte_offset = excluded.byte_offset,
                 volume = excluded.volume, file_index = excluded.file_index,
                 check_hash = excluded.check_hash",
        )?
        .execute(params![
            file,
            // Saturates: a negative offset breaks the table's CHECK.
            i64::try_from(c.offset).unwrap_or(i64::MAX),
            // Ids and hashes use all 64 bits: `Store::offsets` casts back.
            c.identity.volume as i64,
            c.identity.index.to_string(),
            c.check.map(|h| h as i64)
        ])?;
    }
    account::touched(conn, &owner.session_id, &requests)
}

/// SQL for the first stored (lowest id) event of session `$session` whose
/// `$column` holds tool_use `?2` (quoted), `$and` narrowing which count.
///
/// `events` rows hold the raw record ahead of `tool_uses`, so reading every
/// row of a large session cost more than storing the batch (#144). The
/// timed records are answered by `events_timeline` alone. It leaves out the
/// untimed ones, which can hold a tool_use too, and no index lists those:
/// they are the session's ids less its timed ids, both read by index, and
/// only their rows are read. Only ids before the timed match can win.
macro_rules! first_holder {
    ($session:literal, $column:literal, $and:literal) => {
        concat!(
            "(WITH timed AS MATERIALIZED (
                SELECT min(id) AS id, ifnull(min(id), 9223372036854775807) AS bound FROM events
                WHERE session_id = ",
            $session,
            " AND timestamp IS NOT NULL AND instr(",
            $column,
            ", ?2) > 0 ",
            $and,
            ")
            SELECT ifnull((SELECT min(id) FROM events
                WHERE id IN (
                    SELECT id FROM events WHERE session_id = ",
            $session,
            " AND id < timed.bound
                    EXCEPT
                    SELECT id FROM events WHERE session_id = ",
            $session,
            " AND timestamp IS NOT NULL AND id < timed.bound)
                AND instr(",
            $column,
            ", ?2) > 0 ",
            $and,
            "), timed.id) FROM timed)"
        )
    };
}

/// The agent of session `?1`, other than agent `?3`, whose record is the
/// first stored to hold tool_use `?2` (quoted).
const DISPATCHER_SQL: &str = concat!(
    "SELECT a.id FROM events AS e
     JOIN agents AS a ON a.session_id = e.session_id AND a.agent_id IS e.agent_id
     WHERE e.id = ",
    first_holder!("?1", "tool_uses", "AND agent_id IS NOT ?3")
);

/// Sets subagent `?1`'s dispatch result from every record its session
/// stored before the edge holding a result of tool_use `?2` (quoted):
/// `async_launched` if any says so, by the rule of `model::dispatch_results`.
/// Found by index as in [`first_holder`], all of them rather than the first.
const STORED_RESULT_SQL: &str = "UPDATE agents SET dispatch_result = (
        SELECT CASE max(json_extract(e.raw, '$.toolUseResult.status') IS 'async_launched')
            WHEN 1 THEN 'async_launched' WHEN 0 THEN 'answered' END
        FROM events AS e WHERE e.id IN (
            SELECT id FROM events WHERE session_id = agents.session_id
                AND timestamp IS NOT NULL AND instr(tool_results, ?2) > 0
            UNION ALL
            SELECT id FROM events WHERE id IN (
                SELECT id FROM events WHERE session_id = agents.session_id
                EXCEPT
                SELECT id FROM events
                    WHERE session_id = agents.session_id AND timestamp IS NOT NULL)
                AND instr(tool_results, ?2) > 0))
    WHERE id = ?1 AND dispatch_result IS NULL";

/// The same for a result of tool_use `?2` stored under another session (a
/// fork that was read first), for a subagent whose session holds none but in
/// the worker's own transcript. A result is never older than its dispatch,
/// so only the records from the dispatch's time on are read: few for a
/// worker just started.
const COPIED_RESULT_SQL: &str = concat!(
    "UPDATE agents SET dispatch_result = coalesce((
        SELECT CASE max(json_extract(e.raw, '$.toolUseResult.status') IS 'async_launched')
            WHEN 1 THEN 'async_launched' WHEN 0 THEN 'answered' END
        FROM events AS e INDEXED BY events_timestamp
        WHERE e.timestamp >= (SELECT h.timestamp FROM events AS h WHERE h.id = ",
    first_holder!("agents.session_id", "tool_uses", ""),
    ") AND instr(e.tool_results, ?2) > 0), dispatch_result)
    WHERE id = ?1 AND (dispatch_result IS NULL OR dispatch_result = 'answered' AND EXISTS (
        SELECT 1 FROM events AS o WHERE o.session_id = agents.session_id
            AND o.agent_id = agents.agent_id AND o.timestamp IS NOT NULL
            AND instr(o.tool_results, ?2) > 0))"
);

/// Sets session `?1`'s start, its orchestrator's earliest record time. The
/// records are walked in time order, ending at the orchestrator's first.
const START_SQL: &str = "UPDATE sessions SET started_at = (SELECT min(e.timestamp) FROM events AS e
        WHERE e.session_id = ?1 AND e.agent_id IS NULL AND e.timestamp IS NOT NULL)
    WHERE session_id = ?1";

/// Stores subagent `id`'s dispatch edge while none links it yet, by
/// discovery's rule over the store instead of the files: the meta Claude
/// Code writes at spawn (before the first record) names a `toolUseId`,
/// and the stored agent of this session whose record holds that tool_use
/// dispatched it, else the stored sibling its `parentAgentId` names. The
/// discovery pass that links a new subagent runs only when the engine
/// schedules one, and until #121 it re-read every transcript (4 s release
/// on a real 2.3 GB home, ~20 s seen live in a debug build), so a
/// short-lived worker was drawn and gone with no edge (#109). A teammate
/// (`teamName`) and a worker with no meta are left to discovery.
fn link_from_meta(
    conn: &Connection,
    id: i64,
    session_id: &str,
    transcript: &Path,
    agent_id: &str,
) -> Result<()> {
    let linked: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM edges
                 WHERE child = ?1 AND kind IN ('dispatch', 'teammate'))",
        )?
        .query_row([id], |r| r.get(0))?;
    let Some(meta) = (!linked).then(|| meta_of(transcript, agent_id)).flatten() else {
        return Ok(());
    };
    if meta.team_name.is_some() {
        return Ok(());
    }
    let dispatcher = match &meta.tool_use_id {
        Some(tool_use_id) => conn
            .prepare_cached(DISPATCHER_SQL)?
            .query_row(
                params![session_id, format!("\"{tool_use_id}\""), agent_id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let sibling = match meta.parent_agent_id.as_deref().filter(|p| *p != agent_id) {
        Some(parent) => agent_row(conn, session_id, Some(parent))?,
        None => None,
    };
    let Some(parent) = dispatcher.or(sibling) else {
        return Ok(());
    };
    let tool_use_id = dispatcher.and(meta.tool_use_id.as_deref());
    let linked = edge(conn, "dispatch", Some(parent), id, tool_use_id, None, None)?;
    if let (true, Some(tool_use_id)) = (linked, tool_use_id) {
        conn.prepare_cached(COPIED_RESULT_SQL)?
            .execute(params![id, format!("\"{tool_use_id}\"")])?;
    }
    Ok(())
}

/// Sets `session_id`'s start ([`START_SQL`]) when `orchestrator`: its
/// orchestrator's records may have changed. Then links the orchestrators of
/// every session on its process root, predecessor to successor in start
/// order (`continuation` edges). Both are functions of the stored events.
fn relink(conn: &Connection, session_id: &str, orchestrator: bool) -> Result<()> {
    if orchestrator {
        conn.prepare_cached(START_SQL)?.execute([session_id])?;
    }
    let chain: Vec<i64> = conn
        .prepare_cached(
            "SELECT a.id FROM sessions AS s
             JOIN sessions AS me ON me.process_root = s.process_root
             JOIN agents AS a ON a.session_id = s.session_id AND a.agent_id IS NULL
             WHERE me.session_id = ?1
             ORDER BY s.started_at IS NULL, s.started_at, s.session_id",
        )?
        .query_map([session_id], |r| r.get(0))?
        .collect::<Result<_>>()?;
    if let Some(first) = chain.first() {
        conn.prepare_cached("DELETE FROM edges WHERE kind = 'continuation' AND child = ?1")?
            .execute([first])?;
    }
    for pair in chain.windows(2) {
        conn.prepare_cached(
            "INSERT INTO edges (kind, parent, child) VALUES ('continuation', ?1, ?2)
             ON CONFLICT (kind, child) DO UPDATE SET parent = excluded.parent",
        )?
        .execute(params![pair[0], pair[1]])?;
    }
    Ok(())
}

/// What a launch edge reads of `session_id`'s orchestrator: its row, name,
/// start and process root. A batch on the session changes nothing else
/// they read, so one leaving these alone keeps the launch edges.
type LaunchInputs = Option<(i64, Option<String>, Option<String>, Option<String>)>;

fn launch_inputs(conn: &Connection, session_id: &str) -> Result<LaunchInputs> {
    conn.prepare_cached(
        "SELECT a.id, a.name, s.started_at, s.process_root FROM sessions AS s
         JOIN agents AS a ON a.session_id = s.session_id AND a.agent_id IS NULL
         WHERE s.session_id = ?1",
    )?
    .query_row([session_id], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .optional()
}

/// [`relink`]s every stored session: a v1 store's upgrade.
pub(super) fn relink_all(conn: &Connection) -> Result<()> {
    let ids: Vec<String> = conn
        .prepare("SELECT session_id FROM sessions ORDER BY session_id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_>>()?;
    for id in &ids {
        relink(conn, id, true)?;
    }
    Ok(())
}

/// A `/clear` takes the prompts on screen with it: each agent still
/// waiting on an earlier link of `session_id`'s chain stops waiting at the
/// next link's first record (its start). A request received after that
/// start was not on screen at the `/clear`, so it is left open.
fn end_cleared_waits(conn: &Connection, session_id: &str) -> Result<()> {
    let cleared: Vec<(i64, i64)> = conn
        .prepare_cached(
            "WITH me AS (SELECT ifnull(process_root, session_id) AS root FROM sessions
                 WHERE session_id = ?1),
             links AS (SELECT l.session_id, unixepoch(l.started_at, 'subsec') * 1000 AS start_ms
                 FROM me JOIN sessions AS l ON l.session_id = me.root OR l.process_root = me.root
                 WHERE l.started_at IS NOT NULL)
             SELECT a.id, CAST(round(min(n.start_ms)) AS INTEGER)
             FROM links AS l JOIN links AS n ON n.start_ms > l.start_ms
             JOIN agents AS a ON a.session_id = l.session_id AND a.hook_state = 'needs_you'
             GROUP BY a.id HAVING min(n.start_ms) > a.hook_at_ms",
        )?
        .query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    for (agent, end_ms) in cleared {
        conn.prepare_cached(
            "UPDATE agents SET hook_waiting_for = NULL,
                 hook_state = CASE WHEN agent_id IS NULL THEN NULL ELSE 'running' END
             WHERE id = ?1",
        )?
        .execute([agent])?;
        live::end_wait(conn, agent, end_ms)?;
    }
    Ok(())
}

/// Ensures the session, its orchestrator and (for a subagent file) the
/// subagent exist; returns the owning agent's row id.
fn ensure_owner(conn: &Connection, owner: &Owner, file: &str) -> Result<i64> {
    let session_file = owner.agent_id.is_none().then_some(file);
    upsert_session(
        conn,
        &owner.session_id,
        owner.project_dir.as_deref(),
        session_file,
    )?;
    let orchestrator = ensure_agent(conn, &owner.session_id, None, "orchestrator", session_file)?;
    match &owner.agent_id {
        None => Ok(orchestrator),
        Some(agent_id) => ensure_agent(
            conn,
            &owner.session_id,
            Some(agent_id),
            "subagent",
            Some(file),
        ),
    }
}

/// A session is a stub until its own transcript (`path`) has been seen.
pub(super) fn upsert_session(
    conn: &Connection,
    session_id: &str,
    project_dir: Option<&str>,
    path: Option<&str>,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO sessions (session_id, project_dir, path, stub) VALUES (?1, ?2, ?3, ?3 IS NULL)
         ON CONFLICT (session_id) DO UPDATE SET
             project_dir = coalesce(sessions.project_dir, excluded.project_dir),
             path = coalesce(excluded.path, sessions.path),
             stub = min(sessions.stub, excluded.stub)",
    )?
    .execute(params![session_id, project_dir, path])?;
    Ok(())
}

pub(super) fn ensure_agent(
    conn: &Connection,
    session_id: &str,
    agent_id: Option<&str>,
    kind: &str,
    path: Option<&str>,
) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO agents (session_id, agent_id, kind, path) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (session_id, ifnull(agent_id, '')) DO UPDATE SET
             path = coalesce(agents.path, excluded.path)
         RETURNING id",
    )?
    .query_row(params![session_id, agent_id, kind, path], |r| r.get(0))
}

fn agent_row(conn: &Connection, session_id: &str, agent_id: Option<&str>) -> Result<Option<i64>> {
    conn.prepare_cached("SELECT id FROM agents WHERE session_id = ?1 AND agent_id IS ?2")?
        .query_row(params![session_id, agent_id], |r| r.get(0))
        .optional()
}

/// The row of the agent `r` names, if stored.
fn ref_row(conn: &Connection, r: &AgentRef) -> Result<Option<i64>> {
    match r {
        AgentRef::Session { session_id } => agent_row(conn, session_id, None),
        AgentRef::Subagent {
            session_id,
            agent_id,
        } => agent_row(conn, session_id, Some(agent_id)),
    }
}

/// What storing one record changed beyond its own row.
#[derive(Default)]
struct Stored {
    /// The request key of a request record.
    request: Option<String>,
    /// A cross-session message, sent or received.
    message: bool,
    /// A `claude --bg` launch, or a launch's result.
    launch: bool,
}

/// Stores one record; a record not seen before also updates its agent
/// (latest wins) and any GitHub link it carries.
fn record(
    conn: &Connection,
    owner: &Owner,
    agent: i64,
    file: &str,
    offset: u64,
    value: &Value,
) -> Result<Stored> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let kind = text("type");
    // An empty name is no name, as in claude-config's audit-lib.
    let named = |key: &str| text(key).filter(|name| !name.is_empty());
    let custom_title = match kind {
        Some("custom-title") => named("customTitle"),
        _ => None,
    };
    let acct = account::fields(value);
    let inserted =
        conn.prepare_cached(
            "INSERT OR IGNORE INTO events (session_id, agent_id, type, subtype, uuid, parent_uuid,
                 request_id, timestamp, file, byte_offset, raw, cwd, git_branch, custom_title,
                 request_key, model, usage, output_tokens, cost_usd, tool_uses, tool_results,
                 prompt, notification_task, notification_status, message_to, api_error,
                 sent_msg_id, peer_msg_id, peer_name, peer_message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30)",
        )?
        .execute(params![
            owner.session_id,
            owner.agent_id,
            kind,
            text("subtype"),
            text("uuid"),
            text("parentUuid"),
            text("requestId"),
            text("timestamp"),
            file,
            i64::try_from(offset).unwrap_or(i64::MAX),
            value.to_string(),
            text("cwd"),
            text("gitBranch"),
            custom_title,
            acct.request_key,
            acct.model,
            acct.usage,
            acct.output_tokens,
            acct.cost_usd,
            acct.tool_uses,
            acct.tool_results,
            acct.prompt,
            acct.notification_task,
            acct.notification_status,
            acct.message_to,
            acct.api_error,
            acct.sent_msg_id,
            acct.peer_msg_id,
            acct.peer_name,
            acct.peer_message,
        ])? > 0;
    if !inserted {
        return Ok(Stored::default());
    }
    // A message written after a PermissionRequest hook: the agent moved on,
    // and its wait ends at the record. Bookkeeping (attachments, queue
    // operations, system and file-history records) can be written while
    // the prompt still shows.
    if let (Some("user" | "assistant"), Some(timestamp)) = (kind, text("timestamp")) {
        let answered: Option<i64> = conn
            .prepare_cached(
                "UPDATE agents SET hook_waiting_for = NULL,
                     hook_state = CASE WHEN agent_id IS NULL THEN NULL ELSE 'running' END
                 WHERE id = ?1 AND hook_state = 'needs_you'
                   AND unixepoch(?2, 'subsec') * 1000 > hook_at_ms
                 RETURNING CAST(round(unixepoch(?2, 'subsec') * 1000) AS INTEGER)",
            )?
            .query_row(params![agent, timestamp], |r| r.get(0))
            .optional()?;
        if let Some(end_ms) = answered {
            live::end_wait(conn, agent, end_ms)?;
        }
    }
    if owner.agent_id.is_none()
        && let Some(root) = text("session_id")
    {
        conn.prepare_cached(
            "UPDATE sessions SET process_root = coalesce(process_root, ?2) WHERE session_id = ?1",
        )?
        .execute(params![owner.session_id, root])?;
    }

    let (model, effort) = if kind == Some("assistant") {
        (
            // `<synthetic>` records are made up locally: never the agent's model.
            value
                .pointer("/message/model")
                .and_then(Value::as_str)
                .filter(|m| *m != SYNTHETIC),
            value.get("effort").and_then(scalar_text),
        )
    } else {
        (None, None)
    };
    let name = match kind {
        Some("agent-name") => named("agentName"),
        _ => custom_title,
    };
    let update = [text("cwd"), text("gitBranch"), text("version"), model, name];
    if update.iter().any(Option::is_some) || effort.is_some() {
        conn.prepare_cached(
            "UPDATE agents SET cwd = coalesce(?2, cwd), git_branch = coalesce(?3, git_branch),
                 version = coalesce(?4, version), model = coalesce(?5, model),
                 name = coalesce(?6, name), effort = coalesce(?7, effort)
             WHERE id = ?1",
        )?
        .execute(params![
            agent, update[0], update[1], update[2], update[3], update[4], effort
        ])?;
    }
    if kind == Some("pr-link")
        && let Some(url) = text("prUrl")
    {
        conn.prepare_cached(
            "INSERT INTO github_links (session_id, pr_number, pr_url, pr_repository, linked_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (session_id, pr_url) DO UPDATE SET
                 pr_number = coalesce(excluded.pr_number, pr_number),
                 pr_repository = coalesce(excluded.pr_repository, pr_repository),
                 linked_at = coalesce(excluded.linked_at, linked_at)",
        )?
        .execute(params![
            owner.session_id,
            value.get("prNumber").and_then(Value::as_i64),
            url,
            text("prRepository"),
            text("timestamp"),
        ])?;
    }
    // A dispatch's tool_result sets its subagent's dispatch result (an edge
    // stored later looks it up).
    if let Some(results) = &acct.tool_results {
        let status = match value["toolUseResult"]["status"].as_str() {
            Some("async_launched") => "async_launched",
            _ => "answered",
        };
        conn.prepare_cached(DISPATCH_ANSWERED_SQL)?
            .execute(params![results, status])?;
    }
    let launch = if acct.tool_uses.is_some() || acct.tool_results.is_some() {
        super::cloud_launch::record(conn, agent, value, true)?;
        model::launch_record(conn, agent, value, true)?
    } else {
        false
    };
    Ok(Stored {
        request: acct.usage.and(acct.request_key),
        message: acct.sent_msg_id.is_some() || acct.peer_msg_id.is_some(),
        launch,
    })
}

/// Sets dispatch result `?2` on each subagent whose dispatch one of
/// tool_result ids `?1` (a JSON array) answers, the ids outermost (CROSS
/// JOIN) so each finds its edge by index. `async_launched` replaces
/// `answered` and nothing replaces it (`model::dispatch_results`).
const DISPATCH_ANSWERED_SQL: &str = "UPDATE agents SET dispatch_result = ?2
    WHERE dispatch_result IS NOT 'async_launched' AND id IN (SELECT d.child FROM json_each(?1) AS j
        CROSS JOIN edges AS d ON d.kind = 'dispatch' AND d.tool_use_id = j.value)";

/// Sets agent row `id`'s meta `finished`: true sticks, anything else
/// changes nothing already stored.
fn set_finished(conn: &Connection, id: i64, finished: Option<bool>) -> Result<()> {
    conn.prepare_cached(
        "UPDATE agents SET finished = CASE WHEN ?2 IS 1 THEN 1 ELSE coalesce(finished, ?2) END
         WHERE id = ?1",
    )?
    .execute(params![id, finished])?;
    Ok(())
}

/// Stores the sessions, agents and edges of a discovery graph. Only adds
/// and fills: nothing already stored is removed, so rows outlive the
/// transcripts they came from. Meta values fill gaps; values read from
/// transcript records stay on top. Then re-resolves the graph's agents in
/// the model and rebuilds the message edges.
pub(super) fn graph(conn: &Connection, g: &Graph) -> Result<()> {
    for s in &g.sessions {
        let path = text_of(&s.path);
        upsert_session(conn, &s.session_id, Some(&s.project_dir), Some(&path))?;
        let id = ensure_agent(conn, &s.session_id, None, "orchestrator", Some(&path))?;
        conn.prepare_cached(
            "UPDATE agents SET cwd = coalesce(cwd, ?2), git_branch = coalesce(git_branch, ?3),
                 version = coalesce(version, ?4)
             WHERE id = ?1",
        )?
        .execute(params![id, s.cwd, s.git_branch, s.version])?;
    }
    for sub in &g.subagents {
        let path = text_of(&sub.path);
        let project_dir = owner_of(&sub.path).project_dir;
        upsert_session(conn, &sub.session_id, project_dir.as_deref(), None)?;
        ensure_agent(conn, &sub.session_id, None, "orchestrator", None)?;
        let kind = match sub.link {
            Link::Teammate { .. } => "teammate",
            _ => "subagent",
        };
        let id = ensure_agent(
            conn,
            &sub.session_id,
            Some(&sub.agent_id),
            kind,
            Some(&path),
        )?;
        let meta = sub.meta.clone().unwrap_or_default();
        // A teammate's meta `agentType` is its name, so it takes the type it
        // was spawned as, else `teammate` (#86). Every scan rewrites it, so a
        // store whose teammates were typed by name is corrected on the next
        // (migration 0019 retypes those whose meta is gone).
        let agent_type = match sub.link {
            Link::Teammate { .. } => Some(
                meta.spawned_agent_type
                    .unwrap_or_else(|| "teammate".to_string()),
            ),
            _ => meta.agent_type,
        };
        conn.prepare_cached(
            "UPDATE agents SET kind = ?2, agent_type = coalesce(?3, agent_type),
                 description = coalesce(?4, description), spawn_depth = coalesce(?5, spawn_depth),
                 team_name = coalesce(?6, team_name), model = coalesce(model, ?7),
                 effort = coalesce(effort, ?8), name = coalesce(name, ?9)
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            kind,
            agent_type,
            meta.description,
            // Saturates: a corrupt depth above i64::MAX stays huge, never negative.
            meta.spawn_depth
                .map(|d| i64::try_from(d).unwrap_or(i64::MAX)),
            meta.team_name,
            meta.model,
            meta.effort,
            meta.name,
        ])?;
        set_finished(conn, id, meta.finished)?;
    }
    // Every agent exists now, so parents listed after their children
    // resolve.
    let mut linked = false;
    for sub in &g.subagents {
        let child = ensure_agent(conn, &sub.session_id, Some(&sub.agent_id), "subagent", None)?;
        match &sub.link {
            Link::Dispatch {
                parent,
                tool_use_id,
            } => {
                let parent = ref_row(conn, parent)?;
                linked |= edge(
                    conn,
                    "dispatch",
                    parent,
                    child,
                    Some(tool_use_id),
                    None,
                    None,
                )?;
            }
            // Only meta `parentAgentId` names the parent: a dispatch with no
            // tool_use_id.
            Link::ParentAgent { parent } => {
                let parent = ref_row(conn, parent)?;
                edge(conn, "dispatch", parent, child, None, None, None)?;
            }
            Link::Teammate {
                team_name,
                team_dir,
            } => {
                let lead = g
                    .teams
                    .iter()
                    .find(|t| Some(&t.dir_name) == team_dir.as_ref())
                    .and_then(|t| t.lead_session_id.as_deref());
                let lead = match lead {
                    Some(session_id) => agent_row(conn, session_id, None)?,
                    None => None,
                };
                edge(
                    conn,
                    "teammate",
                    lead,
                    child,
                    None,
                    Some(team_name),
                    team_dir.as_deref(),
                )?;
                // A lead that doesn't resolve (a team config gone, or naming
                // a session with no transcript, #81), and none stored: the
                // orchestrator of the session whose subagents/ the
                // teammate's transcript is in. A lead resolved later
                // replaces it.
                if lead.is_none() {
                    let fallback = agent_row(conn, &sub.session_id, None)?;
                    conn.prepare_cached(
                        "UPDATE edges SET parent = ?2
                         WHERE kind = 'teammate' AND child = ?1 AND parent IS NULL",
                    )?
                    .execute(params![child, fallback])?;
                }
            }
            Link::Unresolved(why) => {
                let why = match why {
                    Unresolved::NoMeta => "no_meta",
                    Unresolved::NoToolUseId => "no_tool_use_id",
                    Unresolved::ToolUseNotFound { .. } => "tool_use_not_found",
                };
                // An edge stored by an earlier scan outlives the tool_use
                // that made it.
                conn.prepare_cached(
                    "UPDATE agents SET unresolved = ?2
                     WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM edges WHERE child = ?1)",
                )?
                .execute(params![child, why])?;
            }
        }
    }
    if linked {
        model::copied_results(conn)?;
    }
    let sessions = g.sessions.iter().map(|s| s.session_id.as_str());
    model::graph(
        conn,
        sessions.chain(g.subagents.iter().map(|s| s.session_id.as_str())),
    )
}

/// Stores a parent edge; whether it is a dispatch not stored with this
/// tool_use before.
fn edge(
    conn: &Connection,
    kind: &str,
    parent: Option<i64>,
    child: i64,
    tool_use_id: Option<&str>,
    team_name: Option<&str>,
    team_dir: Option<&str>,
) -> Result<bool> {
    // A dispatch edge stored with this tool_use already has its result:
    // ingest sets it from a tool_result stored after the edge.
    let known = kind == "dispatch"
        && conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM edges
                     WHERE kind = 'dispatch' AND child = ?1 AND tool_use_id IS ?2)",
            )?
            .query_row(params![child, tool_use_id], |r| r.get::<_, bool>(0))?;
    conn.prepare_cached(
        "INSERT INTO edges (kind, parent, child, tool_use_id, team_name, team_dir)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (kind, child) DO UPDATE SET
             parent = coalesce(excluded.parent, parent),
             tool_use_id = coalesce(excluded.tool_use_id, tool_use_id),
             team_name = coalesce(excluded.team_name, team_name),
             team_dir = coalesce(excluded.team_dir, team_dir)",
    )?
    .execute(params![
        kind,
        parent,
        child,
        tool_use_id,
        team_name,
        team_dir
    ])?;
    conn.prepare_cached("UPDATE agents SET unresolved = NULL WHERE id = ?1")?
        .execute([child])?;
    // A new dispatch whose tool_result was stored first: its result now.
    if let ("dispatch", Some(tool_use_id), false) = (kind, tool_use_id, known) {
        conn.prepare_cached(STORED_RESULT_SQL)?
            .execute(params![child, format!("\"{tool_use_id}\"")])?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, query_plan};
    use crate::tail::test_dir;

    /// A tool_result's ids find their dispatch edges by index, not by
    /// walking every dispatch edge per record (#108).
    #[test]
    fn a_tool_result_finds_its_dispatch_by_index() {
        let dir = test_dir("ingest-dispatch-plan");
        let db = dir.join("strate.db");
        drop(Store::open(&db).expect("open"));
        let conn = Store::open_reader(&db).expect("reader");
        assert_eq!(
            query_plan(&conn, DISPATCH_ANSWERED_SQL),
            [
                "SEARCH agents USING INTEGER PRIMARY KEY (rowid=?)",
                "LIST SUBQUERY 1",
                "SCAN j VIRTUAL TABLE INDEX 1:",
                "SEARCH d USING INDEX edges_tool_use (tool_use_id=?)",
            ]
        );
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// A batch finds a record among its session's stored ones by index, not
    /// by reading every row: those reads were half the ingest of a
    /// 23,000-event session (#144).
    #[test]
    fn a_batch_finds_its_sessions_records_by_index() {
        let dir = test_dir("ingest-session-plan");
        let db = dir.join("strate.db");
        drop(Store::open(&db).expect("open"));
        let conn = Store::open_reader(&db).expect("reader");
        // Every row read by index alone, but the untimed ones and the match.
        let reads = |sql| {
            let mut steps = query_plan(&conn, sql);
            steps.retain(|step| step.starts_with("SEARCH") || step.starts_with("SCAN"));
            steps
        };
        let holder = [
            "SEARCH e USING INTEGER PRIMARY KEY (rowid=?)",
            "SEARCH events USING COVERING INDEX events_timeline (session_id=?)",
            "SCAN timed",
            "SEARCH events USING INTEGER PRIMARY KEY (rowid=?)",
            "SEARCH events USING COVERING INDEX events_agent (session_id=?)",
            "SEARCH events USING COVERING INDEX events_session_time (session_id=? AND timestamp>?)",
        ];
        let agent = "SEARCH a USING INDEX agents_key (session_id=?)";
        assert_eq!(reads(DISPATCHER_SQL), [&holder[..], &[agent]].concat());
        let agent = "SEARCH agents USING INTEGER PRIMARY KEY (rowid=?)";
        // Every match is read, so no first one bounds the untimed.
        let all = holder.into_iter().filter(|step| *step != "SCAN timed");
        let all: Vec<_> = std::iter::once(agent).chain(all).collect();
        assert_eq!(reads(STORED_RESULT_SQL), all);
        // Another session's by time, from the dispatch on (`>`, not a scan).
        let by_time = "SEARCH e USING INDEX events_timestamp (timestamp>?)";
        let copied = reads(COPIED_RESULT_SQL);
        assert!(copied.iter().any(|step| step == by_time), "{copied:?}");
        // In time order, so it ends at the orchestrator's first record.
        assert_eq!(
            query_plan(&conn, START_SQL),
            [
                "SEARCH sessions USING INDEX sqlite_autoindex_sessions_1 (session_id=?)",
                "SCALAR SUBQUERY 1",
                "SEARCH e USING INDEX events_session_time (session_id=? AND timestamp>?)",
            ]
        );
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// Content cannot fail an insert, so the engine's retry is for the
    /// store's own failures (full disk, I/O, busy). Checked step by step
    /// (#199): events go in `INSERT OR IGNORE`; the model step writes keyed
    /// upserts (`charges.key`), edges unique per `(kind, child)` rebuilt
    /// from a map keyed by child (a launch or message that would make an
    /// agent its own ancestor is refused), and `INSERT OR IGNORE` launches;
    /// what it reads back is NOT NULL or an `Option`. Two content-shaped
    /// failures were found and fixed: a token count that overflowed a u64
    /// sum (`cost`), and a clock step that ended a permission wait before it
    /// started (`live::end_wait`). This batch is the hostile case: extreme
    /// and repeated ids, unparsable times, a launch naming its own session,
    /// and a peer message echoing the session's own sent id.
    #[test]
    fn hostile_content_never_fails_an_insert() {
        let dir = test_dir("ingest-hostile");
        let mut store = Store::open(dir.join("strate.db")).expect("open");
        let path: std::sync::Arc<Path> = dir.join("projects/-work-x/s1.jsonl").into();
        let record = |offset: u64, value: Value| TailEvent::Record {
            path: path.clone(),
            offset,
            value,
        };
        let launch = serde_json::json!({"type": "assistant", "uuid": "a1",
            "timestamp": "not a time", "gitBranch": "no/such", "session_id": "s1",
            "message": {"model": "m", "content": [{"type": "tool_use", "id": "t1",
                "name": "Bash", "input": {"command":
                    "claude --bg --name s1 --resume s1 && claude --bg -n \"\" --resume=s1"}}]}});
        let batch = Batch {
            path: path.clone(),
            events: vec![
                record(
                    0,
                    serde_json::json!({"type": "agent-name", "uuid": "n1",
                    "agentName": "unit-18446744073709551615"}),
                ),
                record(10, launch.clone()),
                // The same uuid at another offset, and a result for the launch.
                record(20, launch),
                record(
                    30,
                    serde_json::json!({"type": "user", "uuid": "u1",
                    "message": {"content": [{"type": "tool_result", "tool_use_id": "t1",
                        "content": [{"type": "text", "text": "id s1"}]}]}}),
                ),
                record(
                    40,
                    serde_json::json!({"type": "user", "uuid": "u2",
                    "message": {"content": "Lorem."},
                    "origin": {"kind": "peer", "msg_id": "m1", "name": "s1"}}),
                ),
                record(
                    50,
                    serde_json::json!({"type": "user", "uuid": "u3",
                    "message": {"content": "Lorem."}, "toolUseResult": {"msg_id": "m1"}}),
                ),
                TailEvent::Reset {
                    path: path.clone(),
                    reason: crate::tail::ResetReason::Truncated,
                },
            ],
            checkpoint: None,
        };
        store.ingest_deferred(&batch).expect("a first insert");
        store.ingest_deferred(&batch).expect("the same batch again");
        drop(store);
        let conn = Store::open_reader(dir.join("strate.db")).expect("reader");
        let launches: i64 = conn
            .query_row("SELECT count(*) FROM launches", [], |r| r.get(0))
            .expect("launches");
        assert_eq!(launches, 2, "the launch step ran");
        let edges = |kind: &str| -> i64 {
            conn.query_row("SELECT count(*) FROM edges WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .expect(kind)
        };
        assert_eq!(edges("launch"), 0, "a launch of its own session is refused");
        assert_eq!(edges("message"), 0, "a session never messages itself");
        let echoed: i64 = conn
            .query_row(
                "SELECT count(*) FROM events WHERE peer_msg_id = 'm1' OR sent_msg_id = 'm1'",
                [],
                |r| r.get(0),
            )
            .expect("echoed");
        assert_eq!(echoed, 2, "both ends of the self-message were stored");
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// A wall-clock step back can leave a record's time before the open
    /// wait's start: the wait ends no earlier than it started, or its end
    /// would break `end_ms >= start_ms` on every retry of the batch (#199).
    #[test]
    fn a_clock_step_back_does_not_end_a_wait_before_it_starts() {
        use crate::hooks::{Hook, HookEvent};
        let dir = test_dir("ingest-clock-step");
        let mut store = Store::open(dir.join("strate.db")).expect("open");
        let ask = |ms| Hook {
            received_ms: ms,
            event: HookEvent::PermissionRequest {
                session_id: "w1".into(),
                agent_id: None,
                tool_name: Some("Bash".into()),
            },
        };
        store.apply_hook(&ask(1_767_225_602_000)).expect("first");
        store.apply_hook(&ask(1_767_225_600_000)).expect("second");
        let path: std::sync::Arc<Path> = dir.join("projects/-work-x/w1.jsonl").into();
        let batch = Batch {
            path: path.clone(),
            events: vec![TailEvent::Record {
                path,
                offset: 0,
                value: serde_json::json!({"type": "user", "uuid": "w-u1",
                    "timestamp": "2026-01-01T00:00:01Z", "message": {"content": "Lorem."}}),
            }],
            checkpoint: None,
        };
        store.ingest_deferred(&batch).expect("the batch is stored");
        drop(store);
        let conn = Store::open_reader(dir.join("strate.db")).expect("reader");
        let (start, end): (i64, i64) = conn
            .query_row("SELECT start_ms, end_ms FROM permission_waits", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("one closed wait");
        assert_eq!(end, start);
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// Stores `s1`'s orchestrator records, then subagent `w0`'s, between two
    /// batches of subagent `w1` (dispatched by tool_use `t1`), whose own
    /// records hold `t1` too and never make it its own dispatcher: `w1`'s
    /// dispatcher (`None` the orchestrator) and dispatch result.
    fn linked(name: &str, main: &[Value], w0: &[Value]) -> (Option<String>, Option<String>) {
        let dir = test_dir(name);
        let mut store = Store::open(dir.join("strate.db")).expect("open");
        let project = dir.join("projects/-work-x");
        let subagents = project.join("s1/subagents");
        std::fs::create_dir_all(&subagents).expect("dirs");
        std::fs::write(
            subagents.join("agent-w1.meta.json"),
            r#"{"toolUseId":"t1"}"#,
        )
        .expect("meta");
        let w1 = [tool_use(TIME), tool_use(None)];
        for (path, values) in [
            (subagents.join("agent-w1.jsonl"), &w1[..]),
            (project.join("s1.jsonl"), main),
            (subagents.join("agent-w0.jsonl"), w0),
            (subagents.join("agent-w1.jsonl"), &w1[..]),
        ] {
            let path: std::sync::Arc<Path> = path.into();
            let events = (0..)
                .zip(values)
                .map(|(offset, value)| TailEvent::Record {
                    path: path.clone(),
                    offset,
                    value: value.clone(),
                })
                .collect();
            store
                .ingest_deferred(&Batch {
                    path,
                    events,
                    checkpoint: None,
                })
                .expect("stored");
        }
        drop(store);
        let conn = Store::open_reader(dir.join("strate.db")).expect("reader");
        let found = conn
            .query_row(
                "SELECT p.agent_id, w.dispatch_result FROM agents AS w
                 JOIN edges AS d ON d.child = w.id AND d.kind = 'dispatch'
                 JOIN agents AS p ON p.id = d.parent WHERE w.agent_id = 'w1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("w1 is linked");
        drop(conn);
        std::fs::remove_dir_all(dir).expect("cleanup");
        found
    }

    /// A record holding tool_use `t1`, at `time`.
    fn tool_use(time: Option<&str>) -> Value {
        serde_json::json!({"type": "assistant", "timestamp": time,
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Agent"}]}})
    }

    /// A record holding a result of `t1`, at `time`.
    fn tool_result(time: Option<&str>, status: &str) -> Value {
        serde_json::json!({"type": "user", "timestamp": time,
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1"}]},
            "toolUseResult": {"status": status}})
    }

    const TIME: Option<&str> = Some("2026-01-01T00:00:01Z");

    /// The first stored record holding the tool_use names the dispatcher,
    /// whether or not either record has a timestamp.
    #[test]
    fn a_dispatch_hangs_under_the_first_stored_holder_of_its_tool_use() {
        for (first, later) in [(TIME, TIME), (None, TIME), (TIME, None), (None, None)] {
            let (parent, _) = linked("ingest-holder", &[tool_use(first)], &[tool_use(later)]);
            assert_eq!(parent, None, "the orchestrator: {first:?}, {later:?}");
        }
        let (parent, _) = linked("ingest-holder", &[], &[tool_use(None)]);
        assert_eq!(parent.as_deref(), Some("w0"), "the only holder, untimed");
    }

    /// A dispatch whose results were stored before its edge takes
    /// `async_launched` if any says so, in either order and whether or not either record has a timestamp.
    #[test]
    fn a_dispatch_linked_late_takes_its_launch_over_any_other_result() {
        for (first, later) in [(TIME, TIME), (None, TIME), (TIME, None), (None, None)] {
            for (one, two) in [
                ("async_launched", "completed"),
                ("completed", "async_launched"),
            ] {
                let main = [
                    tool_use(TIME),
                    tool_result(first, one),
                    tool_result(later, two),
                ];
                let (_, result) = linked("ingest-late-result", &main, &[]);
                let want = Some("async_launched");
                assert_eq!(result.as_deref(), want, "{one} {first:?}, {two} {later:?}");
            }
        }
    }

    /// A subagent's record neither starts its session nor moves its start,
    /// and an orchestrator's earlier record stored later moves it back.
    #[test]
    fn a_session_starts_at_its_orchestrators_earliest_record_in_any_order() {
        let dir = test_dir("ingest-start");
        let mut store = Store::open(dir.join("strate.db")).expect("open");
        let conn = Store::open_reader(dir.join("strate.db")).expect("reader");
        let mut start_after = |file: &str, offset: u64, time: Option<&str>| {
            let path: std::sync::Arc<Path> = dir.join("projects/-work-x").join(file).into();
            let value = serde_json::json!({"type": "user", "timestamp": time,
                "message": {"content": "Lorem."}});
            let batch = Batch {
                path: path.clone(),
                events: vec![TailEvent::Record {
                    path,
                    offset,
                    value,
                }],
                checkpoint: None,
            };
            store.ingest_deferred(&batch).expect("stored");
            conn.query_row("SELECT started_at FROM sessions", [], |r| {
                r.get::<_, Option<String>>(0)
            })
            .expect("one session")
        };
        let (main, sub) = ("s1.jsonl", "s1/subagents/agent-a1.jsonl");
        assert_eq!(start_after(sub, 0, Some("2026-01-01T00:00:01Z")), None);
        assert_eq!(start_after(main, 0, None), None, "no time, no start");
        let five = Some("2026-01-01T00:00:05Z".to_string());
        assert_eq!(start_after(main, 10, five.as_deref()), five);
        assert_eq!(start_after(sub, 10, Some("2026-01-01T00:00:02Z")), five);
        let three = Some("2026-01-01T00:00:03Z".to_string());
        assert_eq!(start_after(main, 20, three.as_deref()), three);
        drop(conn);
        // Windows does not remove a directory holding an open database.
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn owner_comes_from_the_transcript_layout() {
        let session = owner_of(Path::new("/cfg/projects/-work-x/s1.jsonl"));
        assert_eq!(session.session_id, "s1");
        assert_eq!(session.agent_id, None);
        assert_eq!(session.project_dir.as_deref(), Some("-work-x"));

        let sub = owner_of(Path::new(
            "/cfg/projects/-work-x/s1/subagents/agent-a7.jsonl",
        ));
        assert_eq!(sub.session_id, "s1");
        assert_eq!(sub.agent_id.as_deref(), Some("a7"));
        assert_eq!(sub.project_dir.as_deref(), Some("-work-x"));
    }

    /// Two copies of strate tail on their own offsets, so each delivers every
    /// line: it still counts once, in any order.
    #[test]
    fn a_line_two_copies_read_is_counted_once() {
        let dir = test_dir("ingest-two-copies");
        let mut a = Store::open(dir.join("strate.db")).expect("open");
        let mut b = Store::open(dir.join("strate.db")).expect("open");
        // The unreadable line at `offset`, 10 bytes long.
        let line = |file: &str, offset: u64, reset: bool| {
            let path: std::sync::Arc<Path> = dir.join("projects/-work-x").join(file).into();
            let mut events = vec![TailEvent::Malformed {
                path: path.clone(),
                offset,
                error: "lorem".into(),
            }];
            if reset {
                let reason = crate::tail::ResetReason::Truncated;
                let path = path.clone();
                events.insert(0, TailEvent::Reset { path, reason });
            }
            Batch {
                path,
                events,
                checkpoint: Some(crate::tail::Checkpoint {
                    offset: offset + 10,
                    identity: crate::tail::FileIdentity {
                        volume: 0,
                        index: 0,
                    },
                    check: None,
                }),
            }
        };
        let count = |store: &Store| store.dropped_lines().expect("count");

        // In step, then one a whole read behind the other.
        a.ingest(&line("s1.jsonl", 0, false)).expect("a");
        b.ingest(&line("s1.jsonl", 0, false)).expect("b");
        assert_eq!(count(&a), 1);
        a.ingest(&line("s2.jsonl", 0, false)).expect("a");
        a.ingest(&line("s2.jsonl", 10, false)).expect("a");
        b.ingest(&line("s2.jsonl", 0, false)).expect("b");
        b.ingest(&line("s2.jsonl", 10, false)).expect("b");
        assert_eq!(count(&a), 3);

        // Both read a rewritten s2 again, over two batches, turn about.
        a.ingest(&line("s2.jsonl", 0, true)).expect("a");
        b.ingest(&line("s2.jsonl", 0, true)).expect("b");
        a.ingest(&line("s2.jsonl", 10, false)).expect("a");
        b.ingest(&line("s2.jsonl", 10, false)).expect("b");
        assert_eq!(count(&a), 3);

        // One is done, and the file grows, before the other is through.
        a.ingest(&line("s2.jsonl", 0, true)).expect("a");
        a.ingest(&line("s2.jsonl", 10, false)).expect("a");
        b.ingest(&line("s2.jsonl", 0, true)).expect("b");
        a.ingest(&line("s2.jsonl", 20, false)).expect("a");
        b.ingest(&line("s2.jsonl", 10, false)).expect("b");
        b.ingest(&line("s2.jsonl", 20, false)).expect("b");
        assert_eq!(count(&a), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
