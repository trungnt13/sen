ALTER TABLE thread_turns ADD COLUMN client_turn_id TEXT;

-- Before this column existed, the projector skipped caller IDs already saved
-- in canonical turn events. Replay the derived cache on demand to recover them.
DELETE FROM thread_items;
DELETE FROM thread_turns;
DELETE FROM thread_history_projection_state;
