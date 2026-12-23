//! Cloud sessions a local agent started with `claude --cloud` (#113,
//! migration 0029), drawn under it on its own tab.
//!
//! A command only makes a candidate ([`cloud_launches`]). It is drawn once
//! its tool_result names the session it started. The CLI's own answers say
//! which: a JSON object with a `session_id` or with `"ok": false`, or a
//! `Session ID:` line. As many answers as launches pair in order, a failed
//! launch getting no session. With fewer, whose each is is a guess, so the
//! command's name and task are left out of the title; with more, some are
//! another command's, and nothing is drawn. A claude.ai/code link beside an
//! answer only gives its session's page. With no answer, links are read as
//! the launches' own only when nothing else in the call can have printed
//! them ([`only_cloud_launches_print`]), the call is no error, and they are
//! no more than the launches; one may else be a commit trailer, say.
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
use crate::discovery::{cloud_launches, only_cloud_launches_print, runs_side_by_side};

/// Launch row `n` is drawn as agent `LAUNCH_IDS - n`: below every roster
/// id (a small row id, negated), and exact in a JS number.
const LAUNCH_IDS: i64 = -(1 << 40);

/// A session a tool_result names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    session_id: String,
    title: Option<String>,
    url: Option<String>,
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
                let links = only_cloud_launches_print(command);
                // Which session is whose is unknown when they ran at once.
                let told = found.len() == 1 || !runs_side_by_side(command);
                for (seq, launch) in found.iter().enumerate() {
                    let name = launch.name.as_deref().filter(|_| told);
                    let task = launch.task.as_deref().filter(|_| told);
                    let task = task.and_then(|t| t.trim().lines().next());
                    conn.prepare_cached(
                        "INSERT OR IGNORE INTO cloud_launches
                             (agent, tool_use_id, seq, at, name, task, mentions, links)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )?
                    .execute(params![
                        agent,
                        id,
                        seq as i64,
                        value["timestamp"].as_str(),
                        name.map(str::trim),
                        task.map(str::trim),
                        mentions,
                        links,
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

/// Gives launches `id` the sessions tool_result `block` of `value` names,
/// unless an earlier result named some.
fn result(conn: &Connection, id: &str, value: &Value, block: &Value) -> Result<()> {
    struct Launch {
        row: i64,
        name: Option<String>,
        task: Option<String>,
        mentions: String,
        links: bool,
        named: bool,
    }
    let launches: Vec<Launch> = conn
        .prepare_cached(
            "SELECT id, name, task, mentions, links, session_id IS NOT NULL
             FROM cloud_launches WHERE tool_use_id = ?1 ORDER BY seq",
        )?
        .query_map([id], |r| {
            Ok(Launch {
                row: r.get(0)?,
                name: r.get(1)?,
                task: r.get(2)?,
                mentions: r.get(3)?,
                links: r.get(4)?,
                named: r.get(5)?,
            })
        })?
        .collect::<Result<_>>()?;
    let Some(first) = launches.first() else {
        return Ok(());
    };
    if launches.iter().any(|l| l.named) {
        return Ok(());
    }
    let mentions: Vec<String> = serde_json::from_str(&first.mentions).unwrap_or_default();
    let links = first.links && block["is_error"] != true;
    let found = named(&result_text(value, block), &mentions, links);
    if found.len() > launches.len() {
        return Ok(());
    }
    let paired = found.len() == launches.len();
    for (launch, session) in launches.into_iter().zip(found) {
        let Some(session) = session else { continue };
        let name = launch.name.filter(|_| paired);
        let title = name.or(session.title).or(launch.task.filter(|_| paired));
        conn.prepare_cached(
            "UPDATE cloud_launches SET session_id = ?2, title = ?3, url = ?4 WHERE id = ?1",
        )?
        .execute(params![launch.row, session.session_id, title, session.url])?;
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

/// `text` without its terminal escapes: colours, titles, hyperlinks.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                while chars.next_if(|c| matches!(c, ' '..='?')).is_some() {}
                chars.next_if(|c| matches!(c, '@'..='~'));
            }
            // Up to a BEL or the escape that ends it.
            Some(']') => {
                while chars
                    .next_if(|c| !matches!(c, '\u{7}' | '\u{1b}' | '\n'))
                    .is_some()
                {}
                chars.next_if_eq(&'\u{7}');
            }
            _ => {
                while chars.next_if(|c| matches!(c, ' '..='/')).is_some() {}
                chars.next_if(|c| !c.is_control());
            }
        }
    }
    out
}

const LABEL: &str = "session id:";

/// The session a `Session ID:` line at `text[at..]` names: only
/// punctuation may come before it on its line.
fn labelled(text: &str, at: usize) -> Option<&str> {
    let (label, value) = text[at..].split_at_checked(LABEL.len())?;
    // The label first: reading the line back at every `s` would take quadratic
    // time on one long line.
    if !label.eq_ignore_ascii_case(LABEL) {
        return None;
    }
    let line = text[..at].rsplit(['\n', '\r']).next()?;
    if line.contains(char::is_alphanumeric) {
        return None;
    }
    id_at(value.trim_start_matches(|c: char| c.is_whitespace() || "*_`\"".contains(c)))
}

/// Adds an answer that names session `id`, or what it says beyond the one
/// already in `answers`.
fn add(answers: &mut Vec<Option<Named>>, id: &str, title: Option<&str>, url: Option<&str>) {
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    let (title, url) = (title.map(str::to_string), url.map(str::to_string));
    match answers.iter_mut().flatten().find(|n| n.session_id == id) {
        Some(known) => {
            known.title = known.title.take().or(title);
            known.url = known.url.take().or(url);
        }
        None => answers.push(Some(Named {
            session_id: id.to_string(),
            title,
            url,
        })),
    }
}

/// The CLI's answers in tool_result `text`, in order: the distinct sessions
/// it says it started, and `None` for each launch it says failed. When it
/// holds none, the distinct sessions it links to, if `links` may be the
/// launches' own. The sessions in `mentions` are left out.
fn named(text: &str, mentions: &[String], links: bool) -> Vec<Option<Named>> {
    let text = &plain(text);
    let mentioned = |id: &str| mentions.iter().any(|m| m == id);
    let mut answers: Vec<Option<Named>> = Vec::new();
    let mut linked_to: Vec<Named> = Vec::new();
    let mut at = 0;
    // Where the last JSON object that is no answer ends: an object inside it
    // is none either.
    let mut within = 0;
    while let Some(next) = text[at..].find(['{', 'h', 'S', 's']) {
        at += next;
        let rest = &text[at..];
        if rest.starts_with('{') && at >= within {
            let mut json = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
            if let Some(Ok(value)) = json.next() {
                let end = at + json.byte_offset();
                let id = value["session_id"].as_str();
                let id = id.filter(|id| id_at(id) == Some(id));
                let failed = value["ok"] == false;
                if !failed && id.is_none() {
                    within = end;
                } else {
                    at = end;
                    match id {
                        Some(id) if mentioned(id) => {}
                        Some(id) if !failed => {
                            let url = value["url"].as_str().and_then(linked);
                            let url = url.filter(|(of, _)| *of == id).map(|(_, page)| page);
                            add(&mut answers, id, value["title"].as_str(), url);
                        }
                        _ => answers.push(None),
                    }
                    continue;
                }
            }
        } else if rest.starts_with(URL_BASE) {
            let end = rest
                .find(|c: char| c.is_whitespace() || c.is_control() || "\"'`<>()[]{}".contains(c))
                .unwrap_or(rest.len());
            // Its sentence's punctuation, or markdown's emphasis.
            let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '*', '_']);
            if let Some((id, page)) = linked(url)
                && !mentioned(id)
                && linked_to.iter().all(|l| l.session_id != id)
            {
                linked_to.push(Named {
                    session_id: id.to_string(),
                    title: None,
                    url: Some(page.to_string()),
                });
            }
            at += end;
            continue;
        } else if at >= within
            && let Some(id) = labelled(text, at)
            && !mentioned(id)
        {
            add(&mut answers, id, None, None);
        }
        at += 1;
    }
    if answers.is_empty() && links {
        return linked_to.into_iter().map(Some).collect();
    }
    for known in answers.iter_mut().flatten() {
        let link = linked_to.iter().find(|l| l.session_id == known.session_id);
        known.url = known.url.take().or(link.and_then(|l| l.url.clone()));
    }
    answers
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
        let mut session = known.unwrap_or_else(|| Session {
            title: title.unwrap_or_else(|| session_id.clone()),
            session_id,
            model: None,
            state: AgentState::Idle,
            cloud: CloudAgent {
                status: None,
                url: None,
                tags: Vec::new(),
                updated_at: None,
            },
        });
        session.cloud.url = session.cloud.url.or(url);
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

    fn one(title: Option<&str>, url: Option<&str>) -> Vec<Option<Named>> {
        vec![Some(Named {
            session_id: S1.into(),
            title: title.map(Into::into),
            url: url.map(Into::into),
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
                "Session ID: session_lorem1\n{\"session_id\":\"session_lorem1\",\"title\":\"Lorem\"}",
                Some("Lorem"),
                None,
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
            assert_eq!(named(text, &[], true), one(title, url), "{text}");
            let answered = !text.starts_with("Lorem (");
            let want = if answered { one(title, url) } else { vec![] };
            assert_eq!(named(text, &[], false), want, "{text}");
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
            assert_eq!(named(text, &[], true), [], "{text}");
        }
        let failed = r#"{"ok":false,"session_id":"session_lorem1","url":"https://claude.ai/code/session_lorem1"}"#;
        assert_eq!(named(failed, &[], true), [None]);
        for text in [PAGE1, "Session ID: session_lorem1", failed] {
            assert_eq!(named(text, &[S1.into()], true), [], "the command named it");
        }
    }

    #[test]
    fn terminal_escapes_are_dropped_whole_or_cut_short() {
        for (text, want) in [
            ("a\u{1b}[1;31mb\u{1b}[0m", "ab"),
            (
                "\u{1b}]8;;https://lorem.example\u{1b}\\a\u{1b}]8;;\u{7}b",
                "ab",
            ),
            ("\u{1b}(Ba\u{1b}=b", "ab"),
            ("a\u{1b}]0;lorem\nb", "a\nb"),
            ("a\u{1b}[", "a"),
            ("a\u{1b}", "a"),
        ] {
            assert_eq!(plain(text), want, "{text:?}");
        }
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
