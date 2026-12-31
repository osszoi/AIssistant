use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use aiss_core::gemini::{Approval, ApprovalGate, AskEvent, EventSink, Gemini};
use aiss_core::{db, embed, graph, query, schedule, source, sync, theme, webgraph};
use anyhow::Result;
use async_trait::async_trait;
use rusqlite::Connection;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::{mpsc, oneshot, Mutex};

// rusqlite's Connection isn't Sync, so the core's async fns (which hold &conn
// across awaits) produce !Send futures that tauri commands can't be. instead a
// dedicated thread owns the connection + embedder on a single-threaded runtime,
// and commands talk to it over this channel.
enum Req {
    Ask {
        question: String,
        app: AppHandle,
    },
    ConfigList {
        tx: oneshot::Sender<Result<Vec<(String, String)>>>,
    },
    ConfigGet {
        key: String,
        tx: oneshot::Sender<Result<Option<String>>>,
    },
    ConfigSet {
        key: String,
        value: String,
        tx: oneshot::Sender<Result<()>>,
    },
    GraphData {
        tx: oneshot::Sender<Result<Value>>,
    },
    HasSources {
        tx: oneshot::Sender<Result<bool>>,
    },
    LastSynced {
        tx: oneshot::Sender<Result<Option<String>>>,
    },
    SyncNow {
        app: AppHandle,
        tx: oneshot::Sender<Result<Value>>,
    },
    Reprocess {
        tx: oneshot::Sender<Result<Value>>,
    },
    Reset {
        tx: oneshot::Sender<Result<()>>,
    },
    Reauth {
        token: String,
        tx: oneshot::Sender<Result<String>>,
    },
    ListSources {
        tx: oneshot::Sender<Result<Vec<db::SourceRow>>>,
    },
    AddSource {
        kind: String,
        tx: oneshot::Sender<Result<String>>,
    },
    SetSourceEnabled {
        id: String,
        enabled: bool,
        tx: oneshot::Sender<Result<()>>,
    },
    DeleteSource {
        id: String,
        tx: oneshot::Sender<Result<()>>,
    },
    Backfill {
        app: AppHandle,
        source_id: String,
        days: i64,
        tx: oneshot::Sender<Result<Value>>,
    },
    ScheduleApply {
        tx: oneshot::Sender<Result<String>>,
    },
    NewConversation {
        tx: oneshot::Sender<Result<()>>,
    },
    ListConversations {
        tx: oneshot::Sender<Result<Vec<db::ConversationMeta>>>,
    },
    LoadConversation {
        id: i64,
        tx: oneshot::Sender<Result<Vec<db::StoredTurn>>>,
    },
    ListTodos {
        tx: oneshot::Sender<Result<Vec<db::Todo>>>,
    },
    SetTodoStatus {
        id: i64,
        status: String,
        tx: oneshot::Sender<Result<()>>,
    },
    CreateTodo {
        title: String,
        details: String,
        tx: oneshot::Sender<Result<i64>>,
    },
    DeleteTodo {
        id: i64,
        tx: oneshot::Sender<Result<()>>,
    },
}

pub struct AppState {
    req: mpsc::UnboundedSender<Req>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Approval>>>>,
}

struct TauriSink {
    app: AppHandle,
}

impl EventSink for TauriSink {
    fn emit(&self, ev: AskEvent) {
        let _ = match ev {
            AskEvent::Token(t) => self.app.emit("ask://token", t),
            AskEvent::TurnReset => self.app.emit("ask://reset", ()),
            AskEvent::Tool(d) => self.app.emit("ask://tool", d),
        };
    }
}

struct TauriGate {
    app: AppHandle,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Approval>>>>,
    next: Arc<AtomicU64>,
}

#[async_trait]
impl ApprovalGate for TauriGate {
    async fn approve(&mut self, calls: &[String]) -> Approval {
        let (tx, rx) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().await.insert(id, tx);
        let _ = self
            .app
            .emit("ask://approval", json!({ "id": id, "calls": calls }));
        // a dropped sender (e.g. UI closed) counts as a denial
        rx.await.unwrap_or(Approval::Deny(None))
    }
}

struct Worker {
    conn: Connection,
    embedder: Option<embed::Embedder>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Approval>>>>,
    next_approval: Arc<AtomicU64>,
    conversation_id: Option<i64>,
    history: Vec<query::Turn>,
}

// how many prior turns to replay to the model — bounds token growth on long chats
const HISTORY_TURN_CAP: usize = 20;

impl Worker {
    async fn handle(&mut self, req: Req) {
        match req {
            Req::Ask { question, app } => {
                let result = self.run_ask(&app, &question).await;
                match result {
                    Ok(answer) => {
                        let _ = app.emit("ask://done", &answer);
                    }
                    Err(e) => {
                        let _ = app.emit("ask://error", e.to_string());
                    }
                }
            }
            Req::ConfigList { tx } => {
                let _ = tx.send(db::list_config_masked(&self.conn));
            }
            Req::ConfigGet { key, tx } => {
                let _ = tx.send(db::get_config(&self.conn, &key));
            }
            Req::ConfigSet { key, value, tx } => {
                let r = db::set_config(&self.conn, &key, &value);
                if r.is_ok() && key == "theme" {
                    theme::set_by_key(&value);
                }
                let _ = tx.send(r);
            }
            Req::GraphData { tx } => {
                let _ = tx.send(
                    webgraph::ensure_layout(&self.conn).and_then(|_| {
                        let nodes = webgraph::load_nodes(&self.conn)?;
                        let edges = webgraph::load_edges(&self.conn)?;
                        Ok(json!({ "nodes": nodes, "edges": edges }))
                    }),
                );
            }
            Req::HasSources { tx } => {
                let _ = tx.send(db::has_sources(&self.conn));
            }
            Req::LastSynced { tx } => {
                let _ = tx.send(db::last_synced(&self.conn));
            }
            Req::SyncNow { app, tx } => {
                let _ = tx.send(self.run_sync(&app).await);
            }
            Req::Reprocess { tx } => {
                let r = async {
                    let n = db::mark_all_for_reprocess(&self.conn)?;
                    let extraction = graph::extract_pending(&self.conn, false).await?;
                    Ok(json!({ "marked": n, "extraction": extraction_json(extraction) }))
                }
                .await;
                let _ = tx.send(r);
            }
            Req::Reset { tx } => {
                let _ = tx.send(db::reset_graph(&self.conn));
            }
            Req::Reauth { token, tx } => {
                let r = async {
                    use source::Source as _;
                    let src = source::slack::SlackSource::new(&token);
                    let who = src.test_connection().await?;
                    let (id, label) = src.identity().await?;
                    sync::register_source(&self.conn, &id, "slack", &label, Some(&token))?;
                    Ok(format!("{who} ({id})"))
                }
                .await;
                let _ = tx.send(r);
            }
            Req::ListSources { tx } => {
                let _ = tx.send(db::list_sources(&self.conn));
            }
            Req::AddSource { kind, tx } => {
                let _ = tx.send(self.add_source(&kind).await);
            }
            Req::SetSourceEnabled { id, enabled, tx } => {
                let _ = tx.send(db::set_source_enabled(&self.conn, &id, enabled));
            }
            Req::DeleteSource { id, tx } => {
                let _ = tx.send(db::delete_source(&self.conn, &id));
            }
            Req::Backfill { app, source_id, days, tx } => {
                let _ = tx.send(self.run_backfill(&app, &source_id, days).await);
            }
            Req::ScheduleApply { tx } => {
                let _ = tx.send(schedule::apply(&self.conn));
            }
            Req::NewConversation { tx } => {
                // drop the just-started shell if it never got a turn, then reset
                if let Some(id) = self.conversation_id.take() {
                    let _ = db::delete_if_empty(&self.conn, id);
                }
                self.history.clear();
                let _ = tx.send(Ok(()));
            }
            Req::ListConversations { tx } => {
                let _ = tx.send(db::list_conversations(&self.conn));
            }
            Req::LoadConversation { id, tx } => {
                let r = db::load_conversation_turns(&self.conn, id);
                if let Ok(turns) = &r {
                    self.conversation_id = Some(id);
                    self.history = turns
                        .iter()
                        .map(|t| query::Turn {
                            role: t.role.clone(),
                            text: t.text.clone(),
                        })
                        .collect();
                }
                let _ = tx.send(r);
            }
            Req::ListTodos { tx } => {
                let _ = tx.send(db::list_todos(&self.conn));
            }
            Req::SetTodoStatus { id, status, tx } => {
                let r = if db::is_valid_status(&status) {
                    db::update_todo_status(&self.conn, id, &status, "manual", "Moved manually", "", "")
                        .map(|_| ())
                } else {
                    Err(anyhow::anyhow!("invalid status: {status}"))
                };
                let _ = tx.send(r);
            }
            Req::CreateTodo { title, details, tx } => {
                let r = db::create_todo(
                    &self.conn,
                    title.trim(),
                    details.trim(),
                    "pending",
                    None,
                    None,
                    None,
                    false,
                )
                .and_then(|id| {
                    db::log_todo_event(&self.conn, id, "created", None, "pending", "Added manually", "", "")?;
                    Ok(id)
                });
                let _ = tx.send(r);
            }
            Req::DeleteTodo { id, tx } => {
                let _ = tx.send(db::delete_todo(&self.conn, id));
            }
        }
    }

    async fn run_ask(&mut self, app: &AppHandle, question: &str) -> Result<query::Answer> {
        let api_key = db::get_config(&self.conn, "chat_api_key")?
            .ok_or_else(|| anyhow::anyhow!("No chat API key configured — set one in Settings."))?;
        let model = db::get_config(&self.conn, "chat_model")?
            .unwrap_or_else(|| "gemini-3-flash-preview".into());

        if self.embedder.is_none() {
            let _ = app.emit("ask://status", "Loading embedding model…");
            self.embedder = Some(embed::Embedder::new()?);
        }
        let embedder = self.embedder.as_mut().unwrap();

        let gemini = Gemini::new(api_key, model);
        let mut gate = TauriGate {
            app: app.clone(),
            pending: self.pending.clone(),
            next: self.next_approval.clone(),
        };
        let sink = TauriSink { app: app.clone() };

        let recent: Vec<query::Turn> = self
            .history
            .iter()
            .rev()
            .take(HISTORY_TURN_CAP)
            .rev()
            .cloned()
            .collect();
        let answer =
            query::ask(&self.conn, embedder, &gemini, question, &recent, &mut gate, &sink).await?;

        if self.conversation_id.is_none() {
            self.conversation_id = Some(db::create_conversation(&self.conn, &title_from(question))?);
        }
        let conv_id = self.conversation_id.unwrap();
        let citations_json = serde_json::to_string(&answer.citations).unwrap_or_else(|_| "[]".into());
        let tools_json = serde_json::to_string(&answer.tools_used).unwrap_or_else(|_| "[]".into());
        db::add_turn(&self.conn, conv_id, "user", question, "[]", "[]")?;
        db::add_turn(&self.conn, conv_id, "assistant", &answer.text, &citations_json, &tools_json)?;
        self.history.push(query::Turn {
            role: "user".into(),
            text: question.to_string(),
        });
        self.history.push(query::Turn {
            role: "assistant".into(),
            text: answer.text.clone(),
        });

        Ok(answer)
    }

    async fn run_sync(&mut self, app: &AppHandle) -> Result<Value> {
        let _ = app.emit("sync://progress", json!({ "phase": "fetch", "label": "all sources" }));
        let report = sync::run_sync(&self.conn).await?;
        let _ = app.emit(
            "sync://fetched",
            json!({ "streams": report.streams, "new_items": report.new_items }),
        );
        let extraction = self.extract_with_progress(app, true).await?;
        Ok(json!({
            "streams": report.streams,
            "new_items": report.new_items,
            "extraction": extraction_json(extraction),
        }))
    }

    // run extraction while streaming per-batch progress to the UI over sync://progress
    async fn extract_with_progress(
        &self,
        app: &AppHandle,
        detect_todos: bool,
    ) -> Result<graph::ExtractOutcome> {
        let _ = app.emit(
            "sync://progress",
            json!({ "phase": "extract", "done": 0, "total": 0, "label": "preparing…" }),
        );
        let cb = |done: usize, total: usize, label: &str| {
            let _ = app.emit(
                "sync://progress",
                json!({ "phase": "extract", "done": done, "total": total, "label": label }),
            );
        };
        let out = graph::extract_pending_with_progress(&self.conn, detect_todos, Some(&cb)).await;
        let _ = app.emit("sync://progress", json!({ "phase": "done" }));
        out
    }

    async fn add_source(&mut self, kind: &str) -> Result<String> {
        use source::Source as _;
        match kind {
            "gdrive" => {
                let src = source::gdrive::GoogleDriveSource::new(14);
                let who = src.test_connection().await?;
                sync::register_source(&self.conn, "gdrive", "gdrive", "Google Drive", None)?;
                Ok(who)
            }
            other => Err(anyhow::anyhow!(
                "can't add source kind '{other}' here (slack is added with its token)"
            )),
        }
    }

    async fn run_backfill(&mut self, app: &AppHandle, source_id: &str, days: i64) -> Result<Value> {
        let _ = app.emit("sync://progress", json!({ "phase": "fetch", "label": source_id }));
        let report = sync::run_backfill_days(&self.conn, source_id, days).await?;
        let _ = app.emit(
            "sync://fetched",
            json!({ "streams": report.streams, "new_items": report.new_items }),
        );
        let extraction = self.extract_with_progress(app, true).await?;
        Ok(json!({
            "streams": report.streams,
            "new_items": report.new_items,
            "extraction": extraction_json(extraction),
        }))
    }
}

// first line of the opening question, trimmed to a sane title length
fn title_from(question: &str) -> String {
    let first = question.lines().next().unwrap_or(question).trim();
    let cut: String = first.chars().take(60).collect();
    if first.chars().count() > 60 {
        format!("{cut}…")
    } else if cut.is_empty() {
        "Untitled".into()
    } else {
        cut
    }
}

fn extraction_json(e: graph::ExtractOutcome) -> Value {
    match e {
        graph::ExtractOutcome::Nothing => json!({ "status": "nothing" }),
        graph::ExtractOutcome::NoApiKey => json!({ "status": "no_api_key" }),
        graph::ExtractOutcome::Done(g) => json!({
            "status": "done",
            "items_processed": g.items_processed,
            "nodes_created": g.nodes_created,
            "nodes_merged": g.nodes_merged,
            "edges": g.edges,
            "todos_created": g.todos_created,
            "todos_updated": g.todos_updated,
        }),
    }
}

fn spawn_worker(
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Approval>>>>,
    next_approval: Arc<AtomicU64>,
) -> mpsc::UnboundedSender<Req> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Req>();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("building db worker runtime");
        rt.block_on(async move {
            let conn = db::open().expect("opening database");
            if let Ok(Some(t)) = db::get_config(&conn, "theme") {
                theme::set_by_key(&t);
            }
            let mut worker = Worker {
                conn,
                embedder: None,
                pending,
                next_approval,
                conversation_id: None,
                history: Vec::new(),
            };
            while let Some(req) = rx.recv().await {
                worker.handle(req).await;
            }
        });
    });
    tx
}

async fn request<T>(
    state: &State<'_, AppState>,
    make: impl FnOnce(oneshot::Sender<Result<T>>) -> Req,
) -> Result<T, String> {
    let (tx, rx) = oneshot::channel();
    state
        .req
        .send(make(tx))
        .map_err(|_| "backend worker is gone".to_string())?;
    rx.await
        .map_err(|_| "backend worker dropped the request".to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn ask(app: AppHandle, state: State<'_, AppState>, question: String) -> Result<(), String> {
    let question = question.trim().to_string();
    if question.is_empty() {
        return Err("empty question".into());
    }
    state
        .req
        .send(Req::Ask { question, app })
        .map_err(|_| "backend worker is gone".to_string())
}

#[tauri::command]
async fn approval_respond(
    state: State<'_, AppState>,
    id: u64,
    allow: bool,
    reason: Option<String>,
) -> Result<(), String> {
    let Some(tx) = state.pending.lock().await.remove(&id) else {
        return Err(format!("no pending approval with id {id}"));
    };
    let verdict = if allow {
        Approval::Allow
    } else {
        Approval::Deny(reason)
    };
    let _ = tx.send(verdict);
    Ok(())
}

#[tauri::command]
async fn config_list(state: State<'_, AppState>) -> Result<Vec<(String, String)>, String> {
    request(&state, |tx| Req::ConfigList { tx }).await
}

#[tauri::command]
async fn config_get(state: State<'_, AppState>, key: String) -> Result<Option<String>, String> {
    request(&state, |tx| Req::ConfigGet { key, tx }).await
}

#[tauri::command]
async fn config_set(
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<(), String> {
    request(&state, |tx| Req::ConfigSet { key, value, tx }).await
}

#[tauri::command]
fn themes() -> Value {
    let palettes: Vec<Value> = theme::THEMES
        .iter()
        .map(|t| {
            json!({
                "key": t.key,
                "name": t.name,
                "base": theme::hex(t.base),
                "surface": theme::hex(t.surface),
                "text": theme::hex(t.text),
                "subtle": theme::hex(t.subtle),
                "accent": theme::hex(t.accent),
                "accent2": theme::hex(t.accent2),
                "green": theme::hex(t.green),
                "yellow": theme::hex(t.yellow),
                "red": theme::hex(t.red),
                "person": theme::hex(t.person),
                "topic": theme::hex(t.topic),
                "decision": theme::hex(t.decision),
                "task": theme::hex(t.task),
            })
        })
        .collect();
    json!(palettes)
}

#[tauri::command]
async fn graph_data(state: State<'_, AppState>) -> Result<Value, String> {
    request(&state, |tx| Req::GraphData { tx }).await
}

#[tauri::command]
async fn has_sources(state: State<'_, AppState>) -> Result<bool, String> {
    request(&state, |tx| Req::HasSources { tx }).await
}

#[tauri::command]
async fn last_synced(state: State<'_, AppState>) -> Result<Option<String>, String> {
    request(&state, |tx| Req::LastSynced { tx }).await
}

#[tauri::command]
async fn sync_now(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    request(&state, |tx| Req::SyncNow { app, tx }).await
}

#[tauri::command]
async fn reprocess(state: State<'_, AppState>) -> Result<Value, String> {
    request(&state, |tx| Req::Reprocess { tx }).await
}

#[tauri::command]
async fn reset(state: State<'_, AppState>) -> Result<(), String> {
    request(&state, |tx| Req::Reset { tx }).await
}

#[tauri::command]
async fn reauth(state: State<'_, AppState>, token: String) -> Result<String, String> {
    request(&state, |tx| Req::Reauth { token, tx }).await
}

#[tauri::command]
async fn list_sources(state: State<'_, AppState>) -> Result<Vec<db::SourceRow>, String> {
    request(&state, |tx| Req::ListSources { tx }).await
}

#[tauri::command]
async fn add_source(state: State<'_, AppState>, kind: String) -> Result<String, String> {
    request(&state, |tx| Req::AddSource { kind, tx }).await
}

#[tauri::command]
async fn set_source_enabled(
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    request(&state, |tx| Req::SetSourceEnabled { id, enabled, tx }).await
}

#[tauri::command]
async fn delete_source(state: State<'_, AppState>, id: String) -> Result<(), String> {
    request(&state, |tx| Req::DeleteSource { id, tx }).await
}

#[tauri::command]
async fn backfill(
    app: AppHandle,
    state: State<'_, AppState>,
    source_id: String,
    days: i64,
) -> Result<Value, String> {
    request(&state, |tx| Req::Backfill { app, source_id, days, tx }).await
}

#[tauri::command]
async fn schedule_apply(state: State<'_, AppState>) -> Result<String, String> {
    request(&state, |tx| Req::ScheduleApply { tx }).await
}

#[tauri::command]
async fn new_conversation(state: State<'_, AppState>) -> Result<(), String> {
    request(&state, |tx| Req::NewConversation { tx }).await
}

#[tauri::command]
async fn list_conversations(
    state: State<'_, AppState>,
) -> Result<Vec<db::ConversationMeta>, String> {
    request(&state, |tx| Req::ListConversations { tx }).await
}

#[tauri::command]
async fn load_conversation(
    state: State<'_, AppState>,
    id: i64,
) -> Result<Vec<db::StoredTurn>, String> {
    request(&state, |tx| Req::LoadConversation { id, tx }).await
}

#[tauri::command]
async fn list_todos(state: State<'_, AppState>) -> Result<Vec<db::Todo>, String> {
    request(&state, |tx| Req::ListTodos { tx }).await
}

#[tauri::command]
async fn set_todo_status(
    state: State<'_, AppState>,
    id: i64,
    status: String,
) -> Result<(), String> {
    request(&state, |tx| Req::SetTodoStatus { id, status, tx }).await
}

#[tauri::command]
async fn create_todo(
    state: State<'_, AppState>,
    title: String,
    details: String,
) -> Result<i64, String> {
    request(&state, |tx| Req::CreateTodo { title, details, tx }).await
}

#[tauri::command]
async fn delete_todo(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    request(&state, |tx| Req::DeleteTodo { id, tx }).await
}

#[tauri::command]
fn schedule_status() -> Result<String, String> {
    schedule::status().map_err(|e| e.to_string())
}

// headless sync for cron: `aiss-app sync` runs this and exits instead of opening the GUI.
// same current-thread runtime trick as the worker since rusqlite's Connection isn't Send.
pub fn run_sync_cli() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("building sync runtime");
    let code = rt.block_on(async {
        let conn = match db::open() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("aiss sync: opening database: {e}");
                return 1;
            }
        };
        match sync::run_sync(&conn).await {
            Ok(r) => println!(
                "Fetched: {} stream(s) checked, {} new item(s) stored.",
                r.streams, r.new_items
            ),
            Err(e) => {
                eprintln!("aiss sync: {e}");
                return 1;
            }
        }
        match graph::extract_pending(&conn, true).await {
            Ok(graph::ExtractOutcome::Done(g)) => println!(
                "Graph updated: {} item(s) processed, {} node(s) created, {} merged, {} edge mention(s), {} node(s) positioned.",
                g.items_processed, g.nodes_created, g.nodes_merged, g.edges, g.nodes_positioned
            ),
            Ok(graph::ExtractOutcome::Nothing) => println!("No new items to extract."),
            Ok(graph::ExtractOutcome::NoApiKey) => {
                println!("No chat API key configured — skipping graph extraction.")
            }
            Err(e) => {
                eprintln!("aiss sync: extraction: {e}");
                return 1;
            }
        }
        0
    });
    std::process::exit(code);
}

pub fn run() {
    // webkitgtk's dmabuf renderer is broken-slow on nvidia proprietary drivers,
    // tanking webgl (the sigma graph). must be set before the webview spawns.
    #[cfg(target_os = "linux")]
    std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");

    let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Approval>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let next_approval = Arc::new(AtomicU64::new(1));
    let req = spawn_worker(pending.clone(), next_approval);
    let state = AppState { req, pending };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            ask,
            approval_respond,
            config_list,
            config_get,
            config_set,
            themes,
            graph_data,
            has_sources,
            last_synced,
            sync_now,
            reprocess,
            reset,
            reauth,
            list_sources,
            add_source,
            set_source_enabled,
            delete_source,
            backfill,
            schedule_apply,
            schedule_status,
            new_conversation,
            list_conversations,
            load_conversation,
            list_todos,
            set_todo_status,
            create_todo,
            delete_todo,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
