//! [`search`]: finding an agent, past or live, by name, task or day (#20).

use std::collections::HashMap;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::Connection;
use serde::Serialize;

use super::{Chain, Tabs, listings, tabs};
use crate::store::{Result, account};
use crate::time::local_day;

/// What a search found: a subagent, a teammate, or a `/clear` chain, which
/// is one result however many links it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    /// The agent's row id, for `agent_transcript`; a chain's is the link
    /// its tab draws (a live one first, else the latest).
    pub id: i64,
    /// `orchestrator`, `subagent` or `teammate`.
    pub kind: String,
    /// A chain's latest: the drawn link's title, else the latest link's
    /// with one, where a link with no title goes by its own registry name.
    pub name: Option<String>,
    pub agent_type: Option<String>,
    /// The task it was dispatched with.
    pub description: Option<String>,
    pub cwd: Option<String>,
    pub session_id: String,
    /// `None` on an orchestrator.
    pub agent_id: Option<String>,
    /// Its first and last timed records (epoch ms), a chain's over every
    /// link. `None` with none.
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    /// A chain's links as their orchestrators' row ids, in start order,
    /// `id` included. Empty on a subagent or teammate.
    pub links: Vec<i64>,
}

/// Every agent matching all of `query`'s words, the newest last record
/// first, at most `limit`. A `YYYY-MM-DD` word, or a `YYYY-MM-DD..YYYY-MM-DD`
/// range in either order, matches an agent whose first to last record
/// touches those days in the store's zone. Any other word matches, in any
/// case, inside the agent's name, its registry name or its task. A chain
/// matches by each link's latest title and by its registry rows' current
/// names: a rename overwrites both, so an older name is found only while
/// another link's title still has it. A blank query finds nothing.
///
/// Spans come from the rollups; a stale session's are read from its
/// records, so a search is right while an upgrade is still being indexed.
pub fn search(conn: &Connection, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
    let query = Query::parse(query, account::zone(conn)?);
    if query.is_blank() {
        return Ok(Vec::new());
    }
    let tabs = tabs(conn)?;
    let mut mains = HashMap::new();
    let mut found = Vec::new();
    for agent in agents(conn)? {
        if agent.agent_id.is_none() {
            mains.insert(agent.id, agent);
        } else if query.matches(&agent, &[]) {
            found.push(agent);
        }
    }
    let listings = listings(conn)?;
    let listed = listed_names(conn, &tabs)?;
    for (at, chain) in tabs.chains.iter().enumerate() {
        let listed = listed.get(&at).map_or(&[][..], Vec::as_slice);
        let drawn = chain.drawn(&listings).0.orchestrator;
        if let Some((result, names)) = merge(chain, drawn, listed, &mut mains)
            && query.matches(&result, &names)
        {
            found.push(result);
        }
    }
    found.sort_by_key(|r| std::cmp::Reverse((r.last_ms, r.id)));
    found.truncate(limit);
    Ok(found)
}

/// A search's words.
struct Query {
    /// Lowercase; each has to be in one of the agent's texts.
    words: Vec<String>,
    /// First and last day, inclusive; the agent has to touch each range.
    days: Vec<(String, String)>,
    tz: TimeZone,
}

impl Query {
    fn parse(query: &str, tz: TimeZone) -> Self {
        let (mut words, mut days) = (Vec::new(), Vec::new());
        for word in query.split_whitespace() {
            let (from, to) = word.split_once("..").unwrap_or((word, word));
            match (day(from), day(to)) {
                (Some(a), Some(b)) => days.push((a.min(b).to_string(), a.max(b).to_string())),
                _ => words.push(word.to_lowercase()),
            }
        }
        Self { words, days, tz }
    }

    fn is_blank(&self) -> bool {
        self.words.is_empty() && self.days.is_empty()
    }

    /// Whether `agent`, also known by `names`, matches every word.
    fn matches(&self, agent: &SearchResult, names: &[String]) -> bool {
        let own = [&agent.name, &agent.description].into_iter().flatten();
        let texts: Vec<String> = own.chain(names).map(|t| t.to_lowercase()).collect();
        self.words
            .iter()
            .all(|word| texts.iter().any(|t| t.contains(word)))
            && (self.days.is_empty() || self.touches(agent))
    }

    fn touches(&self, agent: &SearchResult) -> bool {
        let day = |ms: Option<i64>| local_day(&self.tz, ms?);
        let (Some(first), Some(last)) = (day(agent.first_ms), day(agent.last_ms)) else {
            return false;
        };
        self.days
            .iter()
            .all(|(from, to)| *from <= last && first <= *to)
    }
}

/// `s` when it is a `YYYY-MM-DD` day.
fn day(s: &str) -> Option<Date> {
    s.parse().ok().filter(|d: &Date| d.to_string() == s)
}

/// Every agent row, each a result of its own.
fn agents(conn: &Connection) -> Result<Vec<SearchResult>> {
    let mut stale = HashMap::new();
    for session in account::stale(conn)? {
        let spans = account::spans(conn, &session)?;
        stale.insert(session, spans);
    }
    conn.prepare_cached(
        "SELECT id, kind, name, agent_type, description, cwd, session_id, agent_id,
             first_ms, last_ms FROM agents",
    )?
    .query_map([], |r| {
        let (session_id, agent_id) = (r.get::<_, String>(6)?, r.get(7)?);
        let (first_ms, last_ms) = match stale.get(&session_id) {
            Some(spans) => spans.get(&agent_id).copied().unzip(),
            None => (r.get(8)?, r.get(9)?),
        };
        Ok(SearchResult {
            id: r.get(0)?,
            kind: r.get(1)?,
            name: r.get(2)?,
            agent_type: r.get(3)?,
            description: r.get(4)?,
            cwd: r.get(5)?,
            session_id,
            agent_id,
            first_ms,
            last_ms,
            links: Vec::new(),
        })
    })?
    .collect()
}

/// A registry row's session and name.
type Listed = (String, String);

/// The named registry rows of each chain, by its place in `tabs`: live ones
/// first, then the latest seen. A row can name any link, or the process
/// root alone.
fn listed_names(conn: &Connection, tabs: &Tabs) -> Result<HashMap<usize, Vec<Listed>>> {
    let mut out: HashMap<usize, Vec<Listed>> = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT session_id, name FROM registry
         WHERE session_id IS NOT NULL AND name <> ''
         ORDER BY gone, last_seen_ms DESC, id DESC",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
        let (session, name) = row?;
        let at = tabs.by_session.get(&session);
        if let Some(&at) = at.or_else(|| tabs.by_root.get(&session)) {
            out.entry(at).or_default().push((session, name));
        }
    }
    Ok(out)
}

/// `chain` as one result, the row of link `drawn` under the chain's latest
/// name ([`SearchResult::name`]) and whole span, and every name stored for
/// it. Takes its links' rows out of `mains`; `None` when `drawn` has no row
/// there.
fn merge(
    chain: &Chain,
    drawn: i64,
    listed: &[Listed],
    mains: &mut HashMap<i64, SearchResult>,
) -> Option<(SearchResult, Vec<String>)> {
    let links: Vec<i64> = chain.links.iter().map(|l| l.orchestrator).collect();
    let rows: Vec<SearchResult> = links.iter().filter_map(|id| mains.remove(id)).collect();
    let registry_name = |session: &str| listed.iter().find(|(s, _)| s == session).map(|(_, n)| n);
    let latest = rows
        .iter()
        .rev()
        .find_map(|r| r.name.as_ref().or_else(|| registry_name(&r.session_id)))
        // A row can name the process root when no link is that session.
        .or(listed.first().map(|(_, n)| n))
        .cloned();
    let titles = rows.iter().filter_map(|r| r.name.clone());
    let names = titles
        .chain(listed.iter().map(|(_, n)| n.clone()))
        .collect();
    let first_ms = rows.iter().filter_map(|r| r.first_ms).min();
    let last_ms = rows.iter().filter_map(|r| r.last_ms).max();
    let row = rows.into_iter().find(|r| r.id == drawn)?;
    let result = SearchResult {
        name: row.name.clone().or(latest),
        first_ms,
        last_ms,
        links,
        ..row
    };
    Some((result, names))
}
