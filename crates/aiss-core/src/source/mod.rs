use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

pub mod gdrive;
pub mod ooxml;
pub mod slack;

#[derive(Debug, Clone)]
pub struct Stream {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub stream_id: String,
    pub external_id: String,
    pub author: Option<String>,
    pub timestamp: String,
    pub text: String,
    pub permalink: Option<String>,
    pub raw_json: String,
    // slack thread_ts when this message lives in a thread; None for top-level channel messages
    pub thread_id: Option<String>,
}

// opaque per-source position marker (slack ts, gmail historyId, ...)
pub type Cursor = String;

pub struct Fetched {
    pub items: Vec<Item>,
    pub cursor: Cursor,
}

#[async_trait]
pub trait Source: Send + Sync {
    async fn streams(&self) -> Result<Vec<Stream>>;
    async fn fetch(&self, stream: &Stream, cursor: Option<&Cursor>) -> Result<Fetched>;
    async fn test_connection(&self) -> Result<String>;

    // a cursor positioned at `since`, in whatever format this source's fetch()
    // expects (slack: "secs.micros"; gdrive: rfc3339). used to seed first-sight
    // streams and to back-date the position for a backfill.
    fn since_cursor(&self, since: DateTime<Utc>) -> Cursor;
}
