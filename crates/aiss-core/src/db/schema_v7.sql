-- Phase 7: embeddings for todos, so the ask flow can pull the few tasks RELATED
-- to a question and report their CURRENT board status (done/in_progress/…). Without
-- this the answer only saw graph facts from old messages and missed that a task was
-- already resolved. Mirrors node_vectors/item_vectors (bge-m3 => 1024 dims).
CREATE VIRTUAL TABLE IF NOT EXISTS todo_vectors USING vec0(
    todo_id   TEXT PRIMARY KEY,
    embedding FLOAT[1024]
);
