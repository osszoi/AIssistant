-- Phase 4: per-message embeddings, so the context window can do semantic recall
-- of related older messages (not just time/count windows). item_id is a
-- composite "source|stream|external_id" since a slack ts is only unique per stream.
CREATE VIRTUAL TABLE IF NOT EXISTS item_vectors USING vec0(
    item_id   TEXT PRIMARY KEY,
    embedding FLOAT[1024]
);
