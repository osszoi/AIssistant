-- Phase 1 schema. Graph + vector tables land in Phase 2.

CREATE TABLE IF NOT EXISTS config (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sources (
    id         TEXT PRIMARY KEY,    -- 'slack:T0XXXX', 'gmail:me'
    kind       TEXT NOT NULL,       -- 'slack', 'gmail', ...
    label      TEXT NOT NULL,
    config     TEXT,                -- non-secret per-source settings (JSON)
    secret     TEXT,                -- auth token, plaintext (single-user local machine)
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_state (
    source_id   TEXT NOT NULL,
    stream_id   TEXT NOT NULL,
    last_cursor TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (source_id, stream_id)
);

CREATE TABLE IF NOT EXISTS raw_items (
    source_id           TEXT NOT NULL,
    stream_id           TEXT NOT NULL,
    external_id         TEXT NOT NULL,
    author              TEXT,
    timestamp           TEXT,
    text                TEXT,
    permalink           TEXT,
    raw_json            TEXT,
    processed_for_graph INTEGER DEFAULT 0,
    PRIMARY KEY (source_id, stream_id, external_id)
);
CREATE INDEX IF NOT EXISTS idx_items_unprocessed ON raw_items(processed_for_graph);
