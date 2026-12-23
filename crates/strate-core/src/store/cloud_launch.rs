//! Cloud sessions a local agent started with `claude --cloud` (#113,
//! migration 0029), drawn under it on its own tab.
//!
//! A command only makes a candidate ([`cloud_launches`]). It is drawn once
//! its tool_result names the session it started: a claude.ai/code link, a
//! `Session ID:` line or a JSON `session_id`. An error, or a result that
//! names none, draws nothing. The launches of one command pair with the
//! distinct sessions of its result in order; when the counts differ, which
//! is whose is a guess, so the name and task are left out of the title. A
//! link alone may be one the output only mentions (a commit trailer, say),
//! so with more sessions than launches only the CLI's own answers count.
//!
//! Nothing local says how the session is doing. While the roster
//! ([`super::cloud`]) lists it, the roster's facts are drawn; else its
//! status, model and cost are unknown, never 0 or idle.
//!
//! A row is a function of its command's and result's stored events, so a
//! rebuild adds what is missing and keeps the rest, and their ids.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use serde_json::Value;

use super::Result;
use super::cloud::{self, CloudAgent, CloudRoster, Session};
use super::model::{result_event, result_text};
use super::views::{AgentState, GraphAgent, GraphEdge};
use crate::cloud::{URL_BASE, session_url};
use crate::discovery::cloud_launches;

/// Launch row `n` is drawn as agent `LAUNCH_IDS - n`: below every roster
/// id (a small row id, negated), and exact in a JS number.
const LAUNCH_IDS: i64 = -(1 << 40);

/// A session a tool_result names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    session_id: String,
    title: Option<String>,
    url: Option<String>,
    /// By JSON or its label, as the CLI answers; not by a link alone.
    answered: bool,
}

fn blocks(value: &Value) -> &[Value] {
    value["message"]["content"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

/// Stores the cloud launches in record `value` of agent row `agent` (each
/// with the tool_result already stored when `stored`, if any), and the
/// launch result it carries.
pub(super) fn record(conn: &Connection, agent: i64, value: &Value, stored: bool) -> Result<()> {
    for block in blocks(value) {
        match block["type"].as_str() {
            Some("tool_use") if matches!(block["name"].as_str(), Some("Bash" | "PowerShell")) => {
                let (Some(id), Some(command)) =
                    (block["id"].as_str(), block["input"]["command"].as_str())
                else {
                    continue;
                };
                let found = cloud_launches(command);
                if found.is_empty() {
                    continue;
                }
                let mentions = serde_json::to_string(&ids(command)).expect("strings serialize");
                for (seq, launch) in found.iter().enumerate() {
                    let task = launch.task.as_deref().and_then(|t| t.trim().lines().next());
                    conn.prepare_cached(
                        "INSERT OR IGNORE INTO cloud_launches
                             (agent, tool_use_id, seq, at, name, task, mentions)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )?
                    .execute(params![
                        agent,
                        id,
                        seq as i64,
                        value["timestamp"].as_str(),
                        launch.name.as_deref().map(str::trim),
                        task.map(str::trim),
                        mentions,
                    ])?;
                }
                if stored && let Some(raw) = result_event(conn, agent, id)? {
                    result_in(conn, id, &raw)?;
                }
            }
            Some("tool_result") => {
                if let Some(id) = block["tool_use_id"].as_str() {
                    result(conn, id, value, block)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Gives launches `id` the sessions their tool_result in record `raw` names.
fn result_in(conn: &Connection, id: &str, raw: &str) -> Result<()> {
    let value: Value = serde_json::from_str(raw).unwrap_or_default();
    match blocks(&value).iter().find(|b| b["tool_use_id"] == id) {
        Some(block) => result(conn, id, &value, block),
        None => Ok(()),
    }
}

/// Gives launches `id` the sessions tool_result `block` of `value` names.
fn result(conn: &Connection, id: &str, value: &Value, block: &Value) -> Result<()> {
    type Launch = (i64, Option<String>, Option<String>, String);
    let launches: Vec<Launch> = conn
        .prepare_cached(
            "SELECT id, coalesce(name, ''), task, mentions FROM cloud_launches
             WHERE tool_use_id = ?1 AND session_id IS NULL ORDER BY seq",
        )?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_>>()?;
    if launches.is_empty() || block["is_error"] == true {
        return Ok(());
    }
    let mentions: Vec<String> = serde_json::from_str(&launches[0].3).unwrap_or_default();
    let mut found = named(&result_text(value, block), &mentions);
    if found.len() > launches.len() {
        found.retain(|s| s.as_ref().is_some_and(|s| s.answered));
    }
    let paired = found.len() == launches.len();
    for ((row, name, task, _), session) in launches.into_iter().zip(found) {
        let Some(session) = session else { continue };
        let name = name.filter(|n| paired && !n.is_empty());
        let title = name.or(session.title).or(task.filter(|_| paired));
        conn.prepare_cached(
            "UPDATE cloud_launches SET session_id = ?2, title = ?3, url = ?4 WHERE id = ?1",
        )?
        .execute(params![row, session.session_id, title, session.url])?;
    }
    Ok(())
}

/// The session id `text` starts with.
fn id_at(text: &str) -> Option<&str> {
    let tail = text.strip_prefix("session_")?;
    let end = tail
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(tail.len());
    (end > 0).then(|| &text[.."session_".len() + end])
}

/// Every session id in `text`.
fn ids(text: &str) -> Vec<&str> {
    text.match_indices("session_")
        .filter_map(|(at, _)| id_at(&text[at..]))
        .collect()
}

/// The session claude.ai/code link `url` names, and the link without its
/// query; `None` for any other link.
fn linked(url: &str) -> Option<(&str, &str)> {
    let page = url.split(['?', '#']).next()?;
    let id = id_at(page.strip_prefix(URL_BASE)?)?;
    let rest = &page[URL_BASE.len() + id.len()..];
    (session_url(page) && (rest.is_empty() || rest.starts_with('/'))).then_some((id, page))
}

/// The distinct sessions tool_result `text` names, in order, but those in
/// `mentions`; `None` for each JSON answer that says its launch failed.
fn named(text: &str, mentions: &[String]) -> Vec<Option<Named>> {
    let mut out: Vec<Option<Named>> = Vec::new();
    let mut add = |id: &str, title: Option<&str>, url: Option<&str>, answered: bool| {
        if mentions.iter().any(|m| m == id) {
            return;
        }
        let url = url.map(str::to_string);
        match out.iter_mut().flatten().find(|n| n.session_id == id) {
            Some(known) => {
                known.url = known.url.take().or(url);
                known.answered |= answered;
            }
            None => out.push(Some(Named {
                session_id: id.to_string(),
                title: title
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string),
                url,
                answered,
            })),
        }
    };
    let mut failed = Vec::new();
    let mut at = 0;
    while let Some(next) = text[at..].find(['{', 'h', 'S']) {
        at += next;
        let rest = &text[at..];
        if rest.starts_with('{') {
            let mut json = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
            if let Some(Ok(value)) = json.next() {
                let id = value["session_id"].as_str();
                if value["ok"] == false {
                    failed.push(at);
                    at += json.byte_offset();
                    continue;
                }
                if let Some(id) = id.filter(|id| id_at(id) == Some(id)) {
                    let url = value["url"].as_str().and_then(linked);
                    let url = url.filter(|(of, _)| *of == id).map(|(_, page)| page);
                    add(id, value["title"].as_str(), url, true);
                    at += json.byte_offset();
                    continue;
                }
            }
        } else if rest.starts_with(URL_BASE) {
            let end = rest
                .find(|c: char| c.is_whitespace() || c.is_control() || "\"'`<>()[]{}".contains(c))
                .unwrap_or(rest.len());
            if let Some((id, page)) = linked(rest[..end].trim_end_matches(['.', ',', ';', ':'])) {
                add(id, None, Some(page), false);
            }
            at += end;
            continue;
        } else if let Some(id) = rest
            .strip_prefix("Session ID:")
            .and_then(|r| id_at(r.trim_start()))
        {
            add(id, None, None, true);
        }
        at += 1;
    }
    // Which launch failed is known only when nothing else was named.
    if !failed.is_empty() && out.is_empty() {
        out.resize(failed.len(), None);
    }
    out
}

/// The stored tool_results of launches that have no session yet, in one
/// scan of the events.
const RESULTS_SQL: &str = "SELECT DISTINCT l.tool_use_id, e.raw, e.id
    FROM events AS e CROSS JOIN json_each(e.tool_results) AS j
    CROSS JOIN cloud_launches AS l ON l.tool_use_id = j.value
    WHERE e.tool_results IS NOT NULL AND l.session_id IS NULL
    ORDER BY e.id";

/// Stores every cloud launch the stored events hold and the table does not.
pub(super) fn derive(conn: &Connection) -> Result<()> {
    let records: Vec<(i64, String)> = conn
        .prepare(
            "SELECT a.id, e.raw FROM events AS e
             JOIN agents AS a ON a.session_id = e.session_id
                 AND ifnull(a.agent_id, '') = ifnull(e.agent_id, '')
             WHERE e.tool_uses IS NOT NULL
                 AND (e.tool_uses LIKE '%\"Bash\"]%' OR e.tool_uses LIKE '%\"PowerShell\"]%')
                 AND (instr(e.raw, '--cloud') > 0 OR instr(e.raw, '--remote') > 0
                     OR instr(e.raw, '--environment') > 0)
             ORDER BY e.id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    for (agent, raw) in records {
        record(
            conn,
            agent,
            &serde_json::from_str(&raw).unwrap_or_default(),
            false,
        )?;
    }
    if !conn.query_row("SELECT EXISTS (SELECT 1 FROM cloud_launches)", [], |r| {
        r.get(0)
    })? {
        return Ok(());
    }
    let results: Vec<(String, String)> = conn
        .prepare(RESULTS_SQL)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    for (id, raw) in results {
        result_in(conn, &id, &raw)?;
    }
    Ok(())
}

/// Adds to a local tab's graph the cloud sessions its `agents` started,
/// each once (its earliest launch), under its launcher as `drawn` finds it
/// (itself or its nearest drawn ancestor), else its chain's head. Returns
/// the roster's freshness when the roster lists one of them.
pub(super) fn draw(
    conn: &Connection,
    agents: &mut Vec<GraphAgent>,
    edges: &mut Vec<GraphEdge>,
    drawn: impl Fn(i64) -> Option<i64>,
) -> Result<Option<CloudRoster>> {
    type Launch = (i64, i64, i64, String, Option<String>, Option<String>);
    let launches: Vec<Launch> = conn
        .prepare_cached(
            "SELECT l.id, l.agent, o.id, l.session_id, l.title, l.url
             FROM cloud_launches AS l
             JOIN agents AS a ON a.id = l.agent
             JOIN agents AS o ON o.session_id = a.session_id AND o.agent_id IS NULL
             WHERE l.session_id IS NOT NULL
             ORDER BY unixepoch(l.at, 'subsec') NULLS LAST, l.id",
        )?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_>>()?;
    let heads: Vec<(i64, Option<i64>)> = launches
        .iter()
        .map(|l| {
            (
                l.0,
                agents.iter().find(|a| a.links.contains(&l.2)).map(|a| a.id),
            )
        })
        .collect();
    let mut seen = HashSet::new();
    let mut listed = None;
    let mut roster = None;
    for ((row, launcher, _, session_id, title, url), (_, head)) in launches.into_iter().zip(heads) {
        let Some(head) = head else { continue };
        if !seen.insert(session_id.clone()) {
            continue;
        }
        if listed.is_none() {
            listed = Some(cloud::listed(conn)?);
        }
        let known = listed.as_mut().and_then(|l| l.remove(&session_id));
        if known.is_some() && roster.is_none() {
            roster = cloud::cloud_roster(conn)?;
        }
        let session = known.unwrap_or_else(|| Session {
            title: title.unwrap_or_else(|| session_id.clone()),
            session_id,
            model: None,
            state: AgentState::Idle,
            cloud: CloudAgent {
                status: None,
                url,
                tags: Vec::new(),
                updated_at: None,
            },
        });
        let (id, parent) = (LAUNCH_IDS - row, drawn(launcher).unwrap_or(head));
        edges.push(GraphEdge {
            kind: "directs".into(),
            parent,
            child: id,
        });
        agents.push(session.node(id, Some(parent)));
    }
    Ok(roster)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S1: &str = "session_lorem1";
    const PAGE1: &str = "https://claude.ai/code/session_lorem1";

    fn one(title: Option<&str>, url: Option<&str>, answered: bool) -> Vec<Option<Named>> {
        vec![Some(Named {
            session_id: S1.into(),
            title: title.map(Into::into),
            url: url.map(Into::into),
            answered,
        })]
    }

    #[test]
    fn a_result_names_its_session_by_json_link_or_label() {
        for (text, title, url) in [
            (
                "Session ID: session_lorem1\nView: https://claude.ai/code/session_lorem1?from=cli&m=0",
                None,
                Some(PAGE1),
            ),
            (
                "Lorem (https://claude.ai/code/session_lorem1).",
                None,
                Some(PAGE1),
            ),
            ("Session ID: session_lorem1", None, None),
            (
                r#"{"ok":true,"session_id":"session_lorem1","title":"Lorem","url":"https://claude.ai/code/session_lorem1?x=1"}"#,
                Some("Lorem"),
                Some(PAGE1),
            ),
            (
                r#"{"ok":true,"session_id":"session_lorem1","url":"https://claude.ai/code/session_other"}"#,
                None,
                None,
            ),
            (
                r#"{"ok":true,"session_id":"session_lorem1","url":"https://evil.example/code/session_lorem1"}"#,
                None,
                None,
            ),
        ] {
            let answered = !text.starts_with("Lorem (");
            assert_eq!(named(text, &[]), one(title, url, answered), "{text}");
        }
    }

    #[test]
    fn a_result_that_names_no_session_of_its_own_gives_none() {
        for text in [
            "",
            "session_start hook ran; session_lorem1",
            "https://evil.example/https/claude.ai/code/session_lorem1",
            "https://claude.ai/code/../session_lorem1",
            "https://claude.ai/code/session_lorem1/../../x",
            "https://claude.ai/code/session_lorem1%2e",
            "https://claude.ai/code/",
            r#"{"ok":true,"session_id":"lorem ipsum"}"#,
        ] {
            assert_eq!(named(text, &[]), [], "{text}");
        }
        let failed = r#"{"ok":false,"session_id":"session_lorem1","url":"https://claude.ai/code/session_lorem1"}"#;
        assert_eq!(named(failed, &[]), [None]);
        assert_eq!(named(PAGE1, &[S1.into()]), [], "the command named it");
    }

    #[test]
    fn the_results_rebuild_reads_the_events_once() {
        let mut conn = Connection::open_in_memory().expect("open");
        super::super::migrate::migrate(&mut conn, super::super::migrate::MIGRATIONS)
            .expect("schema");
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {RESULTS_SQL}"))
            .expect("plan")
            .query_map([], |r| r.get(3))
            .expect("rows")
            .collect::<Result<_>>()
            .expect("plan rows");
        assert!(plan[0].starts_with("SCAN e"), "{plan:?}");
        assert!(
            plan.iter().any(|p| p.starts_with("SEARCH l USING")),
            "{plan:?}"
        );
    }
}
