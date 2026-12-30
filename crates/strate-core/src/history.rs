//! The optional history bound ([`crate::engine::Config::history_since`]):
//! which transcripts the tailer and discovery read when a host wants the
//! live views and today's spend but not every transcript under its root.
//!
//! Sessions are kept whole, so one that started before the bound and is
//! still being written has all its records, costs and workers. Kept are
//! sessions with a transcript (their own or a subagent's) modified at or
//! after the bound, sessions the registry lists as not finished, however
//! long idle, and every session on a kept one's `/clear` chain, whose tab
//! they share. A session once kept stays kept.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, Sender, bounded};

use crate::discovery::parse_line;

/// How far into a transcript its process root is looked for. The records
/// before the first that names it are the start's own (modes, hook output).
const HEAD: u64 = 256 * 1024;

/// How long the first scan waits for the registry's first good poll: past
/// the time one run of the CLI gets, so a slow one that fails has a retry.
const PATIENCE: Duration = Duration::from_secs(15);

/// One engine's bound, shared by its tailer and its discovery passes.
#[derive(Debug)]
pub(crate) struct History {
    since: SystemTime,
    /// The sessions the registry has listed as not finished. Its own lock:
    /// the engine thread adds to it and must not wait for a listing.
    listed: Mutex<HashSet<String>>,
    seen: Mutex<Seen>,
    /// Dropped once the registry has answered, which ends every wait on
    /// `answered`.
    unanswered: Mutex<Option<Sender<()>>>,
    answered: Receiver<()>,
    pub patience: Duration,
}

#[derive(Debug, Default)]
struct Seen {
    /// The sessions kept so far, and their chains ([`Seen::chain`]).
    kept: HashSet<String>,
    chains: HashSet<String>,
    /// Per main transcript, its size when its head was read and the process
    /// root found there.
    roots: HashMap<PathBuf, (u64, Option<String>)>,
}

impl History {
    pub fn new(since: SystemTime) -> Self {
        let (unanswered, answered) = bounded(0);
        Self {
            since,
            listed: Mutex::default(),
            seen: Mutex::default(),
            unanswered: Mutex::new(Some(unanswered)),
            answered,
            patience: PATIENCE,
        }
    }

    /// Keeps `session_id`, which the registry lists, from the next listing.
    /// Returns whether it is the first to say so.
    pub fn list(&self, session_id: &str) -> bool {
        let mut listed = self.listed.lock().expect("listed sessions");
        listed.insert(session_id.to_string())
    }

    /// The registry's first good poll is in, or none will come.
    pub fn registry_answered(&self) {
        self.unanswered.lock().expect("unanswered").take();
    }

    /// Disconnects at [`Self::registry_answered`]. The first scan waits for
    /// it, or a session only the registry keeps would be read after a resume
    /// of it, which the store then charges for the requests it replays.
    pub fn answered(&self) -> &Receiver<()> {
        &self.answered
    }

    /// The transcripts of `paths` to read, in the order given. A chain is
    /// known by the main transcripts passed, so pass a whole listing to
    /// have a kept session's earlier links kept with it.
    pub fn keep(&self, mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let listed = self.listed.lock().expect("listed sessions").clone();
        let mut seen = self.seen.lock().expect("seen sessions");
        for path in &paths {
            let session = session_of(path);
            if !seen.kept.contains(&session) && (listed.contains(&session) || self.covers(path)) {
                seen.kept.insert(session);
            }
        }
        let mains: Vec<(String, String)> = paths
            .iter()
            .filter(|p| !is_subagent(p))
            .map(|p| (session_of(p), seen.chain(p)))
            .collect();
        // A chain is named after the session its process started with, which
        // may itself be a resume, on its original's chain: go on until no
        // chain adds a session.
        loop {
            for (session, chain) in &mains {
                if seen.kept.contains(session) {
                    seen.chains.insert(chain.clone());
                }
            }
            let kept = seen.kept.len();
            for (session, chain) in &mains {
                if seen.chains.contains(chain) || seen.chains.contains(session) {
                    seen.kept.insert(session.clone());
                }
            }
            if seen.kept.len() == kept {
                break;
            }
        }
        paths.retain(|p| seen.kept.contains(&session_of(p)));
        paths
    }

    /// Whether `path` was modified at or after the bound, or can't say.
    fn covers(&self, path: &Path) -> bool {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .map_or(true, |modified| modified >= self.since)
    }
}

impl Seen {
    /// The `/clear` chain of the main transcript at `path`: its process
    /// root, the session its process started with, else its own session. The
    /// head is read once per size until it names the root.
    fn chain(&mut self, path: &Path) -> String {
        let known = self.roots.get(path);
        if let Some((_, Some(root))) = known {
            return root.clone();
        }
        let len = fs::metadata(path).map_or(0, |m| m.len());
        if known.is_none_or(|(at, _)| *at != len) {
            self.roots.insert(path.to_path_buf(), (len, root_in(path)));
        }
        let root = self.roots.get(path).and_then(|(_, root)| root.clone());
        root.unwrap_or_else(|| session_of(path))
    }
}

/// The `session_id` of the first record in `path`'s [`HEAD`] that has one,
/// as the store reads a session's process root.
fn root_in(path: &Path) -> Option<String> {
    let mut head = BufReader::new(File::open(path).ok()?.take(HEAD));
    let mut line = Vec::new();
    while head.read_until(b'\n', &mut line).ok()? > 0 {
        let root = parse_line(&line)
            .and_then(Result::ok)
            .and_then(|v| Some(v.get("session_id")?.as_str()?.to_string()));
        if root.is_some() {
            return root;
        }
        line.clear();
    }
    None
}

fn is_subagent(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some("subagents".as_ref())
}

/// The session `path`, a transcript, belongs to: `<sessionId>.jsonl` or
/// `<sessionId>/subagents/agent-<agentId>.jsonl`.
pub(crate) fn session_of(path: &Path) -> String {
    let name = if is_subagent(path) {
        path.ancestors().nth(2).and_then(Path::file_name)
    } else {
        path.file_stem()
    };
    name.unwrap_or_default().to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tail::{TailEvent, TailOptions, Tailer, test_dir};

    const ROOT: &str = "{\"session_id\":\"first\"}\n";

    /// A bound a day ahead, which no file here is modified after.
    fn ahead() -> History {
        History::new(SystemTime::now() + Duration::from_secs(86_400))
    }

    /// Two transcripts under `root`: `first`'s, and `second`'s holding `text`.
    fn two(root: &Path, text: &str) -> Vec<PathBuf> {
        let dir = root.join("projects/-work-x");
        fs::create_dir_all(&dir).expect("dir");
        let paths = vec![dir.join("first.jsonl"), dir.join("second.jsonl")];
        fs::write(&paths[0], "{}\n").expect("first");
        fs::write(&paths[1], text).expect("second");
        paths
    }

    #[test]
    fn a_root_is_looked_for_past_a_long_start_and_again_once_the_file_grows() {
        let long = format!("{{\"hook\":\"{}\"}}\n", "x".repeat(200_000));
        for (name, before, after) in [
            ("grown", "{}\n", format!("{{}}\n{ROOT}")),
            ("long", long.as_str(), format!("{long}{ROOT}")),
        ] {
            let root = test_dir(&format!("history-{name}"));
            let paths = two(&root, before);
            let history = ahead();
            history.list("second");
            assert_eq!(history.keep(paths.clone()), paths[1..], "{name}: no root");
            fs::write(&paths[1], after).expect("grow");
            assert_eq!(history.keep(paths.clone()), paths, "{name}");
        }
    }

    /// All in one listing: a link found only at the next would be read after
    /// the resume of it.
    #[test]
    fn a_listing_keeps_a_whole_chain_at_once() {
        let root = test_dir("history-chain");
        let mut paths = two(&root, ROOT);
        let third = paths[1].with_file_name("third.jsonl");
        fs::write(&third, "{\"session_id\":\"second\"}\n").expect("third");
        paths.push(third);
        let history = ahead();
        history.list("third");
        assert_eq!(history.keep(paths.clone()), paths);
    }

    #[test]
    fn a_transcript_whose_age_cannot_be_read_is_kept() {
        let gone = vec![test_dir("history-gone").join("projects/-work-x/gone.jsonl")];
        assert_eq!(ahead().keep(gone.clone()), gone);
    }

    #[test]
    fn a_registry_that_never_answers_holds_the_first_scan_no_longer_than_the_patience() {
        let root = test_dir("history-hangs");
        let start = |patience| {
            let history = std::sync::Arc::new(History {
                patience,
                ..ahead()
            });
            Tailer::start_within(&root, HashMap::new(), TailOptions::default(), Some(history))
                .expect("tailer")
        };
        let patience = Duration::from_millis(200);
        let began = std::time::Instant::now();
        let (_tailer, batches) = start(patience);
        let first = batches
            .recv_timeout(Duration::from_secs(10))
            .expect("batch");
        assert!(began.elapsed() >= patience, "waits");
        assert_eq!(first.events, [TailEvent::CaughtUp]);

        let (tailer, batches) = start(Duration::from_secs(3600));
        drop(tailer);
        assert!(batches.recv().is_err(), "a stop ends the wait");
    }
}
