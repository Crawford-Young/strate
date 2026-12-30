//! Starting the engine so that a failure is a notice in the window, not a
//! panic before there is one (#272).

use std::fmt::Display;
use std::fs::File;
use std::io;
use std::path::Path;

use strate_core::engine::{Engine, HooksFailed};
use strate_core::store::startup::{self, SetAside};

use crate::commands::Reader;
use crate::config::{HOOK_PORT, Settings};
use crate::notices::{Notice, Notices};

/// What runs once the store is open. `claim` is this copy's hold on the
/// database: it is kept until exit.
pub struct Started {
    pub engine: Engine,
    pub reader: Reader,
    pub claim: Option<File>,
}

/// Starts the engine on the store at `db`. A database SQLite calls damaged
/// is set aside for a new one, and a hook port that can't be listened on turns
/// hooks off: both are notices. So is any other failure, and then nothing runs.
/// A port that is only taken is the engine's to retry and to tell of
/// ([`crate::trouble`]).
pub fn start(
    db: &Path,
    settings: &Settings,
    notices: &Notices,
    on_change: impl Fn() + Clone + Send + 'static,
) -> Option<Started> {
    let mut hooks_off = None;
    let opened = startup::open(db, || {
        let run = |settings: Settings| {
            Engine::start(settings.engine(db.to_path_buf()), on_change.clone())
        };
        hooks_off = None;
        let engine = match run(settings.clone()) {
            Err(e) if e.get_ref().is_some_and(|e| e.is::<HooksFailed>()) => {
                hooks_off = Some(e.to_string());
                run(Settings {
                    hooks: None,
                    ..settings.clone()
                })?
            }
            engine => engine?,
        };
        Ok((engine, Reader::open(db).map_err(io::Error::other)?))
    });
    let (opened, set_aside, unfinished, receipt) = match opened {
        Ok(o) => (Ok((o.value, o.claim)), o.set_aside, o.unfinished, o.receipt),
        Err(f) => (Err(f.error), f.set_aside, f.unfinished, f.receipt),
    };
    if let Some(SetAside { path, reason }) = set_aside {
        notices.set(Notice {
            id: "database",
            title: "The database was damaged, so strate began a new one.".into(),
            place: Some(format!(
                "The old file is kept, unchanged: {}",
                path.display()
            )),
            detail: format!(
                "The new one holds what Claude Code's own files still have. SQLite says: {reason}"
            ),
        });
    }
    if let Some(detail) = unfinished {
        notices.set(Notice {
            id: "set-aside",
            title: "An earlier start of strate left a damaged database behind.".into(),
            place: None,
            detail,
        });
    }
    if let Some(receipt) = receipt {
        // Killed before that, the next start says it again.
        notices.once_read(|| receipt.announced());
    }
    let taken = hooks_off.zip(settings.hooks.as_ref()).map(|(error, hooks)| {
        format!(
            "strate could not listen on 127.0.0.1:{}: {error}. If another program has the port, \
             close it or set {HOOK_PORT} to another one, then start strate again.",
            hooks.port
        )
    });
    let unusable = settings
        .hooks_error
        .as_ref()
        .map(|error| format!("{error}. Put that right, then start strate again."));
    if let Some(detail) = taken.or(unusable) {
        notices.set(Notice {
            id: "hooks",
            title: "Hooks are off.".into(),
            place: None,
            detail,
        });
    }
    let ((engine, reader), claim) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let place = format!("The database: {}", db.display());
            failed(notices, Some(place), error);
            return None;
        }
    };
    if startup::read_only(db) {
        notices.set(Notice {
            id: "read-only",
            title: "strate can't write its database, so nothing new is kept.".into(),
            place: Some(format!("The database: {}", db.display())),
            detail: "The file is read-only.".into(),
        });
    }
    Some(Started {
        engine,
        reader,
        claim,
    })
}

/// The notice that nothing runs, and why.
pub fn failed(notices: &Notices, place: Option<String>, why: impl Display) {
    notices.set(Notice {
        id: "startup",
        title: "strate could not start, so the window stays empty.".into(),
        place,
        detail: format!("{why}. Put that right, then start strate again."),
    });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;

    use strate_core::hooks::HookOptions;
    use strate_core::store::Store;
    use strate_core::store::views;

    use super::*;
    use crate::config::ClaudeSearch;
    use crate::trouble;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("strate-start-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("scratch");
            Self(dir)
        }

        fn db(&self) -> PathBuf {
            self.0.join("strate.db")
        }

        fn settings(&self, hooks: Option<HookOptions>) -> Settings {
            Settings {
                root: self.0.join("home"),
                claude: ClaudeSearch::default(),
                gh: None,
                hooks,
                hooks_error: None,
                cloud: None,
            }
        }

        fn start(&self, hooks: Option<HookOptions>) -> (Option<Started>, Vec<Notice>) {
            self.start_with(&self.settings(hooks))
        }

        /// As [`Scratch::start`], with what the engine can't do after what
        /// startup said, as the window has them.
        fn start_and_merge(&self, port: u16) -> (Option<Started>, Vec<Notice>) {
            let (started, mut list) = self.start(Some(HookOptions {
                port,
                ..HookOptions::default()
            }));
            let health = started.as_ref().expect("runs").engine.progress().health();
            list.extend(trouble::notices(&health, &list, None));
            (started, list)
        }

        /// Ends before the window read the notices.
        fn start_with(&self, settings: &Settings) -> (Option<Started>, Vec<Notice>) {
            let notices = Notices::new(|| {});
            let started = start(&self.db(), settings, &notices, || {});
            (started, notices.list())
        }

        /// Runs as [`Scratch::start`], but until the window read them.
        fn start_and_read(&self) -> Vec<Notice> {
            let notices = Notices::new(|| {});
            let started = start(&self.db(), &self.settings(None), &notices, || {});
            let read = notices.read();
            assert_runs(started);
            read
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[track_caller]
    fn assert_runs(started: Option<Started>) {
        let started = started.expect("runs");
        assert_eq!(started.reader.read(views::tabs), Ok(vec![]));
        started.engine.stop();
    }

    #[test]
    fn a_healthy_start_has_nothing_to_say() {
        let scratch = Scratch::new("healthy");
        let (started, notices) = scratch.start(None);
        assert_runs(started);
        assert_eq!(notices, []);
    }

    #[test]
    fn a_damaged_database_is_replaced_and_the_notice_names_the_old_file() {
        let scratch = Scratch::new("damaged");
        fs::write(scratch.db(), b"lorem ipsum").expect("write");
        let (started, notices) = scratch.start(None);
        assert_runs(started);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].id, "database");
        let kept = fs::read_dir(&scratch.0)
            .expect("ls")
            .map(|e| e.expect("entry").path())
            .find(|p| p.display().to_string().contains(".damaged-"))
            .expect("kept");
        assert!(kept.is_absolute());
        let place = notices[0].place.as_deref().expect("where it is");
        assert!(place.ends_with(&kept.display().to_string()), "{place}");
        assert_eq!(fs::read(kept).expect("read"), b"lorem ipsum");
    }

    #[test]
    fn a_set_aside_is_told_until_the_window_read_it() {
        let scratch = Scratch::new("unread");
        fs::write(scratch.db(), b"lorem ipsum").expect("write");
        let (started, first) = scratch.start(None);
        assert_runs(started);
        assert_eq!(scratch.start_and_read(), first);
        assert_eq!(scratch.start_and_read(), []);
    }

    #[test]
    fn a_note_that_makes_no_sense_is_told_and_strate_runs() {
        let scratch = Scratch::new("nonsense");
        fs::write(scratch.0.join("strate.db.setting-aside"), "lorem").expect("write");
        let notices = scratch.start_and_read();
        let ids: Vec<_> = notices.iter().map(|n| n.id).collect();
        assert_eq!(ids, ["set-aside"]);
        assert!(notices[0].detail.contains("strate.db.setting-aside"));
    }

    #[test]
    fn a_hook_port_that_is_none_turns_hooks_off_and_nothing_else() {
        let scratch = Scratch::new("bad-port");
        let settings = Settings {
            hooks_error: Some("STRATE_HOOK_PORT must be lorem, got \"abc\"".into()),
            ..scratch.settings(None)
        };
        let (started, notices) = scratch.start_with(&settings);
        assert_runs(started);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].id, "hooks");
        assert!(notices[0].title.contains("Hooks are off"), "{notices:?}");
        assert!(
            notices[0].detail.contains("STRATE_HOOK_PORT") && notices[0].detail.contains("\"abc\""),
            "{notices:?}"
        );
    }

    #[test]
    fn a_taken_hook_port_turns_hooks_off_and_nothing_else() {
        let scratch = Scratch::new("port");
        let holder = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = holder.local_addr().expect("addr").port();
        let (started, notices) = scratch.start_and_merge(port);
        assert_eq!(started.as_ref().map(|s| s.engine.hook_addr()), Some(None));
        assert_runs(started);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].id, "hooks");
        assert!(notices[0].title.contains("Hooks are off"), "{notices:?}");
        assert!(
            notices[0].detail.contains(&format!("127.0.0.1:{port}")),
            "{notices:?}"
        );
    }

    #[test]
    fn a_damaged_database_and_a_taken_port_are_both_said() {
        let scratch = Scratch::new("both");
        fs::write(scratch.db(), b"lorem ipsum").expect("write");
        let holder = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = holder.local_addr().expect("addr").port();
        let (started, notices) = scratch.start_and_merge(port);
        assert_runs(started);
        let ids: Vec<_> = notices.iter().map(|n| n.id).collect();
        assert_eq!(ids, ["database", "hooks"]);
    }

    #[test]
    fn a_read_only_database_is_said_to_keep_nothing_new() {
        let scratch = Scratch::new("read-only");
        drop(Store::open(scratch.db()).expect("store"));
        let writable = fs::metadata(scratch.db()).expect("meta").permissions();
        let mut locked = writable.clone();
        locked.set_readonly(true);
        fs::set_permissions(scratch.db(), locked).expect("chmod");
        // Root writes whatever the mode says, so there is nothing to say then.
        if fs::OpenOptions::new()
            .append(true)
            .open(scratch.db())
            .is_err()
        {
            let (started, notices) = scratch.start(None);
            let ids: Vec<_> = notices.iter().map(|n| n.id).collect();
            assert_eq!(ids, ["read-only"]);
            let db = scratch.db().display().to_string();
            assert!(
                notices[0]
                    .place
                    .as_deref()
                    .is_some_and(|p| p.ends_with(&db))
            );
            assert_runs(started);
        }
        fs::set_permissions(scratch.db(), writable).expect("chmod back");
    }

    #[test]
    fn a_database_that_cannot_open_is_named_with_the_error() {
        let scratch = Scratch::new("newer");
        drop(Store::open(scratch.db()).expect("store"));
        rusqlite::Connection::open(scratch.db())
            .and_then(|c| c.pragma_update(None, "user_version", 999))
            .expect("bump");
        let (started, notices) = scratch.start(None);
        assert!(started.is_none());
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].id, "startup");
        assert!(notices[0].detail.contains("newer than this build"));
        let place = notices[0].place.as_deref().expect("where it is");
        assert!(
            place.ends_with(&scratch.db().display().to_string()),
            "{place}"
        );
        assert!(!notices[0].title.contains("damaged"));
    }
}
