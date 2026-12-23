//! What an orchestrator is called on screen: the one order the tabs, the
//! canvas, the agent model and the search all read. The first of
//!
//! 1. its own latest title (`agents.name`), which someone or its launcher
//!    set on purpose;
//! 2. its `/clear` chain's registry name: of the newest named row, a live
//!    one first, that names any session of the chain (one process root). It
//!    is often generated (`code-42`), so it never hides a title;
//! 3. the latest title among the chain's links before it, in start order (an
//!    unstarted link last): never a later link's.
//!
//! An empty name is no name. A subagent or teammate has its own name only.
//! A tab puts its charge key ahead of the name, and where it ran after it.
//! The Audit labels a session by its own rule (`audit/cells.rs`).
//!
//! This is for display. Roles, charges and launch edges read the stored
//! names by their own rules (`model.rs`), which know no step 3.

use std::collections::HashMap;

use rusqlite::Connection;

use super::Result;

/// Every orchestrator's own title, by chain (process root) in start order.
/// The tabs and the graph are polled, so no worker is read: CROSS JOIN keeps
/// the sessions outermost, and `agent_id` is matched as the index
/// `agents_key` holds it.
const TITLES_SQL: &str = "SELECT ifnull(s.process_root, s.session_id), a.id, nullif(a.name, '')
     FROM sessions AS s
     CROSS JOIN agents AS a ON a.session_id = s.session_id AND ifnull(a.agent_id, '') = ''
     ORDER BY 1, s.started_at IS NULL, s.started_at, s.session_id";

/// Every orchestrator's name, by its row id.
pub(super) struct Names(HashMap<i64, String>);

impl Names {
    /// Reads them all at once, for a view to load once per call.
    pub(super) fn load(conn: &Connection) -> Result<Self> {
        let mut listed: HashMap<String, String> = HashMap::new();
        let mut stmt = conn.prepare_cached(
            "SELECT ifnull(s.process_root, s.session_id), r.name
             FROM registry AS r JOIN sessions AS s ON s.session_id = r.session_id
             WHERE r.name <> ''
             ORDER BY r.gone, r.last_seen_ms DESC, r.id DESC",
        )?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (root, name) = row?;
            listed.entry(root).or_insert(name);
        }
        let mut names = HashMap::new();
        // The chain being read, and the latest title in it so far.
        let mut chain = String::new();
        let mut earlier: Option<String> = None;
        let mut stmt = conn.prepare_cached(TITLES_SQL)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?;
        for row in rows {
            let (root, id, title): (_, i64, Option<String>) = row?;
            if root != chain {
                chain = root;
                earlier = None;
            }
            let name = title
                .clone()
                .or_else(|| listed.get(&chain).cloned())
                .or_else(|| earlier.clone());
            if title.is_some() {
                earlier = title;
            }
            if let Some(name) = name {
                names.insert(id, name);
            }
        }
        Ok(Self(names))
    }

    /// The name of the orchestrator with row id `orchestrator`, if any.
    pub(super) fn of(&self, orchestrator: i64) -> Option<String> {
        self.0.get(&orchestrator).cloned()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rusqlite::{Connection, params};

    use super::TITLES_SQL;
    use crate::store::views::{agent_model, live_graph, search, workstreams};
    use crate::store::{Store, model, query_plan};

    /// A link of a case's `/clear` chain, in start order.
    struct Link {
        title: Option<&'static str>,
        /// It has a record of its orchestrator, which gives it a tab.
        recorded: bool,
    }

    const UNTITLED: Link = Link {
        title: None,
        recorded: true,
    };

    fn titled(title: &'static str) -> Link {
        Link {
            title: Some(title),
            recorded: true,
        }
    }

    /// A registry row: the link it names, its name, whether it is gone, and
    /// when it was last seen.
    type Listed = (usize, Option<&'static str>, bool, i64);

    /// A chain's sessions' prefix, its links, its registry rows, and the name
    /// it goes by in every view.
    type Case = (&'static str, Vec<Link>, Vec<Listed>, Option<&'static str>);

    fn open(name: &str) -> (PathBuf, Store) {
        let dir = crate::tail::test_dir(name);
        let store = Store::open_in(dir.join("strate.db"), "UTC").expect("open");
        (dir, store)
    }

    /// Stores one chain whose sessions are `<name>-0`, `<name>-1`, ...
    fn chain(conn: &Connection, name: &str, links: &[Link], listed: &[Listed]) {
        let session = |at: usize| format!("{name}-{at}");
        for (at, link) in links.iter().enumerate() {
            conn.execute(
                "INSERT INTO sessions (session_id, process_root, started_at) VALUES (?1, ?2, ?3)",
                params![
                    session(at),
                    session(0),
                    format!("2026-10-07T1{at}:00:00.000Z")
                ],
            )
            .expect("session");
            conn.execute(
                "INSERT INTO agents (session_id, kind, name, first_ms, last_ms)
                 VALUES (?1, 'orchestrator', ?2, unixepoch('2026-10-07') * 1000,
                     unixepoch('2026-10-07') * 1000)",
                params![session(at), link.title],
            )
            .expect("agent");
            if link.recorded {
                conn.execute(
                    "INSERT INTO events (session_id, file, byte_offset, raw)
                     VALUES (?1, ?1, 0, '{}')",
                    [session(at)],
                )
                .expect("record");
            }
        }
        for (key, (at, row_name, gone, seen)) in listed.iter().enumerate() {
            conn.execute(
                "INSERT INTO registry (key, kind, session_id, cwd, started_at_ms, name, status, first_seen_ms,
                     last_seen_ms, gone)
                 VALUES (?1, 'interactive', ?2, '/work/x', 1, ?3, 'idle', 1, ?4, ?5)",
                params![format!("{name}:{key}"), session(*at), row_name, seen, gone],
            )
            .expect("registry row");
        }
    }

    /// What the tab, the canvas, the agent model and the search call the
    /// chain whose drawn link is `session`.
    fn on_screen(conn: &Connection, session: &str) -> [Option<String>; 4] {
        let tabs = workstreams(conn).expect("workstreams");
        let tab = tabs
            .into_iter()
            .find(|w| w.session_id.as_deref() == Some(session))
            .expect("a tab");
        let graph = live_graph(conn, tab.id).expect("query").expect("a graph");
        let found = search(conn, "2026-10-07", 100).expect("search");
        [
            Some(tab.name),
            graph.agents[0].name.clone(),
            in_model(conn, session),
            found
                .into_iter()
                .find(|r| r.session_id == session)
                .expect("a result")
                .name,
        ]
    }

    /// The agent model's name of `session`'s orchestrator.
    fn in_model(conn: &Connection, session: &str) -> Option<String> {
        agent_model(conn)
            .expect("model")
            .into_iter()
            .find(|a| a.session_id == session && a.agent_id.is_none())
            .expect("in the model")
            .name
    }

    #[test]
    fn every_view_names_an_orchestrator_in_the_one_order() {
        let live = |at, name| (at, Some(name), false, 5);
        let unrecorded = Link {
            title: None,
            recorded: false,
        };
        let cases: Vec<Case> = vec![
            (
                "own-title-over-registry",
                vec![titled("lorem"), titled("alpha")],
                vec![live(1, "code-42")],
                Some("alpha"),
            ),
            (
                "registry-on-an-earlier-link",
                vec![UNTITLED, UNTITLED, UNTITLED],
                vec![live(1, "code-43")],
                Some("code-43"),
            ),
            (
                "registry-over-an-earlier-title",
                vec![titled("lorem"), UNTITLED],
                vec![live(0, "code-44")],
                Some("code-44"),
            ),
            (
                "registry-on-the-process-root-alone",
                vec![unrecorded, UNTITLED],
                vec![(0, Some("code-45"), true, 5)],
                Some("code-45"),
            ),
            (
                "newest-row-unnamed",
                vec![UNTITLED],
                vec![(0, None, false, 9), (0, Some("code-46"), true, 5)],
                Some("code-46"),
            ),
            (
                "earlier-title-alone",
                vec![titled("ipsum"), UNTITLED],
                vec![],
                Some("ipsum"),
            ),
            (
                "latest-of-two-earlier-titles",
                vec![titled("lorem"), titled("dolor"), UNTITLED],
                vec![],
                Some("dolor"),
            ),
            (
                "live-row-over-a-newer-gone-one",
                vec![UNTITLED, UNTITLED],
                vec![(1, Some("code-47"), true, 9), live(0, "code-48")],
                Some("code-48"),
            ),
            (
                "newest-of-two-gone-rows",
                vec![UNTITLED],
                vec![(0, Some("code-49"), true, 4), (0, Some("code-50"), true, 5)],
                Some("code-50"),
            ),
            (
                "last-stored-of-two-rows-seen-together",
                vec![UNTITLED],
                vec![(0, Some("code-52"), true, 5), (0, Some("code-53"), true, 5)],
                Some("code-53"),
            ),
            (
                "empty-title-and-row",
                vec![titled("amet"), titled(""), titled("")],
                vec![live(2, "")],
                Some("amet"),
            ),
            (
                "empty-title-named-row",
                vec![titled("")],
                vec![(0, Some(""), false, 9), (0, Some("code-51"), true, 5)],
                Some("code-51"),
            ),
            ("nothing", vec![UNTITLED, UNTITLED], vec![], None),
            ("all-empty", vec![titled("")], vec![live(0, "")], None),
        ];
        let (dir, store) = open("names-order");
        for (name, links, listed, _) in &cases {
            chain(&store.conn, name, links, listed);
        }
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, links, _, want)| {
                let drawn = format!("{name}-{}", links.len() - 1);
                let got = on_screen(&store.conn, &drawn);
                let want = want.map(String::from);
                // A tab with no name falls back, here to its session id.
                let tab = want.clone().or(Some(drawn));
                let all = [tab, want.clone(), want.clone(), want];
                (got != all).then(|| format!("{name}: {got:?}, not {all:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        // The search finds a chain by every name stored for it, shown or not.
        for (name, links, listed, _) in &cases {
            let drawn = format!("{name}-{}", links.len() - 1);
            let titles = links.iter().filter_map(|link| link.title);
            let stored = titles.chain(listed.iter().filter_map(|row| row.1));
            for query in stored.filter(|stored| !stored.is_empty()) {
                let found = search(&store.conn, query, 100).expect("search");
                assert!(
                    found.iter().any(|r| r.session_id == drawn),
                    "{name}: {query}"
                );
            }
        }
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_linked_tab_shows_its_charge_key_ahead_of_every_name() {
        let (dir, store) = open("names-charge");
        let links = [titled("lorem"), titled("alpha")];
        chain(
            &store.conn,
            "linked",
            &links,
            &[(1, Some("code-42"), false, 5)],
        );
        store
            .conn
            .execute_batch(
                "INSERT INTO charges (id, key, kind, repo, number)
                     VALUES (7, 'issue_demo-5', 'issue', 'demo', 5);
                 UPDATE agents SET own_charge = 7, own_charge_source = 'name'
                     WHERE session_id = 'linked-1';",
            )
            .expect("charge");
        assert_eq!(
            on_screen(&store.conn, "linked-1").map(Option::unwrap_or_default),
            ["issue_demo-5", "alpha", "alpha", "alpha"]
        );
        let tabs = workstreams(&store.conn).expect("workstreams");
        assert!(!tabs[0].fallback, "it is linked");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_link_goes_by_an_earlier_links_title_never_a_later_ones() {
        let (dir, store) = open("names-links");
        let links = [UNTITLED, titled("lorem"), UNTITLED, titled("ipsum")];
        chain(&store.conn, "links", &links, &[]);
        // A link with no known start sorts last, so its title is no
        // started link's.
        chain(
            &store.conn,
            "unstarted",
            &[titled("dolor"), UNTITLED, titled("amet")],
            &[],
        );
        store
            .conn
            .execute_batch(
                "UPDATE sessions SET started_at = NULL WHERE session_id = 'unstarted-0';
                 INSERT INTO agents (session_id, agent_id, kind)
                     VALUES ('links-3', 'w1', 'subagent');",
            )
            .expect("seed");
        chain(&store.conn, "tied", &[titled("sit"), UNTITLED], &[]);
        store
            .conn
            .execute(
                "UPDATE sessions SET started_at = '2026-10-07T10:00:00.000Z'
                     WHERE process_root = 'tied-0'",
                [],
            )
            .expect("one start");
        let model = |session: &str| in_model(&store.conn, session);
        assert_eq!(model("tied-1").as_deref(), Some("sit"), "in id order");
        assert_eq!(
            ["links-0", "links-1", "links-2", "links-3"].map(model),
            [None, Some("lorem"), Some("lorem"), Some("ipsum")].map(|n| n.map(String::from))
        );
        assert_eq!(model("unstarted-1"), None);
        assert_eq!(model("unstarted-0").as_deref(), Some("dolor"));
        let worker = agent_model(&store.conn)
            .expect("model")
            .into_iter()
            .find(|a| a.agent_id.is_some())
            .expect("the worker");
        assert_eq!(worker.name, None, "a worker has its own name only");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// The process root has no transcript, so no orchestrator: a registry row
    /// names it and nothing else of the chain.
    #[test]
    fn a_row_naming_the_process_root_alone_names_and_finds_the_chain() {
        let (dir, store) = open("names-root");
        let links = [UNTITLED, UNTITLED];
        chain(
            &store.conn,
            "rooted",
            &links,
            &[(0, Some("code-54"), false, 5)],
        );
        store
            .conn
            .execute_batch(
                "DELETE FROM events WHERE session_id = 'rooted-0';
                 DELETE FROM agents WHERE session_id = 'rooted-0';",
            )
            .expect("no root orchestrator");
        let want = Some("code-54".to_string());
        assert_eq!(
            on_screen(&store.conn, "rooted-1"),
            [(); 4].map(|()| want.clone())
        );
        // Once a title hides it, the search still finds the chain by it.
        store
            .conn
            .execute(
                "UPDATE agents SET name = 'lorem' WHERE session_id = 'rooted-1'",
                [],
            )
            .expect("title");
        let found = search(&store.conn, "code-54", 100).expect("search");
        let names: Vec<_> = found.iter().map(|r| r.name.as_deref()).collect();
        assert_eq!(names, [Some("lorem")]);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_name_from_an_earlier_link_charges_nothing() {
        let (dir, store) = open("names-no-charge");
        let links = [titled("impl_issue_demo-5"), UNTITLED];
        chain(&store.conn, "unlinked", &links, &[]);
        model::rebuild(&store.conn).expect("rebuild");
        let tabs = workstreams(&store.conn).expect("workstreams");
        assert_eq!(
            (tabs[0].name.as_str(), tabs[0].fallback),
            ("impl_issue_demo-5", true)
        );
        let agents = agent_model(&store.conn).expect("model");
        let read: Vec<_> = agents
            .iter()
            .map(|a| (a.name.as_deref(), a.role.as_deref(), a.charge.is_some()))
            .collect();
        let name = Some("impl_issue_demo-5");
        assert_eq!(read, [(name, Some("impl"), true), (name, None, false)]);
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// Every poll reads it, so it seeks each session's orchestrator instead
    /// of reading its workers too.
    #[test]
    fn the_titles_are_read_past_no_worker() {
        let (dir, store) = open("names-plan");
        let plan = query_plan(&store.conn, TITLES_SQL);
        let seek = "SEARCH a USING INDEX agents_key (session_id=? AND <expr>=?)";
        assert!(plan.iter().any(|step| step == seek), "{plan:?}");
        drop(store);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
