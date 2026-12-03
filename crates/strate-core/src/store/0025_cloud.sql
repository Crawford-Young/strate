-- v25: cloud sessions (#178). The company director keeps a roster comment
-- on a GitHub issue (`crate::cloud`); the engine reads it through `gh` and
-- keeps its sessions here. Nothing about a cloud session is local, so these
-- rows join no transcript table: the views draw them on their own tabs.

-- The roster read: one row, for the source (`owner/repo#N`) the host set.
-- `written_at` is the roster's own stamp; `checked_at_ms` the last read,
-- good or failed; `error` why the last read failed (NULL after a good one).
-- A failed read keeps the sessions and stamp of the last good one.
CREATE TABLE cloud_roster (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    source TEXT NOT NULL,
    comment_id INTEGER,
    written_at TEXT,
    written_at_ms INTEGER,
    checked_at_ms INTEGER NOT NULL,
    error TEXT
) STRICT;

-- The last good roster's sessions. A session keeps its row id across
-- rosters (an upsert on `session_id`), so the UI's ids stay put; one that
-- left the roster is deleted. AUTOINCREMENT: a deleted id is never handed
-- out again, so a selected tab or node never becomes another session.
CREATE TABLE cloud_sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL UNIQUE,
    -- When strate first stored it (unix ms): a cloud tab's start, so tabs
    -- keep their place as the roster is rewritten.
    first_seen_ms INTEGER NOT NULL,
    -- Its place in the roster: siblings and tabs keep the roster's order.
    seq INTEGER NOT NULL,
    parent_id TEXT,
    title TEXT NOT NULL,
    status TEXT NOT NULL
        CHECK (status IN ('working', 'blocked', 'review_ready', 'completed', 'failed')),
    model TEXT,
    -- A JSON array of strings.
    tags TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_at_ms INTEGER,
    -- Only a https://claude.ai/code/ link; NULL for any other.
    url TEXT
) STRICT;
