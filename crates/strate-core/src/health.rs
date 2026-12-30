//! What the engine can't do right now (#273), for the host to say: the
//! `claude agents` listing it can't read and the store it can't write.

use std::collections::BTreeMap;

use rusqlite::ErrorCode;
use serde::Serialize;

/// The engine's standing trouble ([`crate::engine::Progress::health`]);
/// each part goes with its cause.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// Why the last registry poll failed, once two in a row have; `None`
    /// once one is good.
    pub registry_error: Option<String>,
    /// This run stored a listing, so no live session means there is none.
    pub listed: bool,
    /// What could not be stored, and why. What the store refuses as a whole
    /// ([`Cause::blocks`]) is kept and stored once it can be, but for the
    /// oldest of very many. [`Part::Costs`] is worked out from what is
    /// stored, so it is tried again whatever refused it. A transcript batch
    /// refused for its own reason is tried again for 5 minutes. The rest is
    /// lost, as that batch is then, and said until the next good write of
    /// its part, or for the registry until a restart.
    pub writes: BTreeMap<Part, WriteError>,
    /// The sessions whose own cost update failed: each keeps its last
    /// figures, which can differ from its agents'.
    pub costs_behind: Option<CostsBehind>,
    /// What this build owes the records of an older one and keeps failing at
    /// (#244). Tried again on its own; what doesn't need it goes on.
    pub step_behind: Option<StepBehind>,
    /// Hooks were asked for, but their port is taken: they are off until the
    /// engine's next try for it finds it free.
    pub hooks_busy: Option<HooksBusy>,
    /// Transcript lines that could not be read (not JSON, not UTF-8, nested
    /// too deep) and so are in nothing stored. Kept in the store; lines
    /// passed by before it kept this count are not in it.
    pub dropped_lines: i64,
}

/// The hook port that could not be listened on, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksBusy {
    pub port: u16,
    pub error: String,
}

impl Health {
    pub fn listing(&self) -> Listing {
        let failing = self.registry_error.is_some() || self.writes.contains_key(&Part::Registry);
        match (failing, self.listed) {
            (true, _) => Listing::Failing,
            (false, false) => Listing::Waiting,
            (false, true) => Listing::Read,
        }
    }
}

/// Whether the stored live sessions are what `claude agents` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Listing {
    /// No listing is stored in this run yet (or the registry is off).
    Waiting,
    Read,
    /// The last polls failed, or what one listed could not be stored: the
    /// sessions stored may be out of date, incomplete or none.
    Failing,
}

/// What a write was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Transcripts,
    Costs,
    Registry,
    Hooks,
    GitHub,
    Cloud,
    /// The dispatch and teammate edges discovery finds.
    Links,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteError {
    pub cause: Cause,
    pub message: String,
}

impl From<&rusqlite::Error> for WriteError {
    fn from(e: &rusqlite::Error) -> Self {
        Self {
            cause: Cause::of(e),
            message: e.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    ReadOnly,
    Full,
    /// Another program held the lock past the timeout.
    Locked,
    /// The file or its disk gives errors.
    Io,
    /// Another build has taken the store over since this one opened it:
    /// written at its schema, prices or rollups, so that none of this
    /// one's belong in it.
    TakenOver,
    /// This one write's own, such as a constraint.
    Other,
}

/// The extended code of the store's own refusal to write or open a store
/// another build has taken over ([`Cause::TakenOver`]): one SQLite never
/// gives, of its "the schema has changed".
pub(crate) const TAKEN_OVER: i32 = rusqlite::ffi::SQLITE_SCHEMA | (0xff << 8);

impl Cause {
    pub(crate) fn of(e: &rusqlite::Error) -> Self {
        if e.sqlite_error()
            .is_some_and(|e| e.extended_code.get() == TAKEN_OVER)
        {
            return Self::TakenOver;
        }
        match e.sqlite_error_code() {
            Some(ErrorCode::ReadOnly) => Self::ReadOnly,
            Some(ErrorCode::DiskFull) => Self::Full,
            Some(
                ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::FileLockingProtocolFailed,
            ) => Self::Locked,
            Some(
                ErrorCode::SystemIoFailure | ErrorCode::CannotOpen | ErrorCode::PermissionDenied,
            ) => Self::Io,
            _ => Self::Other,
        }
    }

    /// The store takes no write at all, whatever is in it.
    pub fn blocks(self) -> bool {
        self != Self::Other
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostsBehind {
    pub sessions: usize,
    /// The latest failure's.
    pub error: String,
}

/// Work a new build owes the store, done once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The stored events' cost and time fields, read again from the records.
    /// While it fails the sessions it has not reached keep their last
    /// figures, which can differ from their agents', and the model waits.
    Reread,
    /// The agent model: names, roles, charges, launches and messages. While
    /// it fails they are an older build's, for new agents too in part. No
    /// session's cost or time needs it.
    Model,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepBehind {
    pub step: Step,
    pub error: WriteError,
}

#[cfg(test)]
mod tests {
    use rusqlite::ffi;

    use super::*;

    fn refused(code: i32) -> WriteError {
        (&rusqlite::Error::SqliteFailure(ffi::Error::new(code), None)).into()
    }

    #[test]
    fn a_listing_whose_change_was_refused_is_not_read() {
        for (code, listed) in [
            (ffi::SQLITE_FULL, true),
            (ffi::SQLITE_FULL, false),
            (ffi::SQLITE_CONSTRAINT, true),
        ] {
            let mut health = Health {
                listed,
                ..Health::default()
            };
            health.writes.insert(Part::Registry, refused(code));
            assert_eq!(health.listing(), Listing::Failing, "{code} {listed}");
        }
        let mut health = Health {
            listed: true,
            ..Health::default()
        };
        health.writes.insert(Part::Hooks, refused(ffi::SQLITE_FULL));
        assert_eq!(health.listing(), Listing::Read, "another part's");
    }

    #[test]
    fn a_store_that_takes_no_write_is_told_from_a_write_that_fails_alone() {
        for (code, cause) in [
            (ffi::SQLITE_READONLY, Cause::ReadOnly),
            (ffi::SQLITE_FULL, Cause::Full),
            (ffi::SQLITE_BUSY, Cause::Locked),
            (ffi::SQLITE_LOCKED, Cause::Locked),
            (ffi::SQLITE_PROTOCOL, Cause::Locked),
            (ffi::SQLITE_IOERR, Cause::Io),
            (ffi::SQLITE_IOERR_WRITE, Cause::Io),
            (ffi::SQLITE_CANTOPEN, Cause::Io),
            (ffi::SQLITE_PERM, Cause::Io),
            (ffi::SQLITE_CONSTRAINT, Cause::Other),
            (ffi::SQLITE_TOOBIG, Cause::Other),
        ] {
            let cause_of = refused(code).cause;
            assert_eq!(cause_of, cause, "{code}");
            assert_eq!(cause_of.blocks(), cause != Cause::Other, "{code}");
        }
        assert_eq!(
            Cause::of(&rusqlite::Error::QueryReturnedNoRows),
            Cause::Other
        );
    }
}
