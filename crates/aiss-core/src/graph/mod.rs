use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

use crate::embed::Embedder;
use crate::gemini::{Gemini, Relation};

pub mod layout;
pub mod merge;

const AUTO_MERGE_COS: f32 = 0.95;

// how much background to feed stage 1, all tunable via the config table. three
// retrievers are unioned so a miss in one (e.g. a reply far outside the time
// window) is covered by another.
struct ContextConfig {
    window_secs: f64,
    recent_count: i64,
    age_cap_secs: f64,
    semantic_topk: i64,
}

impl ContextConfig {
    fn load(conn: &Connection) -> Self {
        let num = |key: &str, default: f64| -> f64 {
            crate::db::get_config(conn, key)
                .ok()
                .flatten()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(default)
        };
        ContextConfig {
            window_secs: num("context_window_minutes", 30.0) * 60.0,
            recent_count: num("context_recent_count", 30.0) as i64,
            age_cap_secs: num("context_age_cap_days", 7.0) * 86_400.0,
            semantic_topk: num("context_semantic_topk", 5.0) as i64,
        }
    }
}

// a prior message gathered as background; deduped across retrievers by ext id
struct ContextLine {
    ts: f64,
    author: Option<String>,
    text: String,
}

#[derive(Default, Debug)]
pub struct GraphReport {
    pub items_processed: usize,
    pub nodes_created: usize,
    pub nodes_merged: usize,
    pub edges: usize,
    pub todos_created: usize,
    pub todos_updated: usize,
    pub nodes_positioned: usize,
    pub nodes_merged_exact: usize,
}

struct BatchItem {
    external_id: String,
    author: Option<String>,
    timestamp: String,
    text: String,
    thread_id: Option<String>,
}

pub enum ExtractOutcome {
    Nothing,
    NoApiKey,
    Done(GraphReport),
}

// shared orchestration for "extract whatever's pending" so every UI doesn't
// re-implement the count/key/model/threshold dance
// called as (done, total, label) before each batch is extracted, so a UI can show
// how far along the (slow, LLM-bound) extraction is
pub type Progress<'a> = &'a dyn Fn(usize, usize, &str);

pub async fn extract_pending(conn: &Connection, detect_todos: bool) -> Result<ExtractOutcome> {
    extract_pending_with_progress(conn, detect_todos, None).await
}

pub async fn extract_pending_with_progress(
    conn: &Connection,
    detect_todos: bool,
    progress: Option<Progress<'_>>,
) -> Result<ExtractOutcome> {
    let unprocessed: i64 = conn.query_row(
        "SELECT COUNT(*) FROM raw_items WHERE processed_for_graph=0",
        [],
        |r| r.get(0),
    )?;
    if unprocessed == 0 {
        return Ok(ExtractOutcome::Nothing);
    }
    let Some(api_key) = crate::db::get_config(conn, "chat_api_key")? else {
        return Ok(ExtractOutcome::NoApiKey);
    };
    let model = crate::db::get_config(conn, "chat_model")?
        .unwrap_or_else(|| "gemini-3-flash-preview".into());
    let threshold = crate::db::get_config(conn, "similarity_threshold")?
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.80);
    let mut embedder = Embedder::new()?;
    let gemini = Gemini::new(api_key, model);
    process(conn, &mut embedder, &gemini, threshold, detect_todos, progress)
        .await
        .map(ExtractOutcome::Done)
}

pub async fn process(
    conn: &Connection,
    embedder: &mut Embedder,
    gemini: &Gemini,
    threshold: f32,
    detect_todos: bool,
    progress: Option<Progress<'_>>,
) -> Result<GraphReport> {
    let mut rep = GraphReport::default();
    let runner = crate::tools::CliRunner::new(conn);
    let tool_decls = crate::tools::declarations(conn);
    let cfg = ContextConfig::load(conn);
    let enrich_budget = crate::db::get_config(conn, "max_tool_calls_sync")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5);

    let retention = crate::db::get_config(conn, "item_vector_retention_days")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1095.0);
    prune_item_vectors(conn, retention * 86_400.0)?;

    let groups = unprocessed_groups(conn)?;
    let total = groups.len();
    for (done, (source_id, stream_id)) in groups.into_iter().enumerate() {
        if let Some(p) = progress {
            let label = stream_name(conn, &source_id, &stream_id).unwrap_or_else(|| stream_id.clone());
            p(done, total, &label);
        }
        let items = load_batch(conn, &source_id, &stream_id)?;

        // free local pre-filter: drop obvious chatter before any LLM call
        let candidates: Vec<&BatchItem> =
            items.iter().filter(|i| !is_local_noise(&i.text)).collect();
        if candidates.is_empty() {
            mark_processed(conn, &source_id, &stream_id)?;
            rep.items_processed += items.len();
            continue;
        }

        let id_map: HashMap<&str, &BatchItem> = candidates
            .iter()
            .map(|i| (i.external_id.as_str(), *i))
            .collect();
        let new_transcript = build_id_transcript(&candidates);
        let context = context_window(conn, &source_id, &stream_id, &candidates, embedder, &cfg)?;

        // stage 1: clean + segment. on failure fall back to one big segment.
        let segments = match gemini.segment(&context, &new_transcript).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  segmentation failed for {stream_id}: {e} — treating batch as one segment");
                vec![crate::gemini::Segment {
                    message_ids: candidates.iter().map(|i| i.external_id.clone()).collect(),
                    is_noise: false,
                }]
            }
        };

        for seg in &segments {
            if seg.is_noise {
                continue;
            }
            let seg_items: Vec<&BatchItem> = seg
                .message_ids
                .iter()
                .filter_map(|id| id_map.get(id.as_str()).copied())
                .collect();
            if seg_items.is_empty() {
                continue;
            }
            let transcript = build_transcript(&seg_items);
            if transcript.trim().is_empty() {
                continue;
            }

            // stage 1.5: enrich — let the model fetch external context (tickets,
            // PRs, cluster state) before we extract, capped at 3 tool calls.
            let extract_input = match enrich_segment(gemini, &tool_decls, &runner, &transcript, enrich_budget).await
            {
                Some(notes) => format!(
                    "{transcript}\n\nEXTERNAL CONTEXT (looked up live; treat as authoritative):\n{notes}"
                ),
                None => transcript.clone(),
            };

            // stage 2: categorize this segment into entities + relations
            let extraction = match gemini.extract(&extract_input).await {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("  extraction failed for {stream_id}: {e}");
                    continue;
                }
            };

            let mut refmap: HashMap<String, String> = HashMap::new();
            for ent in &extraction.entities {
                let text = if ent.description.trim().is_empty() {
                    ent.name.clone()
                } else {
                    format!("{}: {}", ent.name, ent.description)
                };
                let (id, created) = consolidate(
                    conn, embedder, gemini, threshold, &ent.kind, &ent.name, &ent.description, &text,
                )
                .await?;
                if created {
                    rep.nodes_created += 1;
                } else {
                    rep.nodes_merged += 1;
                }
                refmap.insert(ent.reference.clone(), id);
            }

            for rel in &extraction.relations {
                let (Some(src), Some(tgt)) = (refmap.get(&rel.source), refmap.get(&rel.target))
                else {
                    continue;
                };
                if src == tgt {
                    continue;
                }
                // attribute the fact to the real message it came from + validate the quote
                let (item_id, quote) = attribute(&seg_items, rel);
                write_edge(conn, src, tgt, rel, &quote, &source_id, &stream_id, &item_id)?;
                rep.edges += 1;
            }

            // stage 3: TODO reconciliation — create new tasks this segment implies and
            // advance/resolve any open ones it touches. skipped on full reprocess so
            // re-running over old messages doesn't resurrect or duplicate todos.
            if detect_todos {
                let (c, u) =
                    reconcile_todos(conn, gemini, &extract_input, &seg_items, &source_id, &stream_id)
                        .await;
                rep.todos_created += c;
                rep.todos_updated += u;
            }
        }

        embed_items(conn, embedder, &source_id, &stream_id, &candidates)?;
        mark_processed(conn, &source_id, &stream_id)?;
        rep.items_processed += items.len();
    }

    // the extractor re-creates entities every batch, so collapse exact duplicates
    // before laying out — otherwise the map is mostly the same person 116 times
    match merge::merge_exact_duplicates(conn) {
        Ok(m) => rep.nodes_merged_exact = m.nodes_removed,
        Err(e) => eprintln!("  duplicate merge failed: {e}"),
    }

    // positions live in the db so the viewer never runs physics itself
    match layout::refresh(conn) {
        Ok(l) => rep.nodes_positioned = l.placed,
        Err(e) => eprintln!("  layout failed: {e} — graph will open unpositioned"),
    }

    Ok(rep)
}

// runs the agentic enrichment pass; returns concrete external context to feed
// extraction, or None when nothing was looked up (or the call failed).
async fn enrich_segment(
    gemini: &Gemini,
    tool_decls: &[serde_json::Value],
    runner: &dyn crate::gemini::ToolRunner,
    transcript: &str,
    max_calls: usize,
) -> Option<String> {
    let prompt = format!(
        "You are preparing context for a memory-extraction step.\n\
         Below is a chat segment. If identifying who/what it refers to needs external facts \
         (specific Jira tickets, GitHub PRs/issues, Kubernetes or GCP state), you MAY call tools to fetch them.\n\
         Use AT MOST {max_calls} tool calls — prefer fewer, and none if the segment is self-contained.\n\
         Then output a SHORT plain-text note with only the concrete facts you found \
         (ticket keys, PR numbers, statuses, names) that help identify the entities here.\n\
         If no lookup was needed, output exactly: NONE.\n\n\
         SEGMENT:\n{transcript}"
    );
    let mut gate = crate::gemini::AutoDeny;
    let outcome = match gemini
        .generate_with_tools(&[], &prompt, tool_decls, runner, max_calls, &mut gate, &crate::gemini::NullSink)
        .await
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("  enrichment failed: {e}");
            return None;
        }
    };
    if !outcome.trace.is_empty() {
        eprintln!("  enriched via: {}", outcome.trace.join(" | "));
    }
    let notes = outcome.text.trim();
    if notes.is_empty() || notes == "NONE" {
        None
    } else {
        Some(notes.to_string())
    }
}

// ask the model what todos this segment implies, then apply: create new ones
// (guarding against near-duplicates of open todos) and move existing ones it
// references. returns (created, updated) for the report.
async fn reconcile_todos(
    conn: &Connection,
    gemini: &Gemini,
    segment: &str,
    seg_items: &[&BatchItem],
    source_id: &str,
    stream_id: &str,
) -> (usize, usize) {
    let open = match crate::db::open_todos(conn) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("  todo: loading open todos failed: {e}");
            return (0, 0);
        }
    };
    let open_ctx: Vec<(i64, String, String)> = open
        .iter()
        .map(|t| {
            let desc = if t.details.trim().is_empty() {
                t.title.clone()
            } else {
                format!("{} — {}", t.title, t.details)
            };
            (t.id, t.status.clone(), desc)
        })
        .collect();
    let open_ids: std::collections::HashSet<i64> = open.iter().map(|t| t.id).collect();

    let channel = stream_display_name(conn, source_id, stream_id);
    let actions = match gemini.reconcile_todos(&channel, segment, &open_ctx).await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("  todo reconciliation failed for {stream_id}: {e}");
            return (0, 0);
        }
    };

    let origin = seg_items
        .iter()
        .max_by(|a, b| ts_cmp(&a.timestamp, &b.timestamp))
        .map(|i| i.external_id.clone());

    let mut created = 0;
    let mut updated = 0;

    for c in &actions.create {
        let title = c.title.trim();
        if title.is_empty() {
            continue;
        }
        if open.iter().any(|t| titles_match(&t.title, title)) {
            continue; // the model proposed something we already track
        }
        let status = if crate::db::is_valid_status(&c.status) {
            c.status.as_str()
        } else {
            "pending"
        };
        match crate::db::create_todo(
            conn,
            title,
            c.details.trim(),
            status,
            Some(source_id),
            Some(stream_id),
            origin.as_deref(),
            true,
        ) {
            Ok(id) => {
                let _ = crate::db::log_todo_event(
                    conn, id, "created", None, status, c.details.trim(), "", &channel,
                );
                created += 1;
            }
            Err(e) => eprintln!("  todo: create failed: {e}"),
        }
    }

    for u in &actions.updates {
        if !open_ids.contains(&u.id) || !crate::db::is_valid_status(&u.status) {
            continue; // hallucinated id or bad status — ignore
        }
        match crate::db::update_todo_status(
            conn, u.id, &u.status, "auto", u.reason.trim(), u.quote.trim(), &channel,
        ) {
            Ok(true) => updated += 1,
            Ok(false) => {}
            Err(e) => eprintln!("  todo: update failed: {e}"),
        }
    }

    (created, updated)
}

fn stream_display_name(conn: &Connection, source_id: &str, stream_id: &str) -> String {
    conn.query_row(
        "SELECT name FROM streams WHERE source_id = ?1 AND stream_id = ?2",
        params![source_id, stream_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_else(|| stream_id.to_string())
}

// cheap near-duplicate guard: identical after lowercasing, or one fully contains
// the other. catches the common "model re-proposed the same task" case.
fn titles_match(a: &str, b: &str) -> bool {
    let a = a.trim().to_lowercase();
    let b = b.trim().to_lowercase();
    a == b || (a.len() > 12 && b.len() > 12 && (a.contains(&b) || b.contains(&a)))
}

// pick the message a relation came from, and keep its quote only if it's real.
// if the verbatim quote matches a message, that's our provenance; otherwise we
// don't trust the quote (drop it) and fall back to the newest message in the segment.
fn attribute(seg_items: &[&BatchItem], rel: &Relation) -> (String, String) {
    let q = rel.quote.trim();
    if !q.is_empty() {
        if let Some(it) = seg_items.iter().find(|i| i.text.contains(q)) {
            return (it.external_id.clone(), q.to_string());
        }
    }
    let id = seg_items
        .iter()
        .max_by(|a, b| ts_cmp(&a.timestamp, &b.timestamp))
        .map(|i| i.external_id.clone())
        .unwrap_or_default();
    (id, String::new())
}

#[allow(clippy::too_many_arguments)]
async fn consolidate(
    conn: &Connection,
    embedder: &mut Embedder,
    gemini: &Gemini,
    threshold: f32,
    kind: &str,
    name: &str,
    description: &str,
    embed_text: &str,
) -> Result<(String, bool)> {
    let vec = embedder.embed_one(embed_text)?;
    let vec_json = serde_json::to_string(&vec)?;

    let candidates: Vec<(String, f64)> = {
        let mut stmt = conn
            .prepare("SELECT node_id, distance FROM node_vectors WHERE embedding MATCH ?1 AND k = 5")?;
        let rows = stmt
            .query_map([&vec_json], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    for (cand_id, dist) in candidates {
        let row: Option<(String, String, Option<String>)> = conn
            .query_row(
                "SELECT type, name, description FROM graph_nodes WHERE id = ?1",
                [&cand_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((ctype, cname, cdesc)) = row else {
            continue; // orphaned vector (node deleted) — ignore
        };
        if ctype != kind {
            continue;
        }
        let cos = 1.0 - (dist * dist) / 2.0; // unit vectors: cos = 1 - L2²/2
        if cos as f32 >= AUTO_MERGE_COS {
            return Ok((cand_id, false));
        }
        if cos as f32 >= threshold {
            let other = format!("{}: {}", cname, cdesc.unwrap_or_default());
            if gemini.same_entity(kind, embed_text, &other).await? {
                return Ok((cand_id, false));
            }
        }
    }

    let id = new_node_id(conn, kind, name)?;
    conn.execute(
        "INSERT INTO graph_nodes (id, type, name, description, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        (&id, kind, name, description, now()),
    )?;
    conn.execute(
        "INSERT INTO node_vectors (node_id, embedding) VALUES (?1, ?2)",
        (&id, &vec_json),
    )?;
    Ok((id, true))
}

#[allow(clippy::too_many_arguments)]
fn write_edge(
    conn: &Connection,
    src: &str,
    tgt: &str,
    rel: &Relation,
    quote: &str,
    item_source: &str,
    item_stream: &str,
    item_external_id: &str,
) -> Result<()> {
    let now = now();
    conn.execute(
        "INSERT INTO graph_edges (source_id, target_id, type, mention_count, first_seen, last_seen, canonical_mention_id)
         VALUES (?1, ?2, ?3, 1, ?4, ?4, NULL)
         ON CONFLICT(source_id, target_id, type)
         DO UPDATE SET mention_count = mention_count + 1, last_seen = ?4",
        (src, tgt, &rel.kind, &now),
    )?;

    conn.execute(
        "INSERT INTO edge_mentions
            (source_id, target_id, type, context, quote, is_decision, item_source, item_stream, item_external_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        (
            src,
            tgt,
            &rel.kind,
            &rel.context,
            quote,
            rel.is_decision as i64,
            item_source,
            item_stream,
            item_external_id,
            &now,
        ),
    )?;
    let mention_id = conn.last_insert_rowid();

    // "most relevant" = a decision wins; otherwise the latest mention
    let current: Option<i64> = conn.query_row(
        "SELECT canonical_mention_id FROM graph_edges WHERE source_id=?1 AND target_id=?2 AND type=?3",
        (src, tgt, &rel.kind),
        |r| r.get(0),
    )?;
    let new_canonical = if rel.is_decision {
        Some(mention_id)
    } else {
        match current {
            None => Some(mention_id),
            Some(cur) => {
                let cur_is_decision: i64 = conn
                    .query_row(
                        "SELECT is_decision FROM edge_mentions WHERE id = ?1",
                        [cur],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if cur_is_decision == 0 {
                    Some(mention_id) // newer non-decision replaces older non-decision
                } else {
                    None // keep the existing decision
                }
            }
        }
    };
    if let Some(c) = new_canonical {
        conn.execute(
            "UPDATE graph_edges SET canonical_mention_id=?1 WHERE source_id=?2 AND target_id=?3 AND type=?4",
            (c, src, tgt, &rel.kind),
        )?;
    }
    Ok(())
}

fn stream_name(conn: &Connection, source_id: &str, stream_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT name FROM streams WHERE source_id = ?1 AND stream_id = ?2",
        (source_id, stream_id),
        |r| r.get::<_, String>(0),
    )
    .ok()
}

fn unprocessed_groups(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT source_id, stream_id FROM raw_items WHERE processed_for_graph = 0",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_batch(conn: &Connection, source_id: &str, stream_id: &str) -> Result<Vec<BatchItem>> {
    let mut stmt = conn.prepare(
        "SELECT external_id, author, timestamp, text, thread_id FROM raw_items
         WHERE source_id=?1 AND stream_id=?2 AND processed_for_graph=0
         ORDER BY timestamp",
    )?;
    let rows = stmt
        .query_map((source_id, stream_id), |r| {
            Ok(BatchItem {
                external_id: r.get(0)?,
                author: r.get(1)?,
                timestamp: r.get(2)?,
                text: r.get(3)?,
                thread_id: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn build_transcript(items: &[&BatchItem]) -> String {
    items
        .iter()
        .filter(|i| !i.text.trim().is_empty())
        .map(|i| {
            let who = i.author.as_deref().unwrap_or("unknown");
            format!("[{who}] {}", i.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// same as build_transcript but each line is prefixed with the message id, so
// stage 1 can hand ids back to us per segment
fn build_id_transcript(items: &[&BatchItem]) -> String {
    items
        .iter()
        .filter(|i| !i.text.trim().is_empty())
        .map(|i| {
            let who = i.author.as_deref().unwrap_or("unknown");
            format!("({}) {who}: {}", i.external_id, i.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const MAX_CONTEXT_LINES: usize = 100;

// read-only background for stage 1, gathered by three retrievers and unioned:
//   1. time   — messages in the last `window` before the batch
//   2. recent — the last N messages (time-gap proof; covers async/next-day replies)
//   3. semantic — older messages similar to the batch (resurfacing topics)
// scoped to the batch's thread when it's a threaded reply, else the channel
// timeline. already-processed items are fair game here; never re-extracted.
fn context_window(
    conn: &Connection,
    source_id: &str,
    stream_id: &str,
    candidates: &[&BatchItem],
    embedder: &mut Embedder,
    cfg: &ContextConfig,
) -> Result<String> {
    let earliest = candidates
        .iter()
        .filter_map(|i| i.timestamp.parse::<f64>().ok())
        .fold(f64::INFINITY, f64::min);
    if !earliest.is_finite() {
        return Ok(String::new());
    }
    let candidate_ids: std::collections::HashSet<&str> =
        candidates.iter().map(|c| c.external_id.as_str()).collect();
    let scope = thread_scope(candidates);

    let mut found: HashMap<String, ContextLine> = HashMap::new();

    // 1 + 2: a single recency walk back from the batch, capped by both the time
    // window and the count (whichever reaches further), bounded by the age cap.
    let floor = earliest - cfg.age_cap_secs.max(cfg.window_secs);
    let scope_clause = match &scope {
        Some(_) => "AND thread_id = ?5",
        None => "AND thread_id IS NULL",
    };
    let sql = format!(
        "SELECT external_id, author, text, CAST(timestamp AS REAL) ts FROM raw_items
         WHERE source_id = ?1 AND stream_id = ?2
           AND ts < ?3 AND ts >= ?4 {scope_clause}
         ORDER BY ts DESC LIMIT ?6"
    );
    let limit = cfg.recent_count.max(MAX_CONTEXT_LINES as i64);
    {
        let mut stmt = conn.prepare(&sql)?;
        let thread = scope.clone().unwrap_or_default();
        let rows = stmt.query_map(
            params![source_id, stream_id, earliest, floor, thread, limit],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            },
        )?;
        let mut seen = 0i64;
        let within_window = |ts: f64| ts >= earliest - cfg.window_secs;
        for row in rows {
            let (id, author, text, ts) = row?;
            // keep a row if it's inside the time window OR still within the recent-count budget
            if !within_window(ts) && seen >= cfg.recent_count {
                continue;
            }
            seen += 1;
            if text.trim().is_empty() || candidate_ids.contains(id.as_str()) {
                continue;
            }
            found.entry(id).or_insert(ContextLine { ts, author, text });
        }
    }

    // 3: semantic recall of older related messages, channel-wide
    if cfg.semantic_topk > 0 {
        let query_text = candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(vec) = embedder.embed_one(&query_text) {
            let vec_json = serde_json::to_string(&vec)?;
            let hits: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT item_id FROM item_vectors WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance",
                )?;
                let rows = stmt
                    .query_map(params![vec_json, cfg.semantic_topk], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            for item_id in hits {
                let Some((src, stream, ext)) = split_item_id(&item_id) else {
                    continue;
                };
                if src != source_id || stream != stream_id || candidate_ids.contains(ext) {
                    continue;
                }
                let row: Option<(Option<String>, String, f64)> = conn
                    .query_row(
                        "SELECT author, text, CAST(timestamp AS REAL) FROM raw_items
                         WHERE source_id=?1 AND stream_id=?2 AND external_id=?3",
                        params![src, stream, ext],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((author, text, ts)) = row {
                    if ts < earliest && !text.trim().is_empty() {
                        found
                            .entry(ext.to_string())
                            .or_insert(ContextLine { ts, author, text });
                    }
                }
            }
        }
    }

    let mut lines: Vec<ContextLine> = found.into_values().collect();
    lines.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
    if lines.len() > MAX_CONTEXT_LINES {
        lines = lines.split_off(lines.len() - MAX_CONTEXT_LINES);
    }
    let out = lines
        .into_iter()
        .map(|l| format!("[{}] {}", l.author.unwrap_or_else(|| "unknown".into()), l.text))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(out)
}

// thread to scope context to: Some(thread) when every candidate is in the same
// thread, None when the batch is top-level channel chatter (mixed → channel)
fn thread_scope(candidates: &[&BatchItem]) -> Option<String> {
    let mut it = candidates.iter().map(|c| c.thread_id.as_deref());
    let first = it.next().flatten()?;
    if it.all(|t| t == Some(first)) {
        Some(first.to_string())
    } else {
        None
    }
}

fn item_id(source_id: &str, stream_id: &str, external_id: &str) -> String {
    format!("{source_id}|{stream_id}|{external_id}")
}

fn split_item_id(id: &str) -> Option<(&str, &str, &str)> {
    let mut parts = id.splitn(3, '|');
    Some((parts.next()?, parts.next()?, parts.next()?))
}

// embed each freshly-processed message so future batches can find it semantically
fn embed_items(
    conn: &Connection,
    embedder: &mut Embedder,
    source_id: &str,
    stream_id: &str,
    items: &[&BatchItem],
) -> Result<()> {
    for it in items {
        if it.text.trim().is_empty() {
            continue;
        }
        let vec = embedder.embed_one(&it.text)?;
        let vec_json = serde_json::to_string(&vec)?;
        let id = item_id(source_id, stream_id, &it.external_id);
        conn.execute("DELETE FROM item_vectors WHERE item_id=?1", params![id])?;
        conn.execute(
            "INSERT INTO item_vectors (item_id, embedding) VALUES (?1, ?2)",
            params![id, vec_json],
        )?;
    }
    Ok(())
}

// drop message vectors older than the retention window so the index doesn't grow
// without bound; ts lives in the composite item_id (slack ts = unix seconds)
fn prune_item_vectors(conn: &Connection, retention_secs: f64) -> Result<()> {
    if retention_secs <= 0.0 {
        return Ok(());
    }
    let cutoff = Utc::now().timestamp() as f64 - retention_secs;
    let stale: Vec<String> = {
        let mut stmt = conn.prepare("SELECT item_id FROM item_vectors")?;
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter(|id| {
                split_item_id(id)
                    .and_then(|(_, _, ext)| ext.parse::<f64>().ok())
                    .map(|ts| ts < cutoff)
                    .unwrap_or(false)
            })
            .collect();
        rows
    };
    for id in stale {
        conn.execute("DELETE FROM item_vectors WHERE item_id=?1", params![id])?;
    }
    Ok(())
}

// cheap heuristic noise: empty, emoji-only, or a single tiny chatter word
fn is_local_noise(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    let stripped = strip_emoji_codes(t);
    let stripped = stripped.trim();
    if stripped.is_empty() {
        return true;
    }
    let words: Vec<&str> = stripped.split_whitespace().collect();
    if words.len() == 1 {
        let w = words[0]
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        const CHATTER: &[&str] = &[
            "ok", "okay", "k", "lol", "lmao", "jaja", "jajaja", "haha", "thanks", "thx", "ty",
            "np", "yes", "no", "yep", "nope", "yeah", "nice", "cool", "great", "done",
        ];
        if w.is_empty() || w.chars().count() <= 2 || CHATTER.contains(&w.as_str()) {
            return true;
        }
    }
    false
}

fn strip_emoji_codes(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find(':') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find(':') {
            let code = &after[..end];
            if !code.is_empty()
                && code
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '+')
            {
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push(':');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn mark_processed(conn: &Connection, source_id: &str, stream_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE raw_items SET processed_for_graph=1
         WHERE source_id=?1 AND stream_id=?2 AND processed_for_graph=0",
        (source_id, stream_id),
    )?;
    Ok(())
}

fn new_node_id(conn: &Connection, kind: &str, name: &str) -> Result<String> {
    let base = format!("{}:{}", kind.to_lowercase(), slug(name));
    let mut id = base.clone();
    let mut n = 2;
    while node_exists(conn, &id)? {
        id = format!("{base}-{n}");
        n += 1;
    }
    Ok(id)
}

fn node_exists(conn: &Connection, id: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM graph_nodes WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in s.trim().to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "x".into()
    } else {
        trimmed
    }
}

fn ts_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.parse::<f64>()
        .unwrap_or(0.0)
        .total_cmp(&b.parse::<f64>().unwrap_or(0.0))
}

fn now() -> String {
    Utc::now().to_rfc3339()
}
