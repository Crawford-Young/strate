//! What the engine can't do right now (#273), for the host to say: the
//! `claude agents` listing it can't read and the store it can't write.

use std::collections::BTreeMap;

use rusqlite::ErrorCode;
use serde::Serialize;

/// The engine's standing trouble ([`crate::engine::Progress::health`]);
/// each part goes with its cause.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// Why the last registry poll failed; `None` once one is good.
    pub registry_error: Option<String>,
    /// This run stored a listing, so no live session means there is none.
    pub listed: bool,
    /// What could not be stored, and why. What the store refuses as a whole
    /// ([`Cause::blocks`]) is kept and stored once it can be; the rest waits
    /// for the next of its part.
    pub writes: BTreeMap<Part, WriteError>,
    /// The sessions whose own cost update failed: each keeps its last
    /// figures, which can differ from its agents'.
    pub costs_behind: Option<CostsBehind>,
}

impl Health {
    pub fn listing(&self) -> Listing {
        match (&self.registry_error, self.listed) {
            (Some(_), _) => Listing::Failing,
            (None, false) => Listing::Waiting,
            (None, true) => Listing::Read,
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
    /// The last poll failed: they are what an earlier one listed, or none.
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
    /// This one write's own, such as a constraint.
    Other,
}

impl Cause {
    pub(crate) fn of(e: &rusqlite::Error) -> Self {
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
