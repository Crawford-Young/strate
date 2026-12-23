-- v28 (#20): when an agent's first and last timed records were (epoch ms),
-- for `views::search`. Every session is marked stale, so the rollup after
-- opening fills them; until then a search reads that session's records.
ALTER TABLE agents ADD COLUMN first_ms INTEGER;
ALTER TABLE agents ADD COLUMN last_ms INTEGER;
INSERT OR IGNORE INTO meta (key, value)
SELECT 'rollup_stale:' || session_id, '' FROM sessions;
