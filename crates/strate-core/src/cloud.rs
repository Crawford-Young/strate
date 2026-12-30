//! Cloud sessions (#178): the claude.ai/code company and its children, read
//! from the roster comment the company director keeps on a GitHub issue.
//!
//! Nothing about a cloud session is written locally, so the director
//! publishes its roster: an issue comment holding the line [`MARKER`], then
//! one fenced ```json block of schema [`SCHEMA`]:
//!
//! ```json
//! {"schema":1,"written_at":"<RFC3339>","sessions":[{"id":"session_…",
//!  "parent_id":"session_…"|null,"title":"…","status_bucket":"working",
//!  "model":"…"|null,"tags":["…"],"updated_at":"<RFC3339>",
//!  "url":"https://claude.ai/code/session_…"}]}
//! ```
//!
//! [`fetch`] pages the issue's comments with `gh api` (REST) and parses the
//! newest updated comment with the marker, of those written by the repo's
//! owner, a member or a collaborator: an outside user's comment on a public
//! issue is never read. [`store_fetched`] keeps its sessions in the store; a
//! failure (no `gh`, no roster comment, an unknown schema, bad JSON) is
//! recorded with its reason and keeps the last good roster. Nothing here
//! panics or errors out for it. The `gh` runner is injected, as in
//! [`crate::github`], so tests never spawn the real CLI.
//!
//! The roster is as fresh as the director's last write: it is stale once
//! its `written_at` is [`STALE_AFTER`] old, and the views mark it so rather
//! than hide it. Cost, context and transcripts of a cloud session stay on
//! the server, so strate knows none of them.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::store::Store;

/// Runs `gh` with the given arguments and returns its stdout:
/// [`crate::github::cli_runner`] in the app.
pub type Runner = crate::github::Runner;

/// The line that marks a roster comment.
pub const MARKER: &str = "<!-- strate-roster -->";

/// The roster schema this build reads; any other is refused.
pub const SCHEMA: u64 = 1;

/// How old a roster's `written_at` may be before it is stale.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);

/// How often the engine rereads the roster.
pub const EVERY: Duration = Duration::from_secs(60);

/// Comment pages read before giving up: 5000 comments.
const MAX_PAGES: usize = 50;

/// Comments per page, GitHub's most.
const PER_PAGE: usize = 100;

/// The only links kept: a session's page on claude.ai, under this.
pub(crate) const URL_BASE: &str = "https://claude.ai/code/";

/// Who may write the roster: the repo's owner, a member of its
/// organization or a collaborator (`author_association`).
const TRUSTED: [&str; 3] = ["OWNER", "MEMBER", "COLLABORATOR"];

/// What the engine reads the roster with: `None` in
/// [`crate::engine::Config::cloud`] leaves cloud off (nothing is fetched,
/// and the rows of any earlier source are dropped at start).
pub struct Options {
    pub source: Source,
    /// Runs `gh`.
    pub runner: Runner,
    /// How often to reread it; [`EVERY`] by default.
    pub every: Duration,
}

impl Options {
    /// `source` read through `runner` every [`EVERY`].
    pub fn new(source: Source, runner: Runner) -> Self {
        Self {
            source,
            runner,
            every: EVERY,
        }
    }
}

/// The issue holding the roster comment: `owner/repo#N`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    owner: String,
    repo: String,
    number: u64,
}

impl Source {
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn number(&self) -> u64 {
        self.number
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

impl FromStr for Source {
    type Err = String;

    /// `owner/repo#N`, trimmed: owner and repo of letters, digits, `-`, `_`
    /// and `.`, and an issue number from 1.
    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("a roster source is owner/repo#N, got {s:?}");
        let name = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        let (path, number) = s.trim().split_once('#').ok_or_else(bad)?;
        let (owner, repo) = path.split_once('/').ok_or_else(bad)?;
        let number: u64 = number
            .parse()
            .ok()
            .filter(|&n| n > 0 && number.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(bad)?;
        if !(name(owner) && name(repo)) {
            return Err(bad());
        }
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        })
    }
}

/// A cloud session's status, as claude.ai buckets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Working,
    /// Waiting on the user.
    Blocked,
    ReviewReady,
    Completed,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::Blocked => "blocked",
            Status::ReviewReady => "review_ready",
            Status::Completed => "completed",
            Status::Failed => "failed",
        }
    }

    /// The stored spelling back; `None` for any other.
    pub fn parse(s: &str) -> Option<Status> {
        [
            Status::Working,
            Status::Blocked,
            Status::ReviewReady,
            Status::Completed,
            Status::Failed,
        ]
        .into_iter()
        .find(|status| status.as_str() == s)
    }

    /// Completed or failed: it runs no more.
    pub fn finished(self) -> bool {
        matches!(self, Status::Completed | Status::Failed)
    }
}

/// One session of the roster.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Session {
    pub id: String,
    /// The session that spawned it; `None` on the company director.
    #[serde(default)]
    pub parent_id: Option<String>,
    pub title: String,
    #[serde(rename = "status_bucket")]
    pub status: Status,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_at: String,
    /// Its claude.ai/code page; `None` when the roster gives none, or a
    /// link anywhere else.
    #[serde(default)]
    pub url: Option<String>,
}

/// A roster as read.
#[derive(Debug, Clone, PartialEq)]
pub struct Roster {
    /// The comment it came from.
    pub comment_id: i64,
    /// Its `written_at`, as written.
    pub written_at: String,
    pub written_at_ms: i64,
    pub sessions: Vec<Session>,
}

#[derive(Deserialize)]
struct Comment {
    id: i64,
    #[serde(default)]
    body: Option<String>,
    updated_at: String,
    #[serde(default)]
    author_association: Option<String>,
}

#[derive(Deserialize)]
struct Body {
    written_at: String,
    sessions: Vec<Session>,
}

/// An RFC 3339 stamp in epoch ms; `None` for anything else.
pub fn parse_time(s: &str) -> Option<i64> {
    s.parse::<jiff::Timestamp>()
        .ok()
        .map(jiff::Timestamp::as_millisecond)
}

/// The roster comment of `source`'s issue: the newest updated (then the
/// highest id) of the trusted comments with a [`MARKER`] line, parsed.
/// Errors (text for the store's `error`): the runner failing, a bad
/// response, more than 50 pages, no such comment, or a roster that breaks
/// the contract ([`parse`]).
pub fn fetch(runner: &mut Runner, source: &Source) -> Result<Roster, String> {
    let mut newest: Option<(i64, i64, String)> = None;
    for page in 1..=MAX_PAGES {
        let args = [
            "api".to_string(),
            format!(
                "repos/{}/{}/issues/{}/comments?per_page={PER_PAGE}&page={page}",
                source.owner, source.repo, source.number
            ),
        ];
        let out = runner(&args).map_err(|e| format!("gh: {e}"))?;
        let comments: Vec<Comment> =
            serde_json::from_slice(&out).map_err(|e| format!("bad gh response: {e}"))?;
        let full = comments.len() >= PER_PAGE;
        for c in comments {
            let trusted = c
                .author_association
                .as_deref()
                .is_some_and(|a| TRUSTED.contains(&a));
            let Some(body) = c.body.filter(|b| trusted && marked(b)) else {
                continue;
            };
            let key = (parse_time(&c.updated_at).unwrap_or(i64::MIN), c.id);
            if newest.as_ref().is_none_or(|(at, id, _)| key > (*at, *id)) {
                newest = Some((key.0, key.1, body));
            }
        }
        if !full {
            let (_, id, body) = newest.ok_or_else(|| format!("no roster comment on {source}"))?;
            return parse(id, &body);
        }
    }
    Err(format!(
        "more than {MAX_PAGES} pages of comments on {source}"
    ))
}

/// Whether `body` has a [`MARKER`] line of its own.
fn marked(body: &str) -> bool {
    body.lines().any(|line| line.trim() == MARKER)
}

/// The roster in comment `id`'s `body`: the first ```json block after the
/// marker line. Errors: no such block, bad JSON, a `schema` other than
/// [`SCHEMA`], a bad `written_at`, or a session id empty or repeated.
/// Unknown fields are ignored; a url off claude.ai/code is dropped.
fn parse(id: i64, body: &str) -> Result<Roster, String> {
    let mut lines = body
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != MARKER)
        .skip(1)
        .skip_while(|line| !line.starts_with("```"));
    if lines.next() != Some("```json") {
        return Err(format!(
            "no ```json block after the roster marker in comment {id}"
        ));
    }
    let json: Vec<&str> = lines.take_while(|line| !line.starts_with("```")).collect();
    let value: serde_json::Value =
        serde_json::from_str(&json.join("\n")).map_err(|e| format!("bad roster JSON: {e}"))?;
    match value.get("schema").map(serde_json::Value::as_u64) {
        Some(Some(SCHEMA)) => {}
        Some(_) => {
            return Err(format!(
                "unknown roster schema {}; this build reads {SCHEMA}",
                value["schema"]
            ));
        }
        None => return Err("no roster schema".into()),
    }
    let body: Body = serde_json::from_value(value).map_err(|e| format!("bad roster JSON: {e}"))?;
    let written_at_ms = parse_time(&body.written_at)
        .ok_or_else(|| format!("bad written_at {:?}", body.written_at))?;
    let mut seen = HashSet::new();
    let mut sessions = body.sessions;
    for session in &mut sessions {
        if session.id.is_empty() {
            return Err("empty session id in the roster".into());
        }
        if !seen.insert(session.id.clone()) {
            return Err(format!("{} twice in the roster", session.id));
        }
        session.url = session.url.take().filter(|u| session_url(u));
    }
    Ok(Roster {
        comment_id: id,
        written_at: body.written_at,
        written_at_ms,
        sessions,
    })
}

/// Whether `url` is a plain claude.ai/code page: scheme `https` and host
/// `claude.ai` exactly (no user, port or other host), then a non-empty
/// path under `/code/` of segments of letters, digits and `-._~`, none of
/// them `.` or `..`. So no dot segment, no percent-encoding (an encoded
/// dot), no whitespace, backslash, query or fragment gets past it to the
/// opener, whose capability glob matches the raw string.
pub(crate) fn session_url(url: &str) -> bool {
    let Some(path) = url.strip_prefix(URL_BASE) else {
        return false;
    };
    !path.is_empty()
        && path.split('/').all(|segment| {
            !matches!(segment, "." | "..")
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
        })
}

/// Writes what [`fetch`] returned at `now_ms`: a roster replaces the stored
/// one; a failure keeps it and records why. Errors only when the store
/// itself fails.
pub fn store_fetched(
    store: &mut Store,
    source: &Source,
    fetched: &Result<Roster, String>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let source = source.to_string();
    match fetched {
        Ok(roster) => store.cloud_replace(&source, roster, now_ms),
        Err(error) => store.cloud_record_error(&source, error, now_ms),
    }
}

/// Reads `source`'s roster and stores it (see [`fetch`] and
/// [`store_fetched`]) at `now_ms`, on the calling thread. A test and probe
/// helper: the app fetches on its own thread and stores on the engine's.
pub fn refresh(
    store: &mut Store,
    runner: &mut Runner,
    source: &Source,
    now_ms: i64,
) -> rusqlite::Result<()> {
    store_fetched(store, source, &fetch(runner, source), now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_reads_back_from_its_stored_spelling() {
        for status in [
            Status::Working,
            Status::Blocked,
            Status::ReviewReady,
            Status::Completed,
            Status::Failed,
        ] {
            assert_eq!(Status::parse(status.as_str()), Some(status));
            assert_eq!(serde_json::to_value(status).expect("json"), status.as_str());
        }
        assert_eq!(Status::parse("sleeping"), None);
        assert!(Status::Failed.finished() && Status::Completed.finished());
        assert!(!Status::Blocked.finished());
    }

    #[test]
    fn only_a_plain_claude_ai_code_page_is_a_session_url() {
        for good in [
            "https://claude.ai/code/session_lorem1",
            "https://claude.ai/code/session_01AbC-x.y~z",
            "https://claude.ai/code/a/b",
        ] {
            assert!(session_url(good), "{good}");
        }
        for bad in [
            "https://claude.ai/code/../settings",
            "https://claude.ai/code/x/../../settings",
            "https://claude.ai/code/./x",
            "https://claude.ai/code/%2e%2e/settings",
            "https://claude.ai/code/%2E%2E/settings",
            "https://claude.ai/code/x%20y",
            "https://claude.ai/code/a b",
            "https://claude.ai/code/a\tb",
            "https://claude.ai/code/a\\..\\b",
            "https://claude.ai/code/x?next=/settings",
            "https://claude.ai/code/x#y",
            "https://claude.ai/code/",
            "https://claude.ai/codex/x",
            "https://claude.ai/x/code/y",
            "http://claude.ai/code/x",
            "HTTPS://claude.ai/code/x",
            "https://claude.ai.example.com/code/x",
            "https://claude.ai@example.com/code/x",
            "https://user@claude.ai/code/x",
            "https://claude.ai:8443/code/x",
            "https://example.com/https://claude.ai/code/x",
            " https://claude.ai/code/x",
            "",
        ] {
            assert!(!session_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_roster_block_follows_its_marker_line() {
        let ok = r#"{"schema":1,"written_at":"2026-12-03T10:00:00Z","sessions":[]}"#;
        let roster = parse(
            5,
            &format!("```json\n{{}}\n```\n  {MARKER}  \nLorem.\n```json\n{ok}\n```"),
        )
        .expect("the block after the marker");
        assert_eq!(
            (roster.comment_id, roster.written_at_ms),
            (5, 1_796_292_000_000)
        );
        let err = parse(5, &format!("{MARKER}\n```\n{ok}\n```")).expect_err("not json");
        assert!(err.contains("no ```json block"), "{err}");
        let err = parse(5, &format!("{MARKER}\n```json\n{{\"schema\":\"1\"}}\n```"))
            .expect_err("a string schema");
        assert!(err.contains("unknown roster schema \"1\""), "{err}");
        assert_eq!(
            parse_time("2026-12-03T11:00:00+01:00"),
            Some(1_796_292_000_000)
        );
        assert_eq!(parse_time("lorem"), None);
    }
}
