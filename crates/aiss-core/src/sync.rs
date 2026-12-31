use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::Connection;

use crate::db;
use crate::source::{gdrive::GoogleDriveSource, slack::SlackSource, Item, Source};

const DEFAULT_GDRIVE_LOOKBACK_DAYS: i64 = 14;

pub struct RegisteredSource {
    pub id: String,
    pub kind: String,
    pub secret: Option<String>,
}

pub fn list_enabled(conn: &Connection) -> Result<Vec<RegisteredSource>> {
    let mut stmt = conn
        .prepare("SELECT id, kind, secret FROM sources WHERE enabled = 1 ORDER BY created_at")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(RegisteredSource {
                id: r.get(0)?,
                kind: r.get(1)?,
                secret: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// build a live source. `since` is Some only for a backfill: gdrive uses it to
// widen which docs it scans (so an N-day backfill actually reaches N-day-old
// docs); slack ignores it (its window is driven purely by the cursor).
pub fn build_source(
    conn: &Connection,
    reg: &RegisteredSource,
    since: Option<DateTime<Utc>>,
) -> Result<Box<dyn Source>> {
    match reg.kind.as_str() {
        "slack" => {
            let token = reg
                .secret
                .clone()
                .ok_or_else(|| anyhow!("no token stored for source {}", reg.id))?;
            Ok(Box::new(SlackSource::new(token)))
        }
        "gdrive" => {
            let lookback = match since {
                Some(s) => (Utc::now() - s).num_days().max(1),
                None => db::get_config(conn, "gdrive_lookback_days")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(DEFAULT_GDRIVE_LOOKBACK_DAYS),
            };
            Ok(Box::new(GoogleDriveSource::new(lookback)))
        }
        other => Err(anyhow!("unknown source kind: {other}")),
    }
}

pub fn register_source(
    conn: &Connection,
    id: &str,
    kind: &str,
    label: &str,
    secret: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sources (id, kind, label, config, secret, enabled, created_at)
         VALUES (?1, ?2, ?3, NULL, ?4, 1, ?5)
         ON CONFLICT(id) DO UPDATE SET
            label = excluded.label, secret = COALESCE(excluded.secret, sources.secret), enabled = 1",
        (id, kind, label, secret, Utc::now().to_rfc3339()),
    )?;
    Ok(())
}

#[derive(Default, Debug)]
pub struct SyncReport {
    pub streams: usize,
    pub new_items: usize,
}

pub async fn run_sync(conn: &Connection) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let sources = list_enabled(conn)?;

    for reg in &sources {
        let src = build_source(conn, reg, None)?;
        let streams = src.streams().await?;

        for stream in &streams {
            report.streams += 1;
            upsert_stream(conn, &reg.id, stream)?;
            let cursor = get_cursor(conn, &reg.id, &stream.id)?;

            // forward-only: first time we see a stream, seed at 'now' and skip backfill
            let cursor = match cursor {
                Some(c) => c,
                None => {
                    let seed = src.since_cursor(Utc::now());
                    set_cursor(conn, &reg.id, &stream.id, &seed)?;
                    continue;
                }
            };

            let fetched = src.fetch(stream, Some(&cursor)).await?;
            for item in &fetched.items {
                if insert_item(conn, &reg.id, item)? {
                    report.new_items += 1;
                }
            }
            set_cursor(conn, &reg.id, &stream.id, &fetched.cursor)?;
        }
    }
    Ok(report)
}

// pull history for one source going back to `since`, overriding the forward-only
// seed. used by the Sources page "Backfill" button. duplicates are ignored, so
// re-running over an already-synced range is harmless.
pub async fn run_backfill_days(
    conn: &Connection,
    source_id: &str,
    days: i64,
) -> Result<SyncReport> {
    let since = Utc::now() - chrono::Duration::days(days.max(1));
    run_backfill(conn, source_id, since).await
}

pub async fn run_backfill(
    conn: &Connection,
    source_id: &str,
    since: DateTime<Utc>,
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let reg = list_enabled(conn)?
        .into_iter()
        .find(|r| r.id == source_id)
        .ok_or_else(|| anyhow!("source not found or disabled: {source_id}"))?;

    let src = build_source(conn, &reg, Some(since))?;
    let streams = src.streams().await?;
    let seed = src.since_cursor(since);

    for stream in &streams {
        report.streams += 1;
        upsert_stream(conn, &reg.id, stream)?;
        let fetched = src.fetch(stream, Some(&seed)).await?;
        for item in &fetched.items {
            if insert_item(conn, &reg.id, item)? {
                report.new_items += 1;
            }
        }
        set_cursor(conn, &reg.id, &stream.id, &fetched.cursor)?;
    }
    Ok(report)
}

fn upsert_stream(conn: &Connection, source_id: &str, stream: &crate::source::Stream) -> Result<()> {
    conn.execute(
        "INSERT INTO streams (source_id, stream_id, name) VALUES (?1, ?2, ?3)
         ON CONFLICT(source_id, stream_id) DO UPDATE SET name = excluded.name",
        (source_id, &stream.id, &stream.name),
    )?;
    Ok(())
}

fn get_cursor(conn: &Connection, source_id: &str, stream_id: &str) -> Result<Option<String>> {
    let v = conn
        .query_row(
            "SELECT last_cursor FROM sync_state WHERE source_id = ?1 AND stream_id = ?2",
            (source_id, stream_id),
            |r| r.get::<_, String>(0),
        )
        .ok();
    Ok(v)
}

fn set_cursor(conn: &Connection, source_id: &str, stream_id: &str, cursor: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_state (source_id, stream_id, last_cursor, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source_id, stream_id)
         DO UPDATE SET last_cursor = excluded.last_cursor, updated_at = excluded.updated_at",
        (source_id, stream_id, cursor, Utc::now().to_rfc3339()),
    )?;
    Ok(())
}

// returns true when a new row was inserted
fn insert_item(conn: &Connection, source_id: &str, item: &Item) -> Result<bool> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO raw_items
            (source_id, stream_id, external_id, author, timestamp, text, permalink, raw_json, thread_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        (
            source_id,
            &item.stream_id,
            &item.external_id,
            &item.author,
            &item.timestamp,
            &item.text,
            &item.permalink,
            &item.raw_json,
            &item.thread_id,
        ),
    )?;
    Ok(n > 0)
}
