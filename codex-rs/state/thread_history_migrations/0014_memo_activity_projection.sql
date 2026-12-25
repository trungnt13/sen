-- Rebuild display-only history so saved note receipts gain their rows.
-- Canonical rollouts and model history remain untouched.
DELETE FROM thread_items;
DELETE FROM thread_turns;
DELETE FROM thread_history_projection_state;
