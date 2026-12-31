mod tui;

use aiss_core::{db, embed, gemini, graph, query, schedule, source, sync, theme, webgraph};
use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "aiss", about = "Local-first multi-source memory")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch + extract from all configured sources, then exit
    Sync,
    /// Ask a one-off question from the shell
    Ask { query: Vec<String> },
    /// Inspect or change configuration values
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Re-run graph extraction over already-fetched items (does not fetch)
    Reprocess,
    /// Extract only the pending (unprocessed) items into the graph — no fetch,
    /// no re-mark. Used to fold in items pushed straight into raw_items.
    Extract,
    /// Update the Slack token (after adding scopes / reinstalling the app)
    Reauth { token: String },
    /// Dev: wipe the extracted graph + stored items (keeps config, sources, cursors)
    Reset,
    /// Generate the interactive memory graph and open it in your browser
    Graph,
    /// Install/refresh the background sync schedule (cron) from your config
    Schedule {
        #[command(subcommand)]
        action: Option<ScheduleAction>,
    },
}

#[derive(Subcommand)]
enum ScheduleAction {
    /// Apply the configured cadence to cron (default)
    Apply,
    /// Show the current managed cron entry
    Status,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// List all config keys (secrets are masked)
    List,
    /// Get a single config value
    Get { key: String },
    /// Set a config value (e.g. chat_model gemini-2.5-flash)
    Set { key: String, value: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let conn = db::open()?;
    if let Some(t) = db::get_config(&conn, "theme")? {
        theme::set_by_key(&t);
    }

    match cli.command {
        Some(Command::Sync) => cmd_sync(&conn).await,
        Some(Command::Ask { query }) => cmd_ask(&conn, &query.join(" ")).await,
        Some(Command::Config { action }) => cmd_config(&conn, action),
        Some(Command::Reprocess) => cmd_reprocess(&conn).await,
        Some(Command::Extract) => run_extraction(&conn, true).await,
        Some(Command::Reauth { token }) => cmd_reauth(&conn, &token).await,
        Some(Command::Reset) => cmd_reset(&conn),
        Some(Command::Graph) => cmd_graph(&conn),
        Some(Command::Schedule { action }) => cmd_schedule(&conn, action),
        None => {
            if db::has_sources(&conn)? {
                tui::dashboard::run(&conn).await
            } else {
                tui::onboarding::run(&conn).await
            }
        }
    }
}

async fn cmd_sync(conn: &rusqlite::Connection) -> Result<()> {
    println!("Syncing all sources…");
    let report = sync::run_sync(conn).await?;
    println!(
        "Fetched: {} stream(s) checked, {} new item(s) stored.",
        report.streams, report.new_items
    );
    run_extraction(conn, true).await
}

async fn run_extraction(conn: &rusqlite::Connection, detect_todos: bool) -> Result<()> {
    println!("Extracting graph from new items (first run downloads bge-m3, ~1–2 min)…");
    match graph::extract_pending(conn, detect_todos).await? {
        graph::ExtractOutcome::Nothing => println!("No new items to extract."),
        graph::ExtractOutcome::NoApiKey => {
            println!("No chat API key configured — skipping graph extraction. (Run `aiss` to set one.)")
        }
        graph::ExtractOutcome::Done(g) => println!(
            "Graph updated: {} item(s) processed, {} node(s) created, {} merged, {} edge mention(s), {} todo(s) created, {} updated, {} node(s) positioned.",
            g.items_processed, g.nodes_created, g.nodes_merged, g.edges, g.todos_created, g.todos_updated, g.nodes_positioned
        ),
    }
    Ok(())
}

fn cmd_config(conn: &rusqlite::Connection, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::List => {
            for (k, shown) in db::list_config_masked(conn)? {
                println!("{k} = {shown}");
            }
        }
        ConfigAction::Get { key } => match db::get_config(conn, &key)? {
            Some(v) => println!("{v}"),
            None => println!("(not set)"),
        },
        ConfigAction::Set { key, value } => {
            db::set_config(conn, &key, &value)?;
            println!("✓ {key} updated.");
        }
    }
    Ok(())
}

async fn cmd_reprocess(conn: &rusqlite::Connection) -> Result<()> {
    let n = db::mark_all_for_reprocess(conn)?;
    println!("Marked {n} item(s) for re-extraction.");
    run_extraction(conn, false).await
}

fn cmd_graph(conn: &rusqlite::Connection) -> Result<()> {
    let path = webgraph::generate(conn)?;
    println!("Graph written to {}", path.display());
    webgraph::open_in_browser(&path)?;
    println!("Opening in your browser…");
    Ok(())
}

fn cmd_schedule(conn: &rusqlite::Connection, action: Option<ScheduleAction>) -> Result<()> {
    match action.unwrap_or(ScheduleAction::Apply) {
        ScheduleAction::Apply => println!("{}", schedule::apply(conn)?),
        ScheduleAction::Status => println!("{}", schedule::status()?),
    }
    Ok(())
}

fn cmd_reset(conn: &rusqlite::Connection) -> Result<()> {
    db::reset_graph(conn)?;
    println!("✓ Graph + stored items wiped. Sources, config, and sync cursors kept.");
    Ok(())
}

async fn cmd_reauth(conn: &rusqlite::Connection, token: &str) -> Result<()> {
    let token = token.trim();
    use source::Source as _;
    let src = source::slack::SlackSource::new(token);
    let who = src.test_connection().await?;
    let (id, label) = src.identity().await?;
    sync::register_source(conn, &id, "slack", &label, Some(token))?;
    println!("✓ Token updated for {who} ({id}).");
    Ok(())
}

async fn cmd_ask(conn: &rusqlite::Connection, question: &str) -> Result<()> {
    let question = question.trim();
    if question.is_empty() {
        println!("Usage: aiss ask \"your question\"");
        return Ok(());
    }
    let Some(api_key) = db::get_config(conn, "chat_api_key")? else {
        println!("No chat API key configured. Run `aiss` to set one.");
        return Ok(());
    };
    let model =
        db::get_config(conn, "chat_model")?.unwrap_or_else(|| "gemini-3-flash-preview".into());

    let mut embedder = embed::Embedder::new()?;
    let gemini = gemini::Gemini::new(api_key, model);
    let mut gate = gemini::AutoDeny;
    let answer =
        query::ask(conn, &mut embedder, &gemini, question, &[], &mut gate, &gemini::NullSink).await?;

    println!("\n{}\n", answer.text);
    if !answer.tools_used.is_empty() {
        println!("Ran live:");
        for t in &answer.tools_used {
            println!("  $ {t}");
        }
        println!();
    }
    if !answer.citations.is_empty() {
        println!("Sources:");
        for c in &answer.citations {
            println!(
                "  [{}] {} —{}→ {}  (#{})",
                c.label, c.src_name, c.rel_type, c.tgt_name, c.channel
            );
            let evidence = if !c.quote.trim().is_empty() {
                c.quote.trim()
            } else {
                c.context.trim()
            };
            if !evidence.is_empty() {
                println!("      \"{evidence}\"", );
            }
        }
    }
    Ok(())
}

