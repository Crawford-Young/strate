//! `store::startup` on real files, one per answer SQLite can give: only a
//! database it calls corrupt, or not a database, is ever moved, and then
//! whole.

use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::config::DbConfig;
use strate_core::engine::{Config, Engine};
use strate_core::store::Store;
use strate_core::store::startup::{self, Failed, Opened};

/// A fresh directory under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "strate-startup-{}-{}-{tag}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch");
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("strate.db")
    }

    /// The names here, sorted, but for the lock file.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .expect("ls")
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .filter(|n| n != "strate.db.lock")
            .collect();
        names.sort();
        names
    }

    fn set_aside(&self) -> Vec<String> {
        let mut names = self.names();
        names.retain(|n| n.contains(".damaged-"));
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn with(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Opens as the app does, with the engine's own error shape.
fn open(db: &Path) -> Result<Opened<Store>, Box<Failed>> {
    startup::open(db, || Store::open(db).map_err(io::Error::other))
}

/// A store with enough rows for its tables to span pages, checkpointed and
/// closed.
fn filled(db: &Path) {
    drop(Store::open(db).expect("store"));
    let conn = Connection::open(db).expect("writer");
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO offsets (path, byte_offset, volume, file_index)
         SELECT 'lorem-' || i, i, 1, '2' FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO sessions (session_id) SELECT 'lorem-' || i FROM n;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .expect("rows");
}

fn count(db: &Path, table: &str) -> i64 {
    Connection::open(db)
        .expect("reader")
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .expect("count")
}

/// Overwrites every page `table` uses, its root included.
fn damage_table(db: &Path, table: &str) {
    let conn = Connection::open(db).expect("db");
    let size: u64 = conn
        .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
        .expect("page size") as u64;
    let root: i64 = conn
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
            [table],
            |r| r.get(0),
        )
        .expect("root");
    drop(conn);
    let mut bytes = fs::read(db).expect("read");
    let at = ((root as u64 - 1) * size) as usize;
    bytes[at..at + size as usize].fill(0xA5);
    fs::write(db, bytes).expect("damage");
}

/// `db` is set aside whole and a new, empty store runs in its place.
#[track_caller]
fn assert_set_aside(scratch: &Scratch, original: &[u8]) -> PathBuf {
    let db = scratch.db();
    let opened = open(&db).expect("starts with a new store");
    let aside = opened.set_aside.as_ref().expect("the old file is named");
    assert_eq!(
        fs::read(&aside.path).expect("kept"),
        original,
        "the kept file is the original, byte for byte"
    );
    assert_eq!(aside.path.parent(), db.parent(), "beside the database");
    let name = aside.path.file_name().and_then(|n| n.to_str()).unwrap();
    let stamp = name.strip_prefix("strate.db.damaged-").expect("dated");
    assert!(
        stamp.len() == 15
            && stamp.bytes().enumerate().all(|(i, b)| if i == 8 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }),
        "YYYYMMDD-HHMMSS, got {stamp}"
    );
    assert!(!aside.reason.is_empty());
    assert!(opened.value.offsets().expect("a working store").is_empty());
    aside.path.clone()
}

/// Startup fails, and `db` is what it was, where it was.
#[track_caller]
fn assert_left_alone(scratch: &Scratch, original: &[u8]) -> Box<Failed> {
    let failed = open(&scratch.db()).err().expect("no store");
    assert_eq!(failed.set_aside, None);
    assert_eq!(scratch.set_aside(), Vec::<String>::new());
    assert_eq!(fs::read(scratch.db()).expect("in place"), original);
    failed
}

#[test]
fn a_new_database_is_created_and_a_healthy_one_is_kept() {
    let scratch = Scratch::new("healthy");
    drop(open(&scratch.db()).expect("new"));
    filled(&scratch.db());
    let opened = open(&scratch.db()).expect("healthy");
    assert_eq!(opened.set_aside, None);
    assert_eq!(opened.value.offsets().expect("offsets").len(), 2000);
    drop(opened);
    assert_eq!(scratch.names(), ["strate.db"]);
}

#[test]
fn commits_still_in_the_wal_of_a_killed_run_are_kept() {
    let scratch = Scratch::new("hot-wal");
    let db = scratch.db();
    filled(&db);
    leave_in_wal(
        &db,
        "INSERT INTO sessions (session_id) VALUES ('in-the-wal')",
    );
    let opened = open(&db).expect("healthy");
    assert_eq!(opened.set_aside, None);
    drop(opened);
    assert_eq!(count(&db, "sessions"), 2001);
    assert_eq!(scratch.names(), ["strate.db"], "and checkpointed on close");
}

/// Commits `sql` and closes as a killed run does: the -wal stays behind.
fn leave_in_wal(db: &Path, sql: &str) {
    let conn = Connection::open(db).expect("writer");
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .expect("config");
    conn.execute_batch(sql).expect("row");
    drop(conn);
    assert!(fs::metadata(with(db, "-wal")).expect("-wal").len() > 0);
}

#[test]
fn random_bytes_are_set_aside() {
    let scratch = Scratch::new("random");
    let mut x = 0x2545_F491_4F6C_DD1D_u64;
    let bytes: Vec<u8> = std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    })
    .take(50_000)
    .collect();
    fs::write(scratch.db(), &bytes).expect("write");
    assert_set_aside(&scratch, &bytes);
}

#[test]
fn a_file_too_short_to_be_a_database_is_set_aside() {
    let scratch = Scratch::new("short");
    fs::write(scratch.db(), b"lorem ipsum").expect("write");
    assert_set_aside(&scratch, b"lorem ipsum");
}

#[test]
fn a_truncated_file_is_set_aside() {
    let scratch = Scratch::new("truncated");
    filled(&scratch.db());
    let whole = fs::read(scratch.db()).expect("read");
    let half = &whole[..whole.len() / 2];
    fs::write(scratch.db(), half).expect("truncate");
    assert_set_aside(&scratch, half);
}

#[test]
fn a_damaged_page_the_engine_reads_first_is_set_aside() {
    let scratch = Scratch::new("page-offsets");
    filled(&scratch.db());
    damage_table(&scratch.db(), "offsets");
    let bytes = fs::read(scratch.db()).expect("read");
    assert_set_aside(&scratch, &bytes);
}

#[test]
fn a_damaged_page_the_window_reads_first_is_set_aside() {
    for table in ["sessions", "agents", "registry"] {
        let scratch = Scratch::new(table);
        filled(&scratch.db());
        damage_table(&scratch.db(), table);
        let bytes = fs::read(scratch.db()).expect("read");
        assert_set_aside(&scratch, &bytes);
    }
}

#[test]
fn a_damaged_file_takes_its_wal_and_shm_along() {
    let scratch = Scratch::new("wal");
    let db = scratch.db();
    filled(&db);
    leave_in_wal(
        &db,
        "INSERT INTO sessions (session_id) VALUES ('in-the-wal')",
    );
    let mut main = fs::read(&db).expect("read");
    main.fill(0xA5);
    fs::write(&db, &main).expect("damage");
    let wal = fs::read(with(&db, "-wal")).expect("read");

    let aside = assert_set_aside(&scratch, &main);
    assert_eq!(fs::read(with(&aside, "-wal")).expect("moved"), wal);
    assert!(with(&aside, "-shm").exists(), "-shm moved too");
    assert_eq!(scratch.set_aside().len(), 3);
}

#[test]
fn the_engine_starts_on_a_new_store_when_a_migration_finds_the_damage() {
    let scratch = Scratch::new("engine");
    let db = scratch.db();
    filled(&db);
    // Only the open's own write reads meta: the damage surfaces from inside
    // Engine::start, past every read of the check.
    damage_table(&db, "meta");
    let bytes = fs::read(&db).expect("read");
    let opened = startup::open(&db, || {
        Engine::start(Config::new(scratch.0.join("home"), db.clone()), || {})
    })
    .expect("starts");
    let aside = opened.set_aside.expect("set aside");
    assert_eq!(fs::read(aside.path).expect("kept"), bytes);
    opened.value.stop();
}

#[test]
fn a_wal_whose_database_is_empty_is_not_thrown_away() {
    let scratch = Scratch::new("lone-wal");
    let db = scratch.db();
    filled(&db);
    leave_in_wal(
        &db,
        "INSERT INTO sessions (session_id) VALUES ('in-the-wal')",
    );
    let wal = fs::read(with(&db, "-wal")).expect("read");
    fs::write(&db, b"").expect("empty");
    let failed = assert_left_alone(&scratch, b"");
    assert!(failed.error.to_string().contains("-wal"), "{failed:?}");
    assert_eq!(fs::read(with(&db, "-wal")).expect("kept"), wal);
}

#[test]
fn a_locked_database_is_left_alone() {
    let scratch = Scratch::new("busy");
    filled(&scratch.db());
    let holder = Connection::open(scratch.db()).expect("other program");
    holder.execute_batch("BEGIN IMMEDIATE").expect("lock");
    let failed = open(&scratch.db()).err().expect("no store");
    assert!(failed.error.to_string().contains("locked"), "{failed:?}");
    assert_eq!(failed.set_aside, None);
    assert_eq!(scratch.set_aside(), Vec::<String>::new());
    holder.execute_batch("ROLLBACK").expect("unlock");
    drop(holder);
    assert_eq!(count(&scratch.db(), "offsets"), 2000);
}

#[test]
fn a_read_only_database_is_left_alone_and_told() {
    let scratch = Scratch::new("read-only");
    let db = scratch.db();
    filled(&db);
    assert!(!startup::read_only(&db));
    let writable = fs::metadata(&db).expect("meta").permissions();
    let mut locked = writable.clone();
    locked.set_readonly(true);
    fs::set_permissions(&db, locked).expect("chmod");
    // Root writes whatever the mode says, so there is nothing to see then.
    if fs::OpenOptions::new().append(true).open(&db).is_err() {
        let bytes = fs::read(&db).expect("read");
        assert!(startup::read_only(&db));
        // Reading still works, so either answer is fine; moving is not.
        let set_aside = match open(&db) {
            Ok(opened) => opened.set_aside,
            Err(failed) => failed.set_aside,
        };
        assert_eq!(set_aside, None);
        assert_eq!(scratch.set_aside(), Vec::<String>::new());
        assert_eq!(fs::read(&db).expect("in place"), bytes);
    }
    fs::set_permissions(&db, writable).expect("chmod back");
}

#[test]
fn a_folder_in_its_place_is_left_alone() {
    let scratch = Scratch::new("folder");
    fs::create_dir(scratch.db()).expect("folder");
    fs::write(scratch.db().join("lorem"), "ipsum").expect("file");
    let failed = open(&scratch.db()).err().expect("no store");
    assert_eq!(failed.set_aside, None);
    assert_eq!(scratch.names(), ["strate.db"]);
    assert_eq!(
        fs::read(scratch.db().join("lorem")).expect("kept"),
        b"ipsum"
    );
}

#[test]
fn a_newer_schema_is_left_alone() {
    let scratch = Scratch::new("newer");
    filled(&scratch.db());
    Connection::open(scratch.db())
        .and_then(|c| c.pragma_update(None, "user_version", 999))
        .expect("bump");
    let bytes = fs::read(scratch.db()).expect("read");
    let failed = assert_left_alone(&scratch, &bytes);
    assert!(failed.error.to_string().contains("newer"), "{failed:?}");
}

#[test]
fn a_newer_schema_this_sqlite_cannot_parse_is_left_alone() {
    // SQLite calls a schema it cannot parse corrupt, which is also what a
    // later build's newer syntax would get.
    let scratch = Scratch::new("newer-syntax");
    filled(&scratch.db());
    Connection::open(scratch.db())
        .and_then(|c| {
            c.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false)?;
            c.execute_batch(
                "PRAGMA writable_schema = ON;
                 UPDATE sqlite_schema SET sql = 'CREATE TABLE sessions LOREM IPSUM'
                 WHERE name = 'sessions';
                 PRAGMA user_version = 999;",
            )
        })
        .expect("bump");
    let bytes = fs::read(scratch.db()).expect("read");
    let failed = assert_left_alone(&scratch, &bytes);
    assert!(failed.error.to_string().contains("malformed"), "{failed:?}");
}

#[test]
fn a_damaged_file_another_copy_has_open_is_left_alone() {
    let scratch = Scratch::new("in-use");
    let db = scratch.db();
    let running = open(&db).expect("the running copy");
    // Its database goes bad under it, past the first reads of the check, with
    // nothing left in the -wal to hide it.
    Connection::open(&db)
        .and_then(|c| c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())))
        .expect("checkpoint");
    damage_table(&db, "meta");
    let damaged = fs::read(&db).expect("read");
    let mut judged = 0;
    let failed = startup::open(&db, || -> io::Result<()> {
        judged += 1;
        Store::open(&db).map(drop).map_err(io::Error::other)
    })
    .expect_err("no store");
    assert_eq!(failed.set_aside, None);
    assert_eq!(scratch.set_aside(), Vec::<String>::new());
    assert_eq!(fs::read(&db).expect("in place"), damaged);
    assert!(
        failed
            .error
            .to_string()
            .contains("another copy of strate has it open; close that copy"),
        "{failed:?}"
    );
    // Judging holds the file shared: two copies that kept at it would each
    // keep the other from ever being alone with it (#272).
    assert_eq!(judged, 1, "the same file is judged once");
    drop(running);
}

#[test]
fn copies_starting_at_once_set_the_damaged_file_aside_once() {
    const COPIES: usize = 6;
    for round in 0..15 {
        let scratch = Scratch::new("race");
        let db = scratch.db();
        let damaged = vec![0xA5; 20_000];
        fs::write(&db, &damaged).expect("damage");
        let ready = Barrier::new(COPIES);
        let told: Vec<_> = thread::scope(|s| {
            let copies: Vec<_> = (0..COPIES)
                .map(|i| {
                    let (db, ready) = (&db, &ready);
                    s.spawn(move || {
                        ready.wait();
                        let opened = open(db).expect("every copy starts");
                        // What this copy stores must outlive every other start.
                        Connection::open(db)
                            .and_then(|c| {
                                c.execute(
                                    "INSERT INTO sessions (session_id) VALUES (?1)",
                                    [format!("copy-{i}")],
                                )
                            })
                            .expect("store");
                        // Odd copies quit at once: a later one then finds no
                        // claim held, only the healthy new file.
                        let told = opened.set_aside.map(|aside| aside.path);
                        if let Some(receipt) = opened.receipt {
                            receipt.announced();
                        }
                        if i % 2 == 0 {
                            thread::sleep(Duration::from_millis(80));
                        }
                        told
                    })
                })
                .collect();
            copies
                .into_iter()
                .filter_map(|c| c.join().expect("copy"))
                .collect()
        });
        let names = scratch.set_aside();
        assert_eq!(names.len(), 1, "round {round}: {names:?}");
        assert!(!told.is_empty(), "round {round}: a copy tells it");
        assert!(told.iter().all(|p| *p == scratch.0.join(&names[0])));
        assert_eq!(fs::read(scratch.0.join(&names[0])).expect("kept"), damaged);
        assert_eq!(count(&db, "sessions"), COPIES as i64, "round {round}");
    }
}

#[test]
fn two_copies_slow_to_judge_a_damaged_file_both_start() {
    let scratch = Scratch::new("slow");
    let db = scratch.db();
    filled(&db);
    damage_table(&db, "meta");
    let bytes = fs::read(&db).expect("read");
    let ready = Barrier::new(2);
    thread::scope(|s| {
        // Never in step, so one is always judging when the other wants the file.
        for ms in [400, 650] {
            let (db, ready) = (&db, &ready);
            s.spawn(move || {
                ready.wait();
                let opened = startup::open(db, || {
                    thread::sleep(Duration::from_millis(ms));
                    Store::open(db).map_err(io::Error::other)
                });
                opened.expect("starts");
            });
        }
    });
    let mut names = scratch.set_aside();
    names.retain(|n| !n.ends_with("-wal") && !n.ends_with("-shm"));
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(fs::read(scratch.0.join(&names[0])).expect("kept"), bytes);
}

#[test]
fn a_copy_that_set_the_file_aside_still_holds_the_database() {
    let scratch = Scratch::new("claim");
    fs::write(scratch.db(), b"lorem ipsum").expect("write");
    let opened = open(&scratch.db()).expect("starts");
    assert!(opened.set_aside.is_some());
    let other = File::open(with(&scratch.db(), ".lock")).expect("lock file");
    assert!(
        matches!(other.try_lock(), Err(TryLockError::WouldBlock)),
        "no other copy may move the new file"
    );
    drop(opened);
    other.try_lock().expect("free once this copy ends");
}

#[test]
fn the_lock_file_is_open_for_reading_too() {
    // NFS gives a shared lock only on a file open for reading.
    let scratch = Scratch::new("lock-mode");
    let opened = open(&scratch.db()).expect("starts");
    let mut claim = opened.claim.expect("claim");
    assert_eq!(claim.read(&mut [0; 1]).expect("readable"), 0);
}

#[test]
fn a_failed_open_leaves_the_wal_unmerged() {
    let scratch = Scratch::new("unmerged");
    let db = scratch.db();
    filled(&db);
    // Found by the store's own open, which is then the last to close.
    damage_table(&db, "meta");
    leave_in_wal(
        &db,
        "INSERT INTO sessions (session_id) VALUES ('in-the-wal')",
    );
    let (main, wal) = (
        fs::read(&db).expect("read"),
        fs::read(with(&db, "-wal")).expect("read"),
    );
    assert!(Store::open(&db).is_err());
    assert_eq!(fs::read(&db).expect("in place"), main);
    assert_eq!(fs::read(with(&db, "-wal")).expect("in place"), wal);
}

/// Damage past the store's own open, all of it in a `-wal` long enough for
/// SQLite to merge by itself at the first commit, which the changed zone
/// makes the open do. The database file alone is still whole.
#[test]
fn damage_only_in_the_wal_never_reaches_the_kept_file() {
    let scratch = Scratch::new("wal-only");
    let db = scratch.db();
    filled(&db);
    leave_in_wal(
        &db,
        "PRAGMA wal_autocheckpoint = 0;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO offsets (path, byte_offset, volume, file_index)
         SELECT hex(zeroblob(2000)) || i, i, 1, '2' FROM n;
         UPDATE meta SET value = 'Pacific/Kiritimati' WHERE key = 'tz';
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET rootpage =
           (SELECT rootpage FROM sqlite_schema WHERE name = 'edges_child')
         WHERE name = 'cloud_roster';",
    );
    let main = fs::read(&db).expect("read");
    let wal = fs::read(with(&db, "-wal")).expect("read");

    let opened = startup::open(&db, || {
        Engine::start(Config::new(scratch.0.join("home"), db.clone()), || {})
    })
    .expect("starts with a new store");
    opened.value.stop();
    let aside = opened.set_aside.expect("the engine found the damage").path;
    assert!(fs::read(&aside).expect("kept") == main, "as it was");
    let kept = fs::read(with(&aside, "-wal")).expect("kept");
    assert!(kept.starts_with(&wal), "nothing lost from the -wal");
}

#[test]
fn a_running_engine_merges_its_wal_when_it_stops() {
    let scratch = Scratch::new("merged");
    let db = scratch.db();
    Engine::start(Config::new(scratch.0.join("home"), db), || {})
        .expect("starts")
        .stop();
    let names = scratch.names();
    assert!(!names.iter().any(|n| n.ends_with("-wal")), "{names:?}");
}

#[test]
fn a_journal_goes_along_too() {
    let scratch = Scratch::new("journal");
    let db = scratch.db();
    fs::write(&db, b"lorem ipsum").expect("write");
    // One SQLite is done with, so it leaves it there.
    let journal = [0; 512];
    fs::write(with(&db, "-journal"), journal).expect("write");
    let aside = assert_set_aside(&scratch, b"lorem ipsum");
    assert_eq!(fs::read(with(&aside, "-journal")).expect("moved"), journal);
    assert!(!with(&db, "-journal").exists());
}

#[test]
fn a_journal_whose_database_is_empty_or_gone_is_not_thrown_away() {
    for gone in [false, true] {
        let scratch = Scratch::new("lone-journal");
        let db = scratch.db();
        if !gone {
            fs::write(&db, b"").expect("empty");
        }
        fs::write(with(&db, "-journal"), b"lorem ipsum").expect("journal");
        let failed = open(&db).err().expect("no store");
        assert!(failed.error.to_string().contains("-journal"), "{failed:?}");
        assert_eq!(
            fs::read(with(&db, "-journal")).expect("kept"),
            b"lorem ipsum"
        );
        assert_eq!(scratch.set_aside(), Vec::<String>::new());
    }
}

/// A rollback journal's first 28 bytes, for a database that had `pages`.
fn journal(magic: &[u8; 8], pages: u32) -> Vec<u8> {
    let mut bytes = magic.to_vec();
    for field in [0, 7, pages, 512, 4096] {
        bytes.extend(u32::to_be_bytes(field));
    }
    bytes.resize(512, 0);
    bytes
}

#[test]
fn a_first_start_killed_while_it_made_the_database_goes_on() {
    // SQLite's journal for making a database: it had no pages before, so
    // there is nothing in it to lose. The magic is written last.
    const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    for magic in [MAGIC, [0; 8]] {
        let scratch = Scratch::new("first-journal");
        fs::write(scratch.db(), b"").expect("empty");
        fs::write(with(&scratch.db(), "-journal"), journal(&magic, 0)).expect("journal");
        assert_eq!(open(&scratch.db()).expect("starts").set_aside, None);

        let scratch = Scratch::new("old-journal");
        fs::write(scratch.db(), b"").expect("empty");
        fs::write(with(&scratch.db(), "-journal"), journal(&magic, 3)).expect("journal");
        assert_left_alone(&scratch, b"");
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_no_file_keeps_the_wal_beside_its_target() {
    let scratch = Scratch::new("dangling");
    let real = scratch.0.join("real.db");
    std::os::unix::fs::symlink("hop.db", scratch.db()).expect("link");
    std::os::unix::fs::symlink(&real, scratch.0.join("hop.db")).expect("link");
    fs::write(with(&real, "-wal"), b"lorem ipsum").expect("wal");
    let failed = open(&scratch.db()).err().expect("no store");
    assert!(
        failed.error.to_string().contains("real.db-wal"),
        "{failed:?}"
    );
    assert_eq!(fs::read(with(&real, "-wal")).expect("kept"), b"lorem ipsum");
    assert!(!real.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_database_is_set_aside_where_the_file_is() {
    let scratch = Scratch::new("link");
    let real = scratch.0.join("real.db");
    fs::write(&real, b"lorem ipsum").expect("write");
    std::os::unix::fs::symlink(&real, scratch.db()).expect("link");
    let opened = open(&scratch.db()).expect("starts");
    let aside = opened.set_aside.expect("set aside");
    assert!(
        aside
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("real.db.damaged-"))
    );
    assert_eq!(fs::read(aside.path).expect("kept"), b"lorem ipsum");
    assert!(real.exists(), "the new store is where the link points");
}
