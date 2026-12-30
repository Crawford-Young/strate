//! What is wrong with strate itself, for the window to say (#272).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use strate_core::engine::Progress;
use strate_core::health::Health;
use tauri::State;

use crate::trouble;

/// One thing wrong. `id` names the cause: there is one notice per cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notice {
    pub id: &'static str,
    pub title: String,
    /// Where to look, a path in a few words: shown in full, over the detail.
    pub place: Option<String>,
    /// As long as it has to be.
    pub detail: String,
}

/// The notices whose cause still stands, oldest first.
pub struct Notices {
    list: Mutex<Vec<Notice>>,
    once_read: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Notices {
    /// `on_change` runs after the list changed, for the window to read it again.
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            list: Mutex::default(),
            once_read: Mutex::default(),
            on_change: Box::new(on_change),
        }
    }

    pub fn list(&self) -> Vec<Notice> {
        self.list
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The list for the window, and then what waited for it to be read.
    pub fn read(&self) -> Vec<Notice> {
        // Taken before the list: what is added after it waits for the next read.
        let waiting = std::mem::take(
            &mut *self
                .once_read
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let list = self.list();
        waiting.into_iter().for_each(|then| then());
        list
    }

    /// Runs `then` once the window read the list as it is now.
    pub fn once_read(&self, then: impl FnOnce() + Send + 'static) {
        self.once_read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Box::new(then));
    }

    /// Shows a notice, in place of an earlier one with its `id`.
    pub fn set(&self, notice: Notice) {
        self.change(|list| match list.iter_mut().find(|n| n.id == notice.id) {
            Some(old) => *old = notice,
            None => list.push(notice),
        });
    }

    /// Drops the notice `id`, its cause gone.
    pub fn clear(&self, id: &str) {
        self.change(|list| list.retain(|n| n.id != id));
    }

    fn change(&self, edit: impl FnOnce(&mut Vec<Notice>)) {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let before = list.clone();
        edit(&mut list);
        let changed = *list != before;
        drop(list);
        if changed {
            (self.on_change)();
        }
    }
}

/// Where the store is, once that is known.
pub struct Database(pub Option<PathBuf>);

/// What the window shows above every view.
#[tauri::command(async)]
pub fn notices(
    notices: State<'_, Notices>,
    progress: State<'_, Arc<Progress>>,
    db: State<'_, Database>,
) -> Vec<Notice> {
    merged(&notices, &progress.health(), db.0.as_deref())
}

/// What startup said, then what the engine can't do right now.
fn merged(notices: &Notices, health: &Health, db: Option<&Path>) -> Vec<Notice> {
    let mut list = notices.read();
    list.extend(trouble::notices(health, &list, db));
    list
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn notice(id: &'static str, title: &str) -> Notice {
        Notice {
            id,
            title: title.into(),
            place: None,
            detail: "lorem".into(),
        }
    }

    #[test]
    fn a_notice_stays_until_its_cause_ends_and_only_changes_are_told() {
        let told = Arc::new(AtomicUsize::new(0));
        let count = told.clone();
        let notices = Notices::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        notices.set(notice("a", "one"));
        notices.set(notice("b", "two"));
        assert_eq!(told.load(Ordering::Relaxed), 2);
        notices.set(notice("a", "one"));
        assert_eq!(told.load(Ordering::Relaxed), 2, "nothing new");
        notices.set(notice("a", "three"));
        assert_eq!(notices.list(), [notice("a", "three"), notice("b", "two")]);
        notices.clear("a");
        assert_eq!(notices.list(), [notice("b", "two")]);
        assert_eq!(told.load(Ordering::Relaxed), 4);
        notices.clear("a");
        assert_eq!(told.load(Ordering::Relaxed), 4, "already gone");
    }

    #[test]
    fn what_waits_for_the_window_runs_once_when_it_reads_the_list() {
        let ran = Arc::new(AtomicUsize::new(0));
        let count = ran.clone();
        let notices = Notices::new(|| {});
        notices.set(notice("a", "one"));
        notices.once_read(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        notices.list();
        assert_eq!(ran.load(Ordering::Relaxed), 0, "only the window counts");
        assert_eq!(notices.read(), [notice("a", "one")]);
        notices.read();
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_window_reads_startups_notices_then_the_engines() {
        let ran = Arc::new(AtomicUsize::new(0));
        let count = ran.clone();
        let notices = Notices::new(|| {});
        notices.set(notice("hooks", "one"));
        notices.once_read(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let failing = Health {
            registry_error: Some("lorem".into()),
            ..Health::default()
        };
        let ids = |health| -> Vec<_> {
            let list = merged(&notices, health, None);
            list.iter().map(|n| n.id).collect()
        };
        assert_eq!(ids(&failing), ["hooks", "registry"]);
        assert_eq!(ran.load(Ordering::Relaxed), 1, "it counts as read");
        assert_eq!(ids(&Health::default()), ["hooks"]);
    }
}
