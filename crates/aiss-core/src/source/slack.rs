use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use tokio::sync::OnceCell;

use super::{Cursor, Fetched, Item, Source, Stream};

const API: &str = "https://slack.com/api";

pub struct SlackSource {
    token: String,
    http: reqwest::Client,
    users: OnceCell<HashMap<String, String>>,
}

impl SlackSource {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            http: reqwest::Client::new(),
            users: OnceCell::new(),
        }
    }

    // id -> display name, fetched once per sync
    async fn user_map(&self) -> Result<&HashMap<String, String>> {
        self.users.get_or_try_init(|| self.fetch_users()).await
    }

    async fn fetch_users(&self) -> Result<HashMap<String, String>> {
        let mut map = HashMap::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut params = vec![("limit", "200")];
            if let Some(c) = &cursor {
                params.push(("cursor", c));
            }
            let v = self.get("users.list", &params).await?;
            let members: Vec<User> =
                serde_json::from_value(v.get("members").cloned().unwrap_or(Value::Null))?;
            for u in members {
                map.insert(u.id.clone(), u.best_name());
            }
            cursor = next_cursor(&v);
            if cursor.is_none() {
                break;
            }
        }
        Ok(map)
    }

    async fn get(&self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{API}/{method}"))
            .bearer_auth(&self.token)
            .query(params)
            .send()
            .await?
            .json::<Value>()
            .await?;

        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown_error");
            let needed = resp.get("needed").and_then(Value::as_str);
            let provided = resp.get("provided").and_then(Value::as_str);
            if let (Some(n), Some(p)) = (needed, provided) {
                return Err(anyhow!(
                    "slack {method} failed: {err} (needs scope: {n}; token has: {p})"
                ));
            }
            return Err(anyhow!("slack {method} failed: {err}"));
        }
        Ok(resp)
    }
}

#[derive(Deserialize)]
struct AuthTest {
    team: Option<String>,
    team_id: Option<String>,
    user: Option<String>,
    user_id: Option<String>,
}

impl SlackSource {
    // (source_id, human label) for the sources table
    pub async fn identity(&self) -> Result<(String, String)> {
        let v = self.get("auth.test", &[]).await?;
        let auth: AuthTest = serde_json::from_value(v)?;
        let team_id = auth.team_id.unwrap_or_else(|| "unknown".into());
        let team = auth.team.unwrap_or_else(|| "Slack workspace".into());
        Ok((format!("slack:{team_id}"), team))
    }

    // replies in one thread, newer than the cursor. the root (ts == thread_ts)
    // is skipped since history already yielded it.
    async fn fetch_thread(
        &self,
        channel: &str,
        thread_ts: &str,
        oldest: &str,
        users: &HashMap<String, String>,
    ) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        let mut page_cursor: Option<String> = None;
        loop {
            let mut params = vec![("channel", channel), ("ts", thread_ts), ("limit", "200")];
            if let Some(c) = &page_cursor {
                params.push(("cursor", c));
            }
            let v = self.get("conversations.replies", &params).await?;
            let raw_messages = match v.get("messages") {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            };
            for raw in &raw_messages {
                let m: Message = match serde_json::from_value(raw.clone()) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if m.ts == thread_ts || !ts_gt(&m.ts, oldest) {
                    continue;
                }
                if let Some(mut item) = message_to_item(raw, &m, channel, users) {
                    self.attach_canvases(&mut item, &m, users).await;
                    out.push(item);
                }
            }
            page_cursor = next_cursor(&v);
            if page_cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    // fetch a canvas/quip doc body via its url_private (needs files:read) and
    // flatten the returned HTML into plain text the extractor can read
    async fn fetch_canvas(&self, url_private: &str, users: &HashMap<String, String>) -> Option<String> {
        let resp = self
            .http
            .get(url_private)
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let html = resp.text().await.ok()?;
        let text = canvas_html_to_text(&html, users);
        (!text.trim().is_empty()).then_some(text)
    }

    // append any canvas/quip docs attached to the message into its text, so the
    // notes (which never live in message.text) reach the extraction pipeline
    async fn attach_canvases(&self, item: &mut Item, m: &Message, users: &HashMap<String, String>) {
        for f in &m.files {
            if !f.is_canvas() {
                continue;
            }
            let Some(url) = &f.url_private else { continue };
            if let Some(body) = self.fetch_canvas(url, users).await {
                if !item.text.trim().is_empty() {
                    item.text.push('\n');
                }
                item.text.push_str(&body);
            }
        }
    }

    // the authed user's own display name, for prefilling "what should I call you?"
    pub async fn my_name(&self) -> Result<Option<String>> {
        let v = self.get("auth.test", &[]).await?;
        let auth: AuthTest = serde_json::from_value(v)?;
        if let Some(uid) = &auth.user_id {
            let users = self.user_map().await?;
            if let Some(name) = users.get(uid) {
                return Ok(Some(name.clone()));
            }
        }
        Ok(auth.user)
    }
}

#[derive(Deserialize)]
struct User {
    id: String,
    #[serde(default)]
    real_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    profile: Option<UserProfile>,
}

#[derive(Deserialize)]
struct UserProfile {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    real_name: Option<String>,
}

impl User {
    fn best_name(&self) -> String {
        let from_profile = self.profile.as_ref().and_then(|p| {
            p.display_name
                .as_ref()
                .filter(|s| !s.is_empty())
                .or(p.real_name.as_ref().filter(|s| !s.is_empty()))
                .cloned()
        });
        from_profile
            .or_else(|| self.real_name.clone().filter(|s| !s.is_empty()))
            .or_else(|| self.name.clone().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| self.id.clone())
    }
}

#[derive(Deserialize)]
struct Channel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    is_im: bool,
    #[serde(default)]
    user: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    ts: String,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default)]
    thread_ts: Option<String>,
    #[serde(default)]
    reply_count: Option<u64>,
    #[serde(default)]
    reactions: Vec<Reaction>,
    #[serde(default)]
    files: Vec<SlackFile>,
}

#[derive(Deserialize)]
struct Reaction {
    name: String,
    #[serde(default)]
    count: u64,
    #[serde(default)]
    users: Vec<String>,
}

#[derive(Deserialize)]
struct SlackFile {
    #[serde(default)]
    filetype: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    url_private: Option<String>,
    #[serde(default)]
    is_huddle_canvas: bool,
}

impl SlackFile {
    fn is_canvas(&self) -> bool {
        self.is_huddle_canvas
            || self.mode.as_deref() == Some("quip")
            || self.filetype.as_deref() == Some("quip")
    }
}

// system events we never want as memory; everything else (incl. thread_broadcast
// and bot posts like Jira/Calendar) is real content
const SKIP_SUBTYPES: &[&str] = &[
    "channel_join",
    "channel_leave",
    "channel_topic",
    "channel_purpose",
    "channel_name",
    "channel_archive",
    "channel_unarchive",
    "group_join",
    "group_leave",
    "group_topic",
    "group_purpose",
    "group_name",
    "group_archive",
    "group_unarchive",
    "pinned_item",
    "unpinned_item",
    "message_changed",
    "message_deleted",
];

#[async_trait]
impl Source for SlackSource {
    async fn test_connection(&self) -> Result<String> {
        let v = self.get("auth.test", &[]).await?;
        let auth: AuthTest = serde_json::from_value(v)?;
        let team = auth.team.unwrap_or_else(|| "workspace".into());
        let user = auth.user.unwrap_or_default();
        Ok(format!("{team} (as {user})"))
    }

    async fn streams(&self) -> Result<Vec<Stream>> {
        let mut streams = Vec::new();
        let mut cursor: Option<String> = None;
        let users = self.user_map().await?;

        loop {
            let mut params = vec![
                ("types", "public_channel,private_channel,im,mpim"),
                ("limit", "200"),
                ("exclude_archived", "true"),
            ];
            if let Some(c) = &cursor {
                params.push(("cursor", c));
            }
            let v = self.get("conversations.list", &params).await?;
            let channels: Vec<Channel> =
                serde_json::from_value(v.get("channels").cloned().unwrap_or(Value::Null))?;

            for ch in channels {
                let name = if ch.is_im {
                    let uid = ch.user.unwrap_or_else(|| ch.id.clone());
                    let who = users.get(&uid).cloned().unwrap_or(uid);
                    format!("{who} (DM)")
                } else {
                    ch.name.unwrap_or_else(|| ch.id.clone())
                };
                streams.push(Stream { id: ch.id, name });
            }

            cursor = next_cursor(&v);
            if cursor.is_none() {
                break;
            }
        }
        Ok(streams)
    }

    async fn fetch(&self, stream: &Stream, cursor: Option<&Cursor>) -> Result<Fetched> {
        let oldest = cursor.cloned().unwrap_or_else(|| "0".to_string());
        let users = self.user_map().await?;
        let mut items = Vec::new();
        let mut page_cursor: Option<String> = None;
        let mut max_ts = oldest.clone();
        let mut thread_roots: Vec<String> = Vec::new();

        loop {
            let mut params = vec![
                ("channel", stream.id.as_str()),
                ("oldest", oldest.as_str()),
                ("inclusive", "false"),
                ("limit", "200"),
            ];
            if let Some(c) = &page_cursor {
                params.push(("cursor", c));
            }
            let v = self.get("conversations.history", &params).await?;
            let raw_messages = match v.get("messages") {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            };

            for raw in &raw_messages {
                let m: Message = match serde_json::from_value(raw.clone()) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if ts_gt(&m.ts, &max_ts) {
                    max_ts = m.ts.clone();
                }
                // a thread root — history omits its in-thread replies, fetch them after
                if m.reply_count.unwrap_or(0) > 0 {
                    thread_roots.push(m.ts.clone());
                }
                if let Some(mut item) = message_to_item(raw, &m, &stream.id, users) {
                    self.attach_canvases(&mut item, &m, users).await;
                    items.push(item);
                }
            }

            page_cursor = next_cursor(&v);
            if page_cursor.is_none() {
                break;
            }
        }

        // pull in-thread replies for threads touched this window (history only
        // returns thread roots + broadcasts, never the regular replies)
        for root in thread_roots {
            match self.fetch_thread(&stream.id, &root, &oldest, users).await {
                Ok(replies) => {
                    for item in replies {
                        if ts_gt(&item.timestamp, &max_ts) {
                            max_ts = item.timestamp.clone();
                        }
                        items.push(item);
                    }
                }
                Err(e) => eprintln!("  slack thread {root} replies fetch failed: {e}"),
            }
        }

        Ok(Fetched {
            items,
            cursor: max_ts,
        })
    }

    fn since_cursor(&self, since: DateTime<Utc>) -> Cursor {
        format!("{}.000000", since.timestamp())
    }
}

fn next_cursor(v: &Value) -> Option<String> {
    v.get("response_metadata")
        .and_then(|m| m.get("next_cursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// normalize one slack message into a stored Item, or None for system events.
// reactions are folded into the text as a plain-language signal so the graph
// layer (which is source-agnostic) can have the LLM interpret their meaning.
fn message_to_item(
    raw: &Value,
    m: &Message,
    stream_id: &str,
    users: &HashMap<String, String>,
) -> Option<Item> {
    if let Some(sub) = &m.subtype {
        if SKIP_SUBTYPES.contains(&sub.as_str()) {
            return None;
        }
    }
    let author = m
        .user
        .as_ref()
        .map(|id| users.get(id).cloned().unwrap_or_else(|| id.clone()));
    let mut text = resolve_entities(m.text.as_deref().unwrap_or_default(), users);
    if let Some(annotation) = render_reactions(&m.reactions, users) {
        if !text.trim().is_empty() {
            text.push('\n');
        }
        text.push_str(&annotation);
    }
    Some(Item {
        stream_id: stream_id.to_string(),
        external_id: m.ts.clone(),
        author,
        timestamp: m.ts.clone(),
        text,
        permalink: None,
        raw_json: raw.to_string(),
        thread_id: m.thread_ts.clone(),
    })
}

// flatten quip-canvas HTML into readable text: headings/paragraphs become lines,
// <li> become bullets, tags are dropped, entities decoded, @Uxxx mentions named
fn canvas_html_to_text(html: &str, users: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else {
            out.push('<');
            rest = after;
            continue;
        };
        let tag = &after[..gt];
        let is_close = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("")
            .to_lowercase();
        match name.as_str() {
            "li" if !is_close => out.push_str("\n- "),
            "p" | "br" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr" | "ul" | "ol" => {
                out.push('\n')
            }
            _ => {}
        }
        rest = &after[gt + 1..];
    }
    out.push_str(rest);

    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ");
    let mentioned = resolve_canvas_mentions(&decoded, users);

    // collapse runs of blank lines and trim trailing spaces per line
    let mut lines: Vec<String> = Vec::new();
    for line in mentioned.lines() {
        let t = line.trim_end().to_string();
        if t.trim().is_empty() && lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
            continue;
        }
        lines.push(t);
    }
    lines.join("\n").trim().to_string()
}

// bare "@U0123ABC" tokens (canvas mentions, sans <@..> wrapping) -> display names
fn resolve_canvas_mentions(s: &str, users: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('@') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let id: String = after
            .chars()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .collect();
        if id.starts_with('U') && id.len() >= 6 {
            let name = users.get(&id).cloned().unwrap_or_else(|| id.clone());
            out.push_str(&name);
            rest = &after[id.len()..];
        } else {
            out.push('@');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

// "people who reacted to this message" as a readable line; None when no reactions
fn render_reactions(reactions: &[Reaction], users: &HashMap<String, String>) -> Option<String> {
    if reactions.is_empty() {
        return None;
    }
    let parts: Vec<String> = reactions
        .iter()
        .map(|r| {
            let who: Vec<String> = r
                .users
                .iter()
                .map(|id| users.get(id).cloned().unwrap_or_else(|| id.clone()))
                .collect();
            if who.is_empty() {
                format!(":{}: x{}", r.name, r.count)
            } else {
                format!(":{}: from {}", r.name, who.join(", "))
            }
        })
        .collect();
    Some(format!("[reactions on this message: {}]", parts.join("; ")))
}

// rewrite slack mrkdwn entities like <@U123>, <#C1|chan>, <http://x|text>
fn resolve_entities(text: &str, users: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('>') {
            Some(end) => {
                out.push_str(&render_token(&after[..end], users));
                rest = &after[end + 1..];
            }
            None => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn render_token(token: &str, users: &HashMap<String, String>) -> String {
    let (id_part, label) = match token.split_once('|') {
        Some((a, b)) => (a, Some(b)),
        None => (token, None),
    };
    if let Some(uid) = id_part.strip_prefix('@') {
        match label {
            Some(l) => format!("@{l}"),
            None => format!("@{}", users.get(uid).cloned().unwrap_or_else(|| uid.to_string())),
        }
    } else if let Some(cid) = id_part.strip_prefix('#') {
        format!("#{}", label.unwrap_or(cid))
    } else if let Some(special) = id_part.strip_prefix('!') {
        label.map(str::to_string).unwrap_or_else(|| format!("@{special}"))
    } else {
        label.unwrap_or(id_part).to_string()
    }
}

// slack ts are "seconds.micros" strings; compare numerically
fn ts_gt(a: &str, b: &str) -> bool {
    a.parse::<f64>().unwrap_or(0.0) > b.parse::<f64>().unwrap_or(0.0)
}

#[cfg(test)]
mod canvas_tests {
    use super::*;

    #[test]
    fn flattens_quip_html_to_text() {
        let mut users = HashMap::new();
        users.insert("U000000001".to_string(), "Alex".to_string());
        users.insert("U000000002".to_string(), "Grace".to_string());
        let html = r#"<div class="quip-canvas-content"><h1 id="x"><control id="c"><img src="a" alt="headphones">:headphones:</img></control> Notes with <control><a>@U000000001</a></control></h1><p class="line">Caf&#233; chat with <control><a>@U000000002</a></control>.</p><ul><li>Move to <code>docker compose</code></li><li>Webhooks &amp; bots</li></ul></div>"#;
        let out = canvas_html_to_text(html, &users);
        assert!(!out.contains('<'), "no html tags should remain: {out}");
        assert!(out.contains("Notes"));
        assert!(out.contains("Alex") && out.contains("Grace"), "mentions resolved: {out}");
        assert!(out.contains("- Move to docker compose"), "bullets: {out}");
        assert!(out.contains("Webhooks & bots"), "entities decoded: {out}");
    }

    #[test]
    fn canvas_detection() {
        let f = SlackFile { filetype: Some("quip".into()), mode: None, url_private: None, is_huddle_canvas: false };
        assert!(f.is_canvas());
        let g = SlackFile { filetype: Some("png".into()), mode: None, url_private: None, is_huddle_canvas: false };
        assert!(!g.is_canvas());
    }
}
