-- Phase 6: auto-detected TODOs. The sync/extraction pass now asks the model
-- whether a segment implies an actionable task ("X agreed to check the backend,
-- requested by Y") and, on later syncs, whether existing open todos advanced or
-- got resolved. The user also moves them by hand on a kanban board.
--
-- status: pending | in_progress | blocked | done | dismissed
CREATE TABLE IF NOT EXISTS todos (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    title           TEXT NOT NULL,
    details         TEXT NOT NULL DEFAULT '',
    status          TEXT NOT NULL DEFAULT 'pending',
    source_id       TEXT,
    stream_id       TEXT,
    origin_external_id TEXT,
    auto_created    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
);

-- one row per status change so a card can show WHY it moved (gemini's reason +
-- the slack quote that triggered it, or a manual move)
CREATE TABLE IF NOT EXISTS todo_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    todo_id     INTEGER NOT NULL REFERENCES todos(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL, -- 'created' | 'auto' | 'manual'
    from_status TEXT,
    to_status   TEXT NOT NULL,
    reason      TEXT NOT NULL DEFAULT '',
    quote       TEXT NOT NULL DEFAULT '',
    channel     TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_todo_events ON todo_events(todo_id, id);
CREATE INDEX IF NOT EXISTS idx_todos_status ON todos(status, updated_at);
