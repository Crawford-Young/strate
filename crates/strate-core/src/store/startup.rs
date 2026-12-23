//! Opening the store at startup, past a file SQLite calls damaged (#272).
//!
//! A database is a user's long-term record, so it is never deleted or
//! overwritten here, and moved for one reason only: SQLite itself answered
//! `SQLITE_CORRUPT` or `SQLITE_NOTADB` ([`is_damage`]). It then goes, with
//! its `-wal`, `-shm` and `-journal`, to a dated name beside it, and a new
//! one takes its place. Anything else (locked, read-only, no permission, a
//! full disk, a folder there, a newer schema) is the caller's to show.
//!
//! Copies of strate starting at once agree through a lock file beside the
//! database, `<db>.lock`. Each holds it shared for as long as it runs, and
//! only one that gets it exclusive, so with no other copy starting or
//! running on this database, may move the file. That one judges the file
//! again first: what it moves is what is there now, never the healthy
//! new file another copy just made. A copy that can't get it lets go of its
//! own hold and waits, and opens the new file once it is there.
//!
//! A start can be killed at any step, so what it is about to do is on disk
//! first: a note, `<db>.setting-aside`, holds the name the files go to. The
//! next start ends the move under that name, and tells it. The note goes
//! only once the person could read of it ([`Receipt`]). A note that can't be
//! read, or no longer fits the files, moves nothing: it is told too.
//!
//! Damage found later, while running, is not handled here.

use std::ffi::OsString;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};

use super::{Result, migrate, views};

/// How long a copy waits for others to let go of a damaged database.
const WAIT: Duration = Duration::from_secs(5);
/// How long it waits, at most, for one that is alone with the database, and
/// so is about to be done.
const WAIT_ALONE: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(50);

/// What SQLite keeps beside a database, then the database itself: moved in
/// this order, so a stop part way never leaves a `-wal` for a new database
/// to delete, and the database at its new name means that all of it is.
const FILES: [&str; 4] = ["-wal", "-shm", "-journal", ""];

/// More than any note holds.
const NOTE_MAX: u64 = 1 << 20;
/// How much of SQLite's answer a note keeps: it can quote a whole migration.
const REASON_MAX: usize = 1000;
/// As many links as Linux follows.
const LINKS_MAX: usize = 40;
/// What a rollback journal begins with.
const JOURNAL_MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];

/// The damaged database that was moved away, by this start or by one that
/// was stopped before anyone could read of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAside {
    /// Where it is now.
    pub path: PathBuf,
    /// SQLite's answer.
    pub reason: String,
}

/// What `start` gave [`open`].
#[derive(Debug)]
pub struct Opened<T> {
    pub value: T,
    pub set_aside: Option<SetAside>,
    /// What an earlier start left that this one could not put right.
    pub unfinished: Option<String>,
    /// To hand in once the person could read the two above.
    pub receipt: Option<Receipt>,
    /// This copy's hold on the database: keep it for as long as it is in use.
    pub claim: Option<File>,
}

/// Why nothing opened. The database is where it was, unless `set_aside` or
/// `error` says otherwise.
#[derive(Debug)]
pub struct Failed {
    pub error: io::Error,
    pub set_aside: Option<SetAside>,
    pub unfinished: Option<String>,
    pub receipt: Option<Receipt>,
}

impl From<io::Error> for Failed {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            set_aside: None,
            unfinished: None,
            receipt: None,
        }
    }
}

/// Runs `start`, which opens the store at `db` (creating it), and, when that
/// or the first reads find it damaged, sets the file aside and runs `start`
/// again. `start` returns its SQLite errors as [`crate::engine::Engine::start`]
/// does, wrapped whole in an [`io::Error`], and must have closed the database
/// by then.
pub fn open<T>(
    db: &Path,
    start: impl FnMut() -> io::Result<T>,
) -> std::result::Result<Opened<T>, Box<Failed>> {
    let db = &real_path(db);
    open_with(db, lock_file(db), start, |from, to| fs::rename(from, to))
}

/// Read as well as write: NFS gives a shared lock on nothing less.
fn lock_file(db: &Path) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(with(db, ".lock"))
}

/// [`open`] with its lock file and the call that renames.
fn open_with<T>(
    db: &Path,
    lock: io::Result<File>,
    mut start: impl FnMut() -> io::Result<T>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> std::result::Result<Opened<T>, Box<Failed>> {
    let mut attempt = || {
        leftovers_have_their_database(db)?;
        first_reads(db).map_err(io::Error::other)?;
        start()
    };
    // Without a lock strate still starts; it only never moves anything.
    let lock = match lock.map(|lock| (claim(&lock), lock)) {
        Ok((Ok(()), lock)) => Ok(lock),
        Ok((Err(TryLockError::WouldBlock), _)) => {
            return Err(Box::new(Failed::from(io::Error::other(
                "another copy of strate is still opening the database; close that copy",
            ))));
        }
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => Err(e),
    };
    let mut earlier = Earlier::find(db);
    let mut reason = match &earlier {
        Earlier::Half(note) => note.reason.clone(),
        _ => match attempt() {
            Ok(value) => return Ok(earlier.opened(db, value, lock.ok())),
            Err(error) if is_damage(db, &error) => error.to_string(),
            Err(error) => return Err(earlier.failed(db, error)),
        },
    };
    let no_lock = |e| format!("strate moves it only when it can lock it, and it can't: {e}");
    let lock = match lock {
        Ok(lock) => lock,
        Err(e) => return Err(earlier.left(db, &reason, &no_lock(e))),
    };
    let last = Instant::now() + WAIT_ALONE;
    loop {
        // Held only for a look from here on: copies that judged the same file
        // again and again would keep each other from ever being alone with it.
        let judged = identity(db);
        let turn = lock
            .unlock()
            .and_then(|()| wait_turn(&lock, last, || identity(db) != judged));
        let alone = match turn {
            Ok(Some(turn)) => turn == Turn::Alone,
            Ok(None) => {
                let why = "another copy of strate has it open; close that copy";
                return Err(earlier.left(db, &reason, why));
            }
            Err(e) => return Err(earlier.left(db, &reason, &no_lock(e))),
        };
        earlier = Earlier::find(db);
        if !matches!(earlier, Earlier::Half(_)) {
            match attempt() {
                Ok(value) => {
                    let claim = if alone { share(lock) } else { lock };
                    return Ok(earlier.opened(db, value, Some(claim)));
                }
                Err(error) if is_damage(db, &error) => reason = error.to_string(),
                Err(error) => return Err(earlier.failed(db, error)),
            }
        }
        if alone {
            break;
        }
    }
    let note = match earlier {
        Earlier::Half(note) => note,
        _ => match earlier.next_note(db, &reason, &rename) {
            Ok(note) => note,
            Err(e) => return Err(earlier.left(db, &reason, &e.to_string())),
        },
    };
    if let Err(error) = note.move_files(db, &rename) {
        let mut now = Earlier::find(db);
        if matches!(&now, Earlier::Unmoved(note) if note.earlier.is_none()) {
            let _judged_again_if_it_stays = fs::remove_file(note_path(db));
            now = Earlier::Nothing;
        }
        return Err(now.left(db, &reason, &error.to_string()));
    }
    let moved = Earlier::Moved(note);
    match attempt() {
        Ok(value) => Ok(moved.opened(db, value, Some(share(lock)))),
        Err(error) => Err(moved.failed(db, error)),
    }
}

/// Takes the lock shared, waiting out a copy that is alone with the database.
fn claim(lock: &File) -> std::result::Result<(), TryLockError> {
    let deadline = Instant::now() + WAIT_ALONE;
    loop {
        match lock.try_lock_shared() {
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(RETRY),
            taken => return taken,
        }
    }
}

/// Turns the exclusive lock into a running copy's shared one. Between the
/// two a waiting copy may get it: it judges a healthy file, and opens that.
fn share(lock: File) -> File {
    let _shared_or_without = lock.unlock().map(|()| claim(&lock));
    lock
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// The lock is held exclusive.
    Alone,
    /// It is held shared, and another copy changed the database.
    Changed,
}

/// Waits, holding nothing, until this copy can be alone with the database or
/// it `changed`; `None` when other copies keep it.
fn wait_turn(lock: &File, last: Instant, changed: impl Fn() -> bool) -> io::Result<Option<Turn>> {
    let mut deadline = last.min(Instant::now() + WAIT);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(Turn::Alone)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        match lock.try_lock_shared() {
            Ok(()) if changed() => return Ok(Some(Turn::Changed)),
            Ok(()) => lock.unlock()?,
            // Another copy is alone with it, so it is about to be put right.
            Err(TryLockError::WouldBlock) => deadline = last.min(Instant::now() + WAIT),
            Err(TryLockError::Error(e)) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(RETRY);
    }
}

/// What a start writes down before it moves the first file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    /// The files go to `<db>.damaged-<stamp>`.
    stamp: String,
    /// SQLite's answer.
    reason: String,
    /// The database that was judged, as [`identity`] has it.
    size: u64,
    modified: u64,
    /// What an earlier note said that nobody could read of yet.
    earlier: Option<String>,
}

impl Note {
    fn read(db: &Path) -> std::result::Result<Option<Self>, String> {
        let path = note_path(db);
        let read = fs::metadata(&path).and_then(|meta| {
            if !meta.is_file() || meta.len() > NOTE_MAX {
                return Err(io::Error::other("strate wrote no such thing"));
            }
            fs::read(&path)
        });
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let note: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        // It becomes part of a path.
        let is_stamp = |b: u8| b.is_ascii_digit() || b == b'-';
        if note.stamp.is_empty() || !note.stamp.bytes().all(is_stamp) {
            return Err("it names no date".into());
        }
        Ok(Some(note))
    }

    /// Puts the note on disk, whole or not at all.
    fn write(&self, db: &Path, rename: impl Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
        let note = note_path(db);
        let new = with(&note, ".new");
        let written = serde_json::to_vec(self)
            .map_err(io::Error::from)
            .and_then(|bytes| {
                let mut file = File::create(&new)?;
                file.write_all(&bytes)?;
                file.sync_all()
            })
            .and_then(|()| rename(&new, &note));
        if let Err(e) = written {
            let _written_over_next_time = fs::remove_file(&new);
            let error = format!("strate could not write {} ({e})", note.display());
            return Err(io::Error::other(error));
        }
        sync_dir(db);
        Ok(())
    }

    /// The database's new name.
    fn name(&self, db: &Path) -> PathBuf {
        with(db, &format!(".damaged-{}", self.stamp))
    }

    /// The files that are at their new name.
    fn moved(&self, db: &Path) -> io::Result<Vec<PathBuf>> {
        let mut moved = Vec::new();
        for suffix in FILES {
            let to = with(&self.name(db), suffix);
            if exists(&to)? {
                moved.push(to);
            }
        }
        Ok(moved)
    }

    /// Whether what is at the old names is still the rest of that set.
    fn fits(&self, db: &Path) -> io::Result<bool> {
        for suffix in FILES {
            if exists(&with(db, suffix))? && exists(&with(&self.name(db), suffix))? {
                return Ok(false);
            }
        }
        Ok(identity(db) == Some((self.size, self.modified)))
    }

    /// Moves the files that are not at their new name yet, all of them or,
    /// when a move fails, none: then those already there go back.
    fn move_files(
        &self,
        db: &Path,
        rename: impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let step = |from: &Path, to: &Path| {
            if !exists(from)? {
                return Ok(());
            }
            // A rename would write over it.
            if exists(to)? {
                let error = format!("{} is there already", to.display());
                return Err(io::Error::other(error));
            }
            rename(from, to)?;
            sync_dir(db);
            Ok(())
        };
        let name = self.name(db);
        for suffix in FILES {
            if let Err(error) = step(&with(db, suffix), &with(&name, suffix)) {
                for suffix in FILES.iter().rev() {
                    // What stays there is named to the person, and the next
                    // start goes on from there: the note is still on disk.
                    let _back = step(&with(&name, suffix), &with(db, suffix));
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

/// What the starts before this one left to do, or to tell.
#[derive(Debug)]
enum Earlier {
    Nothing,
    /// The set-aside is done, and nobody could read of it yet.
    Moved(Note),
    /// Some of the files are moved, the database is not.
    Half(Note),
    /// Nothing is moved yet, so SQLite is asked again.
    Unmoved(Note),
    /// Some of the files are moved, but the rest is no longer what the note
    /// is about: they are named and left.
    Stale(Note, Vec<PathBuf>),
    /// There is a note, and why it can't be followed.
    Unreadable(String),
}

impl Earlier {
    fn find(db: &Path) -> Self {
        let note = match Note::read(db) {
            Ok(Some(note)) => note,
            Ok(None) => return Self::Nothing,
            Err(why) => return Self::Unreadable(why),
        };
        match note.moved(db).and_then(|moved| Ok((moved, note.fits(db)?))) {
            Err(e) => Self::Unreadable(e.to_string()),
            Ok((moved, _)) if moved.contains(&note.name(db)) => Self::Moved(note),
            Ok((moved, _)) if moved.is_empty() => Self::Unmoved(note),
            Ok((_, true)) => Self::Half(note),
            Ok((moved, false)) => Self::Stale(note, moved),
        }
    }

    /// What the person is to read, but for the database that was set aside.
    fn unfinished(&self, db: &Path) -> Option<String> {
        match self {
            Self::Nothing => None,
            Self::Moved(note) | Self::Half(note) | Self::Unmoved(note) => note.earlier.clone(),
            Self::Stale(note, moved) => Some(and(
                &note.earlier,
                format!(
                    "strate was stopped while it set a damaged database aside, and the database \
                     changed after that, so it was left as it is. These files belong to the old \
                     one: {}.",
                    list(moved)
                ),
            )),
            Self::Unreadable(why) => Some(unreadable(&note_path(db), why)),
        }
    }

    /// The note for a set-aside about to begin, on disk. It says what this
    /// one's own note did: that one is written over.
    fn next_note(
        &self,
        db: &Path,
        reason: &str,
        rename: impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<Note> {
        let stamp = match self {
            Self::Unmoved(note) => note.stamp.clone(),
            _ => {
                let now = now();
                now.clone() + &free_suffix(&with(db, &format!(".damaged-{now}")))?
            }
        };
        let earlier = match self {
            Self::Moved(note) => Some(and(
                &note.earlier,
                format!(
                    "An earlier damaged database is kept at {}.",
                    note.name(db).display()
                ),
            )),
            // It may be a folder, or say something to someone: kept.
            Self::Unreadable(why) => {
                let kept = with(&note_path(db), ".unreadable");
                let kept = with(&kept, &free_suffix(&kept)?);
                rename(&note_path(db), &kept)?;
                Some(unreadable(&kept, why))
            }
            _ => self.unfinished(db),
        };
        let (size, modified) = identity(db).unwrap_or_default();
        let note = Note {
            stamp,
            reason: reason.chars().take(REASON_MAX).collect(),
            size,
            modified,
            earlier,
        };
        note.write(db, rename)?;
        Ok(note)
    }

    /// The receipt, set-aside and rest to tell the person.
    fn told(self, db: &Path) -> (Option<Receipt>, Option<SetAside>, Option<String>) {
        let unfinished = self.unfinished(db);
        let set_aside = match &self {
            Self::Moved(note) => Some(SetAside {
                path: note.name(db),
                reason: note.reason.clone(),
            }),
            _ => None,
        };
        let receipt = match self {
            Self::Moved(note) | Self::Unmoved(note) | Self::Stale(note, _) => Some(Receipt {
                db: db.to_path_buf(),
                note: Box::new(note),
            }),
            Self::Nothing | Self::Half(_) | Self::Unreadable(_) => None,
        };
        (receipt, set_aside, unfinished)
    }

    fn opened<T>(self, db: &Path, value: T, claim: Option<File>) -> Opened<T> {
        let (receipt, set_aside, unfinished) = self.told(db);
        Opened {
            value,
            set_aside,
            unfinished,
            receipt,
            claim,
        }
    }

    fn failed(self, db: &Path, error: io::Error) -> Box<Failed> {
        let (receipt, set_aside, unfinished) = self.told(db);
        Box::new(Failed {
            error,
            set_aside,
            unfinished,
            receipt,
        })
    }

    /// Damaged, and still where it was.
    fn left(self, db: &Path, reason: &str, why: &str) -> Box<Failed> {
        let place = match &self {
            Self::Half(note) => format!(
                "only part of it was moved, to {}",
                list(&note.moved(db).unwrap_or_default())
            ),
            _ => "was left where it is".into(),
        };
        let error = format!("it is damaged ({reason}) and {place}: {why}");
        self.failed(db, io::Error::other(error))
    }
}

/// The note about a set-aside, to be dropped once the person could read what
/// it says. Until then every start says it again.
#[derive(Debug)]
pub struct Receipt {
    db: PathBuf,
    note: Box<Note>,
}

impl Receipt {
    /// Drops the note, unless another copy is at it or wrote a new one.
    pub fn announced(self) {
        // Held until the end. Without locks nothing is moved, so no note is new.
        let lock = lock_file(&self.db).map(|lock| (lock.try_lock_shared(), lock));
        if matches!(lock, Ok((Err(TryLockError::WouldBlock), _))) {
            return;
        }
        if Note::read(&self.db) == Ok(Some(*self.note)) {
            let _said_again_if_it_stays = fs::remove_file(note_path(&self.db));
        }
    }
}

fn note_path(db: &Path) -> PathBuf {
    with(db, ".setting-aside")
}

fn unreadable(note: &Path, why: &str) -> String {
    format!(
        "{} can't be read ({why}), so nothing was moved because of it. It is strate's note about \
         a damaged database it was setting aside, which may be beside it, with .damaged- in its \
         name. Delete the note to end this notice.",
        note.display()
    )
}

fn and(earlier: &Option<String>, more: String) -> String {
    match earlier {
        Some(earlier) => format!("{earlier} {more}"),
        None => more,
    }
}

fn list(paths: &[PathBuf]) -> String {
    let names: Vec<_> = paths.iter().map(|p| p.display().to_string()).collect();
    names.join(", ")
}

/// The size and time of last change of the file at `db`, which a rename
/// keeps: whether it is still the one that was judged.
fn identity(db: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(db).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_nanos() as u64))
}

/// Makes a rename beside `db` outlive a power cut, where a folder can be
/// synced. Windows can't, and keeps renames in order by itself.
fn sync_dir(db: &Path) {
    if cfg!(unix)
        && let Some(dir) = db.parent()
    {
        let _best_effort = File::open(dir).and_then(|dir| dir.sync_all());
    }
}

/// The file SQLite opens for `db`, there or not. It keeps the -wal beside
/// that one: past every link on Unix, `db` itself on Windows.
fn real_path(db: &Path) -> PathBuf {
    let mut path = db.to_path_buf();
    if cfg!(unix) {
        for _ in 0..LINKS_MAX {
            let Ok(next) = fs::read_link(&path) else {
                break;
            };
            path = path.parent().map_or(next.clone(), |dir| dir.join(&next));
        }
    }
    path
}

/// Refuses an empty or missing database whose `-wal` or `-journal` still
/// holds data: SQLite would take it for a new one and delete them.
fn leftovers_have_their_database(db: &Path) -> io::Result<()> {
    let has_bytes = |path: &Path| fs::metadata(path).is_ok_and(|m| m.len() > 0);
    let (wal, journal) = (with(db, "-wal"), with(db, "-journal"));
    let lone = if has_bytes(db) {
        return Ok(());
    } else if has_bytes(&wal) {
        wal
    } else if has_bytes(&journal) && !is_of_a_new_database(&journal) {
        journal
    } else {
        return Ok(());
    };
    Err(io::Error::other(format!(
        "the database is empty or missing, but {} still holds data that opening it would delete; \
         move that file to start with a new database",
        lone.display()
    )))
}

/// Whether the rollback journal is from making its database, by a start that
/// was stopped there: the header says it had no pages before. SQLite writes
/// the magic last.
fn is_of_a_new_database(journal: &Path) -> bool {
    let mut header = [0; 20];
    let read = File::open(journal).and_then(|file| {
        let mut start = Vec::new();
        file.take(header.len() as u64).read_to_end(&mut start)?;
        header[..start.len()].copy_from_slice(&start);
        Ok(())
    });
    read.is_ok()
        && [JOURNAL_MAGIC, [0; 8]].contains(&header[..8].try_into().unwrap_or_default())
        && header[16..] == [0; 4]
}

/// Reads what the engine and the window read first, on a connection that
/// writes nothing, and reports damage only: a missing file, an older schema
/// or a lock is for the real open to find.
fn first_reads(db: &Path) -> Result<()> {
    let read = || {
        let conn = reader(db)?;
        conn.query_row("SELECT total(byte_offset) FROM offsets", [], |_| Ok(()))
            .or_else(only_damage)?;
        views::tabs(&conn).map(drop).or_else(only_damage)?;
        views::needs_you(&conn).map(drop)
    };
    read().or_else(only_damage)
}

fn only_damage(error: rusqlite::Error) -> Result<()> {
    if says_damaged(&error) {
        Err(error)
    } else {
        Ok(())
    }
}

/// A read-only connection that leaves a `-wal` as it found it.
fn reader(db: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    conn.busy_timeout(Duration::ZERO)?;
    Ok(conn)
}

fn says_damaged(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

/// Whether `error` is SQLite calling the file at `db` corrupt or not a
/// database. A later build's file is neither, whatever SQLite says: a schema
/// this SQLite cannot parse is also called corrupt.
fn is_damage(db: &Path, error: &io::Error) -> bool {
    let sqlite = error.get_ref().and_then(|e| e.downcast_ref());
    sqlite.is_some_and(says_damaged) && !is_newer(db)
}

fn is_newer(db: &Path) -> bool {
    reader(db)
        .and_then(|conn| conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)))
        .is_ok_and(|version| version > migrate::MIGRATIONS.len() as i64)
}

/// Whether the database at `db` opens, but only for reading.
pub fn read_only(db: &Path) -> bool {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .and_then(|conn| conn.is_readonly("main"))
        .unwrap_or(false)
}

fn with(db: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(db);
    name.push(suffix);
    name.into()
}

/// The local time, `YYYYMMDD-HHMMSS`.
fn now() -> String {
    jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string()
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Nothing, or `-2`, `-3` ...: what `base` needs after it to be free, under
/// any of the names SQLite uses.
fn free_suffix(base: &Path) -> io::Result<String> {
    let mut free = String::new();
    let mut n = 1;
    loop {
        let mut taken = false;
        for suffix in FILES {
            taken |= exists(&with(&with(base, &free), suffix))?;
        }
        if !taken {
            return Ok(free);
        }
        n += 1;
        free = format!("-{n}");
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Barrier;

    use super::super::Store;
    use super::*;

    struct Scratch(PathBuf);

    /// Where the damage is, and what is beside it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Damage {
        /// The database, with commits in its -wal.
        Main,
        /// Its -wal alone: without that the database opens.
        Wal,
        /// The database, with nothing beside it.
        Bare,
    }

    const DAMAGES: [Damage; 3] = [Damage::Main, Damage::Wal, Damage::Bare];

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("strate-aside-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("scratch");
            Self(dir)
        }

        fn damaged(tag: &str, damage: Damage) -> Self {
            let scratch = Self::new(&format!("{tag}-{damage:?}"));
            let db = scratch.db();
            if damage == Damage::Bare {
                fs::write(&db, "lorem ipsum").expect("file");
                return scratch;
            }
            drop(Store::open(&db).expect("store"));
            let conn = Connection::open(&db).expect("writer");
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                .expect("config");
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false)
                .expect("config");
            conn.execute_batch("INSERT INTO sessions (session_id) VALUES ('in-the-wal')")
                .expect("row");
            if damage == Damage::Wal {
                conn.execute_batch(
                    "PRAGMA writable_schema = ON;
                     UPDATE sqlite_schema SET rootpage = 999999 WHERE name = 'sessions'",
                )
                .expect("damage");
            }
            drop(conn);
            if damage == Damage::Main {
                let size = fs::metadata(&db).expect("size").len();
                fs::write(&db, vec![0xA5; size as usize]).expect("damage");
            }
            scratch
        }

        /// One whose set-aside was cut after the first file.
        fn half(tag: &str, damage: Damage) -> Self {
            let scratch = Self::damaged(tag, damage);
            assert!(scratch.cut_at(3), "the note, the -wal, then cut");
            assert!(matches!(Earlier::find(&scratch.db()), Earlier::Half(_)));
            scratch
        }

        fn db(&self) -> PathBuf {
            self.0.join("strate.db")
        }

        fn open(&self) -> std::result::Result<Opened<Store>, Box<Failed>> {
            open(&self.db(), || start(&self.db()))
        }

        /// Starts, and stops dead at the `n`th step that changes the disk:
        /// a rename, or making the new database. Whether it got that far.
        fn cut_at(&self, n: usize) -> bool {
            let (db, steps) = (self.db(), Cell::new(0));
            let step = || {
                steps.set(steps.get() + 1);
                assert_ne!(steps.get(), n, "cut");
            };
            catch_unwind(AssertUnwindSafe(|| {
                let start = || {
                    if !db.exists() {
                        step();
                    }
                    start(&db)
                };
                let opened = open_with(&db, lock_file(&db), start, |from, to| {
                    step();
                    fs::rename(from, to)
                });
                opened.expect("starts");
            }))
            .is_err()
        }

        fn write(&self, suffix: &str, text: &str) {
            fs::write(with(&self.db(), suffix), text).expect("file");
        }

        fn read(&self, suffix: &str) -> Option<Vec<u8>> {
            fs::read(with(&self.db(), suffix)).ok()
        }

        /// What SQLite keeps of the database; the -shm it makes again.
        fn set(&self, name: &str) -> [Option<Vec<u8>>; 3] {
            ["", "-wal", "-journal"].map(|suffix| self.read(&format!("{name}{suffix}")))
        }

        /// The dates damaged databases were set aside under.
        fn stamps(&self) -> BTreeSet<String> {
            fs::read_dir(&self.0)
                .expect("ls")
                .filter_map(|e| {
                    let name = e.expect("entry").file_name().into_string().expect("name");
                    let stamp = name.strip_prefix("strate.db.damaged-")?;
                    let date = |c: char| c.is_ascii_digit() || c == '-';
                    Some(
                        stamp
                            .trim_end_matches(|c| !date(c))
                            .trim_end_matches('-')
                            .into(),
                    )
                })
                .collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn start(db: &Path) -> io::Result<Store> {
        Store::open(db).map_err(io::Error::other)
    }

    fn note(stamp: &str) -> Note {
        Note {
            stamp: stamp.into(),
            reason: "lorem".into(),
            size: 0,
            modified: 0,
            earlier: None,
        }
    }

    /// The set is whole under one name, which this start tells, as does
    /// every other one until the person could read it.
    #[track_caller]
    fn assert_one_set_aside(scratch: &Scratch, original: &[Option<Vec<u8>>; 3], what: &str) {
        let noted = Note::read(&scratch.db()).expect("a note strate wrote");
        for _ in 0..2 {
            let opened = scratch.open().expect("starts");
            let aside = opened.set_aside.unwrap_or_else(|| panic!("{what}: told"));
            let stamps = scratch.stamps();
            assert_eq!(stamps.len(), 1, "{what}: {stamps:?}");
            let stamp = stamps.first().expect("one");
            assert!(noted.as_ref().is_none_or(|n| n.stamp == *stamp), "{what}");
            assert_eq!(aside.path, note(stamp).name(&scratch.db()));
            assert!(!aside.reason.is_empty());
            let kept = scratch.set(&format!(".damaged-{stamp}"));
            assert!(kept == *original, "{what}: every file, unchanged");
            assert!(opened.value.offsets().expect("a new store").is_empty());
        }
        let opened = scratch.open().expect("starts");
        opened.receipt.expect("something to tell").announced();
        assert!(!note_path(&scratch.db()).exists(), "{what}");
        let opened = scratch.open().expect("starts");
        assert_eq!((opened.set_aside, opened.unfinished), (None, None));
    }

    #[test]
    fn a_start_cut_at_any_step_is_ended_by_the_next_and_told() {
        for damage in DAMAGES {
            for n in 1.. {
                let scratch = Scratch::damaged(&format!("cut-{n}"), damage);
                let original = scratch.set("");
                let cut = scratch.cut_at(n);
                assert_one_set_aside(&scratch, &original, &format!("{damage:?}, step {n}"));
                if !cut {
                    // It ran to the end, and was stopped before it was read.
                    assert!(n > 3, "{damage:?}: a note, the database, a new one");
                    break;
                }
            }
        }
    }

    #[test]
    fn a_start_cut_while_it_puts_the_files_back_is_ended_by_the_next() {
        for n in 1..=2 {
            let scratch = Scratch::damaged(&format!("cut-back-{n}"), Damage::Main);
            let (db, original, back) = (scratch.db(), scratch.set(""), Cell::new(0));
            let cut = catch_unwind(AssertUnwindSafe(|| {
                open_with(
                    &db,
                    lock_file(&db),
                    || start(&db),
                    |from, to| {
                        if from == db {
                            return Err(io::Error::other("in use"));
                        }
                        if !to.display().to_string().contains(".damaged-") && back.get() > 0 {
                            assert_ne!(back.get(), n, "cut");
                        }
                        if from.display().to_string().contains(".damaged-") {
                            back.set(back.get() + 1);
                            assert_ne!(back.get(), n, "cut");
                        }
                        fs::rename(from, to)
                    },
                )
                .map(drop)
            }));
            assert!(cut.is_err(), "{n}");
            assert_one_set_aside(&scratch, &original, &format!("back, step {n}"));
        }
    }

    #[test]
    fn copies_that_find_a_cut_set_aside_end_it_once() {
        for damage in [Damage::Main, Damage::Wal] {
            let scratch = Scratch::damaged("cut-race", damage);
            let original = scratch.set("");
            assert!(scratch.cut_at(3));
            let ready = Barrier::new(4);
            thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        ready.wait();
                        let opened = scratch.open().expect("starts");
                        assert!(opened.set_aside.is_some());
                    });
                }
            });
            assert_one_set_aside(&scratch, &original, &format!("{damage:?}"));
        }
    }

    #[test]
    fn a_database_put_there_after_the_cut_is_not_moved() {
        let scratch = Scratch::half("restored", Damage::Main);
        let wal = scratch.stamps().first().expect("one").clone();
        fs::remove_file(scratch.db()).expect("the person");
        drop(Store::open(scratch.db()).expect("puts a backup there"));

        for _ in 0..2 {
            let opened = scratch.open().expect("starts");
            assert_eq!(opened.set_aside, None);
            let left = opened.unfinished.expect("told");
            assert!(left.contains(&format!("{wal}-wal")), "{left}");
        }
        let opened = scratch.open().expect("starts");
        opened.receipt.expect("something to tell").announced();
        assert_eq!(scratch.open().expect("starts").unfinished, None);
        assert_eq!(scratch.stamps().len(), 1);
    }

    #[test]
    fn a_wal_written_after_the_cut_stays_with_its_database() {
        let scratch = Scratch::half("new-wal", Damage::Main);
        let (main, wal) = (scratch.db(), with(&scratch.db(), "-wal"));
        fs::write(&wal, b"a newer one").expect("another program");
        let before = fs::read(&main).expect("read");
        let judged = identity(&main);
        let found = Earlier::find(&main);
        assert!(matches!(found, Earlier::Stale(..)), "{found:?}");
        assert_eq!(identity(&main), judged, "the same database, all the same");
        assert_eq!(fs::read(&main).expect("in place"), before);
        assert_eq!(fs::read(&wal).expect("in place"), b"a newer one");
    }

    #[test]
    fn what_nobody_read_yet_outlives_the_next_damage_and_its_cuts() {
        for n in 1.. {
            // The first set-aside was never read, and its new database is
            // damaged too.
            let scratch = Scratch::damaged(&format!("again-{n}"), Damage::Bare);
            let first = scratch.open().expect("starts").set_aside.expect("moved");
            scratch.write("", "dolor sit");
            let cut = scratch.cut_at(n);
            let opened = scratch.open().expect("starts");
            let second = opened.set_aside.expect("told");
            assert_eq!(fs::read(second.path).expect("kept"), b"dolor sit");
            let earlier = opened.unfinished.expect("told");
            let first = first.path.display().to_string();
            assert!(earlier.contains(&first), "step {n}: {earlier}");
            if !cut {
                break;
            }
        }
    }

    #[test]
    fn a_note_that_makes_no_sense_moves_nothing_and_stops_nothing() {
        let path = r#"{"stamp":"../../x","reason":"","size":0,"modified":0,"earlier":null}"#;
        let empty = path.replace("../../x", "");
        for text in ["", "lorem", "{}", "[1]", path, &empty] {
            let scratch = Scratch::new("nonsense");
            drop(Store::open(scratch.db()).expect("store"));
            scratch.write(".setting-aside", text);
            for _ in 0..2 {
                let opened = scratch.open().expect("starts");
                assert_eq!(opened.set_aside, None);
                let told = opened.unfinished.expect("told");
                let note = note_path(&scratch.db()).display().to_string();
                assert!(told.contains(&note), "{told}");
                assert!(opened.receipt.is_none());
            }
            assert_eq!(
                scratch.read(".setting-aside").as_deref(),
                Some(text.as_bytes())
            );
            assert_eq!(scratch.stamps().len(), 0);

            // Damage is SQLite's word, whatever the note is.
            scratch.write("", "dolor sit");
            scratch.write("-wal", "");
            let opened = scratch.open().expect("starts");
            let aside = opened.set_aside.expect("moved");
            assert_eq!(fs::read(aside.path).expect("kept"), b"dolor sit");
            let told = opened.unfinished.expect("told");
            assert!(told.contains(".setting-aside.unreadable"), "{told}");
            let kept = scratch.read(".setting-aside.unreadable");
            assert_eq!(kept.as_deref(), Some(text.as_bytes()));
        }
    }

    #[test]
    fn a_folder_for_a_note_stops_nothing() {
        let scratch = Scratch::damaged("folder", Damage::Bare);
        fs::create_dir(note_path(&scratch.db())).expect("folder");
        let opened = scratch.open().expect("starts");
        assert!(opened.set_aside.is_some() && opened.unfinished.is_some());
    }

    #[test]
    fn a_receipt_drops_its_own_note_only_and_never_beside_a_copy_at_it() {
        let scratch = Scratch::damaged("receipt", Damage::Bare);
        let receipt = || {
            let opened = scratch.open().expect("starts");
            opened.receipt.expect("something to tell")
        };
        let (busy, old) = (receipt(), receipt());
        let lock = lock_file(&scratch.db()).expect("lock file");
        lock.try_lock().expect("another copy, alone with it");
        busy.announced();
        assert!(note_path(&scratch.db()).exists());
        lock.unlock().expect("unlock");

        let newer = note("20261223-101010");
        newer
            .write(&scratch.db(), |a, b| fs::rename(a, b))
            .expect("another copy's");
        old.announced();
        assert_eq!(Note::read(&scratch.db()), Ok(Some(newer)));
    }

    #[test]
    fn a_taken_name_gets_a_number_and_is_never_written_over() {
        let scratch = Scratch::new("names");
        // The first name is taken, the second only by a -wal.
        let first = scratch.0.join("strate.db.damaged-20261223-101010");
        fs::write(&first, "earlier").expect("file");
        fs::write(with(&first, "-2-wal"), "earlier wal").expect("file");
        assert_eq!(free_suffix(&first).expect("free"), "-3");

        for suffix in FILES {
            scratch.write(suffix, "old");
        }
        let error = note("20261223-101010-2")
            .move_files(&scratch.db(), |a, b| fs::rename(a, b))
            .expect_err("there already");
        assert!(error.to_string().contains("-2-wal"), "{error}");
        assert_eq!(scratch.read("-wal").as_deref(), Some(&b"old"[..]));
        assert_eq!(fs::read(first).expect("kept"), b"earlier");
    }

    #[test]
    fn a_failed_move_puts_every_file_back_then_drops_the_note() {
        for stuck in ["-wal", "-shm", ""] {
            let scratch = Scratch::damaged(&format!("back{stuck}"), Damage::Main);
            let (db, original) = (scratch.db(), scratch.set(""));
            let failed = open_with(
                &db,
                lock_file(&db),
                || start(&db),
                |from, to| {
                    if from == with(&db, stuck) {
                        return Err(io::Error::other("in use"));
                    }
                    fs::rename(from, to)
                },
            )
            .err()
            .expect("one file is stuck");
            let error = failed.error.to_string();
            assert!(error.contains("left where it is: in use"), "{error}");
            assert!(scratch.set("") == original);
            assert!(!note_path(&db).exists());
            assert_eq!(scratch.stamps().len(), 0);
        }
    }

    #[test]
    fn a_file_that_cannot_go_back_is_named_and_the_next_start_goes_on() {
        let scratch = Scratch::damaged("stuck", Damage::Main);
        let (db, original) = (scratch.db(), scratch.set(""));
        let failed = open_with(
            &db,
            lock_file(&db),
            || start(&db),
            |from, to| {
                if from == db
                    || from.display().to_string().ends_with("-wal") && to == with(&db, "-wal")
                {
                    return Err(io::Error::other("in use"));
                }
                fs::rename(from, to)
            },
        )
        .err()
        .expect("stuck");
        let kept = with(
            &db,
            &format!(".damaged-{}-wal", scratch.stamps().first().expect("one")),
        );
        let error = failed.error.to_string();
        assert!(error.contains(&kept.display().to_string()), "{error}");
        assert!(error.contains("in use"), "{error}");
        assert_one_set_aside(&scratch, &original, "stuck");
    }

    #[test]
    fn a_note_that_cannot_be_written_moves_nothing() {
        let scratch = Scratch::damaged("full", Damage::Main);
        let (db, original) = (scratch.db(), scratch.set(""));
        let failed = open_with(
            &db,
            lock_file(&db),
            || start(&db),
            |_, to| {
                assert_eq!(to, note_path(&db));
                Err(io::Error::other("lorem"))
            },
        )
        .err()
        .expect("no note");
        assert!(failed.error.to_string().contains("could not write"));
        assert!(scratch.set("") == original);
        assert!(!with(&note_path(&db), ".new").exists());
    }

    /// A file system without locks: flock fails on such a handle.
    #[cfg(target_os = "linux")]
    fn no_locks(db: &Path) -> io::Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        const O_PATH: i32 = 0o10_000_000;
        lock_file(db)?;
        let lock = File::options()
            .read(true)
            .custom_flags(O_PATH)
            .open(with(db, ".lock"));
        assert!(matches!(
            lock.as_ref().map(File::try_lock_shared),
            Ok(Err(TryLockError::Error(_)))
        ));
        lock
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_locks_a_damaged_file_is_said_to_be_that_and_stays() {
        let scratch = Scratch::damaged("no-locks", Damage::Main);
        let (db, original) = (scratch.db(), scratch.set(""));
        let start = || start(&db);
        let failed = open_with(&db, no_locks(&db), start, |_, _| panic!("moved"))
            .err()
            .expect("no store");
        let error = failed.error.to_string();
        assert!(error.contains("it is damaged ("), "{error}");
        assert!(error.contains("only when it can lock it"), "{error}");
        assert!(scratch.set("") == original);

        let scratch = Scratch::new("no-locks");
        let db = scratch.db();
        let start = || self::start(&db);
        open_with(&db, no_locks(&db), start, |_, _| panic!("moved")).expect("a healthy one runs");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_locks_a_cut_set_aside_is_said_and_stays() {
        let scratch = Scratch::half("no-locks-half", Damage::Wal);
        let db = scratch.db();
        let failed = open_with(&db, no_locks(&db), || start(&db), |_, _| panic!("moved"))
            .err()
            .expect("not without the -wal");
        let error = failed.error.to_string();
        assert!(error.contains("only part of it was moved"), "{error}");
        assert!(error.contains("-wal"), "{error}");
        assert!(matches!(Earlier::find(&db), Earlier::Half(_)));
    }
}
