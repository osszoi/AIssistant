-- Phase 5: chat conversations. The ask flow used to be stateless (one question,
-- no memory of the last). Conversations group turns so follow-ups keep context
-- and the user can reopen a recent chat. Turns store the rendered citations and
-- tool trace as JSON so a reopened conversation looks exactly like it did live.
CREATE TABLE IF NOT EXISTS conversations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    title      TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS conversation_turns (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    role            TEXT NOT NULL, -- 'user' | 'assistant'
    text            TEXT NOT NULL,
    citations_json  TEXT NOT NULL DEFAULT '[]',
    tools_json      TEXT NOT NULL DEFAULT '[]',
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_turns_conversation ON conversation_turns(conversation_id, id);
