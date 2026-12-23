-- v30: one session's requests from an index (strate#255). A tab's $ sums
-- the requests of each session whose rollup is behind, and no index led
-- with the session and held what `requests` reads, so each of its event
-- rows was read. `IF NOT EXISTS`: a store rewound to an earlier version
-- already has it.
CREATE INDEX IF NOT EXISTS events_session_requests ON events (
    session_id, request_key, output_tokens, timestamp, file, byte_offset, cost_usd,
    usage IS NOT NULL
) WHERE usage IS NOT NULL;
