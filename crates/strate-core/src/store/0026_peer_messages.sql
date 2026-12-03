-- v26: peer messages per audit cell (#179). Account::refresh fills both
-- for a store from before this (meta `rollup`, v6); ingest and the rollups
-- keep them current (store/account.rs).

-- 1 on a peer message, a user record the console shows as a message from
-- another session or a teammate (#138, `transcript::peer_message`); NULL on
-- every other record, so the index below holds only peer messages.
ALTER TABLE events ADD COLUMN peer_message INTEGER CHECK (peer_message = 1);
-- The cell's peer messages: each (session, agent, day) counts them once, on
-- the model row that carries its time.
ALTER TABLE audit_cells ADD COLUMN peer_messages INTEGER NOT NULL DEFAULT 0;
-- A session's peer messages, for its rollup.
CREATE INDEX events_peer_messages ON events (session_id, agent_id, timestamp)
    WHERE peer_message = 1;
