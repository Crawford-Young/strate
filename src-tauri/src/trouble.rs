//! What the engine can't read or write right now, in words (#273). Built
//! from [`Health`] each time the window reads the notices, so a notice goes
//! with its cause.

use std::path::Path;

use strate_core::health::{
    Cause, CostsBehind, Health, HooksBusy, Part, Step, StepBehind, WriteError,
};

use crate::config::{HOOK_PORT, NO_CLAUDE};
use crate::notices::Notice;

/// The most of an error's text a notice shows.
const ERROR_CHARS: usize = 160;

/// At most one notice each for the hooks, the `claude agents` listing, the
/// database, an upgrade's step, the costs and the transcript lines left out. `standing` is what startup said, `db` where the store is.
pub fn notices(health: &Health, standing: &[Notice], db: Option<&Path>) -> Vec<Notice> {
    let refused = refused(health);
    let told = standing.iter().any(|n| n.id == "read-only");
    let write = refused.filter(|(_, e)| !(told && e.cause == Cause::ReadOnly));
    // Behind for the reason nothing is written: that notice says it.
    let costs = health.costs_behind.as_ref().filter(|costs| {
        !refused.is_some_and(|(_, e)| e.cause.blocks() && e.message == costs.error)
    });
    let step = health.step_behind.as_ref();
    let step = step.filter(|step| !step.error.cause.blocks());
    let hooks = health.hooks_busy.as_ref().map(hooks);
    let registry = health.registry_error.as_deref().map(registry);
    let write = write.map(|(part, error)| self::write(part, error, db));
    let step = step.map(self::step);
    let costs = costs.map(self::costs);
    let dropped = (health.dropped_lines > 0).then(|| dropped(health.dropped_lines));
    [hooks, registry, write, step, costs, dropped]
        .into_iter()
        .flatten()
        .collect()
}

/// The refused write to tell: one whose cause stops them all, if any, an
/// upgrade's step included.
fn refused(health: &Health) -> Option<(Part, &WriteError)> {
    let writes = health.writes.iter().map(|(part, error)| (*part, error));
    let step = health.step_behind.iter().map(|s| (Part::Costs, &s.error));
    let mut all = writes.clone().chain(step);
    all.find(|(_, e)| e.cause.blocks())
        .or(writes.clone().next())
}

fn dropped(lines: i64) -> Notice {
    let title = if lines == 1 {
        "1 transcript line couldn't be read and was left out.".into()
    } else {
        format!("{lines} transcript lines couldn't be read and were left out.")
    };
    Notice {
        id: "dropped",
        title,
        place: None,
        detail: "Lines skipped by earlier versions of strate aren't counted.".into(),
    }
}

fn hooks(busy: &HooksBusy) -> Notice {
    Notice {
        id: "hooks",
        title: "Hooks are off.".into(),
        place: None,
        detail: format!(
            "strate could not listen on 127.0.0.1:{}: {}. If another program or an older strate \
             window has the port, close it: strate keeps trying. Or set {HOOK_PORT} to another \
             one, then start strate again.",
            busy.port,
            short(&busy.error)
        ),
    }
}

fn registry(error: &str) -> Notice {
    let (title, detail) = if error == NO_CLAUDE {
        (
            "strate can't find claude, so it can't tell which sessions are running.",
            format!(
                "{NO_CLAUDE}. Sessions shown as live may have ended, and new ones may be missing. \
                 Install Claude Code, or start strate with claude's folder on PATH."
            ),
        )
    } else {
        (
            "strate can't tell which sessions are running.",
            format!(
                "claude agents --json --all failed: {}. Sessions shown as live may have ended, \
                 and new ones may be missing. strate keeps trying; run claude agents in a \
                 terminal to see what is wrong.",
                short(error)
            ),
        )
    };
    Notice {
        id: "registry",
        title: title.into(),
        place: None,
        detail,
    }
}

fn write(part: Part, error: &WriteError, db: Option<&Path>) -> Notice {
    let place = db.map(|db| format!("The database: {}", db.display()));
    // Refused for its own reason, a write is given up, but the costs, which
    // are worked out from what is stored.
    let retried = part == Part::Costs;
    let todo = match error.cause {
        Cause::ReadOnly => {
            "The file or its folder is read-only. Allow writing to it. strate keeps trying."
        }
        Cause::Full => "The disk is full. Free some space. strate keeps trying.",
        Cause::Locked => "Another program has it locked. Close that program. strate keeps trying.",
        Cause::Io => "Check the disk and the folder's permissions. strate keeps trying.",
        Cause::TakenOver => {
            return Notice {
                id: "write",
                title: "Another version of strate has taken over this database, so this one has \
                        stopped writing to it."
                    .into(),
                place,
                detail: "What you see here may be out of date. Close every strate window, then \
                         start the newest version."
                    .into(),
            };
        }
        Cause::Other if retried => "strate keeps trying; if this stays, start strate again.",
        Cause::Other => "If this stays, start strate again.",
    };
    let title = if error.cause.blocks() {
        "strate can't write its database, so what you see is out of date."
    } else if retried {
        "strate can't update its costs, so the ones you see may be out of date."
    } else {
        "strate couldn't store some changes, so part of what you see may be out of date."
    };
    Notice {
        id: "write",
        title: title.into(),
        place,
        detail: format!("{todo} SQLite says: {}.", short(&error.message)),
    }
}

fn step(behind: &StepBehind) -> Notice {
    let (title, stale) = match behind.step {
        Step::Reread => (
            "strate can't finish updating the costs an older version stored.",
            "Older sessions can show old costs, and a tab and its agents different ones. New \
             sessions still get costs.",
        ),
        Step::Model => (
            "strate can't rebuild some agents' names, issues and links.",
            "They are as an older version stored them, so some can be wrong or missing. Costs are \
             not affected, except how the Audit splits them by repo, epic, issue, PR, \
             topic and role.",
        ),
    };
    Notice {
        id: "step",
        title: title.into(),
        place: None,
        detail: format!(
            "{stale} strate keeps trying; if this stays, start strate again. SQLite says: {}.",
            short(&behind.error.message)
        ),
    }
}

fn costs(behind: &CostsBehind) -> Notice {
    let sessions = match behind.sessions {
        1 => "1 session is".into(),
        n => format!("{n} sessions are"),
    };
    Notice {
        id: "costs",
        title: format!("The costs of {sessions} behind."),
        place: None,
        detail: format!(
            "A tab and its agents can show different costs until strate has caught up. It keeps \
             trying; if this stays, start strate again. SQLite says: {}.",
            short(&behind.error)
        ),
    }
}

/// An error on one line, cut to [`ERROR_CHARS`], without its full stop.
fn short(error: &str) -> String {
    let line = error.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_end_matches('.');
    match line.char_indices().nth(ERROR_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.into(),
    }
}

#[cfg(test)]
mod tests {
    use strate_core::health::{HooksBusy, Part};

    use super::*;

    const DB: &str = "/work/data/strate.db";

    fn said(health: &Health) -> Vec<Notice> {
        notices(health, &[], Some(Path::new(DB)))
    }

    fn only(health: &Health) -> Notice {
        let mut list = said(health);
        assert_eq!(list.len(), 1, "{list:?}");
        list.remove(0)
    }

    fn ids(list: &[Notice]) -> Vec<&str> {
        list.iter().map(|n| n.id).collect()
    }

    fn registry(error: &str) -> Health {
        Health {
            registry_error: Some(error.into()),
            ..Health::default()
        }
    }

    fn writes(refused: &[(Part, Cause, &str)]) -> Health {
        let error = |&(part, cause, message): &(Part, Cause, &str)| {
            let message = message.into();
            (part, WriteError { cause, message })
        };
        Health {
            writes: refused.iter().map(error).collect(),
            ..Health::default()
        }
    }

    fn behind(sessions: usize, error: &str) -> Option<CostsBehind> {
        let error = error.into();
        Some(CostsBehind { sessions, error })
    }

    #[test]
    fn a_healthy_engine_has_nothing_to_say() {
        assert_eq!(said(&Health::default()), []);
        let listed = Health {
            listed: true,
            ..Health::default()
        };
        assert_eq!(said(&listed), []);
    }

    #[test]
    fn a_taken_hook_port_says_hooks_are_off_until_it_is_free() {
        let notice = only(&Health {
            hooks_busy: Some(HooksBusy {
                port: 4761,
                error: "lorem ipsum".into(),
            }),
            ..Health::default()
        });
        assert_eq!(notice.id, "hooks");
        assert_eq!(notice.title, "Hooks are off.");
        for words in [
            "127.0.0.1:4761",
            "lorem ipsum",
            "STRATE_HOOK_PORT",
            "keeps trying",
        ] {
            assert!(notice.detail.contains(words), "{notice:?}");
        }
    }

    #[test]
    fn a_failing_listing_says_why_and_what_is_stale() {
        let notice = only(&registry("exited with exit status: 1"));
        assert_eq!(notice.id, "registry");
        assert!(
            notice.title.contains("which sessions are running"),
            "{notice:?}"
        );
        assert!(notice.detail.contains("may have ended"), "{notice:?}");
        assert!(
            notice.detail.contains("claude agents --json --all"),
            "{notice:?}"
        );
        assert!(notice.detail.contains("exit status: 1"), "{notice:?}");
    }

    #[test]
    fn a_claude_that_is_nowhere_is_said_as_that() {
        let notice = only(&registry(NO_CLAUDE));
        assert_eq!(notice.id, "registry");
        assert!(notice.title.contains("can't find claude"), "{notice:?}");
        assert!(notice.detail.contains(NO_CLAUDE), "{notice:?}");
        assert!(notice.detail.contains("Install Claude Code"), "{notice:?}");
        assert!(!notice.detail.contains("in a terminal"), "{notice:?}");
    }

    #[test]
    fn each_cause_of_a_refused_write_has_its_own_words() {
        for (cause, words) in [
            (Cause::ReadOnly, "read-only"),
            (Cause::Full, "disk is full"),
            (Cause::Locked, "Another program"),
            (Cause::Io, "Check the disk"),
        ] {
            let notice = only(&writes(&[(Part::Transcripts, cause, "lorem ipsum")]));
            assert_eq!(notice.id, "write");
            assert!(notice.title.contains("can't write its database"));
            assert!(notice.title.contains("out of date"), "{notice:?}");
            assert!(notice.detail.contains(words), "{notice:?}");
            assert!(notice.detail.contains("lorem ipsum"), "{notice:?}");
            assert!(notice.detail.contains("keeps trying"), "{notice:?}");
            assert!(notice.place.as_deref().is_some_and(|p| p.ends_with(DB)));
        }
        let one = only(&writes(&[(Part::Hooks, Cause::Other, "lorem ipsum")]));
        assert_eq!(one.id, "write");
        assert!(!one.title.contains("can't write"), "the rest is: {one:?}");
        assert!(one.detail.contains("lorem ipsum"));
        assert!(!one.detail.contains("trying"), "it is dropped: {one:?}");
    }

    #[test]
    fn a_store_another_version_took_over_says_to_start_the_newest() {
        let taken = "Another version of strate has taken over this database";
        let mut health = writes(&[
            (Part::Hooks, Cause::Other, "dolor"),
            (Part::Transcripts, Cause::TakenOver, taken),
        ]);
        health.costs_behind = behind(1, taken);
        let notice = only(&health);
        assert_eq!(notice.id, "write");
        assert_eq!(
            notice.title,
            "Another version of strate has taken over this database, so this one has stopped \
             writing to it."
        );
        assert_eq!(
            notice.detail,
            "What you see here may be out of date. Close every strate window, then start the \
             newest version."
        );
        assert!(notice.place.is_some_and(|p| p.ends_with(DB)));
    }

    fn step_behind(step: Step, cause: Cause) -> Health {
        let message = "lorem ipsum".into();
        let error = WriteError { cause, message };
        Health {
            step_behind: Some(StepBehind { step, error }),
            ..Health::default()
        }
    }

    #[test]
    fn a_failing_step_of_an_upgrade_says_what_is_stale_and_what_is_not() {
        for (step, title, stale, fresh) in [
            (
                Step::Reread,
                "costs",
                "Older sessions",
                "New sessions still get costs",
            ),
            (
                Step::Model,
                "names",
                "older version",
                "by repo, epic, issue, PR, topic and role",
            ),
        ] {
            let notice = only(&step_behind(step, Cause::Other));
            assert_eq!(notice.id, "step");
            assert!(notice.title.contains(title), "{notice:?}");
            for words in [stale, fresh, "keeps trying", "lorem ipsum"] {
                assert!(notice.detail.contains(words), "{notice:?}");
            }
        }
    }

    #[test]
    fn a_step_that_fails_as_nothing_can_be_written_is_told_as_that() {
        for step in [Step::Reread, Step::Model] {
            let notice = only(&step_behind(step, Cause::Full));
            assert_eq!(notice.id, "write");
            assert!(notice.detail.contains("disk is full"), "{notice:?}");
        }
        let mut both = step_behind(Step::Model, Cause::Other);
        both.writes = writes(&[(Part::Hooks, Cause::Other, "dolor")]).writes;
        let list = said(&both);
        assert_eq!(ids(&list), ["write", "step"]);
        assert!(list[0].detail.contains("dolor"), "{list:?}");
    }

    #[test]
    fn a_cost_update_that_fails_as_a_whole_is_said_as_costs() {
        let notice = only(&writes(&[(Part::Costs, Cause::Other, "lorem ipsum")]));
        assert_eq!(notice.id, "write");
        assert!(notice.title.contains("costs"), "{notice:?}");
        let trying = "strate keeps trying; if this stays, start strate again.";
        assert!(notice.detail.starts_with(trying), "{notice:?}");
    }

    #[test]
    fn many_refused_writes_are_one_notice_with_the_cause_that_stops_them_all() {
        let notice = only(&writes(&[
            (Part::Transcripts, Cause::Other, "lorem"),
            (Part::Registry, Cause::Full, "database or disk is full"),
            (Part::Cloud, Cause::Full, "database or disk is full"),
        ]));
        assert!(notice.detail.contains("disk is full"), "{notice:?}");
        assert!(notice.title.contains("can't write its database"));
    }

    #[test]
    fn a_read_only_database_startup_told_is_not_told_twice() {
        let told = Notice {
            id: "read-only",
            title: "lorem".into(),
            place: None,
            detail: String::new(),
        };
        let mut health = writes(&[(Part::Registry, Cause::ReadOnly, "readonly database")]);
        assert_eq!(notices(&health, std::slice::from_ref(&told), None), []);
        health.costs_behind = behind(2, "readonly database");
        health.registry_error = Some("lorem".into());
        assert_eq!(ids(&notices(&health, &[told], None)), ["registry"]);
    }

    #[test]
    fn sessions_whose_costs_are_behind_are_counted() {
        let one = only(&Health {
            costs_behind: behind(1, "lorem"),
            ..Health::default()
        });
        assert_eq!(one.id, "costs");
        assert!(one.title.contains("1 session is"), "{one:?}");
        let many = only(&Health {
            costs_behind: behind(3, "lorem ipsum"),
            ..Health::default()
        });
        assert_eq!(many.id, "costs");
        assert!(many.title.contains("3 sessions are"), "{many:?}");
        assert!(many.detail.contains("lorem ipsum"), "{many:?}");
    }

    #[test]
    fn costs_behind_for_the_reason_nothing_is_written_are_not_told_apart() {
        let mut health = writes(&[(Part::Costs, Cause::Full, "database or disk is full")]);
        health.costs_behind = behind(1, "database or disk is full");
        assert_eq!(ids(&said(&health)), ["write"]);
        health.costs_behind = behind(1, "lorem");
        assert_eq!(ids(&said(&health)), ["write", "costs"]);
    }

    #[test]
    fn all_three_stand_at_once() {
        let mut health = writes(&[(Part::Hooks, Cause::Locked, "database is locked")]);
        health.registry_error = Some("lorem".into());
        health.costs_behind = behind(1, "ipsum");
        assert_eq!(ids(&said(&health)), ["registry", "write", "costs"]);
    }

    #[test]
    fn an_error_is_cut_to_one_short_line() {
        let long = format!("lorem\n  ipsum\t{}", "dolor ".repeat(100));
        for health in [
            registry(&long),
            writes(&[(Part::Links, Cause::Other, &long)]),
            Health {
                costs_behind: behind(1, &long),
                ..Health::default()
            },
        ] {
            let notice = only(&health);
            assert!(notice.detail.contains("lorem ipsum dolor"), "{notice:?}");
            assert!(!notice.detail.contains('\n'), "{notice:?}");
            assert!(notice.detail.contains('…'), "{notice:?}");
            assert!(notice.detail.chars().count() < 500, "{notice:?}");
        }
    }

    #[test]
    fn no_path_is_shown_before_one_is_known() {
        let health = writes(&[(Part::Registry, Cause::Full, "lorem")]);
        assert_eq!(notices(&health, &[], None)[0].place, None);
    }

    /// The app's own settings and engine, with a made-up `claude`.
    #[cfg(unix)]
    mod running {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        use strate_core::engine::Progress;
        use strate_core::health::Listing;

        use super::*;
        use crate::config::{ClaudeSearch, Settings};
        use crate::notices::Notices;
        use crate::startup::{self, Started};

        struct App {
            dir: PathBuf,
            started: Option<Started>,
            progress: Arc<Progress>,
            told: Arc<AtomicUsize>,
        }

        impl App {
            fn start(tag: &str) -> Self {
                let dir = std::env::temp_dir()
                    .join(format!("strate-trouble-{}-{tag}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(dir.join("bin")).expect("scratch");
                let settings = Settings {
                    root: dir.join("home"),
                    claude: ClaudeSearch {
                        path: Some(dir.join("bin").into()),
                        home: None,
                    },
                    gh: None,
                    hooks: None,
                    hooks_error: None,
                    cloud: None,
                };
                let told = Arc::new(AtomicUsize::new(0));
                let count = told.clone();
                let on_change = move || {
                    count.fetch_add(1, Ordering::SeqCst);
                };
                let db = dir.join("strate.db");
                let started = startup::start(&db, &settings, &Notices::new(|| {}), on_change)
                    .expect("starts");
                Self {
                    progress: started.engine.progress(),
                    started: Some(started),
                    dir,
                    told,
                }
            }

            /// Puts a `claude` that runs `script` on the path.
            fn claude(&self, script: &str) {
                let next = self.dir.join("next");
                fs::write(&next, format!("#!/bin/sh\n{script}\n")).expect("script");
                fs::set_permissions(&next, PermissionsExt::from_mode(0o755)).expect("chmod");
                fs::rename(next, self.dir.join("bin/claude")).expect("in place");
            }

            fn notices(&self) -> Vec<Notice> {
                notices(&self.progress.health(), &[], None)
            }

            /// Waits for the notices to be these, and for the window to be
            /// told since `told`.
            #[track_caller]
            fn until(&self, told: usize, what: &str, done: impl Fn(&[Notice]) -> bool) {
                let since = Instant::now();
                while !done(&self.notices()) || self.told.load(Ordering::SeqCst) == told {
                    assert!(
                        since.elapsed() < Duration::from_secs(40),
                        "never {what}: {:?}",
                        self.notices()
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }

            fn told(&self) -> usize {
                self.told.load(Ordering::SeqCst)
            }
        }

        impl Drop for App {
            fn drop(&mut self) {
                if let Some(started) = self.started.take() {
                    started.engine.stop();
                }
                let _ = fs::remove_dir_all(&self.dir);
            }
        }

        #[test]
        fn a_claude_that_fails_is_told_until_it_answers() {
            let app = App::start("claude");
            app.until(0, "not found", |n| {
                n.len() == 1 && n[0].title.contains("can't find claude")
            });
            assert_eq!(app.progress.health().listing(), Listing::Failing);

            let told = app.told();
            app.claude("echo '[]'");
            app.until(told, "found without a restart", <[_]>::is_empty);
            assert_eq!(app.progress.health().listing(), Listing::Read);

            let told = app.told();
            app.claude("echo 'lorem ipsum'");
            app.until(told, "garbage", |n| {
                n.len() == 1 && n[0].detail.contains("not the list expected")
            });
            assert!(!app.notices()[0].detail.contains("lorem"), "not quoted");

            let told = app.told();
            app.claude("echo 'dolor sit' >&2; exit 3");
            app.until(told, "a bad exit", |n| {
                n.len() == 1 && n[0].detail.contains("exit status: 3")
            });
            assert!(!app.notices()[0].detail.contains("dolor"), "not quoted");

            let told = app.told();
            app.claude("echo '[]'");
            app.until(told, "good again", <[_]>::is_empty);
        }

        #[test]
        fn a_locked_database_is_told_until_the_lock_goes() {
            let app = App::start("locked");
            app.claude("echo '[]'");
            app.until(0, "a listing", |n| {
                n.is_empty() && app.progress.health().listed
            });
            let holder = rusqlite::Connection::open(app.dir.join("strate.db")).expect("db");
            holder.execute_batch("BEGIN IMMEDIATE").expect("lock");
            let told = app.told();
            app.claude(
                r#"echo '[{"pid":1,"cwd":"/w","kind":"interactive","startedAt":1,"status":"busy"}]'"#,
            );
            app.until(told, "locked", |n| {
                ids(n) == ["write"] && n[0].detail.contains("Another program")
            });
            let told = app.told();
            app.claude("exit 1");
            app.until(told, "both", |n| ids(n) == ["registry", "write"]);
            let told = app.told();
            holder.execute_batch("ROLLBACK").expect("unlock");
            app.until(told, "written", |n| ids(n) == ["registry"]);
        }
    }

    #[test]
    fn lines_left_out_are_one_notice_with_their_count() {
        let said = |dropped_lines| {
            let health = Health {
                dropped_lines,
                ..Health::default()
            };
            let list = notices(&health, &[], None);
            list.into_iter()
                .map(|n| (n.id, n.title))
                .collect::<Vec<_>>()
        };
        assert_eq!(said(0), []);
        let health = Health {
            dropped_lines: 1,
            ..Health::default()
        };
        assert_eq!(
            notices(&health, &[], None)[0].detail,
            "Lines skipped by earlier versions of strate aren't counted."
        );
        assert_eq!(
            said(1),
            [(
                "dropped",
                "1 transcript line couldn't be read and was left out.".into()
            )]
        );
        assert_eq!(
            said(3),
            [(
                "dropped",
                "3 transcript lines couldn't be read and were left out.".into()
            )]
        );
    }
}
