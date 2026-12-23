-- v29: cloud launches (#113). Each `claude --cloud` invocation in a Bash or
-- PowerShell tool_use (discovery::cloud_launches), `seq` its place in the
-- command, and the cloud session its tool_result names. `agent` is the
-- agent whose transcript holds the tool_use. Store::open fills it for a
-- store from before this (meta `model`, v4); ingest keeps it current
-- (store/cloud_launch.rs). A roster rewrite never touches it, and its row
-- ids are the drawn agents' ids, so no row is ever deleted.
CREATE TABLE cloud_launches (
    id INTEGER PRIMARY KEY,
    agent INTEGER NOT NULL REFERENCES agents (id),
    tool_use_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    at TEXT,
    -- The command's `--name`, and its task's first line; neither when it runs
    -- several at once, as which session is whose is then unknown.
    name TEXT,
    task TEXT,
    -- The sessions the command itself names (a JSON array): not started by it.
    mentions TEXT NOT NULL,
    -- 1 when nothing else in the call can print a session link, so a bare
    -- link in its result is a launch's.
    links INTEGER NOT NULL,
    -- NULL until its tool_result names it: never drawn before.
    session_id TEXT,
    title TEXT,
    -- Only a https://claude.ai/code/ link, without its query.
    url TEXT,
    UNIQUE (tool_use_id, seq)
) STRICT;
