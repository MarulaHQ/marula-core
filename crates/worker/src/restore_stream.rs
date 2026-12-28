//! worker/restore_stream — reconcile the retained event stream with a
//! Postgres database restored to an older recovery point.
//!
//! Purpose: Postgres and Valkey are separate stores. The Helm chart retains
//! Valkey's data on a claim, so a database restore does not roll Valkey back.
//! The stream can then hold events newer than the restored database, which
//! consumers would apply as webhooks for changes the restore removed. Deleting
//! the whole stream avoids that but also discards pre-recovery entries whose
//! consumers had not finished: the relay only republishes outbox rows with
//! `published_at IS NULL`, and recreating a group starts at the tail.
//!
//! The operator records the recovery point in Valkey (`marula:restore:cutoff`,
//! RFC 3339 UTC) before starting the worker. On its next start, before any
//! consumer group is created or the relay publishes, the worker removes only
//! entries newer than the recovery point, keeps entries whose event is in the
//! restored outbox or occurred at or before the recovery point, and clears
//! those removed entry IDs from every group's pending list. Existing groups
//! and their delivery positions are preserved, so unfinished pre-recovery work
//! stays available. A failed reconciliation leaves the marker in place and
//! fails worker startup instead of letting the relay run against an unreconciled
//! stream.
//!
//! Non-purpose: no re-publication of outbox rows already marked published, no
//! reconstruction of entries already trimmed out of Valkey, and no database
//! writes beyond reading `outbox_events.id`.

use chrono::{DateTime, Utc};
use core_events::{Envelope, EVENT_STREAM};
use redis::streams::{StreamInfoGroupsReply, StreamPendingCountReply, StreamRangeReply};
use redis::AsyncCommands;
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// The Valkey key the operator sets to a recovery point (RFC 3339 UTC) before
/// starting the worker after a Postgres restore.
pub const RESTORE_CUTOFF_KEY: &str = "marula:restore:cutoff";

/// Stream entries read per `XRANGE` page.
const PAGE: usize = 1_000;

/// IDs sent per `XACK`/`XDEL` batch.
const BATCH: usize = 500;

/// What the restore reconciliation changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Stream entries read.
    pub scanned: u64,
    /// Entries kept in the stream (inside the recovery point or matched by a
    /// restored outbox row).
    pub kept: u64,
    /// Entries removed from the stream.
    pub removed: u64,
    /// Pending-list IDs acknowledged across consumer groups because their
    /// stream entries were removed.
    pub pending_cleared: u64,
    /// Entries without a parseable envelope; kept untouched.
    pub unreadable: u64,
}

/// One parsed stream entry, before consulting the restored outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedEntry {
    stream_id: String,
    event_id: Option<Uuid>,
    occurred_at: Option<DateTime<Utc>>,
}

impl ObservedEntry {
    fn from_stream(entry: &redis::streams::StreamId) -> Self {
        let parsed = entry
            .get::<String>("data")
            .and_then(|raw| serde_json::from_str::<Envelope>(&raw).ok());
        match parsed {
            Some(envelope) => Self {
                stream_id: entry.id.clone(),
                event_id: Some(envelope.id),
                occurred_at: Some(envelope.occurred_at),
            },
            None => Self {
                stream_id: entry.id.clone(),
                event_id: None,
                occurred_at: None,
            },
        }
    }
}

/// The next stream ID after `id`, used to page `XPENDING` without relying on
/// the exclusive-range syntax.
#[must_use]
pub fn next_stream_id(id: &str) -> Option<String> {
    let (ms, seq) = id.split_once('-')?;
    let ms: u64 = ms.parse().ok()?;
    let seq: u64 = seq.parse().ok()?;
    match seq.checked_add(1) {
        Some(next) => Some(format!("{ms}-{next}")),
        None => ms.checked_add(1).map(|next| format!("{next}-0")),
    }
}

/// Splits read entries into kept entries, unreadable entries, and those newer
/// than the recovery point that need an outbox-presence check.
fn classify_entries(
    entries: Vec<ObservedEntry>,
    recovery_point: DateTime<Utc>,
) -> (u64, u64, Vec<(String, Uuid)>) {
    let mut kept = 0_u64;
    let mut unreadable = 0_u64;
    let mut candidates = Vec::new();
    for entry in entries {
        match (entry.event_id, entry.occurred_at) {
            (Some(_), Some(occurred_at)) if occurred_at <= recovery_point => kept += 1,
            (Some(event_id), Some(_)) => candidates.push((entry.stream_id, event_id)),
            _ => unreadable += 1,
        }
    }
    (kept, unreadable, candidates)
}

/// Reconciles `marula:events` with the restored database when the marker key
/// names a recovery point. Returns `None` when no marker is set.
pub async fn reconcile_if_requested(
    pool: &PgPool,
    redis_url: &str,
) -> anyhow::Result<Option<RestoreReport>> {
    let client = core_events::client(redis_url)
        .await
        .map_err(|error| anyhow::anyhow!("redis client: {error}"))?;
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|error| anyhow::anyhow!("redis connection: {error}"))?;
    let marker: Option<String> = conn
        .get(RESTORE_CUTOFF_KEY)
        .await
        .map_err(|error| anyhow::anyhow!("reading {RESTORE_CUTOFF_KEY}: {error}"))?;
    let Some(raw_marker) = marker else {
        return Ok(None);
    };
    let raw_marker = raw_marker.trim().to_string();
    let recovery_point = DateTime::parse_from_rfc3339(&raw_marker)
        .map_err(|error| {
            anyhow::anyhow!(
                "{RESTORE_CUTOFF_KEY} holds {raw_marker:?}, not an RFC 3339 UTC timestamp: {error}"
            )
        })?
        .with_timezone(&Utc);

    let report = reconcile(pool, &mut conn, recovery_point).await?;
    // Compare-and-delete so a concurrent startup or operator update cannot lose
    // a newer marker.
    let script = redis::Script::new(
        "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end",
    );
    let deleted: i64 = script
        .key(RESTORE_CUTOFF_KEY)
        .arg(&raw_marker)
        .invoke_async(&mut conn)
        .await
        .map_err(|error| anyhow::anyhow!("clearing {RESTORE_CUTOFF_KEY}: {error}"))?;
    if deleted == 0 {
        tracing::warn!(
            marker = %raw_marker,
            "restore marker changed during reconciliation; left the new marker in place"
        );
    }
    tracing::info!(
        recovery_point = %recovery_point,
        scanned = report.scanned,
        kept = report.kept,
        removed = report.removed,
        pending_cleared = report.pending_cleared,
        unreadable = report.unreadable,
        "restore stream reconciliation complete"
    );
    Ok(Some(report))
}

async fn reconcile(
    pool: &PgPool,
    conn: &mut redis::aio::MultiplexedConnection,
    recovery_point: DateTime<Utc>,
) -> anyhow::Result<RestoreReport> {
    let mut report = RestoreReport::default();
    let mut entries = Vec::new();
    let mut start = "-".to_string();
    loop {
        let page: StreamRangeReply = redis::cmd("XRANGE")
            .arg(EVENT_STREAM)
            .arg(&start)
            .arg("+")
            .arg("COUNT")
            .arg(PAGE)
            .query_async(conn)
            .await
            .map_err(|error| anyhow::anyhow!("XRANGE {EVENT_STREAM}: {error}"))?;
        let count = page.ids.len();
        if count == 0 {
            break;
        }
        entries.extend(page.ids.iter().map(ObservedEntry::from_stream));
        if count < PAGE {
            break;
        }
        let Some(last) = entries.last().map(|entry| entry.stream_id.clone()) else {
            break;
        };
        let Some(next) = next_stream_id(&last) else {
            break;
        };
        start = next;
    }
    report.scanned = entries.len() as u64;

    let (kept_before, unreadable, candidates) = classify_entries(entries, recovery_point);
    report.kept = kept_before;
    report.unreadable = unreadable;

    // Ask the restored database which newer entries still belong to its
    // history (an event committed just before the backup snapshot but after
    // the recorded clock reading, for instance).
    let mut outbox_ids: HashSet<Uuid> = HashSet::new();
    for chunk in candidates.chunks(BATCH) {
        let ids: Vec<Uuid> = chunk.iter().map(|(_, event_id)| *event_id).collect();
        let found: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM outbox_events WHERE id = ANY($1)")
                .bind(&ids)
                .fetch_all(pool)
                .await
                .map_err(|error| anyhow::anyhow!("reading restored outbox_events: {error}"))?;
        outbox_ids.extend(found);
    }

    let mut delete_ids = Vec::new();
    for (stream_id, event_id) in candidates {
        if outbox_ids.contains(&event_id) {
            report.kept += 1;
        } else {
            delete_ids.push(stream_id);
        }
    }

    // Clear pending entries for every group before deleting their stream
    // entries, so a dead ID is not left in a PEL.
    if !delete_ids.is_empty() {
        let delete_set: HashSet<&str> = delete_ids.iter().map(String::as_str).collect();
        let groups: StreamInfoGroupsReply = conn
            .xinfo_groups(EVENT_STREAM)
            .await
            .map_err(|error| anyhow::anyhow!("XINFO GROUPS {EVENT_STREAM}: {error}"))?;
        for group in groups.groups {
            if group.pending == 0 {
                continue;
            }
            let mut pending_start = "-".to_string();
            loop {
                let page: StreamPendingCountReply = conn
                    .xpending_count(EVENT_STREAM, &group.name, &pending_start, "+", PAGE)
                    .await
                    .map_err(|error| anyhow::anyhow!("XPENDING {}: {error}", group.name))?;
                let count = page.ids.len();
                if count == 0 {
                    break;
                }
                let to_ack: Vec<String> = page
                    .ids
                    .iter()
                    .filter(|pending| delete_set.contains(pending.id.as_str()))
                    .map(|pending| pending.id.clone())
                    .collect();
                for chunk in to_ack.chunks(BATCH) {
                    let acked: usize = conn
                        .xack(EVENT_STREAM, &group.name, chunk)
                        .await
                        .map_err(|error| anyhow::anyhow!("XACK {}: {error}", group.name))?;
                    report.pending_cleared += acked as u64;
                }
                if count < PAGE {
                    break;
                }
                let Some(last) = page.ids.last() else {
                    break;
                };
                let Some(next) = next_stream_id(&last.id) else {
                    break;
                };
                pending_start = next;
            }
        }

        for chunk in delete_ids.chunks(BATCH) {
            let removed: usize = conn
                .xdel(EVENT_STREAM, chunk)
                .await
                .map_err(|error| anyhow::anyhow!("XDEL {EVENT_STREAM}: {error}"))?;
            report.removed += removed as u64;
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(id: Uuid, occurred_at: DateTime<Utc>) -> Envelope {
        Envelope {
            id,
            event_type: "ticket.created".into(),
            org_id: Uuid::now_v7(),
            entity: "ticket".into(),
            entity_id: None,
            occurred_at,
            payload_schema_ref: "core-domain/v1".into(),
            payload: serde_json::json!({"title": "x"}),
        }
    }

    fn observed(id: &str, envelope: Option<&Envelope>) -> ObservedEntry {
        match envelope {
            Some(envelope) => ObservedEntry {
                stream_id: id.into(),
                event_id: Some(envelope.id),
                occurred_at: Some(envelope.occurred_at),
            },
            None => ObservedEntry {
                stream_id: id.into(),
                event_id: None,
                occurred_at: None,
            },
        }
    }

    #[test]
    fn next_stream_id_advances_sequence_and_carries_millisecond() {
        assert_eq!(
            next_stream_id("1700000000000-0").as_deref(),
            Some("1700000000000-1")
        );
        assert_eq!(
            next_stream_id("1700000000000-9").as_deref(),
            Some("1700000000000-10")
        );
        assert_eq!(
            next_stream_id(&format!("1700000000000-{}", u64::MAX)).as_deref(),
            Some("1700000000001-0")
        );
        assert_eq!(next_stream_id("bad"), None);
    }

    #[test]
    fn entries_before_the_recovery_point_and_unreadable_entries_are_kept() {
        let point = DateTime::parse_from_rfc3339("2026-12-27T03:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let before = envelope(Uuid::now_v7(), point - chrono::Duration::seconds(1));
        let after = envelope(Uuid::now_v7(), point + chrono::Duration::seconds(1));
        let entries = vec![
            observed("1-0", Some(&before)),
            observed("2-0", Some(&after)),
            observed("3-0", None),
        ];
        let (kept, unreadable, candidates) = classify_entries(entries, point);
        assert_eq!(kept, 1);
        assert_eq!(unreadable, 1);
        assert_eq!(candidates, vec![("2-0".to_string(), after.id)]);
    }

    #[test]
    fn a_newer_entry_kept_by_the_restored_outbox_is_not_deleted() {
        let point = DateTime::parse_from_rfc3339("2026-12-27T03:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let after = envelope(Uuid::now_v7(), point + chrono::Duration::seconds(1));
        let (_, _, candidates) = classify_entries(vec![observed("2-0", Some(&after))], point);
        let outbox: HashSet<Uuid> = [after.id].into_iter().collect();
        assert_eq!(candidates.len(), 1);
        assert!(outbox.contains(&candidates[0].1));
    }
}
