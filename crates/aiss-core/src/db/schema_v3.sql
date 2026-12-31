-- Phase 3: remember human-readable stream names for citations / dashboard.
CREATE TABLE IF NOT EXISTS streams (
    source_id TEXT NOT NULL,
    stream_id TEXT NOT NULL,
    name      TEXT NOT NULL,
    PRIMARY KEY (source_id, stream_id)
);
