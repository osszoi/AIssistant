# PLAN: aissistant — Multi-Source GraphRAG Memory System

**aissistant** is a local-first "second brain": it pulls activity from multiple **sources** (starting with Slack; later Gmail, Jira, Confluence, Google Drive…), extracts a knowledge graph from it with an LLM, and lets you query that memory from a Terminal UI.

A core design rule: **Slack is just the first `Source`.** Nothing downstream of ingestion is Slack-specific.

---

## 0. The Product: What You Run

A single compiled Rust binary (working name: `aiss`). Three entry points:

```
aiss            # no args → opens the TUI dashboard. On first run → onboarding wizard.
aiss sync       # one-shot: fetch + extract from all configured sources, then exit (cron calls this)
aiss ask "..."  # quick one-off query from the shell, no TUI
```

### First-run onboarding (TUI wizard)
On startup the binary checks for its config + db. If missing, it launches a wizard instead of the dashboard:
1. **Welcome.**
2. **Models** — paste Gemini API key (chat); confirm local embeddings (`bge-m3` downloaded on first use).
3. **Add sources** — pick a source type (Slack), enter credentials (token), **"Test connection"**, save.
4. **Schedule** — choose sync cadence; offer to install a cron job / systemd timer that runs `aiss sync`, or run as a foreground daemon.
5. **Done** → dashboard.

Everything in the wizard is also reachable later from the **Settings / Sources** view (add Gmail, rotate a token, change cadence, etc.).

### Config & data locations (XDG, via the `directories` crate)
* Config: `~/.config/aissistant/config.toml` (sources, cadence, model names; secrets in OS keyring where possible).
* Data: `~/.local/share/aissistant/aissistant.db` (single SQLite file — copy it to back everything up).

---

## 1. Feasibility & Architecture Decisions

### 🔌 Source Abstraction (the key generalization)
Every integration implements one `Source` interface. The ingestion/graph pipeline only ever sees **normalized items**, never source-specific shapes.

```rust
// Conceptual shape
trait Source {
    fn kind(&self) -> &str;                       // "slack", "gmail", "jira", ...
    async fn streams(&self) -> Vec<Stream>;       // channels / labels / projects / folders
    async fn fetch(&self, stream: &Stream, cursor: Option<Cursor>)
        -> (Vec<Item>, Cursor);                   // forward-only delta + new cursor
    async fn test_connection(&self) -> Result<()>;// used by the onboarding "Test" button
}

struct Item {
    source: String,        // "slack"
    stream_id: String,     // channel id
    external_id: String,   // message ts / email id / issue key
    author: Option<String>,
    timestamp: String,
    text: String,
    permalink: Option<String>,
    raw_json: String,      // original payload, kept verbatim
}
```

Adding Gmail/Jira/etc. later = write one new `Source` impl. Storage, extraction, consolidation, and querying are untouched.

### 📊 Database: SQLite (Relational Graph Schema)
* Single-file backup, in-process, fast 1–2 hop traversals via indexed queries / recursive CTEs at our scale (tens to hundreds of thousands of nodes).
* No Docker/JVM. Local-first.
* Alternative Neo4j rejected: heavier, harder to back up.

### 🔎 Vector Search: `sqlite-vec`
* The maintained successor to the abandoned `sqlite-vss`. Pure C, in-process, Rust crate registers via `sqlite3_auto_extension`. Brute-force but fast enough into the hundreds-of-thousands of vectors.
* Embeddings live in a dedicated `vec0` virtual table keyed to `graph_nodes.id`.

### 🧮 Embeddings: Local (on-GPU)
* Run locally via **`fastembed-rs`** (ONNX / `ort`, CUDA execution provider for the RTX 5080, CPU fallback). No HTTP — a function inside the binary.
* **Why local:** tiny models, embedded constantly (every new node + consolidation check) → free, fast, private. Re-embedding is free, so switching models later is cheap.
* **Default model:** `bge-m3` — strong **multilingual** support (mixed Spanish/English), **1024-dim**.
* **Caveat — RTX 5080 (Blackwell):** GPU needs CUDA toolkit 12.8+. Verify during build; CPU fallback is fine at our scale.

### 🦀 Language & APIs: Rust
* Single binary: onboarding, sync daemon, and `ratatui` TUI.
* Gemini chat via `reqwest` + `serde`. **Chat is the only thing that leaves the machine.**
* **Models (configurable in Settings):** chat `gemini-3-flash-preview` (cloud); embeddings `bge-m3` (local). Provider for chat is swappable (OpenAI/Claude) since it's behind config.

---

## 2. Sync Strategy: Forward-Only from "Now" (per source, per stream)

We do **not** backfill full history. Capture starts when a source is added.

* When a source/stream is first registered, record the **current time** as its cursor and fetch anything after it (initially nothing).
* Each `aiss sync` fetches items after the stored cursor, processes them, then advances the cursor.
* Cursors are stored **per (source, stream)** in `sync_state` — a quiet Slack channel never blocks a busy Gmail label.
* Optional small lookback (e.g. `now - 7 days`) can seed the first cursor if ever wanted.

This avoids the two hardest parts of any importer — historical-volume backfill and aggressive rate limits — since we only pull small deltas.

> **Per-source auth note (Slack first):** reading DMs/private channels needs a user token (`xoxp`) with scopes like `channels:history`, `groups:history`, `im:history`, `mpim:history` + matching read scopes. Stored via OS keyring where available. Each future source has its own auth (OAuth for Google, API token for Jira, etc.) handled inside its `Source` impl + onboarding step.

---

## 3. Graph Extraction & Consolidation (source-agnostic)

### One LLM call per stream per sync, not per item
When a sync pulls N new items for a stream, **all N go to the LLM in one call** to extract key points (topics, decisions, tasks, participants + relations). Trivial chatter (`lol`, `ok`, `thanks`, emoji-only) is ignored. Not every item becomes graph data.

### Topic consolidation (avoid duplicates like `"auth"` vs `"authentication"`)

```mermaid
graph TD
    A[New batch of items per stream] --> B[LLM extracts entities and relations]
    B --> C[For each extracted Topic...]
    C --> D[Embed locally, run sqlite-vec similarity search]
    D -->|Similarity > 80%| E[Retrieve existing topic context]
    E --> F[Call Gemini: Are 'Topic A' and 'Topic B' the same?]
    F -->|Yes| G[Merge into existing node, redirect edges]
    F -->|No| H[Create new Topic node]
    D -->|Similarity < 80%| H
```

Cheap local vector filter → LLM confirmation only on near-matches.

### Edges keep full history, with one "most relevant" occurrence
* **`graph_edges`** — the *canonical* relationship per (source_node, target_node, type): `mention_count`, `first_seen`, `last_seen`, `canonical_mention_id` (most relevant occurrence; latest by default, or an LLM-flagged decision).
* **`edge_mentions`** — **every** occurrence, each linked to its originating item (and thus its source + permalink). Nothing is lost.

---

## 4. Implementation Plan

### Phase 1: Skeleton, Onboarding, Source Trait & Slack Source — ✅ built
*(`sqlite-vec` + `fastembed` deferred to Phase 2 where embeddings/graph actually start, to keep the Phase-1 build lean.)*
1. Cargo project: `reqwest`, `tokio`, `rusqlite` (bundled), `serde`, `ratatui`/`crossterm`, `directories`, `clap`, `chrono`, `async-trait`.
2. Config/db bootstrap + first-run detection.
3. Define the `Source` trait + normalized `Item`/`Stream`/`Cursor` types.
4. Implement `SlackSource`: `conversations.list` (streams), `conversations.history` forward-only delta (fetch), `test_connection`.
5. Onboarding wizard (welcome → models → add Slack + test → schedule → done).
6. Store normalized items in `raw_items`; per-(source,stream) cursors in `sync_state`.

### Phase 2: Graph Extraction & Consolidation — ✅ built
*BGE-M3 runs via fastembed's dedicated `Bgem3Embedding` API (dense 1024-dim, INT8). fastembed/`ort` pinned to rustls (no OpenSSL). Edge mentions use coarse provenance (newest item in the batch) since the LLM doesn't cite a specific message — refine later. Added `aiss config get/set/list` and `aiss reprocess` for iteration.*
1. Gemini chat client + local `fastembed-rs` embedder (`bge-m3`).
2. Structured JSON extraction schema for nodes/edges.
3. One extraction call per stream per sync over the new-item batch; ignore noise.
4. Consolidation: local embed → `sqlite-vec` similarity → Gemini same-or-not.
5. Graph writes: upsert nodes, append `edge_mentions`, update `graph_edges` counters + canonical pointer.

### Phase 2.5: Slack username resolution — ✅ built
*`users.list` cached once per sync (needs `users:read`); authors and `<@U…>`/`<#C…>`/link tokens resolved to readable names. Dev helpers: `aiss reset`, `aiss reauth <token>`.*

### Phase 3: TUI & Query Engine — ✅ built
*Query engine: embed question → `sqlite-vec` KNN top-15 nodes → 1-hop edge neighborhood (canonical mention + channel) → Gemini synthesis with `[F#]` citations parsed back to sources. TUI: 4-view ratatui app (Dashboard stats / Ask / Explorer / Settings with live schedule edit). Palette consts duplicated from onboarding — candidate to DRY into a shared theme module.*
1. Local graph traversal queries.
2. LLM answer synthesis (graph neighborhood → Gemini → cited answer with source permalinks).
3. `ratatui` views:
   - **Dashboard:** sync status per source, stats (sources, streams, nodes, edges, items).
   - **Search/Query:** ask a question, see synthesized answer + sources.
   - **Explorer:** browse recent topics, decisions, participants.
   - **Settings / Sources:** add/remove sources, rotate tokens, edit models & cadence.

### Phase 4: Scheduling & CLI — ✅ built
*Cron-based (`aiss schedule apply/status`), driven by `config.schedule`; onboarding + the Settings ←/→ editor refresh it automatically. Managed via a `# aissistant (managed)` tag so other crontab lines are preserved. Cadences: 15m/1h/6h/1d/manual.*
1. `aiss sync` one-shot path; onboarding/Settings install the cron entry.
2. `aiss ask "..."` headless query.

### Bonus: Browser graph (Obsidian-style)
*`aiss graph` (and `g` in the TUI) generate a self-contained `graph.html` (vis-network, force-directed, type-colored, legend, themed) into the data dir and open it in the default browser. Pre-generated when the TUI launches.*

### Bonus: Themes
*Shared `theme.rs` with 6 palettes (Ayu=default, Catppuccin, Tokyo Night, Gruvbox, Nord, Dracula). Wizard, dashboard, and browser graph all read from it. Live switch in Settings (↑/↓); persisted in `config.theme`.*

### Bonus: Dual provenance (summary + verbatim quote)
*`edge_mentions` stores both an LLM `context` summary and a verbatim `quote`; the query engine sends both so the model answers with a paraphrase or exact words depending on how the question is phrased.*

---

## 5. SQLite Schema Design

```sql
-- Configurable values, editable from Settings
CREATE TABLE config (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Seeds:
--   ('chat_model', 'gemini-3-flash-preview')   -- cloud
--   ('embedding_model', 'bge-m3')              -- local via fastembed-rs
--   ('embedding_dims', '1024')
--   ('similarity_threshold', '0.80')

-- Registered sources (one row per configured integration)
CREATE TABLE sources (
    id         TEXT PRIMARY KEY,    -- e.g. 'slack:T0XXXX' (workspace), 'gmail:me'
    kind       TEXT NOT NULL,       -- 'slack', 'gmail', 'jira', ...
    label      TEXT NOT NULL,       -- human name shown in the TUI
    config     TEXT,                -- non-secret per-source settings (JSON); secrets in keyring
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL
);

-- Forward-only cursors, per source + stream
CREATE TABLE sync_state (
    source_id     TEXT NOT NULL,
    stream_id     TEXT NOT NULL,    -- channel / label / project / folder
    last_cursor   TEXT NOT NULL,    -- opaque per source (Slack ts, Gmail historyId, ...)
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (source_id, stream_id)
);

-- Normalized raw items from any source
CREATE TABLE raw_items (
    source_id            TEXT NOT NULL,
    stream_id            TEXT NOT NULL,
    external_id          TEXT NOT NULL,   -- message ts / email id / issue key
    author               TEXT,
    timestamp            TEXT,
    text                 TEXT,
    permalink            TEXT,
    raw_json             TEXT,
    processed_for_graph  INTEGER DEFAULT 0,
    PRIMARY KEY (source_id, stream_id, external_id)
);
CREATE INDEX idx_items_unprocessed ON raw_items(processed_for_graph);

-- Graph nodes (embedding in node_vectors below)
CREATE TABLE graph_nodes (
    id          TEXT PRIMARY KEY,   -- 'user:U12345', 'topic:auth'
    type        TEXT NOT NULL,      -- 'User', 'Topic', 'Decision', 'Task'
    name        TEXT NOT NULL,
    description TEXT,
    updated_at  TEXT NOT NULL
);
CREATE INDEX idx_nodes_type ON graph_nodes(type);

-- Vector index via sqlite-vec
CREATE VIRTUAL TABLE node_vectors USING vec0(
    node_id   TEXT PRIMARY KEY,
    embedding FLOAT[1024]   -- bge-m3 output dimension
);

-- Canonical relationship between two nodes
CREATE TABLE graph_edges (
    source_id            TEXT,            -- node id (not to be confused with sources.id)
    target_id            TEXT,
    type                 TEXT NOT NULL,   -- 'AGREED_ON', 'TALKED_ABOUT', 'ASSIGNED_TO'
    mention_count        INTEGER NOT NULL DEFAULT 1,
    first_seen           TEXT NOT NULL,
    last_seen            TEXT NOT NULL,
    canonical_mention_id INTEGER,
    PRIMARY KEY (source_id, target_id, type),
    FOREIGN KEY(source_id) REFERENCES graph_nodes(id) ON DELETE CASCADE,
    FOREIGN KEY(target_id) REFERENCES graph_nodes(id) ON DELETE CASCADE
);
CREATE INDEX idx_edges_target ON graph_edges(target_id);

-- Every observed occurrence of an edge = full history, linked back to its item
CREATE TABLE edge_mentions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id    TEXT NOT NULL,           -- node id
    target_id    TEXT NOT NULL,           -- node id
    type         TEXT NOT NULL,
    context      TEXT,
    is_decision  INTEGER DEFAULT 0,
    item_source  TEXT NOT NULL,           -- -> raw_items (source_id,
    item_stream  TEXT NOT NULL,           --    stream_id,
    item_external_id TEXT NOT NULL,       --    external_id)
    created_at   TEXT NOT NULL,
    FOREIGN KEY(source_id, target_id, type)
        REFERENCES graph_edges(source_id, target_id, type) ON DELETE CASCADE
);
CREATE INDEX idx_mentions_edge ON edge_mentions(source_id, target_id, type);
```

---

## 6. Open Items / Decisions Still To Make
* **Binary/command name:** working name `aiss` — confirm.
* **Scheduling mechanism:** cron vs systemd timer vs built-in daemon (offer all, pick a sensible default per platform). *(Phase 4; wizard currently just records the cadence in `config.schedule`.)*
* ✅ **Secret storage — DECIDED:** plaintext in the DB (`sources.secret`, and `config.chat_api_key` for the Gemini key). Single-user local machine; keeps everything in one backup-able file and works from cron with no session bus. Dropped the `keyring` dependency.
* ✅ **Single source of truth — DECIDED:** no `config.toml`. The SQLite DB holds config kv, sources, cursors, and items. First-run = DB missing or `sources` empty.
* **Slack auth:** confirm token type + exact scopes (Phase 1 assumes `xoxp` user token).
* **Node identity across sources:** is `user:U12345` (Slack) the same person as a Gmail sender? Cross-source identity merging is a future enhancement, not Phase 1.
* **"Most relevant" rule:** latest-mention default; decide if `is_decision` always wins over recency.
* **Similarity threshold:** start 0.80, tune later.
* **5080 CUDA:** confirm `fastembed-rs`/`ort` GPU on Blackwell (CUDA 12.8+); else CPU.
```
