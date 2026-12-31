use anyhow::Result;
use async_trait::async_trait;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
    Frame, Terminal,
};
use rusqlite::Connection;
use std::io::{self, Stdout};
use std::time::Duration;

use aiss_core::db;
use aiss_core::embed::Embedder;
use aiss_core::gemini::Gemini;
use aiss_core::query;
use aiss_core::theme;
use super::colors::{accent, accent2, base, green, rt, subtle, surface, text, yellow};


const TABS: &[&str] = &["Dashboard", "Ask", "Explorer", "Settings"];

const CADENCES: &[(&str, &str)] = &[
    ("manual", "Manual"),
    ("15m", "Every 15 minutes"),
    ("1h", "Hourly"),
    ("6h", "Every 6 hours"),
    ("1d", "Once a day"),
];

#[derive(Default)]
struct Stats {
    sources: i64,
    streams: i64,
    items: i64,
    nodes: i64,
    edges: i64,
    last_sync: Option<String>,
}

struct NodeRow {
    kind: String,
    name: String,
}

struct Citation {
    label: String,
    src_name: String,
    rel_type: String,
    tgt_name: String,
    channel: String,
}

struct App {
    tab: usize,
    stats: Stats,
    nodes: Vec<NodeRow>,
    explorer_sel: ListState,
    config: Vec<(String, String)>,
    schedule_idx: usize,
    config_sel: usize,
    editing_config: bool,
    config_buf: String,

    ask_input: String,
    ask_question: Option<String>,
    ask_answer: Option<String>,
    ask_citations: Vec<Citation>,
    ask_tools: Vec<String>,
    ask_scroll: u16,
    ask_busy: bool,
    ask_status: Option<String>,

    api_key: Option<String>,
    model: String,
    embedder: Option<Embedder>,
    should_quit: bool,
}

type Term = Terminal<CrosstermBackend<Stdout>>;

pub async fn run(conn: &Connection) -> Result<()> {
    let mut term = setup_terminal()?;
    let res = run_loop(&mut term, conn).await;
    restore_terminal(&mut term)?;
    res
}

async fn run_loop(term: &mut Term, conn: &Connection) -> Result<()> {
    let mut app = App::load(conn)?;
    // pre-build the browser graph so 'g' opens instantly
    let _ = aiss_core::webgraph::generate(conn);

    loop {
        term.draw(|f| draw(f, &mut app))?;
        if app.should_quit {
            return Ok(());
        }

        if !event::poll(Duration::from_millis(150))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if app.editing_config {
            let cfg_key = app.config.get(app.config_sel).map(|(k, _)| k.clone());
            let options = cfg_key.as_deref().and_then(enum_options);
            match key.code {
                KeyCode::Enter => {
                    if let Some(k) = &cfg_key {
                        db::set_config(conn, k, app.config_buf.trim())?;
                        apply_config_side_effects(conn, &mut app, k);
                        app.config = load_config(conn)?;
                    }
                    app.editing_config = false;
                }
                KeyCode::Esc => app.editing_config = false,
                // enum fields cycle through their valid values; free-text fields type
                KeyCode::Left | KeyCode::Right if options.is_some() => {
                    let opts = options.unwrap();
                    let cur = opts.iter().position(|o| *o == app.config_buf).unwrap_or(0);
                    let n = opts.len();
                    let next = if key.code == KeyCode::Left {
                        (cur + n - 1) % n
                    } else {
                        (cur + 1) % n
                    };
                    app.config_buf = opts[next].to_string();
                }
                KeyCode::Backspace if options.is_none() => {
                    app.config_buf.pop();
                }
                KeyCode::Char(c) if options.is_none() => app.config_buf.push(c),
                _ => {}
            }
            continue;
        }

        match key.code {
            KeyCode::Esc => app.should_quit = true,
            KeyCode::Tab => app.tab = (app.tab + 1) % TABS.len(),
            KeyCode::BackTab => app.tab = (app.tab + TABS.len() - 1) % TABS.len(),
            // number keys jump tabs, except in Ask where they're typed
            KeyCode::Char(c @ '1'..='4') if app.tab != 1 => {
                app.tab = c as usize - '1' as usize;
            }
            // open the interactive graph in the browser (typed in Ask)
            KeyCode::Char('g') | KeyCode::Char('G') if app.tab != 1 => {
                if let Ok(p) = aiss_core::webgraph::generate(conn) {
                    let _ = aiss_core::webgraph::open_in_browser(&p);
                }
            }
            _ => handle_view_key(term, conn, &mut app, key.code).await?,
        }
    }
}

async fn handle_view_key(
    term: &mut Term,
    conn: &Connection,
    app: &mut App,
    code: KeyCode,
) -> Result<()> {
    match app.tab {
        1 => match code {
            KeyCode::Enter => {
                if !app.ask_input.trim().is_empty() {
                    run_ask(term, conn, app).await?;
                }
            }
            // arrows scroll the answer (chars are reserved for typing the question)
            KeyCode::Up => app.ask_scroll = app.ask_scroll.saturating_sub(1),
            KeyCode::Down => app.ask_scroll = app.ask_scroll.saturating_add(1),
            KeyCode::PageUp => app.ask_scroll = app.ask_scroll.saturating_sub(10),
            KeyCode::PageDown => app.ask_scroll = app.ask_scroll.saturating_add(10),
            KeyCode::Backspace => {
                app.ask_input.pop();
            }
            KeyCode::Char(c) => app.ask_input.push(c),
            _ => {}
        },
        2 => match code {
            KeyCode::Up | KeyCode::Char('k') => select_prev(&mut app.explorer_sel, app.nodes.len()),
            KeyCode::Down | KeyCode::Char('j') => {
                select_next(&mut app.explorer_sel, app.nodes.len())
            }
            _ => {}
        },
        3 => match code {
            KeyCode::Char('k') | KeyCode::Up => app.config_sel = app.config_sel.saturating_sub(1),
            KeyCode::Char('j') | KeyCode::Down => {
                if app.config_sel + 1 < app.config.len() {
                    app.config_sel += 1;
                }
            }
            KeyCode::Enter => {
                if let Some((_, v)) = app.config.get(app.config_sel) {
                    app.config_buf = v.clone();
                    app.editing_config = true;
                }
            }
            _ => {}
        },
        _ => {}
    }
    Ok(())
}

// config keys whose value is one of a fixed set — edited by cycling, not typing
fn enum_options(key: &str) -> Option<Vec<String>> {
    match key {
        "theme" => Some(theme::THEMES.iter().map(|t| t.key.to_string()).collect()),
        "schedule" => Some(CADENCES.iter().map(|(k, _)| k.to_string()).collect()),
        _ => None,
    }
}

// keep live state in sync when a stored-config value is edited directly
fn apply_config_side_effects(conn: &Connection, app: &mut App, key: &str) {
    match key {
        "theme" => {
            if let Some(i) = theme::THEMES
                .iter()
                .position(|t| t.key == app.config_buf.trim())
            {
                theme::set_index(i);
            }
        }
        "schedule" => {
            if let Some(i) = CADENCES.iter().position(|(k, _)| *k == app.config_buf.trim()) {
                app.schedule_idx = i;
                let _ = save_schedule(conn, app);
            }
        }
        _ => {}
    }
}

async fn run_ask(term: &mut Term, conn: &Connection, app: &mut App) -> Result<()> {
    let Some(api_key) = app.api_key.clone() else {
        app.ask_answer = Some("No chat API key configured — set one in Settings.".into());
        return Ok(());
    };
    let question = app.ask_input.clone();
    app.ask_input.clear();
    app.ask_question = Some(question.clone());
    app.ask_scroll = 0;
    app.ask_busy = true;
    app.ask_answer = None;
    app.ask_citations.clear();
    app.ask_tools.clear();

    if app.embedder.is_none() {
        app.ask_status = Some("Loading local embedding model…".into());
        term.draw(|f| draw(f, app))?;
        app.embedder = Some(Embedder::new()?);
    }
    app.ask_status = Some("Searching your memory…".into());
    term.draw(|f| draw(f, app))?;

    let gemini = Gemini::new(api_key, app.model.clone());
    let embedder = app.embedder.as_mut().unwrap();
    let mut gate = TuiApprovalGate { term };
    let result = query::ask(
        conn,
        embedder,
        &gemini,
        &question,
        &[],
        &mut gate,
        &aiss_core::gemini::NullSink,
    )
    .await;

    app.ask_busy = false;
    app.ask_status = None;
    match result {
        Ok(ans) => {
            app.ask_answer = Some(ans.text);
            app.ask_tools = ans.tools_used;
            app.ask_citations = ans
                .citations
                .into_iter()
                .map(|c| Citation {
                    label: c.label,
                    src_name: c.src_name,
                    rel_type: c.rel_type,
                    tgt_name: c.tgt_name,
                    channel: c.channel,
                })
                .collect();
        }
        Err(e) => app.ask_answer = Some(format!("Error: {e}")),
    }
    Ok(())
}

// human-in-the-loop tool approval, driving the terminal directly while the
// agentic loop is parked waiting for a decision.
struct TuiApprovalGate<'a> {
    term: &'a mut Term,
}

#[async_trait]
impl aiss_core::gemini::ApprovalGate for TuiApprovalGate<'_> {
    async fn approve(&mut self, pending: &[String]) -> aiss_core::gemini::Approval {
        use aiss_core::gemini::Approval;
        let mut reason_mode = false;
        let mut reason = String::new();
        let decision = loop {
            let _ = self
                .term
                .draw(|f| draw_approval(f, pending, reason_mode, &reason));
            if !event::poll(Duration::from_millis(150)).unwrap_or(false) {
                continue;
            }
            let Ok(Event::Key(k)) = event::read() else {
                continue;
            };
            if k.kind != KeyEventKind::Press {
                continue;
            }
            if reason_mode {
                match k.code {
                    KeyCode::Enter => break Approval::Deny(Some(reason.clone())),
                    KeyCode::Esc => {
                        reason_mode = false;
                        reason.clear();
                    }
                    KeyCode::Backspace => {
                        reason.pop();
                    }
                    KeyCode::Char(c) => reason.push(c),
                    _ => {}
                }
            } else {
                match k.code {
                    KeyCode::Char('a' | 'y' | 'A' | 'Y') | KeyCode::Enter => break Approval::Allow,
                    KeyCode::Char('d' | 'n' | 'D' | 'N') | KeyCode::Esc => {
                        break Approval::Deny(None)
                    }
                    KeyCode::Tab => reason_mode = true,
                    _ => {}
                }
            }
        };
        // dismiss the modal right away so it doesn't linger while tools run
        let _ = self.term.draw(draw_running);
        decision
    }
}

// a centered region `pct_w`% wide and `h` rows tall (lazygit-style modal)
fn centered_rect(area: Rect, pct_w: u16, h: u16) -> Rect {
    let w = (area.width * pct_w / 100).min(area.width);
    let h = h.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}

fn dim_backdrop(f: &mut Frame) {
    let area = f.area();
    f.render_widget(Clear, area);
    f.render_widget(Block::default().style(Style::default().bg(base())), area);
}

// shown the instant the user responds, replacing the modal until the answer lands
fn draw_running(f: &mut Frame) {
    dim_backdrop(f);
    let modal = centered_rect(f.area(), 40, 3);
    f.render_widget(Clear, modal);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "⠿ running…",
            Style::default().fg(subtle()),
        )))
        .alignment(ratatui::layout::Alignment::Center)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(subtle())),
        ),
        modal,
    );
}

fn draw_approval(f: &mut Frame, pending: &[String], reason_mode: bool, reason: &str) {
    let mut lines = vec![
        Line::from(Span::styled(
            "The model wants more tool calls than its budget allows:",
            Style::default().fg(text()).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    for p in pending {
        lines.push(Line::from(vec![
            Span::styled("  $ ", Style::default().fg(subtle())),
            Span::styled(p.clone(), Style::default().fg(green())),
        ]));
    }
    lines.push(Line::from(""));
    if reason_mode {
        lines.push(Line::from(vec![
            Span::styled("deny reason: ", Style::default().fg(yellow())),
            Span::styled(format!("{reason}█"), Style::default().fg(text())),
        ]));
        lines.push(Line::from(Span::styled(
            "Enter to send the denial · Esc to go back",
            Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "[a/y/Enter] approve   ·   [d/n/Esc] deny   ·   [Tab] deny with a reason",
            Style::default().fg(subtle()),
        )));
    }

    dim_backdrop(f);
    // size by WRAPPED height. word-wrapping (esp. long unbreakable tokens like
    // URLs) can take more rows than a char-count predicts, so over-count with a
    // ceiling + 1 row of slack per non-empty line to never clip the legend/input.
    let inner_w = (f.area().width * 60 / 100).saturating_sub(4).max(1) as usize;
    let wrapped: usize = lines
        .iter()
        .map(|l| {
            let w: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
            if w == 0 {
                1
            } else {
                w.div_ceil(inner_w) + 1
            }
        })
        .sum();
    let h = ((wrapped as u16) + 4).min(f.area().height.saturating_sub(2)); // borders+padding
    let modal = centered_rect(f.area(), 60, h);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent()))
        .title(Span::styled(
            " Approve tool calls ",
            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
        ))
        .padding(Padding::uniform(1));
    f.render_widget(Clear, modal);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(block), modal);
}

impl App {
    fn load(conn: &Connection) -> Result<Self> {
        let stats = load_stats(conn)?;
        let nodes = load_nodes(conn)?;
        let config = load_config(conn)?;
        let schedule = db::get_config(conn, "schedule")?.unwrap_or_else(|| "manual".into());
        let schedule_idx = CADENCES.iter().position(|(k, _)| *k == schedule).unwrap_or(0);
        let api_key = db::get_config(conn, "chat_api_key")?;
        let model =
            db::get_config(conn, "chat_model")?.unwrap_or_else(|| "gemini-3-flash-preview".into());

        let mut explorer_sel = ListState::default();
        if !nodes.is_empty() {
            explorer_sel.select(Some(0));
        }

        Ok(Self {
            tab: 0,
            stats,
            nodes,
            explorer_sel,
            config,
            schedule_idx,
            config_sel: 0,
            editing_config: false,
            config_buf: String::new(),
            ask_input: String::new(),
            ask_question: None,
            ask_answer: None,
            ask_citations: vec![],
            ask_tools: vec![],
            ask_scroll: 0,
            ask_busy: false,
            ask_status: None,
            api_key,
            model,
            embedder: None,
            should_quit: false,
        })
    }
}

fn save_schedule(conn: &Connection, app: &App) -> Result<()> {
    db::set_config(conn, "schedule", CADENCES[app.schedule_idx].0)?;
    let _ = aiss_core::schedule::apply(conn); // best-effort cron refresh
    Ok(())
}

// ---------- data loading ----------

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
}

fn load_stats(conn: &Connection) -> Result<Stats> {
    Ok(Stats {
        sources: count(conn, "SELECT COUNT(*) FROM sources WHERE enabled=1"),
        streams: count(conn, "SELECT COUNT(*) FROM streams"),
        items: count(conn, "SELECT COUNT(*) FROM raw_items"),
        nodes: count(conn, "SELECT COUNT(*) FROM graph_nodes"),
        edges: count(conn, "SELECT COUNT(*) FROM graph_edges"),
        last_sync: conn
            .query_row("SELECT MAX(updated_at) FROM sync_state", [], |r| r.get(0))
            .ok()
            .flatten(),
    })
}

fn load_nodes(conn: &Connection) -> Result<Vec<NodeRow>> {
    let mut stmt =
        conn.prepare("SELECT type, name FROM graph_nodes ORDER BY updated_at DESC LIMIT 200")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(NodeRow {
                kind: r.get(0)?,
                name: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_config(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT key, value FROM config ORDER BY key")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn select_next(state: &mut ListState, len: usize) {
    if len == 0 {
        return;
    }
    let i = state.selected().map_or(0, |i| (i + 1).min(len - 1));
    state.select(Some(i));
}

fn select_prev(state: &mut ListState, len: usize) {
    if len == 0 {
        return;
    }
    let i = state.selected().map_or(0, |i| i.saturating_sub(1));
    state.select(Some(i));
}

// ---------- rendering ----------

fn draw(f: &mut Frame, app: &mut App) {
    let full = f.area();
    f.render_widget(Block::default().style(Style::default().bg(base())), full);

    let rows = Layout::vertical([
        Constraint::Length(1), // title
        Constraint::Length(1), // gap
        Constraint::Length(1), // tabs
        Constraint::Length(1), // rule
        Constraint::Length(1), // gap
        Constraint::Min(5),    // body
        Constraint::Length(3), // footer
    ])
    .margin(1)
    .split(full);

    draw_title(f, rows[0]);
    draw_tabs(f, rows[2], app.tab);
    draw_rule(f, rows[3]);
    let body = rows[5];
    match app.tab {
        0 => draw_dashboard(f, body, app),
        1 => draw_ask(f, body, app),
        2 => draw_explorer(f, body, app),
        _ => draw_settings(f, body, app),
    }
    draw_footer(f, rows[6], app.tab);
}

fn draw_title(f: &mut Frame, area: Rect) {
    let line = Line::from(vec![
        Span::styled("✦ ", Style::default().fg(yellow())),
        Span::styled(
            "aissistant",
            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  your second brain", Style::default().fg(subtle())),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn draw_tabs(f: &mut Frame, area: Rect, current: usize) {
    let mut spans = Vec::new();
    for (i, t) in TABS.iter().enumerate() {
        if i == current {
            spans.push(Span::styled(
                format!("  {}  ", t),
                Style::default()
                    .fg(base())
                    .bg(accent())
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                format!("  {}·{}  ", i + 1, t),
                Style::default().fg(subtle()).bg(surface()),
            ));
        }
        spans.push(Span::raw("  "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_rule(f: &mut Frame, area: Rect) {
    let w = area.width as usize;
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(w),
            Style::default().fg(surface()),
        ))),
        area,
    );
}

fn panel(title: &str, color: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(color))
        .title(Span::styled(
            format!(" {} ", title.to_string()),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::default().fg(text()))
}

fn draw_dashboard(f: &mut Frame, area: Rect, app: &App) {
    let s = &app.stats;
    let last = s.last_sync.clone().unwrap_or_else(|| "never".into());
    let lines = vec![
        stat_line("Sources", s.sources, accent()),
        stat_line("Streams", s.streams, accent()),
        stat_line("Items stored", s.items, accent()),
        Line::from(""),
        stat_line("Graph nodes", s.nodes, green()),
        stat_line("Graph edges", s.edges, green()),
        Line::from(""),
        Line::from(vec![
            Span::styled("Last sync   ", Style::default().fg(subtle())),
            Span::styled(last, Style::default().fg(text())),
        ]),
        Line::from(vec![
            Span::styled("Schedule    ", Style::default().fg(subtle())),
            Span::styled(CADENCES[app.schedule_idx].1, Style::default().fg(text())),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Run `aiss sync` to pull new activity. Switch tabs with Tab / number keys.",
            Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
        )),
    ];
    f.render_widget(Paragraph::new(lines).block(panel("Dashboard", accent2())), area);
}

fn stat_line(label: &str, value: i64, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<12}"), Style::default().fg(subtle())),
        Span::styled(
            value.to_string(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ])
}

fn draw_ask(f: &mut Frame, area: Rect, app: &mut App) {
    let parts =
        Layout::vertical([Constraint::Length(3), Constraint::Length(1), Constraint::Min(3)])
            .split(area);
    let rows = [parts[0], parts[2]];

    let input = Line::from(vec![
        Span::styled(&app.ask_input, Style::default().fg(text())),
        Span::styled("█", Style::default().fg(accent())),
    ]);
    f.render_widget(
        Paragraph::new(input).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(accent()))
                .title(Span::styled(
                    " Ask your memory (Enter to send) ",
                    Style::default().fg(accent()).add_modifier(Modifier::BOLD),
                ))
                .padding(Padding::horizontal(1)),
        ),
        rows[0],
    );

    let mut lines: Vec<Line> = Vec::new();
    if let Some(q) = &app.ask_question {
        lines.push(Line::from(Span::styled(
            q.clone(),
            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
    }
    if app.ask_busy {
        lines.push(Line::from(Span::styled(
            format!("⠿ {}", app.ask_status.clone().unwrap_or_default()),
            Style::default().fg(subtle()),
        )));
    } else if let Some(ans) = &app.ask_answer {
        lines.extend(answer_lines(ans));
        if !app.ask_tools.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Ran live",
                Style::default().fg(green()).add_modifier(Modifier::BOLD),
            )));
            for t in &app.ask_tools {
                lines.push(Line::from(Span::styled(
                    format!("  $ {t}"),
                    Style::default().fg(subtle()),
                )));
            }
        }
        if !app.ask_citations.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Sources",
                Style::default().fg(subtle()).add_modifier(Modifier::BOLD),
            )));
            for c in &app.ask_citations {
                let spans = vec![
                    Span::styled(format!("  [{}] ", c.label), Style::default().fg(accent2())),
                    Span::styled(c.src_name.clone(), Style::default().fg(text())),
                    Span::styled(format!(" —{}→ ", c.rel_type), Style::default().fg(green())),
                    Span::styled(c.tgt_name.clone(), Style::default().fg(text())),
                    Span::styled(format!("  (#{})", c.channel), Style::default().fg(subtle())),
                ];
                lines.push(Line::from(spans));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(
            "Ask anything you've discussed — e.g. \"what did we decide about X?\"",
            Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
        )));
    }

    // estimate wrapped height so we can clamp the scroll offset to the content
    let inner_w = rows[1].width.saturating_sub(2).max(1) as usize;
    let inner_h = rows[1].height.saturating_sub(2);
    let wrapped: usize = lines
        .iter()
        .map(|l| {
            let w: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
            (w / inner_w) + 1
        })
        .sum();
    let max_scroll = (wrapped as u16).saturating_sub(inner_h);
    app.ask_scroll = app.ask_scroll.min(max_scroll);

    let more = if app.ask_scroll < max_scroll { " ↓ more " } else { "" };
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .scroll((app.ask_scroll, 0))
            .block(panel("Answer", accent2()).title_bottom(Span::styled(
                more,
                Style::default().fg(subtle()),
            ))),
        rows[1],
    );
}

// render the LLM's markdown answer into styled lines: headings, bullets, and
// inline **bold** / *italic* / `code` / [F#] citation refs. links are left as-is.
fn answer_lines(answer: &str) -> Vec<Line<'static>> {
    let base = Style::default().fg(text());
    let mut out = Vec::new();
    for raw in answer.lines() {
        let trimmed = raw.trim_start();
        let indent = raw.len() - trimmed.len();

        if let Some(rest) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let heading = base.fg(accent()).add_modifier(Modifier::BOLD);
            out.push(Line::from(inline_spans(rest, heading)));
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            let pad = " ".repeat(indent.min(8));
            let mut spans = vec![Span::styled(format!("{pad}• "), base.fg(accent()))];
            spans.extend(inline_spans(rest, base));
            out.push(Line::from(spans));
            continue;
        }

        out.push(Line::from(inline_spans(raw, base)));
    }
    out
}

// inline emphasis -> styled spans. ** before * so bold wins over italic.
fn inline_spans(s: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        if let Some((inner, after)) = take_delim(rest, "`", "`") {
            push_plain(&mut spans, &mut buf, base);
            spans.push(Span::styled(inner.to_string(), base.fg(green())));
            rest = after;
        } else if let Some((inner, after)) = take_emph(rest, "**") {
            push_plain(&mut spans, &mut buf, base);
            spans.push(Span::styled(inner.to_string(), base.add_modifier(Modifier::BOLD)));
            rest = after;
        } else if let Some((inner, after)) =
            take_emph(rest, "*").or_else(|| take_emph(rest, "_"))
        {
            push_plain(&mut spans, &mut buf, base);
            spans.push(Span::styled(inner.to_string(), base.add_modifier(Modifier::ITALIC)));
            rest = after;
        } else {
            let ch = rest.chars().next().unwrap();
            buf.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    push_plain(&mut spans, &mut buf, base);
    spans
}

// `rest` opens with `open`? then return (inner, tail-after-close). empty inner rejected.
fn take_delim<'a>(rest: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
    let after_open = rest.strip_prefix(open)?;
    let end = after_open.find(close)?;
    if end == 0 {
        return None;
    }
    Some((&after_open[..end], &after_open[end + close.len()..]))
}

// emphasis (* / _ / **) must not hug whitespace — keeps "2 * 3" and stray "**" literal
fn take_emph<'a>(rest: &'a str, delim: &str) -> Option<(&'a str, &'a str)> {
    let (inner, after) = take_delim(rest, delim, delim)?;
    if inner.starts_with(char::is_whitespace) || inner.ends_with(char::is_whitespace) {
        return None;
    }
    Some((inner, after))
}

// flush the plain-text buffer, coloring [F#] / [F#, F#] citation refs
fn push_plain(spans: &mut Vec<Span<'static>>, buf: &mut String, base: Style) {
    if buf.is_empty() {
        return;
    }
    let s = std::mem::take(buf);
    let mut rest = s.as_str();
    while let Some(start) = rest.find("[F") {
        let tail = &rest[start..];
        if let Some(close) = tail.find(']') {
            let token = &tail[..=close];
            let body = &token[1..token.len() - 1];
            let cite = body.starts_with('F')
                && body.chars().any(|c| c.is_ascii_digit())
                && body
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == ',' || c == ' ' || c == 'F');
            if cite {
                if start > 0 {
                    spans.push(Span::styled(rest[..start].to_string(), base));
                }
                spans.push(Span::styled(token.to_string(), base.fg(accent2())));
                rest = &rest[start + token.len()..];
                continue;
            }
        }
        let cut = start + 2;
        spans.push(Span::styled(rest[..cut].to_string(), base));
        rest = &rest[cut..];
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_string(), base));
    }
}

fn draw_explorer(f: &mut Frame, area: Rect, app: &mut App) {
    if app.nodes.is_empty() {
        f.render_widget(
            Paragraph::new("No graph yet. Run `aiss sync` to build memories.")
                .style(Style::default().fg(subtle()))
                .block(panel("Explorer", accent2())),
            area,
        );
        return;
    }
    let items: Vec<ListItem> = app
        .nodes
        .iter()
        .map(|n| {
            ListItem::new(Line::from(vec![
                Span::styled(format!("{:<10}", n.kind), Style::default().fg(type_color(&n.kind))),
                Span::styled(n.name.clone(), Style::default().fg(text())),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(panel("Explorer — recent memories", accent2()))
        .highlight_style(Style::default().bg(surface()).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");
    f.render_stateful_widget(list, area, &mut app.explorer_sel);
}

fn type_color(kind: &str) -> Color {
    let t = theme::current();
    rt(match kind {
        "Person" => t.person,
        "Topic" => t.topic,
        "Decision" => t.decision,
        "Task" => t.task,
        _ => t.text,
    })
}

fn draw_settings(f: &mut Frame, area: Rect, app: &App) {
    let mut lines = vec![
        Line::from(Span::styled(
            "Configuration",
            Style::default().fg(text()).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "select a row and press Enter to edit it",
            Style::default().fg(subtle()),
        )),
        Line::from(""),
    ];
    for (i, (k, v)) in app.config.iter().enumerate() {
        let selected = i == app.config_sel;
        let secret = k.ends_with("api_key") || k.ends_with("api_token");
        let editing = selected && app.editing_config;
        let is_enum = enum_options(k).is_some();

        let value_span = if editing {
            let shown = if is_enum {
                format!("◄ {} ►", app.config_buf)
            } else {
                format!("{}█", app.config_buf)
            };
            Span::styled(shown, Style::default().fg(accent()).add_modifier(Modifier::BOLD))
        } else {
            let shown = if secret { mask(v) } else { v.clone() };
            let style = if selected {
                Style::default().fg(accent()).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(text())
            };
            Span::styled(shown, style)
        };

        let marker = if selected { "› " } else { "  " };
        let key_style = if selected {
            Style::default().fg(accent())
        } else {
            Style::default().fg(subtle())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{marker}{k:<22}"), key_style),
            value_span,
        ]));
    }
    lines.push(Line::from(""));
    let editing_enum = app
        .config
        .get(app.config_sel)
        .map(|(k, _)| enum_options(k).is_some())
        .unwrap_or(false);
    let hint = if app.editing_config && editing_enum {
        "←/→ to choose · Enter to save · Esc to cancel"
    } else if app.editing_config {
        "type a value · Enter to save · Esc to cancel"
    } else {
        "j/k to select · Enter to edit"
    };
    lines.push(Line::from(Span::styled(
        hint,
        Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
    )));
    f.render_widget(Paragraph::new(lines).block(panel("Settings", accent2())), area);
}

fn draw_footer(f: &mut Frame, area: Rect, tab: usize) {
    let hints: Vec<(&str, &str)> = match tab {
        1 => vec![("type", "question"), ("Enter", "ask"), ("↑/↓", "scroll"), ("Tab", "switch"), ("Esc", "quit")],
        2 => vec![("↑/↓", "browse"), ("g", "graph"), ("Tab", "switch"), ("Esc", "quit")],
        3 => vec![("j/k", "select"), ("Enter", "edit"), ("Tab", "switch"), ("Esc", "quit")],
        _ => vec![("g", "open graph"), ("Tab", "switch view"), ("1-4", "jump"), ("Esc", "quit")],
    };
    let mut spans = vec![Span::raw(" ")];
    for (k, d) in hints {
        spans.push(Span::styled(
            format!(" {k} "),
            Style::default().fg(base()).bg(accent()).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {d}   "), Style::default().fg(subtle())));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(surface()))
                .padding(Padding::horizontal(1)),
        ),
        area,
    );
}

fn mask(v: &str) -> String {
    let n = v.chars().count();
    if n <= 4 {
        return "•".repeat(n);
    }
    let tail: String = v.chars().skip(n - 4).collect();
    format!("{}{}", "•".repeat(8), tail)
}

fn setup_terminal() -> Result<Term> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

fn restore_terminal(term: &mut Term) -> Result<()> {
    disable_raw_mode()?;
    execute!(term.backend_mut(), LeaveAlternateScreen)?;
    term.show_cursor()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;

    fn render(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn bold_italic_code_render_and_strip_markers() {
        let spans = inline_spans("a **bold** b *it* c `cd`", Style::default());
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "a bold b it c cd");
        assert!(spans.iter().any(|s| s.content == "bold"
            && s.style.add_modifier.contains(Modifier::BOLD)));
        assert!(spans.iter().any(|s| s.content == "it"
            && s.style.add_modifier.contains(Modifier::ITALIC)));
    }

    #[test]
    fn citations_are_split_out() {
        let spans = inline_spans("see [F25] and [F14, F16] ok", Style::default());
        assert!(spans.iter().any(|s| s.content == "[F25]"));
        assert!(spans.iter().any(|s| s.content == "[F14, F16]"));
    }

    #[test]
    fn headings_and_bullets() {
        let lines = answer_lines("# Title\n- one\n*   two");
        assert_eq!(render(&lines[0]), "Title");
        assert!(lines[0].spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(render(&lines[1]).starts_with("• "));
        assert!(render(&lines[2]).contains('•'));
    }

    #[test]
    fn unmatched_markers_are_literal() {
        let spans = inline_spans("2 * 3 = 6 and ** alone", Style::default());
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "2 * 3 = 6 and ** alone");
    }
}
