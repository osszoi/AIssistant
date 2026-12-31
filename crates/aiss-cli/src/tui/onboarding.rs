use anyhow::Result;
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
    widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap},
    Frame, Terminal,
};
use rusqlite::Connection;
use std::io::{self, Stdout};
use std::time::Duration;

use aiss_core::db;
use aiss_core::source::{slack::SlackSource, Source};
use aiss_core::sync;
use super::colors::{accent, accent2, base, green, red, subtle, surface, text, yellow};


const STEP_LABELS: &[&str] = &["Welcome", "Models", "Slack", "You", "Schedule", "Done"];

const CADENCES: &[(&str, &str)] = &[
    ("manual", "Manual — I'll run `aiss sync` myself"),
    ("15m", "Every 15 minutes"),
    ("1h", "Hourly"),
    ("6h", "Every 6 hours"),
    ("1d", "Once a day"),
];

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Welcome,
    GeminiKey,
    SlackToken,
    TestConnection,
    Name,
    Schedule,
    Done,
}

impl Step {
    // which stepper pill is active
    fn pill(self) -> usize {
        match self {
            Step::Welcome => 0,
            Step::GeminiKey => 1,
            Step::SlackToken | Step::TestConnection => 2,
            Step::Name => 3,
            Step::Schedule => 4,
            Step::Done => 5,
        }
    }
}

struct Wizard {
    step: Step,
    gemini_key: String,
    slack_token: String,
    test_msg: Option<Result<String, String>>,
    testing: bool,
    user_name: String,
    name_prefilled: bool,
    cadence_idx: usize,
    aborted: bool,
}

impl Wizard {
    fn new() -> Self {
        Self {
            step: Step::Welcome,
            gemini_key: String::new(),
            slack_token: String::new(),
            test_msg: None,
            testing: false,
            user_name: String::new(),
            name_prefilled: false,
            cadence_idx: 0,
            aborted: false,
        }
    }
}

type Term = Terminal<CrosstermBackend<Stdout>>;

pub async fn run(conn: &Connection) -> Result<()> {
    let mut term = setup_terminal()?;
    let result = run_loop(&mut term).await;
    restore_terminal(&mut term)?;

    let wiz = result?;
    if wiz.aborted {
        println!("Onboarding cancelled. Run `aiss` again to finish setup.");
        return Ok(());
    }

    persist(conn, &wiz).await?;
    match aiss_core::schedule::apply(conn) {
        Ok(msg) => println!("\n  {msg}"),
        Err(e) => println!("\n  (Could not install cron automatically: {e}. Run `aiss schedule` later.)"),
    }
    println!("\n  ✓ Setup complete. Run `aiss sync` to start collecting, or `aiss` for the dashboard.\n");
    Ok(())
}

async fn run_loop(term: &mut Term) -> Result<Wizard> {
    let mut wiz = Wizard::new();

    loop {
        term.draw(|f| draw(f, &wiz))?;

        if !event::poll(Duration::from_millis(150))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if key.code == KeyCode::Esc {
            wiz.aborted = true;
            return Ok(wiz);
        }

        match wiz.step {
            Step::Welcome => {
                if key.code == KeyCode::Enter {
                    wiz.step = Step::GeminiKey;
                }
            }
            Step::GeminiKey => match key.code {
                KeyCode::Enter => wiz.step = Step::SlackToken,
                KeyCode::Backspace => {
                    wiz.gemini_key.pop();
                }
                KeyCode::Char(c) => wiz.gemini_key.push(c),
                _ => {}
            },
            Step::SlackToken => match key.code {
                KeyCode::Enter => {
                    wiz.test_msg = None;
                    wiz.step = Step::TestConnection;
                }
                KeyCode::Backspace => {
                    wiz.slack_token.pop();
                }
                KeyCode::Char(c) => wiz.slack_token.push(c),
                _ => {}
            },
            Step::TestConnection => match key.code {
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    wiz.testing = true;
                    term.draw(|f| draw(f, &wiz))?;
                    wiz.test_msg = Some(test_slack(&wiz.slack_token).await);
                    wiz.testing = false;
                }
                KeyCode::Enter => {
                    if matches!(wiz.test_msg, Some(Ok(_))) {
                        if wiz.user_name.trim().is_empty() {
                            let src = SlackSource::new(wiz.slack_token.trim());
                            if let Ok(Some(n)) = src.my_name().await {
                                wiz.user_name = n;
                                wiz.name_prefilled = true;
                            }
                        }
                        wiz.step = Step::Name;
                    }
                }
                KeyCode::Char('b') | KeyCode::Char('B') => wiz.step = Step::SlackToken,
                _ => {}
            },
            Step::Name => match key.code {
                KeyCode::Enter => {
                    if !wiz.user_name.trim().is_empty() {
                        wiz.step = Step::Schedule;
                    }
                }
                KeyCode::Backspace => {
                    wiz.user_name.pop();
                }
                KeyCode::Char(c) => wiz.user_name.push(c),
                _ => {}
            },
            Step::Schedule => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    wiz.cadence_idx = wiz.cadence_idx.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if wiz.cadence_idx + 1 < CADENCES.len() {
                        wiz.cadence_idx += 1;
                    }
                }
                KeyCode::Enter => wiz.step = Step::Done,
                _ => {}
            },
            Step::Done => {
                if key.code == KeyCode::Enter {
                    return Ok(wiz);
                }
            }
        }
    }
}

async fn test_slack(token: &str) -> Result<String, String> {
    if token.trim().is_empty() {
        return Err("Token is empty — paste your xoxp- token first.".into());
    }
    let src = SlackSource::new(token.trim());
    src.test_connection().await.map_err(|e| e.to_string())
}

async fn persist(conn: &Connection, wiz: &Wizard) -> Result<()> {
    if !wiz.gemini_key.trim().is_empty() {
        db::set_config(conn, "chat_api_key", wiz.gemini_key.trim())?;
    }
    let token = wiz.slack_token.trim();
    if !token.is_empty() {
        let src = SlackSource::new(token);
        let (id, label) = src.identity().await?;
        sync::register_source(conn, &id, "slack", &label, Some(token))?;
    }
    if !wiz.user_name.trim().is_empty() {
        db::set_config(conn, "user_name", wiz.user_name.trim())?;
    }
    db::set_config(conn, "schedule", CADENCES[wiz.cadence_idx].0)?;
    Ok(())
}

// ---------- rendering ----------

fn draw(f: &mut Frame, wiz: &Wizard) {
    let full = f.area();
    f.render_widget(Block::default().style(Style::default().bg(base())), full);

    let area = center_h(full, 92);
    let rows = Layout::vertical([
        Constraint::Length(4), // banner
        Constraint::Length(1), // stepper
        Constraint::Min(6),    // body
        Constraint::Length(3), // footer
    ])
    .margin(1)
    .split(area);

    draw_banner(f, rows[0]);
    draw_stepper(f, rows[1], wiz.step.pill());
    draw_body(f, rows[2], wiz);
    draw_footer(f, rows[3], wiz);
}

fn draw_banner(f: &mut Frame, area: Rect) {
    let title = Line::from(vec![
        Span::styled("✦ ", Style::default().fg(yellow())),
        Span::styled(
            "a i s s i s t a n t",
            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
        ),
    ]);
    let sub = Line::from(Span::styled(
        "your local-first second brain · nothing leaves your machine but chat",
        Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
    ));
    let p = Paragraph::new(vec![Line::from(""), title, sub])
        .block(Block::default().padding(Padding::horizontal(1)));
    f.render_widget(p, area);
}

fn draw_stepper(f: &mut Frame, area: Rect, current: usize) {
    let mut spans = vec![Span::raw(" ")];
    for (i, label) in STEP_LABELS.iter().enumerate() {
        let (sym, color, modi) = if i < current {
            ("✓", green(), Modifier::empty())
        } else if i == current {
            ("●", accent(), Modifier::BOLD)
        } else {
            ("○", subtle(), Modifier::empty())
        };
        spans.push(Span::styled(
            format!("{sym} {label}"),
            Style::default().fg(color).add_modifier(modi),
        ));
        if i + 1 < STEP_LABELS.len() {
            spans.push(Span::styled("  ──  ", Style::default().fg(surface())));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn body_block<'a>(title: &'a str, accent: Color) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::default().fg(text()))
}

fn draw_body(f: &mut Frame, area: Rect, wiz: &Wizard) {
    match wiz.step {
        Step::Welcome => {
            let lines = vec![
                Line::from(Span::styled(
                    "Welcome! Let's set up your second brain.",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("In a few steps we'll:"),
                bullet("Connect a chat model (Gemini) for understanding & answers."),
                bullet("Add Slack as your first source of memories."),
                bullet("Pick how often it should quietly sync in the background."),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Embeddings run ", Style::default().fg(subtle())),
                    Span::styled("locally on your GPU", Style::default().fg(green())),
                    Span::styled(
                        " — only chat requests ever leave this machine.",
                        Style::default().fg(subtle()),
                    ),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Press ", Style::default().fg(subtle())),
                    key("Enter"),
                    Span::styled(" to begin.", Style::default().fg(subtle())),
                ]),
            ];
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: true })
                    .block(body_block("Welcome", accent2())),
                area,
            );
        }

        Step::GeminiKey => {
            let split = Layout::vertical([Constraint::Min(6), Constraint::Length(3)]).split(area);

            let guide = vec![
                Line::from(Span::styled(
                    "How to get your Gemini API key",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                stepn(1, "Open Google AI Studio:"),
                url("      https://aistudio.google.com/apikey"),
                stepn(2, "Sign in with your Google account."),
                stepn(3, "Click \"Create API key\" (you can pick or create a project)."),
                stepn(4, "Copy the key and paste it below."),
                Line::from(""),
                Line::from(Span::styled(
                    "It's free to start. The key is stored locally in your database.",
                    Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
                )),
            ];
            f.render_widget(
                Paragraph::new(guide)
                    .wrap(Wrap { trim: true })
                    .block(body_block("Models — Gemini API key", accent())),
                split[0],
            );
            f.render_widget(input_field("API key", &mask(&wiz.gemini_key)), split[1]);
        }

        Step::SlackToken => {
            let split = Layout::vertical([Constraint::Min(6), Constraint::Length(3)]).split(area);

            let guide = vec![
                Line::from(Span::styled(
                    "How to get a Slack user token",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                stepn(1, "Create an app (\"From scratch\"), pick your workspace:"),
                url("      https://api.slack.com/apps"),
                stepn(2, "In the left menu, open \"OAuth & Permissions\"."),
                stepn(3, "Under \"User Token Scopes\", add ALL of these:"),
                Line::from(Span::styled(
                    "      ⚠ both the history AND the read scopes are required",
                    Style::default().fg(yellow()).add_modifier(Modifier::BOLD),
                )),
                scope_line("channels:history  groups:history  im:history  mpim:history"),
                scope_line("channels:read     groups:read     im:read     mpim:read"),
                scope_line("users:read        files:read"),
                stepn(4, "Click \"Install to Workspace\" and authorize."),
                stepn(5, "Copy the \"User OAuth Token\" (starts with xoxp-) below."),
            ];
            f.render_widget(
                Paragraph::new(guide)
                    .wrap(Wrap { trim: true })
                    .block(body_block("Slack — connect your workspace", accent())),
                split[0],
            );
            f.render_widget(input_field("User token (xoxp-…)", &mask(&wiz.slack_token)), split[1]);
        }

        Step::TestConnection => {
            let mut lines = vec![
                Line::from(Span::styled(
                    "Let's make sure the token works.",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Press ", Style::default().fg(subtle())),
                    key("T"),
                    Span::styled(" to test the connection.", Style::default().fg(subtle())),
                ]),
                Line::from(""),
            ];

            if wiz.testing {
                lines.push(Line::from(Span::styled(
                    "⠿  Testing connection…",
                    Style::default().fg(yellow()).add_modifier(Modifier::BOLD),
                )));
            } else {
                match &wiz.test_msg {
                    None => lines.push(Line::from(Span::styled(
                        "Not tested yet.",
                        Style::default().fg(subtle()),
                    ))),
                    Some(Ok(s)) => {
                        lines.push(Line::from(Span::styled(
                            format!("✓  Connected to {s}"),
                            Style::default().fg(green()).add_modifier(Modifier::BOLD),
                        )));
                        lines.push(Line::from(""));
                        lines.push(Line::from(vec![
                            Span::styled("Press ", Style::default().fg(subtle())),
                            key("Enter"),
                            Span::styled(" to continue.", Style::default().fg(subtle())),
                        ]));
                    }
                    Some(Err(e)) => {
                        lines.push(Line::from(Span::styled(
                            format!("✗  {e}"),
                            Style::default().fg(red()).add_modifier(Modifier::BOLD),
                        )));
                        lines.push(Line::from(""));
                        lines.push(Line::from(vec![
                            Span::styled("Press ", Style::default().fg(subtle())),
                            key("B"),
                            Span::styled(" to go back and fix the token.", Style::default().fg(subtle())),
                        ]));
                    }
                }
            }
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: true })
                    .block(body_block("Slack — test connection", accent())),
                area,
            );
        }

        Step::Name => {
            let split = Layout::vertical([Constraint::Min(6), Constraint::Length(3)]).split(area);

            let mut guide = vec![
                Line::from(Span::styled(
                    "What should I call you?",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(
                    "When you ask things like \"what are my pending tasks?\", I use your name",
                ),
                Line::from("to know which person and which messages are you."),
                Line::from(""),
            ];
            if wiz.name_prefilled {
                guide.push(Line::from(vec![
                    Span::styled("✓ ", Style::default().fg(green())),
                    Span::styled(
                        "Pre-filled from Slack — edit it if you'd prefer something else.",
                        Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
                    ),
                ]));
            } else {
                guide.push(Line::from(Span::styled(
                    "Type the name your teammates know you by.",
                    Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
                )));
            }
            f.render_widget(
                Paragraph::new(guide)
                    .wrap(Wrap { trim: true })
                    .block(body_block("You — your name", accent())),
                split[0],
            );
            f.render_widget(input_field("Your name", &wiz.user_name), split[1]);
        }

        Step::Schedule => {
            let mut lines = vec![
                Line::from(Span::styled(
                    "How often should aissistant sync in the background?",
                    Style::default().fg(text()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
            ];
            for (i, (_, label)) in CADENCES.iter().enumerate() {
                if i == wiz.cadence_idx {
                    lines.push(Line::from(vec![
                        Span::styled("  ▶ ", Style::default().fg(accent())),
                        Span::styled(
                            *label,
                            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled("    ", Style::default()),
                        Span::styled(*label, Style::default().fg(text())),
                    ]));
                }
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "You can change this anytime in Settings.",
                Style::default().fg(subtle()).add_modifier(Modifier::ITALIC),
            )));
            f.render_widget(
                Paragraph::new(lines).block(body_block("Schedule", accent())),
                area,
            );
        }

        Step::Done => {
            let cadence = CADENCES[wiz.cadence_idx].1;
            let lines = vec![
                Line::from(Span::styled(
                    "🎉  You're all set!",
                    Style::default().fg(green()).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                check("Gemini chat model configured"),
                check("Slack source connected"),
                check(&format!("I'll call you {}", wiz.user_name.trim())),
                check(&format!("Sync cadence: {cadence}")),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Run ", Style::default().fg(subtle())),
                    Span::styled("aiss sync", Style::default().fg(accent2()).add_modifier(Modifier::BOLD)),
                    Span::styled(" to collect, or ", Style::default().fg(subtle())),
                    Span::styled("aiss", Style::default().fg(accent2()).add_modifier(Modifier::BOLD)),
                    Span::styled(" for the dashboard.", Style::default().fg(subtle())),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Press ", Style::default().fg(subtle())),
                    key("Enter"),
                    Span::styled(" to finish.", Style::default().fg(subtle())),
                ]),
            ];
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: true })
                    .block(body_block("Done", green())),
                area,
            );
        }
    }
}

fn draw_footer(f: &mut Frame, area: Rect, wiz: &Wizard) {
    let hints: Vec<(&str, &str)> = match wiz.step {
        Step::Welcome => vec![("Enter", "begin"), ("Esc", "cancel")],
        Step::GeminiKey | Step::SlackToken => {
            vec![("type", "enter key"), ("Enter", "continue"), ("Esc", "cancel")]
        }
        Step::TestConnection => vec![
            ("T", "test"),
            ("Enter", "continue"),
            ("B", "back"),
            ("Esc", "cancel"),
        ],
        Step::Name => vec![("type", "your name"), ("Enter", "continue"), ("Esc", "cancel")],
        Step::Schedule => vec![("↑/↓", "move"), ("Enter", "select"), ("Esc", "cancel")],
        Step::Done => vec![("Enter", "finish"), ("Esc", "cancel")],
    };

    let mut spans = vec![Span::raw(" ")];
    for (k, desc) in hints {
        spans.push(key(k));
        spans.push(Span::styled(format!(" {desc}   "), Style::default().fg(subtle())));
    }
    let p = Paragraph::new(Line::from(spans)).block(
        Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(surface()))
            .padding(Padding::horizontal(1)),
    );
    f.render_widget(p, area);
}

// ---------- small styled helpers ----------

fn input_field(label: &str, value: &str) -> Paragraph<'static> {
    let content = Line::from(vec![
        Span::styled(value.to_string(), Style::default().fg(text())),
        Span::styled("█", Style::default().fg(accent())),
    ]);
    Paragraph::new(content).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent2()))
            .title(Span::styled(
                format!(" {label} "),
                Style::default().fg(accent2()).add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1)),
    )
}

fn key(k: &str) -> Span<'static> {
    Span::styled(
        format!(" {k} "),
        Style::default()
            .fg(base())
            .bg(accent())
            .add_modifier(Modifier::BOLD),
    )
}

fn bullet(s: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("  • ", Style::default().fg(accent())),
        Span::styled(s.to_string(), Style::default().fg(text())),
    ])
}

fn stepn(n: u8, s: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("  {n}. "),
            Style::default().fg(accent()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(s.to_string(), Style::default().fg(text())),
    ])
}

fn scope_line(scopes: &str) -> Line<'static> {
    Line::from(Span::styled(
        format!("      {scopes}"),
        Style::default().fg(accent2()).add_modifier(Modifier::BOLD),
    ))
}

fn url(u: &str) -> Line<'static> {
    Line::from(Span::styled(
        u.to_string(),
        Style::default()
            .fg(accent())
            .add_modifier(Modifier::UNDERLINED),
    ))
}

fn check(s: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("  ✓ ", Style::default().fg(green())),
        Span::styled(s.to_string(), Style::default().fg(text())),
    ])
}

fn mask(s: &str) -> String {
    let n = s.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 4 {
        return "•".repeat(n);
    }
    let tail: String = s.chars().skip(n - 4).collect();
    format!("{}{}", "•".repeat(n - 4), tail)
}

fn center_h(area: Rect, max_w: u16) -> Rect {
    if area.width <= max_w {
        return area;
    }
    let pad = (area.width - max_w) / 2;
    Rect {
        x: area.x + pad,
        y: area.y,
        width: max_w,
        height: area.height,
    }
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
