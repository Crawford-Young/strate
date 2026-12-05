-- v27: a checkpoint's check (#209): the hash of the bytes before its offset,
-- so a transcript truncated and regrown past the offset is read again from 0.
-- NULL for a row from before this: trusted once, then given one.
ALTER TABLE offsets ADD COLUMN check_hash INTEGER;
