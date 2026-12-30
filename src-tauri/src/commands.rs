//! Tauri commands over the store's read views. Each runs off the UI thread
//! (`async`) on one read-only connection; the engine thread keeps the only
//! writer. The webview refetches on [`STORE_CHANGED`] instead of polling.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;
use strate_core::engine::{Progress, Refresher, Status};
use strate_core::health::Listing;
use strate_core::store::Store;
use strate_core::store::views::{
    self, Audit, AuditFilter, LiveGraph, NeedsYou, NodeKind, Performance, SearchResult, Tab,
    TabCost, TimelineDay, TranscriptPage,
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// Emitted (no payload, at most four a second) after the store changed.
pub const STORE_CHANGED: &str = "store-changed";

/// The commands' read-only connection, `None` when strate did not start.
pub struct Reader(Mutex<Option<Connection>>);

impl Reader {
    pub fn open(db: &Path) -> rusqlite::Result<Self> {
        Store::open_reader(db).map(|conn| Self(Mutex::new(Some(conn))))
    }

    /// Every read is an error: a notice says why strate did not start.
    pub fn closed() -> Self {
        Self(Mutex::new(None))
    }

    /// Runs `view` on the connection; a SQLite error comes back as its
    /// message.
    pub fn read<T>(
        &self,
        view: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let conn = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let conn = conn.as_ref().ok_or("strate did not start")?;
        view(conn).map_err(|e| e.to_string())
    }
}

/// `indexing` until the initial scan is stored and what it, an upgrade or an
/// earlier run left owed (a re-read, the agent model, rollups) is done or has
/// failed, then `live` ([`Status`]). What failed is a notice (`trouble.rs`).
#[tauri::command(async)]
pub fn status(progress: State<'_, Arc<Progress>>) -> Status {
    progress.status()
}

/// Whether the live sessions are what `claude agents` lists: no tab means
/// no live session only once it is `read` (#273).
#[tauri::command(async)]
pub fn listing(progress: State<'_, Arc<Progress>>) -> Listing {
    progress.health().listing()
}

/// Every tab (a `/clear` chain) with its $, state, needs-you count and
/// drawn session.
#[tauri::command(async)]
pub fn tabs(reader: State<'_, Reader>) -> Result<Vec<Tab>, String> {
    reader.read(views::tabs)
}

#[tauri::command(async)]
pub fn tab_costs(reader: State<'_, Reader>) -> Result<Vec<TabCost>, String> {
    reader.read(views::tab_costs)
}

#[tauri::command(async)]
pub fn needs_you(reader: State<'_, Reader>) -> Result<Vec<NeedsYou>, String> {
    reader.read(views::needs_you)
}

/// The running tree beneath `tab`: its drawn link's agents,
/// never earlier links', plus every live chain beneath it at any depth.
#[tauri::command(async)]
pub fn live_graph(reader: State<'_, Reader>, tab: i64) -> Result<Option<LiveGraph>, String> {
    reader.read(|conn| views::live_graph(conn, tab))
}

/// The agents and `/clear` chains matching all of `query`'s words (names,
/// registry names, tasks, `YYYY-MM-DD` days and `..` ranges), newest
/// first, at most `limit`; none for a blank query.
#[tauri::command(async)]
pub fn search(
    reader: State<'_, Reader>,
    query: String,
    limit: usize,
) -> Result<Vec<SearchResult>, String> {
    reader.read(|conn| views::search(conn, &query, limit))
}

/// What agent row `agent`'s own records gained after event `cursor` (all of
/// them with none) as console entries, in transcript order, plus results
/// for calls of earlier pages and the next cursor; an unknown agent has none.
#[tauri::command(async)]
pub fn agent_transcript(
    reader: State<'_, Reader>,
    agent: i64,
    cursor: Option<i64>,
) -> Result<TranscriptPage, String> {
    transcript(&reader, agent, cursor)
}

fn transcript(reader: &Reader, agent: i64, cursor: Option<i64>) -> Result<TranscriptPage, String> {
    reader.read(|conn| views::agent_transcript(conn, agent, cursor))
}

/// The Audit tree and headline for `filter`, over the stored cells and
/// the cached GitHub rows. A bad day in the filter is an error.
#[tauri::command(async)]
pub fn audit_rollup(reader: State<'_, Reader>, filter: AuditFilter) -> Result<Audit, String> {
    rollup(&reader, &filter)
}

fn rollup(reader: &Reader, filter: &AuditFilter) -> Result<Audit, String> {
    reader.read(|conn| views::audit(conn, filter))
}

/// The day timeline of the Audit node at `path` (its `(kind, key)` steps
/// from the root) under `filter`: spans in ms since each local midnight,
/// plus close and merge marks. An unknown path has no days; a bad day in
/// the filter is an error.
#[tauri::command(async)]
pub fn audit_timeline(
    reader: State<'_, Reader>,
    filter: AuditFilter,
    path: Vec<(NodeKind, String)>,
) -> Result<Vec<TimelineDay>, String> {
    timeline(&reader, &filter, &path)
}

fn timeline(
    reader: &Reader,
    filter: &AuditFilter,
    path: &[(NodeKind, String)],
) -> Result<Vec<TimelineDay>, String> {
    reader.read(|conn| views::audit_timeline(conn, filter, path))
}

/// The Audit performance read for `filter`: outcome per local day, agents
/// per type and model, bottleneck per day and repo, and waste. A bad day in
/// the filter is an error.
#[tauri::command(async)]
pub fn audit_performance(
    reader: State<'_, Reader>,
    filter: AuditFilter,
) -> Result<Performance, String> {
    performance(&reader, &filter)
}

fn performance(reader: &Reader, filter: &AuditFilter) -> Result<Performance, String> {
    reader.read(|conn| views::performance(conn, filter))
}

/// Asks the engine to refresh the GitHub cache and resolves once the fetch
/// covering the request is stored (at once with GitHub off or no repos), so
/// the webview rereads Audit then. Requests during a refresh coalesce into
/// one more after it, and no GitHub failure is an error here (it is stored
/// per repo). The wait runs off the UI thread (`async`).
#[tauri::command(async)]
pub fn audit_refresh(app: AppHandle) {
    // Nothing to ask when strate did not start.
    if let Some(refresher) = app.try_state::<Refresher>() {
        refresher.refresh();
    }
}

/// The Audit CSV export: asks where to save it in a native save dialog
/// (offering `suggested_name`), then writes `text` there, replacing the
/// file. False when the user cancels. The webview never names a path: it
/// only ever reaches the file the user picked. The error is the I/O message.
#[tauri::command(async)]
pub fn write_export(app: AppHandle, text: String, suggested_name: String) -> Result<bool, String> {
    let Some(picked) = app
        .dialog()
        .file()
        .add_filter("CSV", &["csv"])
        .set_file_name(suggested_name)
        .blocking_save_file()
    else {
        return Ok(false);
    };
    write_to(&picked.into_path().map_err(|e| e.to_string())?, &text)?;
    Ok(true)
}

/// Writes `text` to exactly `path`, replacing it.
fn write_to(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_run_the_view_and_report_sqlite_errors_as_text() {
        let dir = std::env::temp_dir().join(format!("strate-commands-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let db = dir.join("strate.db");
        drop(Store::open(&db).expect("store"));

        let reader = Reader::open(&db).expect("reader");
        assert_eq!(reader.read(views::tabs), Ok(vec![]));
        let closed = Reader::closed().read(views::tabs);
        assert_eq!(closed, Err("strate did not start".into()));
        assert_eq!(reader.read(|conn| views::live_graph(conn, 1)), Ok(None));
        assert_eq!(
            reader.read(|conn| views::search(conn, "lorem", 50)),
            Ok(vec![])
        );
        let err = reader
            .read(|conn| conn.execute("DELETE FROM events", []))
            .expect_err("read-only");
        assert!(err.contains("readonly"), "{err}");

        let filter = |from: &str| AuditFilter {
            from: from.into(),
            to: "2026-10-31".into(),
            repos: vec![],
        };
        let audit = rollup(&reader, &filter("2026-10-01")).expect("an empty store rolls up");
        assert!(audit.root.children.is_empty());
        assert_eq!(audit.headline.issues_closed, 0);
        let err = rollup(&reader, &filter("October")).expect_err("a bad day is an error");
        assert!(!err.is_empty());
        let path = vec![(NodeKind::Repo, "demo".to_string())];
        assert_eq!(timeline(&reader, &filter("2026-10-01"), &path), Ok(vec![]));
        let err = timeline(&reader, &filter("October"), &path).expect_err("a bad day");
        assert!(!err.is_empty());
        let perf = performance(&reader, &filter("2026-10-01")).expect("an empty store reads");
        assert!(perf.agents.is_empty() && perf.bottleneck.days.is_empty());
        assert_eq!(
            perf.outcome.days.len(),
            31,
            "a point per day of 10-01 to 10-31"
        );
        let err = performance(&reader, &filter("October")).expect_err("a bad day");
        assert!(!err.is_empty());

        assert!(Reader::open(&dir.join("missing.db")).is_err());
        drop(reader);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_agents_transcript_is_read_by_its_row_id() {
        let dir = std::env::temp_dir().join(format!("strate-transcript-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let db = dir.join("strate.db");
        drop(Store::open(&db).expect("store"));
        let prompt = r#"{"type":"user","timestamp":"2026-10-07T10:00:00.000Z",
            "message":{"role":"user","content":"Lorem ipsum."}}"#;
        let writer = Connection::open(&db).expect("writer");
        writer
            .execute_batch(
                "INSERT INTO sessions (session_id) VALUES ('s');
                 INSERT INTO agents (id, session_id, agent_id, kind) VALUES
                     (1, 's', NULL, 'orchestrator');",
            )
            .expect("agent");
        writer
            .execute(
                "INSERT INTO events (session_id, agent_id, file, byte_offset, type, raw)
                 VALUES ('s', NULL, 's', 0, 'user', ?1)",
                [prompt],
            )
            .expect("record");
        drop(writer);

        let reader = Reader::open(&db).expect("reader");
        let page = transcript(&reader, 1, None).expect("a transcript");
        let json = serde_json::to_value(&page).expect("json");
        let id = page.cursor.expect("a cursor");
        assert_eq!(
            json,
            serde_json::json!({
                "entries": [{"key": format!("{id}:0"), "timestamp": "2026-10-07T10:00:00.000Z",
                    "kind": "user", "text": "Lorem ipsum.", "sender": null}],
                "updates": [],
                "cursor": id,
            })
        );
        let after = transcript(&reader, 1, Some(id)).expect("after the cursor");
        assert!(after.entries.is_empty() && after.cursor == Some(id));
        let unknown = transcript(&reader, 99, None).expect("an unknown agent");
        assert!(unknown.entries.is_empty() && unknown.cursor.is_none());
        drop(reader);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn write_to_writes_exactly_the_given_path_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("strate-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("audit.csv");
        let text = "a,b
\"x, y\",2
";

        write_to(&file, text).expect("written");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), text);
        let names: Vec<_> = std::fs::read_dir(&dir).expect("ls").collect();
        assert_eq!(names.len(), 1, "nothing but the given path");

        write_to(&file, "new").expect("replaced");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "new");

        let missing = dir.join("no-such-dir").join("audit.csv");
        let err = write_to(&missing, text).expect_err("a missing folder is an error");
        assert!(!err.is_empty());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
