use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, select, tick};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher, WatcherKind};

use super::reader::{Limits, Stopped, tail_file};
use super::{Batch, Offsets, TailEvent};
use crate::discovery::{is_transcript, parse_line, transcript_paths};
use crate::history::History;
use crate::time::parse_any_year;

pub(super) struct Worker {
    pub root: PathBuf,
    /// `Some` reads only the transcripts it keeps.
    pub history: Option<Arc<History>>,
    /// `root` with every symlink resolved, when that differs from `root`.
    /// macOS FSEvents reports resolved paths (`/private/var/...` for a root
    /// under `/var/...`), so an event path is mapped back under `root` before
    /// it is matched or tailed (#21).
    pub real_root: Option<PathBuf>,
    /// Per transcript, the checkpoint of the last batch handed to the channel.
    pub offsets: Offsets,
    pub limits: Limits,
    pub rescan_every: Duration,
    pub bytes_read: Arc<AtomicU64>,
    pub out: Sender<Batch>,
    pub stop: Receiver<()>,
    pub watcher: RecommendedWatcher,
    pub fs_events: Receiver<notify::Result<Event>>,
    /// Whether `<root>/projects` is watched yet; retried on every rescan
    /// until it exists.
    pub watching: bool,
    /// Per transcript, the position the last pass read up to.
    pub seen: HashMap<PathBuf, u64>,
}

impl Worker {
    /// Runs until stopped or the consumer hangs up.
    pub fn run(mut self) {
        let _stopped = self.serve();
    }

    fn serve(&mut self) -> Result<(), Stopped> {
        if let Some(history) = &self.history {
            select! {
                recv(self.stop) -> _ => return Err(Stopped),
                recv(history.answered()) -> _ => {}
                default(history.patience) => {}
            }
        }
        let paths = read_order(self.keep(transcript_paths(&self.root)), &self.offsets);
        self.scan(paths)?;
        self.send(Batch {
            path: self.root.as_path().into(),
            events: vec![TailEvent::CaughtUp],
            checkpoint: None,
        })?;
        let ticker = tick(self.rescan_every);
        loop {
            select! {
                recv(self.stop) -> _ => return Err(Stopped),
                recv(self.fs_events) -> first => {
                    // Coalesce everything already queued into one set.
                    let events: Vec<_> = first.into_iter().chain(self.fs_events.try_iter()).collect();
                    let mut dirty = BTreeSet::new();
                    let mut lost = false;
                    for mut event in events {
                        if let Ok(event) = &mut event {
                            for path in &mut event.paths {
                                *path = self.under_root(std::mem::take(path));
                            }
                        }
                        match event {
                            // inotify (Linux) also reports opens and closes, the
                            // tailer's own reads included: tailing on those
                            // re-opens the file and feeds itself. Only a create,
                            // a write or a removal can move a transcript (#21).
                            Ok(event) if event.kind.is_access() => lost |= event.need_rescan(),
                            Ok(event) => {
                                lost |= event.need_rescan();
                                // A recursive inotify watch on a new dir starts after
                                // the dir exists, so files written into it straight
                                // away (a new session's `subagents/`) raise no event
                                // of their own. Read what a new dir already holds,
                                // once it is watched.
                                if event.kind.is_create() {
                                    for dir in event.paths.iter().filter(|p| p.is_dir()) {
                                        self.watch_new_dir(dir);
                                        dirty.extend(transcripts_under(&self.root, dir));
                                    }
                                }
                                dirty.extend(event.paths.into_iter().filter(|p| is_transcript(&self.root, p)));
                            }
                            Err(_) => lost = true,
                        }
                    }
                    for path in self.keep(dirty.into_iter().collect()) {
                        self.tail(&path)?;
                    }
                    if lost {
                        self.rescan()?;
                    }
                }
                recv(ticker) -> _ => self.rescan()?,
            }
        }
    }

    /// Re-lists every transcript and tails those whose size moved since the
    /// last pass. Directory listings and metadata only: an unchanged file is
    /// not opened, nor is one rewritten to the same size (see `tail_file`).
    fn rescan(&mut self) -> Result<(), Stopped> {
        let mut paths = self.keep(transcript_paths(&self.root));
        if self.history.is_some() {
            // Sessions this rescan finds listed together are read as at the
            // start. Ones a poll lists but two rescans pick up are not.
            paths = read_order(paths, &self.offsets);
        }
        self.scan(paths)
    }

    /// `paths` less those the history bound leaves out. One it left out is
    /// asked about again on every rescan, so a session resumed, or listed by
    /// the registry, after the start is read from then on.
    fn keep(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        match &self.history {
            Some(history) => history.keep(paths),
            None => paths,
        }
    }

    /// Tails each of `paths`, in order, whose size moved since the last pass
    /// (all of them on the first).
    fn scan(&mut self, paths: Vec<PathBuf>) -> Result<(), Stopped> {
        if !self.watching {
            self.watching = self
                .watcher
                .watch(&self.root.join("projects"), RecursiveMode::Recursive)
                .is_ok();
        }
        for path in paths {
            let len = fs::metadata(&path).map(|m| m.len()).ok();
            if len.is_some() && self.seen.get(&path) != len.as_ref() {
                self.tail(&path)?;
            }
        }
        Ok(())
    }

    /// Returns once notify watches `dir`, a dir just created under
    /// `projects/`, so the walk that follows misses nothing: a file older
    /// than the watch is listed, a newer one raises its own event. notify's
    /// inotify backend (Linux) forwards a new dir's create and only then
    /// watches it; a file written in between, after a walk that came too
    /// early, waited for the rescan (#184). Watching the dir from here waits
    /// on notify's thread until it is past that point. Other backends watch
    /// the tree natively, and a new watch restarts a macOS FSEvents stream.
    fn watch_new_dir(&mut self, dir: &Path) {
        if RecommendedWatcher::kind() == WatcherKind::Inotify {
            // A dir already gone, or a full inotify watch table, is left to
            // the rescan.
            let _ = self.watcher.watch(dir, RecursiveMode::Recursive);
        }
    }

    /// `path` as a path under `root`: an event path reported through the
    /// resolved root (see `real_root`) is rebased onto `root` as given.
    fn under_root(&self, path: PathBuf) -> PathBuf {
        match &self.real_root {
            Some(real) if !path.starts_with(&self.root) => match path.strip_prefix(real) {
                Ok(rel) => self.root.join(rel),
                Err(_) => path,
            },
            _ => path,
        }
    }

    fn send(&self, batch: Batch) -> Result<(), Stopped> {
        select! {
            send(self.out, batch) -> sent => sent.map_err(|_| Stopped),
            recv(self.stop) -> _ => Err(Stopped),
        }
    }

    fn tail(&mut self, path: &Path) -> Result<(), Stopped> {
        let shared: Arc<Path> = path.into();
        let (out, stop) = (&self.out, &self.stop);
        let read_to = tail_file(
            &shared,
            &mut self.offsets,
            &self.limits,
            &self.bytes_read,
            &mut |batch| {
                select! {
                    send(out, batch) -> sent => sent.map_err(|_| Stopped),
                    recv(stop) -> _ => Err(Stopped),
                }
            },
        )?;
        match read_to {
            Some(pos) => self.seen.insert(path.to_path_buf(), pos),
            None => self.seen.remove(path),
        };
        Ok(())
    }
}

/// Every transcript at or under `dir`, a directory inside `projects/`. The
/// transcript layout is at most three levels below a project dir, so this
/// stops there.
fn transcripts_under(root: &Path, dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < 3 {
                    walk(root, &path, depth + 1, out);
                }
            } else if is_transcript(root, &path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, dir, 0, &mut out);
    out.sort();
    out
}

/// The order of the first scan, and of a bounded rescan, which keeps a
/// replayed uuid (a resume re-recording its original) with the original
/// whatever the file names sort to, as claude-config's audit-lib does (3ee4b2e): the store keeps
/// the first copy it reads. Files already part-read come first, as listed:
/// their earlier records are stored. Unread main transcripts follow, oldest
/// first by the (earliest, latest) stamp they hold, then path; one with no
/// stamp goes last. A resume replays its original's records with their
/// stamps and appends later ones, so it sorts after the original; an
/// original that kept growing past its fork sorts after the fork, which then
/// keeps the replays (audit-lib's tie). Unread subagents go last, as listed.
fn read_order(paths: Vec<PathBuf>, offsets: &Offsets) -> Vec<PathBuf> {
    let (started, unread): (Vec<_>, Vec<_>) =
        paths.into_iter().partition(|p| offsets.contains_key(p));
    let (subagents, mains): (Vec<_>, Vec<_>) = unread
        .into_iter()
        .partition(|p| p.parent().and_then(Path::file_name) == Some("subagents".as_ref()));
    let mut mains: Vec<_> = mains.into_iter().map(|p| (span(&p), p)).collect();
    mains.sort_by(|(a, x), (b, y)| (a.is_none(), a, x).cmp(&(b.is_none(), b, y)));
    started
        .into_iter()
        .chain(mains.into_iter().map(|(_, p)| p))
        .chain(subagents)
        .collect()
}

/// The earliest and latest record stamp in `path`, in epoch ms; `None` when
/// it holds none or can't be read. In any year: a resume replays a broken
/// clock's stamps too, and still sorts after its original.
fn span(path: &Path) -> Option<(i64, i64)> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();
    let mut span: Option<(i64, i64)> = None;
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let stamp = parse_line(&line)
            .and_then(Result::ok)
            .and_then(|v| v.get("timestamp")?.as_str().and_then(parse_any_year));
        if let Some(t) = stamp {
            span = Some(span.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))));
        }
        line.clear();
    }
    span
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tail::{Checkpoint, FileIdentity, test_dir};

    /// Writes a transcript of one record per stamp (`None`: no stamp)
    /// under `root/projects/-work-x`; returns its path.
    fn transcript(root: &Path, rel: &str, stamps: &[Option<&str>]) -> PathBuf {
        let path = root.join("projects/-work-x").join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let lines: String = stamps
            .iter()
            .map(|stamp| match stamp {
                Some(t) => format!("{{\"type\":\"user\",\"timestamp\":\"{t}\"}}\n"),
                None => "{\"type\":\"user\"}\n".to_string(),
            })
            .collect();
        fs::write(&path, lines).expect("write");
        path
    }

    const T0: &str = "2026-01-01T00:00:00.000Z";
    const T1: &str = "2026-01-01T00:01:00.000Z";
    const T2: &str = "2026-01-01T00:02:00.000Z";
    const T5: &str = "2026-01-01T00:05:00.000Z";

    #[test]
    fn the_first_scan_reads_mains_oldest_first_then_subagents() {
        let root = test_dir("read-order");
        let resume = transcript(&root, "a.jsonl", &[Some(T0), Some(T1), Some(T5)]);
        let original = transcript(&root, "b.jsonl", &[Some(T1), Some(T0)]);
        let unstamped = transcript(&root, "c.jsonl", &[None]);
        let twin = transcript(&root, "d.jsonl", &[Some(T0), Some(T1)]);
        let sub = transcript(&root, "a/subagents/agent-x.jsonl", &[Some("bad"), None]);
        let started = transcript(&root, "e.jsonl", &[Some(T5)]);
        let mut offsets = Offsets::new();
        let identity = FileIdentity {
            volume: 0,
            index: 0,
        };
        offsets.insert(
            started.clone(),
            Checkpoint {
                offset: 1,
                identity,
                check: None,
            },
        );
        let missing = root.join("projects/-work-x/gone.jsonl");
        let paths = vec![
            resume.clone(),
            sub.clone(),
            original.clone(),
            unstamped.clone(),
            twin.clone(),
            started.clone(),
            missing.clone(),
        ];
        assert_eq!(
            read_order(paths, &offsets),
            // A file already part-read resumes first; equal spans fall back
            // to the path; a file with no stamp (or none readable) goes last
            // among the mains.
            vec![started, original, twin, resume, unstamped, missing, sub]
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// notify's inotify backend hands a new dir's `Create` to the handler
    /// and only then adds its own watch on that dir, so a file written in
    /// between raises no event. Here the notify thread is held at exactly
    /// that point while the transcript is written (#184).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_transcript_written_before_notify_watches_its_new_dir_is_read() {
        use crossbeam_channel::{bounded, unbounded};
        use notify::EventKind;
        use notify::event::CreateKind;

        let root = test_dir("new-dir-race");
        fs::create_dir_all(root.join("projects/-work-x")).expect("projects");
        let (fs_tx, fs_events) = unbounded();
        let (held_tx, held) = bounded(1);
        let (release, released) = bounded::<()>(1);
        let mut hold = true;
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let new_dir =
                matches!(&event, Ok(e) if e.kind == EventKind::Create(CreateKind::Folder));
            let _gone = fs_tx.send(event);
            if new_dir && std::mem::take(&mut hold) {
                let _gone = held_tx.send(());
                let _gone = released.recv();
            }
        })
        .expect("watcher");
        let (out, batches) = bounded(8);
        let (stop, stop_rx) = bounded::<()>(0);
        let worker = Worker {
            real_root: fs::canonicalize(&root).ok().filter(|real| *real != root),
            root: root.clone(),
            history: None,
            offsets: Offsets::new(),
            limits: Limits {
                chunk_bytes: 64 * 1024,
                batch_records: 512,
            },
            // Only notify, or a walk it prompts, can deliver the transcript.
            rescan_every: Duration::from_secs(3600),
            bytes_read: Arc::new(AtomicU64::new(0)),
            out,
            stop: stop_rx,
            watcher,
            fs_events,
            watching: false,
            seen: HashMap::new(),
        };
        let worker = std::thread::spawn(move || worker.run());
        let patience = Duration::from_secs(5);
        let caught_up = batches.recv_timeout(patience).expect("caught up");
        assert_eq!(caught_up.events, vec![TailEvent::CaughtUp]);

        let dir = root.join("projects/-work-x/s-late/subagents");
        fs::create_dir_all(&dir).expect("dirs");
        held.recv_timeout(patience)
            .expect("notify reports the new dir");
        // Gives the worker time to take the event and walk the still-empty
        // dir before the write. Only exposing the race depends on it: the
        // transcript must arrive however the threads are scheduled.
        std::thread::sleep(Duration::from_millis(200));
        let transcript = dir.join("agent-a1.jsonl");
        fs::write(&transcript, "{\"n\":0}\n").expect("write");
        release.send(()).expect("release notify");

        let batch = batches.recv_timeout(patience);
        drop(stop);
        worker.join().expect("worker");
        let _ = fs::remove_dir_all(&root);
        let batch = batch.expect("the transcript in the new dir is delivered");
        assert_eq!(*batch.path, *transcript);
        assert!(matches!(
            batch.events.as_slice(),
            [TailEvent::Record { offset: 0, value, .. }] if value["n"] == 0
        ));
    }

    #[test]
    fn an_original_that_outgrows_its_fork_is_read_after_it() {
        // audit-lib's tie (claude-config 3ee4b2e): spans can't tell a fork
        // from an original that kept going, so the fork keeps the replays.
        let root = test_dir("read-order-fork");
        let original = transcript(&root, "o.jsonl", &[Some(T0), Some(T1), Some(T5)]);
        let fork = transcript(&root, "f.jsonl", &[Some(T0), Some(T1), Some(T2)]);
        assert_eq!(
            read_order(vec![original.clone(), fork.clone()], &Offsets::new()),
            vec![fork, original]
        );
        let _ = fs::remove_dir_all(&root);
    }
}
