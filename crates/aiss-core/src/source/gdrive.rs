use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::OnceCell;

use super::ooxml;
use super::{Cursor, Fetched, Item, Source, Stream};

const API: &str = "https://www.googleapis.com/drive/v3";
const GDOC_MIME: &str = "application/vnd.google-apps.document";
const DOCX_MIME: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

#[derive(Clone, Copy, PartialEq)]
enum DocKind {
    GoogleDoc,
    Docx,
}

impl DocKind {
    fn from_mime(m: &str) -> Option<DocKind> {
        match m {
            GDOC_MIME => Some(DocKind::GoogleDoc),
            DOCX_MIME => Some(DocKind::Docx),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct FileMeta {
    kind: DocKind,
    modified: String,
}

// google docs comments as a source: each accessible doc is a "stream", each
// comment + its replies are "items" (mirroring slack channels + threads). auth
// rides on the machine's gcloud Application Default Credentials — same approach
// as middleware-olimpiadas — so there's no token to store; we just shell out for
// a short-lived access token. the existing ADC must carry the drive.readonly
// scope (it does once you've done `gcloud auth application-default login` with a
// client-id-file that requests it).
pub struct GoogleDriveSource {
    http: reqwest::Client,
    token: OnceCell<String>,
    // only docs modified within this many days are scanned for comments — bounds
    // the per-sync work. backfill widens this to the requested range.
    lookback_days: i64,
    // file_id -> (kind, modifiedTime), populated by streams() so fetch() knows
    // how to read each one (native comments API vs embedded .docx comments)
    meta: Mutex<HashMap<String, FileMeta>>,
}

impl GoogleDriveSource {
    pub fn new(lookback_days: i64) -> Self {
        Self {
            http: reqwest::Client::new(),
            token: OnceCell::new(),
            lookback_days: lookback_days.max(1),
            meta: Mutex::new(HashMap::new()),
        }
    }

    async fn token(&self) -> Result<&String> {
        self.token.get_or_try_init(fetch_adc_token).await
    }

    async fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        let token = self.token().await?;
        let resp = self
            .http
            .get(format!("{API}/{path}"))
            .bearer_auth(token)
            .query(params)
            .send()
            .await?;
        let status = resp.status();
        let body = resp.json::<Value>().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(anyhow!("google drive {path} failed ({status}): {msg}"));
        }
        Ok(body)
    }

    async fn get_bytes(&self, path: &str, params: &[(&str, &str)]) -> Result<Vec<u8>> {
        let token = self.token().await?;
        let resp = self
            .http
            .get(format!("{API}/{path}"))
            .bearer_auth(token)
            .query(params)
            .send()
            .await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            return Err(anyhow!(
                "google drive {path} download failed ({status}): {}",
                String::from_utf8_lossy(&bytes).chars().take(200).collect::<String>()
            ));
        }
        Ok(bytes.to_vec())
    }

    async fn fetch_gdoc_comments(&self, stream: &Stream, since: &str) -> Result<Fetched> {
        let mut items = Vec::new();
        let mut max_modified = since.to_string();
        let mut page_token: Option<String> = None;

        loop {
            let mut params = vec![
                ("startModifiedTime", since),
                ("pageSize", "100"),
                (
                    "fields",
                    "nextPageToken,comments(id,author(displayName,emailAddress),content,\
                     quotedFileContent(value),createdTime,modifiedTime,resolved,\
                     replies(id,author(displayName,emailAddress),content,createdTime,modifiedTime))",
                ),
            ];
            if let Some(t) = &page_token {
                params.push(("pageToken", t));
            }
            let path = format!("files/{}/comments", stream.id);
            let v = self.get(&path, &params).await?;
            let comments: Vec<Comment> =
                serde_json::from_value(v.get("comments").cloned().unwrap_or(Value::Null))?;

            for c in &comments {
                track_latest(&mut max_modified, c.modified_time.as_deref());
                items.push(comment_to_item(stream, c));
                for r in &c.replies {
                    track_latest(&mut max_modified, r.modified_time.as_deref());
                    if let Some(item) = reply_to_item(stream, c, r) {
                        items.push(item);
                    }
                }
            }

            page_token = v
                .get("nextPageToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if page_token.is_none() {
                break;
            }
        }
        Ok(Fetched { items, cursor: max_modified })
    }

    // .docx comments live embedded in the file (office-editing mode), invisible to
    // the Drive comments API — so download the file and parse word/comments.xml.
    // the file's modifiedTime is the cursor: re-download only when it changed.
    async fn fetch_docx_comments(
        &self,
        stream: &Stream,
        since: &str,
        modified: &str,
    ) -> Result<Fetched> {
        if !modified.is_empty() && modified <= since {
            return Ok(Fetched { items: Vec::new(), cursor: since.to_string() });
        }
        let bytes = self
            .get_bytes(&format!("files/{}", stream.id), &[("alt", "media"), ("supportsAllDrives", "true")])
            .await?;
        let comments = ooxml::parse_docx_comments(&bytes)?;
        let items = comments
            .iter()
            .map(|c| docx_comment_to_item(stream, c))
            .collect();
        let cursor = if modified.is_empty() { since.to_string() } else { modified.to_string() };
        Ok(Fetched { items, cursor })
    }
}

async fn fetch_adc_token() -> Result<String> {
    let out = tokio::task::spawn_blocking(|| {
        std::process::Command::new("gcloud")
            .args(["auth", "application-default", "print-access-token"])
            .output()
    })
    .await??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "couldn't get a Google access token via gcloud ADC: {}\n\
             Make sure you've run: gcloud auth application-default login \
             --client-id-file=<your-oauth-client>.json \
             --scopes=openid,https://www.googleapis.com/auth/userinfo.email,\
             https://www.googleapis.com/auth/drive.readonly,\
             https://www.googleapis.com/auth/cloud-platform",
            err.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileEntry {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    modified_time: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Author {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    email_address: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    author: Option<Author>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    created_time: Option<String>,
    #[serde(default)]
    modified_time: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    id: String,
    #[serde(default)]
    author: Option<Author>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    quoted_file_content: Option<QuotedContent>,
    #[serde(default)]
    created_time: Option<String>,
    #[serde(default)]
    modified_time: Option<String>,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    replies: Vec<Reply>,
}

#[derive(Deserialize)]
struct QuotedContent {
    #[serde(default)]
    value: Option<String>,
}

#[async_trait]
impl Source for GoogleDriveSource {
    async fn test_connection(&self) -> Result<String> {
        let v = self.get("about", &[("fields", "user")]).await?;
        let user = v.get("user");
        let name = user
            .and_then(|u| u.get("displayName"))
            .and_then(Value::as_str)
            .unwrap_or("you");
        let email = user
            .and_then(|u| u.get("emailAddress"))
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(format!("Google Drive (as {name} {email})").trim().to_string())
    }

    async fn streams(&self) -> Result<Vec<Stream>> {
        let since = (Utc::now() - chrono::Duration::days(self.lookback_days)).to_rfc3339();
        let query = format!(
            "(mimeType = '{GDOC_MIME}' or mimeType = '{DOCX_MIME}') \
             and trashed = false and modifiedTime > '{since}'"
        );
        let mut streams = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut params = vec![
                ("q", query.as_str()),
                ("orderBy", "modifiedTime desc"),
                ("pageSize", "100"),
                ("fields", "nextPageToken,files(id,name,mimeType,modifiedTime)"),
                ("includeItemsFromAllDrives", "true"),
                ("supportsAllDrives", "true"),
            ];
            if let Some(t) = &page_token {
                params.push(("pageToken", t));
            }
            let v = self.get("files", &params).await?;
            let files: Vec<FileEntry> =
                serde_json::from_value(v.get("files").cloned().unwrap_or(Value::Null))?;
            for f in files {
                let Some(kind) = f.mime_type.as_deref().and_then(DocKind::from_mime) else {
                    continue;
                };
                let name = f.name.clone().unwrap_or_else(|| f.id.clone());
                self.meta.lock().unwrap().insert(
                    f.id.clone(),
                    FileMeta { kind, modified: f.modified_time.clone().unwrap_or_default() },
                );
                streams.push(Stream { id: f.id, name });
            }
            page_token = v
                .get("nextPageToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if page_token.is_none() {
                break;
            }
        }
        Ok(streams)
    }

    async fn fetch(&self, stream: &Stream, cursor: Option<&Cursor>) -> Result<Fetched> {
        let since = cursor.cloned().unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string());
        let meta = self.meta.lock().unwrap().get(&stream.id).cloned();
        // default to a native google doc when streams() wasn't run this session
        let meta = meta.unwrap_or(FileMeta { kind: DocKind::GoogleDoc, modified: String::new() });
        match meta.kind {
            DocKind::GoogleDoc => self.fetch_gdoc_comments(stream, &since).await,
            DocKind::Docx => self.fetch_docx_comments(stream, &since, &meta.modified).await,
        }
    }

    fn since_cursor(&self, since: DateTime<Utc>) -> Cursor {
        since.to_rfc3339()
    }
}

fn track_latest(max: &mut String, candidate: Option<&str>) {
    if let Some(c) = candidate {
        if c > max.as_str() {
            *max = c.to_string();
        }
    }
}

fn author_name(a: &Option<Author>) -> Option<String> {
    a.as_ref().and_then(|a| {
        a.display_name
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| a.email_address.clone().filter(|s| !s.is_empty()))
    })
}

// rfc3339 -> "secs.micros" so the timestamp matches slack's epoch-float format,
// which the whole graph/query layer parses with `parse::<f64>()`
fn epoch_ts(rfc3339: Option<&str>) -> String {
    rfc3339
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| {
            let utc = dt.with_timezone(&Utc);
            format!("{}.{:06}", utc.timestamp(), utc.timestamp_subsec_micros())
        })
        .unwrap_or_else(|| "0".to_string())
}

// drive returns quotedFileContent (and occasionally content) html-escaped, e.g.
// "pr&#225;cticas", "&#160;", "&amp;". decode the common named refs plus numeric
// (&#dd; / &#xhh;) so stored comment text reads naturally.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        match after.find(';') {
            Some(end) if end <= 8 => {
                let ent = &after[..end];
                let decoded = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" | "#160" => Some('\u{00a0}'),
                    _ => ent
                        .strip_prefix('#')
                        .and_then(|num| {
                            num.strip_prefix(['x', 'X'])
                                .and_then(|h| u32::from_str_radix(h, 16).ok())
                                .or_else(|| num.parse::<u32>().ok())
                        })
                        .and_then(char::from_u32),
                };
                match decoded {
                    Some(c) => out.push(c),
                    None => {
                        out.push('&');
                        out.push_str(ent);
                        out.push(';');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn doc_permalink(file_id: &str, comment_id: &str) -> String {
    format!("https://docs.google.com/document/d/{file_id}/edit?disco={comment_id}")
}

fn comment_to_item(stream: &Stream, c: &Comment) -> Item {
    let quoted = c
        .quoted_file_content
        .as_ref()
        .and_then(|q| q.value.clone())
        .map(|q| decode_entities(&q))
        .filter(|s| !s.trim().is_empty());
    let content = decode_entities(&c.content.clone().unwrap_or_default());
    let mut text = match quoted {
        Some(q) => format!("(commenting on: \"{}\")\n{content}", q.trim()),
        None => content,
    };
    if c.resolved {
        text.push_str("\n[this comment thread was marked resolved]");
    }
    Item {
        stream_id: stream.id.clone(),
        external_id: c.id.clone(),
        author: author_name(&c.author),
        timestamp: epoch_ts(c.created_time.as_deref().or(c.modified_time.as_deref())),
        text,
        permalink: Some(doc_permalink(&stream.id, &c.id)),
        raw_json: serde_json::to_string(&serde_json::json!({
            "comment_id": c.id, "doc": stream.name,
        }))
        .unwrap_or_default(),
        thread_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::decode_entities;

    #[test]
    fn decodes_named_and_numeric_entities() {
        assert_eq!(decode_entities("pr&#225;cticas"), "prácticas");
        assert_eq!(decode_entities("a&#160;b"), "a\u{00a0}b");
        assert_eq!(decode_entities("Tom&amp;Jerry &lt;3"), "Tom&Jerry <3");
        assert_eq!(decode_entities("&#x41;&#x42;"), "AB");
        // leaves plain text and malformed refs untouched
        assert_eq!(decode_entities("no entities here"), "no entities here");
        assert_eq!(decode_entities("rock & roll"), "rock & roll");
        assert_eq!(decode_entities("&unknownentity;"), "&unknownentity;");
    }
}

fn docx_comment_to_item(stream: &Stream, c: &ooxml::DocxComment) -> Item {
    let mut text = decode_entities(c.text.trim());
    if c.resolved {
        text.push_str("\n[this comment thread was marked resolved]");
    }
    let permalink = format!("https://drive.google.com/file/d/{}/view", stream.id);
    Item {
        stream_id: stream.id.clone(),
        external_id: c.id.clone(),
        author: c.author.clone(),
        timestamp: epoch_ts(c.date.as_deref()),
        text,
        permalink: Some(permalink),
        raw_json: serde_json::to_string(&serde_json::json!({
            "comment_id": c.id, "doc": stream.name, "kind": "docx",
        }))
        .unwrap_or_default(),
        // a reply points at its parent comment, like slack thread replies
        thread_id: c.parent_id.clone(),
    }
}

fn reply_to_item(stream: &Stream, c: &Comment, r: &Reply) -> Option<Item> {
    let content = r
        .content
        .clone()
        .filter(|s| !s.trim().is_empty())
        .map(|s| decode_entities(&s))?;
    let reply_id = r.id.clone().unwrap_or_default();
    Some(Item {
        stream_id: stream.id.clone(),
        external_id: format!("{}:{}", c.id, reply_id),
        author: author_name(&r.author),
        timestamp: epoch_ts(r.created_time.as_deref().or(r.modified_time.as_deref())),
        text: content,
        permalink: Some(doc_permalink(&stream.id, &c.id)),
        raw_json: serde_json::to_string(&serde_json::json!({
            "comment_id": c.id, "reply_id": reply_id, "doc": stream.name,
        }))
        .unwrap_or_default(),
        // replies hang off the parent comment, like slack thread replies hang off
        // the root message — the thread_id is the parent comment's id
        thread_id: Some(c.id.clone()),
    })
}
