-- v26: peer messages per audit cell (#179). Account::refresh fills both
-- for a store from before this (meta `rollup`, v6); ingest and the rollups
-- keep them current (store/account.rs).

-- How many peer messages the record holds (#197): the messages from another
-- session or a teammate the console shows for it, one per tagged block
-- (#138, `transcript::peer_messages`); NULL on a record holding none, so the
-- index below holds only records with peer messages.
ALTER TABLE events ADD COLUMN peer_message INTEGER CHECK (peer_message >= 1);
-- The cell's peer messages: each (session, agent, day) sums its records'
-- counts once, on the model row that carries its time.
ALTER TABLE audit_cells ADD COLUMN peer_messages INTEGER NOT NULL DEFAULT 0;
-- A session's peer messages, for its rollup.
CREATE INDEX events_peer_messages ON events (session_id, agent_id, timestamp, peer_message)
    WHERE peer_message IS NOT NULL;
