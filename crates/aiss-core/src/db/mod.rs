use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use std::fs;
use std::sync::Once;

use crate::paths;

const SCHEMA_V1: &str = include_str!("schema_v1.sql");
const SCHEMA_V2: &str = include_str!("schema_v2.sql");
const SCHEMA_V3: &str = include_str!("schema_v3.sql");
const SCHEMA_V4: &str = include_str!("schema_v4.sql");
const SCHEMA_V5: &str = include_str!("schema_v5.sql");
const SCHEMA_V6: &str = include_str!("schema_v6.sql");
const SCHEMA_V7: &str = include_str!("schema_v7.sql");

static REGISTER_VEC: Once = Once::new();

// vec0 must be registered before any connection that creates/queries vector tables
fn register_sqlite_vec() {
    REGISTER_VEC.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite_vec::sqlite3_vec_init as *const (),
        )));
    });
}

const DEFAULT_CONFIG: &[(&str, &str)] = &[
    ("chat_model", "gemini-3-flash-preview"),
    ("embedding_model", "bge-m3"),
    ("embedding_dims", "1024"),
    ("similarity_threshold", "0.80"),
    ("theme", "ayu"),
    ("user_name", ""),
    ("org_name", ""),
    // context window ensemble — all three retrievers, tunable
    ("context_window_minutes", "30"),
    ("context_recent_count", "30"),
    ("context_age_cap_days", "7"),
    ("context_semantic_topk", "5"),
    ("item_vector_retention_days", "1095"),
    // google drive: only scan docs modified within this many days for new comments
    ("gdrive_lookback_days", "14"),
    // tool-call budgets: live = answer-time, sync = enrichment during extraction
    ("max_tool_calls_live", "5"),
    ("max_tool_calls_sync", "5"),
];

pub fn open() -> Result<Connection> {
    register_sqlite_vec();
    let path = paths::db_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating data dir {}", parent.display()))?;
    }
    let conn = Connection::open(&path)
        .with_context(|| format!("opening db at {}", path.display()))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    migrate(&conn)?;
    Ok(conn)
}

fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_V1).context("applying schema_v1")?;
    conn.execute_batch(SCHEMA_V2).context("applying schema_v2")?;
    conn.execute_batch(SCHEMA_V3).context("applying schema_v3")?;
    conn.execute_batch(SCHEMA_V4).context("applying schema_v4")?;
    conn.execute_batch(SCHEMA_V5).context("applying schema_v5")?;
    conn.execute_batch(SCHEMA_V6).context("applying schema_v6")?;
    conn.execute_batch(SCHEMA_V7).context("applying schema_v7")?;
    add_column_if_missing(conn, "edge_mentions", "quote", "TEXT")?;
    add_column_if_missing(conn, "raw_items", "thread_id", "TEXT")?;
    add_column_if_missing(conn, "graph_nodes", "x", "REAL")?;
    add_column_if_missing(conn, "graph_nodes", "y", "REAL")?;
    for (k, v) in DEFAULT_CONFIG {
        conn.execute(
            "INSERT OR IGNORE INTO config (key, value) VALUES (?1, ?2)",
            (k, v),
        )?;
    }
    Ok(())
}

fn add_column_if_missing(conn: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|name| name == col);
    if !exists {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    }
    Ok(())
}

pub fn get_config(conn: &Connection, key: &str) -> Result<Option<String>> {
    let v = conn
        .query_row("SELECT value FROM config WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .ok();
    Ok(v)
}

pub fn set_config(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO config (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

pub fn has_sources(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM sources", [], |r| r.get(0))?;
    Ok(n > 0)
}

#[derive(serde::Serialize)]
pub struct SourceRow {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub enabled: bool,
    pub last_synced: Option<String>,
}

pub fn list_sources(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut stmt = conn.prepare(
        "SELECT s.id, s.kind, s.label, s.enabled,
                (SELECT MAX(updated_at) FROM sync_state WHERE source_id = s.id)
           FROM sources s ORDER BY s.created_at",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(SourceRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                label: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                last_synced: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn set_source_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<()> {
    conn.execute(
        "UPDATE sources SET enabled = ?1 WHERE id = ?2",
        rusqlite::params![enabled as i64, id],
    )?;
    Ok(())
}

// disconnect a source: drop the row plus its per-stream cursors and names.
// stored items + extracted graph are left alone (reset graph handles those).
pub fn delete_source(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_state WHERE source_id = ?1", [id])?;
    conn.execute("DELETE FROM streams WHERE source_id = ?1", [id])?;
    conn.execute("DELETE FROM sources WHERE id = ?1", [id])?;
    Ok(())
}

// most recent stream cursor write, RFC3339; None when nothing has synced yet
pub fn last_synced(conn: &Connection) -> Result<Option<String>> {
    let v: Option<String> =
        conn.query_row("SELECT MAX(updated_at) FROM sync_state", [], |r| r.get(0))?;
    Ok(v)
}

pub const SECRET_KEYS: &[&str] = &["chat_api_key", "jira_api_token", "confluence_api_token"];

pub fn mask_secret(v: &str) -> String {
    let n = v.chars().count();
    if n <= 4 {
        return "•".repeat(n);
    }
    let tail: String = v.chars().skip(n - 4).collect();
    format!("{}{}", "•".repeat(8), tail)
}

// (key, value) with secrets masked — what any UI should show
pub fn list_config_masked(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT key, value FROM config ORDER BY key")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(k, v)| {
            let shown = if SECRET_KEYS.contains(&k.as_str()) {
                mask_secret(&v)
            } else {
                v
            };
            (k, shown)
        })
        .collect())
}

pub fn reset_graph(conn: &Connection) -> Result<()> {
    for sql in [
        "DELETE FROM edge_mentions",
        "DELETE FROM graph_edges",
        "DELETE FROM node_vectors",
        "DELETE FROM graph_nodes",
        "DELETE FROM raw_items",
    ] {
        conn.execute(sql, [])?;
    }
    Ok(())
}

pub fn mark_all_for_reprocess(conn: &Connection) -> Result<i64> {
    conn.execute("UPDATE raw_items SET processed_for_graph = 0", [])?;
    Ok(conn.query_row("SELECT COUNT(*) FROM raw_items", [], |r| r.get(0))?)
}

#[derive(serde::Serialize)]
pub struct ConversationMeta {
    pub id: i64,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(serde::Serialize)]
pub struct StoredTurn {
    pub role: String,
    pub text: String,
    pub citations_json: String,
    pub tools_json: String,
}

pub fn create_conversation(conn: &Connection, title: &str) -> Result<i64> {
    conn.execute("INSERT INTO conversations (title) VALUES (?1)", [title])?;
    Ok(conn.last_insert_rowid())
}

pub fn add_turn(
    conn: &Connection,
    conversation_id: i64,
    role: &str,
    text: &str,
    citations_json: &str,
    tools_json: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO conversation_turns (conversation_id, role, text, citations_json, tools_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![conversation_id, role, text, citations_json, tools_json],
    )?;
    conn.execute(
        "UPDATE conversations SET updated_at = datetime('now') WHERE id = ?1",
        [conversation_id],
    )?;
    Ok(())
}

// drop empty shells so an abandoned "New conversation" click doesn't litter the list
pub fn delete_if_empty(conn: &Connection, conversation_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM conversations
          WHERE id = ?1
            AND NOT EXISTS (SELECT 1 FROM conversation_turns WHERE conversation_id = ?1)",
        [conversation_id],
    )?;
    Ok(())
}

pub fn list_conversations(conn: &Connection) -> Result<Vec<ConversationMeta>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, created_at, updated_at FROM conversations ORDER BY updated_at DESC LIMIT 100",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ConversationMeta {
                id: r.get(0)?,
                title: r.get(1)?,
                created_at: r.get(2)?,
                updated_at: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn load_conversation_turns(conn: &Connection, conversation_id: i64) -> Result<Vec<StoredTurn>> {
    let mut stmt = conn.prepare(
        "SELECT role, text, citations_json, tools_json
           FROM conversation_turns WHERE conversation_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([conversation_id], |r| {
            Ok(StoredTurn {
                role: r.get(0)?,
                text: r.get(1)?,
                citations_json: r.get(2)?,
                tools_json: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub const TODO_STATUSES: &[&str] = &["pending", "in_progress", "blocked", "done", "dismissed"];

pub fn is_valid_status(s: &str) -> bool {
    TODO_STATUSES.contains(&s)
}

// the statuses an open todo can be in — what we feed the model as context so it
// can resolve/advance them rather than re-create duplicates
pub const OPEN_STATUSES: &[&str] = &["pending", "in_progress", "blocked"];

#[derive(serde::Serialize)]
pub struct TodoEvent {
    pub kind: String,
    pub from_status: Option<String>,
    pub to_status: String,
    pub reason: String,
    pub quote: String,
    pub channel: String,
    pub created_at: String,
}

#[derive(serde::Serialize)]
pub struct Todo {
    pub id: i64,
    pub title: String,
    pub details: String,
    pub status: String,
    pub channel: String,
    pub auto_created: bool,
    pub created_at: String,
    pub updated_at: String,
    pub events: Vec<TodoEvent>,
}

pub struct OpenTodo {
    pub id: i64,
    pub title: String,
    pub details: String,
    pub status: String,
}

#[allow(clippy::too_many_arguments)]
pub fn create_todo(
    conn: &Connection,
    title: &str,
    details: &str,
    status: &str,
    source_id: Option<&str>,
    stream_id: Option<&str>,
    origin_external_id: Option<&str>,
    auto_created: bool,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO todos (title, details, status, source_id, stream_id, origin_external_id, auto_created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![title, details, status, source_id, stream_id, origin_external_id, auto_created as i64],
    )?;
    Ok(conn.last_insert_rowid())
}

#[allow(clippy::too_many_arguments)]
pub fn log_todo_event(
    conn: &Connection,
    todo_id: i64,
    kind: &str,
    from_status: Option<&str>,
    to_status: &str,
    reason: &str,
    quote: &str,
    channel: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO todo_events (todo_id, kind, from_status, to_status, reason, quote, channel)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![todo_id, kind, from_status, to_status, reason, quote, channel],
    )?;
    Ok(())
}

pub fn current_status(conn: &Connection, todo_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT status FROM todos WHERE id = ?1", [todo_id], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

// move a todo to a new status and record why. kind is 'auto' (sync decided) or
// 'manual' (the user dragged it). a no-op move (same status) is skipped.
pub fn update_todo_status(
    conn: &Connection,
    id: i64,
    status: &str,
    kind: &str,
    reason: &str,
    quote: &str,
    channel: &str,
) -> Result<bool> {
    let Some(from) = current_status(conn, id)? else {
        return Ok(false);
    };
    if from == status {
        return Ok(false);
    }
    conn.execute(
        "UPDATE todos SET status = ?1, updated_at = datetime('now') WHERE id = ?2",
        rusqlite::params![status, id],
    )?;
    log_todo_event(conn, id, kind, Some(&from), status, reason, quote, channel)?;
    Ok(true)
}

pub fn delete_todo(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM todos WHERE id = ?1", [id])?;
    conn.execute("DELETE FROM todo_vectors WHERE todo_id = ?1", [id.to_string()])?;
    Ok(())
}

// (id, title, details) for todos that don't have an embedding yet — embedded
// lazily at ask-time so we don't need the model loaded in the create paths
pub fn todos_needing_vectors(conn: &Connection) -> Result<Vec<(i64, String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, details FROM todos
          WHERE CAST(id AS TEXT) NOT IN (SELECT todo_id FROM todo_vectors)",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn upsert_todo_vector(conn: &Connection, id: i64, vec_json: &str) -> Result<()> {
    conn.execute("DELETE FROM todo_vectors WHERE todo_id = ?1", [id.to_string()])?;
    conn.execute(
        "INSERT INTO todo_vectors (todo_id, embedding) VALUES (?1, ?2)",
        rusqlite::params![id.to_string(), vec_json],
    )?;
    Ok(())
}

pub struct RelatedTodo {
    pub title: String,
    pub details: String,
    pub status: String,
    pub channel: String,
}

// the k todos most semantically similar to a query vector, ANY status, so the
// answer can report the board's current truth. mirrors the node_vectors KNN:
// vec0 wants the MATCH query on its own, then we hydrate each id.
pub fn search_related_todos(conn: &Connection, qvec_json: &str, k: i64) -> Result<Vec<RelatedTodo>> {
    let ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT todo_id FROM todo_vectors WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![qvec_json, k], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut out = Vec::new();
    for id in ids {
        let rt = conn
            .query_row(
                "SELECT t.title, t.details, t.status, COALESCE(s.name, t.stream_id, '')
                   FROM todos t
                   LEFT JOIN streams s ON s.source_id = t.source_id AND s.stream_id = t.stream_id
                  WHERE CAST(t.id AS TEXT) = ?1",
                [&id],
                |r| {
                    Ok(RelatedTodo {
                        title: r.get(0)?,
                        details: r.get(1)?,
                        status: r.get(2)?,
                        channel: r.get(3)?,
                    })
                },
            )
            .optional()?;
        if let Some(rt) = rt {
            out.push(rt);
        }
    }
    Ok(out)
}

// open todos with enough detail for the model to reason about resolving them
pub fn open_todos(conn: &Connection) -> Result<Vec<OpenTodo>> {
    let placeholders = OPEN_STATUSES
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id, title, details, status FROM todos WHERE status IN ({placeholders}) ORDER BY id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params = rusqlite::params_from_iter(OPEN_STATUSES.iter());
    let rows = stmt
        .query_map(params, |r| {
            Ok(OpenTodo {
                id: r.get(0)?,
                title: r.get(1)?,
                details: r.get(2)?,
                status: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn list_todos(conn: &Connection) -> Result<Vec<Todo>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.title, t.details, t.status,
                COALESCE(s.name, t.stream_id, ''), t.auto_created, t.created_at, t.updated_at
           FROM todos t
           LEFT JOIN streams s ON s.source_id = t.source_id AND s.stream_id = t.stream_id
          ORDER BY t.updated_at DESC, t.id DESC",
    )?;
    let mut todos = stmt
        .query_map([], |r| {
            Ok(Todo {
                id: r.get(0)?,
                title: r.get(1)?,
                details: r.get(2)?,
                status: r.get(3)?,
                channel: r.get(4)?,
                auto_created: r.get::<_, i64>(5)? != 0,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
                events: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut ev = conn.prepare(
        "SELECT kind, from_status, to_status, reason, quote, channel, created_at
           FROM todo_events WHERE todo_id = ?1 ORDER BY id",
    )?;
    for t in &mut todos {
        t.events = ev
            .query_map([t.id], |r| {
                Ok(TodoEvent {
                    kind: r.get(0)?,
                    from_status: r.get(1)?,
                    to_status: r.get(2)?,
                    reason: r.get(3)?,
                    quote: r.get(4)?,
                    channel: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(todos)
}
