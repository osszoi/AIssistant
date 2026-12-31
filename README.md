# aissistant

![aissistant](images/banner.png)

> A local-first, multi-source **GraphRAG** memory system — your "second brain" as a single Rust binary.

`aissistant` continuously ingests your activity from external sources, distills it into a **knowledge graph** using an LLM, embeds that knowledge **locally on your machine**, and lets you ask natural-language questions that are answered by combining your private graph with **live tool calls** to systems you already use (`jira`, `gh`, `gcloud`, `kubectl`, Confluence).

Everything is stored in a single SQLite database on your disk. Embeddings are computed locally. The only data that ever leaves your machine is the chat text you deliberately send to the configured LLM (Google Gemini) for understanding and answering.

---

## Table of contents

1. [Design philosophy](#design-philosophy)
2. [Feature overview](#feature-overview)
3. [System architecture](#system-architecture)
4. [The binary & module map](#the-binary--module-map)
5. [Data model](#data-model)
6. [On-disk storage layout](#on-disk-storage-layout)
7. [Ingestion: the Source abstraction & forward-only sync](#ingestion-the-source-abstraction--forward-only-sync)
8. [The extraction pipeline (two-stage + enrichment)](#the-extraction-pipeline-two-stage--enrichment)
9. [Embeddings: what, why, how, stored where](#embeddings-what-why-how-stored-where)
10. [Entity consolidation (deduplication)](#entity-consolidation-deduplication)
11. [The knowledge graph: nodes, edges, mentions, provenance](#the-knowledge-graph-nodes-edges-mentions-provenance)
12. [The query engine (agentic GraphRAG)](#the-query-engine-agentic-graphrag)
13. [The tool system (live, read-only CLI/API access)](#the-tool-system-live-read-only-cliapi-access)
14. [Extending aissistant](#extending-aissistant)
15. [Scheduling (background sync)](#scheduling-background-sync)
16. [The TUI](#the-tui)
17. [CLI reference](#cli-reference)
18. [Configuration keys](#configuration-keys)
19. [Security model](#security-model)
20. [Building & running](#building--running)
21. [Roadmap](#roadmap)
22. [Limitations & non-goals](#limitations--non-goals)

---

## Design philosophy

| Principle | What it means in practice |
|---|---|
| **Local-first** | Single SQLite file is the *only* source of truth. No server, no cloud DB, no `config.toml`. Embeddings run on-device. |
| **Single binary** | One executable, `aiss`, is the CLI, the background sync daemon (via cron), *and* the TUI. |
| **GraphRAG, not flat RAG** | Knowledge is stored as a typed graph (entities + relations), not a pile of text chunks. Retrieval is graph-aware: vector search finds *nodes*, then we traverse *edges* for facts. |
| **Provenance everywhere** | Every fact links back to the exact source message it came from, with both an LLM summary *and* a verbatim quote. |
| **Memory + ground truth** | The graph is long-term *memory* (who/what/relationships). Live **tools** fetch *current* ground truth (the actual ticket keys, PR status, cluster state) on demand. The answer fuses both. |
| **Forward-only** | Sync never backfills history. A newly-seen stream is seeded "from now"; only new activity is ingested. |

---

## Feature overview

- **Multi-source ingestion** behind a uniform `Source` trait — including Slack threads and **reactions interpreted as stances** (a checkmark on a proposal = that person agreed).
- **Two-stage + enrichment LLM extraction**: pre-filter → segment → *enrich with live tools* → categorize into graph, with an **ensemble context window** (time + last-N + semantic) that survives async / cross-timezone replies.
- **Local BGE-M3 embeddings** (1024-dim, INT8-quantized) via `fastembed`, indexed with **`sqlite-vec`**.
- **Automatic entity consolidation** (vector KNN + cosine thresholds + LLM adjudication).
- **Agentic answering**: Gemini may call your real CLIs/APIs (read-only, ≤3 calls) to enrich answers.
- **Interactive force-directed graph** rendered to a self-contained HTML file (vis-network) opened in your browser.
- **Themed terminal UI** (ratatui) with an onboarding wizard, dashboard, ask view, explorer, and settings.
- **Cron-based background sync** managed by the binary itself.

---

## System architecture

```mermaid
flowchart TB
    subgraph External["External systems"]
        SOURCES[Source APIs]
        GEMINI[Google Gemini API]
        CLIS["Local CLIs / APIs<br/>jira · gh · gcloud · kubectl · Confluence"]
    end

    subgraph Binary["aiss (single Rust binary)"]
        direction TB
        CLI[clap CLI]
        TUI["TUI (ratatui)<br/>onboarding · dashboard"]
        SYNC[sync engine]
        SRC["Source trait<br/>implementations"]
        GRAPH[graph extraction pipeline]
        EMBED["Embedder<br/>(BGE-M3, local)"]
        GEM[Gemini client]
        TOOLS["tool runner<br/>(read-only gate)"]
        QUERY[query engine]
        WEBG[web graph generator]
        SCHED[cron scheduler]
    end

    subgraph Disk["On disk (XDG dirs)"]
        DB[(SQLite + sqlite-vec)]
        MODELS[(BGE-M3 model cache)]
        HTML[(graph.html)]
    end

    CLI --> SYNC & QUERY & TUI & SCHED & WEBG
    SYNC --> SRC --> SOURCES
    SYNC --> GRAPH
    GRAPH --> GEM --> GEMINI
    GRAPH --> EMBED --> MODELS
    GRAPH --> TOOLS --> CLIS
    QUERY --> EMBED
    QUERY --> GEM
    QUERY --> TOOLS --> CLIS
    SYNC --> DB
    GRAPH --> DB
    QUERY --> DB
    WEBG --> DB
    WEBG --> HTML
    SCHED --> CRON[crontab]
```

---

## The binary & module map

The crate produces one binary, `aiss` (`Cargo.toml` → `[[bin]] name = "aiss"`). `#[tokio::main]` async runtime throughout.

| Module | Responsibility |
|---|---|
| `main.rs` | clap CLI; dispatches subcommands; bare `aiss` launches the TUI (onboarding if no sources, else dashboard). |
| `paths.rs` | XDG path resolution via the `directories` crate. |
| `db/` | Connection bootstrap, `sqlite-vec` registration, schema migration, config get/set. |
| `source/` | The `Source` trait and its implementations. Normalizes external messages into `Item`s. |
| `sync.rs` | Forward-only sync loop; per-stream cursors; inserts `raw_items`. |
| `embed.rs` | Local BGE-M3 embedder; produces L2-normalized 1024-dim vectors. |
| `gemini.rs` | Gemini REST client: structured JSON extraction, segmentation, and the **agentic tool-calling loop**. |
| `tools/` | Tool registry, **read-only validation gate**, argv execution, Jira env injection, Confluence REST. |
| `graph/` | The extraction pipeline + entity consolidation + edge writing. |
| `query.rs` | Retrieval + agentic answer synthesis + citation parsing. |
| `schedule.rs` | Cron management (`crontab -l` / `crontab -`). |
| `webgraph.rs` | Generates the interactive vis-network `graph.html`. |
| `theme.rs` | Theme registry (6 themes) + color accessors used by TUI and HTML. |
| `tui/` | `onboarding.rs` (setup wizard) and `dashboard.rs` (4-view app). |

---

## Data model

All persistence is plain SQLite, except the vector index which is a `sqlite-vec` `vec0` **virtual table**. Schema is applied incrementally (`schema_v1.sql` → `v2` → `v3`) plus idempotent `ADD COLUMN` migrations.

```mermaid
erDiagram
    config {
        TEXT key PK
        TEXT value
    }
    sources {
        TEXT id PK "kind:account-id"
        TEXT kind "source type"
        TEXT label
        TEXT config "JSON, non-secret"
        TEXT secret "auth token (plaintext)"
        INTEGER enabled
        TEXT created_at
    }
    sync_state {
        TEXT source_id PK
        TEXT stream_id PK
        TEXT last_cursor
        TEXT updated_at
    }
    streams {
        TEXT source_id PK
        TEXT stream_id PK
        TEXT name "human-readable"
    }
    raw_items {
        TEXT source_id PK
        TEXT stream_id PK
        TEXT external_id PK
        TEXT author
        TEXT timestamp
        TEXT text
        TEXT permalink
        TEXT raw_json
        INTEGER processed_for_graph
    }
    graph_nodes {
        TEXT id PK "topic:auth"
        TEXT type "Topic|Person|Decision|Task"
        TEXT name
        TEXT description
        TEXT updated_at
    }
    node_vectors {
        TEXT node_id PK
        FLOAT1024 embedding "vec0 virtual table"
    }
    graph_edges {
        TEXT source_id PK,FK
        TEXT target_id PK,FK
        TEXT type PK "UPPER_SNAKE verb"
        INTEGER mention_count
        TEXT first_seen
        TEXT last_seen
        INTEGER canonical_mention_id FK
    }
    edge_mentions {
        INTEGER id PK
        TEXT source_id
        TEXT target_id
        TEXT type
        TEXT context "LLM summary"
        TEXT quote "verbatim"
        INTEGER is_decision
        TEXT item_source
        TEXT item_stream
        TEXT item_external_id "provenance"
        TEXT created_at
    }

    sources ||--o{ sync_state : "tracks position in"
    sources ||--o{ streams : "exposes"
    sources ||--o{ raw_items : "produces"
    graph_nodes ||--|| node_vectors : "embedded as"
    graph_nodes ||--o{ graph_edges : "source/target of"
    graph_edges ||--o{ edge_mentions : "evidenced by"
    edge_mentions }o--|| raw_items : "cites"
```

### Table-by-table

- **`config`** — key/value store. Holds model names, embedding dims, similarity threshold, theme, the user's name, and all API secrets (plaintext, see [Security model](#security-model)).
- **`sources`** — one row per connected account, identified as `kind:account-id`. `secret` holds the auth token.
- **`sync_state`** — per `(source, stream)` opaque cursor marking the last-ingested position. The cursor's format is private to each source (a message id, an API change token, a timestamp, …); the engine never interprets it.
- **`streams`** — caches human-readable names (channel names, `dm:USER`) for citations and the dashboard.
- **`raw_items`** — the normalized, immutable message log. `processed_for_graph` is the extraction watermark. `(source_id, stream_id, external_id)` is the natural key, so re-ingesting a message is an idempotent `INSERT OR IGNORE`.
- **`graph_nodes`** — typed entities (`Topic`, `Person`, `Decision`, `Task`). ID is a slug like `person:alex`.
- **`node_vectors`** — the `vec0` virtual table holding the 1024-dim embedding for each node, keyed by `node_id`. This is the vector index queried for KNN.
- **`graph_edges`** — the **canonical** relation between two nodes, deduplicated by `(source, target, type)`. `mention_count` counts how many times the relation was observed; `canonical_mention_id` points at the single "best" supporting mention.
- **`edge_mentions`** — the **full history**: every individual observation of an edge, each with its own summary (`context`), verbatim `quote`, decision flag, and **provenance** (`item_source`, `item_stream`, `item_external_id`) pointing back to the exact `raw_items` row.

> The split between `graph_edges` (canonical, one row per relation) and `edge_mentions` (append-only, one row per observation) is what lets the system both *summarize* a relationship and *drill down* to every piece of evidence behind it.

---

## On-disk storage layout

Paths come from the `directories` crate (`ProjectDirs::from("", "", "aissistant")`), so they follow each platform's conventions. On Linux:

| Artifact | Location |
|---|---|
| SQLite database | `~/.local/share/aissistant/aissistant.db` |
| Interactive graph HTML | `~/.local/share/aissistant/graph.html` |
| BGE-M3 model cache | `~/.cache/aissistant/` |

SQLite runs in **WAL** mode with `foreign_keys = ON`. The `sqlite-vec` extension is registered globally (via `sqlite3_auto_extension`) before any connection opens, so `vec0` is available to every query.

---

## Ingestion: the Source abstraction & forward-only sync

### The `Source` trait

Every backend implements one small async trait, which keeps the sync engine source-agnostic:

```rust
pub struct Item {
    pub stream_id: String,
    pub external_id: String,     // stable per-source message id
    pub author: Option<String>,
    pub timestamp: String,
    pub text: String,            // entities already resolved (e.g. <@U123> → @name)
    pub permalink: Option<String>,
    pub raw_json: String,
    pub thread_id: Option<String>, // groups a message with its thread (None = top-level)
}

pub type Cursor = String;        // opaque position marker, defined by each source

#[async_trait]
pub trait Source: Send + Sync {
    async fn streams(&self) -> Result<Vec<Stream>>;
    async fn fetch(&self, stream: &Stream, cursor: Option<&Cursor>) -> Result<Fetched>;
    async fn test_connection(&self) -> Result<String>;
}
```

A source implementation is responsible for translating its backend into this uniform shape: enumerating the `Stream`s available on the account, paginating each stream's history forward from an opaque `Cursor`, and **normalizing** every message into an `Item` — resolving backend identifiers to human-readable names, discarding system/non-content events, and rewriting backend-specific markup into plain text. The sync engine and everything downstream depend only on the trait, never on a concrete backend.

**Threads & reactions (Slack).** The Slack source pulls both the channel timeline (`conversations.history`) *and* in-thread replies (`conversations.replies` for each thread touched in the window) — `history` alone never returns regular thread replies, so without this they'd be invisible. Each reply carries its `thread_id` so the context window can scope to the thread. **Reactions** are folded into the reacted-to message's `text` as a plain-language line (`[reactions on this message: :white_check_mark: from Ana, Bob]`). This keeps the graph layer source-agnostic — it only ever sees text — while letting the extractor interpret a reaction's *meaning* (a checkmark on a proposal = that person agreed) rather than storing the emoji itself. See [Stage 2](#stage-2--extract-geminiextract).

**Canvases & huddle notes (Slack).** Canvas/huddle-note content never lives in `message.text` — it's a separate `quip` document. When a message carries a canvas file, the source fetches its `url_private` (requires the `files:read` scope) and flattens the returned HTML into text (headings, bullets, `@user` mentions resolved) which is appended to the message so the extractor can read it. This is how AI huddle-notes (demo summaries, decisions, action items) reach the graph.

> **Known limitation:** thread expansion only fires for threads whose **root** appears in the current sync window. A brand-new reply to a thread whose root is older than the cursor won't be picked up (Slack's `conversations.history` doesn't resurface old roots). Catching those needs the Events API or a periodic thread re-scan — see [Roadmap](#roadmap).

### Forward-only sync

```mermaid
sequenceDiagram
    participant S as sync::run_sync
    participant Src as Source impl
    participant DB as SQLite

    S->>DB: list enabled sources
    loop each source
        S->>Src: streams()
        loop each stream
            S->>DB: upsert stream name
            S->>DB: get cursor for (source, stream)
            alt first time seeing this stream
                S->>DB: seed cursor = now()
                Note over S,DB: no backfill — skip to next stream
            else known stream
                S->>Src: fetch(stream, cursor)
                Src-->>S: items + new cursor
                loop each item
                    S->>DB: INSERT OR IGNORE raw_items (processed_for_graph = 0)
                end
                S->>DB: advance cursor
            end
        end
    end
```

A brand-new stream is **seeded at the current time** and skipped on its first pass, so history is never bulk-imported — only activity that happens after you connect is remembered. New rows land with `processed_for_graph = 0`, queuing them for extraction.

---

## The extraction pipeline (two-stage + enrichment)

This is the heart of the system. `cmd_sync` (and `aiss reprocess`) call `graph::process`, which groups unprocessed `raw_items` by `(source, stream)` and runs each batch through the pipeline below.

```mermaid
flowchart TD
    A[Unprocessed raw_items<br/>grouped by source+stream] --> B[Local pre-filter<br/>drop empty / emoji-only / tiny chatter]
    B --> C{Any candidates left?}
    C -- no --> Z[mark batch processed]
    C -- yes --> D["Build context window<br/>time + last-N + semantic, thread/channel scoped<br/>(read-only background)"]
    D --> E["STAGE 1 · segment()<br/>Gemini: split into coherent segments,<br/>flag is_noise, return real message IDs"]
    E --> F{For each<br/>non-noise segment}
    F --> G["STAGE 1.5 · enrich()<br/>Agentic tool loop, max 3 calls<br/>(jira/gh/gcloud/kubectl/confluence)<br/>→ 'context notes' text"]
    G --> H["STAGE 2 · extract()<br/>Gemini structured JSON:<br/>entities + relations + summary + quote"]
    H --> I["Consolidate each entity<br/>(embed → KNN → merge/new)"]
    I --> J["Attribute each relation:<br/>find message containing the quote<br/>→ real provenance + validated quote"]
    J --> K[Write graph_edges + edge_mentions]
    K --> F
    F -- done --> Z
```

### Stage 0 — Local pre-filter (free, no LLM)

`is_local_noise` drops messages that are empty, emoji-only (`:shortcode:` stripping), or a single tiny chatter word (`ok`, `lol`, `thanks`, `jaja`, …). This trims obvious junk before spending any tokens.

### Context window (ensemble retrieval)

Before segmenting, the pipeline gathers **read-only background** — earlier messages from the same stream, never re-extracted or marked processed — so Stage 1 can make sense of conversations that started before this batch. A pure time window breaks for async work (someone replies in a different timezone hours or a day later, outside any fixed minute-window), so the context is built by **three retrievers, unioned and deduped**:

1. **Time** — messages in the last `context_window_minutes` (default 30) before the batch. Good for dense bursts.
2. **Recent (last-N)** — the last `context_recent_count` (default 30) messages, bounded by `context_age_cap_days` (default 7). Immune to time gaps — this is what links a reply to the message it answers when they're hours apart.
3. **Semantic** — the `context_semantic_topk` (default 5) messages most similar to the batch, via per-message embeddings in `item_vectors` (see below). Surfaces an older thread on the same topic that the other two would miss.

Scope follows the batch: if every new message is a **thread reply** (same `thread_id`), context is pulled from that thread; otherwise from the **channel timeline** (`thread_id IS NULL`). The union is sorted chronologically and capped at 100 lines. All four counts are config-table keys, editable via `aiss config set` or the **Settings** tab.

Per-message embeddings live in the `item_vectors` vec0 table, written for each processed message and pruned past `item_vector_retention_days` (default 1095 — three years) so the index doesn't grow without bound.

### Stage 1 — Segment & clean (`gemini.segment`)

Gemini receives the context window plus the new messages (each line prefixed with its **real message ID**). It returns coherent **segments**, each carrying the list of message IDs it contains and an `is_noise` flag. On API failure the batch falls back to a single segment so nothing is lost. Returned IDs are validated against the batch — invented IDs are discarded.

### Stage 1.5 — Enrichment (the agentic step)

For each non-noise segment, an **agentic tool loop** runs (`generate_with_tools`, capped at **3 tool calls**). The model may call your live tools to resolve references the chat alone can't pin down — e.g. *"the tickets Grace created"* → `jira issue list --jql reporter = "Grace"`. It then emits a short plain-text **context notes** block (or `NONE`). Those notes are appended to the transcript fed to Stage 2, so extraction sees ground truth (actual ticket keys, PR numbers, statuses), not just chat.

> This sidesteps a real API constraint: Gemini cannot simultaneously force a JSON schema *and* call functions. Keeping enrichment (free-form + tools) separate from extraction (structured JSON) cleanly resolves it.

### Stage 2 — Extract (`gemini.extract`)

A structured-output call (`responseSchema` + `responseMimeType: application/json`) returns:

```jsonc
{
  "entities": [
    { "ref": "e1", "type": "Person", "name": "Alex", "description": "..." }
  ],
  "relations": [
    {
      "source": "e1", "target": "e2", "type": "WORKING_ON",
      "context": "one-line summary of the supporting message",
      "quote":   "the verbatim words from the message",
      "is_decision": false
    }
  ]
}
```

`ref` is a transient handle linking relations to entities *within this one call*; it is mapped to durable node IDs during consolidation.

**Reactions become stances.** When a message carries a `[reactions on this message: …]` line, the extract prompt treats a *meaningful* reaction (✅, 👍, …) as the reactor's stance on that message's subject and emits a relation from that person to the relevant topic/decision — exactly as if they'd typed "agreed". The stored fact captures the **meaning** (`context` = "Ana agreed to the proposal") and anchors the `quote` to the verbatim text of the message they reacted to, never the emoji. Stance-less reactions (😂, 👀, …) are ignored. This is why a checkmark from two teammates on a "postpone the meeting?" message connects both of them to that decision, the same way a typed reply would.

### Provenance attribution & quote validation

For each relation, `attribute()` searches the segment's messages for one whose text **contains the verbatim quote**:

- **Found** → the fact is attributed to *that* message's `external_id`, and the quote is kept. This is true, message-level provenance.
- **Not found** → the quote is **dropped** (the LLM is not trusted to have quoted accurately) and the fact falls back to the newest message in the segment with an empty quote.

This is a deliberate correctness guarantee: a stored `quote` is always a real substring of a real message.

---

## Embeddings: what, why, how, stored where

### What

Each **graph node** (not each raw message) is embedded into a **1024-dimensional dense float vector** using **BGE-M3** (`Bgem3Model::BGEM3Q` — the INT8-quantized variant) via the `fastembed` crate. The text embedded is `"{name}: {description}"` (or just the name if there's no description).

### Why local

Embeddings are computed entirely on-device (CPU). No node text is sent anywhere to be embedded — only the chat sent to Gemini for *understanding/answering* leaves the machine. The model is downloaded once into `~/.cache/aissistant/` (first run, ~1–2 min) via rustls-secured HuggingFace fetch.

### How: the mathematics

This is the core of the retrieval engine, so it is worth doing precisely.

#### The vector space

The embedding model is a map

$$
\phi : \text{text} \longrightarrow \mathbb{R}^{d}, \qquad d = 1024,
$$

learned so that **semantic similarity corresponds to geometric proximity**: texts with related meaning map to nearby points. Each graph node is embedded once, from the string `"{name}: {description}"`, giving a point $x = \phi(\text{node}) \in \mathbb{R}^{1024}$.

#### Normalization onto the unit hypersphere

Immediately after embedding, every vector is **L2-normalized**:

$$
\hat{x} = \frac{x}{\lVert x \rVert_2}, \qquad \lVert x \rVert_2 = \sqrt{\sum_{i=1}^{d} x_i^{2}}, \qquad \text{so } \lVert \hat{x} \rVert_2 = 1.
$$

```rust
fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 { for x in v.iter_mut() { *x /= norm; } }   // guard: leave a zero vector untouched
}
```

This projects all embeddings onto the unit hypersphere $S^{d-1} = \{ u \in \mathbb{R}^d : \lVert u \rVert_2 = 1 \}$. The geometric payoff is that the **inner product becomes the cosine of the angle** between the two directions:

$$
\langle \hat{a}, \hat{b} \rangle = \lVert \hat{a} \rVert\, \lVert \hat{b} \rVert \cos\theta = \cos\theta .
$$

So on the unit sphere, "dot product", "cosine similarity", and "angular closeness" are the same quantity — direction is all that matters, magnitude is normalized away.

#### Cosine ↔ Euclidean distance (the identity the index relies on)

`sqlite-vec` ranks neighbors by **Euclidean (L2) distance**, not cosine. Expanding the squared distance via the inner product:

$$
\lVert a - b \rVert_2^{2}
= \langle a-b,\; a-b \rangle
= \lVert a \rVert^{2} - 2\langle a, b \rangle + \lVert b \rVert^{2}.
$$

For two **unit** vectors $\lVert a \rVert = \lVert b \rVert = 1$, this collapses to a function of the angle alone:

$$
\lVert a - b \rVert_2^{2} = 1 - 2\cos\theta + 1 = 2\,(1 - \cos\theta),
$$

which inverts to the formula the code uses:

$$
\boxed{\;\cos\theta = 1 - \tfrac{1}{2}\lVert a - b \rVert_2^{2}\;}
$$

```rust
let cos = 1.0 - (dist * dist) / 2.0;   // dist = Euclidean distance returned by sqlite-vec
```

The ranges line up cleanly: as $\cos\theta$ sweeps $[-1, 1]$, the distance $\lVert a-b\rVert_2$ sweeps $[\,2, 0\,]$ — identical points are at distance $0$, antipodal directions at distance $2$.

#### Why KNN-by-distance returns the cosine-nearest nodes

Define $g(c) = \sqrt{2(1-c)}$, the distance as a function of cosine $c=\cos\theta$. Its derivative

$$
g'(c) = \frac{-1}{\sqrt{2(1-c)}} < 0 \quad \text{for } c < 1
$$

is strictly negative, so $g$ is **strictly decreasing**: larger cosine ⇒ smaller distance, with no ties or inversions. Therefore the ordering of neighbors by *ascending L2 distance* is exactly the ordering by *descending cosine similarity*. A `sqlite-vec` L2 KNN query returns precisely the $k$ most cosine-similar nodes — we get cosine semantics "for free" from a Euclidean index, and the $\cos = 1 - \tfrac12 d^2$ conversion is only needed afterwards to compare against human-set thresholds.

#### A note on quantization

`BGEM3Q` is an **INT8-quantized** build of BGE-M3: its weights/activations are stored and computed as 8-bit integers via an affine map $x \approx s\,(q - z)$ (scale $s$, zero-point $z$, $q \in \{-128,\dots,127\}$), which cuts the model's memory footprint roughly 4× and speeds up CPU inference. The *emitted* embedding is still a real-valued vector, which we then normalize and store as `FLOAT[1024]`. Quantization introduces a small perturbation $\varepsilon$ to each vector; because cosine is continuous and the vectors are re-normalized, its effect on similarity scores is bounded and in practice negligible (well below the threshold gaps used for merging).

#### Retrieval complexity

`sqlite-vec` performs an **exact brute-force scan** — it computes the distance to every stored vector, an $O(N \cdot d)$ operation per query for $N$ nodes of dimension $d$. This is exact (no approximate-nearest-neighbor recall loss) and entirely adequate at personal-knowledge-graph scale; an ANN index would only become necessary at very large $N$.

### Stored where

In the `node_vectors` `vec0` virtual table (`embedding FLOAT[1024]`, keyed by `node_id`). The vector is serialized to a JSON array string and bound as the parameter; `sqlite-vec` indexes it for fast KNN.

### Used for

1. **Consolidation** — deciding whether a freshly-extracted entity is the same as an existing node (KNN, `k = 5`).
2. **Retrieval** — at query time, the *question* is embedded and matched against all node vectors (KNN, `k = 15`) to find the entry points into the graph.

---

## Entity consolidation (deduplication)

Newly extracted entities must be reconciled against the existing graph so that "Alex", "@alex", and "Alex Smith" collapse into one node. `consolidate()` does this with a vector-first, LLM-assisted ladder:

```mermaid
flowchart TD
    A[New entity: name + description + type] --> B[Embed → unit vector]
    B --> C[sqlite-vec KNN: 5 nearest node_vectors]
    C --> D{For each candidate}
    D --> E{Same node type?}
    E -- no --> D
    E -- yes --> F[cos = 1 − dist²/2]
    F --> G{cos ≥ 0.95?}
    G -- yes --> M[MERGE: reuse existing node]
    G -- no --> H{cos ≥ similarity_threshold<br/>default 0.80?}
    H -- no --> D
    H -- yes --> I["Ask Gemini: same real-world entity?"]
    I -- yes --> M
    I -- no --> D
    D -- no match --> N["CREATE new node<br/>+ insert vector"]
```

- **cos ≥ 0.95** → automatic merge (`AUTO_MERGE_COS`).
- **threshold ≤ cos < 0.95** → ask Gemini `same_entity()` to adjudicate (a cheap yes/no structured call).
- **otherwise** → mint a new node (`{type}:{slug(name)}`, de-duplicated with a numeric suffix) and insert its vector.

#### Thresholds as distances

The cutoffs are expressed in cosine, but the index speaks Euclidean distance. Using $d = \sqrt{2(1 - \cos\theta)}$ from the [embedding math](#how-the-mathematics), the bands correspond to concrete radii on the unit sphere:

| Cosine $\cos\theta$ | Euclidean distance $d$ | Angle $\theta$ | Decision band |
|---|---|---|---|
| $1.00$ | $0.000$ | $0°$ | identical direction |
| $0.95$ | $\sqrt{0.10} \approx 0.316$ | $\approx 18.2°$ | **auto-merge** at/above |
| $0.90$ | $\sqrt{0.20} \approx 0.447$ | $\approx 25.8°$ | LLM adjudication |
| $0.80$ | $\sqrt{0.40} \approx 0.632$ | $\approx 36.9°$ | **threshold** floor |
| $0.00$ | $\sqrt{2} \approx 1.414$ | $90°$ | orthogonal / unrelated |

So "auto-merge" means *within ~0.32 of each other on the unit sphere*, and the LLM is only consulted for the relatively narrow shell between radii $0.316$ and $0.632$ — close enough to be plausibly the same entity, not close enough to assume it.

Orphaned vectors (whose node was deleted) are tolerated and skipped during the scan.

---

## The knowledge graph: nodes, edges, mentions, provenance

A relation is written by `write_edge()` in two coordinated steps:

1. **Upsert the canonical edge** (`graph_edges`) keyed by `(source, target, type)`. On conflict it just bumps `mention_count` and `last_seen` — the relation itself isn't duplicated.
2. **Append a mention** (`edge_mentions`) recording this specific observation: its summary, validated quote, decision flag, timestamp, and the provenance triple `(item_source, item_stream, item_external_id)`.

### Choosing the canonical mention

`canonical_mention_id` on the edge points at the single "most relevant" mention, chosen by a simple, stable rule:

- A **decision** mention always wins (and is kept against later non-decisions).
- Otherwise, the **latest** non-decision mention replaces the previous one.

So when the graph is summarized, decisions surface preferentially, and absent a decision you get the most recent evidence.

Relation `type` is an `UPPER_SNAKE` verb phrase (`AGREED_ON`, `ASSIGNED_TO`, `WORKING_ON`, `RESPONSIBLE_FOR`, …). Self-loops (`source == target`) and relations referencing unknown entities are dropped.

---

## The query engine (agentic GraphRAG)

`query::ask` answers a question by combining graph retrieval with optional live tool calls.

```mermaid
sequenceDiagram
    participant U as User question
    participant E as Embedder (local)
    participant V as node_vectors (sqlite-vec)
    participant G as graph_edges + edge_mentions
    participant L as Gemini (agentic loop)
    participant T as Tools (read-only)

    U->>E: embed(question)
    E->>V: KNN top 15 nodes
    V-->>U: matched node IDs
    loop each matched node
        U->>G: 1-hop edges + canonical mention
    end
    Note over U,G: build FACT block:<br/>F1, F2, … each with summary + quote + channel
    U->>L: prompt (persona + facts + question + tool offer, max 3 calls)
    loop until answer or budget spent
        L->>T: functionCall (e.g. jira issue list)
        T-->>L: functionResponse (stdout, ≤8KB)
    end
    L-->>U: answer text + tool trace
    Note over U: parse [F#] citations →<br/>attach summary/quote/channel
```

Steps in detail:

1. **Embed** the question and KNN the node index (`TOP_K_NODES = 15`) to find entry points.
2. **Traverse** one hop out from each node, joining `graph_edges` to its `canonical_mention_id` in `edge_mentions`, deduplicating identical rendered facts.
3. **Build a fact block** — each fact gets an `F#` label, the rendered relation (`A —TYPE→ B`), a `[decision]` marker, the originating channel, plus a `summary:` line and a `quote:` line.
4. **Persona injection** — if `user_name` is set, the prompt tells the model that first-person references (*I/me/my*) map to that person, so *"my pending tasks"* resolves to your node.
5. **Agentic synthesis** — the prompt is run through the tool loop (≤3 calls). The model is told to prefer the quote for exact-wording questions and the summary otherwise, to cite memory facts inline as `[F1]`, `[F2]`, and to state plainly anything that came from a live tool.
6. **Citation collection** — `[F#]` markers in the answer are parsed back into structured citations (fact, channel, summary, quote), shown beneath the answer in the CLI and TUI, alongside a "Ran live" trace of any tool calls.

---

## The tool system (live, read-only CLI/API access)

Rather than a generic MCP client, tools are thin, **explicitly allow-listed** wrappers over CLIs you already have authenticated, plus a direct Confluence REST reader. The model is exposed these as Gemini **function declarations**; when it calls one, the runner validates, executes, and returns the output.

### Available tools

| Tool | Backend | Allowed (read-only) operations |
|---|---|---|
| `kubectl` | `kubectl` CLI (ambient kubeconfig) | `get`, `describe`, `logs`, `top`, `explain`, `api-resources`, `api-versions`, `cluster-info`, `version` |
| `gh` | GitHub CLI (ambient auth) | `issue list/view/status`, `pr list/view/diff/checks/status`, `repo view/list`, `run list/view`, `release list/view`, `search …`, `api` (GET only) |
| `gcloud` | gcloud CLI (ambient auth) | any command containing a read verb (`list`/`describe`/`get-*`/`read`/`tail`) and **no** mutating verb |
| `jira` | `jira-cli` (env-injected creds) | `issue list/view`, `sprint list`, `epic list`, `board list`, `project list` |
| `confluence` | Confluence Cloud REST (reqwest) | `search <CQL>`, `get_page <id>`, `list_spaces` |

### The safety gate

```mermaid
flowchart LR
    A[model functionCall<br/>name + args list] --> B{known tool?}
    B -- no --> R[refused]
    B -- yes --> C{validate args<br/>read-only allow-list?}
    C -- no --> R
    C -- yes --> D{confluence?}
    D -- yes --> E[reqwest GET<br/>we build URL + method]
    D -- no --> F["argv exec (NO shell)<br/>tokio::process::Command"]
    E --> G[capture, 20s timeout, ≤8KB]
    F --> G
    G --> H[return output to model]
```

Key safety properties:

- **No shell, ever.** Commands run via `tokio::process::Command` with an explicit argv vector — there is no `bash -c`, so there is no shell-injection surface.
- **Read-only allow-list** per CLI, checked *before* execution. Mutating verbs (`create`, `delete`, `apply`, `set-iam-policy`, …) are rejected with a `refused: …` message handed back to the model.
- **Confluence URL/method are constructed by us**, never by the model — it only chooses a subcommand and supplies a CQL string or numeric page ID (validated).
- **20-second timeout** and **8 KB output cap** per call.
- **Credential isolation**: `jira` gets `JIRA_CONFIG_FILE` / `JIRA_API_TOKEN` injected from config; Confluence uses Basic auth from config. `gh`/`gcloud`/`kubectl` inherit your ambient environment.
- **Hard budget of 3 tool calls** per loop (both at answer-time and per enrichment segment). After the budget is spent, the tools are removed from the request so the model *must* produce a final answer.

### The agentic loop

`gemini.generate_with_tools` implements the standard function-calling exchange against `v1beta/generateContent`:

```mermaid
sequenceDiagram
    participant App
    participant Gemini
    participant Runner

    App->>Gemini: contents + tools(functionDeclarations) + toolConfig AUTO
    Gemini-->>App: parts[] (text and/or functionCall{name,id,args})
    alt has functionCall AND budget remains
        App->>App: append model turn to contents
        loop each call within budget
            App->>Runner: run(name, args)
            Runner-->>App: output
            App->>App: append functionResponse{name,id,response:{result}}
        end
        App->>Gemini: contents (with responses)
        Note over App,Gemini: loop again
    else no calls or budget spent
        Gemini-->>App: final text
    end
```

---

## Extending aissistant

The architecture has two primary extension points: **sources** (where memory comes from) and **enrichment tools** (where live ground truth comes from). Both are designed so that adding one touches only its own module — the sync engine, extraction pipeline, embeddings, graph, and query engine are all agnostic to which sources and tools exist.

### Adding a new source

A source is anything that produces a stream of messages. To add one, implement the `Source` trait and register its kind — no schema or pipeline changes are required.

1. **Implement the trait** in a new module under `src/source/`:

   ```rust
   #[async_trait]
   impl Source for MySource {
       async fn streams(&self) -> Result<Vec<Stream>> { /* enumerate channels/folders/etc. */ }
       async fn fetch(&self, stream: &Stream, cursor: Option<&Cursor>) -> Result<Fetched> {
           // page forward from `cursor`; return new Items + an advanced cursor
       }
       async fn test_connection(&self) -> Result<String> { /* verify creds */ }
   }
   ```

2. **Normalize into `Item`s.** This is the source's core job:
   - Set a **stable** `external_id` per message (used as the idempotency key and for provenance).
   - Populate `author`, `timestamp`, and a fully **resolved** `text` — convert backend identifiers (user IDs, channel refs, links) into human-readable text, and drop system/non-content events.
   - Define your `Cursor` format freely; the engine treats it as opaque.

3. **Expose an identity** — a `(source_id, label)` pair where `source_id` is `kind:account-id`. This becomes the row in `sources`.

4. **Register the kind** so the sync engine can construct it from a stored row, by adding an arm to `sync::build_source`:

   ```rust
   match reg.kind.as_str() {
       "my_source" => Ok(Box::new(MySource::new(token))),   // ← add this arm
       other       => Err(anyhow!("unknown source kind: {other}")),
   }
   ```

5. **Persist credentials** via `sync::register_source` (called from onboarding or `aiss reauth`), which writes the `sources` row with the (plaintext) `secret`.

That's it. From then on, `aiss sync` enumerates the new source's streams, seeds cursors forward-only, ingests `raw_items`, and the existing pipeline embeds, consolidates, and graphs them with no further changes.

### Adding a new enrichment tool

Tools are exposed to the LLM as function declarations and are used **automatically at both answer-time and enrichment** — you do not wire them into the query engine or the pipeline. Everything happens in `src/tools/`.

1. **Declare the tool** by adding an entry to `registry()`:

   ```rust
   Tool {
       name: "mytool",
       cli:  "mytool",        // the binary to exec, or a sentinel you branch on
       description: "What it does + the exact read-only operations the model may request.",
   }
   ```

   The `description` is the model's only guidance — be explicit about allowed operations and argument shape. Every tool takes a single `args: string[]` parameter (auto-generated in `declarations()`).

2. **Gate it to read-only** by adding a match arm to `validate()`. This is the security boundary — it runs *before* execution and must reject anything that mutates state:

   ```rust
   "mytool" => match args.first().map(String::as_str) {
       Some("list") | Some("get") | Some("describe") => Ok(()),
       other => Err(format!("mytool '{}' is not a read-only verb", other.unwrap_or(""))),
   },
   ```

3. **Execution is usually free.** If the tool is a CLI, `execute()` already runs it via argv (no shell), with a 20 s timeout and 8 KB output cap. If it needs injected credentials, add a branch like the `jira` env injection; if it's an HTTP API rather than a CLI (like `confluence`), add a method that builds the request yourself and branch to it in `run()` so the model never controls the URL or method.

4. **Register secrets** (if any) as config keys, and add their names to `SECRET_KEYS` in `main.rs` (and the TUI mask) so they're never printed.

Once declared and gated, the tool immediately becomes available to the agentic loop — the model may call it (within the 3-call budget) whenever it decides live data would help.

## Scheduling (background sync)

`aiss schedule apply` rewrites your user crontab, preserving all non-managed lines and replacing exactly one tagged line:

```
*/15 * * * * /path/to/aiss sync >/dev/null 2>&1 # aissistant (managed)
```

Cadence is stored in config (`schedule`) and maps to cron expressions:

| Setting | Cron | Meaning |
|---|---|---|
| `manual` | *(none)* | no cron entry; run `aiss sync` yourself |
| `15m` | `*/15 * * * *` | every 15 minutes |
| `1h` | `0 * * * *` | hourly |
| `6h` | `0 */6 * * *` | every 6 hours |
| `1d` | `0 9 * * *` | daily at 09:00 |

The binary locates itself via `std::env::current_exe()`, so the cron line always points at the right executable. `aiss schedule status` prints the active managed entry.

---

## The TUI

Built with `ratatui` + `crossterm` (alternate screen, raw mode, ~150 ms poll loop). All colors come from the `theme` module (6 themes: **Ayu** default, Catppuccin, Tokyo Night, Gruvbox, Nord, Dracula), switchable live.

### Onboarding wizard

A stepper-driven flow for first-time setup: **Welcome → Models (LLM key) → Source (connect + connection test) → You (your name) → Schedule → Done**. The source step walks through obtaining and validating credentials and runs a live connection test; the "You" step is **pre-filled from the connected account** where the source can report it, and is mandatory because the query engine uses it to resolve first-person questions. On finish it persists config and installs the cron schedule.

### Dashboard

Four views, switchable via `Tab` / number keys:

| View | Purpose |
|---|---|
| **Dashboard** | Counts (sources, streams, items, nodes, edges), last sync, schedule. |
| **Ask** | Natural-language question box; shows the answer, a "Ran live" tool trace, and `[F#]` citations. `Enter` sends and clears the input. |
| **Explorer** | Scrollable list of recent graph nodes, color-coded by type. |
| **Settings** | Edit your name (`n`), sync schedule (`←/→`), theme (`↑/↓`); view stored config (secrets masked). |

Pressing **`g`** generates (or regenerates) and opens the interactive **browser graph** — a self-contained `graph.html` using vis-network with a force-directed (forceAtlas2Based) layout, themed to match the TUI. It's pre-generated on launch so it opens instantly.

---

## CLI reference

```
aiss                         Launch the TUI (onboarding if unconfigured, else dashboard)
aiss sync                    Fetch from all sources, then run graph extraction
aiss ask "<question>"        One-off question from the shell (with citations + tool trace)
aiss reprocess               Re-run extraction over already-fetched items (no fetch)
aiss reauth <token>          Update a source's auth token (after re-scoping / reauthorizing)
aiss reset                   Wipe the extracted graph + stored items (keeps config, sources, cursors)
aiss graph                   Generate the interactive graph and open it in your browser
aiss schedule [apply|status] Install/refresh or inspect the managed cron entry
aiss config list             List config keys (secrets masked)
aiss config get <key>        Print one config value
aiss config set <key> <val>  Set a config value
```

---

## Configuration keys

Stored in the `config` table. Secrets (`*_api_key`, `*_api_token`) are masked in `config list` and the TUI.

| Key | Default | Purpose |
|---|---|---|
| `chat_model` | `gemini-3-flash-preview` | Gemini model for extraction, enrichment, answering. |
| `chat_api_key` | *(unset)* | Gemini API key (secret). |
| `embedding_model` | `bge-m3` | Local embedding model identifier. |
| `embedding_dims` | `1024` | Embedding dimensionality (matches `node_vectors`). |
| `similarity_threshold` | `0.80` | Cosine threshold below which entities are *not* even considered for LLM merge. |
| `theme` | `ayu` | Active UI theme. |
| `user_name` | *(set in onboarding)* | Who "you" are, for first-person query resolution. |
| `org_name` | *(unset)* | Your company or team, so the model knows whose Jira and Confluence it is reading. |
| `schedule` | *(set in onboarding)* | Sync cadence (`manual`/`15m`/`1h`/`6h`/`1d`). |
| `jira_config_file` | *(unset)* | Path to the `jira-cli` YAML config. |
| `jira_api_token` | *(unset)* | Atlassian API token for the `jira` tool (secret). |
| `confluence_site` | *(unset)* | Confluence base URL, e.g. `https://acme.atlassian.net`. |
| `confluence_email` | *(unset)* | Atlassian account email for Basic auth. |
| `confluence_api_token` | *(unset)* | Atlassian API token for Confluence (secret). |

---

## Security model

`aissistant` is designed for a **single-user, local machine**. Within that threat model:

- **Secrets are stored in plaintext** in the SQLite `config`/`sources` tables. This is a deliberate choice for a personal, local-only tool (the alternative — OS keyrings — added heavy, fragile native dependencies). Protect the DB with filesystem permissions.
- **Embeddings never leave the machine.** Only text deliberately sent to Gemini (for extraction/answering) is transmitted, over rustls TLS.
- **Tools are read-only by construction.** No shell interpolation; an explicit per-CLI allow-list; mutating verbs are refused before execution.
- **Forward-only ingestion** means the tool never silently scrapes your entire history; you only ever remember activity after you connect a source.
- The repository's `.gitignore` excludes the database, `graph.html`, env files, and build artifacts so personal data is never committed.

---

## Building & running

### Requirements

- **Rust** (edition 2021) + Cargo.
- A **Google Gemini API key** (free tier works to start).
- **Credentials for at least one source** — an auth token with read access to the content you want to remember.
- Optional, for tools: `jira-cli`, `gh`, `gcloud`, `kubectl` installed & authenticated; a Confluence/Atlassian API token.
- `cron` for background scheduling.

> Embeddings run on **CPU**. No CUDA toolkit is required (the build uses `fastembed` with downloadable ONNX runtime binaries over rustls).

### Build

```bash
cargo build --release      # binary at target/release/aiss
```

### First run

```bash
aiss                       # launches the onboarding wizard
aiss sync                  # fetch + extract
aiss ask "what did we decide about X?"
aiss graph                 # open the interactive graph in your browser
```

---

## Roadmap

Planned and in-consideration work, roughly in priority order:

- **Temporal retrieval.** Persist the real source-message timestamp on each `edge_mention`, then add time-range parsing and filtering to the query engine so questions can be scoped by date (*"what did we discuss last week?"*). *(Partly mitigated for ingestion by the last-N retriever in the [context window](#context-window-ensemble-retrieval), which no longer assumes related messages are close in time.)*
- **Thread re-scan for old roots.** Thread-reply expansion currently only fires for threads whose root falls in the current sync window; a new reply to an older thread is missed. Address via the Slack Events API or a periodic re-scan of known thread roots.
- **Additional sources.** New `Source` implementations (e.g. Gmail, Jira, Confluence, Drive) plugged into the existing ingestion engine without changes to sync, extraction, or retrieval.
- **Richer entity representation.** Multiple embeddings or sub-vectors per node for long, multifaceted entities.
- **Tool-cost controls.** Heuristics to skip enrichment when a segment is self-contained, reducing Gemini calls during extraction.

## Limitations & non-goals

- **Retrieval is purely semantic.** Facts are stored with their extraction time and matched by vector similarity only; there is no temporal filtering, so date-scoped questions cannot currently be answered precisely (see [Roadmap](#roadmap)).
- **No history backfill.** Ingestion is forward-only by design (see [forward-only sync](#ingestion-the-source-abstraction--forward-only-sync)); activity preceding a source's connection is never imported.
- **Single embedding per node.** Each entity is represented by one vector over `name: description`.
- **Tool enrichment costs tokens.** Each non-noise segment incurs at least one extra Gemini call during extraction (plus up to 3 tool calls), trading API spend for richer, ground-truth-aware memory.
```
