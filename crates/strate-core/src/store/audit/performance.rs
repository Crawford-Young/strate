//! The Performance read (#51): how well the harness works, over the cells
//! and GitHub cache [`super::audit`] reads, under the same filter (local
//! days, repos).
//!
//! - Outcome: per local day of the range, every day, the issues closed as
//!   completed and the PRs merged on it, each at its whole-life $ and
//!   main-agent active time (all the work charged to it, in the range or
//!   not), plus the range's spend with no outcome yet.
//! - Agents: per role and model, each dispatch with a cell in the range
//!   once, by outcome; main-agent rows per role and model, flagged. A bare
//!   dispatch ([`Cells::bare`]: its replies have no usable stamp) counts
//!   too, under its outcome, with no $ or tokens.
//! - Bottleneck: per local day and repo, your own time in the loop, a
//!   blocked proxy (a blocked dispatch's last record to its parent's next
//!   typed prompt or Agent/SendMessage dispatch, on the day it went quiet;
//!   a bare one is a report on its cell's day with no time, as nothing says
//!   when it went quiet),
//!   and the permission waits the hooks recorded (#52), on the day each
//!   started, in its agent's charge's repo. A minute of a session is one of
//!   these waits only ([`TreeWaits`]).
//!
//! The repo of anything an agent did is its effective charge's (#107); a
//! topic or no charge is in none (`""` in the repo filter).
//! - Waste: rework and errors in the range.
//!
//! A dispatch with no notification is running while its last record is
//! within 30 minutes of the store's newest record, so a read is the same
//! whenever it runs. A bare one is running until the store knows it
//! finished ([`FINISHED_SQL`]): its prompt's age says nothing of its reply.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use jiff::ToSpan;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::{Connection, params};
use serde::Serialize;

use super::cells::{self, Cell, Cells};
use super::gh::Gh;
use super::{AuditFilter, Tokens, role_key};
use crate::store::model::FINISHED_SQL;
use crate::store::{Result, account};
use crate::time::{Cat, USER_TOOLS, local_day, parse_timestamp};

/// A dispatch never notified is running while its last record is this
/// close to the store's newest.
const RUNNING_MS: i64 = 30 * 60 * 1000;

/// A context peak at or over this % of its model's window is a blowup.
const PEAK_PCT: f64 = 80.0;

/// Every day a cell can have, for an issue's whole life.
const ALL_DAYS: (&str, &str) = ("0001-01-01", "9999-12-31");

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Performance {
    pub outcome: Outcome,
    /// Main-agent rows first, then by $ (most first).
    pub agents: Vec<AgentRow>,
    pub bottleneck: Bottleneck,
    pub waste: Waste,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// Every local day of the range, in order, the quiet ones too.
    pub days: Vec<OutcomeDay>,
    /// The range's $ on no issue or epic: no charge, or a topic, repo or
    /// uncached PR charge.
    pub unlinked_usd: f64,
    /// How many charges have work in the range, priced or not, on no known
    /// issue or epic, no charge counting as one.
    pub unlinked_charges: i64,
    /// The range's $ on issues not closed (or not in the GitHub cache).
    pub open_usd: f64,
    pub open_issues: i64,
}

/// One local day: the issues closed as completed and the PRs merged on it,
/// each at its whole-life cost.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeDay {
    /// `YYYY-MM-DD`.
    pub day: String,
    pub issues_closed: i64,
    pub usd_per_closed_issue: Option<f64>,
    /// Main-agent active time, not subagent time.
    pub active_ms_per_closed_issue: Option<i64>,
    /// With linked work; a PR closing several issues counts once.
    pub prs_merged: i64,
    pub usd_per_merged_pr: Option<f64>,
    /// Everything spent on it.
    pub spend_usd: f64,
}

/// One role on one model; a main-agent row is a session's main agents.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    /// The agent's own role, else a subagent's or teammate's type, else
    /// `main` on a main-agent row; `""` when unknown.
    pub role: String,
    /// `""` when unknown.
    pub model: String,
    /// A main-agent row: no dispatches, so every count is 0.
    pub main: bool,
    /// Each dispatch with a cell in the range, once.
    pub dispatches: i64,
    /// Completed with no `NEEDS_CONTEXT:` line in the final report.
    pub completed: i64,
    pub blocked: i64,
    /// Failed or killed.
    pub failed: i64,
    /// Never notified, and quiet for over 30 minutes before the store's
    /// newest record; or a bare one the store knows has finished.
    pub no_report: i64,
    /// Never notified, last heard within those 30 minutes, or a bare one
    /// not known to have finished: no outcome yet.
    pub running: i64,
    /// SendMessage calls to these dispatches.
    pub followups: i64,
    /// Priced requests in the range.
    pub cost_usd: f64,
    pub usd_per_dispatch: Option<f64>,
    pub tokens: Tokens,
    /// Cache reads over all input: fresh, read and written.
    pub cache_hit_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bottleneck {
    /// By day, then repo; Unlinked last.
    pub days: Vec<BottleneckDay>,
    pub permission_waits: PermissionWaits,
}

/// Your time on one local day in one repo (`None`: in none).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BottleneckDay {
    pub day: String,
    pub repo: Option<String>,
    /// Answering questions and plan approvals.
    pub ask_ms: i64,
    /// From the last reply to your next prompt.
    pub prompt_wait_ms: i64,
    /// The blocked proxy, on the day the blocked dispatch went quiet, less
    /// the time its session spent in another wait.
    pub blocked_ms: i64,
    /// The main agent's active time.
    pub active_ms: i64,
    pub blocked_reports: i64,
    /// Permission prompts that started this day: answered ones' waits,
    /// less the time their session waited for you anyway.
    pub permission_ms: i64,
    /// Those prompts, open ones included.
    pub permission_prompts: i64,
}

/// What the hooks have recorded of permission prompts (#52).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionWaits {
    /// The local day of the first recorded prompt in the store, whatever
    /// the filter; `None`: none recorded, so the hooks have never run.
    pub recorded_since: Option<String>,
    /// Prompts in the range and filter still unanswered: counted in
    /// `permission_prompts`, not in `permission_ms`.
    pub open: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waste {
    /// SendMessage calls to a dispatch, of `send_messages` in all.
    pub followups: i64,
    pub send_messages: i64,
    /// Of `dispatches`.
    pub blocked: i64,
    pub dispatches: i64,
    pub no_report: i64,
    /// The role and model with the most no-report dispatches.
    pub no_report_top: Option<LaneCount>,
    /// `compact_boundary` records.
    pub compactions: i64,
    /// `/clear` successors started in the range.
    pub clears: i64,
    /// Agents, main agents too, whose deepest request reached 80% of
    /// their model's window.
    pub context_peaks_over_80: i64,
    pub deepest_peak: Option<Peak>,
    /// `api_error` system records: a request retried.
    pub api_retries: i64,
    /// API error messages, prompt-too-long ones included.
    pub api_errors: i64,
    pub prompt_too_long: i64,
    /// Issues with work in the range that GitHub saw reopened.
    pub reopened_issues: i64,
    /// Merged revert PRs, merged in the range.
    pub reverted_prs: i64,
    /// The repos with GitHub data the two counts above cover.
    pub repos: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneCount {
    pub role: String,
    pub model: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peak {
    pub pct: f64,
    /// `""` when unknown.
    pub model: String,
}

/// The performance read for `filter`. Fails on a day that is not
/// `YYYY-MM-DD`.
pub fn performance(conn: &Connection, filter: &AuditFilter) -> Result<Performance> {
    let range = Range::new(filter)?;
    let gh = Gh::load(conn)?;
    let whole_life = AuditFilter {
        from: ALL_DAYS.0.into(),
        to: ALL_DAYS.1.into(),
        ..filter.clone()
    };
    let cells = Cells::load(conn, &gh, &whole_life)?;
    let in_range: Vec<&Cell> = cells.list.iter().filter(|c| range.holds(&c.day)).collect();
    let read = Read {
        conn,
        filter,
        range,
        tz: account::zone(conn)?,
        gh,
        agents: AgentInfo::load_all(conn)?,
        newest: newest_record(conn)?,
    };
    let dispatches = read.dispatches(&cells, &in_range)?;
    let agents = read.agent_rows(&in_range, &dispatches);
    Ok(Performance {
        outcome: read.outcome(&cells, &in_range),
        bottleneck: read.bottleneck(&cells, &in_range, &dispatches)?,
        waste: read.waste(&cells, &in_range, &dispatches, &agents)?,
        agents,
    })
}

/// The filter's days, checked.
struct Range {
    from: String,
    to: String,
    first: Date,
    last: Date,
}

impl Range {
    fn new(filter: &AuditFilter) -> Result<Self> {
        let (from, to) = (cells::day(&filter.from)?, cells::day(&filter.to)?);
        let date = |s: &str| s.parse::<Date>().expect("a checked day");
        Ok(Self {
            first: date(from),
            last: date(to),
            from: from.into(),
            to: to.into(),
        })
    }

    fn holds(&self, day: &str) -> bool {
        (self.from.as_str()..=self.to.as_str()).contains(&day)
    }

    /// Every calendar day of the range, in order: a civil date is a wall-clock
    /// day, so a DST day of 23 or 25 hours is still one.
    fn days(&self) -> impl Iterator<Item = Date> {
        let last = self.last;
        self.first.series(1.day()).take_while(move |d| *d <= last)
    }
}

/// The store's newest record time: the clock "running" is judged by.
fn newest_record(conn: &Connection) -> Result<Option<i64>> {
    let newest: Option<String> =
        conn.query_row("SELECT max(timestamp) FROM events", [], |r| r.get(0))?;
    Ok(newest.as_deref().and_then(parse_timestamp))
}

/// Agents by (session, agent id; `None`: the main agent).
type AgentKey = (String, Option<String>);

/// An `agents` row as this read needs it.
struct AgentInfo {
    role: Option<String>,
    agent_type: Option<String>,
    model: Option<String>,
    outcome: Option<String>,
    followups: i64,
    peak: Option<f64>,
    /// A subagent's last record: as stored, and in ms.
    last: Option<(String, i64)>,
    /// The agent that dispatched it.
    parent: Option<AgentKey>,
}

impl AgentInfo {
    /// A subagent's or teammate's role: its own, else its stored type, else
    /// `""` (unknown).
    fn role(&self) -> &str {
        role_key(self.role.as_deref(), self.agent_type.as_deref(), false)
    }

    fn load_all(conn: &Connection) -> Result<HashMap<AgentKey, Self>> {
        let mut stmt = conn.prepare_cached(
            "SELECT a.session_id, a.agent_id, a.agent_type, a.model, a.outcome, a.followups,
                 a.context_peak_pct,
                 CASE WHEN a.agent_id IS NOT NULL THEN
                     (SELECT max(e.timestamp) FROM events AS e
                      WHERE e.session_id = a.session_id AND e.agent_id = a.agent_id)
                 END,
                 p.session_id, p.agent_id, a.role
             FROM agents AS a
             LEFT JOIN edges AS d ON d.child = a.id AND d.kind = 'dispatch'
             LEFT JOIN agents AS p ON p.id = d.parent",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next()? {
            let last: Option<String> = r.get(7)?;
            let parent: Option<String> = r.get(8)?;
            let info = Self {
                role: r.get(10)?,
                agent_type: r.get(2)?,
                model: r.get(3)?,
                outcome: r.get(4)?,
                followups: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                peak: r.get(6)?,
                last: last.and_then(|s| parse_timestamp(&s).map(|ms| (s, ms))),
                parent: match parent {
                    Some(session) => Some((session, r.get(9)?)),
                    None => None,
                },
            };
            out.insert((r.get(0)?, r.get(1)?), info);
        }
        Ok(out)
    }
}

/// A `permission_waits` row; `end` is `None` while it is open.
struct Permission {
    id: i64,
    agent: AgentKey,
    start: i64,
    end: Option<i64>,
}

/// What each wait of one session's agents (the main agent and its
/// dispatches) adds to the time you were waited on, in ms. They can wait at
/// the same time, so a minute goes to the first that has it of the main
/// agent's questions and prompt waits (as its cells have them), then the
/// permission waits, then the blocked dispatches, each of those in order of
/// start.
#[derive(Default)]
struct TreeWaits {
    /// By `permission_waits.id`; answered ones only.
    permission: HashMap<i64, i64>,
    /// By blocked dispatch, once its parent acted.
    blocked: HashMap<AgentKey, i64>,
}

/// Every session's waits, grouped once: a session's own are found without a
/// pass over the whole store's.
struct Trees<'a> {
    /// The permission waits, first to last.
    permissions: HashMap<&'a str, Vec<&'a Permission>>,
    /// The blocked dispatches, in no order.
    blocked: HashMap<&'a str, Vec<(&'a AgentKey, &'a AgentInfo)>>,
    /// The sessions read so far.
    waits: HashMap<&'a str, TreeWaits>,
}

/// The ms of `[start, end)` that no span of `counted` has, now counted:
/// `counted` stays disjoint.
fn count_once(counted: &mut Vec<(i64, i64)>, start: i64, end: i64) -> i64 {
    let end = end.max(start);
    let (mut from, mut to, mut shared) = (start, end, 0);
    counted.retain(|&(a, b)| {
        let apart = b <= start || end <= a;
        if !apart {
            shared += b.min(end) - a.max(start);
            (from, to) = (from.min(a), to.max(b));
        }
        apart
    });
    counted.push((from, to));
    end - start - shared
}

/// How a dispatch ended, as far as the store knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Completed,
    Blocked,
    Failed,
    NoReport,
    Running,
}

/// A subagent with a cell in the range.
struct Dispatch<'a> {
    key: AgentKey,
    info: Option<&'a AgentInfo>,
    role: String,
    model: String,
    status: Status,
    /// Its charge's repo.
    repo: Option<String>,
    /// The day of a bare dispatch's cell; `None`: it has a cell in the list.
    bare: Option<String>,
}

struct Read<'a> {
    conn: &'a Connection,
    filter: &'a AuditFilter,
    range: Range,
    tz: TimeZone,
    gh: Gh,
    agents: HashMap<AgentKey, AgentInfo>,
    newest: Option<i64>,
}

impl Read<'_> {
    /// Whether work in `repo` (`None`: in none, `""` in the filter) is in
    /// the filter.
    fn wanted(&self, repo: Option<&str>) -> bool {
        let slug = repo.unwrap_or("");
        self.filter.repos.is_empty() || self.filter.repos.iter().any(|w| w == slug)
    }

    /// The local day of `ms`, when the range holds it.
    fn day_in_range(&self, ms: i64) -> Option<String> {
        local_day(&self.tz, ms).filter(|d| self.range.holds(d))
    }

    fn outcome(&self, cells: &Cells, in_range: &[&Cell]) -> Outcome {
        // Whole life: per issue its $ and main-agent active ms; per PR
        // (its own repo) its $ and merge time.
        let mut issues: BTreeMap<(&str, i64), (f64, i64)> = BTreeMap::new();
        let mut prs: BTreeMap<(&str, i64), (f64, Option<i64>)> = BTreeMap::new();
        for cell in &cells.list {
            let Some((repo, issue, pr)) = cells.row_of(cell).place.issue() else {
                continue;
            };
            let usd = cell.share.cost_usd.unwrap_or(0.0);
            let life = issues.entry((repo, issue)).or_default();
            life.0 += usd;
            life.1 += cell.share.line.active_ms;
            if let Some(pr) = pr.and_then(|n| self.gh.pr(repo, issue, n)) {
                prs.entry((&pr.repo, pr.number))
                    .or_insert((0.0, pr.merged_at))
                    .0 += usd;
            }
        }
        let mut days: BTreeMap<Date, Day> = BTreeMap::new();
        for (&(repo, number), &life) in &issues {
            let closed = self
                .gh
                .issue(repo, number)
                .filter(|i| i.completed)
                .and_then(|i| i.closed.flatten());
            if let Some(d) = day(&mut days, closed.and_then(|at| self.day_in_range(at))) {
                d.closed.push(life);
            }
        }
        for &(usd, merged_at) in prs.values() {
            if let Some(d) = day(&mut days, merged_at.and_then(|at| self.day_in_range(at))) {
                d.merged.push(usd);
            }
        }
        let (mut unlinked_usd, mut unlinked) = (0.0, HashSet::new());
        let (mut open_usd, mut open) = (0.0, HashSet::new());
        for cell in in_range {
            let usd = cell.share.cost_usd.unwrap_or(0.0);
            if let Some(d) = day(&mut days, Some(cell.day.clone())) {
                d.spend += usd;
            }
            let row = cells.row_of(cell);
            match row.place.issue() {
                None => {
                    unlinked_usd += usd;
                    unlinked.insert(row.charge.as_str());
                }
                Some((repo, issue, _))
                    if self
                        .gh
                        .issue(repo, issue)
                        .is_none_or(|i| i.closed.is_none()) =>
                {
                    open_usd += usd;
                    open.insert((repo, issue));
                }
                Some(_) => {}
            }
        }
        Outcome {
            days: self
                .range
                .days()
                .map(|d| days.remove(&d).unwrap_or_default().row(d))
                .collect(),
            unlinked_usd,
            unlinked_charges: unlinked.len() as i64,
            open_usd,
            open_issues: open.len() as i64,
        }
    }

    /// Each subagent with a cell in the range, once, in cell order, then
    /// those with a bare one ([`Cells::bare`]).
    fn dispatches(&self, cells: &Cells, in_range: &[&Cell]) -> Result<Vec<Dispatch<'_>>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let bare = cells.bare.iter().filter(|c| self.range.holds(&c.day));
        let listed = in_range.iter().map(|c| (*c, None));
        for (cell, bare) in listed.chain(bare.map(|c| (c, Some(c.day.clone())))) {
            let Some(agent_id) = &cell.agent_id else {
                continue;
            };
            let key = (cell.session_id.clone(), Some(agent_id.clone()));
            if !seen.insert(key.clone()) {
                continue;
            }
            let info = self.agents.get(&key);
            let status = match info {
                Some(i) if bare.is_none() || i.outcome.is_some() => self.status(i),
                None if bare.is_none() => Status::NoReport,
                _ if self.finished(&cell.session_id, agent_id)? => Status::NoReport,
                _ => Status::Running,
            };
            out.push(Dispatch {
                role: info.map(AgentInfo::role).unwrap_or_default().to_string(),
                model: info
                    .and_then(|i| i.model.clone())
                    .or_else(|| cell.model.clone())
                    .unwrap_or_default(),
                status,
                repo: cells.row_of(cell).place.repo().map(str::to_string),
                info,
                key,
                bare,
            });
        }
        Ok(out)
    }

    /// Whether the store knows the subagent finished, whatever its outcome.
    fn finished(&self, session_id: &str, agent_id: &str) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM agents AS a
                 WHERE a.session_id = ?1 AND ifnull(a.agent_id, '') = ?2 AND {FINISHED_SQL})"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        stmt.query_row([session_id, agent_id], |r| r.get(0))
    }

    fn status(&self, info: &AgentInfo) -> Status {
        match info.outcome.as_deref() {
            Some("completed") => Status::Completed,
            Some("blocked") => Status::Blocked,
            Some(_) => Status::Failed,
            None => match (self.newest, &info.last) {
                (Some(newest), Some((_, last))) if newest - last <= RUNNING_MS => Status::Running,
                _ => Status::NoReport,
            },
        }
    }

    fn agent_rows(&self, in_range: &[&Cell], dispatches: &[Dispatch]) -> Vec<AgentRow> {
        let lanes: HashMap<&AgentKey, &Dispatch> = dispatches.iter().map(|d| (&d.key, d)).collect();
        let mut rows: HashMap<(bool, String, String), AgentRow> = HashMap::new();
        for cell in in_range {
            let lane = match &cell.agent_id {
                // A main agent's cell with no model carries no request.
                None => match &cell.model {
                    Some(model) => {
                        let info = self.agents.get(&(cell.session_id.clone(), None));
                        let role = role_key(info.and_then(|i| i.role.as_deref()), None, true);
                        (true, role.to_string(), model.clone())
                    }
                    None => continue,
                },
                Some(agent_id) => {
                    let key = (cell.session_id.clone(), Some(agent_id.clone()));
                    let Some(d) = lanes.get(&key) else { continue };
                    (false, d.role.clone(), d.model.clone())
                }
            };
            let row = rows
                .entry(lane.clone())
                .or_insert_with(|| AgentRow::new(lane));
            row.cost_usd += cell.share.cost_usd.unwrap_or(0.0);
            row.tokens.add(&cell.share.tokens);
        }
        for d in dispatches {
            let lane = (false, d.role.clone(), d.model.clone());
            let row = rows
                .entry(lane.clone())
                .or_insert_with(|| AgentRow::new(lane));
            row.dispatches += 1;
            row.followups += d.info.map_or(0, |i| i.followups);
            *match d.status {
                Status::Completed => &mut row.completed,
                Status::Blocked => &mut row.blocked,
                Status::Failed => &mut row.failed,
                Status::NoReport => &mut row.no_report,
                Status::Running => &mut row.running,
            } += 1;
        }
        let mut rows: Vec<AgentRow> = rows.into_values().map(AgentRow::finish).collect();
        rows.sort_by(|a, b| {
            b.main
                .cmp(&a.main)
                .then(b.cost_usd.total_cmp(&a.cost_usd))
                .then_with(|| (&a.role, &a.model).cmp(&(&b.role, &b.model)))
        });
        rows
    }

    fn bottleneck(
        &self,
        cells: &Cells,
        in_range: &[&Cell],
        dispatches: &[Dispatch],
    ) -> Result<Bottleneck> {
        let mut days: BTreeMap<DayKey, BottleneckDay> = BTreeMap::new();
        for cell in in_range.iter().filter(|c| c.agent_id.is_none()) {
            let t = cell.share.line;
            if t.active_ms == 0 && t.wait_ms == 0 {
                continue;
            }
            let repo = cells.row_of(cell).place.repo().map(str::to_string);
            let row = day_row(&mut days, &cell.day, repo);
            row.ask_ms += t.ask_ms;
            row.prompt_wait_ms += t.wait_ms - t.ask_ms;
            row.active_ms += t.active_ms;
        }
        let permissions = self.permissions()?;
        let mut trees = self.trees(&permissions);
        let permission_waits = self.permission_waits(&mut days, cells, &permissions, &mut trees)?;
        for d in dispatches.iter().filter(|d| d.status == Status::Blocked) {
            if let Some(day) = &d.bare {
                day_row(&mut days, day, d.repo.clone()).blocked_reports += 1;
                continue;
            }
            let Some((_, last)) = d.info.and_then(|i| i.last.as_ref()) else {
                continue;
            };
            let Some(day) = self.day_in_range(*last) else {
                continue;
            };
            let waits = self.tree(&mut trees, &d.key.0)?;
            let row = day_row(&mut days, &day, d.repo.clone());
            row.blocked_reports += 1;
            row.blocked_ms += waits.blocked.get(&d.key).copied().unwrap_or(0);
        }
        Ok(Bottleneck {
            days: days.into_values().collect(),
            permission_waits,
        })
    }

    /// Every recorded permission wait, first to last, less the questions and
    /// plan approvals: the time model counts those as ask time.
    fn permissions(&self) -> Result<Vec<Permission>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT w.id, a.session_id, a.agent_id, w.start_ms, w.end_ms, w.tool_name
             FROM permission_waits AS w JOIN agents AS a ON a.id = w.agent
             ORDER BY w.start_ms, w.id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let tool: Option<String> = r.get(5)?;
            if tool.is_some_and(|t| USER_TOOLS.contains(&t.as_str())) {
                continue;
            }
            out.push(Permission {
                id: r.get(0)?,
                agent: (r.get(1)?, r.get(2)?),
                start: r.get(3)?,
                end: r.get(4)?,
            });
        }
        Ok(out)
    }

    /// `permissions` and the blocked dispatches by session, none read yet.
    fn trees<'a>(&'a self, permissions: &'a [Permission]) -> Trees<'a> {
        let mut trees = Trees {
            permissions: HashMap::new(),
            blocked: HashMap::new(),
            waits: HashMap::new(),
        };
        for p in permissions {
            trees.permissions.entry(&p.agent.0).or_default().push(p);
        }
        for (key, info) in &self.agents {
            if self.status(info) == Status::Blocked {
                trees.blocked.entry(&key.0).or_default().push((key, info));
            }
        }
        trees
    }

    /// The waits of `session`'s agents, read once.
    fn tree<'t, 'a>(&self, trees: &'t mut Trees<'a>, session: &'a str) -> Result<&'t TreeWaits> {
        Ok(match trees.waits.entry(session) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let permissions = trees
                    .permissions
                    .get(session)
                    .map_or(&[][..], Vec::as_slice);
                let blocked = trees.blocked.get(session).map_or(&[][..], Vec::as_slice);
                e.insert(self.tree_waits(session, permissions, blocked)?)
            }
        })
    }

    /// Splits the time `session`'s agents waited, each minute once, over all
    /// of them and all days: what a wait is left with does not depend on the
    /// filter.
    fn tree_waits(
        &self,
        session: &str,
        permissions: &[&Permission],
        blocked: &[(&AgentKey, &AgentInfo)],
    ) -> Result<TreeWaits> {
        let mut counted: Vec<(i64, i64)> = account::main_runs(self.conn, session, &self.tz)?
            .into_iter()
            .filter(|(.., cat)| matches!(cat, Cat::Ask | Cat::Wait))
            .map(|(start, end, _)| (start, end))
            .collect();
        let mut out = TreeWaits::default();
        for p in permissions {
            if let Some(end) = p.end {
                out.permission
                    .insert(p.id, count_once(&mut counted, p.start, end));
            }
        }
        let mut blocked: Vec<(i64, &AgentKey, &AgentInfo, &str)> = blocked
            .iter()
            .filter_map(|&(key, info)| {
                let (stored, last) = info.last.as_ref()?;
                Some((*last, key, info, stored.as_str()))
            })
            .collect();
        blocked.sort_by_key(|&(last, key, ..)| (last, key));
        for (last, key, info, stored) in blocked {
            let answered = match &info.parent {
                Some(parent) => self.next_answer(parent, stored)?,
                None => None,
            };
            if let Some(at) = answered {
                out.blocked
                    .insert(key.clone(), count_once(&mut counted, last, at));
            }
        }
        Ok(out)
    }

    /// Adds each recorded permission wait in the range and filter to its
    /// start day's row, in its agent's charge's repo. An open wait (no answer
    /// stored yet) counts as a prompt with no time: its end is unknown, and
    /// the live needs-you view already shows a current one.
    fn permission_waits<'a>(
        &self,
        days: &mut BTreeMap<DayKey, BottleneckDay>,
        cells: &Cells,
        permissions: &'a [Permission],
        trees: &mut Trees<'a>,
    ) -> Result<PermissionWaits> {
        let mut open = 0;
        for p in permissions {
            let (session, agent_id) = &p.agent;
            let Some(day) = self.day_in_range(p.start) else {
                continue;
            };
            let repo = cells.repo_of(session, agent_id.as_deref());
            if !self.wanted(repo) {
                continue;
            }
            let row = day_row(days, &day, repo.map(str::to_string));
            row.permission_prompts += 1;
            if p.end.is_none() {
                open += 1;
                continue;
            }
            let waits = self.tree(trees, session)?;
            row.permission_ms += waits.permission.get(&p.id).copied().unwrap_or(0);
        }
        let first: Option<i64> =
            self.conn
                .query_row("SELECT min(start_ms) FROM permission_waits", [], |r| {
                    r.get(0)
                })?;
        Ok(PermissionWaits {
            recorded_since: first.and_then(|ms| local_day(&self.tz, ms)),
            open,
        })
    }

    /// When `parent` next acted on its own after `after` (a stored
    /// timestamp): a typed prompt, or an Agent or SendMessage dispatch.
    fn next_answer(&self, parent: &AgentKey, after: &str) -> Result<Option<i64>> {
        let at: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT min(timestamp) FROM events
                 WHERE session_id = ?1 AND agent_id IS ?2 AND timestamp > ?3
                   AND (prompt = 1 OR EXISTS (
                       SELECT 1 FROM json_each(tool_uses) AS u
                       WHERE json_extract(u.value, '$[1]') IN ('Agent', 'SendMessage')))",
            )?
            .query_row(params![parent.0, parent.1, after], |r| r.get(0))?;
        Ok(at.as_deref().and_then(parse_timestamp))
    }

    fn waste(
        &self,
        cells: &Cells,
        in_range: &[&Cell],
        dispatches: &[Dispatch],
        rows: &[AgentRow],
    ) -> Result<Waste> {
        let counts = self.event_counts(cells)?;
        let count = |status: Status| dispatches.iter().filter(|d| d.status == status).count();
        let no_report_top = rows
            .iter()
            .filter(|r| r.no_report > 0)
            .min_by_key(|r| Reverse(r.no_report))
            .map(|r| LaneCount {
                role: r.role.clone(),
                model: r.model.clone(),
                count: r.no_report,
            });
        // Peaks: the dispatches and the main agents with cells in range.
        let mains: BTreeSet<AgentKey> = in_range
            .iter()
            .filter(|c| c.agent_id.is_none())
            .map(|c| (c.session_id.clone(), None))
            .collect();
        let peaks: Vec<(f64, &str)> = mains
            .iter()
            .filter_map(|k| self.agents.get(k))
            .chain(dispatches.iter().filter_map(|d| d.info))
            .filter_map(|i| Some((i.peak?, i.model.as_deref().unwrap_or(""))))
            .collect();
        let reopened: HashSet<(&str, i64)> = in_range
            .iter()
            .filter_map(|c| cells.row_of(c).place.issue().map(|(repo, n, _)| (repo, n)))
            .filter(|&(repo, n)| {
                self.gh
                    .issue(repo, n)
                    .is_some_and(|i| i.reopened.is_some_and(|r| r > 0))
            })
            .collect();
        Ok(Waste {
            followups: dispatches
                .iter()
                .map(|d| d.info.map_or(0, |i| i.followups))
                .sum(),
            send_messages: counts.send_messages,
            blocked: count(Status::Blocked) as i64,
            dispatches: dispatches.len() as i64,
            no_report: count(Status::NoReport) as i64,
            no_report_top,
            compactions: counts.compactions,
            clears: self.clears(cells)?,
            context_peaks_over_80: peaks.iter().filter(|(p, _)| *p >= PEAK_PCT).count() as i64,
            deepest_peak: peaks
                .iter()
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|&(pct, model)| Peak {
                    pct,
                    model: model.to_string(),
                }),
            api_retries: counts.api_retries,
            api_errors: counts.api_errors,
            prompt_too_long: counts.prompt_too_long,
            reopened_issues: reopened.len() as i64,
            reverted_prs: self.reverts()?,
            repos: self.gh_repos()?,
        })
    }

    /// The flagged events in the range and filter, each in its agent's
    /// charge's repo.
    fn event_counts(&self, cells: &Cells) -> Result<EventCounts> {
        let mut out = EventCounts::default();
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_id, agent_id, timestamp, type, subtype,
                 json_array_length(message_to), api_error
             FROM events
             WHERE message_to IS NOT NULL OR api_error IS NOT NULL
                 OR subtype IN ('compact_boundary', 'api_error')",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let session: String = r.get(0)?;
            let agent: Option<String> = r.get(1)?;
            let at: Option<String> = r.get(2)?;
            let in_scope = at
                .as_deref()
                .and_then(parse_timestamp)
                .and_then(|ms| self.day_in_range(ms))
                .is_some()
                && self.wanted(cells.repo_of(&session, agent.as_deref()));
            if !in_scope {
                continue;
            }
            let system = r.get::<_, Option<String>>(3)?.as_deref() == Some("system");
            match r.get::<_, Option<String>>(4)?.as_deref() {
                Some("compact_boundary") if system => out.compactions += 1,
                Some("api_error") if system => out.api_retries += 1,
                _ => {}
            }
            out.send_messages += r.get::<_, Option<i64>>(5)?.unwrap_or(0);
            match r.get::<_, Option<String>>(6)?.as_deref() {
                Some("prompt_too_long") => {
                    out.api_errors += 1;
                    out.prompt_too_long += 1;
                }
                Some(_) => out.api_errors += 1,
                None => {}
            }
        }
        Ok(out)
    }

    /// `/clear` successors (continuation children) that started in the
    /// range, their main agent charged in the filter.
    fn clears(&self, cells: &Cells) -> Result<i64> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.session_id, s.started_at FROM edges AS e
             JOIN agents AS a ON a.id = e.child
             JOIN sessions AS s ON s.session_id = a.session_id
             WHERE e.kind = 'continuation'",
        )?;
        let mut rows = stmt.query([])?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            let session: String = r.get(0)?;
            let started: Option<String> = r.get(1)?;
            let in_range = started
                .as_deref()
                .and_then(parse_timestamp)
                .and_then(|ms| self.day_in_range(ms))
                .is_some();
            if in_range && self.wanted(cells.repo_of(&session, None)) {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Merged revert PRs of the filter's repos, merged in the range.
    fn reverts(&self) -> Result<i64> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT repo, merged_at FROM gh_reverts")?;
        let mut rows = stmt.query([])?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            let repo: String = r.get(0)?;
            let merged: String = r.get(1)?;
            let in_range = parse_timestamp(&merged)
                .and_then(|ms| self.day_in_range(ms))
                .is_some();
            if in_range && self.wanted(Some(&repo)) {
                n += 1;
            }
        }
        Ok(n)
    }

    /// The filter's repos with a successful GitHub refresh.
    fn gh_repos(&self) -> Result<i64> {
        let slugs: Vec<String> = self
            .conn
            .prepare_cached("SELECT slug FROM gh_repos WHERE fetched_at IS NOT NULL")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_>>()?;
        Ok(slugs.iter().filter(|s| self.wanted(Some(s))).count() as i64)
    }
}

/// The entry of local day `day` (`YYYY-MM-DD`).
fn day(days: &mut BTreeMap<Date, Day>, day: Option<String>) -> Option<&mut Day> {
    Some(days.entry(day?.parse::<Date>().ok()?).or_default())
}

/// A bottleneck row's key: by day, then repo with Unlinked last.
type DayKey = (String, bool, Option<String>);

fn day_row<'a>(
    days: &'a mut BTreeMap<DayKey, BottleneckDay>,
    day: &str,
    repo: Option<String>,
) -> &'a mut BottleneckDay {
    days.entry((day.to_string(), repo.is_none(), repo.clone()))
        .or_insert_with(|| BottleneckDay {
            day: day.to_string(),
            repo,
            ask_ms: 0,
            prompt_wait_ms: 0,
            blocked_ms: 0,
            active_ms: 0,
            blocked_reports: 0,
            permission_ms: 0,
            permission_prompts: 0,
        })
}

/// One day's closed issues (whole-life $, active ms), merged PRs' $ and
/// spend.
#[derive(Default)]
struct Day {
    closed: Vec<(f64, i64)>,
    merged: Vec<f64>,
    spend: f64,
}

impl Day {
    fn row(self, date: Date) -> OutcomeDay {
        let mean = |xs: &[f64]| (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64);
        let usd: Vec<f64> = self.closed.iter().map(|c| c.0).collect();
        let n = self.closed.len() as i64;
        let active: i64 = self.closed.iter().map(|c| c.1).sum();
        OutcomeDay {
            day: date.to_string(),
            issues_closed: n,
            usd_per_closed_issue: mean(&usd),
            active_ms_per_closed_issue: (n > 0).then(|| active / n),
            prs_merged: self.merged.len() as i64,
            usd_per_merged_pr: mean(&self.merged),
            spend_usd: self.spend,
        }
    }
}

#[derive(Default)]
struct EventCounts {
    send_messages: i64,
    compactions: i64,
    api_retries: i64,
    api_errors: i64,
    prompt_too_long: i64,
}

impl AgentRow {
    fn new((main, role, model): (bool, String, String)) -> Self {
        Self {
            role,
            model,
            main,
            dispatches: 0,
            completed: 0,
            blocked: 0,
            failed: 0,
            no_report: 0,
            running: 0,
            followups: 0,
            cost_usd: 0.0,
            usd_per_dispatch: None,
            tokens: Tokens::default(),
            cache_hit_pct: None,
        }
    }

    fn finish(mut self) -> Self {
        let t = &self.tokens;
        let input = t
            .input
            .saturating_add(t.cache_read)
            .saturating_add(t.cache_write);
        self.cache_hit_pct = (input > 0).then_some(t.cache_read as f64 * 100.0 / input as f64);
        self.usd_per_dispatch =
            (self.dispatches > 0).then_some(self.cost_usd / self.dispatches as f64);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_hit_rate_survives_token_sums_past_i64_max() {
        let mut row = AgentRow::new((true, "lorem".into(), "m".into()));
        row.tokens = Tokens {
            input: i64::MAX,
            output: 0,
            cache_read: i64::MAX,
            cache_write: 7,
        };
        let pct = row.finish().cache_hit_pct.expect("input is positive");
        assert!(pct.is_finite() && (0.0..=100.0).contains(&pct), "{pct}");
    }
}
