-- Phase 2: knowledge graph + vector index. Requires the sqlite-vec extension loaded.

CREATE TABLE IF NOT EXISTS graph_nodes (
    id          TEXT PRIMARY KEY,   -- 'topic:auth', 'person:slack:U123'
    type        TEXT NOT NULL,      -- 'Topic', 'Person', 'Decision', 'Task'
    name        TEXT NOT NULL,
    description TEXT,
    updated_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_nodes_type ON graph_nodes(type);

CREATE VIRTUAL TABLE IF NOT EXISTS node_vectors USING vec0(
    node_id   TEXT PRIMARY KEY,
    embedding FLOAT[1024]
);

CREATE TABLE IF NOT EXISTS graph_edges (
    source_id            TEXT,
    target_id            TEXT,
    type                 TEXT NOT NULL,
    mention_count        INTEGER NOT NULL DEFAULT 1,
    first_seen           TEXT NOT NULL,
    last_seen            TEXT NOT NULL,
    canonical_mention_id INTEGER,
    PRIMARY KEY (source_id, target_id, type),
    FOREIGN KEY(source_id) REFERENCES graph_nodes(id) ON DELETE CASCADE,
    FOREIGN KEY(target_id) REFERENCES graph_nodes(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_edges_target ON graph_edges(target_id);

CREATE TABLE IF NOT EXISTS edge_mentions (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id        TEXT NOT NULL,
    target_id        TEXT NOT NULL,
    type             TEXT NOT NULL,
    context          TEXT,            -- LLM one-line summary of the supporting message
    quote            TEXT,            -- verbatim supporting words from the message
    is_decision      INTEGER DEFAULT 0,
    item_source      TEXT NOT NULL,
    item_stream      TEXT NOT NULL,
    item_external_id TEXT NOT NULL,
    created_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mentions_edge ON edge_mentions(source_id, target_id, type);
