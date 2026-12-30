//! Cloud sessions in the store (#178, migration 0025): the last good roster
//! read from the company's roster comment ([`crate::cloud`]), and how the
//! live views draw it.
//!
//! Each root of the roster's tree is a tab of its own: a session whose
//! `parent_id` is null or names no session of the roster, or the first (in
//! roster order) of a cycle of parents, which breaks there. Its live graph
//! is its whole tree, every session under its parent by a `directs` edge,
//! finished ones too: no Audit keeps cloud sessions, so the roster is all
//! there is. A tab is live while any session of its tree runs (not
//! completed or failed). Cloud ids are the rows' ids negated, so they never
//! name an agent row; a session keeps its row across rosters, and a
//! departed session's id is never handed out again (AUTOINCREMENT).
//!
//! A blocked session waits on the user: it is a `cloud` needs-you row on
//! its root's tab. Cost, context and transcripts stay on the server: a
//! cloud agent has none ([`GraphAgent::cost_usd`] and the context fields
//! are `None`, never 0).

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::model::{ChargeSource, Lane};
use super::views::{AgentState, GraphAgent, GraphEdge, LiveGraph, NeedsYou, Tab};
use super::{Result, Store};
use crate::charge::parse_agent_name;
use crate::cloud::{Roster, STALE_AFTER, Status};

/// How fresh the roster is, and whether the last read failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRoster {
    /// The issue it is read from, `owner/repo#N`.
    pub source: String,
    /// The last good roster's `written_at`, as written; `None` before one.
    pub written_at: Option<String>,
    pub written_at_ms: Option<i64>,
    /// When it goes stale: `written_at` plus [`STALE_AFTER`].
    pub stale_at_ms: Option<i64>,
    /// The last read, good or failed.
    pub checked_at_ms: Option<i64>,
    /// Why the last read failed; `None` after a good one.
    pub error: Option<String>,
}

impl CloudRoster {
    /// Whether the roster is stale at `now_ms`; never before a good read.
    pub fn stale(&self, now_ms: i64) -> bool {
        self.stale_at_ms.is_some_and(|at| now_ms >= at)
    }
}

/// What the roster says of a cloud session beyond the graph's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAgent {
    /// `None` for a launched session the roster does not list (#113): how it
    /// is doing is unknown. [`GraphAgent::state`] is then a neutral
    /// [`AgentState::Idle`], which a host must not show as idle.
    pub status: Option<Status>,
    /// Its claude.ai/code page; `None` when neither the roster nor its
    /// launch gives one.
    pub url: Option<String>,
    pub tags: Vec<String>,
    /// When the roster last saw it change, as written; `None` as `status`.
    pub updated_at: Option<String>,
}

/// What is known of one cloud session, from the roster or its launch.
pub(super) struct Session {
    pub session_id: String,
    pub title: String,
    pub model: Option<String>,
    pub state: AgentState,
    pub cloud: CloudAgent,
}

impl Session {
    /// It as agent `id` under `parent`.
    pub fn node(self, id: i64, parent: Option<i64>) -> GraphAgent {
        let parsed = parse_agent_name(&self.title);
        let charge = parsed.as_ref().map(|p| p.charge.clone());
        GraphAgent {
            id,
            agent_id: None,
            kind: "orchestrator".into(),
            name: Some(self.title),
            agent_type: None,
            description: None,
            model: self.model,
            state: self.state,
            cost_usd: None,
            context_tokens: None,
            context_pct: None,
            parent,
            session_id: self.session_id,
            role: parsed.as_ref().and_then(|p| p.role.clone()),
            lane: Lane::Cloud,
            charge_key: parsed.map(|p| p.key),
            charge_source: if charge.is_some() {
                ChargeSource::Name
            } else {
                ChargeSource::Unlinked
            },
            charge,
            links: Vec::new(),
            cwd: None,
            git_branch: None,
            cloud: Some(self.cloud),
        }
    }
}

/// Every session the roster lists, by its session id.
pub(super) fn listed(conn: &Connection) -> Result<HashMap<String, Session>> {
    let rows = Forest::read(conn)?.rows;
    Ok(rows
        .iter()
        .map(|row| (row.session_id.clone(), row.session()))
        .collect())
}

impl Store {
    /// Replaces the stored roster with `roster`, read from `source` at
    /// `now_ms`, in one transaction: a session keeps its row, one no longer
    /// listed goes, and the error clears.
    pub fn cloud_replace(&mut self, source: &str, roster: &Roster, now_ms: i64) -> Result<()> {
        let tx = self.transaction()?;
        let conn = &tx.tx;
        conn.execute(
            "INSERT INTO cloud_roster (id, source, comment_id, written_at, written_at_ms,
                 checked_at_ms, error)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, NULL)
             ON CONFLICT (id) DO UPDATE SET source = excluded.source,
                 comment_id = excluded.comment_id, written_at = excluded.written_at,
                 written_at_ms = excluded.written_at_ms,
                 checked_at_ms = excluded.checked_at_ms, error = NULL",
            params![
                source,
                roster.comment_id,
                roster.written_at,
                roster.written_at_ms,
                now_ms
            ],
        )?;
        let ids: Vec<&str> = roster.sessions.iter().map(|s| s.id.as_str()).collect();
        conn.execute(
            "DELETE FROM cloud_sessions
             WHERE session_id NOT IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(&ids).expect("strings serialize")],
        )?;
        let mut upsert = conn.prepare(
            "INSERT INTO cloud_sessions (session_id, seq, parent_id, title, status, model, tags,
                 updated_at, updated_at_ms, url, first_seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (session_id) DO UPDATE SET seq = excluded.seq,
                 parent_id = excluded.parent_id, title = excluded.title,
                 status = excluded.status, model = excluded.model, tags = excluded.tags,
                 updated_at = excluded.updated_at, updated_at_ms = excluded.updated_at_ms,
                 url = excluded.url",
        )?;
        for (seq, s) in roster.sessions.iter().enumerate() {
            upsert.execute(params![
                s.id,
                seq as i64,
                s.parent_id,
                s.title,
                s.status.as_str(),
                s.model,
                serde_json::to_string(&s.tags).expect("strings serialize"),
                s.updated_at,
                crate::cloud::parse_time(&s.updated_at),
                s.url,
                now_ms,
            ])?;
        }
        drop(upsert);
        tx.commit()
    }

    /// Records a failed read of `source` at `now_ms`, keeping the last good
    /// roster.
    pub fn cloud_record_error(&mut self, source: &str, error: &str, now_ms: i64) -> Result<()> {
        let tx = self.transaction()?;
        tx.tx.execute(
            "INSERT INTO cloud_roster (id, source, checked_at_ms, error) VALUES (1, ?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET source = excluded.source,
                 checked_at_ms = excluded.checked_at_ms, error = excluded.error",
            params![source, now_ms, error],
        )?;
        tx.commit()
    }

    /// Keeps the stored roster only when it was read from `source`: with
    /// cloud off (`None`) or set to another issue, every cloud row goes, so
    /// nothing is drawn from a source the host no longer reads.
    pub fn cloud_retain(&mut self, source: Option<&str>) -> Result<()> {
        let stored: Option<String> = self
            .conn
            .query_row("SELECT source FROM cloud_roster", [], |r| r.get(0))
            .optional()?;
        if stored.is_none() || stored.as_deref() == source {
            return Ok(());
        }
        let tx = self.transaction()?;
        tx.tx
            .execute_batch("DELETE FROM cloud_sessions; DELETE FROM cloud_roster;")?;
        tx.commit()
    }
}

/// The roster's freshness and last error; `None` with cloud off or never
/// read.
pub fn cloud_roster(conn: &Connection) -> Result<Option<CloudRoster>> {
    conn.prepare_cached(
        "SELECT source, written_at, written_at_ms, checked_at_ms, error FROM cloud_roster",
    )?
    .query_row([], |r| {
        let written_at_ms: Option<i64> = r.get(2)?;
        Ok(CloudRoster {
            source: r.get(0)?,
            written_at: r.get(1)?,
            written_at_ms,
            stale_at_ms: written_at_ms.map(|at| at + STALE_AFTER.as_millis() as i64),
            checked_at_ms: r.get(3)?,
            error: r.get(4)?,
        })
    })
    .optional()
}

/// One stored session.
struct Row {
    id: i64,
    session_id: String,
    first_seen_ms: i64,
    title: String,
    status: Status,
    model: Option<String>,
    tags: Vec<String>,
    updated_at: String,
    updated_at_ms: Option<i64>,
    url: Option<String>,
}

impl Row {
    fn session(&self) -> Session {
        Session {
            session_id: self.session_id.clone(),
            title: self.title.clone(),
            model: self.model.clone(),
            state: state(self.status),
            cloud: CloudAgent {
                status: Some(self.status),
                url: self.url.clone(),
                tags: self.tags.clone(),
                updated_at: Some(self.updated_at.clone()),
            },
        }
    }
}

/// One tab's tree: its root and every session under it, root first, then
/// each subtree in roster order; `parent` by index into the rows.
struct Tree {
    members: Vec<usize>,
}

/// The stored sessions in roster order, each one's parent (an index), and
/// the trees, in roster order of their roots.
struct Forest {
    rows: Vec<Row>,
    parent: Vec<Option<usize>>,
    trees: Vec<Tree>,
}

impl Forest {
    fn read(conn: &Connection) -> Result<Self> {
        let mut parents: Vec<Option<String>> = Vec::new();
        let rows: Vec<Row> = conn
            .prepare_cached(
                "SELECT id, session_id, parent_id, title, status, model, tags, updated_at,
                     updated_at_ms, url, first_seen_ms
                 FROM cloud_sessions ORDER BY seq, id",
            )?
            .query_map([], |r| {
                let tags: String = r.get(6)?;
                let status: String = r.get(4)?;
                Ok((
                    r.get::<_, Option<String>>(2)?,
                    Row {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        title: r.get(3)?,
                        // The table's CHECK allows only these.
                        status: Status::parse(&status).unwrap_or(Status::Failed),
                        model: r.get(5)?,
                        tags: serde_json::from_str(&tags).unwrap_or_default(),
                        updated_at: r.get(7)?,
                        updated_at_ms: r.get(8)?,
                        url: r.get(9)?,
                        first_seen_ms: r.get(10)?,
                    },
                ))
            })?
            .map(|row| {
                row.map(|(parent, row)| {
                    parents.push(parent);
                    row
                })
            })
            .collect::<Result<_>>()?;
        let index = |id: &str| rows.iter().position(|r| r.session_id == id);
        let mut parent: Vec<Option<usize>> = parents
            .iter()
            .map(|p| p.as_deref().and_then(index))
            .collect();
        break_cycles(&mut parent);
        let mut trees = Vec::new();
        for root in (0..rows.len()).filter(|&i| parent[i].is_none()) {
            let mut members = Vec::new();
            let mut stack = vec![root];
            while let Some(at) = stack.pop() {
                members.push(at);
                stack.extend((0..rows.len()).rev().filter(|&c| parent[c] == Some(at)));
            }
            trees.push(Tree { members });
        }
        Ok(Self {
            rows,
            parent,
            trees,
        })
    }

    /// The tree whose root has cloud id `id`.
    fn tree(&self, id: i64) -> Option<&Tree> {
        self.trees
            .iter()
            .find(|t| -self.rows[t.members[0]].id == id)
    }

    fn root_of(&self, at: usize) -> usize {
        let mut at = at;
        while let Some(up) = self.parent[at] {
            at = up;
        }
        at
    }
}

/// Cuts each cycle of parents at its first member in roster order (the
/// lowest index), which becomes a root.
fn break_cycles(parent: &mut [Option<usize>]) {
    for start in 0..parent.len() {
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut at = Some(start);
        while let Some(i) = at {
            if !seen.insert(i) {
                let from = path.iter().position(|&p| p == i).expect("on the path");
                let first = *path[from..].iter().min().expect("a cycle has members");
                parent[first] = None;
                break;
            }
            path.push(i);
            at = parent[i];
        }
    }
}

/// How the canvas reads a status: blocked waits on the user, review-ready
/// rests, completed and failed are done.
fn state(status: Status) -> AgentState {
    match status {
        Status::Working => AgentState::Working,
        Status::Blocked => AgentState::NeedsYou,
        Status::ReviewReady => AgentState::Idle,
        Status::Completed | Status::Failed => AgentState::Done,
    }
}

/// Most urgent first: needs you, working, idle, done.
fn urgency(state: AgentState) -> u8 {
    match state {
        AgentState::NeedsYou => 0,
        AgentState::Working => 1,
        AgentState::Idle => 2,
        AgentState::Done => 3,
    }
}

/// `ms` as the transcripts stamp time, `YYYY-MM-DDTHH:MM:SS.mmmZ`, so a
/// cloud tab's start sorts with the local tabs' starts.
fn utc(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Every cloud tab, in roster order of its root. A tab's start is when
/// strate first stored its root: a rewrite of the roster never moves it.
pub(super) fn tabs(conn: &Connection) -> Result<Vec<Tab>> {
    let forest = Forest::read(conn)?;
    Ok(forest
        .trees
        .iter()
        .map(|tree| {
            let root = &forest.rows[tree.members[0]];
            let rows = tree.members.iter().map(|&i| &forest.rows[i]);
            let needs_you = rows.clone().filter(|r| r.status == Status::Blocked).count() as i64;
            Tab {
                id: -root.id,
                name: root.title.clone(),
                fallback: false,
                cost_usd: None,
                unpriced: 0,
                state: rows
                    .clone()
                    .map(|r| state(r.status))
                    .min_by_key(|&s| urgency(s))
                    .unwrap_or(AgentState::Done),
                needs_you,
                session_id: Some(root.session_id.clone()),
                live: rows.clone().any(|r| !r.status.finished()),
                started_at: Some(utc(root.first_seen_ms)),
                director: None,
                pid: None,
                started_at_ms: None,
                kind: None,
                bg_id: None,
                cloud: true,
            }
        })
        .collect())
}

/// The tree of the cloud tab `id`; `None` when no cloud root has that id.
pub(super) fn graph(conn: &Connection, id: i64) -> Result<Option<LiveGraph>> {
    let forest = Forest::read(conn)?;
    let Some(tree) = forest.tree(id) else {
        return Ok(None);
    };
    let mut agents = Vec::with_capacity(tree.members.len());
    let mut edges = Vec::new();
    for &at in &tree.members {
        let row = &forest.rows[at];
        let parent = forest.parent[at].map(|p| -forest.rows[p].id);
        if let Some(parent) = parent {
            edges.push(GraphEdge {
                kind: "directs".into(),
                parent,
                child: -row.id,
            });
        }
        agents.push(row.session().node(-row.id, parent));
    }
    let root = &forest.rows[tree.members[0]];
    Ok(Some(LiveGraph {
        session_id: root.session_id.clone(),
        live: tree
            .members
            .iter()
            .any(|&i| !forest.rows[i].status.finished()),
        session_cost_usd: None,
        run_ms: None,
        agents,
        edges,
        pid: None,
        started_at_ms: None,
        roster: cloud_roster(conn)?,
    }))
}

/// A needs-you row per blocked session, on its root's tab, waiting for the
/// session named by its title since the roster last saw it change.
pub(super) fn waits(conn: &Connection) -> Result<Vec<NeedsYou>> {
    let forest = Forest::read(conn)?;
    Ok(forest
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.status == Status::Blocked)
        .map(|(at, r)| NeedsYou {
            source: "cloud".into(),
            session_id: Some(r.session_id.clone()),
            agent_id: None,
            waiting_for: Some(r.title.clone()),
            since_ms: r.updated_at_ms,
            tab: Some(-forest.rows[forest.root_of(at)].id),
            bg_id: None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cycle_breaks_at_its_first_member_and_a_chain_into_it_keeps_its_parent() {
        // 0 -> 1 -> 2 -> 1 (a cycle of 1 and 2 entered from 0), 3 -> 3.
        let mut parent = vec![Some(1), Some(2), Some(1), Some(3)];
        break_cycles(&mut parent);
        assert_eq!(parent, [Some(1), None, Some(1), None]);
    }

    #[test]
    fn states_order_by_urgency() {
        let mut states = [
            AgentState::Done,
            AgentState::Idle,
            AgentState::Working,
            AgentState::NeedsYou,
        ];
        states.sort_by_key(|&s| urgency(s));
        assert_eq!(
            states,
            [
                AgentState::NeedsYou,
                AgentState::Working,
                AgentState::Idle,
                AgentState::Done
            ]
        );
    }
}
