use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;

use crate::embed::Embedder;
use crate::gemini::Gemini;

const TOP_K_NODES: usize = 15;
const RELATED_TODOS: i64 = 5;

#[derive(serde::Serialize)]
pub struct Citation {
    pub label: String,    // e.g. "F3"
    pub src_name: String, // relation endpoints + type, kept structured so the UI
    pub rel_type: String, // can style each part without parsing a rendered string
    pub tgt_name: String,
    pub channel: String, // where it came from
    pub context: String, // LLM summary
    pub quote: String,   // verbatim supporting words
}

#[derive(serde::Serialize)]
pub struct Answer {
    pub text: String,
    pub citations: Vec<Citation>,
    pub tools_used: Vec<String>,
}

struct Fact {
    src_name: String,
    rel_type: String,
    tgt_name: String,
    rendered: String,
    channel: String,
    context: String,
    quote: String,
    is_decision: bool,
    last_event_ts: Option<f64>, // epoch secs of the most recent time this was discussed
    mention_count: i64,
    node_rank: usize, // 0 = best semantic match to the question
}

// one prior message in the running conversation. role is "user" | "assistant".
#[derive(Clone)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

pub async fn ask(
    conn: &Connection,
    embedder: &mut Embedder,
    gemini: &Gemini,
    question: &str,
    history: &[Turn],
    gate: &mut dyn crate::gemini::ApprovalGate,
    sink: &dyn crate::gemini::EventSink,
) -> Result<Answer> {
    // gemini wants role "model" for the assistant; keep our public Turn role friendlier
    let gemini_history: Vec<(String, String)> = history
        .iter()
        .map(|t| {
            let role = if t.role == "assistant" { "model" } else { "user" };
            (role.to_string(), t.text.clone())
        })
        .collect();

    // a follow-up like "did we offer a solution?" has no topic words to embed, so
    // rewrite it into a standalone query using the conversation before retrieving.
    let search_query = if history.is_empty() {
        question.to_string()
    } else {
        gemini
            .condense_query(&gemini_history, question)
            .await
            .unwrap_or_else(|_| question.to_string())
    };

    let qvec = embedder.embed_one(&search_query)?;
    let qvec_json = serde_json::to_string(&qvec)?;

    // pull the few tasks most related to the question (any status) so the answer
    // reflects the board's CURRENT state, not just older chatter. embed any todos
    // that lack a vector first (covers manual + auto creates without loading the
    // model in those paths).
    backfill_todo_vectors(conn, embedder);
    let related_todos = crate::db::search_related_todos(conn, &qvec_json, RELATED_TODOS).unwrap_or_default();

    let node_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT node_id FROM node_vectors WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![qvec_json, TOP_K_NODES as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    if node_ids.is_empty() {
        return Ok(Answer {
            text: "I don't have anything in memory yet — try running `aiss sync` first.".into(),
            citations: vec![],
            tools_used: vec![],
        });
    }

    let mut facts: Vec<Fact> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (rank, nid) in node_ids.iter().enumerate() {
        for f in edges_for_node(conn, nid, rank)? {
            let key = f.rendered.clone();
            if seen.insert(key) {
                facts.push(f);
            }
        }
    }

    if facts.is_empty() {
        return Ok(Answer {
            text: "I found related topics but no recorded relationships about them yet.".into(),
            citations: vec![],
            tools_used: vec![],
        });
    }

    // recency-weighted ranking: blend each fact's semantic match (node_rank) with how
    // recently it was discussed, so a topic raised yesterday outranks the same topic from
    // months ago — without dropping the old facts, they just sink down the list.
    let now = now_secs();
    let half_life_days = crate::db::get_config(conn, "recency_half_life_days")?
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|d| *d > 0.0)
        .unwrap_or(45.0);
    facts.sort_by(|a, b| {
        score(b, now, half_life_days)
            .partial_cmp(&score(a, now, half_life_days))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut fact_block = String::new();
    for (i, f) in facts.iter().enumerate() {
        let marker = if f.is_decision { " [decision]" } else { "" };
        let mut meta = format!("from #{}", f.channel);
        if let Some(ts) = f.last_event_ts {
            meta.push_str(&format!(" · {}", relative_age(now - ts)));
        }
        if f.mention_count > 1 {
            meta.push_str(&format!(" · mentioned {}×", f.mention_count));
        }
        fact_block.push_str(&format!("F{}: {}{}  ({})\n", i + 1, f.rendered, marker, meta));
        if !f.context.trim().is_empty() {
            fact_block.push_str(&format!("     summary: {}\n", truncate(&f.context, 200)));
        }
        if !f.quote.trim().is_empty() {
            fact_block.push_str(&format!("     quote: \"{}\"\n", truncate(&f.quote, 280)));
        }
    }

    let user_name = crate::db::get_config(conn, "user_name")?.unwrap_or_default();
    let persona = if user_name.trim().is_empty() {
        String::new()
    } else {
        let n = user_name.trim();
        format!(
            "The person asking is named {n}. When they use the first person (I, me, my, mine), \
             they mean {n} — match that to the person named {n} in the facts.\n"
        )
    };

    let mut todo_block = String::new();
    if !related_todos.is_empty() {
        todo_block.push_str(
            "\nRELATED TASKS (from the user's task board — the status is the CURRENT truth):\n",
        );
        for t in &related_todos {
            let channel = if t.channel.trim().is_empty() {
                String::new()
            } else {
                format!(" ({})", t.channel)
            };
            todo_block.push_str(&format!("- [{}] {}{}\n", t.status, t.title, channel));
            if !t.details.trim().is_empty() {
                todo_block.push_str(&format!("    {}\n", truncate(&t.details, 160)));
            }
        }
    }

    let prompt = format!(
        "You are the user's personal memory assistant. Answer the QUESTION using the FACTS below, \
         which were extracted from the user's own work history — Slack messages, Google Docs / Drive \
         document comments, and PR reviews.\n\
         {persona}\
         Each fact may include a 'summary' (paraphrase) and a 'quote' (the user's verbatim words).\n\
         Use whichever fits the question: if they ask for exact wording or who-said-what, prefer the quote; \
         for a general answer, the summary is fine.\n\
         Each fact shows when it was last discussed (e.g. \"2 days ago\") and how often. Facts are listed \
         most-recent-and-relevant first. Treat recent facts as the current state and older ones as background \
         that may have been superseded — when facts about the same thing conflict or describe something that \
         evolved, weight the recent ones more heavily and say what's current vs what was true earlier. Don't \
         ignore old facts, but don't present stale information as if it were current.\n\
         The FACTS often lack specifics the memory never captured (exact ticket keys, PR numbers, current status). \
         When the question needs those, you MAY call tools to fetch live data — but AT MOST 3 tool calls. Prefer fewer.\n\
         Cite the memory facts you rely on inline as [F1], [F2], etc. State plainly anything that came from a live tool.\n\
         When the question asks what was CONCLUDED, DECIDED, or AGREED in a specific discussion (a thread, a \
         document, a meeting), answer only from facts that actually capture that discussion — its quotes and \
         summaries. Do NOT manufacture a conclusion from incidental technical facts: that a repo, SDK, or doc \
         merely mentions or supports a thing is NOT evidence the discussion decided to do it. A discussion can \
         conclude AGAINST something (rejected, struck through, dropped) — read the quotes before stating which \
         way it went, and don't flip a rejection into an endorsement. If the FACTS don't contain the actual \
         discussion the question is about, say you don't have that discussion rather than inferring from \
         tangential facts.\n\
         If neither the facts nor the tools answer the question, say you don't have that yet. Be concise and direct.\n\
         A RELATED TASKS section may list tasks from the user's task board with their current status \
         (pending, in_progress, blocked, done, dismissed). Treat that status as the present truth: if a related \
         task is 'done' the thing is finished even when older facts make it sound ongoing — say so and don't \
         describe it as still in progress.\n\
         Earlier turns in this conversation (shown above) are context for resolving what the question refers to; \
         the FACTS and their F# labels below apply to THIS question only.\n\n\
         FACTS:\n{fact_block}\n{todo_block}\n\
         QUESTION: {question}"
    );

    let runner = crate::tools::CliRunner::new(conn);
    let decls = crate::tools::declarations(conn);
    let budget = crate::db::get_config(conn, "max_tool_calls_live")?
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5);
    let outcome = gemini
        .generate_with_tools(&gemini_history, &prompt, &decls, &runner, budget, gate, sink)
        .await?;
    let citations = collect_citations(&outcome.text, &facts);

    Ok(Answer {
        text: outcome.text,
        citations,
        tools_used: outcome.trace,
    })
}

// embed any todos that don't have a vector yet. best-effort: a failure here just
// means that todo won't be retrieved this turn, never a failed answer.
fn backfill_todo_vectors(conn: &Connection, embedder: &mut Embedder) {
    let pending = match crate::db::todos_needing_vectors(conn) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("  todo vectors: listing failed: {e}");
            return;
        }
    };
    for (id, title, details) in pending {
        let text = if details.trim().is_empty() {
            title
        } else {
            format!("{title} — {details}")
        };
        match embedder.embed_one(&text).and_then(|v| Ok(serde_json::to_string(&v)?)) {
            Ok(json) => {
                if let Err(e) = crate::db::upsert_todo_vector(conn, id, &json) {
                    eprintln!("  todo vectors: storing #{id} failed: {e}");
                }
            }
            Err(e) => eprintln!("  todo vectors: embedding #{id} failed: {e}"),
        }
    }
}

fn edges_for_node(conn: &Connection, node_id: &str, node_rank: usize) -> Result<Vec<Fact>> {
    // last_event_ts is the most recent real-world time this relationship was discussed,
    // taken from the source message timestamps (not extraction time, which is all "now"
    // after a backfill). the subquery joins every mention of this edge back to raw_items.
    let mut stmt = conn.prepare(
        "SELECT e.source_id, e.target_id, e.type, m.context, m.quote, m.is_decision,
                m.item_source, m.item_stream, e.mention_count,
                (SELECT MAX(CAST(r.timestamp AS REAL))
                   FROM edge_mentions em
                   JOIN raw_items r ON r.source_id = em.item_source
                                   AND r.stream_id = em.item_stream
                                   AND r.external_id = em.item_external_id
                  WHERE em.source_id = e.source_id
                    AND em.target_id = e.target_id
                    AND em.type = e.type) AS last_event_ts
         FROM graph_edges e
         LEFT JOIN edge_mentions m ON m.id = e.canonical_mention_id
         WHERE e.source_id = ?1 OR e.target_id = ?1",
    )?;
    let rows = stmt
        .query_map([node_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, Option<f64>>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::new();
    for (src, tgt, typ, context, quote, is_dec, item_source, item_stream, mentions, last_ts) in rows
    {
        let src_name = node_name(conn, &src)?;
        let tgt_name = node_name(conn, &tgt)?;
        let channel = match (item_source, item_stream) {
            (Some(s), Some(st)) => stream_name(conn, &s, &st)?,
            _ => "unknown".into(),
        };
        out.push(Fact {
            rendered: format!("{src_name} —{}→ {tgt_name}", typ),
            src_name,
            rel_type: typ,
            tgt_name,
            channel,
            context: context.unwrap_or_default(),
            quote: quote.unwrap_or_default(),
            is_decision: is_dec.unwrap_or(0) != 0,
            last_event_ts: last_ts,
            mention_count: mentions,
            node_rank,
        });
    }
    Ok(out)
}

fn node_name(conn: &Connection, id: &str) -> Result<String> {
    Ok(conn
        .query_row("SELECT name FROM graph_nodes WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .unwrap_or_else(|| id.to_string()))
}

fn stream_name(conn: &Connection, source_id: &str, stream_id: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT name FROM streams WHERE source_id = ?1 AND stream_id = ?2",
            (source_id, stream_id),
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| stream_id.to_string()))
}

// pull the [F#] markers the model actually cited
fn collect_citations(answer: &str, facts: &[Fact]) -> Vec<Citation> {
    let mut used: HashMap<usize, ()> = HashMap::new();
    let bytes = answer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'F' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 {
                if let Ok(n) = answer[i + 1..j].parse::<usize>() {
                    if n >= 1 && n <= facts.len() {
                        used.insert(n, ());
                    }
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }

    let mut idxs: Vec<usize> = used.into_keys().collect();
    idxs.sort_unstable();
    idxs.into_iter()
        .map(|n| {
            let f = &facts[n - 1];
            Citation {
                label: format!("F{n}"),
                src_name: f.src_name.clone(),
                rel_type: f.rel_type.clone(),
                tgt_name: f.tgt_name.clone(),
                channel: f.channel.clone(),
                context: f.context.clone(),
                quote: f.quote.clone(),
            }
        })
        .collect()
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// semantic relevance (closer node = higher) times an exponential recency decay.
// a fact with no known event time gets a neutral middle weight so it isn't buried.
fn score(f: &Fact, now: f64, half_life_days: f64) -> f64 {
    let relevance = 1.0 / (1.0 + f.node_rank as f64);
    let recency = match f.last_event_ts {
        Some(ts) => {
            let age_days = ((now - ts) / 86_400.0).max(0.0);
            0.5_f64.powf(age_days / half_life_days)
        }
        None => 0.5,
    };
    relevance * recency
}

fn relative_age(secs: f64) -> String {
    let s = secs.max(0.0);
    let days = s / 86_400.0;
    if s < 90_000.0 {
        // under ~25h
        if s < 3_600.0 {
            "just now".into()
        } else {
            "today".into()
        }
    } else if days < 2.0 {
        "yesterday".into()
    } else if days < 14.0 {
        format!("{} days ago", days.round() as i64)
    } else if days < 60.0 {
        format!("{} weeks ago", (days / 7.0).round() as i64)
    } else if days < 365.0 {
        format!("{} months ago", (days / 30.0).round() as i64)
    } else {
        format!("{:.1} years ago", days / 365.0)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let t: String = s.chars().take(max).collect();
    format!("{t}…")
}
